//! Notification bodies may carry a small HTML-like markup (`<b>`, `<i>`, `<u>`,
//! `<a href>`, `<img>`). Toasts show plain text with clickable links: anchors
//! and bare URLs become links, other tags are dropped, entities are decoded.

use std::ops::Range;

/// Schemes a link may open. Any application can send a notification, so links that
/// would launch local files or arbitrary protocol handlers are not made clickable.
const LINK_SCHEMES: [&str; 3] = ["https://", "http://", "mailto:"];
/// Schemes recognised when a URL appears in the text without an anchor around it.
const BARE_URL_SCHEMES: [&str; 2] = ["https://", "http://"];

#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    /// Byte range of the link's label within the text.
    pub range: Range<usize>,
    pub url: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Text {
    pub text: String,
    /// In order of appearance, never overlapping.
    pub links: Vec<Link>,
}

/// Strip markup tags and decode entities.
pub fn to_plain(body: &str) -> String {
    parse(body).text
}

/// Strip markup and decode entities, keeping track of where the links are.
pub fn parse(body: &str) -> Text {
    let mut plain = String::with_capacity(body.len());
    let mut links = Vec::new();
    // Start of the label and target of the anchor being read.
    let mut anchor: Option<(usize, String)> = None;
    let mut close_anchor = |anchor: &mut Option<(usize, String)>, end: usize| {
        if let Some((start, url)) = anchor.take()
            && start < end
            && is_allowed(&url)
        {
            links.push(Link { range: start..end, url });
        }
    };

    let mut rest = body;
    while let Some(start) = rest.find(['<', '&']) {
        plain.push_str(&rest[..start]);
        rest = &rest[start..];
        let consumed = if rest.starts_with('<') {
            tag(rest).map(|(length, tag)| {
                match tag {
                    Tag::LineBreak => plain.push('\n'),
                    Tag::AnchorOpen(url) => {
                        close_anchor(&mut anchor, plain.len());
                        anchor = Some((plain.len(), url));
                    }
                    Tag::AnchorClose => close_anchor(&mut anchor, plain.len()),
                    Tag::Other => {}
                }
                length
            })
        } else {
            entity(rest).map(|(length, decoded)| {
                plain.push(decoded);
                length
            })
        };
        match consumed {
            Some(length) => rest = &rest[length..],
            None => {
                // A literal `<` or `&`, as in "1 < 2" or "R&D".
                plain.push_str(&rest[..1]);
                rest = &rest[1..];
            }
        }
    }
    plain.push_str(rest);
    close_anchor(&mut anchor, plain.len());

    add_bare_urls(&plain, &mut links);
    trimmed(plain, links)
}

enum Tag {
    LineBreak,
    AnchorOpen(String),
    AnchorClose,
    Other,
}

/// Read a tag at the start of `text`, returning its length.
fn tag(text: &str) -> Option<(usize, Tag)> {
    let end = text.find('>')?;
    let closing = text[1..end].starts_with('/');
    let inner = text[1..end].trim_start_matches('/');
    let name: String = inner.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
    let after_name = inner[name.len()..].chars().next();
    let looks_like_tag = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && after_name.is_none_or(|c| c.is_whitespace() || c == '/')
        && !inner.contains('<');
    if !looks_like_tag {
        return None;
    }
    let tag = if name.eq_ignore_ascii_case("br") {
        Tag::LineBreak
    } else if name.eq_ignore_ascii_case("a") && closing {
        Tag::AnchorClose
    } else if name.eq_ignore_ascii_case("a") {
        // An anchor without a target still has to pair up with its closing tag.
        Tag::AnchorOpen(attribute(&inner[name.len()..], "href").unwrap_or_default())
    } else {
        Tag::Other
    };
    Some((end + 1, tag))
}

/// Value of a quoted attribute, with entities decoded.
fn attribute(attributes: &str, name: &str) -> Option<String> {
    let lowercase = attributes.to_ascii_lowercase();
    let mut search_from = 0;
    loop {
        let found = search_from + lowercase[search_from..].find(name)?;
        search_from = found + name.len();
        // Skip matches inside another attribute's name, like `data-href`.
        let starts_a_word = attributes[..found].chars().next_back().is_none_or(char::is_whitespace);
        let value = attributes[search_from..].trim_start().strip_prefix('=').map(str::trim_start);
        let Some(value) = value.filter(|_| starts_a_word) else {
            continue;
        };
        let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let value = &value[1..];
        return Some(decode_entities(&value[..value.find(quote)?]));
    }
}

fn decode_entities(text: &str) -> String {
    let mut decoded = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        decoded.push_str(&rest[..start]);
        rest = &rest[start..];
        match entity(rest) {
            Some((length, character)) => {
                decoded.push(character);
                rest = &rest[length..];
            }
            None => {
                decoded.push('&');
                rest = &rest[1..];
            }
        }
    }
    decoded.push_str(rest);
    decoded
}

/// Read an entity at the start of `text`, returning its length and what it stands for.
fn entity(text: &str) -> Option<(usize, char)> {
    let end = text.find(';').filter(|&end| end <= 10)?;
    let name = &text[1..end];
    let decoded = match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(code)?
        }
    };
    Some((end + 1, decoded))
}

