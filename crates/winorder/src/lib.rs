//! Child (macOS) and owned (Windows) windows, behind a safe API.
//!
//! A floating window that has to stay above the app's main window cannot lean on the window
//! manager's *sibling* order alone. On macOS `-[NSWindow orderWindow:relativeTo:]` puts it back
//! above the main window, but AppKit reorders the clicked window the moment a click arrives, so the
//! document is in front again only on the next frame: that interval is the one-frame flicker a
//! click on the canvas shows. A *child* window (`-[NSWindow addChildWindow:ordered:]`) is kept
//! above its parent by AppKit itself, so there is nothing to correct and nothing to flicker.
//!
//! Windows has no AppKit child windows, and the same one-frame gap opens between a click and a
//! sibling reorder. The counterpart is an *owned* window:
//! `SetWindowLongPtrW(GWLP_HWNDPARENT, owner)` makes the window the owner's, and the window
//! manager then keeps every owned window above its owner, whichever of the app's windows is
//! clicked — nothing to correct per frame. Ownership is not `WS_EX_TOPMOST`: another application
//! in front still covers the owned window, while a topmost one would float over every application.
//!
//! The one call each platform can only offer as `unsafe` lives here, like the AppKit event monitor
//! in `photocraft-tablet`; every entry point takes window numbers, so nothing here borrows a
//! window.

#![allow(unsafe_code)]

/// Make the window `child` a child (macOS) or owned (Windows) window of `parent`, ordered above
/// it: the platform then keeps it in front of the parent whichever of the app's windows is
/// clicked. `parent` and `child` are AppKit window numbers on macOS and `HWND` values on
/// Windows. Returns whether both windows still exist (a window can be gone between the caller's
/// lookup and this call).
pub fn attach(parent: isize, child: isize) -> bool {
    platform::attach(parent, child)
}

/// Detach a window [`attach`]ed earlier, before it goes away: AppKit's parent keeps its children
/// alive, so a closed floating window stays allocated until it is removed.
pub fn detach(child: isize) {
    platform::detach(child);
}

/// Whether the window is currently a child (macOS) or owned (Windows) window of some other
/// window.
pub fn is_attached(child: isize) -> bool {
    platform::is_attached(child)
}

/// Make every panel window of this app (`titles`, its windows' exact titles) an owned window of
/// its main window, so the window manager keeps them above the main window and below any other
/// application. Returns how many were attached this call; windows already owned are left alone,
/// which is what makes it safe to call on a timer.
pub fn own_panels(titles: &[&str]) -> usize {
    platform::own_panels(titles)
}

/// Ask the desktop compositor for round corners on the app's windows titled `titles` — the shape
/// Windows 11 gives a framed window, which a plain popup does not get. The window keeps drawing to
/// its edge; the corners it shows are the ones the compositor clips.
pub fn round_corners(titles: &[&str]) -> usize {
    platform::round_corners(titles)
}
/// Strip the classic frame (caption, thick frame, menu, minimize/maximize boxes) from the app's own
/// windows titled `titles`, leaving plain popups. A window that keeps `WS_CAPTION` is painted by
/// Windows with its own grey title bar and 3D border whenever it is clicked, activated or moved —
/// the Win95 look on a window that draws its own chrome. Idempotent: a window already stripped is
/// left alone, which makes it safe to call on a timer.
///
/// macOS has no such frame to strip: a borderless `NSWindow` draws its title bar only if it is
/// asked to, so this is a no-op there.
pub fn plain_popups(titles: &[&str]) -> usize {
    platform::plain_popups(titles)
}
/// Begin moving the app's own top-level window under the desktop cursor — the strip whose grip
/// was just pressed, named by `title` — on a thread of its own. From here until the button is
/// released, that thread places the window on every millisecond of the press, following the
/// cursor, while the app keeps drawing frames: the strip moves at the compositor's rate however
/// slowly the app paints, which the per-frame "put it where the cursor is" could never do.
///
/// Returns whether such a window was found and a move started.
pub fn strip_move_begin(title: &str) -> bool {
    platform::strip_move_begin(title)
}

