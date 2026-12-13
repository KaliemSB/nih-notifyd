//! Notification bodies may carry a small HTML-like markup: `<b>`, `<i>`, `<u>`,
//! `<a href>` and `<img src alt>`. This turns a body into plain text plus the
//! ranges of it that are styled, clickable, or stand in for an image.
//!
//! Senders are sloppy, so parsing is lenient: a `<` or `&` that does not start
//! a tag or an entity is kept as it is, unknown tags are dropped, and tags left
//! open run to the end of the text.

use std::ops::Range;

/// Schemes a link may open. Any application can send a notification, so links that
/// would launch local files or arbitrary protocol handlers are not made clickable.
const LINK_SCHEMES: [&str; 3] = ["https://", "http://", "mailto:"];
/// Schemes recognised when a URL appears in the text without an anchor around it.
const BARE_URL_SCHEMES: [&str; 2] = ["https://", "http://"];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StyleRun {
    pub range: Range<usize>,
    pub style: Style,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    /// Byte range of the link's label within the text.
    pub range: Range<usize>,
    pub url: String,
}

/// An `<img>` in the body. Its alternative text is part of the text.
#[derive(Clone, Debug, PartialEq)]
pub struct BodyImage {
    pub source: String,
    /// Byte range of the alternative text; empty when the image has none.
    pub alt: Range<usize>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Text {
    pub text: String,
    /// Styled ranges, in order of appearance, never overlapping.
    pub styles: Vec<StyleRun>,
    /// In order of appearance, never overlapping.
    pub links: Vec<Link>,
    pub images: Vec<BodyImage>,
}

impl Text {
    /// Cut a range out of the text, moving everything after it along.
    pub fn remove(&mut self, removed: Range<usize>) {
        let removed = removed.start.min(self.text.len())..removed.end.min(self.text.len());
        if removed.is_empty() {
            return;
        }
        self.text.replace_range(removed.clone(), "");
        let moved = |position: usize| {
            if position <= removed.start {
                position
            } else if position >= removed.end {
                position - removed.len()
            } else {
                removed.start
            }
        };
        let moved_range = |range: &Range<usize>| moved(range.start)..moved(range.end);
        self.styles.iter_mut().for_each(|run| run.range = moved_range(&run.range));
        self.links.iter_mut().for_each(|link| link.range = moved_range(&link.range));
        self.images.iter_mut().for_each(|image| image.alt = moved_range(&image.alt));
        // Styles and links that were entirely inside the removed range are gone.
        self.styles.retain(|run| !run.range.is_empty());
        self.links.retain(|link| !link.range.is_empty());
    }

    /// Trim surrounding whitespace.
    pub fn trim(&mut self) {
        let end = self.text.trim_end().len();
        self.remove(end..self.text.len());
        let leading = self.text.len() - self.text.trim_start().len();
        self.remove(0..leading);
    }
}

/// Strip markup tags and decode entities.
pub fn to_plain(body: &str) -> String {
    parse(body).text
}

/// Read a body into text and the ranges of it that carry meaning.
pub fn parse(body: &str) -> Text {
    let mut parser = Parser::default();
    let mut rest = body;
    while let Some(start) = rest.find(['<', '&']) {
        parser.text.push_str(&rest[..start]);
        rest = &rest[start..];
        let consumed = if rest.starts_with('<') {
            tag(rest).map(|(length, tag)| {
                parser.apply(tag);
                length
            })
        } else {
            entity(rest).map(|(length, decoded)| {
                parser.text.push(decoded);
                length
            })
        };
        match consumed {
            Some(length) => rest = &rest[length..],
            None => {
                // A literal `<` or `&`, as in "1 < 2" or "R&D".
                parser.text.push_str(&rest[..1]);
                rest = &rest[1..];
            }
        }
    }
    parser.text.push_str(rest);
    parser.finish()
}

#[derive(Clone, Copy)]
enum Styling {
    Bold,
    Italic,
    Underline,
}

enum Tag {
    LineBreak,
    Style { styling: Styling, closing: bool },
    AnchorOpen(String),
    AnchorClose,
    Image { source: String, alt: String },
    Other,
}

#[derive(Default)]
struct Parser {
    text: String,
    styles: Vec<StyleRun>,
    links: Vec<Link>,
    images: Vec<BodyImage>,
    /// How many `<b>`, `<i>` and `<u>` are open, so nested tags close correctly.
    depth: [u32; 3],
    /// Where the text with the current style began.
    run_start: usize,
    /// Start of the label and target of the anchor being read.
    anchor: Option<(usize, String)>,
}

impl Parser {
    fn style(&self) -> Style {
        Style { bold: self.depth[0] > 0, italic: self.depth[1] > 0, underline: self.depth[2] > 0 }
    }

