//! The macOS side: a borderless terminal window attached to ours, menus, clipboard and panels.
//!
//! The terminal is a child window that floats above ours. Its placement, attachment and keyboard
//! handoff are ported from `vivida/src/platform/macos.rs`; keep fixes to them in step.

// Rust guideline compliant 2026-10-07

use std::cell::RefCell;
use std::path::PathBuf;
use std::ptr;
use std::sync::Once;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{Bool, Sel};
use objc2::{ClassType, MainThreadMarker, ffi, sel};
use objc2_app_kit::{
    NSApplication, NSMenu, NSModalResponseOK, NSOpenPanel, NSPasteboard, NSPasteboardTypeString,
    NSView, NSWindow, NSWindowButton, NSWindowOrderingMode,
};
use objc2_core_foundation::CFRunLoop;
use objc2_foundation::{NSPoint, NSRect, NSRunLoop, NSSize, NSString, ns_string};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use vello::kurbo::Rect;
use vivido::Event;
use winit::event_loop::EventLoopBuilder;
use winit::platform::macos::{
    ActivationPolicy, EventLoopBuilderExtMacOS, WindowAttributesExtMacOS,
};
use winit::window::{Window, WindowAttributes};

use crate::ui::BAR_HEIGHT;

/// Diameter of the window's close, minimize and zoom buttons.
const BUTTON_SIZE: f64 = 14.0;
/// Distance of the first of them from the window's edge.
const BUTTON_MARGIN: f64 = 14.0;
/// Space between them.
const BUTTON_SPACING: f64 = 6.0;

fn main_thread() -> MainThreadMarker {
    MainThreadMarker::new().expect("windows are only used on the main thread")
}

fn ns_window(raw: RawWindowHandle) -> Option<Retained<NSWindow>> {
    main_thread();
    let RawWindowHandle::AppKit(handle) = raw else {
        return None;
    };
    // SAFETY: winit supplied this live view, and this runs on the main thread.
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    view.window()
}

fn native(window: &Window) -> Option<Retained<NSWindow>> {
    ns_window(window.window_handle().ok()?.as_raw())
}

/// Start as an ordinary app that comes to the front when it is opened.
pub fn configure_event_loop(builder: &mut EventLoopBuilder<Event>) {
    // Its popup would cover the terminal and the prompt field.
    vivido::binary::macos::disable_autofill();
    builder
        .with_activation_policy(ActivationPolicy::Regular)
        .with_activate_ignoring_other_apps(true);
}

/// Let our own drawing reach under the title bar.
#[must_use]
pub fn configure_window(attributes: WindowAttributes) -> WindowAttributes {
    attributes
        .with_title_hidden(true)
        .with_titlebar_transparent(true)
        .with_fullsize_content_view(true)
}

/// Center the window's buttons in our bar. `AppKit` moves them back whenever the size changes.
pub fn arrange_window(window: &Window) {
    let Some(native) = native(window) else {
        return;
    };
    keep_content_clicks(&native);
    // macOS manages a separate title bar in full screen, and forcing its geometry breaks it.
    if window.fullscreen().is_some() {
        return;
    }
    let Some(close) = native.standardWindowButton(NSWindowButton::CloseButton) else {
        return;
    };
    // SAFETY: the window's buttons and the views holding them are live on the main thread.
    let Some(titlebar) = (unsafe { close.superview() }) else {
        return;
    };
    // SAFETY: as above.
    let Some(container) = (unsafe { titlebar.superview() }) else {
        return;
    };
    let mut frame = container.frame();
    frame.origin.y = native.frame().size.height - BAR_HEIGHT;
    frame.size.height = BAR_HEIGHT;
    container.setFrame(frame);
    titlebar.setFrame(NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(frame.size.width, BAR_HEIGHT),
    ));
    let mut x = BUTTON_MARGIN;
    for kind in [
        NSWindowButton::CloseButton,
        NSWindowButton::MiniaturizeButton,
        NSWindowButton::ZoomButton,
    ] {
        if let Some(button) = native.standardWindowButton(kind) {
            button.setFrame(NSRect::new(
                NSPoint::new(x, (BAR_HEIGHT - BUTTON_SIZE) / 2.0),
                NSSize::new(BUTTON_SIZE, BUTTON_SIZE),
            ));
        }
        x += BUTTON_SIZE + BUTTON_SPACING;
    }
}

