//! A press outside the board when its window never got the keyboard. Windows
//! refuses the foreground to a process the user has not just clicked, and then
//! no focus is lost that could close the board.

#[cfg(any(windows, target_os = "macos"))]
pub use os::pointer;

/// Watches the mouse button from one poll to the next.
#[derive(Debug, Default)]
pub struct Outside {
    was_down: bool,
}

impl Outside {
    /// Starts over for a new opening. A button that is down belongs to the
    /// click that opened the board.
    pub fn opened(&mut self) {
        self.was_down = true;
    }

    /// True when a button went down since the last poll, off the window.
    /// `at` is the pointer and `rect` the window, in the same units.
    pub fn poll(&mut self, down: bool, at: (f64, f64), rect: (f64, f64, f64, f64)) -> bool {
        let pressed = down && !self.was_down;
        self.was_down = down;
        let (x, y, w, h) = rect;
        let inside = at.0 >= x && at.0 < x + w && at.1 >= y && at.1 < y + h;
        pressed && !inside
    }
}

/// A mouse button down, and where the pointer is in the desktop: physical
/// pixels on Windows, points on macOS.
#[cfg(windows)]
mod os {
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetAsyncKeyState(key: i32) -> i16;
        fn GetCursorPos(p: *mut Point) -> i32;
    }

    pub fn pointer() -> Option<(bool, (f64, f64))> {
        let mut p = Point { x: 0, y: 0 };
        // SAFETY: plain queries; `p` outlives the call.
        unsafe {
            if GetCursorPos(&mut p) == 0 {
                return None;
            }
            // The left, right and middle buttons: down now, or pressed since
            // the last look.
            let down = [1, 2, 4].map(|k| GetAsyncKeyState(k) & (0x8000u16 as i16 | 1) != 0).contains(&true);
            Some((down, (p.x as f64, p.y as f64)))
        }
    }
}

#[cfg(target_os = "macos")]
mod os {
    use std::ffi::c_void;

    #[repr(C)]
    struct Point {
        x: f64,
        y: f64,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
        fn CGEventCreate(source: *const c_void) -> *mut c_void;
        fn CGEventGetLocation(event: *mut c_void) -> Point;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(o: *const c_void);
    }

    pub fn pointer() -> Option<(bool, (f64, f64))> {
        // SAFETY: the event is ours, checked, and released after its one use.
        unsafe {
            let e = CGEventCreate(std::ptr::null());
            if e.is_null() {
                return None;
            }
            let p = CGEventGetLocation(e);
            CFRelease(e);
            // 0: the state of the whole session; left, right, middle.
            let down = (0..3).any(|b| CGEventSourceButtonState(0, b));
            Some((down, (p.x, p.y)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: (f64, f64, f64, f64) = (100.0, 100.0, 50.0, 50.0);

    #[test]
    fn a_press_off_the_window_counts_once() {
        let mut o = Outside::default();
        assert!(!o.poll(false, (0.0, 0.0), WINDOW));
        assert!(o.poll(true, (0.0, 0.0), WINDOW));
        assert!(!o.poll(true, (0.0, 0.0), WINDOW));
        assert!(!o.poll(false, (0.0, 0.0), WINDOW));
        assert!(!o.poll(true, (120.0, 120.0), WINDOW));
        // Dragging out of the window is not a press outside it.
        assert!(!o.poll(true, (0.0, 0.0), WINDOW));
    }

    #[test]
    fn the_click_that_opened_the_board_does_not_close_it() {
        let mut o = Outside::default();
        o.opened();
        assert!(!o.poll(true, (0.0, 0.0), WINDOW));
        assert!(!o.poll(false, (0.0, 0.0), WINDOW));
        assert!(o.poll(true, (0.0, 0.0), WINDOW));
    }
}