    fn apply(&mut self, tag: Tag) {
        match tag {
            Tag::LineBreak => self.text.push('\n'),
            Tag::Style { styling, closing } => {
                let before = self.style();
                let depth = &mut self.depth[styling as usize];
                *depth = if closing { depth.saturating_sub(1) } else { *depth + 1 };
                if self.style() != before {
                    self.end_run(before);
                }
            }
            Tag::AnchorOpen(url) => {
                self.end_anchor();
                self.anchor = Some((self.text.len(), url));
            }
            Tag::AnchorClose => self.end_anchor(),
            Tag::Image { source, alt } => {
                let start = self.text.len();
                self.text.push_str(&alt);
                self.images.push(BodyImage { source, alt: start..self.text.len() });
            }
            Tag::Other => {}
        }
    }

    /// Record the text since the last style change as a run of `style`.
    fn end_run(&mut self, style: Style) {
        let end = self.text.len();
        if style != Style::default() && self.run_start < end {
            self.styles.push(StyleRun { range: self.run_start..end, style });
        }
        self.run_start = end;
    }

    fn end_anchor(&mut self) {
        let end = self.text.len();
        if let Some((start, url)) = self.anchor.take()
            && start < end
            && is_allowed(&url)
        {
            self.links.push(Link { range: start..end, url });
        }
    }