/// Keep clicks on our own bar for ourselves.
///
/// Winit's transparent content view inherits `mouseDownCanMoveWindow == YES` from `NSView`. On
/// macOS 27, `AppKit` uses that answer to claim presses in the title bar of a full-size content
/// view as window drags, so the buttons drawn there would never see them. We start drags
/// ourselves from the empty parts. The override applies to the view class, which also backs the
/// terminal's window; that one never moves on its own.
fn keep_content_clicks(window: &NSWindow) {
    extern "C-unwind" fn cannot_move_window(_: &NSView, _: Sel) -> Bool {
        Bool::NO
    }
    static INSTALL: Once = Once::new();
    let Some(content) = window.contentView() else {
        return;
    };
    INSTALL.call_once(|| {
        let selector = sel!(mouseDownCanMoveWindow);
        // SAFETY: the selector is inherited from NSView, so the lookup finds its method.
        let inherited = unsafe { ffi::class_getInstanceMethod(NSView::class(), selector) };
        if inherited.is_null() {
            return;
        }
        let class = ptr::from_ref(content.class()).cast_mut();
        // SAFETY: the replacement keeps the method's `BOOL (id, SEL)` signature and encoding.
        unsafe {
            let implementation: unsafe extern "C-unwind" fn() = std::mem::transmute(
                cannot_move_window as extern "C-unwind" fn(&NSView, Sel) -> Bool,
            );
            ffi::class_replaceMethod(
                class,
                selector,
                implementation,
                ffi::method_getTypeEncoding(inherited),
            );
        }
    });
}

thread_local! {
    /// The terminal window waiting for the deferred keyboard handoff in [`Pair::focus_terminal`].
    ///
    /// Requests made before the handoff runs collapse onto the latest one, and handing the
    /// keyboard to our own window cancels it, so a request made earlier in the same turn cannot
    /// pull the keyboard back afterwards.
    static PENDING_FOCUS: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
}

/// Give our own window the keyboard.
pub fn focus_window(window: &Window) {
    PENDING_FOCUS.take();
    if let Some(native) = native(window)
        && !native.isKeyWindow()
        && NSApplication::sharedApplication(main_thread()).isActive()
    {
        native.makeKeyWindow();
    }
}

/// Our window and the terminal's.
#[derive(Debug)]
pub struct Pair {
    window: Retained<NSWindow>,
    terminal: Retained<NSWindow>,
}

impl Pair {
    /// Look up both windows, or `None` if either is gone.
    #[must_use]
    pub fn new(window: &Window, terminal: RawWindowHandle) -> Option<Self> {
        Some(Self {
            window: native(window)?,
            terminal: ns_window(terminal)?,
        })
    }

    fn is_attached(&self) -> bool {
        self.terminal
            .parentWindow()
            .is_some_and(|parent| ptr::eq(&raw const *parent, &raw const *self.window))
    }

    /// Put the terminal over `area` of our window, given in logical pixels from the top left.
    pub fn place(&self, area: Rect) {
        let content = self.window.contentRectForFrameRect(self.window.frame());
        let frame = terminal_frame(content, area);
        // Setting an unchanged frame can generate more move and resize notifications.
        if self.terminal.frame() != frame {
            self.terminal.setFrame_display(frame, true);
        }
    }

    /// Attach the terminal's window before it is shown, so that it appears above ours and not
    /// above whatever app is in front.
    pub fn attach(&self) {
        if !self.is_attached() {
            // SAFETY: both windows are live, and this runs on the main thread.
            unsafe {
                self.window
                    .addChildWindow_ordered(&self.terminal, NSWindowOrderingMode::Above);
            }
        }
    }

    /// Detach the terminal's window, so that it does not reappear together with ours.
    pub fn detach(&self) {
        if self.is_attached() {
            self.window.removeChildWindow(&self.terminal);
        }
    }

    /// Whether the terminal has the keyboard.
    #[must_use]
    pub fn terminal_has_keyboard(&self) -> bool {
        self.terminal.isKeyWindow()
    }

    /// Give the terminal the keyboard once the current event has been dealt with.
    ///
    /// These requests usually arrive while the click that activated our window is still being
    /// dispatched. `AppKit` silently ignores a change of the key window at that point.
    pub fn focus_terminal(&self) {
        if PENDING_FOCUS.replace(Some(self.terminal.clone())).is_some() {
            // The handoff already queued will use this window instead.
            return;
        }
        let main_thread = main_thread();
        let block: RcBlock<dyn Fn()> = RcBlock::new(move || {
            let Some(terminal) = PENDING_FOCUS.take() else {
                return;
            };
            // The user may have gone to another app while the session was opening, and must not
            // be pulled back from it. Returning to this app asks again.
            let active = NSApplication::sharedApplication(main_thread).isActive();
            if active && !terminal.isKeyWindow() && terminal.isVisible() {
                terminal.makeKeyAndOrderFront(None);
            }
        });
        // `performBlock:` waits out menus, panels and live resizing, during which the keyboard
        // must stay where it is.
        // SAFETY: the block is scheduled from the main thread onto the main run loop, so the
        // main-thread state it touches stays there.
        unsafe { NSRunLoop::mainRunLoop().performBlock(&block) };
        // Queuing does not wake the loop, which may be about to sleep.
        if let Some(run_loop) = CFRunLoop::main() {
            run_loop.wake_up();
        }
    }
}

