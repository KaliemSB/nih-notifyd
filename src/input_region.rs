//! Limits which part of the toast window receives pointer input.
//!
//! The window is larger than the stack it shows, to leave room for the stack to
//! expand and for toasts to animate. Without this, its transparent parts would
//! swallow clicks meant for whatever is underneath.

use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use x11rb::connection::Connection;
use x11rb::protocol::shape::{self, ConnectionExt};
use x11rb::protocol::xproto::{ClipOrdering, Rectangle};
use x11rb::rust_connection::RustConnection;

pub struct InputRegion {
    connection: RustConnection,
    window: u32,
    /// The rectangle last applied: x, y, width, height.
    current: Option<(i16, i16, u16, u16)>,
}

impl InputRegion {
    /// `None` if the window is not an X11 window or the X server cannot be reached.
    pub fn for_window(window: &Window) -> Option<Self> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let window = match handle.as_raw() {
            RawWindowHandle::Xcb(handle) => handle.window.get(),
            RawWindowHandle::Xlib(handle) => handle.window as u32,
            _ => return None,
        };
        let (connection, _) = x11rb::connect(None).ok()?;
        Some(Self { connection, window, current: None })
    }

    /// Make only this rectangle of the window, in device pixels, react to the pointer.
    pub fn set(&mut self, x: f32, y: f32, width: f32, height: f32) {
        let wanted = (
            x.round() as i16,
            y.round() as i16,
            width.round().max(0.) as u16,
            height.round().max(0.) as u16,
        );
        if self.current == Some(wanted) {
            return;
        }
        let (x, y, width, height) = wanted;
        let rectangle = Rectangle { x, y, width, height };
        let sent = self
            .connection
            .shape_rectangles(
                shape::SO::SET,
                shape::SK::INPUT,
                ClipOrdering::UNSORTED,
                self.window,
                0,
                0,
                &[rectangle],
            )
            .is_ok()
            && self.connection.flush().is_ok();
        if sent {
            self.current = Some(wanted);
        }
    }
}
