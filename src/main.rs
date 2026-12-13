//! shadcn-styled notification toasts for X11, rendered with GPUI.

mod stack;
mod theme;
mod toaster;

use std::borrow::Cow;
use std::time::Duration;

use gpui::{
    App, AssetSource, Bounds, SharedString, WindowBackgroundAppearance, WindowBounds, WindowKind,
    WindowOptions, point, prelude::*, px, size,
};
use gpui_platform::application;
use x11rb::protocol::xproto::ConnectionExt;

use theme::Theme;
use toaster::{ToastAction, ToastSpec, Toaster};

/// Distance between the stack and the screen edges.
const SCREEN_MARGIN: f32 = 16.;

struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(match path {
            "icons/x.svg" => Some(Cow::Borrowed(include_bytes!("../assets/icons/x.svg"))),
            _ => None,
        })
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

fn demo_toasts(timeout: Option<Duration>) -> Vec<ToastSpec> {
    let action = |key: &'static str, label: &'static str| ToastAction {
        key: key.into(),
        label: label.into(),
    };
    vec![
        ToastSpec {
            title: "Event created".into(),
            description: Some("Sunday, December 3 at 9:00 AM".into()),
            actions: vec![action("undo", "Undo")],
            timeout,
        },
        ToastSpec {
            title: "Build finished".into(),
            description: Some(
                "shadunst compiled in 6.86s with no warnings. Longer descriptions wrap onto \
                 several lines and the toast grows to fit them."
                    .into(),
            ),
            actions: vec![],
            timeout,
        },
        ToastSpec {
            title: "Incoming call".into(),
            description: Some("Ada Lovelace".into()),
            actions: vec![action("decline", "Decline"), action("answer", "Answer")],
            timeout,
        },
        ToastSpec {
            title: "Battery low".into(),
            description: None,
            actions: vec![],
            timeout,
        },
    ]
}

fn main() {
    if !compositor_running() {
        eprintln!(
            "shadunst: no compositor found. Start one (for example picom); \
             without it the transparent parts of the toasts are drawn black."
        );
    }
    let theme = match std::env::var("SHADUNST_THEME").as_deref() {
        Ok("light") => Theme::light(),
        _ => Theme::dark(),
    };
    // Seconds before a demo toast dismisses itself; 0 keeps them until closed.
    let timeout = match std::env::var("SHADUNST_TIMEOUT").ok().and_then(|s| s.parse::<u64>().ok()) {
        Some(0) => None,
        Some(seconds) => Some(Duration::from_secs(seconds)),
        None => Some(Duration::from_secs(5)),
    };

    application().with_assets(Assets).run(move |cx: &mut App| {
        let Some(display) = cx.primary_display() else {
            eprintln!("shadunst: no display");
            cx.quit();
            return;
        };
        let window_size = size(px(stack::WIDTH + 2. * toaster::MARGIN_X), px(1.));
        let origin = display.bounds().top_right()
            + point(
                -(window_size.width + px(SCREEN_MARGIN - toaster::MARGIN_X)),
                px(SCREEN_MARGIN - toaster::MARGIN_TOP),
            );

        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds { origin, size: window_size })),
                display_id: Some(display.id()),
                titlebar: None,
                window_background: WindowBackgroundAppearance::Transparent,
                focus: false,
                show: true,
                kind: WindowKind::PopUp,
                is_movable: false,
                ..Default::default()
            },
            move |window, cx| {
                cx.new(|cx| {
                    let mut toaster = Toaster::new(theme, 1.);
                    toaster.quit_when_empty = true;
                    let mut toasts = demo_toasts(timeout).into_iter();
                    if let Some(first) = toasts.next() {
                        toaster.add(first, window, cx);
                    }
                    cx.spawn_in(window, async move |this, cx| {
                        for spec in toasts {
                            cx.background_executor().timer(Duration::from_millis(1200)).await;
                            this.update_in(cx, |this, window, cx| {
                                this.add(spec, window, cx);
                            })
                            .ok();
                        }
                    })
                    .detach();
                    toaster
                })
            },
        )
        .detach_and_log_err(cx);
    });
}
