//! Opening the toast window: where on screen, and with which font and theme.

use async_channel::Sender;
use gpui_kit::{
    App, AsyncApp, Bounds, Font, FontStyle, FontWeight, SharedString, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowKind, WindowOptions, font, point, prelude::*, px,
};
use gpuicn::theme::UiTheme;
use x11rb::connection::Connection;

use crate::config::Config;
use crate::corner::Corner;
use crate::daemon::Command;
use crate::notification::Notification;
use crate::struts::{self, Insets};
use crate::toaster::{self, Toaster};

/// Open the toast window showing a first notification.
///
/// The configuration is read each time, so a reload takes effect with the next window.
pub async fn open(
    cx: &mut AsyncApp,
    notification: Notification,
    config: &Config,
    commands: Sender<Command>,
) -> Option<WindowHandle<Toaster>> {
    let corner = config.corner;
    let idle_threshold = config.idle_threshold;
    let options = cx.update(|cx| {
        // The components read the theme from the app; the font is chosen from what is
        // installed, so it can only be picked here.
        let mut theme = config.palette.clone();
        theme.fonts.body = choose_font(cx, config.font.as_deref());
        if *UiTheme::read(cx) != theme {
            UiTheme::set(cx, theme);
        }
        options(cx, corner, config.margin)
    });
    let Some(options) = options else {
        eprintln!("nih-notifyd: no display to show notifications on");
        return None;
    };
    let opened = cx
        .open_window(options, move |window, cx| {
            cx.new(|cx| {
                let mut toaster = Toaster::new(corner, idle_threshold, commands);
                toaster.add(notification, window, cx);
                toaster
            })
        })
        .await;
    opened.inspect_err(|error| eprintln!("nih-notifyd: failed to open window: {error}")).ok()
}

/// Width of the X screen in device pixels.
fn x11_screen_width() -> Option<f32> {
    let (connection, screen) = x11rb::connect(None).ok()?;
    Some(f32::from(connection.setup().roots[screen].width_in_pixels))
}

/// Place the toast window in a corner of the screen, so that the stack ends up `margin`
/// away from the screen's edges, or from the bars along them.
fn options(cx: &App, corner: Corner, margin: Insets) -> Option<WindowOptions> {
    let display = cx.primary_display()?;
    let screen = display.bounds();
    let window_size = toaster::window_size();

    // Bars are measured in device pixels; GPUI's display is the whole X screen in logical ones.
    let bars = struts::reserved_on_screen();
    let scale = x11_screen_width().map_or(1., |width| width / f32::from(screen.size.width));
    // The window already keeps the stack `EDGE_MARGIN` inside its own edges.
    let inset = |bar: f32, margin: f32| px(bar / scale + margin - toaster::EDGE_MARGIN);
    let origin = point(
        if corner.is_left() {
            screen.left() + inset(bars.left, margin.left)
        } else {
            screen.right() - window_size.width - inset(bars.right, margin.right)
        },
        if corner.is_bottom() {
            screen.bottom() - window_size.height - inset(bars.bottom, margin.bottom)
        } else {
            screen.top() + inset(bars.top, margin.top)
        },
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
        // WM_CLASS, so compositor rules can match `class_g = 'nih-notifyd'`.
        app_id: Some("nih-notifyd".into()),
        // The window never takes focus, so GPUI counts it as inactive and would cap
        // animations that no input drives (stack expand, enter, exit) at about 30 fps.
        inactive_frame_interval: None,
        ..Default::default()
    })
}

/// Pick the font for toast text: the configured one if installed, otherwise Geist (the
/// shadcn/ui typeface, or its Nerd Font build), otherwise the system UI font, unless it
/// cannot render bold and italic.
///
/// GPUI sees a variable font as a single face per file, so a family shipped that way
/// (Adwaita Sans, for one) draws bold text at regular weight. In that case fall back to the
/// first installed family that has separate bold and italic faces, and failing that to the
/// Geist gpuicn bundles, which has no italic.
fn choose_font(cx: &App, configured: Option<&str>) -> SharedString {
    const SYSTEM: &str = ".SystemUIFont";
    /// Loaded from gpuicn at startup, so always there.
    const BUNDLED: &str = "Geist";
    /// Nerd Fonts only patches Geist Mono; its Propo build has proportional spacing.
    const PREFERRED: [&str; 3] = ["Geist", "GeistMono Nerd Font Propo", "GeistMono Nerd Font"];
    const FALLBACKS: [&str; 5] = ["Inter", "Noto Sans", "Cantarell", "DejaVu Sans", "Liberation Sans"];

    let text_system = cx.text_system();
    let installed = text_system.all_font_names();
    if let Some(family) = configured {
        if installed.iter().any(|name| name == family) {
            return family.to_string().into();
        }
        eprintln!("nih-notifyd: font {family:?} is not installed, using the default");
    }

    let has_styles = |family: &str| {
        let regular = font(family.to_string());
        let bold = Font { weight: FontWeight::BOLD, ..regular.clone() };
        let italic = Font { style: FontStyle::Italic, ..regular.clone() };
        let regular = text_system.resolve_font(&regular);
        regular != text_system.resolve_font(&bold) && regular != text_system.resolve_font(&italic)
    };
    let usable = |family: &&str| installed.iter().any(|name| name == family) && has_styles(family);
    if let Some(family) = PREFERRED.into_iter().find(usable) {
        return family.into();
    }
    if has_styles(SYSTEM) {
        return SYSTEM.into();
    }
    FALLBACKS.into_iter().find(usable).unwrap_or(BUNDLED).into()
}
