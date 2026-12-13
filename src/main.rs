//! shadcn-styled desktop notifications for X11, rendered with GPUI.

mod dbus;
mod markup;
mod notification;
mod stack;
mod theme;
mod toaster;

use std::borrow::Cow;
use std::time::Duration;

use async_channel::Sender;
use gpui::{
    App, AssetSource, AsyncApp, Bounds, Font, FontStyle, FontWeight, QuitMode, SharedString,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions, font, point,
    prelude::*, px, size,
};
use gpui_platform::application;
use x11rb::protocol::xproto::ConnectionExt;

use dbus::{Event, Request};
use notification::{Action, Kind, Notification};
use theme::Theme;
use toaster::Toaster;

/// Distance between the stack and the screen edges.
const SCREEN_MARGIN: f32 = 16.;

struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        macro_rules! icons {
            ($($name:literal),*) => {
                match path {
                    $(concat!("icons/", $name, ".svg") => {
                        Some(&include_bytes!(concat!("../assets/icons/", $name, ".svg"))[..])
                    })*
                    _ => None,
                }
            };
        }
        let bytes = icons!("x", "circle-check", "info", "triangle-alert", "octagon-x", "loader-circle");
        Ok(bytes.map(Cow::Borrowed))
    }

    fn list(&self, _: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

/// Whether a compositing manager (picom, ...) runs on the default X screen.
/// shadunst needs one: rounded corners, the stack and the shadow rely on transparency.
fn compositor_running() -> bool {
    let check = || -> Result<bool, Box<dyn std::error::Error>> {
        let (connection, screen) = x11rb::connect(None)?;
        let atom = connection
            .intern_atom(false, format!("_NET_WM_CM_S{screen}").as_bytes())?
            .reply()?
            .atom;
        Ok(connection.get_selection_owner(atom)?.reply()?.owner != x11rb::NONE)
    };
    check().unwrap_or(false)
}

/// Place the toast window in the top-right corner of the primary display.
fn window_options(cx: &App) -> Option<WindowOptions> {
    let display = cx.primary_display()?;
    // The window is resized to fit the stack on its first frame.
    let window_size = size(px(stack::WIDTH + 2. * toaster::MARGIN_X), px(1.));
    let origin = display.bounds().top_right()
        + point(
            -(window_size.width + px(SCREEN_MARGIN - toaster::MARGIN_X)),
            px(SCREEN_MARGIN - toaster::MARGIN_TOP),
        );
    Some(WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds { origin, size: window_size })),
        display_id: Some(display.id()),
        titlebar: None,
        window_background: WindowBackgroundAppearance::Transparent,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        ..Default::default()
    })
}

/// Pick the font for toast text: `SHADUNST_FONT` if set, otherwise the system UI font,
/// unless it cannot render bold and italic.
///
/// GPUI sees a variable font as a single face per file, so a family shipped that way
/// (Adwaita Sans, for one) draws bold text at regular weight. In that case fall back to the
/// first installed family that has separate bold and italic faces.
fn choose_font(cx: &App) -> SharedString {
    const SYSTEM: &str = ".SystemUIFont";
    const FALLBACKS: [&str; 6] =
        ["Geist", "Inter", "Noto Sans", "Cantarell", "DejaVu Sans", "Liberation Sans"];

    let text_system = cx.text_system();
    let installed = text_system.all_font_names();
    if let Ok(family) = std::env::var("SHADUNST_FONT") {
        if installed.contains(&family) {
            return family.into();
        }
        eprintln!("shadunst: font {family:?} is not installed, using the default");
    }

    let has_styles = |family: &str| {
        let regular = font(family.to_string());
        let bold = Font { weight: FontWeight::BOLD, ..regular.clone() };
        let italic = Font { style: FontStyle::Italic, ..regular.clone() };
        let regular = text_system.resolve_font(&regular);
        regular != text_system.resolve_font(&bold) && regular != text_system.resolve_font(&italic)
    };
    if has_styles(SYSTEM) {
        return SYSTEM.into();
    }
    FALLBACKS
        .into_iter()
        .find(|family| installed.iter().any(|name| name == family) && has_styles(family))
        .unwrap_or(SYSTEM)
        .into()
}

