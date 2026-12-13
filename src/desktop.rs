//! What the desktop around the toasts is doing: whether the focused window is fullscreen,
//! and how long the user has been away from mouse and keyboard.

use std::error::Error;
use std::sync::OnceLock;
use std::time::Duration;

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::screensaver::ConnectionExt as _;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, Window,
};
use x11rb::rust_connection::RustConnection;

/// How long it has been since the last mouse or keyboard input, from the X server's
/// screen saver extension. `None` when it cannot be told.
pub fn idle_time() -> Option<Duration> {
    // One connection for the daemon's lifetime: this is asked every second while away.
    static CONNECTION: OnceLock<Option<(RustConnection, Window)>> = OnceLock::new();
    let (connection, root) = CONNECTION
        .get_or_init(|| {
            let (connection, screen) = x11rb::connect(None).ok()?;
            let root = connection.setup().roots[screen].root;
            Some((connection, root))
        })
        .as_ref()?;
    let info = connection.screensaver_query_info(*root).ok()?.reply().ok()?;
    Some(Duration::from_millis(info.ms_since_user_input.into()))
}

/// Call `changed` with whether the focused window is fullscreen: once at the start, then
/// each time that changes. Runs on a thread of its own until the X connection fails.
pub fn watch_fullscreen(changed: impl Fn(bool) + Send + 'static) {
    let spawned = std::thread::Builder::new().name("fullscreen".into()).spawn(move || {
        if let Err(error) = watch(&changed) {
            eprintln!("nih-notifyd: stopped watching for fullscreen windows: {error}");
        }
    });
    if let Err(error) = spawned {
        eprintln!("nih-notifyd: cannot watch for fullscreen windows: {error}");
    }
}

fn watch(changed: &dyn Fn(bool)) -> Result<(), Box<dyn Error>> {
    let (connection, screen) = x11rb::connect(None)?;
    let root = connection.setup().roots[screen].root;
    let atom = |name: &str| -> Result<Atom, Box<dyn Error>> {
        Ok(connection.intern_atom(false, name.as_bytes())?.reply()?.atom)
    };
    let active_window = atom("_NET_ACTIVE_WINDOW")?;
    let state = atom("_NET_WM_STATE")?;
    let fullscreen = atom("_NET_WM_STATE_FULLSCREEN")?;

    // The window manager announces focus changes on the root window, and fullscreen on
    // the focused window itself.
    let properties = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    connection.change_window_attributes(root, &properties)?.check()?;

    let mut watched = x11rb::NONE;
    let mut reported = None;
    loop {
        let focused = connection
            .get_property(false, root, active_window, AtomEnum::WINDOW, 0, 1)?
            .reply()?
            .value32()
            .and_then(|mut windows| windows.next())
            .unwrap_or(x11rb::NONE);
        if focused != watched {
            // Either window may be gone already; that error is of no interest.
            if watched != x11rb::NONE {
                let quiet = ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT);
                connection.change_window_attributes(watched, &quiet)?.ignore_error();
            }
            if focused != x11rb::NONE {
                connection.change_window_attributes(focused, &properties)?.ignore_error();
            }
            watched = focused;
        }

        let is_fullscreen = focused != x11rb::NONE
            && connection
                .get_property(false, focused, state, AtomEnum::ATOM, 0, 64)?
                .reply()
                .ok()
                .and_then(|reply| reply.value32().map(|mut states| states.any(|s| s == fullscreen)))
                .unwrap_or(false);
        if reported != Some(is_fullscreen) {
            reported = Some(is_fullscreen);
            changed(is_fullscreen);
        }

        // Sleep until focus moves or the focused window's state changes.
        loop {
            if let Event::PropertyNotify(event) = connection.wait_for_event()? {
                let focus_moved = event.window == root && event.atom == active_window;
                let state_changed = event.window == watched && event.atom == state;
                if focus_moved || state_changed {
                    break;
                }
            }
        }
    }
}
