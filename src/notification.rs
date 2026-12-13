//! Notifications: as they arrive over D-Bus ([`Incoming`]), and as they are shown
//! once the configuration has had its say ([`Notification`]).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use zbus::zvariant::OwnedValue;

use crate::config::Config;
use crate::format::{self, Fields};
use crate::markup::{self, Link, StyleRun};
use crate::rules::Colors;

/// Auto-dismiss delay when neither the sender nor the configuration gives one.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
/// Vendor hint selecting a status icon: `success`, `info`, `warning`, `error` or `loading`.
const KIND_HINT: &str = "x-nih-notifyd-type";
/// Hints naming a stack tag, as accepted by dunst. Volume and brightness scripts written
/// for dunst or Ubuntu's notify-osd use these to update one notification in place.
const STACK_TAG_HINTS: [&str; 4] =
    ["x-dunst-stack-tag", "x-canonical-private-synchronous", "private-synchronous", "synchronous"];
/// Largest accepted side of an `image-data` image, in pixels.
const MAX_IMAGE_SIDE: i32 = 4096;
/// Pixel size asked of the icon theme; toasts show images at 40px, doubled for HiDPI.
const ICON_SIZE: u16 = 96;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Urgency {
    Low,
    #[default]
    Normal,
    Critical,
}

impl Urgency {
    pub const ALL: [Self; 3] = [Self::Low, Self::Normal, Self::Critical];

    fn from_hint(value: u8) -> Self {
        match value {
            0 => Self::Low,
            2 => Self::Critical,
            _ => Self::Normal,
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|urgency| urgency.name() == name.trim().to_ascii_lowercase())
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Normal => "normal",
            Self::Critical => "critical",
        }
    }
}

/// What happens to a notification while the focused window is fullscreen, as in dunst.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fullscreen {
    /// Shown as usual, on top of the fullscreen window.
    #[default]
    Show,
    /// Held back until the window leaves fullscreen; a toast already shown stays.
    Delay,
    /// Held back, and a toast already shown is taken off the screen until then too.
    Pushback,
}

impl Fullscreen {
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "show" => Some(Self::Show),
            "delay" => Some(Self::Delay),
            "pushback" => Some(Self::Pushback),
            _ => None,
        }
    }
}

/// Status icon shown next to the text, as in the shadcn toast `type` option.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Success,
    Info,
    Warning,
    Error,
    Loading,
}

impl Kind {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "success" => Self::Success,
            "info" => Self::Info,
            "warning" => Self::Warning,
            "error" => Self::Error,
            "loading" => Self::Loading,
            _ => return None,
        })
    }

    /// Notifications carry no status type. Unless a rule or the sender names one, derive
    /// it from what the specification does define: the category first, since it is more
    /// specific, then urgency.
    fn infer(category: Option<&str>, urgency: Urgency) -> Option<Self> {
        let from_category = category.and_then(|category| match category {
            "transfer.complete" => Some(Self::Success),
            "transfer" => Some(Self::Loading),
            "network.disconnected" | "device.removed" => Some(Self::Warning),
            _ if category.ends_with(".error") => Some(Self::Error),
            _ => None,
        });
        from_category.or(match urgency {
            Urgency::Low => Some(Self::Info),
            Urgency::Critical => Some(Self::Error),
            Urgency::Normal => None,
        })
    }
}

