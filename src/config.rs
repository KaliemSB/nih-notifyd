//! The configuration file: `$XDG_CONFIG_HOME/nih-notifyd/config.toml`.
//!
//! See `config.example.toml` for every option. A missing file means defaults; a file
//! that cannot be read is an error, so a typo never silently changes behavior.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::corner::Corner;
use crate::notification::{Fullscreen, Incoming, Kind, Urgency};
use crate::rules::{Colors, Filters, Modifiers, Pattern, Rule, parse_color};
use crate::theme::Theme;
use crate::struts::Insets;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ThemeName {
    #[default]
    Dark,
    Light,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub corner: Corner,
    /// Distance kept between the stack and the screen's edges or bars.
    pub margin: Insets,
    /// Colors and radius: the built-in dark or light theme, with the theme file and
    /// `[colors]` laid over it.
    pub palette: Theme,
    /// Font family for toast text; chosen automatically when unset.
    pub font: Option<String>,
    /// How many closed notifications are remembered.
    pub history_length: usize,
    /// Whether notifications brought back from history stay until closed.
    pub sticky_history: bool,
    /// Toasts do not expire while the user has been away from mouse and keyboard this long.
    pub idle_threshold: Option<Duration>,
    /// Run scripts for notifications that are not shown as well.
    pub always_run_script: bool,
    pub title_format: String,
    pub body_format: String,
    /// Per-urgency settings, indexed by [`Urgency`].
    urgency: [Modifiers; 3],
    pub rules: Vec<Rule>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            corner: Corner::default(),
            margin: Insets::uniform(16.),
            palette: Theme::dark(),
            font: None,
            history_length: 20,
            sticky_history: true,
            idle_threshold: Some(Duration::from_secs(120)),
            always_run_script: false,
            title_format: "%s".to_string(),
            body_format: "%b".to_string(),
            urgency: Default::default(),
            rules: Vec::new(),
        }
    }
}

/// A path from the configuration: `~/` is the home directory, and a relative path starts
/// from the configuration file's directory.
fn resolve_path(path: &str, directory: Option<&Path>) -> PathBuf {
    let path = crate::script::expand_home(path);
    match directory {
        Some(directory) if path.is_relative() => directory.join(path),
        _ => path,
    }
}

