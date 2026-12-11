//! HTML character reference resolution (WHATWG HTML §13.2.5.72 – §13.2.5.80).

use crate::entity_table::{MAX_ENTITY_NAME_LEN, NAMED_ENTITIES};

/// Looks up an exact named reference (without the leading `&`, with or without `;`).
pub fn lookup_named(name: &str) -> Option<&'static str> {
    NAMED_ENTITIES
        .binary_search_by(|(k, _)| k.cmp(&name))
        .ok()
        .map(|i| NAMED_ENTITIES[i].1)
}

/// Finds the longest named reference that is a prefix of `input` (which starts right
/// after the `&`). Returns `(matched_name_len_in_chars, replacement)`.
pub fn match_longest_named(input: &[char]) -> Option<(usize, &'static str)> {
    let mut candidate = String::with_capacity(MAX_ENTITY_NAME_LEN);
    for &c in input.iter().take(MAX_ENTITY_NAME_LEN) {
        if c.is_ascii_alphanumeric() {
            candidate.push(c);
        } else {
            if c == ';' {
                candidate.push(c);
            }
            break;
        }
    }
    // Every name is ASCII, so byte length == char count.
    (1..=candidate.len())
        .rev()
        .find_map(|len| lookup_named(&candidate[..len]).map(|v| (len, v)))
}

/// [`match_longest_named`] over text: the length returned is in bytes, which for the
/// all-ASCII names equals the character count.
pub fn match_longest_named_str(input: &str) -> Option<(usize, &'static str)> {
    let bytes = input.as_bytes();
    let mut end = 0;
    while end < bytes.len() && end < MAX_ENTITY_NAME_LEN && bytes[end].is_ascii_alphanumeric() {
        end += 1;
    }
    if end < bytes.len() && end < MAX_ENTITY_NAME_LEN && bytes[end] == b';' {
        end += 1;
    }
    let candidate = &input[..end];
    (1..=candidate.len())
        .rev()
        .find_map(|len| lookup_named(&candidate[..len]).map(|v| (len, v)))
}

/// Maps a numeric character reference code point to the character the spec mandates
/// (§13.2.5.80 numeric character reference end state).
pub fn numeric_reference_char(code: u32) -> char {
    match code {
        0 => '\u{FFFD}',
        c if c > 0x10FFFF => '\u{FFFD}',
        0xD800..=0xDFFF => '\u{FFFD}',
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        c => char::from_u32(c).unwrap_or('\u{FFFD}'),
    }
}

/// Decodes character references in a text run the way the tokenizer's data state does.
///
/// Useful for callers holding attribute-free text outside the tokenizer.
pub fn decode_entities(input: &str) -> String {
    decode_impl(input, false)
}

/// Decodes character references using the attribute-value rules (legacy references
/// without `;` followed by `=` or an alphanumeric are left untouched).
pub fn decode_attribute_entities(input: &str) -> String {
    decode_impl(input, true)
}

fn decode_impl(input: &str, in_attribute: bool) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c != '&' {
            out.push(c);
            i += 1;
            continue;
        }
        let rest = &chars[i + 1..];
        if rest.first() == Some(&'#') {
            if let Some((consumed, ch)) = parse_numeric(&rest[1..]) {
                out.push(ch);
                i += 2 + consumed;
                continue;
            }
            out.push('&');
            i += 1;
            continue;
        }
        if let Some((len, value)) = match_longest_named(rest) {
            let ends_with_semicolon = rest[len - 1] == ';';
            let next = rest.get(len).copied();
            if in_attribute
                && !ends_with_semicolon
                && next.is_some_and(|n| n == '=' || n.is_ascii_alphanumeric())
            {
                out.push('&');
                i += 1;
                continue;
            }
            out.push_str(value);
            i += 1 + len;
            continue;
        }
        out.push('&');
        i += 1;
    }
    out
}

/// Parses the digits of a numeric reference (input starts after `&#`). Returns the
/// number of chars consumed (including an optional `x` prefix and trailing `;`).
fn parse_numeric(input: &[char]) -> Option<(usize, char)> {
    let (hex, start) = match input.first() {
        Some('x') | Some('X') => (true, 1),
        _ => (false, 0),
    };
    let radix = if hex { 16 } else { 10 };
    let mut code: u32 = 0;
    let mut idx = start;
    while let Some(d) = input.get(idx).and_then(|c| c.to_digit(radix)) {
        code = code.saturating_mul(radix).saturating_add(d).min(0x110000);
        idx += 1;
    }
    if idx == start {
        return None;
    }
    if input.get(idx) == Some(&';') {
        idx += 1;
    }
    Some((idx, numeric_reference_char(code)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sorted_and_complete() {
        assert_eq!(NAMED_ENTITIES.len(), 2231);
        assert!(NAMED_ENTITIES.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn longest_match_wins() {
        let input: Vec<char> = "notin;".chars().collect();
        assert_eq!(match_longest_named(&input), Some((6, "\u{2209}")));
        let input: Vec<char> = "notit;".chars().collect();
        assert_eq!(match_longest_named(&input), Some((3, "\u{AC}")));
    }

    #[test]
    fn decodes_text_and_attributes() {
        assert_eq!(decode_entities("a &amp; b &lt;&#x41;&#66;&euro;"), "a & b <AB\u{20AC}");
        assert_eq!(decode_attribute_entities("?a=1&copy=2"), "?a=1&copy=2");
        assert_eq!(decode_entities("&copy=2"), "\u{A9}=2");
        assert_eq!(decode_entities("&#x80;&#0;"), "\u{20AC}\u{FFFD}");
    }
}