/// Picture attached to a notification: a contact's avatar, album art, an app icon.
#[derive(Clone, Debug, PartialEq)]
pub enum Image {
    /// Raw pixels sent inline, converted to tightly packed BGRA.
    Pixels { width: u32, height: u32, bgra: Arc<[u8]> },
    File(PathBuf),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Action {
    pub key: String,
    pub label: String,
}

/// A notification as sent: the arguments of `org.freedesktop.Notifications.Notify`,
/// with the hints that matter picked out. Rules match and modify this.
#[derive(Clone, Debug)]
pub struct Incoming {
    pub id: u32,
    pub app_name: String,
    /// Icon name, file path or `file://` URI.
    pub app_icon: String,
    /// Plain text.
    pub summary: String,
    /// May carry markup.
    pub body: String,
    pub actions: Vec<Action>,
    /// Whether the sender offers a `default` action, invoked by clicking the toast.
    pub default_action: bool,
    pub urgency: Urgency,
    pub category: Option<String>,
    pub desktop_entry: Option<String>,
    pub stack_tag: Option<String>,
    pub transient: bool,
    /// Percentage from the `value` hint.
    pub progress: Option<u8>,
    pub kind_hint: Option<Kind>,
    /// From the `image-data` or `image-path` hint; shown in preference to `app_icon`.
    pub image_hint: Option<Image>,
    /// From the deprecated `icon_data` hint; shown when nothing else is.
    pub legacy_icon: Option<Image>,
    /// Milliseconds; 0 for never, negative to let the server decide.
    pub expire_timeout: i32,
    pub received: SystemTime,
}

impl Incoming {
    #[allow(clippy::too_many_arguments)]
    pub fn from_dbus(
        id: u32,
        app_name: &str,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: &[String],
        hints: &HashMap<String, OwnedValue>,
        expire_timeout: i32,
    ) -> Self {
        let text = |key: &str| hints.get(key).and_then(|v| <&str>::try_from(v).ok());
        let flag = |key: &str| {
            let value = hints.get(key)?;
            bool::try_from(value).ok().or_else(|| u32::try_from(value).ok().map(|n| n != 0))
        };
        let pixels = |key: &str| hints.get(key).and_then(image_data);

        // Senders disagree on whether `value` is signed.
        let progress = hints.get("value").and_then(|v| {
            i32::try_from(v).ok().or_else(|| u32::try_from(v).ok().map(|value| value.min(100) as i32))
        });

        // Actions arrive as a flat list of alternating keys and labels.
        let mut default_action = false;
        let mut buttons = Vec::new();
        for pair in actions.chunks_exact(2) {
            if pair[0] == "default" {
                default_action = true;
            } else {
                buttons.push(Action { key: pair[0].clone(), label: pair[1].clone() });
            }
        }

        Self {
            id,
            app_name: app_name.to_string(),
            app_icon: app_icon.to_string(),
            summary: strip_bidi_controls(summary),
            body: strip_bidi_controls(body),
            actions: buttons,
            default_action,
            urgency: hints
                .get("urgency")
                .and_then(|v| u8::try_from(v).ok())
                .map(Urgency::from_hint)
                .unwrap_or_default(),
            category: text("category").map(str::to_string),
            desktop_entry: text("desktop-entry").map(str::to_string),
            stack_tag: STACK_TAG_HINTS
                .iter()
                .find_map(|hint| text(hint))
                .filter(|tag| !tag.is_empty())
                .map(str::to_string),
            transient: flag("transient").unwrap_or(false),
            progress: progress.map(|value| value.clamp(0, 100) as u8),
            kind_hint: text(KIND_HINT).and_then(Kind::parse),
            image_hint: pixels("image-data")
                .or_else(|| pixels("image_data"))
                .or_else(|| text("image-path").and_then(resolve))
                .or_else(|| text("image_path").and_then(resolve)),
            legacy_icon: pixels("icon_data"),
            expire_timeout,
            received: SystemTime::now(),
        }
    }