impl Config {
    /// Where the configuration is looked for unless a path is given.
    pub fn default_path() -> PathBuf {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("nih-notifyd").join("config.toml")
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_toml_in(&text, path.parent())
                .map_err(|error| format!("{}: {error}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(format!("{}: {error}", path.display())),
        }
    }

    #[cfg(test)]
    pub fn from_toml(text: &str) -> Result<Self, String> {
        Self::from_toml_in(text, None)
    }

    /// Read a configuration whose relative paths start from `directory`.
    pub fn from_toml_in(text: &str, directory: Option<&Path>) -> Result<Self, String> {
        let file: File = toml::from_str(text).map_err(|error| error.to_string())?;
        let defaults = Self::default();
        let regex = file.regex.unwrap_or(false);

        let corner = match &file.corner {
            Some(name) => Corner::parse(name).ok_or_else(|| {
                format!("corner: unknown corner {name:?}, expected one of {}", Corner::NAMES.join(", "))
            })?,
            None => defaults.corner,
        };
        let margin = match &file.margin {
            Some(value) => Insets::from_css(&value.as_css()).ok_or_else(|| {
                "margin: expected 1 to 4 numbers, as for the CSS margin shorthand".to_string()
            })?,
            None => defaults.margin,
        };
        let theme = match file.theme.as_deref() {
            Some("dark") | None => ThemeName::Dark,
            Some("light") => ThemeName::Light,
            Some(other) => return Err(format!("theme: unknown theme {other:?}, expected dark or light")),
        };
        let theme_css = match file.theme_file.as_deref().filter(|path| !path.is_empty()) {
            Some(path) => {
                let path = resolve_path(path, directory);
                let css = std::fs::read_to_string(&path)
                    .map_err(|error| format!("theme_file: {}: {error}", path.display()))?;
                Some((path, css))
            }
            None => None,
        };
        let overrides: Vec<(String, String)> = file.colors.into_iter().collect();
        let palette = Theme::resolve(
            theme == ThemeName::Dark,
            theme_css.as_ref().map(|(_, css)| css.as_str()),
            &overrides,
        )
        // Mistakes in the theme file are reported by line, those in `[colors]` by name.
        .map_err(|error| match &theme_css {
            Some((path, _)) if error.starts_with("line ") => format!("theme_file: {}: {error}", path.display()),
            _ => format!("colors.{error}"),
        })?;

        let section = |entry: Option<Entry>, name: &str| -> Result<Modifiers, String> {
            let Some(entry) = entry else {
                return Ok(Modifiers::default());
            };
            let place = format!("urgency.{name}");
            if entry.has_filters() || entry.name.is_some() || entry.enabled.is_some() {
                return Err(format!("{place}: only settings that change a notification belong here"));
            }
            if entry.urgency.is_some() {
                return Err(format!("{place}: a section for one urgency cannot change the urgency"));
            }
            entry.modifiers(&place)
        };
        let urgency = [
            section(file.urgency.low, "low")?,
            section(file.urgency.normal, "normal")?,
            section(file.urgency.critical, "critical")?,
        ];

        let mut names = HashSet::new();
        let mut rules = Vec::with_capacity(file.rule.len());
        for (index, entry) in file.rule.into_iter().enumerate() {
            let Some(name) = entry.name.clone().filter(|name| !name.is_empty()) else {
                return Err(format!("rule {}: every rule needs a name", index + 1));
            };
            if !names.insert(name.clone()) {
                return Err(format!("rule {name:?}: there is another rule with this name"));
            }
            let place = format!("rule {name:?}");
            rules.push(Rule {
                enabled: entry.enabled.unwrap_or(true),
                filters: entry.filters(&place, regex)?,
                modifiers: entry.modifiers(&place)?,
                name,
            });
        }

        Ok(Self {
            corner,
            margin,
            palette,
            font: file.font.filter(|font| !font.is_empty()),
            history_length: file.history_length.unwrap_or(defaults.history_length),
            sticky_history: file.sticky_history.unwrap_or(defaults.sticky_history),
            idle_threshold: match file.idle_threshold {
                None => defaults.idle_threshold,
                Some(0.) => None,
                Some(seconds) if seconds > 0. && seconds.is_finite() => Some(Duration::from_secs_f64(seconds)),
                Some(_) => return Err("idle_threshold: expected seconds, 0 or more".to_string()),
            },
            always_run_script: file.always_run_script.unwrap_or(defaults.always_run_script),
            title_format: file.title_format.unwrap_or(defaults.title_format),
            body_format: file.body_format.unwrap_or(defaults.body_format),
            urgency,
            rules,
        })
    }

    /// Everything the configuration changes about a notification: the settings for its
    /// urgency, overlaid with every enabled rule that matches, in file order.
    pub fn modifiers_for(&self, notification: &Incoming) -> Modifiers {
        let mut from_rules = Modifiers::default();
        for rule in self.rules.iter().filter(|rule| rule.enabled && rule.filters.matches(notification)) {
            from_rules.apply(&rule.modifiers);
        }
        // A rule may change the urgency, which decides the per-urgency settings to start from.
        let urgency = from_rules.urgency.unwrap_or(notification.urgency);
        let mut modifiers = self.urgency[urgency as usize].clone();
        modifiers.apply(&from_rules);
        modifiers
    }

    /// Enable, disable or (with `None`) toggle a rule. Returns its new state.
    pub fn set_rule_enabled(&mut self, name: &str, enabled: Option<bool>) -> Option<bool> {
        let rule = self.rules.iter_mut().find(|rule| rule.name == name)?;
        rule.enabled = enabled.unwrap_or(!rule.enabled);
        Some(rule.enabled)
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct File {
    corner: Option<String>,
    margin: Option<MarginValue>,
    theme: Option<String>,
    theme_file: Option<String>,
    /// shadcn/ui variable names, without `--`, and their values.
    colors: BTreeMap<String, String>,
    font: Option<String>,
    history_length: Option<usize>,
    sticky_history: Option<bool>,
    idle_threshold: Option<f64>,
    regex: Option<bool>,
    always_run_script: Option<bool>,
    title_format: Option<String>,
    body_format: Option<String>,
    urgency: UrgencyFile,
    rule: Vec<Entry>,
}

/// `margin = 16`, `margin = "16 24"` or `margin = [16, 24]`.
#[derive(Deserialize)]
#[serde(untagged)]
enum MarginValue {
    Number(f32),
    Text(String),
    List(Vec<f32>),
}

impl MarginValue {
    fn as_css(&self) -> String {
        match self {
            Self::Number(number) => number.to_string(),
            Self::Text(text) => text.clone(),
            Self::List(numbers) => {
                numbers.iter().map(f32::to_string).collect::<Vec<_>>().join(" ")
            }
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct UrgencyFile {
    low: Option<Entry>,
    normal: Option<Entry>,
    critical: Option<Entry>,
}

/// A `[[rule]]` or an `[urgency.*]` section. Rules have filters and modifiers; urgency
/// sections only modifiers.
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Entry {
    name: Option<String>,
    enabled: Option<bool>,

    appname: Option<String>,
    summary: Option<String>,
    body: Option<String>,
    icon: Option<String>,
    category: Option<String>,
    desktop_entry: Option<String>,
    stack_tag: Option<String>,
    msg_urgency: Option<String>,
    match_transient: Option<bool>,

    timeout: Option<f64>,
    override_timeout: Option<f64>,
    urgency: Option<String>,
    background: Option<String>,
    foreground: Option<String>,
    frame_color: Option<String>,
    highlight: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    title_format: Option<String>,
    body_format: Option<String>,
    new_icon: Option<String>,
    default_icon: Option<String>,
    skip_display: Option<bool>,
    history_ignore: Option<bool>,
    set_stack_tag: Option<String>,
    set_category: Option<String>,
    set_transient: Option<bool>,
    script: Option<String>,
    override_pause_level: Option<u32>,
    fullscreen: Option<String>,
}

impl Entry {
    fn has_filters(&self) -> bool {
        self.appname.is_some()
            || self.summary.is_some()
            || self.body.is_some()
            || self.icon.is_some()
            || self.category.is_some()
            || self.desktop_entry.is_some()
            || self.stack_tag.is_some()
            || self.msg_urgency.is_some()
            || self.match_transient.is_some()
    }

    fn filters(&self, place: &str, regex: bool) -> Result<Filters, String> {
        let pattern = |text: &Option<String>, field: &str| -> Result<Option<Pattern>, String> {
            text.as_deref()
                .map(|text| Pattern::new(text, regex).map_err(|error| format!("{place}: {field}: {error}")))
                .transpose()
        };
        Ok(Filters {
            appname: pattern(&self.appname, "appname")?,
            summary: pattern(&self.summary, "summary")?,
            body: pattern(&self.body, "body")?,
            icon: pattern(&self.icon, "icon")?,
            category: pattern(&self.category, "category")?,
            desktop_entry: pattern(&self.desktop_entry, "desktop_entry")?,
            stack_tag: pattern(&self.stack_tag, "stack_tag")?,
            msg_urgency: urgency(&self.msg_urgency, place, "msg_urgency")?,
            match_transient: self.match_transient,
        })
    }

    fn modifiers(&self, place: &str) -> Result<Modifiers, String> {
        let seconds = |value: Option<f64>, field: &str| -> Result<Option<Option<Duration>>, String> {
            match value {
                None => Ok(None),
                // Zero means the notification stays until it is closed.
                Some(0.) => Ok(Some(None)),
                Some(seconds) if seconds > 0. && seconds.is_finite() => {
                    Ok(Some(Some(Duration::from_secs_f64(seconds))))
                }
                Some(_) => Err(format!("{place}: {field}: expected seconds, 0 or more")),
            }
        };
        let color = |text: &Option<String>, field: &str| -> Result<Option<[u8; 4]>, String> {
            text.as_deref()
                .map(|text| {
                    parse_color(text).ok_or_else(|| {
                        format!("{place}: {field}: {text:?} is not a CSS color")
                    })
                })
                .transpose()
        };
        let kind = self
            .kind
            .as_deref()
            .map(|name| {
                Kind::parse(name).ok_or_else(|| {
                    format!("{place}: type: unknown type {name:?}, expected success, info, warning, error or loading")
                })
            })
            .transpose()?;
        if self.override_pause_level.is_some_and(|level| level > 100) {
            return Err(format!("{place}: override_pause_level: expected 0 to 100"));
        }
        let fullscreen = self
            .fullscreen
            .as_deref()
            .map(|name| {
                Fullscreen::parse(name).ok_or_else(|| {
                    format!("{place}: fullscreen: unknown value {name:?}, expected show, delay or pushback")
                })
            })
            .transpose()?;

        Ok(Modifiers {
            timeout: seconds(self.timeout, "timeout")?,
            override_timeout: seconds(self.override_timeout, "override_timeout")?,
            urgency: urgency(&self.urgency, place, "urgency")?,
            colors: Colors {
                background: color(&self.background, "background")?,
                foreground: color(&self.foreground, "foreground")?,
                frame: color(&self.frame_color, "frame_color")?,
                highlight: color(&self.highlight, "highlight")?,
            },
            kind,
            title_format: self.title_format.clone(),
            body_format: self.body_format.clone(),
            new_icon: self.new_icon.clone(),
            default_icon: self.default_icon.clone(),
            skip_display: self.skip_display,
            history_ignore: self.history_ignore,
            set_stack_tag: self.set_stack_tag.clone(),
            set_category: self.set_category.clone(),
            set_transient: self.set_transient,
            script: self.script.clone(),
            override_pause_level: self.override_pause_level,
            fullscreen,
        })
    }
}

fn urgency(text: &Option<String>, place: &str, field: &str) -> Result<Option<Urgency>, String> {
    text.as_deref()
        .map(|name| {
            Urgency::parse(name).ok_or_else(|| {
                format!("{place}: {field}: unknown urgency {name:?}, expected low, normal or critical")
            })
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notification::tests::{hints, incoming};
    use std::collections::HashMap;
    use zbus::zvariant::Value;

    fn config(text: &str) -> Config {
        Config::from_toml(text).unwrap()
    }

    fn error(text: &str) -> String {
        Config::from_toml(text).unwrap_err()
    }

    #[test]
    fn an_empty_file_gives_the_defaults() {
        let config = config("");
        assert_eq!(config.corner, Corner::BottomRight);
        assert_eq!(config.margin, Insets::uniform(16.));
        assert_eq!(config.palette, Theme::dark());
        assert_eq!(config.history_length, 20);
        assert!(config.sticky_history);
        assert_eq!((config.title_format.as_str(), config.body_format.as_str()), ("%s", "%b"));
        assert!(config.rules.is_empty());
    }

    #[test]
    fn general_settings_are_read() {
        let config = config(
            r##"
            corner = "top-left"
            margin = [8, 24]
            theme = "light"
            font = "Inter"
            history_length = 5
            sticky_history = false
            body_format = "<i>%a</i>\n%b"
            "##,
        );
        assert_eq!(config.corner, Corner::TopLeft);
        assert_eq!(config.margin, Insets { top: 8., right: 24., bottom: 8., left: 24. });
        assert_eq!(config.palette, Theme::resolve(false, None, &[]).unwrap());
        assert_eq!(config.font.as_deref(), Some("Inter"));
        assert_eq!(config.history_length, 5);
        assert!(!config.sticky_history);
        assert_eq!(config.body_format, "<i>%a</i>\n%b");
    }

    #[test]
    fn theme_file_and_colors_change_the_palette() {
        let directory = std::env::temp_dir().join(format!("nih-notifyd-test-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("mocha.css"), "--popover: 240 21.05% 14.90%; /* base */\n").unwrap();

        // A relative path starts from the configuration's directory.
        let themed = Config::from_toml_in("theme_file = \"mocha.css\"", Some(&directory)).unwrap();
        let expected = Theme::resolve(true, Some("--popover: #1e1e2e;"), &[]).unwrap();
        assert_eq!(themed.palette.popover, expected.popover);

        let text = "theme_file = \"mocha.css\"\n[colors]\npopover = \"oklch(0.205 0 0)\"";
        let overridden = Config::from_toml_in(text, Some(&directory)).unwrap();
        assert_eq!(overridden.palette.popover, Theme::dark().popover);

        std::fs::write(directory.join("broken.css"), "\n--border: nope;").unwrap();
        let message = Config::from_toml_in("theme_file = \"broken.css\"", Some(&directory)).unwrap_err();
        assert!(message.starts_with("theme_file: ") && message.ends_with("broken.css: line 2: \"nope\" is not a CSS color"), "{message}");
        let message = Config::from_toml_in("theme_file = \"missing.css\"", Some(&directory)).unwrap_err();
        assert!(message.starts_with("theme_file: "), "{message}");
        assert!(error("[colors]\nborder = \"nope\"").starts_with("colors.border: "));
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn margin_takes_a_number_a_string_or_a_list() {
        assert_eq!(config("margin = 4").margin, Insets::uniform(4.));
        assert_eq!(config("margin = \"4 8\"").margin, Insets { top: 4., right: 8., bottom: 4., left: 8. });
        assert_eq!(config("margin = [1, 2, 3, 4]").margin, Insets { top: 1., right: 2., bottom: 3., left: 4. });
        assert!(error("margin = [1, 2, 3, 4, 5]").starts_with("margin:"));
    }

    #[test]
    fn mistakes_are_reported_with_where_they_are() {
        assert!(error("corner = \"middle\"").starts_with("corner:"));
        assert!(error("theme = \"sepia\"").starts_with("theme:"));
        assert!(error("colour = 1").contains("unknown field"));
        assert!(error("[[rule]]\nappname = \"x\"").contains("needs a name"));
        assert!(error("[[rule]]\nname = \"a\"\n[[rule]]\nname = \"a\"").contains("another rule"));
        assert!(error("[[rule]]\nname = \"a\"\nbackground = \"rouge\"").starts_with("rule \"a\": background:"));
        assert!(error("[[rule]]\nname = \"a\"\ntimeout = -1").starts_with("rule \"a\": timeout:"));
        assert!(error("[[rule]]\nname = \"a\"\ntype = \"shiny\"").starts_with("rule \"a\": type:"));
        assert!(error("[[rule]]\nname = \"a\"\nmsg_urgency = \"high\"").starts_with("rule \"a\": msg_urgency:"));
        assert!(error("[urgency.low]\nappname = \"x\"").starts_with("urgency.low:"));
        assert!(error("[urgency.low]\nurgency = \"critical\"").starts_with("urgency.low:"));
        assert!(error("regex = true\n[[rule]]\nname = \"a\"\nappname = \"(\"").starts_with("rule \"a\": appname:"));
    }

    #[test]
    fn urgency_sections_set_the_starting_point() {
        let config = config(
            r##"
            [urgency.low]
            timeout = 2.5
            [urgency.critical]
            timeout = 30
            background = "#450a0a"
            "##,
        );
        let low = incoming(&[], &hints(vec![("urgency", Value::U8(0))]), -1).present(&config);
        assert_eq!(low.timeout, Some(Duration::from_millis(2500)));
        let critical = incoming(&[], &hints(vec![("urgency", Value::U8(2))]), -1).present(&config);
        assert_eq!(critical.timeout, Some(Duration::from_secs(30)));
        assert_eq!(critical.colors.background, Some([0x45, 0x0a, 0x0a, 255]));
        // The sender's own timeout still wins over a default.
        let asked = incoming(&[], &hints(vec![("urgency", Value::U8(0))]), 9000).present(&config);
        assert_eq!(asked.timeout, Some(Duration::from_secs(9)));
    }

    #[test]
    fn matching_rules_apply_in_order_over_the_urgency_settings() {
        let config = config(
            r##"
            [urgency.normal]
            timeout = 4
            frame_color = "#111111"

            [[rule]]
            name = "all from app"
            appname = "app"
            timeout = 8
            type = "success"
            set_stack_tag = "one"

            [[rule]]
            name = "titled"
            summary = "Tit*"
            override_timeout = 0
            history_ignore = true

            [[rule]]
            name = "someone else"
            appname = "other"
            skip_display = true
            "##,
        );
        let n = incoming(&[], &HashMap::new(), 1500).present(&config);
        assert_eq!(n.timeout, None, "override_timeout beats what the sender asked for");
        assert_eq!(n.kind, Some(Kind::Success));
        assert_eq!(n.stack_tag, Some(("app".to_string(), "one".to_string())));
        assert_eq!(n.colors.frame, Some([0x11, 0x11, 0x11, 255]));
        assert!(n.history_ignore);
        assert!(!n.skip_display);
    }

    #[test]
    fn a_rule_changing_urgency_brings_that_urgency_s_settings() {
        let config = config(
            r##"
            [urgency.critical]
            background = "#450a0a"

            [[rule]]
            name = "escalate"
            summary = "Title"
            urgency = "critical"
            "##,
        );
        let n = incoming(&[], &HashMap::new(), -1).present(&config);
        assert_eq!(n.urgency, Urgency::Critical);
        assert_eq!(n.colors.background, Some([0x45, 0x0a, 0x0a, 255]));
        assert_eq!(n.timeout, None, "critical notifications stay by default");
        assert_eq!(n.kind, Some(Kind::Error));
    }

    #[test]
    fn disabled_rules_are_skipped_until_enabled() {
        let mut config = config("[[rule]]\nname = \"mute\"\nappname = \"app\"\nskip_display = true\nenabled = false");
        assert!(!incoming(&[], &HashMap::new(), -1).present(&config).skip_display);
        assert_eq!(config.set_rule_enabled("mute", None), Some(true));
        assert!(incoming(&[], &HashMap::new(), -1).present(&config).skip_display);
        assert_eq!(config.set_rule_enabled("mute", Some(false)), Some(false));
        assert_eq!(config.set_rule_enabled("missing", None), None);
    }

    #[test]
    fn formats_shape_the_title_and_body() {
        let config = config("title_format = \"%a: %s\"\nbody_format = \"<i>%a</i> says %b\"");
        let n = incoming(&[], &HashMap::new(), -1).present(&config);
        assert_eq!(n.summary, "app: Title");
        assert_eq!(n.body.as_deref(), Some("app says Body"));
        assert_eq!(n.styles.len(), 2, "italic from the format, bold from the body");
    }

    #[test]
    fn icons_can_be_replaced_or_defaulted() {
        let file = std::env::temp_dir().join(format!("nih-notifyd-config-test-{}.png", std::process::id()));
        std::fs::write(&file, b"x").unwrap();
        let path = file.display();
        let replaced = config(&format!("[[rule]]\nname = \"r\"\nnew_icon = \"{path}\""));
        let n = incoming(&[], &HashMap::new(), -1).present(&replaced);
        assert_eq!(n.image, Some(crate::notification::Image::File(file.clone())));
        assert_eq!(n.icon, path.to_string());

        let defaulted = config(&format!("[[rule]]\nname = \"r\"\ndefault_icon = \"{path}\""));
        let n = incoming(&[], &HashMap::new(), -1).present(&defaulted);
        assert_eq!(n.image, Some(crate::notification::Image::File(file.clone())));
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn idle_threshold_is_seconds_or_off() {
        assert_eq!(Config::default().idle_threshold, Some(Duration::from_secs(120)));
        assert_eq!(config("idle_threshold = 30").idle_threshold, Some(Duration::from_secs(30)));
        assert_eq!(config("idle_threshold = 0").idle_threshold, None);
        assert!(error("idle_threshold = -1").starts_with("idle_threshold: "));
    }

    #[test]
    fn fullscreen_comes_from_urgency_and_rules() {
        let config = config(
            "[urgency.normal]\nfullscreen = \"delay\"\n\
             [[rule]]\nname = \"games\"\nappname = \"app\"\nfullscreen = \"pushback\"",
        );
        let n = incoming(&[], &HashMap::new(), -1).present(&config);
        assert_eq!(n.fullscreen, Fullscreen::Pushback);
        let mut quiet = config.clone();
        quiet.set_rule_enabled("games", Some(false));
        assert_eq!(incoming(&[], &HashMap::new(), -1).present(&quiet).fullscreen, Fullscreen::Delay);
        assert_eq!(incoming(&[], &HashMap::new(), -1).present(&Config::default()).fullscreen, Fullscreen::Show);
        assert!(error("[[rule]]\nname = \"r\"\nfullscreen = \"hide\"").contains("expected show, delay or pushback"));
    }
}
