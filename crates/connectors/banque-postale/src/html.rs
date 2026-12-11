// SPDX-License-Identifier: AGPL-3.0-or-later
//! A small, fail-closed reader for the bank's server-rendered pages.
//!
//! La Banque Postale publishes no API: the connector reads XHTML. Pulling in a
//! full HTML parser would mean a new, vetted third-party dependency for a
//! handful of well-known markup shapes, so this module keeps the subset it
//! needs: find a tag, find its inner markup, read one attribute, and turn a
//! fragment into text. It never guesses: a tag that is not closed, an
//! attribute that is not there, or an entity it does not know is left as is,
//! and the caller decides whether that is a format change.
//!
//! Bank text is untrusted input. Nothing here interprets markup, runs a script
//! or follows a URL; [`super::protocol::resolve`] is the only way out.

/// One opening or closing tag found in the page.
#[derive(Debug, Clone, Copy)]
pub struct Tag<'a> {
    /// Byte offset of the `<`.
    pub start: usize,
    /// Lower-cased comparison is the caller's job; this is the source text.
    pub name: &'a str,
    /// Everything between the name and the closing `>`, as served.
    pub attrs: &'a str,
    /// Byte offset of the closing `>`.
    pub open_end: usize,
    pub closing: bool,
    pub self_closing: bool,
}

/// The next tag at or after `from`, skipping comments and doctypes.
pub fn next_tag(html: &str, from: usize) -> Option<Tag<'_>> {
    let bytes = html.as_bytes();
    let mut at = from;
    while at < html.len() {
        let found = html[at..].find('<')?;
        let start = at + found;
        if html[start..].starts_with("<!--") {
            at = start + html[start + 4..].find("-->").map(|p| p + 4 + 3)?;
            continue;
        }
        if html[start..].starts_with("<!") || html[start..].starts_with("<?") {
            at = start + html[start..].find('>').map(|p| p + 1)?;
            continue;
        }
        let mut i = start + 1;
        let closing = bytes.get(i) == Some(&b'/');
        if closing {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
            i += 1;
        }
        if i == name_start {
            at = start + 1;
            continue;
        }
        let name = &html[name_start..i];
        let rel_end = html[i..].find('>')?;
        let open_end = i + rel_end;
        let attrs = &html[i..open_end];
        return Some(Tag {
            start,
            name,
            attrs,
            open_end,
            closing,
            self_closing: attrs.trim_end().ends_with('/'),
        });
    }
    None
}

/// The inner markup of `tag`, and the offset just after its closing tag.
/// `None` when the element is never closed: a truncated page.
pub fn contents<'a>(html: &'a str, tag: &Tag<'a>) -> Option<(&'a str, usize)> {
    if tag.closing || tag.self_closing {
        return Some(("", tag.open_end + 1));
    }
    let mut depth = 1usize;
    let mut at = tag.open_end + 1;
    while at < html.len() {
        let next = next_tag(html, at)?;
        if next.name.eq_ignore_ascii_case(tag.name) {
            if next.closing {
                depth -= 1;
                if depth == 0 {
                    return Some((&html[tag.open_end + 1..next.start], next.open_end + 1));
                }
            } else if !next.self_closing {
                depth += 1;
            }
        }
        at = next.open_end + 1;
    }
    None
}

/// Every opening tag named `name`, in document order.
pub fn find_tags<'a>(html: &'a str, name: &str) -> Vec<Tag<'a>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < html.len() {
        let Some(tag) = next_tag(html, at) else {
            break;
        };
        if !tag.closing && tag.name.eq_ignore_ascii_case(name) {
            out.push(tag);
        }
        at = tag.open_end + 1;
    }
    out
}

/// One attribute of an opening tag, as served (entities not decoded).
pub fn attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let bytes = attrs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        let key_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'/' | b'>')
        {
            i += 1;
        }
        let key = &attrs[key_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if key.is_empty() {
            i += 1;
            continue;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let value;
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            let value_start = i + 1;
            let value_end = value_start + attrs[value_start..].find(quote as char)?;
            value = &attrs[value_start..value_end];
            i = value_end + 1;
        } else {
            let value_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            value = &attrs[value_start..i];
        }
        if key.eq_ignore_ascii_case(name) {
            return Some(value);
        }
    }
    None
}

/// Whether the `class` attribute holds `wanted` as one whole token.
pub fn has_class(attrs: &str, wanted: &str) -> bool {
    attr(attrs, "class").is_some_and(|classes| classes.split_whitespace().any(|t| t == wanted))
}

/// The inner markup of every element named `tag` whose class holds `class`.
pub fn by_class<'a>(html: &'a str, tag: &str, class: &str) -> Vec<&'a str> {
    find_tags(html, tag)
        .into_iter()
        .filter(|t| has_class(t.attrs, class))
        .filter_map(|t| contents(html, &t).map(|(inner, _)| inner))
        .collect()
}

/// The inner markup of the element named `tag` with this `id`.
pub fn by_id<'a>(html: &'a str, tag: &str, id: &str) -> Option<&'a str> {
    find_tags(html, tag)
        .into_iter()
        .find(|t| attr(t.attrs, "id") == Some(id))
        .and_then(|t| contents(html, &t).map(|(inner, _)| inner))
}

