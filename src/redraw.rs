//! When to draw the window, and when not to.
//!
//! A shortened copy of Vivida's `redraw.rs`: failed frames are retried at a limited rate, and a
//! window nobody can see is not drawn at all.

// Rust guideline compliant 2026-10-07

use std::time::{Duration, Instant};

use winit::event::WindowEvent;
use winit::event_loop::ControlFlow;
use winit::window::Window;

/// Limit failed presentation to ten attempts per second without delaying ordinary frames.
const RETRY_INTERVAL: Duration = Duration::from_millis(100);

/// Retry and occlusion state of the window.
#[derive(Debug, Default)]
pub struct Redraw {
    retry_at: Option<Instant>,
    occluded: bool,
}

impl Redraw {
    /// Ask for a frame, unless one could not be shown now anyway.
    pub fn request(&self, window: &Window) {
        if self.can_draw(Instant::now(), is_presentable(window)) {
            window.request_redraw();
        }
    }

    /// Track visibility, and say whether the event should be handled.
    pub fn handle_event(&mut self, window: &Window, event: &WindowEvent) -> bool {
        match event {
            WindowEvent::Occluded(occluded) => {
                self.occluded = *occluded;
                self.retry_at = None;
                if !occluded {
                    window.request_redraw();
                }
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.retry_at = None;
                window.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                let presentable = is_presentable(window);
                return self.can_draw(Instant::now(), presentable);
            }
            _ => {}
        }
        true
    }

    /// Record whether a frame reached the screen, and plan another attempt if not.
    pub fn complete(&mut self, presented: bool, now: Instant) {
        self.retry_at = (!presented).then(|| now + RETRY_INTERVAL);
    }

    /// Start a retry that is due, and return when the next one will be.
    pub fn pump(&mut self, window: &Window, now: Instant) -> Option<Instant> {
        if self.retry_at.is_some_and(|at| at <= now) {
            self.retry_at = None;
            self.request(window);
        }
        self.retry_at
    }

    fn can_draw(&self, now: Instant, presentable: bool) -> bool {
        !self.occluded && presentable && self.retry_at.is_none_or(|at| now >= at)
    }
}

fn is_presentable(window: &Window) -> bool {
    let size = window.inner_size();
    window.is_visible() != Some(false)
        && window.is_minimized() != Some(true)
        && size.width > 0
        && size.height > 0
}

/// Wake at `at`, or earlier if something else already asked for that.
#[must_use]
pub fn earlier_wake(current: ControlFlow, at: Instant) -> ControlFlow {
    match current {
        ControlFlow::Wait => ControlFlow::WaitUntil(at),
        ControlFlow::WaitUntil(planned) => ControlFlow::WaitUntil(planned.min(at)),
        ControlFlow::Poll => ControlFlow::Poll,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_frame_is_retried_at_a_limited_rate() {
        let start = Instant::now();
        let mut redraw = Redraw::default();
        let mut attempts = 0;
        for elapsed in 0..1000 {
            let now = start + Duration::from_millis(elapsed);
            if redraw.can_draw(now, true) {
                attempts += 1;
                redraw.complete(false, now);
            }
        }
        assert_eq!(attempts, 10);
        redraw.complete(true, start);
        assert!(redraw.can_draw(start, true));
        redraw.occluded = true;
        assert!(!redraw.can_draw(start, true));
        redraw.occluded = false;
        assert!(!redraw.can_draw(start, false));
    }

    #[test]
    fn an_earlier_wake_is_kept() {
        let sooner = Instant::now();
        let at = sooner + RETRY_INTERVAL;
        assert_eq!(
            earlier_wake(ControlFlow::Wait, at),
            ControlFlow::WaitUntil(at)
        );
        assert_eq!(earlier_wake(ControlFlow::Poll, at), ControlFlow::Poll);
        assert_eq!(
            earlier_wake(ControlFlow::WaitUntil(sooner), at),
            ControlFlow::WaitUntil(sooner)
        );
        assert_eq!(
            earlier_wake(ControlFlow::WaitUntil(at), sooner),
            ControlFlow::WaitUntil(sooner)
        );
    }
}