    fn finish(mut self) -> Text {
        self.end_run(self.style());
        self.end_anchor();
        add_bare_urls(&self.text, &mut self.links);
        let mut text =
            Text { text: self.text, styles: self.styles, links: self.links, images: self.images };
        text.trim();
        text
    }
}

/// Read a tag at the start of `text`, returning its length.
fn tag(text: &str) -> Option<(usize, Tag)> {
    let end = text.find('>')?;
    let closing = text[1..end].starts_with('/');
    let inner = text[1..end].trim_start_matches('/');
    let name: String = inner.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
    let attributes = &inner[name.len()..];
    let looks_like_tag = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && attributes.chars().next().is_none_or(|c| c.is_whitespace() || c == '/')
        && !inner.contains('<');
    if !looks_like_tag {
        return None;
    }
    let tag = match name.to_ascii_lowercase().as_str() {
        "br" => Tag::LineBreak,
        "b" => Tag::Style { styling: Styling::Bold, closing },
        "i" => Tag::Style { styling: Styling::Italic, closing },
        "u" => Tag::Style { styling: Styling::Underline, closing },
        "a" if closing => Tag::AnchorClose,
        // An anchor without a target still has to pair up with its closing tag.
        "a" => Tag::AnchorOpen(attribute(attributes, "href").unwrap_or_default()),
        "img" if !closing => Tag::Image {
            source: attribute(attributes, "src").unwrap_or_default(),
            alt: attribute(attributes, "alt").unwrap_or_default(),
        },
        _ => Tag::Other,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn range(text: &str, part: &str) -> Range<usize> {
        let start = text.find(part).unwrap();
        start..start + part.len()
    }

    fn link(text: &str, label: &str, url: &str) -> Link {
        Link { range: range(text, label), url: url.to_string() }
    }

    fn run(text: &str, part: &str, bold: bool, italic: bool, underline: bool) -> StyleRun {
        StyleRun { range: range(text, part), style: Style { bold, italic, underline } }
    }

    #[test]
    fn strips_tags_and_keeps_their_text() {
        assert_eq!(to_plain("<b>Ada</b>: see <a href=\"https://x.test/?a=1\">this</a>"), "Ada: see this");
        assert_eq!(to_plain("one<br/>two<BR>three"), "one\ntwo\nthree");
        assert_eq!(to_plain("<span foreground=\"red\">text</span>"), "text");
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
    fn bold_italic_and_underline_become_style_runs() {
        let parsed = parse("plain <b>bold</b> <I>italic</I> <u>under</u> end");
        assert_eq!(parsed.text, "plain bold italic under end");
        assert_eq!(
            parsed.styles,
            [
                run(&parsed.text, "bold", true, false, false),
                run(&parsed.text, "italic", false, true, false),
                run(&parsed.text, "under", false, false, true),
            ]
        );
    }

    #[test]
    fn nested_styles_split_into_runs_that_do_not_overlap() {
        let parsed = parse("<b>one <i>two</i> three</b>");
        assert_eq!(
            parsed.styles,
            [
                run(&parsed.text, "one ", true, false, false),
                run(&parsed.text, "two", true, true, false),
                run(&parsed.text, " three", true, false, false),
            ]
        );
        // The same tag nested in itself ends with its outermost closing tag.
        let parsed = parse("<b>a<b>b</b>c</b>d");
        assert_eq!(parsed.styles, [run(&parsed.text, "abc", true, false, false)]);
    }

    #[test]
    fn unbalanced_style_tags_are_tolerated() {
        let parsed = parse("a </b>b <i>c");
        assert_eq!(parsed.text, "a b c");
        assert_eq!(parsed.styles, [run(&parsed.text, "c", false, true, false)]);
    }

    #[test]
    fn anchors_become_links_over_their_label() {
        let parsed = parse("  <b>Ada</b>: see <a href=\"https://x.test/?a=1&amp;b=2\">this pull</a> &amp; reply");
        assert_eq!(parsed.text, "Ada: see this pull & reply");
        assert_eq!(parsed.links, [link(&parsed.text, "this pull", "https://x.test/?a=1&b=2")]);
        assert_eq!(parsed.styles, [run(&parsed.text, "Ada", true, false, false)]);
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
            assert_eq!(parsed, Text { text: "click".into(), ..Default::default() }, "{target}");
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

    #[test]
    fn images_leave_their_alternative_text_in_the_body() {
        let parsed = parse("look: <img src=\"/tmp/cat.png\" alt=\"a cat\"/> and <img src='/tmp/dog.png'>");
        assert_eq!(parsed.text, "look: a cat and");
        assert_eq!(
            parsed.images,
            [
                BodyImage { source: "/tmp/cat.png".into(), alt: range(&parsed.text, "a cat") },
                BodyImage { source: "/tmp/dog.png".into(), alt: 15..15 },
            ]
        );
    }

    #[test]
    fn removing_a_range_moves_what_follows_and_drops_what_was_inside() {
        let mut parsed = parse("<img src=\"/a.png\" alt=\"pic\"> <b>bold</b> <a href=\"https://x.test\">link</a>");
        assert_eq!(parsed.text, "pic bold link");
        let alt = parsed.images[0].alt.clone();
        parsed.remove(alt);
        parsed.trim();
        assert_eq!(parsed.text, "bold link");
        assert_eq!(parsed.styles, [run(&parsed.text, "bold", true, false, false)]);
        assert_eq!(parsed.links, [link(&parsed.text, "link", "https://x.test")]);
        assert!(parsed.images[0].alt.is_empty());
    }

    #[test]
    fn trimming_keeps_ranges_on_the_text() {
        let parsed = parse("  \n<b> padded </b>  ");
        assert_eq!(parsed.text, "padded");
        assert_eq!(parsed.styles, [run(&parsed.text, "padded", true, false, false)]);
    }
}
