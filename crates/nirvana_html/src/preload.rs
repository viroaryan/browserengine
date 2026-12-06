//! Speculative HTML Preload Scanner.
//!
//! Performs a fast single-pass token scan over raw HTML to discover stylesheets,
//! `<link rel="preload">` hints, external scripts, and images ahead of full DOM construction
//! so the network layer can prefetch subresources in parallel with parsing.

use crate::token::Token;
use crate::tokenizer::Tokenizer;

/// Subresource URLs discovered by the speculative preload scanner.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreloadHints {
    pub stylesheets: Vec<String>,
    pub fonts: Vec<String>,
    pub images: Vec<String>,
    pub scripts: Vec<String>,
}

/// Scans raw HTML bytes in a single streaming pass to extract subresource preload URLs.
pub fn scan_preload_hints(html: &str) -> PreloadHints {
    let mut hints = PreloadHints::default();
    let mut tokenizer = Tokenizer::new(html);
    let mut in_noscript = false;
    let mut in_template = false;

    for tok in tokenizer.tokenize_all() {
        match tok {
            Token::StartTag(tag) => {
                let name = tag.name.as_str();
                if name.eq_ignore_ascii_case("noscript") {
                    in_noscript = true;
                    continue;
                }
                if name.eq_ignore_ascii_case("template") {
                    in_template = true;
                    continue;
                }
                if in_noscript || in_template {
                    continue;
                }
                let attr = |k: &str| -> Option<&str> {
                    tag.attributes
                        .iter()
                        .find(|(ak, _)| ak.eq_ignore_ascii_case(k))
                        .map(|(_, v)| v.trim())
                        .filter(|v| !v.is_empty())
                };
                if name.eq_ignore_ascii_case("link") {
                    let rel = attr("rel").unwrap_or("").to_ascii_lowercase();
                    if let Some(href) = attr("href") {
                        if rel.split_whitespace().any(|r| r == "stylesheet") {
                            hints.stylesheets.push(href.to_string());
                        } else if rel.split_whitespace().any(|r| r == "preload") {
                            match attr("as").unwrap_or("").to_ascii_lowercase().as_str() {
                                "style" => hints.stylesheets.push(href.to_string()),
                                "font" => hints.fonts.push(href.to_string()),
                                "image" => hints.images.push(href.to_string()),
                                "script" => hints.scripts.push(href.to_string()),
                                _ => {}
                            }
                        }
                    }
                } else if name.eq_ignore_ascii_case("img") {
                    if let Some(src) = attr("src")
                        .filter(|s| !s.starts_with("data:image/gif"))
                        .or_else(|| attr("data-src"))
                    {
                        hints.images.push(src.to_string());
                    }
                } else if name.eq_ignore_ascii_case("script")
                    && let Some(src) = attr("src")
                {
                    hints.scripts.push(src.to_string());
                }
            }
            Token::EndTag(tag) => {
                if tag.name.eq_ignore_ascii_case("noscript") {
                    in_noscript = false;
                } else if tag.name.eq_ignore_ascii_case("template") {
                    in_template = false;
                }
            }
            _ => {}
        }
    }

    hints
}
