//! Limits which part of the toast window receives pointer input.
//!
//! The window is larger than the stack it shows, to leave room for the stack to
//! expand and for toasts to animate. Without this, its transparent parts would
//! swallow clicks meant for whatever is underneath.

use gpui_kit::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use x11rb::connection::Connection;
use x11rb::protocol::shape::{self, ConnectionExt};
use x11rb::protocol::xproto::{AtomEnum, ClipOrdering, ConnectionExt as _, PropMode, Rectangle};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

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
        disable_compositor_shadow(&connection, window);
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

/// Ask picom not to draw its own shadow around the window.
///
/// The compositor shadows the whole window rectangle, which is mostly transparent, so the
/// shadow shows as a faint box around the stack. Toasts draw their own shadow instead.
///
/// picom only reads this property when its config has no `rules` block. With `rules`, the
/// user needs `match = "class_g = 'nih-notifyd'"; shadow = false;`: GPUI maps the window
/// before this runs, and picom evaluates rules at map time, so a rule on this property
/// does not match.
fn disable_compositor_shadow(connection: &RustConnection, window: u32) {
    let Ok(Ok(atom)) = connection.intern_atom(false, b"_COMPTON_SHADOW").map(|c| c.reply()) else {
        return;
    };
    let _ = connection.change_property32(
        PropMode::REPLACE,
        window,
        atom.atom,
        AtomEnum::CARDINAL,
        &[0],
    );
    let _ = connection.flush();
}
