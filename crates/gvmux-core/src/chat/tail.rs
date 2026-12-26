//! Reading the end of a growing file, one complete line at a time.

// Rust guideline compliant 2026-10-07

use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use super::remote::Reader;

/// Longest line parsed. Lines holding pasted images can be several megabytes; the few that are
/// larger are skipped rather than held in memory.
const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
/// Read size.
const CHUNK_BYTES: usize = 64 * 1024;

/// What [`Tail::poll`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Progress {
    /// Still the same file; any new lines have been delivered.
    Same,
    /// The path names a different or shortened file, so everything read so far is obsolete.
    Replaced,
}

/// A position in a file that other programs append to.
#[derive(Debug)]
pub(super) struct Tail {
    origin: Origin,
    /// Where reading started. Anything before it was left out.
    start: u64,
    /// Where the next read continues.
    offset: u64,
    /// An incomplete last line, waiting for its terminator.
    partial: Vec<u8>,
    /// Whether the current line is being skipped, because reading started inside it or because it
    /// is too long.
    skipping: bool,
}

/// Where the content comes from.
#[derive(Debug)]
enum Origin {
    Here {
        path: PathBuf,
        file: File,
        identity: Identity,
    },
    There(Reader),
}

impl Tail {
    /// Read the last `window` bytes of a file on another computer, and whatever follows.
    pub(super) fn open_there(mut reader: Reader, window: u64) -> io::Result<Self> {
        let start = reader.open(window)?;
        Ok(Self::starting_at(start, Origin::There(reader)))
    }

    /// Open `path` to read its last `window` bytes and whatever follows.
    ///
    /// Only a regular file owned by this user is accepted.
    pub(super) fn open(path: &Path, window: u64) -> io::Result<Self> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Opening a pipe for reading would block until somebody writes to it. The path was
            // resolved already, so a link appearing at its end now is not what was checked.
            options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        };
        let file = options.open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || !is_ours(&metadata) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        let start = metadata.len().saturating_sub(window);
        let origin = Origin::Here {
            path: path.to_owned(),
            identity: Identity::of(&metadata),
            file,
        };
        Ok(Self::starting_at(start, origin))
    }

    fn starting_at(start: u64, origin: Origin) -> Self {
        Self {
            origin,
            start,
            offset: start,
            partial: Vec::new(),
            skipping: start > 0,
        }
    }

    /// Whether the file has content before the part that was read.
    pub(super) fn has_earlier(&self) -> bool {
        self.start > 0
    }

    /// Deliver every line completed since the last call, with the offset where it begins.
    ///
    /// # Errors
    ///
    /// An error of the kind `NotConnected` says nothing about the file: another try may succeed.
    pub(super) fn poll(&mut self, deliver: &mut impl FnMut(u64, &[u8])) -> io::Result<Progress> {
        if let Origin::Here {
            path,
            file,
            identity,
        } = &mut self.origin
        {
            let current = path.symlink_metadata()?;
            if Identity::of(&current) != *identity || current.len() < self.offset {
                return Ok(Progress::Replaced);
            }
            if current.len() == self.offset {
                return Ok(Progress::Same);
            }
            file.seek(SeekFrom::Start(self.offset))?;
        }
        loop {
            let (bytes, finished) = match &mut self.origin {
                Origin::Here { file, .. } => {
                    let mut chunk = vec![0; CHUNK_BYTES];
                    let read = match file.read(&mut chunk) {
                        Ok(read) => read,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(error) => return Err(error),
                    };
                    chunk.truncate(read);
                    (chunk, read == 0)
                }
                Origin::There(reader) => match reader.read(self.offset)? {
                    Some(part) => part,
                    None => return Ok(Progress::Replaced),
                },
            };
            self.accept(&bytes, deliver);
            if finished {
                return Ok(Progress::Same);
            }
        }
    }

    fn accept(&mut self, mut bytes: &[u8], deliver: &mut impl FnMut(u64, &[u8])) {
        while let Some(end) = bytes.iter().position(|byte| *byte == b'\n') {
            self.extend(&bytes[..end]);
            if !self.skipping {
                let begin = self.offset - self.partial.len() as u64;
                deliver(begin, &self.partial);
            }
            self.partial.clear();
            self.skipping = false;
            self.offset += 1;
            bytes = &bytes[end + 1..];
        }
        self.extend(bytes);
    }

    fn extend(&mut self, bytes: &[u8]) {
        if self.partial.len() + bytes.len() > MAX_LINE_BYTES {
            self.skipping = true;
            self.partial = Vec::new();
        }
        if !self.skipping {
            self.partial.extend_from_slice(bytes);
        }
        self.offset += bytes.len() as u64;
    }
}

