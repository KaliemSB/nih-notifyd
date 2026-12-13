//! Rules: filters that pick notifications out, and modifiers that change them.

use std::time::Duration;

use regex::Regex;

use crate::notification::{Fullscreen, Incoming, Kind, Urgency};

/// A color as red, green, blue and alpha.
pub type Rgba = [u8; 4];

/// Read a CSS color: hex, `rgb()`, `hsl()`, `oklch()` and the rest of CSS Color 4, or a
/// color name. Bare `H S% L%`, as shadcn/ui themes before Tailwind 4 write them, reads as
/// `hsl(H S% L%)`.
pub fn parse_color(text: &str) -> Option<Rgba> {
    let text = text.trim();
    let color = csscolorparser::parse(text).ok().or_else(|| {
        let bare = !text.is_empty() && !text.contains(['(', '#']);
        bare.then(|| csscolorparser::parse(&format!("hsl({text})")).ok()).flatten()
    })?;
    Some(color.to_rgba8())
}

/// Colors that replace the theme's for one notification.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Colors {
    pub background: Option<Rgba>,
    pub foreground: Option<Rgba>,
    /// The toast's border.
    pub frame: Option<Rgba>,
    /// The progress bar's indicator.
    pub highlight: Option<Rgba>,
}

/// How a filter compares text: shell-style wildcards by default, regular expressions
/// when the configuration asks for them.
#[derive(Clone, Debug)]
pub enum Pattern {
    /// `*` matches any run of characters, `?` any single one.
    Glob(String),
    Regex(Regex),
}

impl Pattern {
    pub fn new(text: &str, regex: bool) -> Result<Self, String> {
        if regex {
            // Like a glob, the expression has to match the whole text.
            Regex::new(&format!("^(?:{text})$")).map(Self::Regex).map_err(|error| error.to_string())
        } else {
            Ok(Self::Glob(text.to_string()))
        }
    }

    pub fn matches(&self, text: &str) -> bool {
        match self {
            Self::Glob(pattern) => glob_matches(pattern, text),
            Self::Regex(regex) => regex.is_match(text),
        }
    }
}

fn glob_matches(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    // Where to resume after the last `*`, should the characters after it stop matching.
    let mut backtrack: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            backtrack = Some((p, t));
            p += 1;
        } else if let Some((star, matched)) = backtrack {
            // Let the `*` swallow one more character and try again.
            backtrack = Some((star, matched + 1));
            p = star + 1;
            t = matched + 1;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&character| character == '*')
}

/// Which notifications a rule applies to. Every filter given has to match.
#[derive(Clone, Debug, Default)]
pub struct Filters {
    pub appname: Option<Pattern>,
    pub summary: Option<Pattern>,
    pub body: Option<Pattern>,
    pub icon: Option<Pattern>,
    pub category: Option<Pattern>,
    pub desktop_entry: Option<Pattern>,
    pub stack_tag: Option<Pattern>,
    /// The urgency the notification was sent with.
    pub msg_urgency: Option<Urgency>,
    pub match_transient: Option<bool>,
}

impl Filters {
    pub fn matches(&self, notification: &Incoming) -> bool {
        let text = |pattern: &Option<Pattern>, value: &str| {
            pattern.as_ref().is_none_or(|pattern| pattern.matches(value))
        };
        let optional = |pattern: &Option<Pattern>, value: &Option<String>| {
            text(pattern, value.as_deref().unwrap_or_default())
        };
        text(&self.appname, &notification.app_name)
            && text(&self.summary, &notification.summary)
            && text(&self.body, &notification.body)
            && text(&self.icon, &notification.app_icon)
            && optional(&self.category, &notification.category)
            && optional(&self.desktop_entry, &notification.desktop_entry)
            && optional(&self.stack_tag, &notification.stack_tag)
            && self.msg_urgency.is_none_or(|urgency| urgency == notification.urgency)
            && self.match_transient.is_none_or(|transient| transient == notification.transient)
    }
}

/// What a rule, or a per-urgency section, changes. Unset fields leave things as they are.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Modifiers {
    /// Auto-dismiss delay when the sender leaves it to the server; `Some(None)` is never.
    pub timeout: Option<Option<Duration>>,
    /// Auto-dismiss delay whatever the sender asked for.
    pub override_timeout: Option<Option<Duration>>,
    pub urgency: Option<Urgency>,
    pub colors: Colors,
    pub kind: Option<Kind>,
    pub title_format: Option<String>,
    pub body_format: Option<String>,
    /// Replaces the notification's icon.
    pub new_icon: Option<String>,
    /// Used when the notification has no icon or image.
    pub default_icon: Option<String>,
    pub skip_display: Option<bool>,
    pub history_ignore: Option<bool>,
    pub set_stack_tag: Option<String>,
    pub set_category: Option<String>,
    pub set_transient: Option<bool>,
    pub script: Option<String>,
    pub override_pause_level: Option<u32>,
    pub fullscreen: Option<Fullscreen>,
}

