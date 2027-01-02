//! Local enrollment and independent, revocable credentials.

// Rust guideline compliant 2026-10-07

use super::Host;
use anyhow::{Context, Result, ensure};
use axum::{Json, extract::State, http::StatusCode};
use ring::{
    digest::SHA256,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::{
    fs::{self, File},
    io::{self, IsTerminal, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

/// Selects black on white for a line of the QR code.
///
/// Many scanners, including the one in the Android app, only find dark modules on a light
/// background, and a dark terminal would show the opposite. These two are from the fixed part of
/// the 256-color palette, because themes redefine the first 16 colors.
const QR_COLORS: &str = "\x1b[38;5;16;48;5;231m";
/// Returns to the terminal's own colors.
const RESET_COLORS: &str = "\x1b[0m";

pub(super) fn directory() -> Result<PathBuf> {
    let dir = home::home_dir()
        .context("Missing home")?
        .join(".gvmux-mobile");
    if !dir.try_exists()? {
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
    }
    let meta = dir.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.permissions().mode() & 0o077 == 0,
        "Mobile state must be private"
    );
    Ok(dir)
}

pub(super) fn lock(dir: &Path, name: &str) -> Result<File> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(name))?;
    file.try_lock().context("Already running")?;
    Ok(file)
}

pub(super) fn save(path: &Path, data: &impl serde::Serialize) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("Missing parent")?)?;
    serde_json::to_writer(&mut file, data)?;
    file.persist(path)?;
    Ok(())
}

pub(super) fn digest(data: &[u8]) -> String {
    hex::encode(ring::digest::digest(&SHA256, data))
}

fn random() -> Result<String> {
    let mut bytes = [0; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("Random source unavailable"))?;
    Ok(hex::encode(bytes))
}

fn valid(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn list(dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        if let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_prefix("device-"))
            .filter(|s| valid(s, 16))
        {
            println!("{id}");
        }
    }
    Ok(())
}

pub(super) fn revoke(dir: &Path, id: &str) -> Result<()> {
    ensure!(valid(id, 16), "Invalid device id");
    fs::remove_file(dir.join(format!("device-{id}")))?;
    Ok(())
}

pub(super) fn authorized(dir: &Path, token: &str) -> bool {
    let Some((id, key)) = token.split_once('.') else {
        return false;
    };
    valid(id, 16)
        && valid(key, 64)
        && fs::read(dir.join(format!("device-{id}"))).is_ok_and(|expected| {
            constant_time_eq::constant_time_eq(&expected, digest(key.as_bytes()).as_bytes())
        })
}

/// Longest computer name sent to a phone, which shows it in narrow lists.
const MAX_NAME: usize = 64;

/// Shortens a host name to what a person calls the computer.
fn computer_name(host: &str) -> String {
    host.strip_suffix(".local")
        .unwrap_or(host)
        .chars()
        .take(MAX_NAME)
        .collect()
}

/// Draws `payload` as a QR code that scans the same under every terminal theme.
fn qr_text(payload: &str) -> Result<String> {
    let code = qrcode::QrCode::new(payload)?
        .render::<qrcode::render::unicode::Dense1x2>()
        .build();
    // Coloring each line on its own keeps the white from running on to the edge of the window.
    Ok(code
        .lines()
        .map(|line| format!("{QR_COLORS}{line}{RESET_COLORS}\n"))
        .collect())
}

