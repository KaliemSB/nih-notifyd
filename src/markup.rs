//! Notification bodies may carry a small HTML-like markup (`<b>`, `<i>`, `<u>`,
//! `<a href>`, `<img>`). Toasts show plain text, so tags are dropped and
//! entities decoded.

/// Strip markup tags and decode entities.
pub fn to_plain(body: &str) -> String {
    let mut plain = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(start) = rest.find(['<', '&']) {
        plain.push_str(&rest[..start]);
        rest = &rest[start..];
        let consumed = if rest.starts_with('<') { tag(rest, &mut plain) } else { entity(rest, &mut plain) };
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
    plain.trim().to_string()
}

/// Consume a tag at the start of `text`, returning its length.
fn tag(text: &str, plain: &mut String) -> Option<usize> {
    let end = text.find('>')?;
    let inner = text[1..end].trim_start_matches('/');
    let name: String = inner.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
    let after_name = inner[name.len()..].chars().next();
    let looks_like_tag = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && after_name.is_none_or(|c| c.is_whitespace() || c == '/')
        && !inner.contains('<');
    if !looks_like_tag {
        return None;
    }
    if name.eq_ignore_ascii_case("br") {
        plain.push('\n');
    }
    Some(end + 1)
}

/// Consume an entity at the start of `text`, returning its length.
fn entity(text: &str, plain: &mut String) -> Option<usize> {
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
    plain.push(decoded);
    Some(end + 1)
}

#[cfg(test)]
mod tests {
    use super::to_plain;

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
}
