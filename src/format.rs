//! Format strings for a toast's title and body, in the style of dunst's `format`.
//!
//! | Placeholder | Stands for |
//! |---|---|
//! | `%a` | application name |
//! | `%s` | summary |
//! | `%b` | body |
//! | `%i` | icon name or path |
//! | `%I` | icon name without its directory |
//! | `%p` | progress as `[ 42%]`, empty without one |
//! | `%n` | progress as `42`, empty without one |
//! | `%%` | a percent sign |

/// What the placeholders stand for.
pub struct Fields<'a> {
    pub app_name: &'a str,
    pub summary: &'a str,
    /// May carry markup.
    pub body: &'a str,
    pub icon: &'a str,
    pub progress: Option<u8>,
}

/// Expand a format into text that is not parsed as markup afterwards.
pub fn expand_plain(format: &str, fields: &Fields) -> String {
    expand(format, fields, false)
}

/// Expand a format into markup. The body is inserted as it is, being markup itself;
/// every other value is escaped, so an application called `R&D <beta>` shows up as that.
pub fn expand_markup(format: &str, fields: &Fields) -> String {
    expand(format, fields, true)
}

fn expand(format: &str, fields: &Fields, markup: bool) -> String {
    let plain = |value: &str| if markup { escape(value) } else { value.to_string() };
    let mut expanded = String::with_capacity(format.len() + fields.body.len());
    let mut characters = format.chars();
    while let Some(character) = characters.next() {
        if character != '%' {
            expanded.push(character);
            continue;
        }
        match characters.next() {
            Some('a') => expanded.push_str(&plain(fields.app_name)),
            Some('s') => expanded.push_str(&plain(fields.summary)),
            Some('b') => expanded.push_str(fields.body),
            Some('i') => expanded.push_str(&plain(fields.icon)),
            Some('I') => expanded.push_str(&plain(fields.icon.rsplit('/').next().unwrap_or_default())),
            Some('p') => {
                if let Some(progress) = fields.progress {
                    expanded.push_str(&format!("[{progress:>3}%]"));
                }
            }
            Some('n') => {
                if let Some(progress) = fields.progress {
                    expanded.push_str(&progress.to_string());
                }
            }
            Some('%') => expanded.push('%'),
            // Not a placeholder: keep it as written.
            Some(other) => {
                expanded.push('%');
                expanded.push(other);
            }
            None => expanded.push('%'),
        }
    }
    expanded
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIELDS: Fields = Fields {
        app_name: "R&D <beta>",
        summary: "Build <done>",
        body: "<b>ok</b> &amp; fast",
        icon: "/usr/share/icons/build.png",
        progress: Some(7),
    };

    #[test]
    fn placeholders_are_replaced() {
        assert_eq!(expand_plain("%a: %s", &FIELDS), "R&D <beta>: Build <done>");
        assert_eq!(expand_plain("%I (%i)", &FIELDS), "build.png (/usr/share/icons/build.png)");
        assert_eq!(expand_plain("%p %n%%", &FIELDS), "[  7%] 7%");
    }

    #[test]
    fn progress_placeholders_are_empty_without_progress() {
        let fields = Fields { progress: None, ..FIELDS };
        assert_eq!(expand_plain("%s%p%n", &fields), "Build <done>");
    }

    #[test]
    fn markup_keeps_the_body_and_escapes_everything_else() {
        assert_eq!(
            expand_markup("<i>%a</i> %s\n%b", &FIELDS),
            "<i>R&amp;D &lt;beta&gt;</i> Build &lt;done&gt;\n<b>ok</b> &amp; fast"
        );
    }

    #[test]
    fn text_that_is_not_a_placeholder_is_kept() {
        assert_eq!(expand_plain("100%x done %", &FIELDS), "100%x done %");
    }
}
