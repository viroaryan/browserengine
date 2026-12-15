//! CSSOM serialization of colors in inline style values.
//!
//! Browsers read back `el.style.color = '#252B3B'` as `rgb(37, 43, 59)`: hex, `rgb()`,
//! `rgba()`, `hsl()` and `hsla()` colors are stored in their canonical `rgb()` /
//! `rgba()` form (CSSOM "serialize a CSS component value"). Pages compare against that
//! exact text, so the inline style keeps colors the way browsers write them. Color
//! keywords (`red`, `transparent`, `currentcolor`) keep their names, as in browsers.

/// Rewrites every hex, `rgb[a]()` and `hsl[a]()` color in `value` into canonical form.
/// Custom properties (`--x`) keep their text untouched, as do strings and `url()`.
pub fn normalize_style_value(prop: &str, value: &str) -> String {
    if prop.starts_with("--") || !value.contains(['#', '(']) {
        return value.to_string();
    }
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(value.len() + 8);
    let mut i = 0;
    while i < value.len() {
        let c = bytes[i];
        // Strings pass through whole.
        if c == b'"' || c == b'\'' {
            let end = skip_string(value, i);
            out.push_str(&value[i..end]);
            i = end;
            continue;
        }
        let at_token_start = i == 0 || matches!(bytes[i - 1], b' ' | b',' | b'(' | b'/' | b'\t' | b'\n');
        if c == b'#' && at_token_start {
            let end = i + 1 + value[i + 1..].bytes().take_while(u8::is_ascii_alphanumeric).count();
            if let Some(rgba) = parse_hex(&value[i + 1..end]) {
                out.push_str(&serialize_rgba(rgba));
                i = end;
                continue;
            }
        }
        if c.is_ascii_alphabetic() && at_token_start {
            let name_end = i + value[i..].bytes().take_while(|b| b.is_ascii_alphabetic() || *b == b'-').count();
            let name = value[i..name_end].to_ascii_lowercase();
            if bytes.get(name_end) == Some(&b'(') {
                let close = matching_paren(value, name_end);
                if name == "url" || close.is_none() {
                    let end = close.map_or(value.len(), |c| c + 1);
                    out.push_str(&value[i..end]);
                    i = end;
                    continue;
                }
                let close = close.unwrap_or(value.len());
                let args = &value[name_end + 1..close];
                let parsed = match name.as_str() {
                    "rgb" | "rgba" => parse_rgb_args(args),
                    "hsl" | "hsla" => parse_hsl_args(args),
                    _ => None,
                };
                if let Some(rgba) = parsed {
                    out.push_str(&serialize_rgba(rgba));
                } else {
                    // Other functions (calc(), var(), gradients) may hold colors inside.
                    out.push_str(&value[i..=name_end]);
                    out.push_str(&normalize_style_value(prop, args));
                    out.push(')');
                }
                i = close + 1;
                continue;
            }
            out.push_str(&value[i..name_end]);
            i = name_end;
            continue;
        }
        let ch = value[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// A color as 8-bit red, green, blue and an alpha in 0..=1.
type Rgba = (u8, u8, u8, f64);

fn skip_string(s: &str, start: usize) -> usize {
    let quote = s.as_bytes()[start];
    let mut i = start + 1;
    let b = s.as_bytes();
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            q if q == quote => return i + 1,
            _ => i += 1,
        }
    }
    s.len()
}

fn matching_paren(s: &str, open: usize) -> Option<usize> {
    let mut depth = 0i32;
    let b = s.as_bytes();
    let mut i = open;
    while i < b.len() {
        match b[i] {
            b'"' | b'\'' => {
                i = skip_string(s, i);
                continue;
            }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn parse_hex(h: &str) -> Option<Rgba> {
    if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let nib = |i: usize| u8::from_str_radix(&h[i..=i], 16).ok().map(|v| v * 17);
    let byte = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    match h.len() {
        3 => Some((nib(0)?, nib(1)?, nib(2)?, 1.0)),
        4 => Some((nib(0)?, nib(1)?, nib(2)?, f64::from(nib(3)?) / 255.0)),
        6 => Some((byte(0)?, byte(2)?, byte(4)?, 1.0)),
        8 => Some((byte(0)?, byte(2)?, byte(4)?, f64::from(byte(6)?) / 255.0)),
        _ => None,
    }
}

/// Splits color function arguments in either the legacy comma form or the modern
/// space form with an optional `/ alpha`.
fn split_args(args: &str) -> Option<(Vec<&str>, Option<&str>)> {
    let args = args.trim();
    if args.contains(['(', '"', '\'']) {
        return None; // calc(), var(): leave for the cascade to resolve.
    }
    if args.contains(',') {
        let parts: Vec<&str> = args.split(',').map(str::trim).collect();
        return match parts.len() {
            3 => Some((parts, None)),
            4 => Some((parts[..3].to_vec(), Some(parts[3]))),
            _ => None,
        };
    }
    let (main, alpha) = match args.split_once('/') {
        Some((m, a)) => (m, Some(a.trim())),
        None => (args, None),
    };
    let parts: Vec<&str> = main.split_whitespace().collect();
    (parts.len() == 3).then_some((parts, alpha))
}

fn parse_alpha(a: Option<&str>) -> Option<f64> {
    let Some(a) = a else { return Some(1.0) };
    let v = if let Some(p) = a.strip_suffix('%') { p.parse::<f64>().ok()? / 100.0 } else { a.parse::<f64>().ok()? };
    v.is_finite().then_some(v.clamp(0.0, 1.0))
}

fn channel(c: &str) -> Option<u8> {
    let v = if let Some(p) = c.strip_suffix('%') { p.parse::<f64>().ok()? * 2.55 } else { c.parse::<f64>().ok()? };
    v.is_finite().then(|| v.round().clamp(0.0, 255.0) as u8)
}

fn parse_rgb_args(args: &str) -> Option<Rgba> {
    let (parts, alpha) = split_args(args)?;
    Some((channel(parts[0])?, channel(parts[1])?, channel(parts[2])?, parse_alpha(alpha)?))
}

fn parse_hsl_args(args: &str) -> Option<Rgba> {
    let (parts, alpha) = split_args(args)?;
    let hue = parts[0].trim_end_matches("deg").parse::<f64>().ok()?;
    let pct = |s: &str| s.strip_suffix('%').unwrap_or(s).parse::<f64>().ok().map(|v| (v / 100.0).clamp(0.0, 1.0));
    let (s, l) = (pct(parts[1])?, pct(parts[2])?);
    let h = hue.rem_euclid(360.0) / 360.0;
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let conv = |t: f64| {
        let t = t.rem_euclid(1.0);
        let v = if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        };
        (v * 255.0).round().clamp(0.0, 255.0) as u8
    };
    Some((conv(h + 1.0 / 3.0), conv(h), conv(h - 1.0 / 3.0), parse_alpha(alpha)?))
}

/// Alpha the way browsers print it: the shortest of two or three decimals that maps
/// back to the same 8-bit value.
fn serialize_alpha(a: f64) -> String {
    let byte = (a * 255.0).round();
    let two = (a * 100.0).round() / 100.0;
    let v = if (two * 255.0).round() == byte { two } else { (a * 1000.0).round() / 1000.0 };
    let s = format!("{v}");
    s.strip_prefix("0.").map_or(s.clone(), |rest| format!("0.{rest}"))
}

fn serialize_rgba((r, g, b, a): Rgba) -> String {
    if a >= 1.0 {
        format!("rgb({r}, {g}, {b})")
    } else {
        format!("rgba({r}, {g}, {b}, {})", serialize_alpha(a))
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_style_value as n;

    #[test]
    fn hex_colors_read_back_as_rgb() {
        assert_eq!(n("color", "#252B3B"), "rgb(37, 43, 59)");
        assert_eq!(n("color", "#fff"), "rgb(255, 255, 255)");
        assert_eq!(n("color", "#ff000080"), "rgba(255, 0, 0, 0.5)");
        assert_eq!(n("color", "#0000"), "rgba(0, 0, 0, 0)");
    }

    #[test]
    fn functions_are_canonicalized() {
        assert_eq!(n("color", "rgba(1,2,3,1)"), "rgb(1, 2, 3)");
        assert_eq!(n("color", "rgb(1 2 3 / 50%)"), "rgba(1, 2, 3, 0.5)");
        assert_eq!(n("color", "hsl(120, 100%, 50%)"), "rgb(0, 255, 0)");
        assert_eq!(n("background-color", "hsla(0 100% 50% / .25)"), "rgba(255, 0, 0, 0.25)");
    }

    #[test]
    fn colors_inside_other_values_are_rewritten() {
        assert_eq!(n("border", "1px solid #000"), "1px solid rgb(0, 0, 0)");
        assert_eq!(
            n("background-image", "linear-gradient(90deg, #fff 0%, rgba(0,0,0,.5) 100%)"),
            "linear-gradient(90deg, rgb(255, 255, 255) 0%, rgba(0, 0, 0, 0.5) 100%)"
        );
    }

    #[test]
    fn keywords_strings_urls_and_custom_properties_are_kept() {
        assert_eq!(n("color", "red"), "red");
        assert_eq!(n("color", "transparent"), "transparent");
        assert_eq!(n("mask", "url(#fff)"), "url(#fff)");
        assert_eq!(n("content", "\"#fff\""), "\"#fff\"");
        assert_eq!(n("--accent", "#fff"), "#fff");
        assert_eq!(n("color", "var(--x, #fff)"), "var(--x, rgb(255, 255, 255))");
        assert_eq!(n("width", "calc(100% - 4px)"), "calc(100% - 4px)");
        assert_eq!(n("color", "#ggg"), "#ggg");
    }
}