/// Open the toast window showing a first notification.
async fn open_window(
    cx: &mut AsyncApp,
    notification: Notification,
    theme: Theme,
    font_family: SharedString,
    events: Sender<Event>,
) -> Option<WindowHandle<Toaster>> {
    let Some(options) = cx.update(|cx| window_options(cx)) else {
        eprintln!("shadunst: no display to show notifications on");
        return None;
    };
    let opened = cx
        .open_window(options, move |window, cx| {
            cx.new(|cx| {
                let mut toaster = Toaster::new(theme, font_family, events);
                toaster.add(notification, window, cx);
                toaster
            })
        })
        .await;
    opened.inspect_err(|error| eprintln!("shadunst: failed to open window: {error}")).ok()
}

/// Sample notifications for `--demo`, exercising each part of a toast.
fn demo_notifications() -> Vec<Notification> {
    let base = |id: u32, summary: &str, body: Option<&str>| Notification {
        id,
        summary: summary.into(),
        body: body.map(Into::into),
        styles: Vec::new(),
        links: Vec::new(),
        actions: Vec::new(),
        default_action: false,
        kind: None,
        image: None,
        progress: None,
        stack_tag: None,
        timeout: None,
    };
    let action = |key: &str, label: &str| Action { key: key.into(), label: label.into() };
    vec![
        Notification {
            actions: vec![action("undo", "Undo")],
            ..base(1, "Event created", Some("Sunday, December 3 at 9:00 AM"))
        },
        Notification {
            kind: Some(Kind::Success),
            ..base(
                2,
                "Build finished",
                Some(
                    "Compiled with no warnings. Longer descriptions wrap onto several lines \
                     and the toast grows to fit them.",
                ),
            )
        },
        Notification {
            actions: vec![action("decline", "Decline"), action("answer", "Answer")],
            ..base(3, "Incoming call", Some("Ada Lovelace"))
        },
        Notification { kind: Some(Kind::Loading), progress: Some(62), ..base(4, "Uploading…", None) },
        Notification { kind: Some(Kind::Error), ..base(5, "Battery low", None) },
    ]
}

fn main() {
    let demo = std::env::args().any(|argument| argument == "--demo");
    let theme = match std::env::var("SHADUNST_THEME").as_deref() {
        Ok("light") => Theme::light(),
        _ => Theme::dark(),
    };
    if !compositor_running() {
        eprintln!(
            "shadunst: no compositor found. Start one (for example picom); \
             without it the transparent parts of the toasts are drawn black."
        );
    }

    let (requests, incoming) = async_channel::unbounded::<Request>();
    let (events, outgoing) = async_channel::unbounded::<Event>();

    // Without windows most of the time, the app must not quit when the last one closes.
    application().with_assets(Assets).with_quit_mode(QuitMode::Explicit).run(move |cx: &mut App| {
        if demo {
            cx.spawn(async move |cx| {
                for notification in demo_notifications() {
                    requests.send(Request::Notify(notification)).await.ok();
                    cx.background_executor().timer(Duration::from_millis(1200)).await;
                }
                // Stand in for the D-Bus side: report what would have been sent as signals.
                while let Ok(event) = outgoing.recv().await {
                    match event {
                        Event::Closed { id, reason } => println!("closed: id={id} reason={reason:?}"),
                        Event::ActionInvoked { id, key } => println!("action: id={id} key={key}"),
                    }
                }
            })
            .detach();
        } else {
            cx.background_executor()
                .spawn(async move {
                    if let Err(error) = dbus::serve(requests, outgoing).await {
                        eprintln!("shadunst: cannot serve notifications on the session bus: {error}");
                        std::process::exit(1);
                    }
                })
                .detach();
        }

        let font_family = choose_font(cx);

        // The window only exists while there are toasts; it closes itself when the last one goes.
        cx.spawn(async move |cx| {
            let mut window: Option<WindowHandle<Toaster>> = None;
            while let Ok(request) = incoming.recv().await {
                let mut request = Some(request);
                if let Some(handle) = window {
                    let delivered = handle.update(cx, |toaster, window, cx| {
                        if let Some(request) = request.take() {
                            toaster.handle(request, window, cx);
                        }
                    });
                    if delivered.is_err() {
                        window = None;
                    }
                }
                // Closing a notification that is no longer shown needs no window.
                if let Some(Request::Notify(notification)) = request {
                    window =
                        open_window(cx, notification, theme, font_family.clone(), events.clone()).await;
                }
            }
        })
        .detach();
    });
}