pub(super) fn pair(dir: &Path) -> Result<()> {
    ensure!(
        io::stdout().is_terminal() && io::stdin().is_terminal(),
        "Use an interactive terminal"
    );
    let _lock = lock(dir, "pair.lock")?;
    let (host, pin): (String, String) =
        serde_json::from_slice(&fs::read(dir.join("endpoint")).context("Start the server first")?)?;
    let socket = dir.join("pair.sock");
    if socket.try_exists()? {
        fs::remove_file(&socket)?;
    }
    let listener = UnixListener::bind(socket)?;
    listener.set_nonblocking(true)?;
    let code = random()?;
    let payload = json!({"host":host,"pin":pin,"code":code}).to_string();
    print!("{}", qr_text(&payload)?);
    println!("Scan or paste into gvmux within two minutes. Keep private.\n{payload}");
    let until = Instant::now() + Duration::from_secs(120);
    while Instant::now() < until {
        let (mut stream, _) = match listener.accept() {
            Ok(pair) => pair,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        stream.set_read_timeout(Some(Duration::from_secs(1)))?;
        let mut buf = [0; 80];
        if stream.read_exact(&mut buf).is_err()
            || !constant_time_eq::constant_time_eq(&buf[..64], code.as_bytes())
        {
            continue;
        }
        let id = std::str::from_utf8(&buf[64..])?;
        ensure!(valid(id, 16), "Invalid device");
        println!("Allow device {id} shell access to all sessions? Type yes to confirm.");
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        ensure!(
            Instant::now() < until && answer.trim() == "yes",
            "Expired or denied"
        );
        stream.write_all(b"Y")?;
        return Ok(());
    }
    anyhow::bail!("Pairing expired")
}

pub(super) async fn enroll(
    State(host): State<Arc<Host>>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    let denied = StatusCode::FORBIDDEN;
    let code = body["code"]
        .as_str()
        .filter(|s| valid(s, 64))
        .ok_or(denied)?;
    let id = body["id"].as_str().filter(|s| valid(s, 16)).ok_or(denied)?;
    let _slot = host
        .connections
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let mut stream = UnixStream::connect(host.dir.join("pair.sock"))
        .await
        .map_err(|_| denied)?;
    stream
        .write_all(format!("{code}{id}").as_bytes())
        .await
        .map_err(|_| denied)?;
    if tokio::time::timeout(Duration::from_secs(120), stream.read_u8())
        .await
        .ok()
        .and_then(Result::ok)
        != Some(b'Y')
    {
        return Err(denied);
    }
    let key = random().map_err(|_| denied)?;
    let mut file = File::create_new(host.dir.join(format!("device-{id}"))).map_err(|_| denied)?;
    file.write_all(digest(key.as_bytes()).as_bytes())
        .map_err(|_| denied)?;
    let name = computer_name(&gethostname::gethostname().to_string_lossy());
    Ok(Json(json!({"token":format!("{id}.{key}"),"name":name})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_code_is_dark_on_light_under_every_theme() {
        let text = qr_text("pairing data").unwrap();
        let rows = text
            .lines()
            .map(|line| {
                line.strip_prefix(QR_COLORS)
                    .and_then(|line| line.strip_suffix(RESET_COLORS))
                    .expect("every line sets and resets its colors")
            })
            .collect::<Vec<_>>();
        // The margin is background and the finder pattern in the corner is foreground, so the
        // colors above make the modules the dark part.
        assert!(rows[0].chars().all(|cell| cell == ' '));
        assert!(rows[2].starts_with("    █▀▀▀▀▀█"));
    }

    #[test]
    fn computer_names_are_short() {
        assert_eq!(computer_name("studio.local"), "studio");
        assert_eq!(computer_name("build.example.com"), "build.example.com");
        assert_eq!(computer_name(&"é".repeat(200)), "é".repeat(MAX_NAME));
    }

    #[test]
    fn revocation_is_device_specific() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let a = "0123456789abcdef";
        let b = "fedcba9876543210";
        let key = random().unwrap();
        let other = random().unwrap();
        for (id, secret) in [(a, &key), (b, &other)] {
            fs::write(dir.join(format!("device-{id}")), digest(secret.as_bytes())).unwrap();
        }
        assert!(authorized(dir, &format!("{a}.{key}")));
        assert!(!authorized(dir, &format!("{a}.{other}")));
        revoke(dir, a).unwrap();
        assert!(!authorized(dir, &format!("{a}.{key}")));
        assert!(authorized(dir, &format!("{b}.{other}")));
        assert!(!authorized(dir, "../../identity.invalid"));
    }
}
