//! Tokenizer. Preprocessor lines (`#version`, `#extension`) are skipped.

use crate::CompileError;
use crate::ast::Pos;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(String),
    Int(u64),
    UInt(u64),
    Float(f64),
    Punct(&'static str),
    Eof,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub pos: Pos,
}

const PUNCTS: &[&str] = &[
    "<<=", ">>=", "++", "--", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "==", "!=", "<=", ">=", "&&", "||", "^^",
    "<<", ">>", "+", "-", "*", "/", "%", "=", "<", ">", "!", "~", "&", "|", "^", "?", ":", ";", ",", ".", "(", ")", "[",
    "]", "{", "}",
];

fn error(pos: Pos, msg: impl Into<String>) -> CompileError {
    CompileError { line: pos.line, col: pos.col, message: msg.into() }
}

pub fn lex(src: &str) -> Result<Vec<Token>, CompileError> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let (mut i, mut line, mut col) = (0usize, 1u32, 1u32);
    let mut line_start = true;
    while i < b.len() {
        let c = b[i];
        if c == b'\n' {
            i += 1;
            line += 1;
            col = 1;
            line_start = true;
            continue;
        }
        if c.is_ascii_whitespace() {
            i += 1;
            col += 1;
            continue;
        }
        if c == b'#' && line_start {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        let next = b.get(i + 1).copied().unwrap_or(0);
        if c == b'/' && next == b'/' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'/' && next == b'*' {
            let start = Pos { line, col };
            i += 2;
            col += 2;
            loop {
                if i + 1 >= b.len() {
                    return Err(error(start, "unterminated comment"));
                }
                if b[i] == b'*' && b[i + 1] == b'/' {
                    i += 2;
                    col += 2;
                    break;
                }
                if b[i] == b'\n' {
                    line += 1;
                    col = 1;
                } else {
                    col += 1;
                }
                i += 1;
            }
            continue;
        }
        line_start = false;
        let pos = Pos { line, col };
        let start = i;
        if c.is_ascii_alphabetic() || c == b'_' {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push(Token { tok: Tok::Ident(src[start..i].to_string()), pos });
        } else if c.is_ascii_digit() || (c == b'.' && next.is_ascii_digit()) {
            let tok = number(b, &mut i, pos)?;
            out.push(Token { tok, pos });
        } else if let Some(p) = PUNCTS.iter().find(|p| b[i..].starts_with(p.as_bytes())) {
            i += p.len();
            out.push(Token { tok: Tok::Punct(p), pos });
        } else {
            let ch = src[i..].chars().next().unwrap_or('?');
            return Err(error(pos, format!("unexpected character '{ch}'")));
        }
        col += (i - start) as u32;
    }
    out.push(Token { tok: Tok::Eof, pos: Pos { line, col } });
    Ok(out)
}

fn number(b: &[u8], i: &mut usize, pos: Pos) -> Result<Tok, CompileError> {
    let start = *i;
    let text = |a: usize, z: usize| std::str::from_utf8(&b[a..z]).unwrap_or("");
    let unsigned = |i: &mut usize| {
        if *i < b.len() && (b[*i] == b'u' || b[*i] == b'U') {
            *i += 1;
            true
        } else {
            false
        }
    };
    if b[*i] == b'0' && matches!(b.get(*i + 1), Some(b'x' | b'X')) {
        *i += 2;
        let ds = *i;
        while *i < b.len() && b[*i].is_ascii_hexdigit() {
            *i += 1;
        }
        let v = u64::from_str_radix(text(ds, *i), 16).map_err(|_| error(pos, "bad hexadecimal literal"))?;
        return Ok(if unsigned(i) { Tok::UInt(v) } else { Tok::Int(v) });
    }
    while *i < b.len() && b[*i].is_ascii_digit() {
        *i += 1;
    }
    let mut is_float = false;
    if *i < b.len() && b[*i] == b'.' {
        is_float = true;
        *i += 1;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
    }
    if *i < b.len() && (b[*i] == b'e' || b[*i] == b'E') {
        let mut j = *i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        if j < b.len() && b[j].is_ascii_digit() {
            is_float = true;
            *i = j;
            while *i < b.len() && b[*i].is_ascii_digit() {
                *i += 1;
            }
        }
    }
    let digits = text(start, *i);
    if is_float || (*i < b.len() && (b[*i] == b'f' || b[*i] == b'F')) {
        let v: f64 = digits.parse().map_err(|_| error(pos, "bad float literal"))?;
        if *i < b.len() && (b[*i] == b'f' || b[*i] == b'F') {
            *i += 1;
        } else if b[*i..].starts_with(b"lf") || b[*i..].starts_with(b"LF") {
            *i += 2;
        }
        return Ok(Tok::Float(v));
    }
    let v = if digits.len() > 1 && digits.starts_with('0') {
        u64::from_str_radix(&digits[1..], 8).map_err(|_| error(pos, "bad octal literal"))?
    } else {
        digits.parse().map_err(|_| error(pos, "integer literal too large"))?
    };
    Ok(if unsigned(i) { Tok::UInt(v) } else { Tok::Int(v) })
}
