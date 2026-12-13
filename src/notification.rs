//! A desktop notification as received over D-Bus, reduced to what a toast shows.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use zbus::zvariant::OwnedValue;

use crate::markup::{self, Link, StyleRun};

/// Auto-dismiss delay when the sender leaves it up to the server.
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
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "success" => Self::Success,
            "info" => Self::Info,
            "warning" => Self::Warning,
            "error" => Self::Error,
            "loading" => Self::Loading,
            _ => return None,
        })
    }

    /// Notifications carry no status type. Senders that know about nih-notifyd name one
    /// with the `x-nih-notifyd-type` hint. For all others, derive one from what the
    /// specification does define: the `category` hint first, since it is more specific,
    /// then urgency.
    fn infer(hint: Option<&str>, category: Option<&str>, urgency: Option<u8>) -> Option<Self> {
        if let Some(kind) = hint.and_then(Self::parse) {
            return Some(kind);
        }
        let from_category = category.and_then(|category| match category {
            "transfer.complete" => Some(Self::Success),
            "transfer" => Some(Self::Loading),
            "network.disconnected" | "device.removed" => Some(Self::Warning),
            _ if category.ends_with(".error") => Some(Self::Error),
            _ => None,
        });
        from_category.or(match urgency {
            Some(0) => Some(Self::Info),
            Some(2) => Some(Self::Error),
            _ => None,
        })
    }
}

