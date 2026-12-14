//! The toasts' gpuicn theme, read from shadcn/ui's CSS variables.
//!
//! A theme is the CSS shadcn/ui themes are written in: `--popover: ...;` declarations, bare
//! or inside `:root { }` and `.dark { }`. The built-in dark and light themes are gpuicn's
//! shadcn/ui neutral theme; a theme file and `[colors]` are laid over it, each mistake
//! reported with where it is, and the result handed to gpuicn as one stylesheet.

use std::collections::BTreeMap;

use cssparser::{Delimiter, ParseError, Parser, Token};
use gpuicn::theme::{ThemeMode, UiTheme};

use crate::rules::parse_color;

/// The variables a toast uses, without their leading `--`. Others in a theme file
/// (`--chart-1`, `--sidebar`, ...) are ignored.
pub const VARIABLES: [&str; 12] = [
    "radius",
    "background",
    "foreground",
    "popover",
    "popover-foreground",
    "primary",
    "muted",
    "muted-foreground",
    "accent",
    "destructive",
    "border",
    "input",
];

/// One source of theme variables.
pub enum Layer<'a> {
    /// A theme file's CSS; mistakes read `{place}: line N: ...`.
    Css { css: &'a str, place: String },
    /// Single variables; mistakes read `{place}{variable}: ...`. `shared` colors come from
    /// the file all nih programs read: a variable toasts do not use is skipped there, its
    /// value still checked, instead of refused.
    Colors { colors: &'a [(String, String)], place: String, shared: bool },
}

/// [`resolve_layers`] with a theme file, then single variables.
pub fn resolve(dark: bool, file: Option<&str>, overrides: &[(String, String)]) -> Result<UiTheme, String> {
    let mut layers = Vec::new();
    if let Some(css) = file {
        layers.push(Layer::Css { css, place: String::new() });
    }
    layers.push(Layer::Colors { colors: overrides, place: String::new(), shared: false });
    resolve_layers(dark, &layers)
}

/// The theme for dark or light mode: shadcn/ui's neutral theme, then each layer in order,
/// each overriding the ones before. A mistake is reported with its layer's place.
pub fn resolve_layers(dark: bool, layers: &[Layer]) -> Result<UiTheme, String> {
    let mut values: BTreeMap<&str, String> = BTreeMap::new();
    for layer in layers {
        match layer {
            Layer::Css { css, place } => {
                for declaration in declarations(css) {
                    let applies = match declaration.block.as_str() {
                        "" | ":root" => true,
                        ".dark" => dark,
                        _ => false,
                    };
                    let Some(&name) = VARIABLES.iter().find(|name| **name == declaration.name) else {
                        continue;
                    };
                    if !applies {
                        continue;
                    }
                    check(name, &declaration.value).map_err(|error| {
                        if place.is_empty() {
                            format!("line {}: {error}", declaration.line)
                        } else {
                            format!("{place}: line {}: {error}", declaration.line)
                        }
                    })?;
                    values.insert(name, declaration.value);
                }
            }
            Layer::Colors { colors, place, shared } => {
                for (name, value) in colors.iter() {
                    let found = VARIABLES.iter().find(|known| *known == name);
                    if found.is_none() && *shared {
                        check(name, value).map_err(|error| format!("{place}{name}: {error}"))?;
                        continue;
                    }
                    let Some(&known) = found else {
                        return Err(format!(
                            "{place}{name}: not a variable a toast uses; expected one of {}",
                            VARIABLES.join(", ")
                        ));
                    };
                    check(known, value).map_err(|error| format!("{place}{name}: {error}"))?;
                    values.insert(known, value.clone());
                }
            }
        }
    }

    // Every value is checked, so gpuicn reads them all. They go to it as hex and pixels,
    // so a color only our parser knows (a name, `color-mix()`, ...) still applies.
    let mut root = String::new();
    for (name, value) in &values {
        let value = if *name == "radius" {
            format!("{}px", parse_length(value).expect("checked"))
        } else {
            let [r, g, b, a] = parse_color(value).expect("checked");
            format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
        };
        root.push_str(&format!("--{name}: {value};\n"));
    }
    // gpuicn reads `:root` in light mode and `:root` then `.dark` in dark mode; the layers
    // above have already picked the declarations for the mode.
    let (css, mode) = if dark {
        (format!(":root {{\n{root}}}\n.dark {{}}\n"), ThemeMode::Dark)
    } else {
        (format!(":root {{\n{root}}}\n"), ThemeMode::Light)
    };
    UiTheme::from_shadcn_css(&css, mode).map_err(|error| error.to_string())
}

/// The built-in dark theme.
pub fn dark() -> UiTheme {
    resolve(true, None, &[]).expect("the built-in theme is valid")
}

/// Whether `value` suits the variable `name`.
fn check(name: &str, value: &str) -> Result<(), String> {
    if name == "radius" {
        parse_length(value).map(|_| ()).ok_or_else(|| format!("{value:?} is not a length like 0.625rem or 10px"))
    } else {
        parse_color(value).map(|_| ()).ok_or_else(|| format!("{value:?} is not a CSS color"))
    }
}

/// A length in pixels: `rem` (16 pixels), `px`, or a bare 0.
fn parse_length(value: &str) -> Option<f32> {
    let value = value.trim();
    let (number, unit) = if let Some(number) = value.strip_suffix("rem") {
        (number, 16.)
    } else if let Some(number) = value.strip_suffix("px") {
        (number, 1.)
    } else if value.parse::<f32>().ok() == Some(0.) {
        return Some(0.);
    } else {
        return None;
    };
    let number: f32 = number.trim().parse().ok()?;
    (number.is_finite() && number >= 0.).then_some(number * unit)
}

/// One `--name: value;` declaration.
#[derive(Debug, PartialEq)]
struct Declaration {
    /// Selector of the block it is in, such as `:root` or `.dark`; empty outside any block.
    block: String,
    /// Without the leading `--`.
    name: String,
    value: String,
    line: u32,
}

/// Every custom property declared in `css`, at the top level or one block deep.
fn declarations(css: &str) -> Vec<Declaration> {
    let mut parser = Parser::new(css);
    let mut found = Vec::new();
    collect(&mut parser, "", &mut found);
    found
}

fn collect(parser: &mut Parser<'_>, block: &str, found: &mut Vec<Declaration>) {
    // Tokens since the last declaration or block: the selector of the next block.
    let mut selector = String::new();
    loop {
        let Ok(token) = parser.next().cloned() else {
            return;
        };
        // Where the token ends, so blank lines and comments before it are counted.
        let line = parser.current_source_location().line + 1;
        match token {
            Token::Ident(name) if name.starts_with("--") => {
                selector.clear();
                if parser.expect_colon().is_err() {
                    continue;
                }
                let value = parser.parse_until_after(Delimiter::Semicolon, |parser| {
                    let start = parser.position();
                    while parser.next().is_ok() {}
                    Ok::<_, ParseError<()>>(parser.slice_from(start).trim().to_string())
                });
                if let Ok(value) = value {
                    found.push(Declaration {
                        block: block.to_string(),
                        name: name.trim_start_matches("--").to_string(),
                        value,
                        line,
                    });
                }
            }
            Token::CurlyBracketBlock => {
                let name = std::mem::take(&mut selector);
                // Only plain selectors such as `:root` and `.dark`; deeper nesting is not a theme.
                if block.is_empty() {
                    let _ = parser.parse_nested_block(|parser| {
                        collect(parser, name.trim(), found);
                        Ok::<_, ParseError<()>>(())
                    });
                }
            }
            Token::Semicolon => selector.clear(),
            Token::Colon => selector.push(':'),
            Token::Delim(character) => selector.push(character),
            Token::Ident(ident) => selector.push_str(&ident),
            Token::WhiteSpace(_) | Token::Comment(_) => {}
            _ => selector.push('?'),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{Rgba, px};

    fn close(color: Rgba, expected: u32) {
        let expected = expected.to_be_bytes();
        let Rgba { r, g, b, a } = color;
        let actual = [r, g, b, a].map(|channel| (channel * 255.).round() as u8);
        for (a, e) in actual.iter().zip(expected) {
            assert!(a.abs_diff(e) <= 1, "{actual:02x?} is not {expected:02x?}");
        }
    }

    #[test]
    fn built_in_themes_are_shadcn_neutral() {
        let dark = resolve(true, None, &[]).unwrap();
        assert_eq!(dark, UiTheme::neutral_dark());
        close(dark.colors.popover, 0x171717ff);
        close(dark.colors.popover_foreground, 0xfafafaff);
        close(dark.colors.muted_foreground, 0xa1a1a1ff);
        close(dark.colors.destructive, 0xff6467ff);
        close(dark.colors.border, 0xffffff1a);
        close(dark.colors.input, 0xffffff26);
        assert_eq!(dark.radius.lg, px(10.));

        let light = resolve(false, None, &[]).unwrap();
        assert_eq!(light, UiTheme::neutral_light());
        close(light.colors.popover, 0xffffffff);
        close(light.colors.popover_foreground, 0x0a0a0aff);
        close(light.control().hover, 0xf5f5f5ff);
    }

    #[test]
    fn a_bare_theme_file_applies_in_both_modes() {
        // As catppuccin/shadcn-ui ships them: no selector, Tailwind 3 HSL, comments.
        let file = "--radius: 0.5rem;\n--popover: 240 21.05% 14.90%; /* base */\n--chart-1: 329 21% 37%;";
        for dark in [true, false] {
            let theme = resolve(dark, Some(file), &[]).unwrap();
            close(theme.colors.popover, 0x1e1e2eff);
            assert_eq!(theme.radius.lg, px(8.));
        }
    }

    #[test]
    fn root_and_dark_blocks_follow_the_mode() {
        let file = ":root { --popover: #ffffff; --border: #111111; }\n.dark { --popover: oklch(0.205 0 0); }";
        let dark = resolve(true, Some(file), &[]).unwrap();
        close(dark.colors.popover, 0x171717ff);
        // `.dark` builds on `:root`, as in shadcn/ui.
        close(dark.colors.border, 0x111111ff);
        let light = resolve(false, Some(file), &[]).unwrap();
        close(light.colors.popover, 0xffffffff);
    }

    #[test]
    fn overrides_come_last() {
        let overrides = [("popover".to_string(), "hsl(0 100% 50%)".to_string())];
        let theme = resolve(true, Some("--popover: #000000;"), &overrides).unwrap();
        close(theme.colors.popover, 0xff0000ff);
        // Any CSS color our parser reads reaches gpuicn, names included.
        let overrides = [("primary".to_string(), "rebeccapurple".to_string())];
        close(resolve(true, None, &overrides).unwrap().colors.primary, 0x663399ff);
    }

    #[test]
    fn readme_examples_load() {
        let bare = "/* theme.css: bare variables apply in both modes */\n--radius: 0.5rem;\n--popover: 240 21% 15%;\n--popover-foreground: 226 64% 88%;\n--primary: 267 84% 81%;";
        let blocks = ":root { --popover: oklch(1 0 0); --primary: oklch(0.55 0.2 290); }\n.dark { --popover: oklch(0.2 0.02 290); --primary: oklch(0.75 0.15 290); }";
        let colors = [
            ("popover".to_string(), "#1e1e2e".to_string()),
            ("primary".to_string(), "oklch(0.72 0.19 300)".to_string()),
            ("radius".to_string(), "0".to_string()),
        ];
        for dark in [true, false] {
            assert!(resolve(dark, Some(bare), &[]).is_ok());
            assert!(resolve(dark, Some(blocks), &[]).is_ok());
            assert_eq!(resolve(dark, Some(blocks), &colors).unwrap().radius.lg, px(0.));
        }
    }

    #[test]
    fn mistakes_say_where_they_are() {
        let error = resolve(true, Some("\n\n--popover: nonsense;"), &[]).unwrap_err();
        assert_eq!(error, "line 3: \"nonsense\" is not a CSS color");
        let error = resolve(true, Some("--radius: big;"), &[]).unwrap_err();
        assert!(error.starts_with("line 1: \"big\" is not a length"));
        let overrides = [("popover-bg".to_string(), "#000".to_string())];
        assert!(resolve(true, None, &overrides).unwrap_err().starts_with("popover-bg: not a variable"));
        // Variables a toast does not use may hold anything.
        assert!(resolve(true, Some("--font-sans: Geist, sans-serif;"), &[]).is_ok());
    }
}