    /// Apply the configuration: per-urgency settings, then every matching rule in order,
    /// then the text formats.
    pub fn present(self, config: &Config) -> Notification {
        let modifiers = config.modifiers_for(&self);
        let urgency = modifiers.urgency.unwrap_or(self.urgency);
        let category = modifiers.set_category.clone().or(self.category);
        let app_icon = modifiers.new_icon.clone().unwrap_or(self.app_icon);

        let built_in = (urgency != Urgency::Critical).then_some(DEFAULT_TIMEOUT);
        let timeout = match modifiers.override_timeout {
            Some(forced) => forced,
            None => match self.expire_timeout {
                0 => None,
                millis if millis > 0 => Some(Duration::from_millis(millis as u64)),
                _ => modifiers.timeout.unwrap_or(built_in),
            },
        };

        let fields = Fields {
            app_name: &self.app_name,
            summary: &self.summary,
            body: &self.body,
            icon: &app_icon,
            progress: self.progress,
        };
        let title_format = modifiers.title_format.as_deref().unwrap_or(&config.title_format);
        let body_format = modifiers.body_format.as_deref().unwrap_or(&config.body_format);
        let summary = markup::to_plain(&format::expand_plain(title_format, &fields));
        let mut body = markup::parse(&format::expand_markup(body_format, &fields));

        // The order the specification gives, with the configured fallback last.
        let mut image = self
            .image_hint
            .or_else(|| resolve(&app_icon))
            .or(self.legacy_icon)
            .or_else(|| modifiers.default_icon.as_deref().and_then(resolve));
        if image.is_none() {
            // No image of its own: show the first one from the body that can be loaded,
            // in place of its alternative text.
            let from_body = body.images.iter().find_map(|body_image| {
                resolve(&body_image.source).map(|image| (image, body_image.alt.clone()))
            });
            if let Some((found, alt)) = from_body {
                image = Some(found);
                body.remove(alt);
                body.trim();
            }
        }

        Notification {
            id: self.id,
            kind: modifiers.kind.or(self.kind_hint).or_else(|| Kind::infer(category.as_deref(), urgency)),
            stack_tag: modifiers
                .set_stack_tag
                .clone()
                .or(self.stack_tag)
                .map(|tag| (self.app_name.clone(), tag)),
            app_name: self.app_name,
            icon: app_icon,
            urgency,
            category,
            desktop_entry: self.desktop_entry,
            summary,
            body: (!body.text.is_empty()).then_some(body.text),
            styles: body.styles,
            links: body.links,
            actions: self.actions,
            default_action: self.default_action,
            image,
            progress: self.progress,
            timeout,
            colors: modifiers.colors,
            transient: modifiers.set_transient.unwrap_or(self.transient),
            skip_display: modifiers.skip_display.unwrap_or(false),
            history_ignore: modifiers.history_ignore.unwrap_or(false),
            override_pause_level: modifiers.override_pause_level.unwrap_or(0),
            fullscreen: modifiers.fullscreen.unwrap_or_default(),
            script: modifiers.script,
            received: self.received,
        }
    }
}

/// A notification ready to be shown, kept in history, or handed to a script.
#[derive(Clone, Debug)]
pub struct Notification {
    pub id: u32,
    pub app_name: String,
    /// Icon name or path the sender or a rule gave, for scripts.
    pub icon: String,
    pub urgency: Urgency,
    pub category: Option<String>,
    pub desktop_entry: Option<String>,
    /// The toast's title.
    pub summary: String,
    pub body: Option<String>,
    /// Bold, italic and underlined ranges of the body.
    pub styles: Vec<StyleRun>,
    /// Clickable ranges of the body.
    pub links: Vec<Link>,
    /// Actions shown as buttons.
    pub actions: Vec<Action>,
    /// Whether clicking the toast itself invokes the `default` action.
    pub default_action: bool,
    pub kind: Option<Kind>,
    pub image: Option<Image>,
    /// Percentage shown as a progress bar.
    pub progress: Option<u8>,
    /// Sending application and tag. A notification replaces the one shown with the same pair.
    pub stack_tag: Option<(String, String)>,
    /// `None` keeps the notification until it is closed.
    pub timeout: Option<Duration>,
    /// Colors that replace the theme's for this notification.
    pub colors: Colors,
    /// Transient notifications are not kept in history.
    pub transient: bool,
    /// Never shown, only recorded.
    pub skip_display: bool,
    pub history_ignore: bool,
    /// Shown while the pause level is at or below this.
    pub override_pause_level: u32,
    pub fullscreen: Fullscreen,
    /// Program to run when the notification is shown.
    pub script: Option<String>,
    pub received: SystemTime,
}

/// Decode an `image-data` hint: `(width, height, rowstride, has_alpha, bits_per_sample, channels, data)`.
fn image_data(value: &OwnedValue) -> Option<Image> {
    type Raw = (i32, i32, i32, bool, i32, i32, Vec<u8>);
    let (width, height, rowstride, _, bits_per_sample, channels, data) =
        Raw::try_from(value.try_clone().ok()?).ok()?;
    let bgra = packed_bgra(width, height, rowstride, bits_per_sample, channels, &data)?;
    Some(Image::Pixels { width: width as u32, height: height as u32, bgra: bgra.into() })
}

/// Convert RGB or RGBA rows, possibly padded to `rowstride`, into tightly packed BGRA.
fn packed_bgra(
    width: i32,
    height: i32,
    rowstride: i32,
    bits_per_sample: i32,
    channels: i32,
    data: &[u8],
) -> Option<Vec<u8>> {
    let sides = 1..=MAX_IMAGE_SIDE;
    if !sides.contains(&width) || !sides.contains(&height) || bits_per_sample != 8 {
        return None;
    }
    if !(3..=4).contains(&channels) || rowstride < width * channels {
        return None;
    }
    let (width, height) = (width as usize, height as usize);
    let (rowstride, channels) = (rowstride as usize, channels as usize);
    // The last row need not be padded out to the full rowstride.
    if data.len() < (height - 1) * rowstride + width * channels {
        return None;
    }

    let mut bgra = Vec::with_capacity(width * height * 4);
    for row in data.chunks(rowstride).take(height) {
        for pixel in row[..width * channels].chunks_exact(channels) {
            let alpha = if channels == 4 { pixel[3] } else { u8::MAX };
            bgra.extend_from_slice(&[pixel[2], pixel[1], pixel[0], alpha]);
        }
    }
    Some(bgra)
}

/// Turn a file path, a `file://` URI or an icon theme name into an image file.
fn resolve(icon: &str) -> Option<Image> {
    if icon.is_empty() {
        return None;
    }
    let path = if let Some(uri_path) = icon.strip_prefix("file://") {
        PathBuf::from(percent_decode(uri_path))
    } else if icon.starts_with('/') {
        PathBuf::from(icon)
    } else {
        themed_icon(icon)?
    };
    path.is_file().then_some(Image::File(path))
}

/// Look an icon name up in the user's GTK icon theme, then in common fallbacks.
fn themed_icon(name: &str) -> Option<PathBuf> {
    static GTK_THEME: OnceLock<Option<String>> = OnceLock::new();
    let gtk_theme = GTK_THEME.get_or_init(freedesktop_icons::default_theme_gtk);
    gtk_theme
        .iter()
        .map(String::as_str)
        .chain(["hicolor", "Adwaita", "AdwaitaLegacy"])
        .find_map(|theme| {
            freedesktop_icons::lookup(name).with_size(ICON_SIZE).with_theme(theme).with_cache().find()
        })
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = (bytes[index] == b'%')
            .then(|| text.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(byte) => {
                decoded.push(byte);
                index += 3;
            }
            None => {
                decoded.push(bytes[index]);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// Remove Unicode bidirectional formatting characters.
///
/// Discord wraps names in isolates (U+2068 … U+2069). They are invisible, but GPUI's text
/// shaping draws a missing-glyph box for them when the font has no such glyph.
fn strip_bidi_controls(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'))
        .collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use zbus::zvariant::Value;

    pub fn hints(entries: Vec<(&str, Value<'static>)>) -> HashMap<String, OwnedValue> {
        entries.into_iter().map(|(key, value)| (key.to_string(), value.try_into().unwrap())).collect()
    }

    /// A notification from "app" titled "Title" with body "<b>Body</b>".
    pub fn incoming(actions: &[&str], hints: &HashMap<String, OwnedValue>, expire: i32) -> Incoming {
        let actions: Vec<String> = actions.iter().map(|s| s.to_string()).collect();
        Incoming::from_dbus(7, "app", "", "Title", "<b>Body</b>", &actions, hints, expire)
    }

    fn shown(actions: &[&str], hints: &HashMap<String, OwnedValue>, expire: i32) -> Notification {
        incoming(actions, hints, expire).present(&Config::default())
    }

    #[test]
    fn bidi_controls_are_stripped() {
        let summary = "\u{2068}Build Bot\u{2069} (\u{2068}#general\u{2069})";
        let incoming = Incoming::from_dbus(7, "app", "", summary, "a\u{200E}b", &[], &HashMap::new(), -1);
        assert_eq!(incoming.summary, "Build Bot (#general)");
        assert_eq!(incoming.body, "ab");
    }

    #[test]
    fn default_action_is_not_a_button() {
        let n = shown(&["default", "Open", "reply", "Reply"], &HashMap::new(), -1);
        assert!(n.default_action);
        assert_eq!(n.actions, [Action { key: "reply".into(), label: "Reply".into() }]);
        assert_eq!(n.body.as_deref(), Some("Body"));
        assert_eq!(n.summary, "Title");
    }

    #[test]
    fn timeout_follows_the_request_then_urgency() {
        let critical = hints(vec![("urgency", Value::U8(2))]);
        assert_eq!(shown(&[], &HashMap::new(), -1).timeout, Some(DEFAULT_TIMEOUT));
        assert_eq!(shown(&[], &HashMap::new(), 0).timeout, None);
        assert_eq!(shown(&[], &HashMap::new(), 1500).timeout, Some(Duration::from_millis(1500)));
        assert_eq!(shown(&[], &critical, -1).timeout, None);
        assert_eq!(shown(&[], &critical, 1500).timeout, Some(Duration::from_millis(1500)));
    }

    #[test]
    fn kind_is_inferred_from_category_then_urgency() {
        let kind = |entries| shown(&[], &hints(entries), -1).kind;
        let category = |name: &'static str| ("category", Value::from(name));
        assert_eq!(kind(vec![]), None);
        assert_eq!(kind(vec![("urgency", Value::U8(1))]), None);
        assert_eq!(kind(vec![("urgency", Value::U8(0))]), Some(Kind::Info));
        assert_eq!(kind(vec![("urgency", Value::U8(2))]), Some(Kind::Error));
        assert_eq!(kind(vec![category("transfer")]), Some(Kind::Loading));
        assert_eq!(kind(vec![category("transfer.complete")]), Some(Kind::Success));
        assert_eq!(kind(vec![category("network.disconnected")]), Some(Kind::Warning));
        assert_eq!(kind(vec![category("device.error")]), Some(Kind::Error));
        assert_eq!(kind(vec![category("im.received")]), None);
        // The category says more than the urgency does.
        let done = vec![("urgency", Value::U8(2)), category("transfer.complete")];
        assert_eq!(kind(done), Some(Kind::Success));
        // An explicit type beats anything inferred; an unknown one is ignored.
        let explicit = vec![category("device.error"), (KIND_HINT, Value::from("warning"))];
        assert_eq!(kind(explicit), Some(Kind::Warning));
        let unknown = vec![category("device.error"), (KIND_HINT, Value::from("sparkly"))];
        assert_eq!(kind(unknown), Some(Kind::Error));
    }

    #[test]
    fn stack_tag_is_read_from_any_known_hint_and_scoped_to_the_app() {
        for hint in STACK_TAG_HINTS {
            let n = shown(&[], &hints(vec![(hint, Value::from("volume"))]), -1);
            assert_eq!(n.stack_tag, Some(("app".to_string(), "volume".to_string())));
        }
        assert_eq!(shown(&[], &HashMap::new(), -1).stack_tag, None);
        let empty = hints(vec![("x-dunst-stack-tag", Value::from(""))]);
        assert_eq!(shown(&[], &empty, -1).stack_tag, None);
    }

    #[test]
    fn progress_accepts_signed_and_unsigned_values_and_is_clamped() {
        let progress = |value| incoming(&[], &hints(vec![("value", value)]), -1).progress;
        assert_eq!(progress(Value::I32(42)), Some(42));
        assert_eq!(progress(Value::U32(42)), Some(42));
        assert_eq!(progress(Value::I32(-5)), Some(0));
        assert_eq!(progress(Value::I32(250)), Some(100));
        assert_eq!(progress(Value::U32(u32::MAX)), Some(100));
        assert_eq!(incoming(&[], &HashMap::new(), -1).progress, None);
    }

    #[test]
    fn hints_describing_the_notification_are_kept_for_rules() {
        let n = incoming(
            &[],
            &hints(vec![
                ("urgency", Value::U8(0)),
                ("category", Value::from("im.received")),
                ("desktop-entry", Value::from("org.example.Chat")),
                ("transient", Value::Bool(true)),
            ]),
            -1,
        );
        assert_eq!(n.urgency, Urgency::Low);
        assert_eq!(n.category.as_deref(), Some("im.received"));
        assert_eq!(n.desktop_entry.as_deref(), Some("org.example.Chat"));
        assert!(n.transient);
        // Some senders give the flag as a number.
        assert!(incoming(&[], &hints(vec![("transient", Value::U32(1))]), -1).transient);
        assert!(!incoming(&[], &HashMap::new(), -1).transient);
    }

    #[test]
    fn image_data_hint_is_decoded() {
        // 2x1 RGB with one byte of row padding.
        let raw = (2i32, 1i32, 7i32, false, 8i32, 3i32, vec![1u8, 2, 3, 4, 5, 6, 0]);
        let n = shown(&[], &hints(vec![("image-data", Value::from(raw))]), -1);
        let bgra: Arc<[u8]> = vec![3, 2, 1, 255, 6, 5, 4, 255].into();
        assert_eq!(n.image, Some(Image::Pixels { width: 2, height: 1, bgra }));
    }

    #[test]
    fn body_image_is_used_when_the_notification_has_no_other() {
        let file = std::env::temp_dir().join(format!("nih-notifyd-test-{}.png", std::process::id()));
        std::fs::write(&file, b"not really a png").unwrap();
        let body = format!("<img src=\"file://{}\" alt=\"avatar\"/> <b>hello</b>", file.display());
        let notify = |hints: &HashMap<String, OwnedValue>| {
            Incoming::from_dbus(1, "app", "", "Title", &body, &[], hints, -1).present(&Config::default())
        };

        let n = notify(&HashMap::new());
        assert_eq!(n.image, Some(Image::File(file.clone())));
        assert_eq!(n.body.as_deref(), Some("hello"));
        assert_eq!(n.styles.len(), 1);
        assert_eq!(n.styles[0].range, 0..5);

        // An image sent with the notification wins; the body keeps the alternative text.
        let raw = (1i32, 1i32, 3i32, false, 8i32, 3i32, vec![1u8, 2, 3]);
        let n = notify(&hints(vec![("image-data", Value::from(raw))]));
        assert!(matches!(n.image, Some(Image::Pixels { .. })));
        assert_eq!(n.body.as_deref(), Some("avatar hello"));

        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn body_image_that_cannot_be_loaded_shows_its_alternative_text() {
        let body = "<img src=\"https://x.test/a.png\" alt=\"remote\"/> and <img src=\"/no/such/file.png\" alt=\"missing\"/>";
        let n = Incoming::from_dbus(1, "app", "", "Title", body, &[], &HashMap::new(), -1)
            .present(&Config::default());
        assert_eq!(n.image, None);
        assert_eq!(n.body.as_deref(), Some("remote and missing"));
    }

    #[test]
    fn padded_rows_are_packed_and_channels_swapped() {
        // 1x2 RGBA, rowstride 6, last row unpadded.
        let data = [10, 20, 30, 40, 0, 0, 50, 60, 70, 80];
        assert_eq!(packed_bgra(1, 2, 6, 8, 4, &data), Some(vec![30, 20, 10, 40, 70, 60, 50, 80]));
    }

    #[test]
    fn malformed_image_data_is_rejected() {
        assert_eq!(packed_bgra(2, 2, 6, 8, 3, &[0; 5]), None); // too short
        assert_eq!(packed_bgra(2, 1, 4, 8, 3, &[0; 6]), None); // rowstride below width
        assert_eq!(packed_bgra(0, 1, 0, 8, 3, &[]), None);
        assert_eq!(packed_bgra(1, 1, 3, 16, 3, &[0; 6]), None);
        assert_eq!(packed_bgra(MAX_IMAGE_SIDE + 1, 1, i32::MAX, 8, 4, &[]), None);
    }

    #[test]
    fn file_uris_are_decoded() {
        assert_eq!(percent_decode("/tmp/a%20b%C3%A9.png"), "/tmp/a bé.png");
        assert_eq!(percent_decode("/tmp/100%.png"), "/tmp/100%.png");
    }
}