/// The inner markup of every element named `tag`.
pub fn by_tag<'a>(html: &'a str, tag: &str) -> Vec<&'a str> {
    find_tags(html, tag)
        .into_iter()
        .filter_map(|t| contents(html, &t).map(|(inner, _)| inner))
        .collect()
}

/// Decodes the entities the bank's pages use. An unknown entity is kept as
/// written: it is part of the label, not a format change.
pub fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        let Some(semicolon) = after.find(';').filter(|&p| p <= 12) else {
            out.push_str(after);
            return out;
        };
        let entity = &after[1..semicolon];
        match decode_entity(entity) {
            Some(decoded) => {
                out.push_str(&decoded);
                rest = &after[semicolon + 1..];
            }
            None => {
                out.push('&');
                rest = &after[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<String> {
    Some(match entity {
        "amp" => "&".to_owned(),
        "lt" => "<".to_owned(),
        "gt" => ">".to_owned(),
        "quot" => "\"".to_owned(),
        "apos" => "'".to_owned(),
        "nbsp" => "\u{a0}".to_owned(),
        "deg" => "°".to_owned(),
        "euro" => "€".to_owned(),
        // The bank writes a negative amount with a typographic minus on some
        // pages (the reference implementation normalises the same character).
        "minus" => "\u{2212}".to_owned(),
        _ => {
            let number = entity.strip_prefix('#')?;
            let code = match number
                .strip_prefix('x')
                .or_else(|| number.strip_prefix('X'))
            {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse::<u32>().ok()?,
            };
            return char::from_u32(code).map(String::from);
        }
    })
}

/// The visible text of a markup fragment: tags removed, entities decoded,
/// whitespace runs collapsed to one space.
pub fn text(fragment: &str) -> String {
    let mut out = String::with_capacity(fragment.len());
    let mut at = 0;
    while at < fragment.len() {
        match fragment[at..].find('<') {
            Some(0) => match fragment[at..].find('>') {
                Some(end) => at += end + 1,
                None => break,
            },
            Some(offset) => {
                out.push_str(&fragment[at..at + offset]);
                at += offset;
            }
            None => {
                out.push_str(&fragment[at..]);
                break;
            }
        }
    }
    unescape(&out)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARD: &str = r#"<div class="account-resume2020 account-resume--ccp"><div class="cartridge"><h3 class="title"><a href="/x.ea?a=1&amp;b=2"><span class="pseudo-h3">Compte Bancaire </span><span>N&deg; 000&nbsp;00000001</span></a></h3><p class="amount-euro"><span class="lib sr-only">Solde </span>- 1&#8239;234,56&#8239;&euro;</p></div></div>"#;

    #[test]
    fn a_tag_is_found_with_its_attributes() {
        let tag = next_tag(CARD, 0).expect("first tag");
        assert_eq!(tag.name, "div");
        assert_eq!(
            attr(tag.attrs, "class"),
            Some("account-resume2020 account-resume--ccp")
        );
        assert!(has_class(tag.attrs, "account-resume2020"));
        assert!(!has_class(tag.attrs, "account-resume"));
    }

    #[test]
    fn nested_elements_close_where_they_should() {
        let inner = by_class(CARD, "div", "account-resume2020")
            .into_iter()
            .next()
            .expect("card");
        assert!(inner.contains("amount-euro"));
        assert!(!inner.contains("account-resume2020"));
        let anchors = find_tags(CARD, "a");
        assert_eq!(anchors.len(), 1);
        assert_eq!(attr(anchors[0].attrs, "href"), Some("/x.ea?a=1&amp;b=2"));
    }

    #[test]
    fn entities_and_text_are_decoded() {
        assert_eq!(unescape("a&amp;b"), "a&b");
        assert_eq!(unescape("N&deg; 000&nbsp;00000001"), "N° 000\u{a0}00000001");
        assert_eq!(
            unescape("1&#8239;234,56&#8239;&euro;"),
            "1\u{202f}234,56\u{202f}€"
        );
        assert_eq!(unescape("&unknown; &amp;"), "&unknown; &");
        assert_eq!(unescape("&minus; 12,50"), "\u{2212} 12,50");
        assert_eq!(
            text("<p><span>Solde </span>- 1 234,56 €</p>"),
            "Solde - 1 234,56 €"
        );
        assert_eq!(text("  a\n\t b  "), "a b");
    }

    #[test]
    fn an_unclosed_element_is_not_invented() {
        let truncated = "<div class=\"x\"><p>text";
        assert!(by_class(truncated, "div", "x").is_empty());
        assert_eq!(next_tag(truncated, 0).map(|t| t.name), Some("div"));
    }

    #[test]
    fn an_element_by_id_is_read_once() {
        let page = "<table id=\"mouvementsTable\"><tr>1</tr></table><p>x</p>";
        assert_eq!(by_id(page, "table", "mouvementsTable"), Some("<tr>1</tr>"));
        assert_eq!(by_id(page, "table", "other"), None);
    }
}