/// Picture attached to a notification: a contact's avatar, album art, an app icon.
#[derive(Clone, Debug, PartialEq)]
pub enum Image {
    /// Raw pixels sent inline, converted to tightly packed BGRA.
    Pixels { width: u32, height: u32, bgra: Vec<u8> },
    File(PathBuf),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Action {
    pub key: String,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct Notification {
    pub id: u32,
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
    /// Percentage from the `value` hint, shown as a progress bar.
    pub progress: Option<u8>,
    /// Sending application and tag. A notification replaces the one shown with the same pair.
    pub stack_tag: Option<(String, String)>,
    /// `None` keeps the notification until it is closed.
    pub timeout: Option<Duration>,
}

impl Notification {
    /// Build from the arguments of `org.freedesktop.Notifications.Notify`.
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
        let urgency = hints.get("urgency").and_then(|v| u8::try_from(v).ok());
        let critical = urgency == Some(2);

        // Senders disagree on whether `value` is signed.
        let progress = hints.get("value").and_then(|v| {
            i32::try_from(v).ok().or_else(|| u32::try_from(v).ok().map(|value| value.min(100) as i32))
        });
        let stack_tag = STACK_TAG_HINTS
            .iter()
            .find_map(|hint| text(hint))
            .filter(|tag| !tag.is_empty())
            .map(|tag| (app_name.to_string(), tag.to_string()));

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

        let kind = Kind::infer(text(KIND_HINT), text("category"), urgency);

        let timeout = match expire_timeout {
            0 => None,
            millis if millis > 0 => Some(Duration::from_millis(millis as u64)),
            // Critical notifications stay until dealt with.
            _ => (!critical).then_some(DEFAULT_TIMEOUT),
        };

        let mut body = markup::parse(body);
        let mut image = image(app_icon, hints);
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

        Self {
            id,
            summary: markup::to_plain(summary),
            body: (!body.text.is_empty()).then_some(body.text),
            styles: body.styles,
            links: body.links,
            actions: buttons,
            default_action,
            kind,
            image,
            progress: progress.map(|value| value.clamp(0, 100) as u8),
            stack_tag,
            timeout,
        }
    }
}

/// Pick the notification's image, in the order the specification gives.
fn image(app_icon: &str, hints: &HashMap<String, OwnedValue>) -> Option<Image> {
    let pixels = |key: &str| hints.get(key).and_then(image_data);
    let named = |key: &str| hints.get(key).and_then(|v| <&str>::try_from(v).ok()).and_then(resolve);
    pixels("image-data")
        .or_else(|| pixels("image_data"))
        .or_else(|| named("image-path"))
        .or_else(|| named("image_path"))
        .or_else(|| resolve(app_icon))
        .or_else(|| pixels("icon_data"))
}

/// Decode an `image-data` hint: `(width, height, rowstride, has_alpha, bits_per_sample, channels, data)`.
fn image_data(value: &OwnedValue) -> Option<Image> {
    type Raw = (i32, i32, i32, bool, i32, i32, Vec<u8>);
    let (width, height, rowstride, _, bits_per_sample, channels, data) =
        Raw::try_from(value.try_clone().ok()?).ok()?;
    let bgra = packed_bgra(width, height, rowstride, bits_per_sample, channels, &data)?;
    Some(Image::Pixels { width: width as u32, height: height as u32, bgra })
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

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    fn hints(entries: Vec<(&str, Value<'static>)>) -> HashMap<String, OwnedValue> {
        entries.into_iter().map(|(key, value)| (key.to_string(), value.try_into().unwrap())).collect()
    }

    fn notify(actions: &[&str], hints: &HashMap<String, OwnedValue>, expire: i32) -> Notification {
        let actions: Vec<String> = actions.iter().map(|s| s.to_string()).collect();
        Notification::from_dbus(7, "app", "", "Title", "<b>Body</b>", &actions, hints, expire)
    }

    #[test]
    fn default_action_is_not_a_button() {
        let n = notify(&["default", "Open", "reply", "Reply"], &HashMap::new(), -1);
        assert!(n.default_action);
        assert_eq!(n.actions, [Action { key: "reply".into(), label: "Reply".into() }]);
        assert_eq!(n.body.as_deref(), Some("Body"));
    }

    #[test]
    fn timeout_follows_the_request_then_urgency() {
        let critical = hints(vec![("urgency", Value::U8(2))]);
        assert_eq!(notify(&[], &HashMap::new(), -1).timeout, Some(DEFAULT_TIMEOUT));
        assert_eq!(notify(&[], &HashMap::new(), 0).timeout, None);
        assert_eq!(notify(&[], &HashMap::new(), 1500).timeout, Some(Duration::from_millis(1500)));
        assert_eq!(notify(&[], &critical, -1).timeout, None);
        assert_eq!(notify(&[], &critical, 1500).timeout, Some(Duration::from_millis(1500)));
    }

    #[test]
    fn kind_is_inferred_from_category_then_urgency() {
        let kind = |entries| notify(&[], &hints(entries), -1).kind;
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
            let n = notify(&[], &hints(vec![(hint, Value::from("volume"))]), -1);
            assert_eq!(n.stack_tag, Some(("app".to_string(), "volume".to_string())));
        }
        assert_eq!(notify(&[], &HashMap::new(), -1).stack_tag, None);
        let empty = hints(vec![("x-dunst-stack-tag", Value::from(""))]);
        assert_eq!(notify(&[], &empty, -1).stack_tag, None);
    }

    #[test]
    fn progress_accepts_signed_and_unsigned_values_and_is_clamped() {
        let progress = |value| notify(&[], &hints(vec![("value", value)]), -1).progress;
        assert_eq!(progress(Value::I32(42)), Some(42));
        assert_eq!(progress(Value::U32(42)), Some(42));
        assert_eq!(progress(Value::I32(-5)), Some(0));
        assert_eq!(progress(Value::I32(250)), Some(100));
        assert_eq!(progress(Value::U32(u32::MAX)), Some(100));
        assert_eq!(notify(&[], &HashMap::new(), -1).progress, None);
    }

    #[test]
    fn image_data_hint_is_decoded() {
        // 2x1 RGB with one byte of row padding.
        let raw = (2i32, 1i32, 7i32, false, 8i32, 3i32, vec![1u8, 2, 3, 4, 5, 6, 0]);
        let n = notify(&[], &hints(vec![("image-data", Value::from(raw))]), -1);
        let expected = Image::Pixels { width: 2, height: 1, bgra: vec![3, 2, 1, 255, 6, 5, 4, 255] };
        assert_eq!(n.image, Some(expected));
    }

    #[test]
    fn body_image_is_used_when_the_notification_has_no_other() {
        let file = std::env::temp_dir().join(format!("nih-notifyd-test-{}.png", std::process::id()));
        std::fs::write(&file, b"not really a png").unwrap();
        let body = format!("<img src=\"file://{}\" alt=\"avatar\"/> <b>hello</b>", file.display());
        let notify = |hints: &HashMap<String, OwnedValue>| {
            Notification::from_dbus(1, "app", "", "Title", &body, &[], hints, -1)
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
        let n = Notification::from_dbus(1, "app", "", "Title", body, &[], &HashMap::new(), -1);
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
