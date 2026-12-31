//! Byte decoding for `TextDecoder` and XHR `overrideMimeType` (WHATWG Encoding Standard).
//! Before, `TextDecoder` read every input as UTF-8 whatever encoding it was given (and
//! reported the label back as if it had worked); it had no `fatal` or `ignoreBOM`, and
//! a stream split inside a character lost it. This decodes UTF-8, UTF-16LE/BE,
//! windows-1252 (with its Latin-1 and ASCII labels) and x-user-defined, and names any
//! other label as unsupported so `TextDecoder` throws instead of decoding it wrongly.

use priti12::{Value, Vm};

use crate::host::{arg, arg_str, array, global_set, host_fn, js_str};

/// An encoding this decoder supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    Windows1252,
    XUserDefined,
}

impl Encoding {
    /// The encoding for a label (Encoding Standard §4.2), or None when it isn't supported.
    pub fn for_label(label: &str) -> Option<Self> {
        let l = label.trim_matches(|c: char| c.is_ascii_whitespace()).to_ascii_lowercase();
        Some(match l.as_str() {
            "unicode-1-1-utf-8" | "unicode11utf8" | "unicode20utf8" | "utf-8" | "utf8" | "x-unicode20utf8" => Self::Utf8,
            "csunicode" | "iso-10646-ucs-2" | "ucs-2" | "unicode" | "unicodefeff" | "utf-16" | "utf-16le" => Self::Utf16Le,
            "unicodefffe" | "utf-16be" => Self::Utf16Be,
            "ansi_x3.4-1968" | "ascii" | "cp1252" | "cp819" | "csisolatin1" | "ibm819" | "iso-8859-1" | "iso-ir-100"
            | "iso8859-1" | "iso88591" | "iso_8859-1" | "iso_8859-1:1987" | "l1" | "latin1" | "us-ascii" | "windows-1252"
            | "x-cp1252" => Self::Windows1252,
            "x-user-defined" => Self::XUserDefined,
            _ => return None,
        })
    }

    /// The encoding's name as `TextDecoder.encoding` gives it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::Utf16Le => "utf-16le",
            Self::Utf16Be => "utf-16be",
            Self::Windows1252 => "windows-1252",
            Self::XUserDefined => "x-user-defined",
        }
    }
}

const W1252_HIGH: [u16; 32] = [
    0x20AC, 0x0081, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0x008D, 0x017D, 0x008F,
    0x0090, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x009D, 0x017E, 0x0178,
];

/// The result of decoding a chunk: the text, how many trailing bytes belong to a
/// character the next chunk finishes, and whether an error was met (for `fatal`).
pub struct Decoded {
    pub text: String,
    pub pending: usize,
    pub error: bool,
}

/// Decodes `bytes`. With `stream`, an unfinished character at the end is left as
/// `pending` instead of becoming U+FFFD.
pub fn decode(enc: Encoding, bytes: &[u8], stream: bool) -> Decoded {
    let mut error = false;
    let mut text = String::with_capacity(bytes.len());
    let mut pending = 0;
    match enc {
        Encoding::Utf8 => {
            let mut rest = bytes;
            loop {
                match std::str::from_utf8(rest) {
                    Ok(s) => {
                        text.push_str(s);
                        break;
                    }
                    Err(e) => {
                        let good = e.valid_up_to();
                        text.push_str(std::str::from_utf8(&rest[..good]).unwrap_or(""));
                        match e.error_len() {
                            Some(n) => {
                                error = true;
                                text.push('\u{FFFD}');
                                rest = &rest[good + n..];
                            }
                            None => {
                                // Cut off at the end.
                                if stream {
                                    pending = rest.len() - good;
                                } else {
                                    error = true;
                                    text.push('\u{FFFD}');
                                }
                                break;
                            }
                        }
                    }
                }
            }
        }
        Encoding::Utf16Le | Encoding::Utf16Be => {
            let mut units: Vec<u16> = bytes
                .as_chunks::<2>().0.iter()
                .map(|p| if enc == Encoding::Utf16Le { u16::from_le_bytes([p[0], p[1]]) } else { u16::from_be_bytes([p[0], p[1]]) })
                .collect();
            let odd = bytes.len() % 2;
            // A lead surrogate at the end waits for its trail when streaming.
            let mut held = 0;
            if stream && units.last().is_some_and(|u| (0xD800..0xDC00).contains(u)) {
                units.pop();
                held = 2;
            }
            for c in char::decode_utf16(units.iter().copied()) {
                match c {
                    Ok(c) => text.push(c),
                    Err(_) => {
                        error = true;
                        text.push('\u{FFFD}');
                    }
                }
            }
            if odd == 1 {
                if stream {
                    pending = held + 1;
                } else {
                    error = true;
                    text.push('\u{FFFD}');
                }
            } else {
                pending = held;
            }
        }
        Encoding::Windows1252 => {
            for &b in bytes {
                let cp = if (0x80..0xA0).contains(&b) { W1252_HIGH[(b - 0x80) as usize] } else { b as u16 };
                text.push(char::from_u32(cp as u32).unwrap_or('\u{FFFD}'));
            }
        }
        Encoding::XUserDefined => {
            for &b in bytes {
                let cp = if b < 0x80 { b as u32 } else { 0xF780 + (b as u32 - 0x80) };
                text.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
            }
        }
    }
    Decoded { text, pending, error }
}

/// Strips a byte order mark for `enc` from the start of `bytes`.
pub fn strip_bom(enc: Encoding, bytes: &[u8]) -> &[u8] {
    let bom: &[u8] = match enc {
        Encoding::Utf8 => &[0xEF, 0xBB, 0xBF],
        Encoding::Utf16Le => &[0xFF, 0xFE],
        Encoding::Utf16Be => &[0xFE, 0xFF],
        _ => return bytes,
    };
    bytes.strip_prefix(bom).unwrap_or(bytes)
}

/// The charset parameter of a MIME type string, if any.
pub fn charset_of(mime: &str) -> Option<&str> {
    mime.split(';').skip(1).find_map(|p| {
        let (k, v) = p.split_once('=')?;
        k.trim().eq_ignore_ascii_case("charset").then(|| v.trim().trim_matches('"'))
    })
}

/// Installs `__nirvanaEncodingName(label)` (the supported name, or null) and
/// `__nirvanaTextDecode(name, bytes, stream, stripBom)` -> [text, pendingBytes, hadError].
pub fn install(vm: &mut Vm) {
    let name_fn = host_fn(vm, "__nirvanaEncodingName", 1, |vm, _this, args, _| {
        let label = arg_str(vm, args, 0)?;
        Ok(Encoding::for_label(&label).map(|e| js_str(e.name())).unwrap_or(Value::Null))
    });
    global_set(vm, "__nirvanaEncodingName", Value::Object(name_fn));
    let decode_fn = host_fn(vm, "__nirvanaTextDecode", 4, |vm, _this, args, _| {
        let label = arg_str(vm, args, 0)?;
        let Some(enc) = Encoding::for_label(&label) else {
            return Err(vm.range_error(&format!("The encoding label provided ('{label}') is invalid.")));
        };
        let bytes = priti12::typed_array::bytes_of(vm, &arg(args, 1)).unwrap_or_default();
        let stream = arg(args, 2).truthy();
        let strip = arg(args, 3).truthy();
        let input = if strip { strip_bom(enc, &bytes) } else { &bytes };
        let d = decode(enc, input, stream);
        Ok(array(vm, vec![js_str(&d.text), Value::Number(d.pending as f64), Value::Bool(d.error)]))
    });
    global_set(vm, "__nirvanaTextDecode", Value::Object(decode_fn));
}