fn is_allowed(url: &str) -> bool {
    let lowercase = url.trim_start().to_ascii_lowercase();
    LINK_SCHEMES.iter().any(|scheme| lowercase.starts_with(scheme) && lowercase.len() > scheme.len())
}

/// Make URLs written out in the text clickable, unless an anchor already covers them.
fn add_bare_urls(text: &str, links: &mut Vec<Link>) {
    let mut position = 0;
    while let Some(start) = BARE_URL_SCHEMES
        .iter()
        .filter_map(|scheme| text[position..].find(scheme))
        .min()
        .map(|offset| position + offset)
    {
        let length = text[start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"'))
            .unwrap_or(text.len() - start);
        // Punctuation right after a URL belongs to the sentence, not to the URL.
        let url = text[start..start + length]
            .trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '}', '\'']);
        let range = start..start + url.len();
        position = start + length.max(1);

        let overlaps = links.iter().any(|link| link.range.start < range.end && range.start < link.range.end);
        if !overlaps && is_allowed(url) {
            links.push(Link { range, url: url.to_string() });
        }
    }
    links.sort_by_key(|link| link.range.start);
}

/// Trim surrounding whitespace, moving the links along with the text.
fn trimmed(text: String, links: Vec<Link>) -> Text {
    let leading = text.len() - text.trim_start().len();
    let text = text.trim().to_string();
    let links = links
        .into_iter()
        .filter_map(|link| {
            let start = link.range.start.saturating_sub(leading);
            let end = link.range.end.saturating_sub(leading).min(text.len());
            (start < end).then_some(Link { range: start..end, url: link.url })
        })
        .collect();
    Text { text, links }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(text: &str, label: &str, url: &str) -> Link {
        let start = text.find(label).unwrap();
        Link { range: start..start + label.len(), url: url.to_string() }
    }

    #[test]
    fn strips_tags_and_keeps_their_text() {
        assert_eq!(to_plain("<b>Ada</b>: see <a href=\"https://x.test/?a=1\">this</a>"), "Ada: see this");
        assert_eq!(to_plain("one<br/>two<BR>three"), "one\ntwo\nthree");
        assert_eq!(to_plain("<img src=\"a.png\" alt=\"x\"/>text"), "text");
    }

    #[test]
    fn decodes_entities() {
        assert_eq!(to_plain("Tom &amp; Jerry &lt;3 &#233;&#x41;"), "Tom & Jerry <3 éA");
    }

    #[test]
    fn leaves_literal_angle_brackets_and_ampersands() {
        assert_eq!(to_plain("1 < 2 and 3 > 2"), "1 < 2 and 3 > 2");
        assert_eq!(to_plain("i <3 you"), "i <3 you");
        assert_eq!(to_plain("R&D; AT&T"), "R&D; AT&T");
    }

    #[test]
    fn anchors_become_links_over_their_label() {
        let parsed = parse("  <b>Ada</b>: see <a href=\"https://x.test/?a=1&amp;b=2\">this pull</a> &amp; reply");
        assert_eq!(parsed.text, "Ada: see this pull & reply");
        assert_eq!(parsed.links, [link(&parsed.text, "this pull", "https://x.test/?a=1&b=2")]);
    }

    #[test]
    fn anchor_attributes_are_read_loosely() {
        let parsed = parse("<A class='x' data-href=\"https://wrong.test\" HREF = 'mailto:a@b.test'>mail</A>");
        assert_eq!(parsed.links, [link(&parsed.text, "mail", "mailto:a@b.test")]);
        // Unclosed anchors run to the end of the text.
        let parsed = parse("go <a href=\"http://x.test\">here");
        assert_eq!(parsed.links, [link(&parsed.text, "here", "http://x.test")]);
    }

    #[test]
    fn links_that_would_not_open_a_web_page_or_mail_are_plain_text() {
        for target in ["file:///etc/passwd", "javascript:alert(1)", "steam://run/1", "/bin/sh", "", "https://"] {
            let parsed = parse(&format!("<a href=\"{target}\">click</a>"));
            assert_eq!(parsed, Text { text: "click".into(), links: vec![] }, "{target}");
        }
        assert_eq!(parse("<a>no target</a>").links, []);
    }

    #[test]
    fn bare_urls_become_links_without_trailing_punctuation() {
        let parsed = parse("see https://x.test/a?b=1, then (http://y.test/path). done");
        assert_eq!(
            parsed.links,
            [
                link(&parsed.text, "https://x.test/a?b=1", "https://x.test/a?b=1"),
                link(&parsed.text, "http://y.test/path", "http://y.test/path"),
            ]
        );
        assert_eq!(parse("just https:// alone").links, []);
    }

    #[test]
    fn a_url_used_as_anchor_label_is_linked_once_to_the_anchor_target() {
        let parsed = parse("<a href=\"https://real.test\">https://shown.test</a>");
        assert_eq!(parsed.links, [link(&parsed.text, "https://shown.test", "https://real.test")]);
    }
}