/// What makes two openings of a path the same file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

impl Identity {
    #[cfg(unix)]
    fn of(metadata: &Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }

    // Elsewhere only a shortened file is recognized as replaced.
    #[cfg(not(unix))]
    fn of(_metadata: &Metadata) -> Self {
        Self {}
    }
}

#[cfg(unix)]
fn is_ours(metadata: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: `geteuid` takes no arguments, cannot fail, and touches no memory.
    metadata.uid() == unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn is_ours(_metadata: &Metadata) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn lines(tail: &mut Tail) -> Vec<(u64, String)> {
        let mut lines = Vec::new();
        let progress = tail
            .poll(&mut |offset, line| {
                lines.push((offset, String::from_utf8(line.to_vec()).unwrap()));
            })
            .unwrap();
        assert_eq!(progress, Progress::Same);
        lines
    }

    #[test]
    fn a_line_is_delivered_once_it_is_complete() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("a.jsonl");
        let mut file = File::create(&path).unwrap();
        file.write_all(b"one\ntw").unwrap();
        let mut tail = Tail::open(&path, 1024).unwrap();
        assert_eq!(lines(&mut tail), [(0, "one".into())]);
        assert_eq!(lines(&mut tail), []);
        file.write_all(b"o\nthree\n").unwrap();
        assert_eq!(lines(&mut tail), [(4, "two".into()), (8, "three".into())]);
        assert!(!tail.has_earlier());
    }

    #[test]
    fn starting_inside_a_line_skips_the_rest_of_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("a.jsonl");
        std::fs::write(&path, b"first line\nsecond\nthird\n").unwrap();
        let mut tail = Tail::open(&path, 16).unwrap();
        assert!(tail.has_earlier());
        // The same line has the same offset however much of the file is read.
        assert_eq!(
            lines(&mut tail),
            [(11, "second".into()), (18, "third".into())]
        );
        let mut whole = Tail::open(&path, 1024).unwrap();
        assert_eq!(lines(&mut whole)[1], (11, "second".into()));
    }

    #[test]
    fn a_replaced_or_shortened_file_is_noticed() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("a.jsonl");
        std::fs::write(&path, b"one\ntwo\n").unwrap();
        let mut tail = Tail::open(&path, 1024).unwrap();
        assert_eq!(lines(&mut tail).len(), 2);
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(4)
            .unwrap();
        assert_eq!(tail.poll(&mut |_, _| {}).unwrap(), Progress::Replaced);

        let mut tail = Tail::open(&path, 1024).unwrap();
        let other = directory.path().join("b.jsonl");
        std::fs::write(&other, b"different and longer\n").unwrap();
        std::fs::rename(&other, &path).unwrap();
        assert_eq!(tail.poll(&mut |_, _| {}).unwrap(), Progress::Replaced);
    }

    #[test]
    #[cfg(unix)]
    fn only_a_plain_file_is_opened() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("a.jsonl");
        std::fs::write(&path, b"x\n").unwrap();
        let link = directory.path().join("link.jsonl");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        Tail::open(&link, 1024).unwrap_err();
        Tail::open(directory.path(), 1024).unwrap_err();
        Tail::open(Path::new("/dev/null"), 1024).unwrap_err();
    }
}