/// Whether a move started by [`strip_move_begin`] is still running: while it is, nothing else
/// may place that window.
pub fn strip_move_active() -> bool {
    platform::strip_move_active()
}

/// The place the last move left its window, `(x, y, width, height)` in physical pixels, taken
/// once: `None` while a move runs or when no move has ended since the last call.
pub fn strip_move_end() -> Option<(i32, i32, i32, i32)> {
    platform::strip_move_end()
}

/// Where the strip with that `title` is at this instant, `(x, y, width, height)` in physical
/// pixels: the window's own answer, not the frame's — it is what a move in progress has just set.
pub fn strip_window_rect(title: &str) -> Option<(i32, i32, i32, i32)> {
    platform::strip_window_rect(title)
}

#[cfg(target_os = "macos")]
mod platform {
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2_app_kit::{NSApplication, NSWindow, NSWindowOrderingMode};

    fn window(mtm: MainThreadMarker, number: isize) -> Option<Retained<NSWindow>> {
        NSApplication::sharedApplication(mtm).windowWithWindowNumber(number)
    }

    pub(super) fn attach(parent_number: isize, child_number: isize) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let (Some(parent), Some(child)) = (window(mtm, parent_number), window(mtm, child_number)) else {
            return false;
        };
        if child.parentWindow().is_some() {
            return true;
        }
        // SAFETY: both windows are live windows of this app, looked up by number on the main thread,
        // which is the only thread that may touch AppKit. A child window is attached to one parent
        // at a time and the caller only ever attaches an ordinary document window, never a window
        // that has children of its own, so no parent -> child -> parent cycle can be formed.
        unsafe { parent.addChildWindow_ordered(&child, NSWindowOrderingMode::Above) };
        true
    }

    pub(super) fn detach(child_number: isize) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(child) = window(mtm, child_number) else {
            return;
        };
        if let Some(parent) = child.parentWindow() {
            parent.removeChildWindow(&child);
        }
    }

    pub(super) fn is_attached(child_number: isize) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        window(mtm, child_number).is_some_and(|child| child.parentWindow().is_some())
    }

    /// On macOS a panel window is a normal `NSWindow` above the app's own windows: AppKit orders it
    /// by level and by the click, and nothing in the window manager has to be told about the main
    /// window. Panels stay in front because they are raised when clicked, as every window is.
    pub(super) const fn own_panels(_titles: &[&str]) -> usize {
        0
    }

    /// Nothing to strip: a borderless `NSWindow` has no title bar and no frame of AppKit's to
    /// paint — the panel draws its own.
    pub(super) const fn plain_popups(_titles: &[&str]) -> usize {
        0
    }

    /// AppKit draws every window with the rounded corners the system gives it; there is no
    /// per-window request to make.
    pub(super) const fn round_corners(_titles: &[&str]) -> usize {
        0
    }

    pub(super) fn strip_move_begin(_title: &str) -> bool {
        // AppKit starts its own drag from the mouse event (`performWindowDragWithEvent:`), which
        // this crate does not hold: the caller keeps placing the window frame by frame there.
        false
    }

    pub(super) const fn strip_move_active() -> bool {
        false
    }

    pub(super) const fn strip_move_end() -> Option<(i32, i32, i32, i32)> {
        None
    }

    pub(super) const fn strip_window_rect(_title: &str) -> Option<(i32, i32, i32, i32)> {
        None
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::ffi::c_void;

    use winsafe::{co, HwndPlace, HWND, POINT, SIZE};

    /// WS_EX_TOOLWINDOW: a panel window carries it (it is not a taskbar window).
    const WS_EX_TOOLWINDOW: isize = 0x0000_0080;

    /// The window with `number`, when Windows still has it. The caller passes an `HWND` it read
    /// from a live window of this process, so the wrap only has to reject a handle destroyed
    /// since (`IsWindow`).
    fn window(number: isize) -> Option<HWND> {
        if number == 0 {
            return None;
        }
        // SAFETY: wrapping an `HWND` allocates nothing and borrows nothing; the value is checked
        // by `IsWindow` before it is used.
        let window = unsafe { HWND::from_ptr(number as *mut c_void) };
        window.IsWindow().then_some(window)
    }

    /// The owner's handle value, `0` when the window has no owner.
    fn owner(child: &HWND) -> isize {
        child.GetWindowLongPtr(co::GWLP::HWNDPARENT)
    }

    pub(super) fn attach(parent_number: isize, child_number: isize) -> bool {
        let (Some(parent), Some(child)) = (window(parent_number), window(child_number)) else {
            return false;
        };
        let parent_value = parent.ptr() as isize;
        if owner(&child) == parent_value {
            return true;
        }
        // SAFETY: both are live top-level windows of this app (`window` checked `IsWindow`). The
        // value stored is an `HWND`, never a pointer into this process's memory, and Windows
        // drops the relationship when either window goes away or the owner is changed again.
        unsafe { child.SetWindowLongPtr(co::GWLP::HWNDPARENT, parent_value) };
        if owner(&child) != parent_value {
            return false;
        }
        // Once, not per frame: the window manager keeps owned windows above their owner from
        // here on. This only puts the new one into that place in the band the owner is in.
        let _ = child.SetWindowPos(HwndPlace::Hwnd(parent), POINT::new(), SIZE::new(), co::SWP::NOMOVE | co::SWP::NOSIZE | co::SWP::NOACTIVATE);
        true
    }

    pub(super) fn detach(child_number: isize) {
        let Some(child) = window(child_number) else {
            return;
        };
        if owner(&child) == 0 {
            return;
        }
        // SAFETY: as in `attach`; clearing the owner stores no handle at all.
        unsafe { child.SetWindowLongPtr(co::GWLP::HWNDPARENT, 0) };
    }

    pub(super) fn is_attached(child_number: isize) -> bool {
        window(child_number).is_some_and(|child| owner(&child) != 0)
    }

    /// See [`crate::plain_popups`].
    pub(super) fn plain_popups(titles: &[&str]) -> usize {
        let process = std::process::id();
        let mut seen = Vec::new();
        let _ = winsafe::EnumWindows(|window| {
            if window.IsWindowVisible() && window.GetWindowThreadProcessId().1 == process {
                seen.push(window.ptr() as isize);
            }
            true
        });
        let mut restyled = 0;
        for number in seen {
            let Some(window) = window(number) else { continue };
            let Ok(title) = window.GetWindowText() else { continue };
            if !titles.contains(&title.as_str()) {
                continue;
            }
            // `WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX`
            const CLASSIC: isize = 0x00C0_0000 | 0x0004_0000 | 0x0008_0000 | 0x0002_0000 | 0x0001_0000;
            const POPUP: isize = 0x8000_0000;
            let style = window.GetWindowLongPtr(co::GWLP::STYLE);
            let plain = (style & !CLASSIC) | POPUP;
            if plain == style {
                continue;
            }
            // SAFETY: a live window of this process; its style is ours to set.
            let _ = unsafe { window.SetWindowLongPtr(co::GWLP::STYLE, plain) };
            // The frame the window no longer has is given up at once, not at the next resize.
            let _ = window.SetWindowPos(HwndPlace::None, POINT::new(), SIZE::new(), co::SWP::NOMOVE | co::SWP::NOSIZE | co::SWP::NOZORDER | co::SWP::NOACTIVATE | co::SWP::FRAMECHANGED);
            restyled += 1;
        }
        restyled
    }

    /// `DwmSetWindowAttribute`, from `dwmapi`: the compositor's own answer, not a window message.
    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(hwnd: isize, attribute: u32, value: *const core::ffi::c_void, size: u32) -> i32;
    }

    /// See [`crate::round_corners`]: `DWMWA_WINDOW_CORNER_PREFERENCE` (33) set to
    /// `DWMWCP_ROUND` (2).
    pub(super) fn round_corners(titles: &[&str]) -> usize {
        let process = std::process::id();
        let mut seen = Vec::new();
        let _ = winsafe::EnumWindows(|window| {
            if window.IsWindowVisible() && window.GetWindowThreadProcessId().1 == process {
                seen.push(window.ptr() as isize);
            }
            true
        });
        let mut rounded = 0;
        for number in seen {
            let Some(window) = window(number) else { continue };
            let Ok(title) = window.GetWindowText() else { continue };
            if !titles.contains(&title.as_str()) {
                continue;
            }
            let preference: u32 = 2;
            // SAFETY: the attribute is a `u32` this call reads; the window is live and ours.
            let set = unsafe { DwmSetWindowAttribute(number, 33, (&preference as *const u32).cast(), 4) };
            if set == 0 {
                rounded += 1;
            }
        }
        rounded
    }

    /// The place the last [`strip_move_begin`] left its window, until [`strip_move_end`] takes it.
    static MOVED: std::sync::Mutex<Option<(i32, i32, i32, i32)>> = std::sync::Mutex::new(None);

    /// See [`crate::strip_move_begin`]. The window is the one under the cursor with that title
    /// (Windows has no per-viewport handle the caller could pass), and the grab point is taken
    /// once, so the strip keeps the same point under the cursor for the whole move.
    ///
    /// The move runs on *this* thread, not a thread of its own: `SetWindowPos` from another
    /// thread sends `WM_WINDOWPOSCHANGING` to the window's owner and waits for it to be handled,
    /// so a mover thread can place the window only once per frame this app draws — measured as
    /// 40 px jumps. Here each placement returns before the next millisecond.
    pub(super) fn strip_move_begin(title: &str) -> bool {
        let Some(window) = window_under_cursor(title) else {
            return false;
        };
        let (Ok(cursor), Ok(rect)) = (winsafe::GetCursorPos(), window.GetWindowRect()) else {
            return false;
        };
        let offset = (cursor.x - rect.left, cursor.y - rect.top);
        let mut placed = (rect.left, rect.top);
        while winsafe::GetAsyncKeyState(co::VK::LBUTTON) {
            if let Ok(cursor) = winsafe::GetCursorPos() {
                let at = (cursor.x - offset.0, cursor.y - offset.1);
                if at != placed {
                    // No size, no Z order, no activation: this is a move, nothing else.
                    let _ = window.SetWindowPos(
                        HwndPlace::None,
                        POINT { x: at.0, y: at.1 },
                        SIZE::new(),
                        co::SWP::NOSIZE | co::SWP::NOZORDER | co::SWP::NOACTIVATE,
                    );
                    placed = at;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        if let (Ok(mut slot), Ok(ended)) = (
            MOVED.lock(),
            window.GetWindowRect().map(|r| (r.left, r.top, r.right - r.left, r.bottom - r.top)),
        ) {
            *slot = Some(ended);
        }
        true
    }

    /// Nothing runs it elsewhere, so a move is never "active" between two of this app's frames.
    pub(super) const fn strip_move_active() -> bool {
        false
    }

    pub(super) fn strip_window_rect(title: &str) -> Option<(i32, i32, i32, i32)> {
        let window = window_under_cursor(title)?;
        let rect = window.GetWindowRect().ok()?;
        Some((rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top))
    }

    pub(super) fn strip_move_end() -> Option<(i32, i32, i32, i32)> {
        let mut slot = MOVED.lock().ok()?;
        slot.take()
    }

    /// The app's own top-level window under the desktop cursor, whose title is `title`.
    /// See [`crate::own_panels`]: the app's main window is the visible top-level of this process
    /// that is neither a tool window (the panels are) nor owned by another of them.
    pub(super) fn own_panels(titles: &[&str]) -> usize {
        let mut seen = Vec::new();
        let process = std::process::id();
        let _ = winsafe::EnumWindows(|window| {
            if window.IsWindowVisible() && window.GetWindowThreadProcessId().1 == process {
                seen.push(window.ptr() as isize);
            }
            true
        });
        let windows: Vec<HWND> = seen.into_iter().filter_map(window).collect();
        // Titles are read after the enumeration: `GetWindowText` sends `WM_GETTEXT`, which must not
        // run inside `EnumWindows` (the window's own procedure would be re-entered).
        let mut named = Vec::new();
        for window in &windows {
            if owner(window) == 0 {
                if let Ok(title) = window.GetWindowText() {
                    named.push((window.ptr() as isize, title));
                }
            }
        }
        // The main window is the candidate the app names (its title ends in the app's name) with
        // the largest area: a floating document window is unowned and no tool window either.
        let mut main = None::<(isize, i64)>;
        for (number, title) in &named {
            let Some(window) = window(*number) else { continue };
            if window.GetWindowLongPtr(co::GWLP::EXSTYLE) & WS_EX_TOOLWINDOW != 0 || titles.contains(&title.as_str()) {
                continue;
            }
            let area = window.GetWindowRect().map_or(0, |rect| {
                i64::from(rect.right - rect.left) * i64::from(rect.bottom - rect.top)
            });
            let named_main = title.contains("PhotoCraft");
            let score = area + if named_main { 1_000_000_000 } else { 0 };
            if main.is_none_or(|(_, best)| score > best) {
                main = Some((*number, score));
            }
        }
        let Some((main, _)) = main else {
            return 0;
        };
        let mut attached = 0;
        for (number, title) in named {
            if titles.contains(&title.as_str()) && attach(main, number) {
                attached += 1;
            }
        }
        attached
    }
    fn window_under_cursor(title: &str) -> Option<HWND> {
        let cursor = winsafe::GetCursorPos().ok()?;
        let under = HWND::WindowFromPoint(cursor)?;
        let top = under.GetAncestor(co::GA::ROOT)?;
        let (_, process) = top.GetWindowThreadProcessId();
        if process != std::process::id() {
            return None;
        }
        // Not the root alone: a tooltip of this app would pass the process test, so the title is
        // checked too, and only the named strip is moved.
        if top.GetWindowText().ok()? != title {
            return None;
        }
        Some(top)
    }
}

/// Nothing to attach to where neither AppKit nor the Win32 window manager is: the app keeps its
/// windows above each other through the sibling order alone.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod platform {
    pub(super) fn own_panels(_titles: &[&str]) -> usize {
        0
    }

    pub(super) fn plain_popups(_titles: &[&str]) -> usize {
        0
    }

    pub(super) fn round_corners(_titles: &[&str]) -> usize {
        0
    }

    pub(super) fn attach(_parent_number: isize, _child_number: isize) -> bool {
        false
    }

    pub(super) const fn detach(_child_number: isize) {}

    pub(super) const fn is_attached(_child_number: isize) -> bool {
        false
    }

    pub(super) const fn strip_move_begin(_title: &str) -> bool {
        false
    }

    pub(super) const fn strip_move_active() -> bool {
        false
    }

    pub(super) const fn strip_move_end() -> Option<(i32, i32, i32, i32)> {
        None
    }

    pub(super) const fn strip_window_rect(_title: &str) -> Option<(i32, i32, i32, i32)> {
        None
    }
}

#[cfg(test)]
mod tests {
    /// Off macOS and Windows (where these tests also run) there is no window manager to attach to:
    /// every entry point answers, and answers "not attached", so the caller keeps its own ordering.
    #[test]
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn nothing_attaches_without_appkit() {
        assert!(!super::attach(1, 2));
        assert!(!super::is_attached(2));
        super::detach(2);
    }

    /// Fake handles are never live windows: both platforms have to answer "no" instead of
    /// touching a window they do not own.
    #[test]
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn unknown_windows_are_not_attached() {
        assert!(!super::attach(1, 2));
        assert!(!super::is_attached(2));
        super::detach(2);
    }
}