impl Modifiers {
    /// Lay `other` over these: whatever it sets wins.
    pub fn apply(&mut self, other: &Modifiers) {
        fn lay<T: Clone>(under: &mut Option<T>, over: &Option<T>) {
            if over.is_some() {
                *under = over.clone();
            }
        }
        lay(&mut self.timeout, &other.timeout);
        lay(&mut self.override_timeout, &other.override_timeout);
        lay(&mut self.urgency, &other.urgency);
        lay(&mut self.colors.background, &other.colors.background);
        lay(&mut self.colors.foreground, &other.colors.foreground);
        lay(&mut self.colors.frame, &other.colors.frame);
        lay(&mut self.colors.highlight, &other.colors.highlight);
        lay(&mut self.kind, &other.kind);
        lay(&mut self.title_format, &other.title_format);
        lay(&mut self.body_format, &other.body_format);
        lay(&mut self.new_icon, &other.new_icon);
        lay(&mut self.default_icon, &other.default_icon);
        lay(&mut self.skip_display, &other.skip_display);
        lay(&mut self.history_ignore, &other.history_ignore);
        lay(&mut self.set_stack_tag, &other.set_stack_tag);
        lay(&mut self.set_category, &other.set_category);
        lay(&mut self.set_transient, &other.set_transient);
        lay(&mut self.script, &other.script);
        lay(&mut self.override_pause_level, &other.override_pause_level);
        lay(&mut self.fullscreen, &other.fullscreen);
    }
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub name: String,
    /// Disabled rules are skipped. Toggled at runtime with `nih-notifyctl rule`.
    pub enabled: bool,
    pub filters: Filters,
    pub modifiers: Modifiers,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notification::tests::{hints, incoming};
    use std::collections::HashMap;
    use zbus::zvariant::Value;

    #[test]
    fn colors_are_read_from_hex() {
        assert_eq!(parse_color("#fff"), Some([255, 255, 255, 255]));
        assert_eq!(parse_color("#1a2B3c"), Some([0x1a, 0x2b, 0x3c, 255]));
        assert_eq!(parse_color(" #1a2b3c80 "), Some([0x1a, 0x2b, 0x3c, 0x80]));
        for invalid in ["", "#ff", "#gggggg", "#1234567", "#ééé", "hsl(1 2)"] {
            assert_eq!(parse_color(invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn colors_are_read_in_every_shadcn_format() {
        // Catppuccin Mocha's base, as shadcn themes for Tailwind 3 write it.
        assert_eq!(parse_color("240 21.05% 14.90%"), Some([0x1e, 0x1e, 0x2e, 255]));
        assert_eq!(parse_color("hsl(240 21.05% 14.90%)"), Some([0x1e, 0x1e, 0x2e, 255]));
        // shadcn/ui's neutral dark popover and border, as Tailwind 4 themes write them.
        assert_eq!(parse_color("oklch(0.205 0 0)"), Some([0x17, 0x17, 0x17, 255]));
        assert_eq!(parse_color("oklch(1 0 0 / 10%)"), Some([255, 255, 255, 0x1a]));
        assert_eq!(parse_color("rgb(0 0 0 / 50%)"), Some([0, 0, 0, 0x80]));
        assert_eq!(parse_color("red"), Some([255, 0, 0, 255]));
    }

    #[test]
    fn globs_match_the_whole_text() {
        let matches = |pattern: &str, text: &str| Pattern::new(pattern, false).unwrap().matches(text);
        assert!(matches("Spotify", "Spotify"));
        assert!(!matches("Spotify", "Spotify Premium"));
        assert!(matches("Spot*", "Spotify Premium"));
        assert!(matches("*fy", "Spotify"));
        assert!(matches("*ot*fy*", "Spotify"));
        assert!(matches("S?otify", "Spotify"));
        assert!(!matches("S?tify", "Spotify"));
        assert!(matches("*", ""));
        assert!(matches("a*b*c", "aXbXbXc"));
        assert!(!matches("a*b*c", "aXbXbX"));
        assert!(matches("ação*", "ação concluída"));
    }

    #[test]
    fn regular_expressions_match_the_whole_text_too() {
        let matches = |pattern: &str, text: &str| Pattern::new(pattern, true).unwrap().matches(text);
        assert!(matches("fire(fox|bird)", "firefox"));
        assert!(!matches("fire(fox|bird)", "firefox-esr"));
        assert!(matches("fire.*", "firefox-esr"));
        assert!(Pattern::new("fire(", true).is_err());
    }

    #[test]
    fn every_filter_given_has_to_match() {
        let glob = |text: &str| Some(Pattern::new(text, false).unwrap());
        let notification = incoming(&[], &hints(vec![("urgency", Value::U8(2))]), -1);

        assert!(Filters::default().matches(&notification));
        let filters = Filters { appname: glob("app"), summary: glob("Ti*"), ..Default::default() };
        assert!(filters.matches(&notification));
        let filters = Filters { appname: glob("app"), summary: glob("Other"), ..Default::default() };
        assert!(!filters.matches(&notification));

        let critical = Filters { msg_urgency: Some(Urgency::Critical), ..Default::default() };
        assert!(critical.matches(&notification));
        assert!(!critical.matches(&incoming(&[], &HashMap::new(), -1)));

        // A filter on a hint the notification lacks compares against nothing.
        let categorized = Filters { category: glob("im.*"), ..Default::default() };
        assert!(!categorized.matches(&notification));
        let transient = Filters { match_transient: Some(false), ..Default::default() };
        assert!(transient.matches(&notification));
    }

    #[test]
    fn later_modifiers_win_field_by_field() {
        let mut modifiers = Modifiers {
            timeout: Some(Some(Duration::from_secs(3))),
            skip_display: Some(true),
            colors: Colors { background: Some([1, 2, 3, 255]), ..Default::default() },
            ..Default::default()
        };
        modifiers.apply(&Modifiers {
            timeout: Some(None),
            colors: Colors { foreground: Some([9, 9, 9, 255]), ..Default::default() },
            ..Default::default()
        });
        assert_eq!(modifiers.timeout, Some(None));
        assert_eq!(modifiers.skip_display, Some(true));
        assert_eq!(modifiers.colors.background, Some([1, 2, 3, 255]));
        assert_eq!(modifiers.colors.foreground, Some([9, 9, 9, 255]));
    }
}