/// Convert an area measured from the top left into `AppKit`'s screen points from the bottom left.
///
/// Only points of our own window take part. While a window crosses displays, the two windows can
/// have different densities, and going through pixels would displace the terminal.
fn terminal_frame(content: NSRect, area: Rect) -> NSRect {
    NSRect::new(
        NSPoint::new(
            content.origin.x + area.x0,
            content.origin.y + content.size.height - area.y1,
        ),
        NSSize::new(area.width(), area.height()),
    )
}

/// Turn the menus Vivido installs for a terminal emulator into ours.
pub fn adapt_menus() {
    let app = NSApplication::sharedApplication(main_thread());
    let Some(bar) = app.mainMenu() else {
        return;
    };
    for item in bar.itemArray() {
        let Some(menu) = item.submenu() else {
            continue;
        };
        for entry in menu.itemArray() {
            let Some(action) = entry.action() else {
                continue;
            };
            if action == sel!(newWindow:) {
                entry.setTitle(ns_string!("New Session…"));
            } else if is_foreign(action) {
                menu.removeItem(&entry);
            }
        }
        tidy_separators(&menu);
    }
    adapt_dock_menu(&app);
}

/// Whether a menu entry is about something this app does not have: its own updates, Vivido's
/// documentation, or native window tabs.
fn is_foreign(action: Sel) -> bool {
    [
        sel!(checkForUpdates:),
        sel!(openDocumentation:),
        sel!(selectPreviousTab:),
        sel!(selectNextTab:),
        sel!(moveTabToNewWindow:),
        sel!(mergeAllWindows:),
        sel!(toggleTabBar:),
        sel!(toggleTabOverview:),
    ]
    .contains(&action)
}

/// Remove separators that no longer separate anything.
fn tidy_separators(menu: &NSMenu) {
    let mut after_separator = true;
    for entry in menu.itemArray() {
        let separator = entry.isSeparatorItem();
        if separator && after_separator {
            menu.removeItem(&entry);
        }
        after_separator = separator;
    }
}

/// Rename the only entry of Vivido's Dock menu.
///
/// It also is what a click on the Dock icon triggers while the window is minimized, so it cannot
/// just be removed.
fn adapt_dock_menu(app: &NSApplication) {
    let Some(delegate) = app.delegate() else {
        return;
    };
    let selector = sel!(applicationDockMenu:);
    let object: &objc2::runtime::AnyObject = (*delegate).as_ref();
    if object.class().instance_method(selector).is_none() {
        return;
    }
    // SAFETY: the method exists, and the protocol defines it as taking the application and
    // returning an autoreleased menu or nil.
    let menu: Option<Retained<NSMenu>> =
        unsafe { objc2::msg_send![object, applicationDockMenu: app] };
    if let Some(entry) = menu.and_then(|menu| menu.itemAtIndex(0)) {
        entry.setTitle(ns_string!("Show gvmux"));
    }
}

/// The text on the clipboard, if there is any.
#[must_use]
pub fn clipboard() -> Option<String> {
    // SAFETY: the type is a constant string provided by AppKit.
    let kind = unsafe { NSPasteboardTypeString };
    NSPasteboard::generalPasteboard()
        .stringForType(kind)
        .map(|text| text.to_string())
}

/// Replace the clipboard with text.
pub fn set_clipboard(text: &str) {
    let pasteboard = NSPasteboard::generalPasteboard();
    pasteboard.clearContents();
    // SAFETY: the type is a constant string provided by AppKit.
    let kind = unsafe { NSPasteboardTypeString };
    pasteboard.setString_forType(&NSString::from_str(text), kind);
}

/// Ask the user where the `vvmux` program is.
#[must_use]
pub fn choose_program() -> Option<PathBuf> {
    let panel = NSOpenPanel::openPanel(main_thread());
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(false);
    // Programs often live in places Finder hides.
    panel.setShowsHiddenFiles(true);
    panel.setMessage(Some(ns_string!("Choose the vvmux program")));
    panel.setPrompt(Some(ns_string!("Use")));
    if panel.runModal() != NSModalResponseOK {
        return None;
    }
    let path = panel.URLs().firstObject()?.path()?;
    Some(PathBuf::from(path.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_terminal_covers_its_area_on_every_display() {
        for (x, y) in [(100.0, 200.0), (-1440.0, -900.0), (1920.0, 1080.0)] {
            let content = NSRect::new(NSPoint::new(x, y), NSSize::new(800.0, 600.0));
            assert_eq!(
                terminal_frame(content, Rect::new(261.0, 45.0, 800.0, 600.0)),
                NSRect::new(NSPoint::new(x + 261.0, y), NSSize::new(539.0, 555.0)),
            );
        }
    }
}
