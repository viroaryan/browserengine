//! CSS recursive-descent parser converting tokens into AST RuleSets and StyleSheets.

use crate::ast::{FontRelUnit, 
    ShadowLayer,
    AttrOp, Combinator, CounterStyleRule, CounterStyleToken, Declaration, FontFaceRule, Keyframe, KeyframesRule, GridPlacement, GridTrackDef, PropertyValue,
    RelativeSelector, RuleSet, Selector, SelectorSegment, SimpleSelector, StyleSheet,
};
use crate::token::{DimensionUnit, Token};
use crate::container_query::{parse_container_query_list, ContainerQueryList};
use crate::tokenizer::CssTokenizer;
use std::sync::Arc;
use nirvana_core::color::Rgba;

const DEFAULT_MEDIA_VIEWPORT_WIDTH: f32 = 392.0;
const DEFAULT_MEDIA_VIEWPORT_HEIGHT: f32 = 800.0;
const MAX_NESTING_DEPTH: usize = 16;

/// Parses a raw CSS string into a structured `StyleSheet` using default mobile viewport dimensions.
pub fn parse_css(input: &str) -> StyleSheet {
    parse_css_for_viewport(input, DEFAULT_MEDIA_VIEWPORT_WIDTH, DEFAULT_MEDIA_VIEWPORT_HEIGHT)
}

/// Parses a raw CSS string into a structured `StyleSheet`, evaluating `@media` queries
/// against the live CSS viewport `(viewport_w, viewport_h)`.
pub fn parse_css_for_viewport(input: &str, viewport_w: f32, viewport_h: f32) -> StyleSheet {
    let mut tokenizer = CssTokenizer::new(input);
    let tokens = tokenizer.tokenize_all_spanned();
    let mut parser = CssParser::with_viewport(tokens, viewport_w, viewport_h);
    parser.supports_preludes = tokenizer.take_supports_preludes();
    parser.parse_stylesheet()
}

/// Parses a standalone CSS selector list (e.g., for testing or DOM `querySelector`).
pub fn parse_selector_list(input: &str) -> Vec<Selector> {
    let mut tokenizer = CssTokenizer::new(input);
    let tokens = tokenizer.tokenize_all_spanned();
    let mut parser = CssParser::new(tokens);
    parser.parse_selectors()
}

/// Parses inline CSS declarations directly (e.g. from an HTML `style` attribute).
pub fn parse_inline_declarations(input: &str) -> Vec<Declaration> {
    let mut tokenizer = CssTokenizer::new(input);
    let tokens = tokenizer.tokenize_all_spanned();
    let mut parser = CssParser::new(tokens);
    parser.parse_declarations()
}

/// Parses one gradient function (`linear-gradient(...)` and the other gradient
/// kinds) written on its own, as an image value outside `background-image`.
pub fn parse_gradient(input: &str) -> Option<crate::ast::Gradient> {
    let toks: Vec<Token> = CssTokenizer::new(input)
        .tokenize_all_spanned()
        .into_iter()
        .map(|(t, _)| t)
        .filter(|t| !matches!(t, Token::Eof))
        .collect();
    let (Token::Function(name), rest) = toks.split_first()? else { return None };
    let (Token::CloseParen, inner) = rest.split_last()? else { return None };
    if !name.to_ascii_lowercase().ends_with("gradient") {
        return None;
    }
    parse_gradient_function(name, inner)
}

struct CssParser {
    tokens: Vec<(Token, bool)>,
    pos: usize,
    viewport_w: f32,
    viewport_h: f32,
    layer_stack: Vec<String>,
    layer_order: Vec<String>,
    anon_layer_seq: usize,
    keyframes: Vec<KeyframesRule>,
    counter_styles: Vec<CounterStyleRule>,
    container_stack: Vec<ContainerQueryList>,
    container_arc: Option<Arc<[ContainerQueryList]>>,
    scope_stack: Vec<crate::ast::ScopeBounds>,
    scope_arc: Option<Arc<[crate::ast::ScopeBounds]>>,
    /// Source text of `@supports` preludes, keyed by at-keyword token index.
    supports_preludes: Vec<(usize, String)>,
}

impl CssParser {
    fn new(tokens: Vec<(Token, bool)>) -> Self {
        Self::with_viewport(
            tokens,
            DEFAULT_MEDIA_VIEWPORT_WIDTH,
            DEFAULT_MEDIA_VIEWPORT_HEIGHT,
        )
    }

    fn with_viewport(tokens: Vec<(Token, bool)>, viewport_w: f32, viewport_h: f32) -> Self {
        Self {
            tokens,
            pos: 0,
            supports_preludes: Vec::new(),
            viewport_w: viewport_w.max(1.0),
            viewport_h: viewport_h.max(1.0),
            layer_stack: Vec::new(),
            counter_styles: Vec::new(),
            layer_order: Vec::new(),
            anon_layer_seq: 0,
            keyframes: Vec::new(),
            container_stack: Vec::new(),
            container_arc: None,
            scope_stack: Vec::new(),
            scope_arc: None,
        }
    }

    /// Parses an `@scope` prelude, `[(<scope-start>)]? [to (<scope-end>)]?`, from the
    /// spanned tokens `start..end`. `None` when it is invalid (the rule is dropped).
    fn parse_scope_prelude(&self, start: usize, end: usize) -> Option<crate::ast::ScopeBounds> {
        let toks = &self.tokens[start..end];
        // The selector list between the paren at `open` and its match.
        let group = |open: usize| -> Option<(Vec<Selector>, usize)> {
            let mut depth = 0usize;
            for (i, (t, _)) in toks.iter().enumerate().skip(open) {
                match t {
                    Token::OpenParen | Token::Function(_) => depth += 1,
                    Token::CloseParen => {
                        depth -= 1;
                        if depth == 0 {
                            let mut inner: Vec<(Token, bool)> = toks[open + 1..i].to_vec();
                            inner.push((Token::Eof, false));
                            let sels = CssParser::new(inner).parse_selectors();
                            return (!sels.is_empty()).then_some((sels, i + 1));
                        }
                    }
                    _ => {}
                }
            }
            None
        };
        let mut bounds = crate::ast::ScopeBounds::default();
        let mut i = 0;
        if matches!(toks.first(), Some((Token::OpenParen, _))) {
            let (sels, next) = group(0)?;
            bounds.root = Some(sels);
            i = next;
        }
        if let Some((Token::Ident(kw), _)) = toks.get(i)
            && kw.eq_ignore_ascii_case("to")
            && matches!(toks.get(i + 1), Some((Token::OpenParen, _)))
        {
            let (sels, next) = group(i + 1)?;
            bounds.limit = Some(sels);
            i = next;
        }
        (i == toks.len()).then_some(bounds)
    }

    /// The `@container` conditions the parser is inside, outermost first.
    fn current_container(&self) -> Option<Arc<[ContainerQueryList]>> {
        self.container_arc.clone()
    }

    /// Enters an `@container` block. Returns false when its prelude is not a valid query,
    /// in which case the block is ignored (CSS Conditional 5 §9.1).
    fn push_container(&mut self, header_tokens: &[Token]) -> bool {
        match parse_container_query_list(&container_prelude_text(header_tokens)) {
            Ok(q) => {
                self.container_stack.push(q);
                self.container_arc = Some(Arc::from(self.container_stack.clone()));
                true
            }
            Err(_) => false,
        }
    }

    fn pop_container(&mut self) {
        self.container_stack.pop();
        self.container_arc =
            (!self.container_stack.is_empty()).then(|| Arc::from(self.container_stack.clone()));
    }

    /// A fresh name for an anonymous `@layer { }`. Every anonymous layer is its own
    /// layer (CSS Cascade 5 §6.4.2), across style sheets too, so the numbers come from
    /// one counter for the whole process.
    fn next_anon_layer(&mut self) -> String {
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        self.anon_layer_seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        format!("__anon_{}", self.anon_layer_seq)
    }

    fn current_layer(&self) -> Option<String> {
        if self.layer_stack.is_empty() {
            None
        } else {
            Some(self.layer_stack.join("."))
        }
    }

    fn qualify_layer(&self, raw: &str) -> String {
        if self.layer_stack.is_empty() {
            raw.to_string()
        } else {
            format!("{}.{raw}", self.layer_stack.join("."))
        }
    }

    fn register_layer(&mut self, full_name: String) {
        if !self.layer_order.contains(&full_name) {
            self.layer_order.push(full_name);
        }
    }

    fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .map(|(t, _)| t)
            .unwrap_or(&Token::Eof)
    }

    fn peek_spanned(&self) -> (&Token, bool) {
        self.tokens
            .get(self.pos)
            .map(|(t, ws)| (t, *ws))
            .unwrap_or((&Token::Eof, false))
    }

    fn advance_spanned(&mut self) -> (Token, bool) {
        if self.pos < self.tokens.len() {
            let item = self.tokens[self.pos].clone();
            self.pos += 1;
            item
        } else {
            (Token::Eof, false)
        }
    }

    fn advance(&mut self) -> Token {
        self.advance_spanned().0
    }

    fn parse_stylesheet(&mut self) -> StyleSheet {
        let mut rules = Vec::new();
        let mut font_faces = Vec::new();
        self.parse_rules_until(false, &mut rules, &mut font_faces, 0);
        StyleSheet {
            rules,
            font_faces,
            keyframes: std::mem::take(&mut self.keyframes),
            layer_order: std::mem::take(&mut self.layer_order),
            counter_styles: std::mem::take(&mut self.counter_styles),
            implicit_scope_root: None,
        }
    }

    fn parse_rules_until(
        &mut self,
        stop_on_close_brace: bool,
        rules: &mut Vec<RuleSet>,
        font_faces: &mut Vec<FontFaceRule>,
        depth: usize,
    ) {
        while self.peek() != &Token::Eof {
            if self.peek() == &Token::CloseBrace {
                self.advance();
                if stop_on_close_brace {
                    break;
                }
                continue;
            }

            if let Token::AtKeyword(kw) = self.peek().clone() {
                self.parse_at_rule(&kw, rules, font_faces, depth);
                continue;
            }

            // Declarations straight inside `@scope` apply to the scope root, as if written
            // in `:where(:scope) { ... }` (CSS Cascade 6 §2.5.3).
            if stop_on_close_brace
                && self.scope_arc.is_some()
                && matches!(self.peek(), Token::Ident(_))
                && !self.looks_like_nested_rule()
            {
                self.parse_scope_declarations(rules);
                continue;
            }

            self.parse_ruleset_into(rules, font_faces, depth);
        }
    }

    /// One run of declarations at the top of an `@scope` block, up to the next rule or
    /// the block's end, as a `:where(:scope)` rule.
    fn parse_scope_declarations(&mut self, rules: &mut Vec<RuleSet>) {
        let start = self.pos;
        let mut depth = 0usize;
        while !matches!(self.peek(), Token::Eof) {
            match self.peek() {
                Token::OpenParen | Token::Function(_) | Token::OpenBracket => depth += 1,
                Token::CloseParen | Token::CloseBracket => depth = depth.saturating_sub(1),
                Token::CloseBrace if depth == 0 => break,
                Token::Semicolon if depth == 0 => {
                    self.advance();
                    // Stop before a following rule; keep going through more declarations.
                    if !matches!(self.peek(), Token::Ident(_)) || self.looks_like_nested_rule() {
                        break;
                    }
                    continue;
                }
                _ => {}
            }
            self.advance();
        }
        let mut toks: Vec<(Token, bool)> = self.tokens[start..self.pos].to_vec();
        toks.push((Token::Eof, false));
        let declarations = CssParser::new(toks).parse_declarations();
        if declarations.is_empty() {
            return;
        }
        let scope = Selector::new(vec![SimpleSelector::PseudoClass("scope".to_string())]);
        rules.push(RuleSet {
            selectors: vec![Selector::new(vec![SimpleSelector::Where(vec![scope])])],
            declarations,
            layer: self.current_layer(),
            container: self.current_container(),
            scope: self.scope_arc.clone(),
        });
    }

    fn parse_at_rule(
        &mut self,
        kw: &str,
        rules: &mut Vec<RuleSet>,
        font_faces: &mut Vec<FontFaceRule>,
        depth: usize,
    ) {
        self.advance(); // consume @keyword
        let kw_lower = kw.to_ascii_lowercase();
        let header_start = self.pos;

        let mut header_tokens = Vec::new();
        while !matches!(self.peek(), Token::OpenBrace | Token::Semicolon | Token::Eof) {
            header_tokens.push(self.advance());
        }

        if self.peek() == &Token::Semicolon {
            self.advance();
            if kw_lower == "layer" {
                for raw_name in extract_layer_names(&header_tokens) {
                    let full = self.qualify_layer(&raw_name);
                    self.register_layer(full);
                }
            }
            return;
        }
        if self.peek() != &Token::OpenBrace {
            return;
        }
        self.advance(); // consume '{'

        if matches!(kw_lower.as_str(), "keyframes" | "-webkit-keyframes" | "-moz-keyframes" | "-o-keyframes") {
            let name = match header_tokens.as_slice() {
                [Token::Ident(n)] | [Token::String(n)] => Some(n.clone()),
                _ => None,
            };
            let keyframes = self.parse_keyframe_blocks();
            // CSS Animations 1 §3: the name is a custom identifier (not `none` and not a
            // CSS-wide keyword) or a string.
            if let Some(name) = name.filter(|n| !n.is_empty()).filter(|n| {
                !matches!(n.to_ascii_lowercase().as_str(), "none" | "initial" | "inherit" | "unset" | "default" | "revert" | "revert-layer" | "revert-rule")
                    || matches!(header_tokens.as_slice(), [Token::String(_)])
            }) {
                self.keyframes.push(KeyframesRule { name, keyframes });
            }
            return;
        }

        if kw_lower == "counter-style" {
            let name = match header_tokens.as_slice() {
                [Token::Ident(n)] => Some(n.clone()),
                _ => None,
            };
            let descriptors = self.parse_counter_style_descriptors();
            // CSS Counter Styles 3 §3: the name is a <custom-ident> other than `none`, and
            // `decimal`, `disc`, `square`, `circle`, `disclosure-open` and
            // `disclosure-closed` cannot be redefined.
            if let Some(name) = name {
                let low = name.to_ascii_lowercase();
                let reserved = matches!(
                    low.as_str(),
                    "none" | "decimal" | "disc" | "square" | "circle" | "disclosure-open" | "disclosure-closed"
                        | "initial" | "inherit" | "unset" | "default" | "revert" | "revert-layer"
                );
                if !reserved {
                    self.counter_styles.push(CounterStyleRule { name, descriptors });
                }
            }
            return;
        }

        if kw_lower == "font-face" {
            let decls = self.parse_declarations();
            if let Some(ff) = extract_font_face(&decls) {
                font_faces.push(ff);
            }
            return;
        }

        if kw_lower == "property" {
            let decls = self.parse_declarations();
            if let Some(prop_name) = header_tokens.iter().find_map(|t| match t {
                Token::Ident(s) if s.starts_with("--") => Some(s.clone()),
                _ => None,
            }) && let Some(init) = decls
                .into_iter()
                .find(|d| d.name.eq_ignore_ascii_case("initial-value"))
            {
                let layer_name = "__property_defaults".to_string();
                self.register_layer(layer_name.clone());
                rules.push(RuleSet {
                    selectors: vec![Selector::new(vec![SimpleSelector::Universal])],
                    declarations: vec![Declaration::new(prop_name, init.value)],
                    layer: Some(layer_name),
                    container: None,
                    scope: None,
                });
            }
            return;
        }

        if kw_lower == "layer" {
            let names = extract_layer_names(&header_tokens);
            let seg = if let Some(first) = names.into_iter().next() {
                first
            } else {
                self.next_anon_layer()
            };
            let full = self.qualify_layer(&seg);
            self.register_layer(full);
            self.layer_stack.push(seg);
            self.parse_rules_until(true, rules, font_faces, depth + 1);
            self.layer_stack.pop();
            return;
        }

        if kw_lower == "container" {
            if self.push_container(&header_tokens) {
                self.parse_rules_until(true, rules, font_faces, depth + 1);
                self.pop_container();
            } else {
                self.skip_until_block_end();
            }
            return;
        }
        if kw_lower == "scope" {
            // The prelude ends at the `{` just consumed.
            match self.parse_scope_prelude(header_start, self.pos - 1) {
                Some(bounds) if depth < MAX_NESTING_DEPTH => {
                    self.scope_stack.push(bounds);
                    self.scope_arc = Some(Arc::from(self.scope_stack.clone()));
                    self.parse_rules_until(true, rules, font_faces, depth + 1);
                    self.scope_stack.pop();
                    self.scope_arc = (!self.scope_stack.is_empty()).then(|| Arc::from(self.scope_stack.clone()));
                }
                _ => self.skip_until_block_end(),
            }
            return;
        }
        let matched = match kw_lower.as_str() {
            "media" => media_query_matches(&header_tokens, self.viewport_w, self.viewport_h),
            "supports" => self.supports_matches(header_start - 1, &header_tokens),
            _ => false,
        };
        if matched {
            self.parse_rules_until(true, rules, font_faces, depth + 1);
        } else {
            self.skip_until_block_end();
        }
    }

    /// The body of an `@keyframes` rule, after its `{`: keyframe selectors (`from`, `to`,
    /// percentages, comma lists) each followed by a declaration block. A block whose
    /// selector is invalid is dropped. Consumes the closing `}`.
    fn parse_keyframe_blocks(&mut self) -> Vec<Keyframe> {
        let mut out = Vec::new();
        loop {
            match self.peek() {
                Token::Eof => break,
                Token::CloseBrace => {
                    self.advance();
                    break;
                }
                Token::Semicolon => {
                    self.advance();
                    continue;
                }
                _ => {}
            }
            let mut sel = Vec::new();
            while !matches!(self.peek(), Token::OpenBrace | Token::CloseBrace | Token::Eof) {
                sel.push(self.advance());
            }
            if self.peek() != &Token::OpenBrace {
                continue;
            }
            self.advance();
            let decls = self.parse_declarations();
            let mut offsets = Vec::new();
            let mut valid = true;
            for part in sel.split(|t| matches!(t, Token::Comma)) {
                match part {
                    [Token::Ident(k)] if k.eq_ignore_ascii_case("from") => offsets.push(0.0),
                    [Token::Ident(k)] if k.eq_ignore_ascii_case("to") => offsets.push(1.0),
                    [Token::Dimension(v, DimensionUnit::Percent)] if (0.0..=100.0).contains(v) => {
                        offsets.push(*v / 100.0)
                    }
                    _ => valid = false,
                }
            }
            if !valid || offsets.is_empty() {
                continue;
            }
            // `!important` declarations in a keyframe are ignored (CSS Animations 1 §3).
            let decls: Vec<Declaration> = decls.into_iter().filter(|d| !d.important).collect();
            for offset in offsets {
                out.push(Keyframe { offset, declarations: decls.clone() });
            }
        }
        out
    }

    fn parse_ruleset_into(
        &mut self,
        rules: &mut Vec<RuleSet>,
        font_faces: &mut Vec<FontFaceRule>,
        depth: usize,
    ) {
        let selectors = self.parse_selectors();
        if selectors.is_empty() {
            while !matches!(
                self.peek(),
                Token::OpenBrace | Token::CloseBrace | Token::Semicolon | Token::Eof
            ) {
                self.advance();
            }
            match self.peek() {
                Token::OpenBrace => {
                    self.advance();
                    self.skip_until_block_end();
                }
                Token::Semicolon => {
                    self.advance();
                }
                _ => {}
            }
            return;
        }

        if self.peek() != &Token::OpenBrace {
            if self.peek() == &Token::Semicolon {
                self.advance();
            }
            return;
        }
        self.advance(); // consume '{'

        self.parse_style_block(&selectors, rules, font_faces, depth);
    }

    fn parse_style_block(
        &mut self,
        parent_selectors: &[Selector],
        rules: &mut Vec<RuleSet>,
        _font_faces: &mut Vec<FontFaceRule>,
        depth: usize,
    ) {
        let mut decls = Vec::new();
        let mut nested_rules = Vec::new();
        let layer = self.current_layer();
        let container = self.current_container();

        while !matches!(self.peek(), Token::CloseBrace | Token::Eof) {
            if matches!(self.peek(), Token::Semicolon) {
                self.advance();
                continue;
            }

            // Nested @media / @supports / @layer inside a style rule (CSS Nesting Module 1)
            if let Token::AtKeyword(kw) = self.peek().clone() {
                let kw_index = self.pos;
                self.advance();
                let kw_lower = kw.to_ascii_lowercase();
                let mut header_tokens = Vec::new();
                while !matches!(self.peek(), Token::OpenBrace | Token::Semicolon | Token::Eof) {
                    header_tokens.push(self.advance());
                }
                if self.peek() == &Token::Semicolon {
                    self.advance();
                    continue;
                }
                if self.peek() != &Token::OpenBrace {
                    continue;
                }
                self.advance(); // consume '{'
                if depth >= MAX_NESTING_DEPTH {
                    self.skip_until_block_end();
                    continue;
                }
                if kw_lower == "container" {
                    if self.push_container(&header_tokens) {
                        self.parse_style_block(parent_selectors, &mut nested_rules, _font_faces, depth + 1);
                        self.pop_container();
                    } else {
                        self.skip_until_block_end();
                    }
                    continue;
                }
                let matched = match kw_lower.as_str() {
                    "media" => media_query_matches(&header_tokens, self.viewport_w, self.viewport_h),
                    "supports" => self.supports_matches(kw_index, &header_tokens),
                    "layer" => true,
                    _ => false,
                };
                if matched {
                    if kw_lower == "layer" {
                        let names = extract_layer_names(&header_tokens);
                        let seg = if let Some(first) = names.into_iter().next() {
                            first
                        } else {
                            self.next_anon_layer()
                        };
                        let full = self.qualify_layer(&seg);
                        self.register_layer(full);
                        self.layer_stack.push(seg);
                        self.parse_style_block(
                            parent_selectors,
                            &mut nested_rules,
                            _font_faces,
                            depth + 1,
                        );
                        self.layer_stack.pop();
                    } else {
                        self.parse_style_block(
                            parent_selectors,
                            &mut nested_rules,
                            _font_faces,
                            depth + 1,
                        );
                    }
                } else {
                    self.skip_until_block_end();
                }
                continue;
            }

            // Nested selector rule inside a style block (e.g. `&:hover { ... }`, `.child { ... }`, `> span { ... }`)
            if depth < MAX_NESTING_DEPTH && self.looks_like_nested_rule() {
                let child_sels = self.parse_selectors();
                if self.peek() == &Token::OpenBrace {
                    self.advance();
                    if !child_sels.is_empty() {
                        let combined = desugar_nested_selectors(parent_selectors, &child_sels);
                        if !combined.is_empty() {
                            self.parse_style_block(
                                &combined,
                                &mut nested_rules,
                                _font_faces,
                                depth + 1,
                            );
                        } else {
                            self.skip_until_block_end();
                        }
                    } else {
                        self.skip_until_block_end();
                    }
                } else if self.peek() == &Token::Semicolon {
                    self.advance();
                }
                continue;
            }

            // Regular CSS property declaration
            let prop_name = match self.advance() {
                Token::Ident(name) => name,
                _ => {
                    self.skip_until_decl_end();
                    continue;
                }
            };

            if self.peek() != &Token::Colon {
                self.skip_until_decl_end();
                continue;
            }
            self.advance(); // consume ':'

            let mut value_tokens = Vec::new();
            while !matches!(self.peek(), Token::Semicolon | Token::CloseBrace | Token::Eof) {
                value_tokens.push(self.advance());
            }

            if self.peek() == &Token::Semicolon {
                self.advance();
            }

            self.process_declaration(&prop_name, &value_tokens, &mut decls);
        }

        if self.peek() == &Token::CloseBrace {
            self.advance();
        }

        if !decls.is_empty() || nested_rules.is_empty() {
            rules.push(RuleSet {
                selectors: parent_selectors.to_vec(),
                declarations: decls,
                layer,
                container,
                scope: self.scope_arc.clone(),
            });
        }
        rules.extend(nested_rules);
    }

    fn looks_like_nested_rule(&self) -> bool {
        match self.peek() {
            Token::Ampersand
            | Token::Dot
            | Token::Hash(_)
            | Token::OpenBracket
            | Token::Colon
            | Token::Greater
            | Token::Plus
            | Token::Tilde
            | Token::Star => true,
            Token::Ident(_) => {
                // Distinguish `prop: val;` from `span { ... }` / `a:hover { ... }` / `div.card { ... }`
                let mut i = self.pos;
                let mut paren_depth = 0usize;
                let mut bracket_depth = 0usize;
                while i < self.tokens.len() {
                    match &self.tokens[i].0 {
                        Token::OpenParen | Token::Function(_) => paren_depth += 1,
                        Token::CloseParen => paren_depth = paren_depth.saturating_sub(1),
                        Token::OpenBracket => bracket_depth += 1,
                        Token::CloseBracket => bracket_depth = bracket_depth.saturating_sub(1),
                        Token::OpenBrace if paren_depth == 0 && bracket_depth == 0 => return true,
                        Token::Semicolon | Token::CloseBrace | Token::Eof
                            if paren_depth == 0 && bracket_depth == 0 =>
                        {
                            return false;
                        }
                        _ => {}
                    }
                    i += 1;
                }
                false
            }
            _ => false,
        }
    }

    fn parse_selectors(&mut self) -> Vec<Selector> {
        let mut selectors = Vec::new();
        let mut segments: Vec<Vec<SimpleSelector>> = Vec::new();
        let mut combinators: Vec<Combinator> = Vec::new();
        let mut current_compound: Vec<SimpleSelector> = Vec::new();
        let mut pending_combinator: Option<Combinator> = None;

        while !matches!(
            self.peek(),
            Token::OpenBrace | Token::CloseBrace | Token::Semicolon | Token::Eof
        ) {
            let (tok, had_ws) = self.peek_spanned();
            if matches!(tok, Token::Comma) {
                self.advance();
                push_built_selector(
                    &mut selectors,
                    &mut segments,
                    &mut combinators,
                    &mut current_compound,
                );
                pending_combinator = None;
                continue;
            }

            if matches!(tok, Token::Greater | Token::Plus | Token::Tilde) {
                let comb = match tok {
                    Token::Greater => Combinator::Child,
                    Token::Plus => Combinator::NextSibling,
                    _ => Combinator::SubsequentSibling,
                };
                self.advance();
                if !current_compound.is_empty() {
                    if let Some(prev_comb) = pending_combinator.take()
                        && !segments.is_empty()
                    {
                        combinators.push(prev_comb);
                    }
                    segments.push(std::mem::take(&mut current_compound));
                    pending_combinator = Some(comb);
                } else if segments.is_empty() {
                    // Relative nested selector starting with `>`, `+`, or `~`: implicitly prefixed with `&`
                    segments.push(vec![SimpleSelector::Nesting]);
                    pending_combinator = Some(comb);
                }
                continue;
            }

            // Leading whitespace starts a new segment with Descendant combinator
            if had_ws && !current_compound.is_empty() {
                if let Some(prev_comb) = pending_combinator.take()
                    && !segments.is_empty()
                {
                    combinators.push(prev_comb);
                }
                segments.push(std::mem::take(&mut current_compound));
                pending_combinator = Some(Combinator::Descendant);
            }

            match self.advance() {
                Token::Ampersand => current_compound.push(SimpleSelector::Nesting),
                Token::Star => current_compound.push(SimpleSelector::Universal),
                Token::Ident(tag) => {
                    current_compound.push(SimpleSelector::Tag(tag.to_ascii_lowercase()));
                }
                Token::Dot => {
                    if let Token::Ident(cls) = self.peek() {
                        let cls = cls.clone();
                        self.advance();
                        current_compound.push(SimpleSelector::Class(cls));
                    }
                }
                Token::Hash(id) => current_compound.push(SimpleSelector::Id(id)),
                Token::OpenBracket => {
                    if let Some(attr_sel) = self.parse_attribute_selector() {
                        current_compound.push(attr_sel);
                    }
                }
                Token::Colon => {
                    let mut is_pseudo_elem = false;
                    if self.peek() == &Token::Colon {
                        self.advance();
                        is_pseudo_elem = true;
                    }
                    match self.peek().clone() {
                        Token::Ident(name) => {
                            self.advance();
                            let low = name.to_ascii_lowercase();
                            let prefix = if is_pseudo_elem
                                || matches!(
                                    low.as_str(),
                                    "before" | "after" | "first-line" | "first-letter"
                                )
                            {
                                ":"
                            } else {
                                ""
                            };
                            current_compound.push(SimpleSelector::PseudoClass(format!(
                                "{prefix}{low}"
                            )));
                        }
                        Token::Function(fname) => {
                            let fn_low = fname.to_ascii_lowercase();
                            self.advance();
                            let mut inner_spanned: Vec<(Token, bool)> = Vec::new();
                            let mut depth = 1usize;
                            while self.peek() != &Token::Eof && depth > 0 {
                                let (t, ws) = self.advance_spanned();
                                match t {
                                    Token::Function(_) | Token::OpenParen => {
                                        depth += 1;
                                        inner_spanned.push((t, ws));
                                    }
                                    Token::CloseParen => {
                                        depth -= 1;
                                        if depth > 0 {
                                            inner_spanned.push((t, ws));
                                        }
                                    }
                                    _ => {
                                        inner_spanned.push((t, ws));
                                    }
                                }
                            }
                            if !is_pseudo_elem
                                && matches!(fn_low.as_str(), "is" | "where" | "not" | "matches")
                            {
                                let mut sub = CssParser::new(inner_spanned);
                                let parsed = sub.parse_selectors();
                                match fn_low.as_str() {
                                    "where" => current_compound.push(SimpleSelector::Where(parsed)),
                                    "not" => current_compound.push(SimpleSelector::Not(parsed)),
                                    _ => current_compound.push(SimpleSelector::Is(parsed)),
                                }
                            } else if !is_pseudo_elem && fn_low == "has" {
                                let rels = parse_relative_selector_list(inner_spanned);
                                current_compound.push(SimpleSelector::Has(rels));
                            } else {
                                let inner_tokens: Vec<Token> =
                                    inner_spanned.into_iter().map(|(t, _)| t).collect();
                                let prefix = if is_pseudo_elem { ":" } else { "" };
                                current_compound.push(SimpleSelector::PseudoClass(format!(
                                    "{prefix}{}({})",
                                    fn_low,
                                    format_tokens(&inner_tokens)
                                )));
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }

        if let Some(prev_comb) = pending_combinator
            && !current_compound.is_empty()
            && !segments.is_empty()
        {
            combinators.push(prev_comb);
        }
        push_built_selector(
            &mut selectors,
            &mut segments,
            &mut combinators,
            &mut current_compound,
        );

        selectors
    }

    fn parse_attribute_selector(&mut self) -> Option<SimpleSelector> {
        let name = match self.peek().clone() {
            Token::Ident(n) => {
                self.advance();
                n.to_ascii_lowercase()
            }
            _ => {
                while !matches!(self.peek(), Token::CloseBracket | Token::Eof) {
                    self.advance();
                }
                if self.peek() == &Token::CloseBracket {
                    self.advance();
                }
                return None;
            }
        };

        let op = match self.peek() {
            Token::CloseBracket => {
                self.advance();
                return Some(SimpleSelector::Attribute {
                    name,
                    op: AttrOp::Exists,
                    value: None,
                    case_insensitive: false,
                });
            }
            Token::Equals => {
                self.advance();
                AttrOp::Exact
            }
            Token::Includes => {
                self.advance();
                AttrOp::Includes
            }
            Token::DashMatch => {
                self.advance();
                AttrOp::DashMatch
            }
            Token::PrefixMatch => {
                self.advance();
                AttrOp::Prefix
            }
            Token::SuffixMatch => {
                self.advance();
                AttrOp::Suffix
            }
            Token::SubstringMatch => {
                self.advance();
                AttrOp::Contains
            }
            _ => {
                while !matches!(self.peek(), Token::CloseBracket | Token::Eof) {
                    self.advance();
                }
                if self.peek() == &Token::CloseBracket {
                    self.advance();
                }
                return None;
            }
        };

        let value = match self.peek().clone() {
            Token::String(s) | Token::Ident(s) => {
                self.advance();
                Some(s)
            }
            Token::Number(n) => {
                self.advance();
                Some(n.to_string())
            }
            _ => None,
        };

        // Selectors 4 §6.3: an `i` (or `s`) flag after the value.
        let mut case_insensitive = false;
        while !matches!(self.peek(), Token::CloseBracket | Token::Eof) {
            if let Token::Ident(flag) = self.peek() {
                case_insensitive = flag.eq_ignore_ascii_case("i");
            }
            self.advance();
        }
        if self.peek() == &Token::CloseBracket {
            self.advance();
        }

        Some(SimpleSelector::Attribute { name, op, value, case_insensitive })
    }

    fn parse_declarations(&mut self) -> Vec<Declaration> {
        let mut decls = Vec::new();

        while !matches!(self.peek(), Token::CloseBrace | Token::Eof) {
            if matches!(self.peek(), Token::Semicolon) {
                self.advance();
                continue;
            }

            let prop_name = match self.advance() {
                Token::Ident(name) => name,
                _ => {
                    self.skip_until_decl_end();
                    continue;
                }
            };

            if self.peek() != &Token::Colon {
                self.skip_until_decl_end();
                continue;
            }
            self.advance(); // consume ':'

            let mut value_tokens = Vec::new();
            while !matches!(self.peek(), Token::Semicolon | Token::CloseBrace | Token::Eof) {
                value_tokens.push(self.advance());
            }

            if self.peek() == &Token::Semicolon {
                self.advance();
            }

            self.process_declaration(&prop_name, &value_tokens, &mut decls);
        }

        if self.peek() == &Token::CloseBrace {
            self.advance();
        }

        decls
    }

    fn process_declaration(
        &self,
        prop: &str,
        tokens: &[Token],
        decls: &mut Vec<Declaration>,
    ) {
        let (clean_tokens, important) = strip_important(tokens);
        let values = parse_value_list(clean_tokens);
        if values.is_empty() {
            return;
        }

        let prop_lower = prop.to_ascii_lowercase();
        let push = |name: &str, value: PropertyValue, out: &mut Vec<Declaration>| {
            out.push(Declaration::with_importance(name, value, important));
        };

        // Generated content and list properties are parsed during the cascade from their
        // full text (strings keep their quotes, so `"a" counter(x)` survives).
        if matches!(
            prop_lower.as_str(),
            "content" | "quotes" | "counter-reset" | "counter-increment" | "counter-set" | "list-style"
                | "list-style-type" | "list-style-position" | "list-style-image"
        ) && !tokens_have_var(clean_tokens)
        {
            push(&prop_lower, PropertyValue::Keyword(raw_value_text(clean_tokens)), decls);
            return;
        }

        // CSS Values 5 `sibling-index()` / `sibling-count()` depend on the element, so the
        // value is kept as text and re-parsed per element once the numbers are known.
        if !prop.starts_with("--") && tokens_have_tree_counting(clean_tokens) {
            push(&prop_lower, PropertyValue::Keyword(format_tokens(clean_tokens)), decls);
            return;
        }

        // Custom properties (--*) and @property initial-value: preserve multi-token / comma-separated
        // CSS text (e.g. shadows, RGB triples, borders, grid tracks) as well as font stacks.
        if prop.starts_with("--") || prop_lower == "initial-value" {
            let target_name = if prop.starts_with("--") { prop } else { prop_lower.as_str() };
            let has_comma = clean_tokens.iter().any(|t| matches!(t, Token::Comma));
            if has_comma
                && clean_tokens
                    .iter()
                    .all(|t| matches!(t, Token::Comma | Token::Ident(_) | Token::String(_)))
            {
                let families = font_family_list(clean_tokens);
                if !families.is_empty() {
                    push(target_name, PropertyValue::FontFamily(families), decls);
                    return;
                }
            }
            if clean_tokens.len() == 1 && matches!(clean_tokens[0], Token::Number(n) if n == 0.0) {
                push(target_name, PropertyValue::Number(0.0), decls);
                return;
            }
            if values.len() > 1 || has_comma {
                let formatted = format_tokens(clean_tokens);
                if !formatted.trim().is_empty() {
                    push(target_name, PropertyValue::Keyword(formatted), decls);
                    return;
                }
            }
            if let Some(v) = values.into_iter().next() {
                push(target_name, v, decls);
            }
            return;
        }
        // `font-family: var(--x)` is resolved during the cascade, and so is a `font`
        // shorthand holding a `var()` (Primer's `font: var(--text-title-shorthand-small)`):
        // the whole value is substituted first, then split into the longhands.
        if (prop_lower == "font-family" || prop_lower == "font") && tokens_have_var(clean_tokens) {
            push(&prop_lower, PropertyValue::Keyword(format_tokens(clean_tokens)), decls);
            return;
        }

        // 1.05. Font family list. Families are comma separated, and an unquoted family name
        // may be several identifiers (`font-family: BBC Reith Serif, serif` is two families,
        // not four). In the `font` shorthand the first family starts after the size token.
        if prop_lower == "font-family" || prop_lower == "font" {
            let mut groups: Vec<Vec<&Token>> = vec![Vec::new()];
            for t in clean_tokens {
                if matches!(t, Token::Comma) {
                    groups.push(Vec::new());
                } else if let Some(last) = groups.last_mut() {
                    last.push(t);
                }
            }
            if prop_lower == "font"
                && let Some(first) = groups.first_mut()
                && let Some(size_at) = first
                    .iter()
                    .rposition(|t| matches!(t, Token::Dimension(..) | Token::Number(_)))
            {
                first.drain(..=size_at);
            }
            let mut families: Vec<String> = Vec::new();
            for (gi, group) in groups.iter().enumerate() {
                let mut name = String::new();
                for t in group {
                    match t {
                        Token::Ident(s) | Token::String(s) => {
                            let s = s.trim();
                            // Shorthand keywords before the size (no size token found).
                            if gi == 0
                                && prop_lower == "font"
                                && name.is_empty()
                                && matches!(
                                    s.to_ascii_lowercase().as_str(),
                                    "italic" | "oblique" | "normal" | "bold" | "bolder" | "lighter" | "small-caps"
                                        | "caption" | "icon" | "menu" | "message-box" | "small-caption" | "status-bar"
                                        | "xx-small" | "x-small" | "small" | "medium" | "large" | "x-large" | "xx-large"
                                        | "smaller" | "larger"
                                )
                            {
                                continue;
                            }
                            if s.is_empty() || s.contains('(') {
                                continue;
                            }
                            if !name.is_empty() {
                                name.push(' ');
                            }
                            name.push_str(s);
                        }
                        Token::Slash => name.clear(),
                        _ => {}
                    }
                }
                if !name.is_empty() && !families.contains(&name) {
                    families.push(name);
                }
            }
            if !families.is_empty() {
                push("font-family", PropertyValue::FontFamily(families), decls);
            }
            if prop_lower == "font" {
                for (name, value) in expand_font_shorthand(clean_tokens) {
                    push(name, value, decls);
                }
            }
            return;
        }

        // 1.055. box-shadow & text-shadow: <x> <y> [blur] [spread] <color>
        if prop_lower == "box-shadow" || prop_lower == "text-shadow" {
            if values.iter().any(|v| {
                matches!(v, PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("none"))
            }) {
                push(&prop_lower, PropertyValue::Keyword("none".to_string()), decls);
                return;
            }
            if tokens_have_var(clean_tokens) {
                push(&prop_lower, PropertyValue::Keyword(format_tokens(clean_tokens)), decls);
                return;
            }
            if prop_lower == "box-shadow" {
                if let Some(layers) = parse_box_shadow_layers(clean_tokens) {
                    push(&prop_lower, PropertyValue::BoxShadows(layers), decls);
                }
                // An invalid box-shadow declaration is dropped (CSS Syntax §5.4.4).
                return;
            }
            if let Some(shadow) = parse_shadow_layers(clean_tokens) {
                push(&prop_lower, shadow, decls);
                return;
            }
            let raw = format_tokens(clean_tokens);
            if !raw.trim().is_empty() {
                push(&prop_lower, PropertyValue::Keyword(raw), decls);
            }
            return;
        }

        // `overflow: <x> <y>` keeps both axes as text; the style crate splits them.
        if prop_lower == "overflow"
            && values.len() == 2
            && clean_tokens.iter().all(|t| matches!(t, Token::Ident(_)))
        {
            push("overflow", PropertyValue::Keyword(format_tokens(clean_tokens)), decls);
            return;
        }

        // 1.056. outline shorthand (`outline: none | 0 | 2px solid #2563eb | var(--o)`)
        if prop_lower == "outline" {
            if values.len() == 1
                && matches!(&values[0], PropertyValue::Keyword(k) if k.trim_start().starts_with("var("))
            {
                push("outline", values[0].clone(), decls);
                return;
            }
            if let [PropertyValue::Keyword(k)] = values.as_slice()
                && matches!(k.to_ascii_lowercase().as_str(), "inherit" | "initial" | "unset" | "revert" | "revert-layer")
            {
                for long in ["outline-style", "outline-width", "outline-color"] {
                    push(long, PropertyValue::Keyword(k.clone()), decls);
                }
                return;
            }
            // Every longhand is set: one that is left out goes back to its initial value
            // (`medium none currentcolor`), as for any shorthand.
            const STYLES: [&str; 11] =
                ["none", "hidden", "solid", "dashed", "dotted", "double", "groove", "ridge", "inset", "outset", "auto"];
            let style = values.iter().find_map(|v| match v {
                PropertyValue::Auto => Some("auto".to_string()),
                PropertyValue::Keyword(k) if STYLES.iter().any(|s| k.eq_ignore_ascii_case(s)) => {
                    Some(k.to_ascii_lowercase())
                }
                _ => None,
            });
            push("outline-style", PropertyValue::Keyword(style.unwrap_or_else(|| "none".into())), decls);
            push(
                "outline-width",
                values.iter().find_map(border_width_value).unwrap_or(PropertyValue::Px(3.0)),
                decls,
            );
            if let Some(PropertyValue::Color(c)) = values
                .iter()
                .find(|v| matches!(v, PropertyValue::Color(_)))
            {
                push("outline-color", PropertyValue::Color(*c), decls);
            } else if let Some(PropertyValue::Keyword(k)) = values
                .iter()
                .rev()
                .find(|v| matches!(v, PropertyValue::Keyword(s) if s.contains("var(") || s.eq_ignore_ascii_case("currentcolor")))
            {
                push("outline-color", PropertyValue::Keyword(k.clone()), decls);
            } else {
                push("outline-color", PropertyValue::Keyword("auto".into()), decls);
            }
            return;
        }

        // `border-radius` and its corner longhands: several lengths (and a `/` between
        // the horizontal and vertical radii) stay as text for the style system to split.
        if is_radius_property(&prop_lower) && (values.len() > 1 || clean_tokens.iter().any(|t| matches!(t, Token::Slash))) {
            push(&prop_lower, PropertyValue::Keyword(format_tokens(clean_tokens)), decls);
            return;
        }

        if prop_lower == "unicode-range" {
            push("unicode-range", PropertyValue::Keyword(format_tokens(clean_tokens)), decls);
            return;
        }

        // 1.05. CSS Masking shorthand (`mask` / `-webkit-mask` / `mask-image`).
        if matches!(
            prop_lower.as_str(),
            "mask" | "-webkit-mask" | "mask-image" | "-webkit-mask-image"
        ) {
            let is_shorthand = prop_lower == "mask" || prop_lower == "-webkit-mask";
            let has_image = values.iter().any(|v| matches!(v, PropertyValue::ImageUrl(_) | PropertyValue::Gradient(_)));
            if has_image && !tokens_have_var(clean_tokens) {
                // One image (url or gradient) per comma-separated layer, top layer first.
                let layers: Vec<PropertyValue> = split_top_level_commas(clean_tokens)
                    .iter()
                    .map(|lt| {
                        parse_value_list(lt)
                            .into_iter()
                            .find(|v| matches!(v, PropertyValue::Gradient(_) | PropertyValue::ImageUrl(_)))
                            .unwrap_or_else(|| PropertyValue::Keyword("none".to_string()))
                    })
                    .collect();
                push("mask-image", PropertyValue::ImageLayers(layers), decls);
            } else if let Some(url) = values.iter().find_map(|v| match v {
                PropertyValue::ImageUrl(u) => Some(u.clone()),
                _ => None,
            }) {
                push("mask-image", PropertyValue::ImageUrl(url), decls);
            } else if let Some(var_expr) = extract_var_call(clean_tokens) {
                // Icon systems keep the URL in a custom property (`mask-image: var(--icon)`);
                // it is resolved at cascade time.
                push("mask-image", PropertyValue::Keyword(var_expr), decls);
            } else if is_shorthand
                || values.iter().any(|v| {
                    matches!(v, PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("none"))
                })
            {
                push("mask-image", PropertyValue::Keyword("none".to_string()), decls);
            }
            if is_shorthand {
                emit_image_layer_subprops("mask", clean_tokens, &mut |n, v| push(n, v, decls));
            }
            return;
        }

        // 1.06. Background shorthand / longhand with full CSS reset semantics.
        // Per CSS Backgrounds & Borders Level 3, the `background` shorthand always
        // resets `background-color` to `transparent` when no explicit color is given
        // (this also handles minified resets like `background: 0 0` and icon buttons
        // like `background: url(...) no-repeat`).
        if prop_lower == "background" || prop_lower == "background-image" {
            enum FirstBgImage {
                Gradient(crate::ast::Gradient),
                Url(String),
                GradVar(String),
            }
            // In multi-layer `background: layer0, layer1, ...`, CSS paints layer 0 on top.
            // Prefer the first non-completely-transparent image layer in declaration order so a
            // trailing fallback gradient (e.g. `url(logo.svg), linear-gradient(transparent, transparent)`)
            // never overwrites the primary logo/image.
            let mut first_img: Option<FirstBgImage> = None;
            let mut transparent_grad: Option<crate::ast::Gradient> = None;
            for v in &values {
                match v {
                    PropertyValue::Gradient(g) => {
                        let all_transparent = g.is_fully_transparent();
                        if all_transparent {
                            if transparent_grad.is_none() {
                                transparent_grad = Some(g.clone());
                            }
                        } else {
                            first_img = Some(FirstBgImage::Gradient(g.clone()));
                            break;
                        }
                    }
                    PropertyValue::ImageUrl(u) => {
                        first_img = Some(FirstBgImage::Url(u.clone()));
                        break;
                    }
                    PropertyValue::Keyword(k) if k.contains("gradient(") && k.contains("var(") => {
                        first_img = Some(FirstBgImage::GradVar(k.clone()));
                        break;
                    }
                    _ => {}
                }
            }
            let is_none_img = values.iter().any(|v| {
                matches!(v, PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("none"))
            });
            // Several comma-separated layers: keep every one, top layer first.
            let layer_toks = split_top_level_commas(clean_tokens);
            let multi = layer_toks.len() >= 2 && !tokens_have_var(clean_tokens);
            if multi {
                let layers: Vec<PropertyValue> = layer_toks
                    .iter()
                    .map(|lt| {
                        parse_value_list(lt)
                            .into_iter()
                            .find(|v| matches!(v, PropertyValue::Gradient(_) | PropertyValue::ImageUrl(_)))
                            .unwrap_or_else(|| PropertyValue::Keyword("none".to_string()))
                    })
                    .collect();
                push("background-image", PropertyValue::ImageLayers(layers), decls);
            } else if let Some(img) = first_img {
                match img {
                    FirstBgImage::Gradient(gradient) => {
                        push("background-image", PropertyValue::Gradient(gradient), decls);
                    }
                    FirstBgImage::Url(url) => {
                        push("background-image", PropertyValue::ImageUrl(url), decls);
                    }
                    FirstBgImage::GradVar(gv) => {
                        push("background-image", PropertyValue::Keyword(gv), decls);
                    }
                }
            } else if let Some(gradient) = transparent_grad {
                push("background-image", PropertyValue::Gradient(gradient), decls);
            } else if prop_lower == "background-image" && tokens_have_var(clean_tokens) {
                push("background-image", PropertyValue::Keyword(format_tokens(clean_tokens)), decls);
            } else if is_none_img || prop_lower == "background" {
                push("background-image", PropertyValue::Keyword("none".to_string()), decls);
            }

            if prop_lower == "background" {
                emit_image_layer_subprops("background", clean_tokens, &mut |n, v| push(n, v, decls));
                if let Some(ld) = values.iter().find_map(|v| match v {
                    PropertyValue::LightDark(l, d) => Some(PropertyValue::LightDark(l.clone(), d.clone())),
                    _ => None,
                }) {
                    push("background-color", ld, decls);
                } else if let Some(color) = values.iter().find_map(|v| match v {
                    PropertyValue::Color(c) => Some(*c),
                    _ => None,
                }) {
                    push("background-color", PropertyValue::Color(color), decls);
                } else if let Some(current) = values.iter().find_map(|v| match v {
                    // `currentColor`, or a `color-mix()` that names it: resolved per element.
                    PropertyValue::Keyword(k)
                        if (k.eq_ignore_ascii_case("currentcolor")
                            || k.to_ascii_lowercase().starts_with("color-mix("))
                            && !k.contains("var(") =>
                    {
                        Some(k.clone())
                    }
                    _ => None,
                }) {
                    push("background-color", PropertyValue::Keyword(current), decls);
                } else if let Some(var_kw) = values.iter().find_map(|v| match v {
                    PropertyValue::Keyword(k) if k.contains("var(") && !k.contains("gradient(") => Some(k.clone()),
                    _ => None,
                }) {
                    push("background-color", PropertyValue::Keyword(var_kw), decls);
                } else if let Some(sys) = values.iter().find_map(|v| match v {
                    PropertyValue::Keyword(k) if is_scheme_system_color(k) => Some(k.clone()),
                    _ => None,
                }) {
                    // `background: Canvas`: resolved against the element's colour scheme.
                    push("background-color", PropertyValue::Keyword(sys), decls);
                } else if values.iter().any(|v| {
                    matches!(v, PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("inherit"))
                }) {
                    push("background-color", PropertyValue::Keyword("inherit".to_string()), decls);
                } else if !values.is_empty() {
                    push("background-color", PropertyValue::Color(Rgba::new(0, 0, 0, 0)), decls);
                }
            }
            return;
        }

        // 1. Margin and Padding shorthands (1..4 values)
        if prop_lower == "margin" || prop_lower == "padding" {
            // One `var()` can hold several sides (`padding: var(--pad)` with `--pad: 0 12px`):
            // the cascade substitutes it first, then splits the shorthand.
            if values.len() == 1 && tokens_have_var(clean_tokens) {
                push(&prop_lower, PropertyValue::Keyword(format_tokens(clean_tokens)), decls);
                return;
            }
            let prefix = prop_lower.as_str();
            let valid_vals: Vec<&PropertyValue> = values
                .iter()
                .filter(|v| is_valid_length_or_auto(v))
                .collect();
            match valid_vals.len() {
                1 => {
                    let v = valid_vals[0];
                    push(&format!("{prefix}-top"), v.clone(), decls);
                    push(&format!("{prefix}-right"), v.clone(), decls);
                    push(&format!("{prefix}-bottom"), v.clone(), decls);
                    push(&format!("{prefix}-left"), v.clone(), decls);
                }
                2 => {
                    let (v_tb, v_lr) = (valid_vals[0], valid_vals[1]);
                    push(&format!("{prefix}-top"), v_tb.clone(), decls);
                    push(&format!("{prefix}-right"), v_lr.clone(), decls);
                    push(&format!("{prefix}-bottom"), v_tb.clone(), decls);
                    push(&format!("{prefix}-left"), v_lr.clone(), decls);
                }
                3 => {
                    let (v_t, v_lr, v_b) = (valid_vals[0], valid_vals[1], valid_vals[2]);
                    push(&format!("{prefix}-top"), v_t.clone(), decls);
                    push(&format!("{prefix}-right"), v_lr.clone(), decls);
                    push(&format!("{prefix}-bottom"), v_b.clone(), decls);
                    push(&format!("{prefix}-left"), v_lr.clone(), decls);
                }
                4 => {
                    push(&format!("{prefix}-top"), valid_vals[0].clone(), decls);
                    push(&format!("{prefix}-right"), valid_vals[1].clone(), decls);
                    push(&format!("{prefix}-bottom"), valid_vals[2].clone(), decls);
                    push(&format!("{prefix}-left"), valid_vals[3].clone(), decls);
                }
                _ => {}
            }
            return;
        }

        // 1.5. Logical spacing shorthands (padding-inline, margin-inline, padding-block, margin-block)
        if matches!(
            prop_lower.as_str(),
            "padding-inline" | "margin-inline" | "padding-block" | "margin-block"
        ) {
            let valid_vals: Vec<&PropertyValue> = values
                .iter()
                .filter(|v| is_valid_length_or_auto(v))
                .collect();
            let (first, second) = match valid_vals.len() {
                1 => (Some(valid_vals[0]), Some(valid_vals[0])),
                2.. => (Some(valid_vals[0]), Some(valid_vals[1])),
                _ => (None, None),
            };
            if let (Some(a), Some(b)) = (first, second) {
                match prop_lower.as_str() {
                    // Inline sides stay logical: the style crate maps them with `direction`.
                    "padding-inline" => {
                        push("padding-inline-start", a.clone(), decls);
                        push("padding-inline-end", b.clone(), decls);
                    }
                    "margin-inline" => {
                        push("margin-inline-start", a.clone(), decls);
                        push("margin-inline-end", b.clone(), decls);
                    }
                    "padding-block" => {
                        push("padding-top", a.clone(), decls);
                        push("padding-bottom", b.clone(), decls);
                    }
                    "margin-block" => {
                        push("margin-top", a.clone(), decls);
                        push("margin-bottom", b.clone(), decls);
                    }
                    _ => {}
                }
            }
            return;
        }
        if matches!(
            prop_lower.as_str(),
            "padding-inline-start"
                | "padding-inline-end"
                | "margin-inline-start"
                | "margin-inline-end"
                | "padding-block-start"
                | "padding-block-end"
                | "margin-block-start"
                | "margin-block-end"
        ) {
            if let Some(v) = values.into_iter().find(is_valid_length_or_auto) {
                let mapped = match prop_lower.as_str() {
                    "padding-inline-start" => "padding-inline-start",
                    "padding-inline-end" => "padding-inline-end",
                    "margin-inline-start" => "margin-inline-start",
                    "margin-inline-end" => "margin-inline-end",
                    "padding-block-start" => "padding-top",
                    "padding-block-end" => "padding-bottom",
                    "margin-block-start" => "margin-top",
                    "margin-block-end" => "margin-bottom",
                    _ => unreachable!(),
                };
                push(mapped, v, decls);
            }
            return;
        }

        // 2b. aspect-ratio (e.g. aspect-ratio: 16 / 9 or aspect-ratio: 1.5)
        if prop_lower == "aspect-ratio" {
            let nums: Vec<f32> = values
                .iter()
                .filter_map(|v| match v {
                    PropertyValue::Number(n) if *n > 0.0 && n.is_finite() => Some(*n),
                    _ => None,
                })
                .collect();
            if nums.len() >= 2 && nums[1] > 0.0 {
                push("aspect-ratio", PropertyValue::Number(nums[0] / nums[1]), decls);
            } else if nums.len() == 1 {
                push("aspect-ratio", PropertyValue::Number(nums[0]), decls);
            } else if let [PropertyValue::Keyword(k)] = values.as_slice()
                && matches!(k.to_ascii_lowercase().as_str(), "auto" | "initial" | "inherit" | "unset" | "revert")
            {
                // `auto` and the CSS-wide keywords reach the style system, which resets
                // or inherits the ratio; dropping them kept a ratio from an earlier rule.
                push("aspect-ratio", PropertyValue::Keyword(k.clone()), decls);
            }
            return;
        }

        // 2c. inset and logical inset shorthands (inset, inset-inline, inset-block, inset-*-start/end)
        if prop_lower == "inset" {
            let lens: Vec<&PropertyValue> = values
                .iter()
                .filter(|v| is_valid_length_or_auto(v))
                .collect();
            let (t, r, b, l) = match lens.len() {
                1 => (lens[0], lens[0], lens[0], lens[0]),
                2 => (lens[0], lens[1], lens[0], lens[1]),
                3 => (lens[0], lens[1], lens[2], lens[1]),
                n if n >= 4 => (lens[0], lens[1], lens[2], lens[3]),
                _ => return,
            };
            push("top", t.clone(), decls);
            push("right", r.clone(), decls);
            push("bottom", b.clone(), decls);
            push("left", l.clone(), decls);
            return;
        }
        if prop_lower == "inset-inline" || prop_lower == "inset-block" {
            let lens: Vec<&PropertyValue> = values.iter().filter(|v| is_valid_length_or_auto(v)).collect();
            let (a, b) = match lens.len() {
                1 => (lens[0], lens[0]),
                n if n >= 2 => (lens[0], lens[1]),
                _ => return,
            };
            if prop_lower == "inset-inline" {
                push("inset-inline-start", a.clone(), decls);
                push("inset-inline-end", b.clone(), decls);
            } else {
                push("top", a.clone(), decls);
                push("bottom", b.clone(), decls);
            }
            return;
        }
        if let Some(mapped) = match prop_lower.as_str() {
            "inset-inline-start" => Some("inset-inline-start"),
            "inset-inline-end" => Some("inset-inline-end"),
            "inset-block-start" => Some("top"),
            "inset-block-end" => Some("bottom"),
            "inline-size" => Some("width"),
            "min-inline-size" => Some("min-width"),
            "max-inline-size" => Some("max-width"),
            "block-size" => Some("height"),
            "min-block-size" => Some("min-height"),
            "max-block-size" => Some("max-height"),
            "grid-gap" => Some("gap"),
            "grid-row-gap" => Some("row-gap"),
            "grid-column-gap" => Some("column-gap"),
            _ => None,
        } {
            if mapped == "gap" {
                let lens: Vec<&PropertyValue> = values.iter().filter(|v| is_valid_length_or_auto(v)).collect();
                if lens.len() >= 2 {
                    push("row-gap", lens[0].clone(), decls);
                    push("column-gap", lens[1].clone(), decls);
                    return;
                }
            }
            if let Some(v) = values.into_iter().find(is_valid_length_or_auto) {
                push(mapped, v, decls);
            }
            return;
        }

        // 3. Border shorthands and longhands, physical and logical (CSS Backgrounds 3 §4).
        if prop_lower.starts_with("border")
            && expand_border_decl(&prop_lower, clean_tokens, &values, important, decls)
        {
            return;
        }

        // 4. Font shorthand (e.g. font: bold 14px/1.4 Arial)
        if prop_lower == "font" {
            for v in &values {
                match v {
                    PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("bold") => {
                        push("font-weight", v.clone(), decls);
                    }
                    PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("italic") => {
                        push("font-style", v.clone(), decls);
                    }
                    v if is_valid_length_or_auto(v) && !matches!(v, PropertyValue::Auto) => {
                        push("font-size", v.clone(), decls);
                    }
                    _ => {}
                }
            }
            return;
        }

        // 4.5. Flex-flow shorthand (e.g. flex-flow: column nowrap | row wrap)
        if prop_lower == "flex-flow" {
            for v in &values {
                if let PropertyValue::Keyword(k) = v {
                    let low = k.to_ascii_lowercase();
                    match low.as_str() {
                        "row" | "row-reverse" | "column" | "column-reverse" => {
                            push("flex-direction", PropertyValue::Keyword(low), decls);
                        }
                        "wrap" | "wrap-reverse" | "nowrap" => {
                            push("flex-wrap", PropertyValue::Keyword(low), decls);
                        }
                        _ => {}
                    }
                }
            }
            return;
        }

        // 4.55. Flex shorthand (flex: 1 | flex: 0 0 240px | flex: 1 0 auto | flex: auto | flex: none)
        if prop_lower == "flex" {
            if values.len() == 1
                && matches!(&values[0], PropertyValue::Keyword(k) if k.trim_start().starts_with("var("))
            {
                push("flex", values[0].clone(), decls);
                return;
            }
            let mut numbers: Vec<f32> = Vec::new();
            let mut basis: Option<PropertyValue> = None;
            let mut keyword_mode: Option<&str> = None;
            let mut ti = 0usize;
            while ti < clean_tokens.len() {
                match &clean_tokens[ti] {
                    Token::Number(n) if n.is_finite() => {
                        if numbers.len() < 2 {
                            numbers.push((*n).max(0.0));
                        } else if *n == 0.0 {
                            basis = Some(PropertyValue::Px(0.0));
                        }
                    }
                    Token::Ident(k) if k.eq_ignore_ascii_case("auto") => {
                        if clean_tokens.len() == 1 {
                            keyword_mode = Some("auto");
                        } else {
                            basis = Some(PropertyValue::Auto);
                        }
                    }
                    Token::Ident(k) if k.eq_ignore_ascii_case("none") && clean_tokens.len() == 1 => {
                        keyword_mode = Some("none");
                    }
                    Token::Ident(k) if k.eq_ignore_ascii_case("initial") && clean_tokens.len() == 1 => {
                        keyword_mode = Some("initial");
                    }
                    Token::Dimension(..) => {
                        if let Some(v) = token_to_property_value(&clean_tokens[ti]) {
                            basis = Some(v);
                        }
                    }
                    Token::Function(_) => {
                        let start = ti;
                        let mut depth = 1usize;
                        ti += 1;
                        while ti < clean_tokens.len() && depth > 0 {
                            match &clean_tokens[ti] {
                                Token::Function(_) | Token::OpenParen => depth += 1,
                                Token::CloseParen => depth -= 1,
                                _ => {}
                            }
                            ti += 1;
                        }
                        if let Some(v) = parse_value_list(&clean_tokens[start..ti]).into_iter().next() {
                            basis = Some(v);
                        }
                        continue;
                    }
                    Token::Ident(k) if matches!(
                        k.to_ascii_lowercase().as_str(),
                        "content" | "fit-content" | "max-content" | "min-content"
                    ) => {
                        basis = Some(PropertyValue::Keyword(k.to_ascii_lowercase()));
                    }
                    _ => {}
                }
                ti += 1;
            }

            match keyword_mode {
                Some("auto") => {
                    push("flex-grow", PropertyValue::Number(1.0), decls);
                    push("flex-shrink", PropertyValue::Number(1.0), decls);
                    push("flex-basis", PropertyValue::Auto, decls);
                }
                Some("none") => {
                    push("flex-grow", PropertyValue::Number(0.0), decls);
                    push("flex-shrink", PropertyValue::Number(0.0), decls);
                    push("flex-basis", PropertyValue::Auto, decls);
                }
                Some("initial") => {
                    push("flex-grow", PropertyValue::Number(0.0), decls);
                    push("flex-shrink", PropertyValue::Number(1.0), decls);
                    push("flex-basis", PropertyValue::Auto, decls);
                }
                _ => {
                    if let Some(&grow) = numbers.first() {
                        push("flex-grow", PropertyValue::Number(grow), decls);
                    }
                    if let Some(&shrink) = numbers.get(1) {
                        push("flex-shrink", PropertyValue::Number(shrink), decls);
                    } else if numbers.len() == 1 {
                        push("flex-shrink", PropertyValue::Number(1.0), decls);
                    }
                    if let Some(b) = basis {
                        push("flex-basis", b, decls);
                    } else if !numbers.is_empty() {
                        // CSS Flexbox §7.1.1: `flex: <number>` (e.g. `flex: 1`) sets `flex-basis: 0%`.
                        push("flex-basis", PropertyValue::Percent(0.0), decls);
                    }
                }
            }
            return;
        }

        // 4.58. background-size/position/clip, mask-size/position/repeat, transform, filter, and @font-face src
        if matches!(
            prop_lower.as_str(),
            "background-size"
                | "background-position"
                | "background-repeat"
                | "background-attachment"
                | "background-origin"
                | "background-clip"
                | "-webkit-background-clip"
                | "mask-size"
                | "-webkit-mask-size"
                | "mask-position"
                | "-webkit-mask-position"
                | "mask-repeat"
                | "-webkit-mask-repeat"
                | "mask-origin"
                | "-webkit-mask-origin"
                | "mask-clip"
                | "-webkit-mask-clip"
                | "mask-mode"
                | "mask-composite"
                | "-webkit-mask-composite"
                | "object-position"
                | "align-items"
                | "align-self"
                | "align-content"
                | "justify-content"
                | "justify-items"
                | "justify-self"
                | "place-items"
                | "place-content"
                | "place-self"
                | "container"
                | "container-name"
                | "container-type"
                | "contain"
                | "contain-intrinsic-size"
                | "content-visibility"
                | "-webkit-align-items"
                | "-webkit-align-self"
                | "-webkit-align-content"
                | "-webkit-justify-content"
                | "animation"
                | "-webkit-animation"
                | "animation-name"
                | "-webkit-animation-name"
                | "animation-duration"
                | "-webkit-animation-duration"
                | "animation-timing-function"
                | "-webkit-animation-timing-function"
                | "animation-delay"
                | "-webkit-animation-delay"
                | "animation-iteration-count"
                | "-webkit-animation-iteration-count"
                | "animation-direction"
                | "-webkit-animation-direction"
                | "animation-fill-mode"
                | "-webkit-animation-fill-mode"
                | "animation-play-state"
                | "-webkit-animation-play-state"
                | "animation-composition"
                | "-webkit-animation-composition"
                | "animation-timeline"
                | "animation-range"
                | "animation-range-start"
                | "animation-range-end"
                | "scroll-timeline"
                | "scroll-timeline-name"
                | "scroll-timeline-axis"
                | "view-timeline"
                | "view-timeline-name"
                | "view-timeline-axis"
                | "view-timeline-inset"
                | "timeline-scope"
                | "transition"
                | "-webkit-transition"
                | "transition-property"
                | "-webkit-transition-property"
                | "transition-duration"
                | "-webkit-transition-duration"
                | "transition-timing-function"
                | "-webkit-transition-timing-function"
                | "transition-delay"
                | "-webkit-transition-delay"
                | "transition-behavior"
                | "-webkit-transition-behavior"
        ) {
            let norm = prop_lower.strip_prefix("-webkit-").unwrap_or(&prop_lower);
            let formatted = format_tokens(clean_tokens);
            if !formatted.trim().is_empty() {
                push(norm, PropertyValue::Keyword(formatted.trim().to_string()), decls);
            }
            return;
        }
        if matches!(
            prop_lower.as_str(),
            "transform"
                | "-webkit-transform"
                | "filter"
                | "-webkit-filter"
                | "backdrop-filter"
                | "-webkit-backdrop-filter"
                | "transform-origin"
                | "-webkit-transform-origin"
                | "perspective-origin"
                // `color-scheme: light dark` is a list: keep every keyword.
                | "color-scheme"
                | "transform-box"
                | "translate"
                | "rotate"
                | "scale"
        ) {
            let name = match prop_lower.as_str() {
                "-webkit-transform" | "-webkit-filter" | "-webkit-transform-origin" => &prop_lower[8..],
                n => n,
            };
            let formatted = format_tokens(clean_tokens);
            if !formatted.trim().is_empty() {
                push(name, PropertyValue::Keyword(formatted.trim().to_string()), decls);
            }
            return;
        }
        if prop_lower == "src" {
            let urls: Vec<String> = values
                .iter()
                .filter_map(|v| match v {
                    PropertyValue::ImageUrl(u) => Some(u.clone()),
                    _ => None,
                })
                .collect();
            if !urls.is_empty() {
                push("src", PropertyValue::Keyword(urls.join("|")), decls);
            }
            return;
        }

        // 4.6. Typed CSS Grid track lists, template areas, line placements, and gap shorthand
        if prop_lower == "grid-template-columns"
            || prop_lower == "grid-template-rows"
            || prop_lower == "grid-auto-columns"
            || prop_lower == "grid-auto-rows"
        {
            if tokens_have_var(clean_tokens) {
                push(&prop_lower, PropertyValue::Keyword(format_tokens(clean_tokens)), decls);
            } else {
                let parsed = parse_grid_track_list(clean_tokens);
                push(&prop_lower, parsed, decls);
            }
            return;
        }
        if prop_lower == "grid-template" || prop_lower == "grid" {
            if tokens_have_var(clean_tokens) {
                push(&prop_lower, PropertyValue::Keyword(format_tokens(clean_tokens)), decls);
                return;
            }
            push_grid_shorthand(clean_tokens, prop_lower == "grid", &push, decls);
            return;
        }
        if prop_lower == "grid-template-areas" {
            let rows = parse_grid_template_areas(clean_tokens);
            if !rows.is_empty() {
                push("grid-template-areas", PropertyValue::GridAreas(rows), decls);
                return;
            }
        }
        if prop_lower == "grid-area" && !tokens_have_var(clean_tokens) {
            // `grid-area: <row-start> / <column-start> / <row-end> / <column-end>`
            // (CSS Grid §8.4). A lone area name stays a name for the template lookup.
            let mut groups: Vec<Vec<Token>> = vec![Vec::new()];
            let mut depth = 0usize;
            for tok in clean_tokens {
                match tok {
                    Token::Function(_) | Token::OpenParen => depth += 1,
                    Token::CloseParen => depth = depth.saturating_sub(1),
                    _ => {}
                }
                if matches!(tok, Token::Slash) && depth == 0 {
                    groups.push(Vec::new());
                } else {
                    groups.last_mut().expect("groups starts non-empty").push(tok.clone());
                }
            }
            let is_name = |g: &[Token]| {
                g.len() == 1
                    && matches!(&g[0], Token::Ident(s) if !s.eq_ignore_ascii_case("span") && !s.eq_ignore_ascii_case("auto"))
            };
            let lone_name = groups.len() == 1 && is_name(&groups[0]);
            if !lone_name && groups.len() <= 4 && groups.iter().all(|g| !g.is_empty()) {
                // An omitted end takes the start's name, or `auto` (§8.4).
                let end_for = |start: &[Token], end: Option<&Vec<Token>>| -> Vec<Token> {
                    match end {
                        Some(e) => e.clone(),
                        None if is_name(start) => start.to_vec(),
                        None => vec![Token::Ident("auto".into())],
                    }
                };
                let row_start = groups[0].clone();
                let col_start = groups.get(1).cloned().unwrap_or_else(|| end_for(&row_start, None));
                let row_end = end_for(&row_start, groups.get(2));
                let col_end = end_for(&col_start, groups.get(3));
                for (prop, start, end) in [("grid-row", row_start, row_end), ("grid-column", col_start, col_end)] {
                    let mut toks = start;
                    toks.push(Token::Slash);
                    toks.extend(end);
                    let names_line = toks.iter().any(|t| {
                        matches!(t, Token::Ident(s) if !s.eq_ignore_ascii_case("span") && !s.eq_ignore_ascii_case("auto"))
                    });
                    if names_line {
                        push(prop, PropertyValue::Keyword(format_tokens(&toks)), decls);
                    } else {
                        push(prop, PropertyValue::GridLine(grid_area_side_placement(&toks)), decls);
                    }
                }
                return;
            }
        }
        if prop_lower == "grid-column" || prop_lower == "grid-row" {
            // Named lines (`grid-column: content`, `full-start / full-end`) stay as text
            // for the style system to resolve against the container's line names.
            let names_line = clean_tokens.iter().any(|t| {
                matches!(t, Token::Ident(s) if !s.eq_ignore_ascii_case("span") && !s.eq_ignore_ascii_case("auto"))
            });
            if tokens_have_var(clean_tokens) || names_line {
                push(&prop_lower, PropertyValue::Keyword(format_tokens(clean_tokens)), decls);
            } else {
                let placement = parse_grid_line_placement(clean_tokens);
                push(&prop_lower, PropertyValue::GridLine(placement), decls);
            }
            return;
        }
        if prop_lower == "border-spacing" {
            let lens: Vec<&PropertyValue> = values
                .iter()
                .filter(|v| {
                    matches!(
                        v,
                        PropertyValue::Px(_)
                            | PropertyValue::Em(_)
                            | PropertyValue::Lh(_)
                            | PropertyValue::FontRel(..)
                            | PropertyValue::Rem(_)
                            | PropertyValue::Pt(_)
                            | PropertyValue::Vw(_)
                            | PropertyValue::Vh(_)
                            | PropertyValue::Calc(_)
                    ) || matches!(v, PropertyValue::Number(n) if *n == 0.0)
                })
                .collect();
            if let [h, rest @ ..] = lens.as_slice() {
                let v = rest.first().copied().unwrap_or(h);
                push("-nirvana-border-spacing-h", (*h).clone(), decls);
                push("-nirvana-border-spacing-v", (*v).clone(), decls);
                return;
            }
        }
        if prop_lower == "gap" {
            let lens: Vec<&PropertyValue> = values
                .iter()
                .filter(|v| is_valid_length_or_auto(v))
                .collect();
            if lens.len() >= 2 {
                push("row-gap", lens[0].clone(), decls);
                push("column-gap", lens[1].clone(), decls);
                return;
            }
        }

        if prop_lower == "outline-width" {
            if let Some(v) = values.into_iter().find_map(|v| border_width_value(&v)) {
                push(&prop_lower, v, decls);
            }
            return;
        }

        // `outline-offset: inset` (CSS UI 4): the one keyword the length filter would drop.
        if prop_lower == "outline-offset"
            && let [PropertyValue::Keyword(k)] = values.as_slice()
            && k.eq_ignore_ascii_case("inset")
        {
            push(&prop_lower, PropertyValue::Keyword("inset".into()), decls);
            return;
        }

        // 5. Strict CSS length property filter (rejects nonzero unitless numbers for dimensions)
        if is_length_property(&prop_lower) {
            if let Some(v) = values.into_iter().find(is_valid_length_or_auto) {
                push(&prop_lower, v, decls);
            }
            return;
        }

        if let Some(v) = values.into_iter().next() {
            push(&prop_lower, v, decls);
        }
    }

    fn skip_until_decl_end(&mut self) {
        let mut brace_depth = 0usize;
        while self.peek() != &Token::Eof {
            match self.peek() {
                Token::OpenBrace => {
                    brace_depth += 1;
                    self.advance();
                }
                Token::CloseBrace => {
                    if brace_depth == 0 {
                        break;
                    }
                    brace_depth -= 1;
                    self.advance();
                    if brace_depth == 0 {
                        break;
                    }
                }
                Token::Semicolon if brace_depth == 0 => {
                    self.advance();
                    break;
                }
                _ => {
                    self.advance();
                }
            }
        }
    }

    /// Reads the declarations of a `@counter-style` block (the `{` is consumed) up to and
    /// including its `}`.
    fn parse_counter_style_descriptors(&mut self) -> Vec<(String, Vec<CounterStyleToken>)> {
        let mut out = Vec::new();
        loop {
            match self.peek() {
                Token::Eof => break,
                Token::CloseBrace => {
                    self.advance();
                    break;
                }
                Token::Semicolon => {
                    self.advance();
                    continue;
                }
                _ => {}
            }
            let name = match self.advance() {
                Token::Ident(n) => Some(n.to_ascii_lowercase()),
                _ => None,
            };
            let mut values = Vec::new();
            let mut ok = name.is_some() && self.peek() == &Token::Colon;
            if ok {
                self.advance();
            }
            let mut depth = 0usize;
            while !matches!(self.peek(), Token::Eof) {
                if depth == 0 && matches!(self.peek(), Token::Semicolon | Token::CloseBrace) {
                    break;
                }
                match self.advance() {
                    Token::Function(f) if f.eq_ignore_ascii_case("url") => {
                        let mut url = String::new();
                        while !matches!(self.peek(), Token::CloseParen | Token::Eof | Token::Semicolon | Token::CloseBrace) {
                            if let Token::String(u) | Token::Ident(u) = self.advance() {
                                url.push_str(&u);
                            }
                        }
                        if self.peek() == &Token::CloseParen {
                            self.advance();
                        }
                        values.push(CounterStyleToken::Image(url));
                    }
                    Token::Function(f) if depth == 0 && counter_math::is_math_function(&f) => {
                        // A math function whose result is an integer (`calc(1 + 2)`) stands for
                        // that integer (CSS Values 4 §10.9).
                        let mut inner = Vec::new();
                        let mut d = 1usize;
                        while !matches!(self.peek(), Token::Eof) {
                            match self.peek() {
                                Token::Function(_) | Token::OpenParen => d += 1,
                                Token::CloseParen => {
                                    d -= 1;
                                    if d == 0 {
                                        self.advance();
                                        break;
                                    }
                                }
                                Token::Semicolon | Token::CloseBrace if d == 1 => break,
                                _ => {}
                            }
                            inner.push(self.advance());
                        }
                        match counter_math::eval_function(&f, &inner) {
                            Some(n) => values.push(CounterStyleToken::Int(n)),
                            None => values.push(CounterStyleToken::Other),
                        }
                    }
                    Token::Function(_) | Token::OpenParen => {
                        depth += 1;
                        values.push(CounterStyleToken::Other);
                    }
                    Token::CloseParen => depth = depth.saturating_sub(1),
                    _ if depth > 0 => {}
                    Token::Ident(i) => values.push(CounterStyleToken::Ident(i)),
                    Token::String(st) => values.push(CounterStyleToken::Str(st)),
                    Token::Number(n) if n.fract() == 0.0 && n.is_finite() => values.push(CounterStyleToken::Int(n as i64)),
                    Token::Comma => values.push(CounterStyleToken::Comma),
                    Token::Plus => {
                        // `+5` arrives as a sign and a number.
                        match self.peek().clone() {
                            Token::Number(n) if n.fract() == 0.0 => {
                                self.advance();
                                values.push(CounterStyleToken::Int(n as i64));
                            }
                            _ => ok = false,
                        }
                    }
                    _ => values.push(CounterStyleToken::Other),
                }
            }
            if let (true, Some(name)) = (ok, name)
                && !values.is_empty()
            {
                // `!important` is not allowed in descriptors.
                if !values.iter().any(|v| matches!(v, CounterStyleToken::Ident(i) if i.eq_ignore_ascii_case("important"))) {
                    out.push((name, values));
                }
            }
        }
        out
    }

    fn skip_until_block_end(&mut self) {
        let mut depth = 1;
        while depth > 0 && self.peek() != &Token::Eof {
            match self.advance() {
                Token::OpenBrace => depth += 1,
                Token::CloseBrace => depth -= 1,
                _ => {}
            }
        }
    }
}

fn push_built_selector(
    selectors: &mut Vec<Selector>,
    segments: &mut Vec<Vec<SimpleSelector>>,
    combinators: &mut Vec<Combinator>,
    current_compound: &mut Vec<SimpleSelector>,
) {
    if !current_compound.is_empty() {
        segments.push(std::mem::take(current_compound));
    }
    let Some(subject) = segments.pop() else {
        combinators.clear();
        return;
    };
    let mut ancestors = Vec::new();
    while let Some(seg_simples) = segments.pop() {
        let comb = combinators.pop().unwrap_or(Combinator::Descendant);
        ancestors.push(SelectorSegment {
            combinator: comb,
            simple_selectors: seg_simples,
        });
    }
    combinators.clear();
    selectors.push(Selector::with_ancestors(subject, ancestors));
}

/// Serializes declaration tokens back to CSS text for properties parsed from text:
/// strings are quoted and escaped, numbers keep their sign, and a function's arguments
/// follow its name.
pub(crate) fn raw_value_text(tokens: &[Token]) -> String {
    let mut out = String::new();
    let mut prev: Option<&Token> = None;
    for tok in tokens {
        let glue = matches!(
            (prev, tok),
            (None, _) | (Some(Token::Function(_) | Token::OpenParen | Token::Plus), _) | (_, Token::CloseParen | Token::Comma)
        );
        if !glue {
            out.push(' ');
        }
        match tok {
            Token::Ident(s) => out.push_str(s),
            Token::Number(n) => out.push_str(&format!("{n}")),
            Token::Dimension(n, u) => out.push_str(&format!("{n}{}", u.as_css())),
            Token::Function(f) => {
                out.push_str(f);
                out.push('(');
            }
            Token::String(s) => {
                out.push('"');
                for ch in s.chars() {
                    match ch {
                        '"' => out.push_str("\\\""),
                        '\\' => out.push_str("\\\\"),
                        '\n' => out.push_str("\\a "),
                        c => out.push(c),
                    }
                }
                out.push('"');
            }
            Token::OpenParen => out.push('('),
            Token::CloseParen => out.push(')'),
            Token::Comma => out.push(','),
            Token::Slash => out.push('/'),
            Token::Plus => out.push('+'),
            Token::Star => out.push('*'),
            Token::Hash(h) => {
                out.push('#');
                out.push_str(h);
            }
            Token::Colon => out.push(':'),
            Token::Dot => out.push('.'),
            _ => {}
        }
        prev = Some(tok);
    }
    out
}

fn strip_important(tokens: &[Token]) -> (&[Token], bool) {
    if tokens.len() >= 2
        && matches!(tokens[tokens.len() - 2], Token::Bang)
        && matches!(&tokens[tokens.len() - 1], Token::Ident(s) if s.eq_ignore_ascii_case("important"))
    {
        return (&tokens[..tokens.len() - 2], true);
    }
    (tokens, false)
}

fn parse_value_list(tokens: &[Token]) -> Vec<PropertyValue> {
    let mut values = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            Token::Function(fname) => {
                let fn_lower = fname.to_ascii_lowercase();
                let mut depth = 1usize;
                let mut inner = Vec::new();
                i += 1;
                while i < tokens.len() && depth > 0 {
                    match &tokens[i] {
                        Token::Function(_) | Token::OpenParen => {
                            depth += 1;
                            inner.push(tokens[i].clone());
                        }
                        Token::CloseParen => {
                            depth -= 1;
                            if depth > 0 {
                                inner.push(tokens[i].clone());
                            }
                        }
                        other => inner.push(other.clone()),
                    }
                    i += 1;
                }
                if fn_lower == "light-dark" {
                    // CSS Color 5: preserve both arguments so `nirvana_style` picks the
                    // light or dark colour according to the element's inherited `color-scheme`.
                    let mut depth = 0usize;
                    let mut split_at = None;
                    for (idx, t) in inner.iter().enumerate() {
                        match t {
                            Token::Function(_) | Token::OpenParen => depth += 1,
                            Token::CloseParen => depth = depth.saturating_sub(1),
                            Token::Comma if depth == 0 => {
                                split_at = Some(idx);
                                break;
                            }
                            _ => {}
                        }
                    }
                    if let Some(pos) = split_at {
                        let light_vals = parse_value_list(&inner[..pos]);
                        let dark_vals = parse_value_list(&inner[pos + 1..]);
                        if let (Some(l), Some(d)) = (light_vals.into_iter().next(), dark_vals.into_iter().next()) {
                            values.push(PropertyValue::LightDark(Box::new(l), Box::new(d)));
                            continue;
                        }
                    }
                    values.extend(parse_value_list(&inner));
                    continue;
                }
                if matches!(
                    fn_lower.as_str(),
                    "rgb" | "rgba" | "hsl" | "hsla" | "hwb" | "lab" | "lch" | "oklab" | "oklch"
                        | "color"
                ) && let Some(c) = parse_color_function(&fn_lower, &inner)
                {
                    values.push(PropertyValue::Color(c));
                } else if fn_lower == "color-mix"
                    && let Some(c) = parse_color_mix(&inner)
                {
                    values.push(PropertyValue::Color(c));
                } else if fn_lower == "color-mix"
                    && inner.iter().any(|t| matches!(t, Token::Ident(i) if i.eq_ignore_ascii_case("currentcolor")))
                {
                    // `currentColor` is only known per element: style resolution substitutes the
                    // element's colour and parses the mix again.
                    values.push(PropertyValue::Keyword(format!("color-mix({})", format_tokens(&inner))));
                } else if fn_lower.contains("gradient")
                    && let Some(gradient) = parse_gradient_function(&fn_lower, &inner)
                {
                    values.push(PropertyValue::Gradient(gradient));
                } else if matches!(fn_lower.as_str(), "image-set" | "-webkit-image-set") {
                    if let Some(v) = pick_image_set(&inner) {
                        values.push(v);
                    }
                } else if fn_lower == "url" {
                    let target = inner
                        .iter()
                        .find_map(|t| match t {
                            Token::String(s) => Some(s.trim().to_string()),
                            Token::Ident(s) => Some(s.trim().to_string()),
                            _ => None,
                        })
                        .unwrap_or_default();
                    if !target.is_empty() {
                        values.push(PropertyValue::ImageUrl(target));
                    }
                } else if fn_lower == "var" {
                    // Always preserve `var(--name, fallback)` for cascade-time resolution so
                    // custom properties take precedence over fallbacks per CSS Custom Properties L1.
                    values.push(PropertyValue::Keyword(format!("var({})", format_tokens(&inner))));
                } else if matches!(fn_lower.as_str(), "calc" | "min" | "max" | "clamp")
                    && let Some(eval_val) = math_function_value(&fn_lower, &inner)
                {
                    values.push(eval_val);
                } else {
                    values.push(PropertyValue::Keyword(format!(
                        "{fn_lower}({})",
                        format_tokens(&inner)
                    )));
                }
                continue;
            }
            tok => {
                if let Some(val) = token_to_property_value(tok) {
                    values.push(val);
                }
            }
        }
        i += 1;
    }
    values
}

/// Family names of a `font-family` list: each comma-separated run of identifiers is one
/// family (`Source Code Pro` unquoted), strings are taken as written.
fn font_family_list(tokens: &[Token]) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for t in tokens {
        match t {
            Token::Comma => {
                if !cur.trim().is_empty() {
                    out.push(cur.trim().to_string());
                }
                cur.clear();
            }
            Token::Ident(s) | Token::String(s) => {
                if !cur.is_empty() {
                    cur.push(' ');
                }
                cur.push_str(s.trim());
            }
            _ => {}
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

/// Chooses one image from `image-set()`: skips types the engine cannot decode (HEIC)
/// and prefers the highest resolution up to 2x. A candidate may be a URL, a string or a
/// gradient (`image-set(linear-gradient(...) 1x)`).
fn pick_image_set(inner: &[Token]) -> Option<PropertyValue> {
    // Split on commas at nesting depth 0 only, so a gradient's own commas stay inside it.
    let mut cands: Vec<&[Token]> = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, t) in inner.iter().enumerate() {
        match t {
            Token::Function(_) | Token::OpenParen => depth += 1,
            Token::CloseParen => depth = depth.saturating_sub(1),
            Token::Comma if depth == 0 => {
                cands.push(&inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    cands.push(&inner[start..]);

    let mut best: Option<(f32, PropertyValue)> = None;
    for cand in cands {
        let mut image: Option<PropertyValue> = None;
        let mut ty = String::new();
        let mut res = 1.0f32;
        let mut i = 0usize;
        while i < cand.len() {
            match &cand[i] {
                Token::String(s) if image.is_none() => {
                    let s = s.trim();
                    if !s.is_empty() {
                        image = Some(PropertyValue::ImageUrl(s.to_string()));
                    }
                }
                Token::Function(f) => {
                    // Find the matching close paren of this function.
                    let mut d = 1usize;
                    let mut j = i + 1;
                    while j < cand.len() {
                        match cand[j] {
                            Token::Function(_) | Token::OpenParen => d += 1,
                            Token::CloseParen => {
                                d -= 1;
                                if d == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                        j += 1;
                    }
                    let body = &cand[i + 1..j.min(cand.len())];
                    let fl = f.to_ascii_lowercase();
                    if fl == "url" && image.is_none() {
                        if let Some(Token::String(s) | Token::Ident(s)) = body.first() {
                            let s = s.trim();
                            if !s.is_empty() {
                                image = Some(PropertyValue::ImageUrl(s.to_string()));
                            }
                        }
                    } else if fl == "type" {
                        if let Some(Token::String(s)) = body.first() {
                            ty = s.to_ascii_lowercase();
                        }
                    } else if fl.contains("gradient") && image.is_none() {
                        image = parse_gradient_function(&fl, body).map(PropertyValue::Gradient);
                    }
                    i = j;
                }
                Token::Number(n) if *n > 0.0 => res = *n,
                Token::Dimension(n, _) if *n > 0.0 => res = *n,
                _ => {}
            }
            i += 1;
        }
        let Some(image) = image else { continue };
        if ty.contains("heic") || ty.contains("heif") {
            continue;
        }
        let better = match &best {
            None => true,
            Some((r, _)) => (res <= 2.0 && (res > *r || *r > 2.0)) || (*r > 2.0 && res < *r),
        };
        if better {
            best = Some((res, image));
        }
    }
    best.map(|(_, v)| v)
}

/// `border-radius` or one of its corner longhands, physical, logical or `-webkit-`.
pub fn is_radius_property(prop: &str) -> bool {
    let p = prop.strip_prefix("-webkit-").unwrap_or(prop);
    matches!(
        p,
        "border-radius"
            | "border-top-left-radius"
            | "border-top-right-radius"
            | "border-bottom-right-radius"
            | "border-bottom-left-radius"
            | "border-start-start-radius"
            | "border-start-end-radius"
            | "border-end-end-radius"
            | "border-end-start-radius"
    )
}

fn format_tokens(tokens: &[Token]) -> String {
    let mut out = String::new();
    for (idx, tok) in tokens.iter().enumerate() {
        if idx > 0
            && !matches!(tok, Token::Comma | Token::CloseParen)
            && !matches!(tokens.get(idx - 1), Some(Token::Function(_)) | Some(Token::OpenParen))
        {
            out.push(' ');
        }
        match tok {
            Token::Ident(s) | Token::AtKeyword(s) => out.push_str(s),
            Token::Hash(s) => {
                out.push('#');
                out.push_str(s);
            }
            Token::String(s) => {
                out.push('"');
                out.push_str(s);
                out.push('"');
            }
            Token::Number(n) => out.push_str(&format!("{n}")),
            Token::Dimension(n, u) => {
                let unit = u.as_css();
                out.push_str(&format!("{n}{unit}"));
            }
            Token::Function(f) => {
                out.push_str(f);
                out.push('(');
            }
            Token::OpenParen => out.push('('),
            Token::CloseParen => out.push(')'),
            Token::Comma => out.push(','),
            Token::Star => out.push('*'),
            Token::Slash => out.push('/'),
            Token::Colon => out.push(':'),
            Token::Semicolon => out.push(';'),
            Token::Dot => out.push('.'),
            Token::Plus => out.push('+'),
            Token::Greater => out.push('>'),
            Token::Tilde => out.push('~'),
            Token::Equals => out.push('='),
            Token::OpenBracket => out.push('['),
            Token::CloseBracket => out.push(']'),
            Token::Ampersand => out.push('&'),
            _ => {}
        }
    }
    out
}

fn parse_grid_template_areas(tokens: &[Token]) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    for tok in tokens {
        if let Token::String(s) = tok {
            let cols: Vec<String> = s.split_whitespace().map(|t| t.to_string()).collect();
            if !cols.is_empty() {
                rows.push(cols);
            }
        }
    }
    rows
}

/// One axis of a numeric `grid-area` (`<start> / <end>`), where either side may be
/// `auto`. Unlike `parse_grid_line_placement`, `auto / auto` stays auto-placed.
fn grid_area_side_placement(tokens: &[Token]) -> GridPlacement {
    let slash = tokens.iter().position(|t| matches!(t, Token::Slash)).unwrap_or(tokens.len());
    let side = |part: &[Token]| -> (Option<i16>, Option<u16>) {
        match part {
            [Token::Ident(s), Token::Number(n)] if s.eq_ignore_ascii_case("span") => {
                (None, Some((*n as u16).clamp(1, 64)))
            }
            [Token::Number(n)] if *n as i16 != 0 => (Some(*n as i16), None),
            _ => (None, None),
        }
    };
    let (start, s_span) = side(&tokens[..slash]);
    let (end, e_span) = side(tokens.get(slash + 1..).unwrap_or(&[]));
    let mut placement = GridPlacement { start, end, span: s_span.or(e_span) };
    if placement.span.is_none()
        && let (Some(s), Some(e)) = (start, end)
        && e > s
        && s > 0
    {
        placement.span = Some((e - s) as u16);
    }
    placement
}

fn parse_grid_line_placement(tokens: &[Token]) -> GridPlacement {
    // Handles: `span 2`, `2`, `1 / span 3`, `1 / 4`, `1 / -1`, and named line ranges `main-start / main-end`
    let mut placement = GridPlacement::default();
    let slash_pos = tokens.iter().position(|t| matches!(t, Token::Slash));
    let (left, right) = match slash_pos {
        Some(idx) => (&tokens[..idx], Some(&tokens[idx + 1..])),
        None => (tokens, None),
    };

    let parse_side = |side: &[Token]| -> (Option<i16>, Option<u16>) {
        for i in 0..side.len() {
            if let Token::Ident(s) = &side[i]
                && s.eq_ignore_ascii_case("span")
                && let Some(Token::Number(n)) = side.get(i + 1)
            {
                return (None, Some((*n as u16).clamp(1, 64)));
            }
        }
        for tok in side {
            if let Token::Number(n) = tok {
                let v = *n as i16;
                if v != 0 {
                    return (Some(v), None);
                }
            }
        }
        (None, None)
    };

    let (l_line, l_span) = parse_side(left);
    placement.start = l_line;
    if let Some(sp) = l_span {
        placement.span = Some(sp);
    }

    if let Some(r_toks) = right {
        let (r_line, r_span) = parse_side(r_toks);
        placement.end = r_line;
        if let Some(sp) = r_span {
            placement.span = Some(sp);
        } else if let (Some(s), Some(e)) = (placement.start, placement.end) {
            if e > s && s > 0 {
                placement.span = Some((e - s) as u16);
            }
        } else if placement.start.is_none() && placement.end.is_none() {
            // Named line range (e.g. `main-start / main-end`) -> span full explicit tracks
            placement.start = Some(1);
            placement.end = Some(-1);
        }
    }
    placement
}

/// True when the value uses `sibling-index()` or `sibling-count()`.
fn tokens_have_tree_counting(tokens: &[Token]) -> bool {
    tokens.iter().any(|t| {
        matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("sibling-index") || f.eq_ignore_ascii_case("sibling-count"))
    })
}

fn tokens_have_var(tokens: &[Token]) -> bool {
    tokens
        .iter()
        .any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var")))
}

/// Extracts the first top-level `var(...)` call formatted as CSS text.
fn extract_var_call(tokens: &[Token]) -> Option<String> {
    let mut i = 0;
    while i < tokens.len() {
        if let Token::Function(f) = &tokens[i]
            && f.eq_ignore_ascii_case("var")
        {
            let start = i;
            let mut depth = 1usize;
            i += 1;
            while i < tokens.len() && depth > 0 {
                match tokens[i] {
                    Token::Function(_) | Token::OpenParen => depth += 1,
                    Token::CloseParen => depth -= 1,
                    _ => {}
                }
                i += 1;
            }
            return Some(format_tokens(&tokens[start..i]));
        }
        i += 1;
    }
    None
}

/// Extracts `repeat`, `position`, `size` (after `/`), `origin` and `clip` sub-properties
/// from a `background` or `mask` shorthand token slice (`prefix` is `"background"` or
/// `"mask"`), one comma-separated entry per layer.
fn emit_image_layer_subprops(
    prefix: &str,
    tokens: &[Token],
    push: &mut impl FnMut(&str, PropertyValue),
) {
    let mut repeats: Vec<String> = Vec::new();
    let mut positions: Vec<String> = Vec::new();
    let mut sizes: Vec<String> = Vec::new();
    let mut origins: Vec<String> = Vec::new();
    let mut clips: Vec<String> = Vec::new();
    let mut attachments: Vec<String> = Vec::new();
    let mut modes: Vec<String> = Vec::new();
    let mut composites: Vec<String> = Vec::new();
    let is_mask = prefix == "mask";
    for layer in split_top_level_commas(tokens) {
        // Only the one or two sizes right after `/` are the size: what follows them
        // (`center / cover no-repeat`) is read with the rest of the layer.
        let (combined, after_slash) = match find_top_level_slash(layer) {
            Some(idx) => {
                let after = &layer[idx + 1..];
                let n = size_prefix_len(after);
                let mut rest = layer[..idx].to_vec();
                rest.extend_from_slice(&after[n..]);
                (rest, Some(&after[..n]))
            }
            None => (layer.to_vec(), None),
        };
        let before_slash = combined.as_slice();

        let mut repeat: Vec<String> = Vec::new();
        let mut boxes: Vec<String> = Vec::new();
        let mut attachment = "scroll";
        let mut mode = "match-source";
        let mut composite = "add";
        let mut pos_toks: Vec<Token> = Vec::new();
        let mut i = 0usize;
        while i < before_slash.len() {
            match &before_slash[i] {
                Token::Function(f) => {
                    let low = f.to_ascii_lowercase();
                    let is_calc = matches!(low.as_str(), "calc" | "-webkit-calc" | "min" | "max" | "clamp");
                    let start = i;
                    let mut d = 1usize;
                    i += 1;
                    while i < before_slash.len() && d > 0 {
                        match before_slash[i] {
                            Token::Function(_) | Token::OpenParen => d += 1,
                            Token::CloseParen => d -= 1,
                            _ => {}
                        }
                        i += 1;
                    }
                    if is_calc {
                        pos_toks.extend_from_slice(&before_slash[start..i]);
                    }
                    continue;
                }
                Token::Ident(id) => {
                    let low = id.to_ascii_lowercase();
                    if matches!(low.as_str(), "no-repeat" | "repeat-x" | "repeat-y" | "repeat" | "space" | "round") {
                        repeat.push(low);
                    } else if matches!(low.as_str(), "left" | "center" | "right" | "top" | "bottom") {
                        pos_toks.push(Token::Ident(low));
                    } else if matches!(low.as_str(), "border-box" | "padding-box" | "content-box" | "text")
                        || (is_mask && matches!(low.as_str(), "no-clip" | "fill-box" | "stroke-box" | "view-box"))
                    {
                        boxes.push(low);
                    } else if is_mask && matches!(low.as_str(), "alpha" | "luminance" | "match-source") {
                        mode = match low.as_str() {
                            "alpha" => "alpha",
                            "luminance" => "luminance",
                            _ => "match-source",
                        };
                    } else if is_mask && matches!(low.as_str(), "add" | "subtract" | "intersect" | "exclude") {
                        composite = match low.as_str() {
                            "subtract" => "subtract",
                            "intersect" => "intersect",
                            "exclude" => "exclude",
                            _ => "add",
                        };
                    } else if low == "fixed" {
                        attachment = "fixed";
                    } else if low == "local" {
                        attachment = "local";
                    }
                }
                Token::Dimension(_, _) | Token::Number(_) => {
                    pos_toks.push(before_slash[i].clone());
                }
                _ => {}
            }
            i += 1;
        }

        repeats.push(if repeat.is_empty() { "repeat".to_string() } else { repeat.join(" ") });
        positions.push(if pos_toks.is_empty() { "0% 0%".to_string() } else { format_tokens(&pos_toks) });
        sizes.push(
            after_slash
                .map(format_tokens)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "auto".to_string()),
        );
        // One box sets both origin and clip; two set origin then clip.
        let default_origin = if is_mask { "border-box" } else { "padding-box" };
        let origin = boxes
            .iter()
            .find(|b| *b != "text" && *b != "no-clip")
            .cloned()
            .unwrap_or_else(|| default_origin.to_string());
        let clip = match boxes.as_slice() {
            [] => "border-box".to_string(),
            [one] => one.clone(),
            [_, second, ..] => second.clone(),
        };
        origins.push(origin);
        clips.push(clip);
        attachments.push(attachment.to_string());
        modes.push(mode.to_string());
        composites.push(composite.to_string());
    }

    push(&format!("{prefix}-repeat"), PropertyValue::Keyword(repeats.join(", ")));
    push(&format!("{prefix}-position"), PropertyValue::Keyword(positions.join(", ")));
    push(&format!("{prefix}-size"), PropertyValue::Keyword(sizes.join(", ")));
    if prefix == "background" {
        push("background-origin", PropertyValue::Keyword(origins.join(", ")));
        push("background-clip", PropertyValue::Keyword(clips.join(", ")));
        push("background-attachment", PropertyValue::Keyword(attachments.join(", ")));
    } else if is_mask {
        push("mask-origin", PropertyValue::Keyword(origins.join(", ")));
        push("mask-clip", PropertyValue::Keyword(clips.join(", ")));
        push("mask-mode", PropertyValue::Keyword(modes.join(", ")));
        push("mask-composite", PropertyValue::Keyword(composites.join(", ")));
    }
}

/// How many leading tokens of what follows a `/` in a `background` or `mask` layer make
/// up its size: `cover`, `contain`, or one or two lengths, percentages, `auto` or math
/// functions.
fn size_prefix_len(tokens: &[Token]) -> usize {
    let mut i = 0usize;
    let mut items = 0usize;
    while i < tokens.len() && items < 2 {
        match &tokens[i] {
            Token::Ident(id) if items == 0 && (id.eq_ignore_ascii_case("cover") || id.eq_ignore_ascii_case("contain")) => {
                return i + 1;
            }
            Token::Ident(id) if id.eq_ignore_ascii_case("auto") => i += 1,
            Token::Dimension(_, _) | Token::Number(_) => i += 1,
            Token::Function(f)
                if matches!(f.to_ascii_lowercase().as_str(), "calc" | "-webkit-calc" | "min" | "max" | "clamp" | "var") =>
            {
                let mut d = 1usize;
                i += 1;
                while i < tokens.len() && d > 0 {
                    match tokens[i] {
                        Token::Function(_) | Token::OpenParen => d += 1,
                        Token::CloseParen => d -= 1,
                        _ => {}
                    }
                    i += 1;
                }
            }
            _ => break,
        }
        items += 1;
    }
    i
}

/// Expands `grid-template` (and, with `full`, `grid`) into its longhands (CSS Grid 1
/// §7.4 and §7.8): `none`, `<rows> / <columns>`, the areas form (`"a b" 40px "c d" / 1fr 1fr`),
/// and for `grid` the `auto-flow` forms (`<rows> / auto-flow dense 50px`,
/// `auto-flow 40px / <columns>`). Longhands it leaves out go back to their initial values.
fn push_grid_shorthand(
    tokens: &[Token],
    full: bool,
    push: &impl Fn(&str, PropertyValue, &mut Vec<Declaration>),
    decls: &mut Vec<Declaration>,
) {
    let is_ident = |t: &Token, w: &str| matches!(t, Token::Ident(s) if s.eq_ignore_ascii_case(w));
    let none = || PropertyValue::Keyword("none".to_string());
    let auto = || PropertyValue::Keyword("auto".to_string());
    let reset_auto = |push: &dyn Fn(&str, PropertyValue, &mut Vec<Declaration>), decls: &mut Vec<Declaration>| {
        push("grid-auto-rows", auto(), decls);
        push("grid-auto-columns", auto(), decls);
        push("grid-auto-flow", PropertyValue::Keyword("row".to_string()), decls);
    };
    if tokens.len() == 1 && is_ident(&tokens[0], "none") {
        push("grid-template-rows", none(), decls);
        push("grid-template-columns", none(), decls);
        push("grid-template-areas", none(), decls);
        if full {
            reset_auto(push, decls);
        }
        return;
    }
    let Some(slash) = find_top_level_slash(tokens) else {
        return;
    };
    let (left, right) = (&tokens[..slash], &tokens[slash + 1..]);
    // `auto-flow [dense]? <track-size>*` on one side of the slash.
    let auto_flow = |side: &[Token]| -> Option<(bool, Vec<Token>)> {
        let pos = side.iter().position(|t| is_ident(t, "auto-flow"))?;
        let dense = side.iter().any(|t| is_ident(t, "dense"));
        let rest = side
            .iter()
            .enumerate()
            .filter(|(i, t)| *i != pos && !is_ident(t, "dense"))
            .map(|(_, t)| t.clone())
            .collect();
        Some((dense, rest))
    };
    if full {
        if let Some((dense, sizes)) = auto_flow(right) {
            push("grid-template-rows", parse_grid_track_list(left), decls);
            push("grid-template-columns", none(), decls);
            push("grid-template-areas", none(), decls);
            push("grid-auto-rows", auto(), decls);
            let sizes = if sizes.is_empty() { auto() } else { parse_grid_track_list(&sizes) };
            push("grid-auto-columns", sizes, decls);
            let flow = if dense { "column dense" } else { "column" };
            push("grid-auto-flow", PropertyValue::Keyword(flow.to_string()), decls);
            return;
        }
        if let Some((dense, sizes)) = auto_flow(left) {
            push("grid-template-rows", none(), decls);
            push("grid-template-columns", parse_grid_track_list(right), decls);
            push("grid-template-areas", none(), decls);
            let sizes = if sizes.is_empty() { auto() } else { parse_grid_track_list(&sizes) };
            push("grid-auto-rows", sizes, decls);
            push("grid-auto-columns", auto(), decls);
            let flow = if dense { "row dense" } else { "row" };
            push("grid-auto-flow", PropertyValue::Keyword(flow.to_string()), decls);
            return;
        }
    }
    if left.iter().any(|t| matches!(t, Token::String(_))) {
        // Areas form: each string is a row, and the size after it (or `auto`) its height.
        let mut rows: Vec<Token> = Vec::new();
        let (mut pending, mut in_names) = (false, false);
        for t in left {
            match t {
                Token::String(_) => {
                    if pending {
                        rows.push(Token::Ident("auto".to_string()));
                    }
                    pending = true;
                }
                Token::OpenBracket => {
                    if pending {
                        rows.push(Token::Ident("auto".to_string()));
                        pending = false;
                    }
                    in_names = true;
                    rows.push(t.clone());
                }
                Token::CloseBracket => {
                    in_names = false;
                    rows.push(t.clone());
                }
                _ => {
                    rows.push(t.clone());
                    if !in_names {
                        pending = false;
                    }
                }
            }
        }
        if pending {
            rows.push(Token::Ident("auto".to_string()));
        }
        push("grid-template-rows", parse_grid_track_list(&rows), decls);
        push("grid-template-areas", PropertyValue::GridAreas(parse_grid_template_areas(left)), decls);
    } else {
        push("grid-template-rows", parse_grid_track_list(left), decls);
        push("grid-template-areas", none(), decls);
    }
    push("grid-template-columns", parse_grid_track_list(right), decls);
    if full {
        reset_auto(push, decls);
    }
}

fn find_top_level_slash(tokens: &[Token]) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, tok) in tokens.iter().enumerate() {
        match tok {
            Token::Function(_) | Token::OpenParen => depth += 1,
            Token::CloseParen => depth = depth.saturating_sub(1),
            Token::Slash if depth == 0 => return Some(idx),
            _ => {}
        }
    }
    None
}

const BORDER_SIDES: [&str; 4] = ["top", "right", "bottom", "left"];

/// Maps a logical border property (horizontal writing, left-to-right) to the physical
/// sides it sets and the part it names (`""`, `"-width"`, `"-style"` or `"-color"`).
/// `None` for a property that is not a border side property.
fn border_property_sides(prop: &str) -> Option<(Vec<usize>, &str)> {
    let rest = prop.strip_prefix("border")?;
    let (sides, part): (Vec<usize>, &str) = if rest.is_empty() {
        (vec![0, 1, 2, 3], "")
    } else if let Some(part) = ["-width", "-style", "-color"].into_iter().find(|p| rest == *p) {
        (vec![0, 1, 2, 3], part)
    } else {
        let (side, part) = match rest.find(['-']).and_then(|_| {
            ["-width", "-style", "-color"]
                .into_iter()
                .find(|p| rest.ends_with(p) && rest.len() > p.len())
                .map(|p| (&rest[..rest.len() - p.len()], p))
        }) {
            Some((side, part)) => (side, part),
            None => (rest, ""),
        };
        let sides = match side {
            "-top" | "-block-start" => vec![0],
            "-right" | "-inline-end" => vec![1],
            "-bottom" | "-block-end" => vec![2],
            "-left" | "-inline-start" => vec![3],
            "-block" => vec![0, 2],
            "-inline" => vec![3, 1],
            _ => return None,
        };
        (sides, part)
    };
    Some((sides, part))
}

fn is_border_style_keyword(v: &PropertyValue) -> bool {
    matches!(v, PropertyValue::Keyword(k) if matches!(
        k.trim().to_ascii_lowercase().as_str(),
        "none" | "hidden" | "solid" | "dashed" | "dotted" | "double" | "groove" | "ridge" | "inset" | "outset"
    ))
}

fn is_border_color_value(v: &PropertyValue) -> bool {
    matches!(v, PropertyValue::Color(_) | PropertyValue::LightDark(_, _))
        || matches!(v, PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("currentcolor"))
}

fn is_css_wide_keyword(v: &PropertyValue) -> bool {
    matches!(v, PropertyValue::Keyword(k) if matches!(
        k.trim().to_ascii_lowercase().as_str(),
        "inherit" | "initial" | "unset" | "revert" | "revert-layer"
    ))
}

/// Expands `border`, `border-<side>`, `border-<side>-<part>`, `border-<part>` and the
/// logical `border-block*` / `border-inline*` forms into per-side longhands. Returns
/// false when `prop` is not one of them (e.g. `border-radius`), so the caller goes on.
fn expand_border_decl(
    prop: &str,
    tokens: &[Token],
    values: &[PropertyValue],
    important: bool,
    out: &mut Vec<Declaration>,
) -> bool {
    let Some((sides, part)) = border_property_sides(prop) else {
        return false;
    };
    let push = |name: String, v: PropertyValue, out: &mut Vec<Declaration>| {
        out.push(Declaration::with_importance(&name, v, important));
    };
    // A side set as a whole uses the all-sides name; one side uses its own.
    let name_for = |side: Option<usize>, part: &str| match side {
        None => format!("border{part}"),
        Some(i) => format!("border-{}{part}", BORDER_SIDES[i]),
    };
    let all_sides = sides.len() == 4;

    // `var()` is resolved per element; keep the whole value and re-parse it then.
    if tokens_have_var(tokens) {
        let text = PropertyValue::Keyword(format_tokens(tokens));
        if all_sides {
            push(name_for(None, part), text, out);
        } else {
            for &i in &sides {
                push(name_for(Some(i), part), text.clone(), out);
            }
        }
        return true;
    }
    if values.len() == 1 && is_css_wide_keyword(&values[0]) {
        let parts: &[&str] = if part.is_empty() { &["-width", "-style", "-color"] } else { &[""] };
        for p in parts {
            let p = if p.is_empty() { part } else { p };
            for &i in &sides {
                push(name_for(Some(i), p), values[0].clone(), out);
            }
        }
        return true;
    }

    if part.is_empty() {
        // Shorthand: at most one width, one style and one colour; the rest reset.
        let mut width = None;
        let mut style = None;
        let mut color = None;
        for v in values {
            if style.is_none() && is_border_style_keyword(v) {
                style = Some(v.clone());
            } else if color.is_none() && is_border_color_value(v) {
                color = Some(v.clone());
            } else if width.is_none()
                && !matches!(v, PropertyValue::Auto)
                && let Some(w) = border_width_value(v)
            {
                width = Some(w);
            } else {
                return true; // invalid: the whole declaration is dropped
            }
        }
        let width = width.unwrap_or(PropertyValue::Px(3.0));
        let style = style.unwrap_or_else(|| PropertyValue::Keyword("none".to_string()));
        let color = color.unwrap_or_else(|| PropertyValue::Keyword("currentcolor".to_string()));
        if all_sides {
            push(name_for(None, "-width"), width, out);
            push(name_for(None, "-style"), style, out);
            push(name_for(None, "-color"), color, out);
        } else {
            for &i in &sides {
                push(name_for(Some(i), "-width"), width.clone(), out);
                push(name_for(Some(i), "-style"), style.clone(), out);
                push(name_for(Some(i), "-color"), color.clone(), out);
            }
        }
        return true;
    }

    let valid = |v: &PropertyValue| -> Option<PropertyValue> {
        match part {
            "-width" => (!matches!(v, PropertyValue::Auto)).then(|| border_width_value(v)).flatten(),
            "-style" => is_border_style_keyword(v).then(|| v.clone()),
            _ => is_border_color_value(v).then(|| v.clone()),
        }
    };
    let mut parsed = Vec::with_capacity(values.len());
    for v in values {
        match valid(v) {
            Some(p) => parsed.push(p),
            None => return true,
        }
    }
    let limit = match sides.len() {
        4 => 4,
        2 => 2,
        _ => 1,
    };
    if parsed.is_empty() || parsed.len() > limit {
        return true;
    }
    if all_sides {
        if parsed.len() == 1 {
            push(name_for(None, part), parsed[0].clone(), out);
            return true;
        }
        // top, right, bottom, left with the usual 1-4 value repetition.
        let pick = |i: usize| -> PropertyValue {
            let idx = match (parsed.len(), i) {
                (2, 0 | 2) => 0,
                (2, _) => 1,
                (3, 0) => 0,
                (3, 2) => 2,
                (3, _) => 1,
                (_, i) => i,
            };
            parsed[idx].clone()
        };
        for i in 0..4 {
            push(name_for(Some(i), part), pick(i), out);
        }
    } else {
        // Logical pairs: start then end; one value sets both.
        for (n, &i) in sides.iter().enumerate() {
            let v = parsed.get(n).unwrap_or(&parsed[0]).clone();
            push(name_for(Some(i), part), v, out);
        }
    }
    true
}

fn border_width_value(val: &PropertyValue) -> Option<PropertyValue> {
    if is_valid_length_or_auto(val) {
        return Some(val.clone());
    }
    if let PropertyValue::Keyword(k) = val {
        return match k.to_ascii_lowercase().as_str() {
            "thin" => Some(PropertyValue::Px(1.0)),
            "medium" => Some(PropertyValue::Px(3.0)),
            "thick" => Some(PropertyValue::Px(5.0)),
            _ => None,
        };
    }
    None
}

/// Splits a comma-separated list at top-level commas.
fn split_top_level_commas(tokens: &[Token]) -> Vec<&[Token]> {
    let mut layers: Vec<&[Token]> = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    for (idx, tok) in tokens.iter().enumerate() {
        match tok {
            Token::Function(_) | Token::OpenParen => depth += 1,
            Token::CloseParen => depth = depth.saturating_sub(1),
            Token::Comma if depth == 0 => {
                layers.push(&tokens[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    layers.push(&tokens[start..]);
    layers
}

/// `box-shadow: <shadow>#` where `<shadow> = <color>? && [<length>{2} <length [0,inf]>?
/// <length>?] && inset?` (CSS Backgrounds 3 §7.1). Any invalid layer makes the whole
/// value invalid.
fn parse_box_shadow_layers(tokens: &[Token]) -> Option<Vec<ShadowLayer>> {
    let is_length = |v: &PropertyValue| {
        matches!(
            v,
            PropertyValue::Px(_)
                | PropertyValue::Em(_)
                | PropertyValue::Lh(_)
                | PropertyValue::FontRel(..)
                | PropertyValue::Rem(_)
                | PropertyValue::Pt(_)
                | PropertyValue::Vw(_)
                | PropertyValue::Vh(_)
                | PropertyValue::Calc(_)
        ) || matches!(v, PropertyValue::Number(n) if *n == 0.0)
    };
    let mut out = Vec::new();
    for layer in split_top_level_commas(tokens) {
        let parsed = parse_value_list(layer);
        if parsed.is_empty() {
            return None;
        }
        let mut lengths: Vec<PropertyValue> = Vec::new();
        let mut color: Option<Option<Rgba>> = None;
        let mut inset = false;
        // Lengths must be one contiguous run.
        let mut lengths_done = false;
        for v in parsed {
            if is_length(&v) {
                if lengths_done || lengths.len() == 4 {
                    return None;
                }
                lengths.push(v);
                continue;
            }
            if !lengths.is_empty() {
                lengths_done = true;
            }
            match v {
                PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("inset") && !inset => inset = true,
                PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("currentcolor") && color.is_none() => color = Some(None),
                PropertyValue::Color(c) if color.is_none() => color = Some(Some(c)),
                // `light-dark()` resolves at compute time elsewhere; a shadow keeps the light one.
                PropertyValue::LightDark(light, _) if color.is_none() => match *light {
                    PropertyValue::Color(c) => color = Some(Some(c)),
                    _ => color = Some(None),
                },
                _ => return None,
            }
        }
        if lengths.len() < 2 {
            return None;
        }
        let zero = PropertyValue::Px(0.0);
        let blur = lengths.get(2).cloned().unwrap_or_else(|| zero.clone());
        if matches!(blur, PropertyValue::Px(b) | PropertyValue::Em(b) | PropertyValue::FontRel(b, _) | PropertyValue::Rem(b) | PropertyValue::Pt(b) if b < 0.0) {
            return None;
        }
        let spread = lengths.get(3).cloned().unwrap_or(zero);
        let mut it = lengths.into_iter();
        out.push(ShadowLayer {
            offset_x: it.next()?,
            offset_y: it.next()?,
            blur,
            spread,
            color: color.unwrap_or(None),
            inset,
        });
    }
    Some(out)
}

fn parse_shadow_layers(tokens: &[Token]) -> Option<PropertyValue> {
    let mut layers: Vec<&[Token]> = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    for (idx, tok) in tokens.iter().enumerate() {
        match tok {
            Token::Function(_) | Token::OpenParen => depth += 1,
            Token::CloseParen => depth = depth.saturating_sub(1),
            Token::Comma if depth == 0 => {
                layers.push(&tokens[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    layers.push(&tokens[start..]);

    let mut fallback_inset: Option<PropertyValue> = None;
    for layer in layers {
        let parsed = parse_value_list(layer);
        let mut nums: Vec<f32> = Vec::new();
        let mut color: Option<Rgba> = None;
        let mut is_inset = false;
        for v in &parsed {
            match v {
                PropertyValue::Px(p) => nums.push(*p),
                PropertyValue::Number(n) => nums.push(*n),
                PropertyValue::Em(e) | PropertyValue::Rem(e) => nums.push(*e * 16.0),
                PropertyValue::FontRel(e, u) => nums.push(*e * u.em_estimate() * 16.0),
                PropertyValue::Pt(pt) => nums.push(*pt * (4.0 / 3.0)),
                PropertyValue::Color(c) => color = Some(*c),
                PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("inset") => is_inset = true,
                _ => {}
            }
        }
        if nums.len() >= 2
            && let Some(c) = color.filter(|c| c.a > 0)
        {
            let val = PropertyValue::Shadow {
                x: nums[0],
                y: nums[1],
                blur: nums.get(2).copied().unwrap_or(0.0).max(0.0),
                color: c,
            };
            if !is_inset {
                return Some(val);
            }
            if fallback_inset.is_none() {
                fallback_inset = Some(val);
            }
        }
    }
    fallback_inset
}

fn parse_single_grid_track(tokens: &[Token]) -> Option<GridTrackDef> {
    if tokens.is_empty() {
        return None;
    }
    match &tokens[0] {
        Token::Number(v) if *v == 0.0 => Some(GridTrackDef::Px(0.0)),
        Token::Dimension(v, DimensionUnit::Px) => Some(GridTrackDef::Px(v.max(0.0))),
        Token::Dimension(v, DimensionUnit::Rem | DimensionUnit::Em) => {
            Some(GridTrackDef::Px((v * 16.0).max(0.0)))
        }
        Token::Dimension(v, DimensionUnit::Pt) => Some(GridTrackDef::Px((v * 4.0 / 3.0).max(0.0))),
        Token::Dimension(v, DimensionUnit::Vw) => Some(GridTrackDef::Px((v * 3.92).max(0.0))),
        Token::Dimension(v, DimensionUnit::Vh) => Some(GridTrackDef::Px((v * 8.0).max(0.0))),
        Token::Dimension(v, DimensionUnit::Percent) => Some(GridTrackDef::Percent(v.max(0.0))),
        Token::Dimension(v, DimensionUnit::Fr) => Some(GridTrackDef::Fr(v.max(0.01))),
        Token::Ident(s) if s.eq_ignore_ascii_case("auto") => Some(GridTrackDef::Auto),
        Token::Ident(s) if s.eq_ignore_ascii_case("min-content") => Some(GridTrackDef::MinContent),
        Token::Ident(s) if s.eq_ignore_ascii_case("max-content") => Some(GridTrackDef::MaxContent),
        Token::Function(f) if f.eq_ignore_ascii_case("fit-content") => Some(GridTrackDef::MaxContent),
        Token::Function(f)
            if matches!(f.to_ascii_lowercase().as_str(), "calc" | "min" | "max" | "clamp") =>
        {
            let inner = tokens.get(1..tokens.len().saturating_sub(1)).unwrap_or(&[]);
            match math_function_value(&f.to_ascii_lowercase(), inner)? {
                PropertyValue::Px(p) => Some(GridTrackDef::Px(p.max(0.0))),
                PropertyValue::Rem(r) | PropertyValue::Em(r) => Some(GridTrackDef::Px((r * 16.0).max(0.0))),
                PropertyValue::Percent(pct) => Some(GridTrackDef::Percent(pct.max(0.0))),
                PropertyValue::Vw(vw) => Some(GridTrackDef::Px((vw * 3.92).max(0.0))),
                PropertyValue::Vh(vh) => Some(GridTrackDef::Px((vh * 8.0).max(0.0))),
                PropertyValue::Calc(node) => {
                    let cx = crate::calc::CalcContext::new(
                        16.0,
                        16.0,
                        DEFAULT_MEDIA_VIEWPORT_WIDTH,
                        DEFAULT_MEDIA_VIEWPORT_HEIGHT,
                        DEFAULT_MEDIA_VIEWPORT_WIDTH,
                    );
                    if node.has_percent() {
                        Some(GridTrackDef::Fr((node.eval(&cx) / DEFAULT_MEDIA_VIEWPORT_WIDTH).max(0.01)))
                    } else {
                        Some(GridTrackDef::Px(node.eval(&cx).max(0.0)))
                    }
                }
                _ => None,
            }
        }
        Token::Function(f) if f.eq_ignore_ascii_case("minmax") => {
            let mut min_px = 0.0f32;
            let mut max_fr = 1.0f32;
            let mut max_px: Option<f32> = None;
            // A keyword maximum sizes the track by its content, not as a flexible `fr`
            // track: GitHub's list rows use `minmax(0, max-content)` for an actions column
            // that is often empty, and as `1fr` it took half the row from the titles.
            let mut max_kw: Option<GridTrackDef> = None;
            let mut saw_comma = false;
            for tok in &tokens[1..] {
                match tok {
                    Token::Comma => saw_comma = true,
                    Token::CloseParen => break,
                    Token::Ident(k) if saw_comma => {
                        max_kw = match k.to_ascii_lowercase().as_str() {
                            "max-content" => Some(GridTrackDef::MaxContent),
                            "min-content" => Some(GridTrackDef::MinContent),
                            "auto" => Some(GridTrackDef::Auto),
                            _ => max_kw,
                        };
                    }
                    Token::Number(v) if !saw_comma && *v == 0.0 => min_px = 0.0,
                    Token::Dimension(v, DimensionUnit::Px) if !saw_comma => min_px = v.max(0.0),
                    Token::Dimension(v, DimensionUnit::Rem | DimensionUnit::Em) if !saw_comma => {
                        min_px = (v * 16.0).max(0.0);
                    }
                    Token::Dimension(v, DimensionUnit::Fr) if saw_comma => max_fr = v.max(0.01),
                    Token::Dimension(v, DimensionUnit::Px) if saw_comma => max_px = Some(v.max(0.0)),
                    Token::Dimension(v, DimensionUnit::Rem | DimensionUnit::Em) if saw_comma => {
                        max_px = Some((v * 16.0).max(0.0));
                    }
                    _ => {}
                }
            }
            if max_kw.is_some() {
                // The track model has no length floor for a content maximum; the minimum
                // is dropped, which only matters when the content is narrower than it.
                return max_kw;
            }
            Some(match max_px {
                Some(mx) => GridTrackDef::MinMaxPx(min_px, mx),
                None => GridTrackDef::MinMax(min_px, max_fr),
            })
        }
        _ => None,
    }
}

fn parse_grid_track_list(tokens: &[Token]) -> PropertyValue {
    let mut tracks: Vec<GridTrackDef> = Vec::new();
    // `[name]` line names, keyed by the 1-based line they precede (CSS Grid §7.2.2).
    let mut line_names: Vec<(u16, String)> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            Token::OpenBracket => {
                i += 1;
                while i < tokens.len() && !matches!(tokens[i], Token::CloseBracket) {
                    if let Token::Ident(name) = &tokens[i] {
                        let line = u16::try_from(tracks.len() + 1).unwrap_or(u16::MAX);
                        line_names.push((line, name.clone()));
                    }
                    i += 1;
                }
                i += 1;
                continue;
            }
            Token::Ident(s)
                if s.eq_ignore_ascii_case("none")
                    || s.eq_ignore_ascii_case("subgrid")
                    || s.eq_ignore_ascii_case("unset")
                    || s.eq_ignore_ascii_case("initial")
                    || s.eq_ignore_ascii_case("revert") =>
            {
                return PropertyValue::GridTracks(Vec::new());
            }
            Token::Function(f) if f.eq_ignore_ascii_case("repeat") => {
                let mut depth = 1usize;
                let mut inner = Vec::new();
                i += 1;
                while i < tokens.len() && depth > 0 {
                    match &tokens[i] {
                        Token::Function(_) | Token::OpenParen => {
                            depth += 1;
                            inner.push(tokens[i].clone());
                        }
                        Token::CloseParen => {
                            depth -= 1;
                            if depth > 0 {
                                inner.push(tokens[i].clone());
                            }
                        }
                        other => inner.push(other.clone()),
                    }
                    i += 1;
                }
                if let Some(comma) = inner.iter().position(|t| matches!(t, Token::Comma)) {
                    let count_tok = inner.first();
                    let body = &inner[comma + 1..];
                    if let Some(Token::Ident(kw)) = count_tok
                        && (kw.eq_ignore_ascii_case("auto-fit") || kw.eq_ignore_ascii_case("auto-fill"))
                    {
                        // The column minimum: `Npx`, or the first argument of `minmax()`
                        // whatever its maximum (`1fr`, `auto`, `max-content`).
                        let minmax_floor = || -> Option<f32> {
                            if !matches!(body.first(), Some(Token::Function(f)) if f.eq_ignore_ascii_case("minmax")) {
                                return None;
                            }
                            body[1..].iter().take_while(|t| !matches!(t, Token::Comma)).find_map(|t| match t {
                                Token::Dimension(v, DimensionUnit::Px) => Some(*v),
                                Token::Dimension(v, DimensionUnit::Rem | DimensionUnit::Em) => Some(v * 16.0),
                                _ => None,
                            })
                        };
                        let min_px = match parse_single_grid_track(body) {
                            Some(GridTrackDef::MinMax(m, _)) => m.max(40.0),
                            Some(GridTrackDef::Px(p)) => p.max(40.0),
                            _ => minmax_floor().map_or(200.0, |m| m.max(40.0)),
                        };
                        return PropertyValue::GridAutoFit(min_px);
                    }
                    if let Some(Token::Number(n)) = count_tok {
                        let rep = (*n as usize).clamp(1, 64);
                        let sub = match parse_grid_track_list(body) {
                            PropertyValue::GridTracks(sub) => Some(sub),
                            // Line names inside `repeat()` are not tracked; the tracks are.
                            PropertyValue::GridTracksNamed(sub, _) => Some(sub),
                            _ => None,
                        };
                        if let Some(sub) = sub {
                            let items = if sub.is_empty() { vec![GridTrackDef::Fr(1.0)] } else { sub };
                            for _ in 0..rep {
                                tracks.extend_from_slice(&items);
                            }
                        }
                    }
                }
                continue;
            }
            Token::Function(f)
                if matches!(
                    f.to_ascii_lowercase().as_str(),
                    "minmax" | "calc" | "min" | "max" | "clamp"
                ) =>
            {
                let start = i;
                let mut depth = 1usize;
                i += 1;
                while i < tokens.len() && depth > 0 {
                    match &tokens[i] {
                        Token::Function(_) | Token::OpenParen => depth += 1,
                        Token::CloseParen => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                if let Some(t) = parse_single_grid_track(&tokens[start..i]) {
                    tracks.push(t);
                }
                continue;
            }
            Token::Function(f) if f.eq_ignore_ascii_case("fit-content") => {
                let mut depth = 1usize;
                i += 1;
                while i < tokens.len() && depth > 0 {
                    match &tokens[i] {
                        Token::Function(_) | Token::OpenParen => depth += 1,
                        Token::CloseParen => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                tracks.push(GridTrackDef::MaxContent);
                continue;
            }
            Token::Dimension(..) | Token::Ident(_) | Token::Number(_) => {
                if let Some(t) = parse_single_grid_track(&tokens[i..=i]) {
                    tracks.push(t);
                }
            }
            _ => {}
        }
        i += 1;
    }
    if line_names.is_empty() {
        PropertyValue::GridTracks(tracks)
    } else {
        PropertyValue::GridTracksNamed(tracks, line_names)
    }
}
/// Expands the `font` shorthand (CSS Fonts 4 §2.8) into its longhands, except
/// `font-family`, which the caller extracts separately.
///
/// `[ <style> || <weight> || <variant> || <stretch> ]? <size> [ / <line-height> ]? <family>`
/// Every longhand the shorthand omits is reset to its initial value; notably
/// `line-height` goes back to `normal`.
fn expand_font_shorthand(tokens: &[Token]) -> Vec<(&'static str, PropertyValue)> {
    let kw = |s: &str| PropertyValue::Keyword(s.to_string());
    let words: Vec<&Token> = tokens.iter().collect();

    // CSS-wide keyword: applies to every longhand.
    if let [Token::Ident(k)] = words.as_slice() {
        let low = k.to_ascii_lowercase();
        if matches!(low.as_str(), "inherit" | "initial" | "unset" | "revert") {
            return ["font-style", "font-weight", "font-size", "line-height"]
                .into_iter()
                .map(|n| (n, kw(&low)))
                .collect();
        }
        // System fonts: the platform UI font, about 13.33px in Chromium.
        if matches!(
            low.as_str(),
            "caption" | "icon" | "menu" | "message-box" | "small-caption" | "status-bar"
        ) {
            return vec![
                ("font-style", kw("normal")),
                ("font-weight", kw("normal")),
                ("font-size", PropertyValue::Px(13.333)),
                ("line-height", kw("normal")),
            ];
        }
    }
    let mut style = kw("normal");
    let mut weight = kw("normal");
    let mut size: Option<PropertyValue> = None;
    let mut line_height: Option<PropertyValue> = Some(kw("normal"));
    let mut i = 0;
    while i < words.len() {
        match words[i] {
            // A function (var(), calc()) before the size can't be split here. After the size
            // it belongs to the family list (handled separately), so stop scanning.
            Token::Function(_) if size.is_none() => return Vec::new(),
            Token::Function(_) => break,
            Token::Slash if size.is_some() && matches!(words.get(i + 1), Some(Token::Function(_))) => {
                // `/var(--lh)`: leave line-height to other declarations.
                line_height = None;
                break;
            }
            Token::Ident(k) if size.is_none() => {
                let low = k.to_ascii_lowercase();
                match low.as_str() {
                    "italic" | "oblique" => style = kw(&low),
                    "bold" | "bolder" | "lighter" => weight = kw(&low),
                    "xx-small" | "x-small" | "small" | "medium" | "large" | "x-large"
                    | "xx-large" | "xxx-large" | "smaller" | "larger" => size = Some(kw(&low)),
                    // normal, small-caps, stretch keywords: no longhand modelled here.
                    _ => {}
                }
            }
            Token::Number(n) if size.is_none() && (1.0..=1000.0).contains(n) => {
                weight = PropertyValue::Number(*n);
            }
            Token::Number(n) if size.is_none() && *n == 0.0 => {
                size = Some(PropertyValue::Px(0.0));
            }
            Token::Dimension(..) if size.is_none() => {
                size = token_to_property_value(words[i]);
            }
            Token::Slash if size.is_some() => {
                if let Some(next) = words.get(i + 1) {
                    match next {
                        Token::Ident(k) if k.eq_ignore_ascii_case("normal") => {
                            line_height = Some(kw("normal"));
                        }
                        Token::Number(n) => line_height = Some(PropertyValue::Number(*n)),
                        other => {
                            if let Some(v) = token_to_property_value(other) {
                                line_height = Some(v);
                            }
                        }
                    }
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }

    // A shorthand without a size is invalid and must be dropped entirely.
    let Some(size) = size else { return Vec::new() };
    let mut out = vec![
        ("font-style", style),
        ("font-weight", weight),
        ("font-size", size),
    ];
    if let Some(lh) = line_height {
        out.push(("line-height", lh));
    }
    out
}

fn token_to_property_value(tok: &Token) -> Option<PropertyValue> {
    match tok {
        Token::Dimension(val, DimensionUnit::Px) => Some(PropertyValue::Px(*val)),
        Token::Dimension(val, DimensionUnit::Percent) => Some(PropertyValue::Percent(*val)),
        Token::Dimension(val, DimensionUnit::Em) => Some(PropertyValue::Em(*val)),
        Token::Dimension(val, DimensionUnit::Lh) => Some(PropertyValue::Lh(*val)),
        Token::Dimension(val, DimensionUnit::Ch) => Some(PropertyValue::FontRel(*val, FontRelUnit::Ch)),
        Token::Dimension(val, DimensionUnit::Ex) => Some(PropertyValue::FontRel(*val, FontRelUnit::Ex)),
        Token::Dimension(val, DimensionUnit::Cap) => Some(PropertyValue::FontRel(*val, FontRelUnit::Cap)),
        Token::Dimension(val, DimensionUnit::Ic) => Some(PropertyValue::FontRel(*val, FontRelUnit::Ic)),
        Token::Dimension(val, DimensionUnit::Rem) => Some(PropertyValue::Rem(*val)),
        Token::Dimension(val, DimensionUnit::Pt) => Some(PropertyValue::Pt(*val)),
        Token::Dimension(val, DimensionUnit::Vw) => Some(PropertyValue::Vw(*val)),
        Token::Dimension(val, DimensionUnit::Vh) => Some(PropertyValue::Vh(*val)),
        Token::Dimension(val, DimensionUnit::Fr) => Some(PropertyValue::Keyword(format!("{val}fr"))),
        // vmin/vmax and the container query units resolve per element: keep them symbolic.
        Token::Dimension(val, unit) => crate::calc::CalcTerms::from_dimension(*val, *unit)
            .map(|t| PropertyValue::Calc(Box::new(crate::calc::CalcNode::Leaf(t)))),
        Token::Number(val) if *val == 0.0 => Some(PropertyValue::Px(0.0)),
        Token::Number(val) => Some(PropertyValue::Number(*val)),
        Token::Hash(hex) => {
            let formatted = format!("#{hex}");
            Rgba::from_hex(&formatted).ok().map(PropertyValue::Color)
        }
        Token::Ident(s) => {
            if s.eq_ignore_ascii_case("auto") {
                Some(PropertyValue::Auto)
            } else if s.eq_ignore_ascii_case("currentcolor") || s.eq_ignore_ascii_case("currentColor") {
                Some(PropertyValue::Keyword("currentcolor".to_string()))
            } else if let Some(color) = parse_named_color(s) {
                Some(PropertyValue::Color(color))
            } else {
                Some(PropertyValue::Keyword(s.clone()))
            }
        }
        Token::String(s) => Some(PropertyValue::Keyword(s.clone())),
        _ => None,
    }
}

fn is_valid_length_or_auto(val: &PropertyValue) -> bool {
    match val {
        PropertyValue::Px(_)
        | PropertyValue::Percent(_)
        | PropertyValue::Em(_)
        | PropertyValue::Lh(_)
        | PropertyValue::FontRel(..)
        | PropertyValue::Rem(_)
        | PropertyValue::Pt(_)
        | PropertyValue::Vw(_)
        | PropertyValue::Vh(_)
        | PropertyValue::Calc(_)
        | PropertyValue::Auto => true,
        PropertyValue::Keyword(k) => {
            let low = k.trim().to_ascii_lowercase();
            matches!(
                low.as_str(),
                "fit-content" | "max-content" | "min-content" | "inherit" | "initial" | "unset" | "revert"
            ) || low.starts_with("var(")
                || low.starts_with("calc(")
                || low.starts_with("min(")
                || low.starts_with("max(")
                || low.starts_with("clamp(")
        }
        _ => false,
    }
}

fn is_length_property(prop: &str) -> bool {
    matches!(
        prop,
        "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "width"
            | "height"
            | "min-width"
            | "max-width"
            | "min-height"
            | "max-height"
            | "border-width"
            | "border-top-width"
            | "border-right-width"
            | "border-bottom-width"
            | "border-left-width"
            | "border-radius"
            | "outline-width"
            | "outline-offset"
            | "text-indent"
            | "font-size"
            | "gap"
            | "row-gap"
            | "column-gap"
            | "top"
            | "right"
            | "bottom"
            | "left"
    )
}

/// Parses a math function into the simplest value that represents it: a plain length
/// or number when only one unit remains, otherwise a symbolic [`PropertyValue::Calc`].
fn math_function_value(fn_name: &str, tokens: &[Token]) -> Option<PropertyValue> {
    use crate::calc::{CalcNode, CalcTerms};
    let node = crate::calc::parse_math_function(fn_name, tokens)?;
    if let CalcNode::Leaf(t) = &node {
        let only = |v: f32, rest: [f32; 6]| v != 0.0 && rest.iter().all(|r| *r == 0.0);
        let CalcTerms { px, em, rem, pct, vw, vh, number, .. } = *t;
        let other_units = t.vmin != 0.0 || t.vmax != 0.0 || t.has_container_units();
        let value = if other_units {
            PropertyValue::Calc(Box::new(node))
        } else if only(number, [px, em, rem, pct, vw, vh]) {
            PropertyValue::Number(number)
        } else if only(em, [px, number, rem, pct, vw, vh]) {
            PropertyValue::Em(em)
        } else if only(rem, [px, em, number, pct, vw, vh]) {
            PropertyValue::Rem(rem)
        } else if only(pct, [px, em, rem, number, vw, vh]) {
            PropertyValue::Percent(pct)
        } else if only(vw, [px, em, rem, pct, number, vh]) {
            PropertyValue::Vw(vw)
        } else if only(vh, [px, em, rem, pct, vw, number]) {
            PropertyValue::Vh(vh)
        } else if em == 0.0 && rem == 0.0 && pct == 0.0 && vw == 0.0 && vh == 0.0 {
            PropertyValue::Px(px + number)
        } else {
            PropertyValue::Calc(Box::new(node))
        };
        return Some(value);
    }
    if node.is_number() || node.is_absolute() {
        let cx = crate::calc::CalcContext::new(16.0, 16.0, 0.0, 0.0, 0.0);
        let v = node.eval(&cx);
        return Some(if node.is_number() { PropertyValue::Number(v) } else { PropertyValue::Px(v) });
    }
    Some(PropertyValue::Calc(Box::new(node)))
}

fn extract_layer_names(header: &[Token]) -> Vec<String> {
    let mut names = Vec::new();
    let mut cur = String::new();
    for tok in header {
        match tok {
            Token::Ident(s) => cur.push_str(s),
            Token::Dot => {
                if !cur.is_empty() {
                    cur.push('.');
                }
            }
            Token::Comma => {
                let trimmed = cur.trim_matches('.').to_string();
                if !trimmed.is_empty() {
                    names.push(trimmed);
                }
                cur.clear();
            }
            _ => {}
        }
    }
    let trimmed = cur.trim_matches('.').to_string();
    if !trimmed.is_empty() {
        names.push(trimmed);
    }
    names
}

fn parse_relative_selector_list(tokens: Vec<(Token, bool)>) -> Vec<RelativeSelector> {
    // Split on top-level commas
    let mut groups: Vec<Vec<(Token, bool)>> = Vec::new();
    let mut current: Vec<(Token, bool)> = Vec::new();
    let mut depth = 0usize;
    for item in tokens {
        match &item.0 {
            Token::OpenParen | Token::Function(_) | Token::OpenBracket => {
                depth += 1;
                current.push(item);
            }
            Token::CloseParen | Token::CloseBracket => {
                depth = depth.saturating_sub(1);
                current.push(item);
            }
            Token::Comma if depth == 0 => {
                if !current.is_empty() {
                    groups.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(item),
        }
    }
    if !current.is_empty() {
        groups.push(current);
    }

    let mut out = Vec::new();
    for mut grp in groups {
        let combinator = match grp.first().map(|(t, _)| t) {
            Some(Token::Greater) => {
                grp.remove(0);
                Combinator::Child
            }
            Some(Token::Plus) => {
                grp.remove(0);
                Combinator::NextSibling
            }
            Some(Token::Tilde) => {
                grp.remove(0);
                Combinator::SubsequentSibling
            }
            _ => Combinator::Descendant,
        };
        if let Some(first) = grp.first_mut() {
            first.1 = false; // strip leading whitespace after combinator
        }
        let mut sub = CssParser::new(grp);
        for sel in sub.parse_selectors() {
            out.push(RelativeSelector {
                combinator,
                selector: sel,
            });
        }
    }
    out
}

fn selector_to_ltr(sel: &Selector) -> (Vec<Vec<SimpleSelector>>, Vec<Combinator>) {
    let mut segs: Vec<Vec<SimpleSelector>> = Vec::with_capacity(sel.ancestors.len() + 1);
    let mut combs: Vec<Combinator> = Vec::with_capacity(sel.ancestors.len());
    for anc in sel.ancestors.iter().rev() {
        segs.push(anc.simple_selectors.clone());
        combs.push(anc.combinator);
    }
    segs.push(sel.simple_selectors.clone());
    (segs, combs)
}

fn ltr_to_selector(mut segs: Vec<Vec<SimpleSelector>>, mut combs: Vec<Combinator>) -> Option<Selector> {
    let subject = segs.pop()?;
    let mut ancestors = Vec::with_capacity(segs.len());
    while let Some(seg) = segs.pop() {
        let comb = combs.pop().unwrap_or(Combinator::Descendant);
        ancestors.push(SelectorSegment {
            combinator: comb,
            simple_selectors: seg,
        });
    }
    Some(Selector::with_ancestors(subject, ancestors))
}

fn selector_contains_nesting(sel: &Selector) -> bool {
    sel.simple_selectors
        .iter()
        .any(|s| matches!(s, SimpleSelector::Nesting))
        || sel.ancestors.iter().any(|a| {
            a.simple_selectors
                .iter()
                .any(|s| matches!(s, SimpleSelector::Nesting))
        })
}

fn desugar_nested_selectors(parents: &[Selector], children: &[Selector]) -> Vec<Selector> {
    const MAX_COMBINED: usize = 64;
    let mut out = Vec::new();
    for parent in parents {
        let (p_segs, p_combs) = selector_to_ltr(parent);
        for child in children {
            if out.len() >= MAX_COMBINED {
                return out;
            }
            let (c_segs, c_combs) = selector_to_ltr(child);
            if !selector_contains_nesting(child) {
                // Implicit descendant nesting: `<parent> <child>`
                let mut segs = p_segs.clone();
                let mut combs = p_combs.clone();
                combs.push(Combinator::Descendant);
                segs.extend(c_segs);
                combs.extend(c_combs);
                if let Some(s) = ltr_to_selector(segs, combs) {
                    out.push(s);
                }
            } else {
                // Explicit `&` substitution
                let mut segs: Vec<Vec<SimpleSelector>> = Vec::new();
                let mut combs: Vec<Combinator> = Vec::new();
                for (idx, c_seg) in c_segs.into_iter().enumerate() {
                    if idx > 0 {
                        combs.push(c_combs[idx - 1]);
                    }
                    if c_seg.iter().any(|s| matches!(s, SimpleSelector::Nesting)) {
                        // Splice parent's ancestor chain before this segment and merge parent's subject into this compound
                        let p_len = p_segs.len();
                        if p_len > 1 {
                            for pi in 0..(p_len - 1) {
                                segs.push(p_segs[pi].clone());
                                combs.push(p_combs[pi]);
                            }
                        }
                        let mut merged = p_segs[p_len - 1].clone();
                        for s in c_seg {
                            if !matches!(s, SimpleSelector::Nesting) {
                                merged.push(s);
                            }
                        }
                        segs.push(merged);
                    } else {
                        segs.push(c_seg);
                    }
                }
                if let Some(s) = ltr_to_selector(segs, combs) {
                    out.push(s);
                }
            }
        }
    }
    out
}

/// `@supports`: the engine accepts almost every property it parses, so a plain condition
/// matches; a condition that starts with `not` is taken as "the fallback branch" and
/// skipped, which is what Chrome does for the features pages usually test for.
impl CssParser {
    /// Evaluates the `@supports` rule whose at-keyword is token `kw_index`, from its
    /// source text when the tokenizer kept it (CSS Conditional 3 §6).
    fn supports_matches(&self, kw_index: usize, tokens: &[Token]) -> bool {
        if let Ok(i) = self.supports_preludes.binary_search_by_key(&kw_index, |(k, _)| *k) {
            let cvs = crate::cssom::syntax::parse_components(&self.supports_preludes[i].1);
            return crate::cssom::supports::evaluate(&cvs) == Some(true);
        }
        // A sub-parser over a token slice has no source text: keep the rule unless it
        // is a negation.
        !matches!(tokens.first(), Some(Token::Ident(s)) if s.eq_ignore_ascii_case("not"))
    }
}

/// The text of an `@container` prelude, for [`parse_container_query`]. Comparison
/// operators are written without inner spaces (`>=`) and every other pair of tokens is
/// separated by one space, so `card (width >= 30em)` reads back as written.
fn container_prelude_text(tokens: &[Token]) -> String {
    let mut out = String::new();
    let mut prev: Option<&Token> = None;
    for tok in tokens {
        let glue = matches!(
            (prev, tok),
            (None, _)
                | (Some(Token::OpenParen | Token::Function(_)), _)
                | (_, Token::CloseParen)
                | (Some(Token::Less | Token::Greater), Token::Equals)
        );
        if !glue {
            out.push(' ');
        }
        match tok {
            Token::Ident(s) => out.push_str(s),
            Token::Number(n) => out.push_str(&format!("{n}")),
            Token::Dimension(n, u) => {
                let unit = u.as_css();
                out.push_str(&format!("{n}{unit}"));
            }
            Token::Function(f) => {
                out.push_str(f);
                out.push('(');
            }
            Token::String(s) => {
                out.push('"');
                out.push_str(s);
                out.push('"');
            }
            Token::OpenParen => out.push('('),
            Token::CloseParen => out.push(')'),
            Token::Colon => out.push(':'),
            Token::Comma => out.push(','),
            Token::Slash => out.push('/'),
            Token::Less => out.push('<'),
            Token::Greater => out.push('>'),
            Token::Equals => out.push('='),
            Token::Plus => out.push('+'),
            Token::Star => out.push('*'),
            Token::Dot => out.push('.'),
            Token::Hash(h) => {
                out.push('#');
                out.push_str(h);
            }
            _ => {}
        }
        prev = Some(tok);
    }
    out
}

/// Whether a media query list (the text after `@media`, or an `@import` / `<link media>`
/// value) matches the default mobile viewport and the user's colour scheme.
pub fn media_text_matches(text: &str) -> bool {
    let mut tokens = CssTokenizer::new(text).tokenize_all();
    tokens.retain(|t| !matches!(t, Token::Eof));
    media_query_matches(&tokens, DEFAULT_MEDIA_VIEWPORT_WIDTH, DEFAULT_MEDIA_VIEWPORT_HEIGHT)
}

/// Media Queries 4: a comma-separated list matches when any query does.
fn media_query_matches(tokens: &[Token], vp_w: f32, vp_h: f32) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut branches: Vec<&[Token]> = Vec::new();
    for (idx, tok) in tokens.iter().enumerate() {
        match tok {
            Token::OpenParen | Token::Function(_) => depth += 1,
            Token::CloseParen => depth = depth.saturating_sub(1),
            Token::Comma if depth == 0 => {
                branches.push(&tokens[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    branches.push(&tokens[start..]);
    branches
        .into_iter()
        .any(|b| media_query_single_matches(b, vp_w, vp_h))
}

fn is_ident(tok: Option<&Token>, word: &str) -> bool {
    matches!(tok, Some(Token::Ident(s)) if s.eq_ignore_ascii_case(word))
}

/// `[not|only] <media-type> [and <condition>]` or `<condition>`.
fn media_query_single_matches(tokens: &[Token], vp_w: f32, vp_h: f32) -> bool {
    let mut i = 0;
    let mut negated = false;
    // `not` before a media type negates the whole query; before `(` it is a condition.
    if is_ident(tokens.first(), "not") && matches!(tokens.get(1), Some(Token::Ident(_))) {
        negated = true;
        i = 1;
    } else if is_ident(tokens.first(), "only") {
        i = 1;
    }
    let mut result = true;
    if let Some(Token::Ident(kind)) = tokens.get(i)
        && !kind.eq_ignore_ascii_case("not")
    {
        result = matches!(kind.to_ascii_lowercase().as_str(), "all" | "screen");
        i += 1;
        if is_ident(tokens.get(i), "and") {
            i += 1;
        } else if i < tokens.len() {
            // Unexpected tokens after the type: fall back to the lenient flat check.
            return eval_media_conditions(tokens, vp_w, vp_h) != negated;
        }
    }
    if result && i < tokens.len() {
        result = match media_condition(&tokens[i..], vp_w, vp_h) {
            Some(v) => v,
            None => eval_media_conditions(&tokens[i..], vp_w, vp_h),
        };
    }
    result != negated
}

/// `<term> [(and|or) <term>]*`; `None` when the tokens are not a well-formed condition.
fn media_condition(tokens: &[Token], vp_w: f32, vp_h: f32) -> Option<bool> {
    let (mut acc, mut i) = media_term(tokens, 0, vp_w, vp_h)?;
    while i < tokens.len() {
        let op_and = if is_ident(tokens.get(i), "and") {
            true
        } else if is_ident(tokens.get(i), "or") {
            false
        } else {
            return None;
        };
        let (v, next) = media_term(tokens, i + 1, vp_w, vp_h)?;
        acc = if op_and { acc && v } else { acc || v };
        i = next;
    }
    Some(acc)
}

/// `not <term>` or `( <condition> )` or `( <feature> )`; returns the value and the next index.
fn media_term(tokens: &[Token], i: usize, vp_w: f32, vp_h: f32) -> Option<(bool, usize)> {
    if is_ident(tokens.get(i), "not") {
        let (v, next) = media_term(tokens, i + 1, vp_w, vp_h)?;
        return Some((!v, next));
    }
    if tokens.get(i) != Some(&Token::OpenParen) {
        return None;
    }
    let mut depth = 0usize;
    let mut close = None;
    for (j, tok) in tokens.iter().enumerate().skip(i) {
        match tok {
            Token::OpenParen | Token::Function(_) => depth += 1,
            Token::CloseParen => {
                depth -= 1;
                if depth == 0 {
                    close = Some(j);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close?;
    let inner = &tokens[i + 1..close];
    let nested = matches!(inner.first(), Some(Token::OpenParen)) || is_ident(inner.first(), "not");
    let value = if nested { media_condition(inner, vp_w, vp_h)? } else { media_feature(inner, vp_w, vp_h) };
    Some((value, close + 1))
}

/// One `(name: value)` feature, or a bare `(name)` boolean feature.
fn media_feature(inner: &[Token], vp_w: f32, vp_h: f32) -> bool {
    // Features only old IE / Edge (`-ms-high-contrast`) or Firefox (`-moz-*`) knew are
    // unknown here, as in Chrome, so they never match (Media Queries 4 §3.2). Matching
    // them applied the high-contrast rules on YouTube: a grey ring on every icon button.
    if let Some(Token::Ident(name)) = inner.first() {
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("-ms-") || lower.starts_with("-moz-") {
            return false;
        }
    }
    if let (Some(Token::Ident(name)), Some(Token::Colon), Some(Token::Ident(v))) = (inner.first(), inner.get(1), inner.get(2)) {
        let v = v.to_ascii_lowercase();
        match name.to_ascii_lowercase().as_str() {
            // The user asked for no extra contrast, forced colours or reduced motion.
            "prefers-contrast" => return v == "no-preference",
            "forced-colors" => return v == "none",
            "prefers-reduced-motion" | "prefers-reduced-transparency" => return v == "no-preference",
            "prefers-reduced-data" => return v == "no-preference",
            _ => {}
        }
    }
    if let [Token::Ident(name)] = inner {
        match name.to_ascii_lowercase().as_str() {
            "prefers-contrast" | "forced-colors" | "prefers-reduced-motion" | "prefers-reduced-data" | "inverted-colors" => return false,
            "color" | "prefers-color-scheme" => return true,
            _ => {}
        }
    }
    eval_media_conditions(inner, vp_w, vp_h)
}

fn eval_media_conditions(tokens: &[Token], vp_w: f32, vp_h: f32) -> bool {
    let mut i = 0;
    while i < tokens.len() {
        // Level 4 range syntax with leading dimension: e.g. (768px <= width), (480px >= height)
        if let Some(lhs_px) = media_length_px(tokens.get(i)) {
            let op_is_lt = tokens.get(i + 1) == Some(&Token::Less);
            let op_is_gt = tokens.get(i + 1) == Some(&Token::Greater);
            if op_is_lt || op_is_gt {
                let has_eq = tokens.get(i + 2) == Some(&Token::Equals);
                let name_idx = if has_eq { i + 3 } else { i + 2 };
                if let Some(Token::Ident(n)) = tokens.get(name_idx) {
                    let dim_val = if n.eq_ignore_ascii_case("width") {
                        Some(vp_w)
                    } else if n.eq_ignore_ascii_case("height") {
                        Some(vp_h)
                    } else {
                        None
                    };
                    if let Some(vp) = dim_val {
                        let ok = match (op_is_lt, has_eq) {
                            (true, true) => lhs_px <= vp,
                            (true, false) => lhs_px < vp,
                            (false, true) => lhs_px >= vp,
                            (false, false) => lhs_px > vp,
                        };
                        if !ok {
                            return false;
                        }
                        i = name_idx + 1;
                        continue;
                    }
                }
            }
        }

        if let Token::Ident(name) = &tokens[i] {
            let lower = name.to_ascii_lowercase();
            if lower == "print" || lower == "speech" {
                return false;
            }
            if lower == "prefers-color-scheme"
                && tokens.get(i + 1) == Some(&Token::Colon)
                && let Some(Token::Ident(v)) = tokens.get(i + 2)
            {
                let dark = crate::prefers_dark();
                if (v.eq_ignore_ascii_case("dark") && !dark) || (v.eq_ignore_ascii_case("light") && dark) {
                    return false;
                }
            }
            if lower == "orientation"
                && tokens.get(i + 1) == Some(&Token::Colon)
                && let Some(Token::Ident(v)) = tokens.get(i + 2)
            {
                if v.eq_ignore_ascii_case("portrait") && vp_h < vp_w {
                    return false;
                }
                if v.eq_ignore_ascii_case("landscape") && vp_w <= vp_h {
                    return false;
                }
            }
            if lower == "min-width"
                && tokens.get(i + 1) == Some(&Token::Colon)
                && let Some(px) = media_length_px(tokens.get(i + 2))
                && vp_w < px
            {
                return false;
            }
            if lower == "max-width"
                && tokens.get(i + 1) == Some(&Token::Colon)
                && let Some(px) = media_length_px(tokens.get(i + 2))
                && vp_w > px
            {
                return false;
            }
            if lower == "min-height"
                && tokens.get(i + 1) == Some(&Token::Colon)
                && let Some(px) = media_length_px(tokens.get(i + 2))
                && vp_h < px
            {
                return false;
            }
            if lower == "max-height"
                && tokens.get(i + 1) == Some(&Token::Colon)
                && let Some(px) = media_length_px(tokens.get(i + 2))
                && vp_h > px
            {
                return false;
            }
            // Level 4 range syntax: (width >= 48rem), (height <= 600px)
            if lower == "width" || lower == "height" {
                let vp = if lower == "width" { vp_w } else { vp_h };
                let op_is_gt = tokens.get(i + 1) == Some(&Token::Greater);
                let op_is_lt = tokens.get(i + 1) == Some(&Token::Less);
                if op_is_gt || op_is_lt {
                    let has_eq = tokens.get(i + 2) == Some(&Token::Equals);
                    let val_idx = if has_eq { i + 3 } else { i + 2 };
                    if let Some(rhs_px) = media_length_px(tokens.get(val_idx)) {
                        let ok = match (op_is_gt, has_eq) {
                            (true, true) => vp >= rhs_px,
                            (true, false) => vp > rhs_px,
                            (false, true) => vp <= rhs_px,
                            (false, false) => vp < rhs_px,
                        };
                        if !ok {
                            return false;
                        }
                        i = val_idx + 1;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    true
}

fn media_length_px(tok: Option<&Token>) -> Option<f32> {
    match tok? {
        Token::Dimension(v, DimensionUnit::Px) => Some(*v),
        Token::Dimension(v, DimensionUnit::Em | DimensionUnit::Rem) => Some(*v * 16.0),
        _ => None,
    }
}

/// Full CSS Color Level 4 named-colour table (`&str` -> RGB).
const NAMED_COLORS: &[(&str, [u8; 3])] = &[
    ("aliceblue", [240, 248, 255]),
    ("antiquewhite", [250, 235, 215]),
    ("aqua", [0, 255, 255]),
    ("aquamarine", [127, 255, 212]),
    ("azure", [240, 255, 255]),
    ("beige", [245, 245, 220]),
    ("bisque", [255, 228, 196]),
    ("black", [0, 0, 0]),
    ("blanchedalmond", [255, 235, 205]),
    ("blue", [0, 0, 255]),
    ("blueviolet", [138, 43, 226]),
    ("brown", [165, 42, 42]),
    ("burlywood", [222, 184, 135]),
    ("cadetblue", [95, 158, 160]),
    ("chartreuse", [127, 255, 0]),
    ("chocolate", [210, 105, 30]),
    ("coral", [255, 127, 80]),
    ("cornflowerblue", [100, 149, 237]),
    ("cornsilk", [255, 248, 220]),
    ("crimson", [220, 20, 60]),
    ("cyan", [0, 255, 255]),
    ("darkblue", [0, 0, 139]),
    ("darkcyan", [0, 139, 139]),
    ("darkgoldenrod", [184, 134, 11]),
    ("darkgray", [169, 169, 169]),
    ("darkgreen", [0, 100, 0]),
    ("darkgrey", [169, 169, 169]),
    ("darkkhaki", [189, 183, 107]),
    ("darkmagenta", [139, 0, 139]),
    ("darkolivegreen", [85, 107, 47]),
    ("darkorange", [255, 140, 0]),
    ("darkorchid", [153, 50, 204]),
    ("darkred", [139, 0, 0]),
    ("darksalmon", [233, 150, 122]),
    ("darkseagreen", [143, 188, 143]),
    ("darkslateblue", [72, 61, 139]),
    ("darkslategray", [47, 79, 79]),
    ("darkslategrey", [47, 79, 79]),
    ("darkturquoise", [0, 206, 209]),
    ("darkviolet", [148, 0, 211]),
    ("deeppink", [255, 20, 147]),
    ("deepskyblue", [0, 191, 255]),
    ("dimgray", [105, 105, 105]),
    ("dimgrey", [105, 105, 105]),
    ("dodgerblue", [30, 144, 255]),
    ("firebrick", [178, 34, 34]),
    ("floralwhite", [255, 250, 240]),
    ("forestgreen", [34, 139, 34]),
    ("fuchsia", [255, 0, 255]),
    ("gainsboro", [220, 220, 220]),
    ("ghostwhite", [248, 248, 255]),
    ("gold", [255, 215, 0]),
    ("goldenrod", [218, 165, 32]),
    ("gray", [128, 128, 128]),
    ("green", [0, 128, 0]),
    ("greenyellow", [173, 255, 47]),
    ("grey", [128, 128, 128]),
    ("honeydew", [240, 255, 240]),
    ("hotpink", [255, 105, 180]),
    ("indianred", [205, 92, 92]),
    ("indigo", [75, 0, 130]),
    ("ivory", [255, 255, 240]),
    ("khaki", [240, 230, 140]),
    ("lavender", [230, 230, 250]),
    ("lavenderblush", [255, 240, 245]),
    ("lawngreen", [124, 252, 0]),
    ("lemonchiffon", [255, 250, 205]),
    ("lightblue", [173, 216, 230]),
    ("lightcoral", [240, 128, 128]),
    ("lightcyan", [224, 255, 255]),
    ("lightgoldenrodyellow", [250, 250, 210]),
    ("lightgray", [211, 211, 211]),
    ("lightgreen", [144, 238, 144]),
    ("lightgrey", [211, 211, 211]),
    ("lightpink", [255, 182, 193]),
    ("lightsalmon", [255, 160, 122]),
    ("lightseagreen", [32, 178, 170]),
    ("lightskyblue", [135, 206, 250]),
    ("lightslategray", [119, 136, 153]),
    ("lightslategrey", [119, 136, 153]),
    ("lightsteelblue", [176, 196, 222]),
    ("lightyellow", [255, 255, 224]),
    ("lime", [0, 255, 0]),
    ("limegreen", [50, 205, 50]),
    ("linen", [250, 240, 230]),
    ("magenta", [255, 0, 255]),
    ("maroon", [128, 0, 0]),
    ("mediumaquamarine", [102, 205, 170]),
    ("mediumblue", [0, 0, 205]),
    ("mediumorchid", [186, 85, 211]),
    ("mediumpurple", [147, 112, 219]),
    ("mediumseagreen", [60, 179, 113]),
    ("mediumslateblue", [123, 104, 238]),
    ("mediumspringgreen", [0, 250, 154]),
    ("mediumturquoise", [72, 209, 204]),
    ("mediumvioletred", [199, 21, 133]),
    ("midnightblue", [25, 25, 112]),
    ("mintcream", [245, 255, 250]),
    ("mistyrose", [255, 228, 225]),
    ("moccasin", [255, 228, 181]),
    ("navajowhite", [255, 222, 173]),
    ("navy", [0, 0, 128]),
    ("oldlace", [253, 245, 230]),
    ("olive", [128, 128, 0]),
    ("olivedrab", [107, 142, 35]),
    ("orange", [255, 165, 0]),
    ("orangered", [255, 69, 0]),
    ("orchid", [218, 112, 214]),
    ("palegoldenrod", [238, 232, 170]),
    ("palegreen", [152, 251, 152]),
    ("paleturquoise", [175, 238, 238]),
    ("palevioletred", [219, 112, 147]),
    ("papayawhip", [255, 239, 213]),
    ("peachpuff", [255, 218, 185]),
    ("peru", [205, 133, 63]),
    ("pink", [255, 192, 203]),
    ("plum", [221, 160, 221]),
    ("powderblue", [176, 224, 230]),
    ("purple", [128, 0, 128]),
    ("rebeccapurple", [102, 51, 153]),
    ("red", [255, 0, 0]),
    ("rosybrown", [188, 143, 143]),
    ("royalblue", [65, 105, 225]),
    ("saddlebrown", [139, 69, 19]),
    ("salmon", [250, 128, 114]),
    ("sandybrown", [244, 164, 96]),
    ("seagreen", [46, 139, 87]),
    ("seashell", [255, 245, 238]),
    ("sienna", [160, 82, 45]),
    ("silver", [192, 192, 192]),
    ("skyblue", [135, 206, 235]),
    ("slateblue", [106, 90, 205]),
    ("slategray", [112, 128, 144]),
    ("slategrey", [112, 128, 144]),
    ("snow", [255, 250, 250]),
    ("springgreen", [0, 255, 127]),
    ("steelblue", [70, 130, 180]),
    ("tan", [210, 180, 140]),
    ("teal", [0, 128, 128]),
    ("thistle", [216, 191, 216]),
    ("tomato", [255, 99, 71]),
    ("turquoise", [64, 224, 208]),
    ("violet", [238, 130, 238]),
    ("wheat", [245, 222, 179]),
    ("white", [255, 255, 255]),
    ("whitesmoke", [245, 245, 245]),
    ("yellow", [255, 255, 0]),
    ("yellowgreen", [154, 205, 50]),
];

/// CSS Color 4 §6.2 system colour `Highlight`: the background of selected text. The
/// document selection is painted with it, so `background: Highlight` matches a selection.
pub const SYSTEM_HIGHLIGHT: Rgba = Rgba { r: 181, g: 213, b: 255, a: 255 };
/// System colour `HighlightText`: the text of a selection.
pub const SYSTEM_HIGHLIGHT_TEXT: Rgba = Rgba { r: 0, g: 0, b: 0, a: 255 };

/// System colours that do not depend on the colour scheme (CSS Color 4 §6.2). `Canvas`,
/// `CanvasText` and their kin depend on `color-scheme` and are resolved while computing.
fn system_color(lower: &str) -> Option<Rgba> {
    Some(match lower {
        "highlight" | "selecteditem" => SYSTEM_HIGHLIGHT,
        "highlighttext" | "selecteditemtext" => SYSTEM_HIGHLIGHT_TEXT,
        "mark" => Rgba::new(255, 255, 0, 255),
        "marktext" => Rgba::new(0, 0, 0, 255),
        "graytext" => Rgba::new(128, 128, 128, 255),
        "accentcolor" => Rgba::new(0, 117, 255, 255),
        "accentcolortext" => Rgba::new(255, 255, 255, 255),
        _ => return None,
    })
}

/// System colours whose value follows `color-scheme` (CSS Color 4 §6.2): they stay
/// keywords in a declaration and the style system resolves them per element.
pub fn is_scheme_system_color(name: &str) -> bool {
    ["canvas", "canvastext", "field", "fieldtext", "buttonface", "buttontext", "buttonborder", "linktext", "visitedtext", "activetext"]
        .iter()
        .any(|c| name.eq_ignore_ascii_case(c))
}

fn parse_named_color(name: &str) -> Option<Rgba> {
    let lower = name.to_ascii_lowercase();
    if lower == "transparent" {
        return Some(Rgba::new(0, 0, 0, 0));
    }
    if let Some(c) = system_color(&lower) {
        return Some(c);
    }
    NAMED_COLORS
        .iter()
        .find(|(n, _)| *n == lower)
        .map(|(_, [r, g, b])| Rgba::new(*r, *g, *b, 255))
}

fn srgb_encode(v: f64) -> f64 {
    if v <= 0.003_130_8 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

fn linear_rgb_to_rgba(r: f64, g: f64, b: f64, a: f32) -> Rgba {
    let ch = |v: f64| (srgb_encode(v.clamp(0.0, 1.0)) * 255.0).round().clamp(0.0, 255.0) as u8;
    Rgba::new(
        ch(r),
        ch(g),
        ch(b),
        (a * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

fn hsl_to_rgba(h: f32, s: f32, l: f32, a: f32) -> Rgba {
    let h = (h.rem_euclid(360.0)) / 360.0;
    let s = s.clamp(0.0, 1.0) as f64;
    let l = l.clamp(0.0, 1.0) as f64;
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let hue = |mut t: f64| -> f64 {
        t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 1.0 / 2.0 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    linear_rgb_to_rgba(
        srgb_decode(hue(h as f64 + 1.0 / 3.0)),
        srgb_decode(hue(h as f64)),
        srgb_decode(hue(h as f64 - 1.0 / 3.0)),
        a,
    )
}

fn srgb_decode(v: f64) -> f64 {
    if v <= 0.040_45 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn hue_to_rgb_components(h: f32, c: f32, x: f32) -> (f32, f32, f32) {
    let h = (h.rem_euclid(360.0)) / 60.0;
    if h < 1.0 {
        (c, x, 0.0)
    } else if h < 2.0 {
        (x, c, 0.0)
    } else if h < 3.0 {
        (0.0, c, x)
    } else if h < 4.0 {
        (0.0, x, c)
    } else if h < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    }
}

fn hwb_to_rgba(h: f32, w: f32, b: f32, a: f32) -> Rgba {
    let mut w = w.clamp(0.0, 1.0);
    let mut bl = b.clamp(0.0, 1.0);
    if w + bl >= 1.0 {
        let gray = w / (w + bl);
        return linear_rgb_to_rgba(
            srgb_decode(gray as f64),
            srgb_decode(gray as f64),
            srgb_decode(gray as f64),
            a,
        );
    }
    if w + bl > 0.0 {
        let sum = w + bl;
        w /= sum;
        bl /= sum;
    }
    let c = 1.0 - w - bl;
    let x = c * (1.0 - ((h.rem_euclid(360.0) / 60.0) % 2.0 - 1.0).abs());
    let (r, g, b2) = hue_to_rgb_components(h, c, x);
    linear_rgb_to_rgba(
        srgb_decode((r + w) as f64),
        srgb_decode((g + w) as f64),
        srgb_decode((b2 + w) as f64),
        a,
    )
}

fn oklab_to_rgba(l: f32, a_: f32, b_: f32, alpha: f32) -> Rgba {
    let l = l as f64;
    let a = a_ as f64;
    let b = b_ as f64;
    let l_ = l + 0.396_337_777_4 * a + 0.215_803_757_3 * b;
    let m_ = l - 0.105_561_345_8 * a - 0.063_854_172_8 * b;
    let s_ = l - 0.089_484_177_5 * a - 1.291_485_548 * b;
    let l3 = l_ * l_ * l_;
    let m3 = m_ * m_ * m_;
    let s3 = s_ * s_ * s_;
    linear_rgb_to_rgba(
        4.076_741_662_1 * l3 - 3.307_711_591_3 * m3 + 0.230_969_929_2 * s3,
        -1.268_438_004_6 * l3 + 2.609_757_401_1 * m3 - 0.341_319_396_5 * s3,
        -0.004_196_086_3 * l3 - 0.703_418_614_7 * m3 + 1.707_614_701 * s3,
        alpha,
    )
}

fn lab_to_rgba(l: f32, a_: f32, b_: f32, alpha: f32) -> Rgba {
    let fy = (l as f64 + 16.0) / 116.0;
    let fx = fy + a_ as f64 / 500.0;
    let fz = fy - b_ as f64 / 200.0;
    let finv = |t: f64| {
        if t > 6.0 / 29.0 {
            t * t * t
        } else {
            3.0 * (6.0 / 29.0) * (6.0 / 29.0) * (t - 4.0 / 29.0)
        }
    };
    // D50 white point, then D50 -> D65 adaptation matrix.
    let x50 = 0.964_22 * finv(fx);
    let y50 = 1.0 * finv(fy);
    let z50 = 0.825_21 * finv(fz);
    let x = 0.955_473_9 * x50 - 0.023_098_5 * y50 + 0.063_259 * z50;
    let y = -0.028_369_4 * x50 + 1.009_941_9 * y50 + 0.021_041 * z50;
    let z = 0.012_314_1 * x50 - 0.020_507_7 * y50 + 1.330_365_1 * z50;
    linear_rgb_to_rgba(
        3.240_454_2 * x - 1.537_138_5 * y - 0.498_531_4 * z,
        -0.969_266 * x + 1.876_010_8 * y + 0.041_556 * z,
        0.055_643_4 * x - 0.204_025_9 * y + 1.057_225_2 * z,
        alpha,
    )
}

fn numeric_component(tok: &Token) -> Option<f32> {
    match tok {
        Token::Number(v) => Some(*v),
        Token::Dimension(v, DimensionUnit::Percent) => Some(*v / 100.0),
        Token::Ident(s) if s.eq_ignore_ascii_case("none") => Some(0.0),
        _ => None,
    }
}

fn raw_component(tok: &Token) -> Option<f32> {
    match tok {
        Token::Number(v) => Some(*v),
        Token::Dimension(v, _) => Some(*v),
        // CSS Color 4: a missing component (`none`) is zero when the colour is used.
        Token::Ident(s) if s.eq_ignore_ascii_case("none") => Some(0.0),
        _ => None,
    }
}

/// Parses CSS Color 5 `color-mix(in <space>, <color> [<pct>]?, <color> [<pct>]?)`.
/// Mixes premultiplied colours in sRGB, linear sRGB, or Oklab (also used for `oklch`,
/// `lab` and `lch`, whose results are close enough at screen precision). Returns `None`
/// while an argument is still unresolved (`var()`, `currentcolor`), so the value is kept
/// as text and parsed again after variable substitution.
fn parse_color_mix(inner: &[Token]) -> Option<Rgba> {
    let mut parts: Vec<Vec<Token>> = vec![Vec::new()];
    let mut depth = 0usize;
    for tok in inner {
        match tok {
            Token::Comma if depth == 0 => parts.push(Vec::new()),
            Token::Function(_) | Token::OpenParen => {
                depth += 1;
                parts.last_mut()?.push(tok.clone());
            }
            Token::CloseParen => {
                depth = depth.saturating_sub(1);
                parts.last_mut()?.push(tok.clone());
            }
            other => parts.last_mut()?.push(other.clone()),
        }
    }
    if parts.len() != 3 {
        return None;
    }
    // `in <space> [<hue-method> hue]?`, with every CSS Color 4 space and hue method.
    let words: Vec<String> = parts[0]
        .iter()
        .filter_map(|t| match t {
            Token::Ident(s) => Some(s.to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    if words.first().map(String::as_str) != Some("in") {
        return None;
    }
    let word_refs: Vec<&str> = words[1..].iter().map(String::as_str).collect();
    let interp = nirvana_core::colorspace::ColorInterp::parse(&word_refs)?;
    let side = |toks: &[Token]| -> Option<(Rgba, Option<f32>)> {
        let mut pct = None;
        let mut rest = Vec::new();
        let mut d = 0usize;
        for t in toks {
            match t {
                Token::Dimension(v, DimensionUnit::Percent) if d == 0 => pct = Some(*v),
                Token::Function(_) | Token::OpenParen => {
                    d += 1;
                    rest.push(t.clone());
                }
                Token::CloseParen => {
                    d = d.saturating_sub(1);
                    rest.push(t.clone());
                }
                other => rest.push(other.clone()),
            }
        }
        match parse_value_list(&rest).into_iter().next()? {
            PropertyValue::Color(c) => Some((c, pct)),
            _ => None,
        }
    };
    let (c1, p1) = side(&parts[1])?;
    let (c2, p2) = side(&parts[2])?;
    let (mut w1, mut w2) = match (p1, p2) {
        (None, None) => (50.0, 50.0),
        (Some(a), None) => (a, 100.0 - a),
        (None, Some(b)) => (100.0 - b, b),
        (Some(a), Some(b)) => (a, b),
    };
    w1 = w1.clamp(0.0, 100.0);
    w2 = w2.clamp(0.0, 100.0);
    let sum = w1 + w2;
    if sum <= 0.0 {
        return None;
    }
    // Weights below 100% in total scale the result's alpha (CSS Color 5 §2.1).
    let alpha_scale = (sum / 100.0).min(1.0) as f64;
    let t2 = (w2 / sum) as f64;

    let f = |c: &Rgba| [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0, c.a as f32 / 255.0];
    let m = nirvana_core::colorspace::mix(interp, f(&c1), f(&c2), t2 as f32);
    let ch = |v: f32| (v * 255.0).round().clamp(0.0, 255.0) as u8;
    Some(Rgba::new(ch(m[0]), ch(m[1]), ch(m[2]), ch((m[3] as f64 * alpha_scale) as f32)))
}

/// Parses `rgb() hsl() hwb() lab() lch() oklab() oklch() color()` colour functions.
/// Folds `calc()` / `min()` / `max()` / `clamp()` inside a colour function into a
/// single number or percentage token, so `hsl(calc(50deg * 2) 100% 50%)` parses.
/// Returns None when a math function does not reduce to one of those.
fn fold_color_math(inner: &[Token]) -> Option<Vec<Token>> {
    use crate::calc::{CalcContext, parse_math_function};
    let mut out = Vec::with_capacity(inner.len());
    let mut i = 0usize;
    while i < inner.len() {
        if let Token::Function(f) = &inner[i] {
            let name = f.to_ascii_lowercase();
            if matches!(name.as_str(), "calc" | "min" | "max" | "clamp") {
                let mut depth = 1usize;
                let mut j = i + 1;
                while j < inner.len() {
                    match inner[j] {
                        Token::Function(_) | Token::OpenParen => depth += 1,
                        Token::CloseParen => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                let node = parse_math_function(&name, &inner[i + 1..j.min(inner.len())])?;
                let cx = |basis: f32| CalcContext::new(0.0, 0.0, 0.0, 0.0, basis);
                if node.is_number() {
                    out.push(Token::Number(node.eval(&cx(0.0))));
                } else if node.is_absolute() || !node.has_percent() || node.eval(&cx(0.0)) != 0.0 {
                    return None;
                } else {
                    out.push(Token::Dimension(node.eval(&cx(100.0)), DimensionUnit::Percent));
                }
                i = j + 1;
                continue;
            }
        }
        out.push(inner[i].clone());
        i += 1;
    }
    Some(out)
}

fn parse_color_function(name: &str, inner: &[Token]) -> Option<Rgba> {
    let folded;
    let inner = if inner.iter().any(|t| matches!(t, Token::Function(_))) {
        folded = fold_color_math(inner)?;
        folded.as_slice()
    } else {
        inner
    };
    let lower = name.to_ascii_lowercase();
    // Components may be comma separated (legacy) or space separated (modern), with an
    // optional `/ alpha` after either form.
    let mut components: Vec<&Token> = Vec::new();
    let mut alpha_component: Option<&Token> = None;
    let mut in_alpha = false;
    for tok in inner {
        match tok {
            Token::Comma => {}
            Token::Slash => in_alpha = true,
            other => {
                if in_alpha {
                    if alpha_component.is_none() {
                        alpha_component = Some(other);
                    }
                } else {
                    components.push(other);
                }
            }
        }
    }
    let component = |i: usize| components.get(i).copied();
    let alpha = alpha_component
        .and_then(numeric_component)
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);
    let num = |i: usize| component(i).and_then(numeric_component);
    let raw = |i: usize| component(i).and_then(raw_component);

    let to_byte = |v: f32| -> u8 { (v * 255.0).round().clamp(0.0, 255.0) as u8 };

    match lower.as_str() {
        "rgb" | "rgba" => {
            let rgb_chan = |i: usize| -> Option<f32> {
                match component(i)? {
                    Token::Dimension(v, DimensionUnit::Percent) => Some((*v / 100.0).clamp(0.0, 1.0)),
                    Token::Number(v) => Some((*v / 255.0).clamp(0.0, 1.0)),
                    Token::Ident(s) if s.eq_ignore_ascii_case("none") => Some(0.0),
                    _ => None,
                }
            };
            let r = rgb_chan(0)?;
            let g = rgb_chan(1)?;
            let b = rgb_chan(2)?;
            let effective_alpha = alpha_component
                .or_else(|| component(3))
                .and_then(numeric_component)
                .unwrap_or(1.0)
                .clamp(0.0, 1.0);
            Some(Rgba::new(
                to_byte(r),
                to_byte(g),
                to_byte(b),
                to_byte(effective_alpha),
            ))
        }
        "hsl" | "hsla" => {
            let h = raw(0)?;
            let s = num(1)?;
            let l = num(2)?;
            Some(hsl_to_rgba(h, s, l, alpha))
        }
        "hwb" => {
            let h = raw(0)?;
            let w = num(1)?;
            let b = num(2)?;
            Some(hwb_to_rgba(h, w, b, alpha))
        }
        "oklab" => {
            let l = num(0)?;
            let a = num(1)?;
            let b = num(2)?;
            Some(oklab_to_rgba(l.clamp(0.0, 1.0), a, b, alpha))
        }
        "oklch" => {
            let l = num(0)?;
            let c = num(1)?;
            let h = raw(2)?;
            let rad = h.to_radians();
            Some(oklab_to_rgba(l.clamp(0.0, 1.0), c * rad.cos(), c * rad.sin(), alpha))
        }
        "lab" => {
            let l = raw(0)?;
            let a = num(1)?;
            let b = num(2)?;
            Some(lab_to_rgba(l, a, b, alpha))
        }
        "lch" => {
            let l = raw(0)?;
            let c = num(1)?;
            let h = raw(2)?;
            let rad = h.to_radians();
            Some(lab_to_rgba(l, c * rad.cos(), c * rad.sin(), alpha))
        }
        "color" => component(0)
            .and_then(|t| match t {
                Token::Ident(space) => Some(space.to_ascii_lowercase()),
                _ => None,
            })
            .map(|_| {
                Rgba::new(
                    to_byte(num(1).unwrap_or(0.0).clamp(0.0, 1.0)),
                    to_byte(num(2).unwrap_or(0.0).clamp(0.0, 1.0)),
                    to_byte(num(3).unwrap_or(0.0).clamp(0.0, 1.0)),
                    to_byte(alpha),
                )
            }),
        _ => None,
    }
}

/// The single `vmin`, `vmax` or `cq*` term of `t`, when it holds nothing else.
fn single_relative_unit(t: &crate::calc::CalcTerms) -> Option<(f32, DimensionUnit)> {
    const CQ: [DimensionUnit; 6] = [
        DimensionUnit::Cqw,
        DimensionUnit::Cqh,
        DimensionUnit::Cqi,
        DimensionUnit::Cqb,
        DimensionUnit::Cqmin,
        DimensionUnit::Cqmax,
    ];
    let mut found = None;
    let candidates = [(t.vmin, DimensionUnit::Vmin), (t.vmax, DimensionUnit::Vmax)]
        .into_iter()
        .chain(t.cq.iter().copied().zip(CQ));
    for (v, unit) in candidates {
        if v != 0.0 {
            if found.is_some() {
                return None;
            }
            found = Some((v, unit));
        }
    }
    let rest_zero = t.px == 0.0 && t.em == 0.0 && t.rem == 0.0 && t.pct == 0.0 && t.vw == 0.0 && t.vh == 0.0 && t.number == 0.0;
    found.filter(|_| rest_zero)
}

/// A length token inside a gradient as a [`crate::ast::GradLen`].
fn gradient_len(tok: &Token) -> Option<crate::ast::GradLen> {
    use crate::ast::GradLen;
    match tok {
        Token::Dimension(v, unit) if !v.is_nan() => Some(match unit {
            DimensionUnit::Px => GradLen::Px(*v),
            DimensionUnit::Percent => GradLen::Percent(*v),
            DimensionUnit::Em => GradLen::Em(*v),
            DimensionUnit::Ch | DimensionUnit::Ex => GradLen::Em(*v * 0.5),
            DimensionUnit::Cap => GradLen::Em(*v * 0.7),
            DimensionUnit::Ic => GradLen::Em(*v),
            // `lh` waits for the element's line height (`Gradient::resolve_lh`).
            DimensionUnit::Lh => GradLen::Unit(*v, *unit),
            DimensionUnit::Rem => GradLen::Rem(*v),
            DimensionUnit::Pt => GradLen::Px(*v * (4.0 / 3.0)),
            DimensionUnit::Vw => GradLen::Vw(*v),
            DimensionUnit::Vh => GradLen::Vh(*v),
            DimensionUnit::Vmin
            | DimensionUnit::Vmax
            | DimensionUnit::Cqw
            | DimensionUnit::Cqh
            | DimensionUnit::Cqi
            | DimensionUnit::Cqb
            | DimensionUnit::Cqmin
            | DimensionUnit::Cqmax => GradLen::Unit(*v, *unit),
            DimensionUnit::Fr => return None,
        }),
        Token::Number(v) if *v == 0.0 => Some(GradLen::Px(0.0)),
        _ => None,
    }
}

/// A length from a parsed value: plain units, or a `calc()` of a percentage plus pixels.
fn value_to_gradlen(v: &PropertyValue) -> Option<crate::ast::GradLen> {
    use crate::ast::GradLen;
    Some(match v {
        PropertyValue::Px(v) => GradLen::Px(*v),
        PropertyValue::Percent(v) => GradLen::Percent(*v),
        PropertyValue::Em(v) => GradLen::Em(*v),
        PropertyValue::FontRel(v, u) => GradLen::Em(*v * u.em_estimate()),
        PropertyValue::Rem(v) => GradLen::Rem(*v),
        PropertyValue::Pt(v) => GradLen::Px(*v * (4.0 / 3.0)),
        PropertyValue::Vw(v) => GradLen::Vw(*v),
        PropertyValue::Vh(v) => GradLen::Vh(*v),
        PropertyValue::Number(n) if *n == 0.0 => GradLen::Px(0.0),
        PropertyValue::Calc(node) => match node.as_ref() {
            crate::calc::CalcNode::Leaf(t) if let Some((v, unit)) = single_relative_unit(t) => GradLen::Unit(v, unit),
            crate::calc::CalcNode::Leaf(t)
                if t.em == 0.0
                    && t.rem == 0.0
                    && t.vw == 0.0
                    && t.vh == 0.0
                    && t.vmin == 0.0
                    && t.vmax == 0.0
                    && !t.has_container_units()
                    && t.number == 0.0 =>
            {
                GradLen::PercentPlusPx(t.pct, t.px)
            }
            _ => return None,
        },
        _ => return None,
    })
}

/// One item of a gradient's prelude: a length (a math function counts as one) or a
/// lowercased keyword. `None` for anything else.
fn gradient_items(tokens: &[Token]) -> Option<Vec<Result<crate::ast::GradLen, String>>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            Token::Function(name)
                if matches!(name.to_ascii_lowercase().as_str(), "calc" | "min" | "max" | "clamp") =>
            {
                let mut depth = 1usize;
                let mut j = i + 1;
                while j < tokens.len() {
                    match tokens[j] {
                        Token::Function(_) | Token::OpenParen => depth += 1,
                        Token::CloseParen => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                if j >= tokens.len() {
                    return None;
                }
                let v = math_function_value(&name.to_ascii_lowercase(), &tokens[i + 1..j])?;
                out.push(Ok(value_to_gradlen(&v)?));
                i = j + 1;
            }
            Token::Ident(w) => {
                out.push(Err(w.to_ascii_lowercase()));
                i += 1;
            }
            other => {
                out.push(Ok(gradient_len(other)?));
                i += 1;
            }
        }
    }
    Some(out)
}

/// Parses a CSS `<position>` (after `at`) into offsets from the box's top-left corner.
fn parse_gradient_position(tokens: &[Token]) -> Option<(crate::ast::GradLen, crate::ast::GradLen)> {
    use crate::ast::GradLen;
    #[derive(Clone, Copy, PartialEq)]
    enum Item {
        Kw(&'static str),
        Len(GradLen),
    }
    let mut items = Vec::new();
    for t in gradient_items(tokens)? {
        let item = match t {
            Err(w) => match w.as_str() {
                "left" => Item::Kw("left"),
                "right" => Item::Kw("right"),
                "top" => Item::Kw("top"),
                "bottom" => Item::Kw("bottom"),
                "center" => Item::Kw("center"),
                _ => return None,
            },
            Ok(len) => Item::Len(len),
        };
        items.push(item);
    }
    let kw_pct = |k: &str| match k {
        "left" | "top" => 0.0,
        "right" | "bottom" => 100.0,
        _ => 50.0,
    };
    let is_x = |k: &str| k == "left" || k == "right";
    let is_y = |k: &str| k == "top" || k == "bottom";
    let center = GradLen::Percent(50.0);
    match items.as_slice() {
        [Item::Kw(k)] => Some(if is_y(k) { (center, GradLen::Percent(kw_pct(k))) } else { (GradLen::Percent(kw_pct(k)), center) }),
        [Item::Len(l)] => Some((*l, center)),
        [a, b] => {
            // Vertical keyword first (`top left`) or horizontal second: swap.
            let (a, b) = match (a, b) {
                (Item::Kw(k), _) if is_y(k) => (*b, *a),
                (_, Item::Kw(k)) if is_x(k) => (*b, *a),
                _ => (*a, *b),
            };
            let x = match a {
                Item::Kw(k) if is_y(k) => return None,
                Item::Kw(k) => GradLen::Percent(kw_pct(k)),
                Item::Len(l) => l,
            };
            let y = match b {
                Item::Kw(k) if is_x(k) => return None,
                Item::Kw(k) => GradLen::Percent(kw_pct(k)),
                Item::Len(l) => l,
            };
            Some((x, y))
        }
        // Three or four values: keywords, each with an optional offset (`right 10px top`).
        _ if items.len() <= 4 => {
            let mut x = None;
            let mut y = None;
            let mut i = 0;
            while i < items.len() {
                let Item::Kw(k) = items[i] else { return None };
                let off = match items.get(i + 1) {
                    Some(Item::Len(l)) => {
                        i += 1;
                        Some(*l)
                    }
                    _ => None,
                };
                i += 1;
                let value = match (k, off) {
                    (_, None) => GradLen::Percent(kw_pct(k)),
                    ("left" | "top", Some(l)) => l,
                    ("right" | "bottom", Some(GradLen::Px(px))) => GradLen::PercentPlusPx(100.0, -px),
                    ("right" | "bottom", Some(GradLen::Percent(p))) => GradLen::Percent(100.0 - p),
                    _ => return None,
                };
                let slot = if is_x(k) { &mut x } else if is_y(k) { &mut y } else if x.is_none() { &mut x } else { &mut y };
                if slot.is_some() {
                    return None;
                }
                *slot = Some(value);
            }
            Some((x.unwrap_or(center), y.unwrap_or(center)))
        }
        _ => None,
    }
}

/// Parses the stops part of a gradient (everything after the optional first part).
fn parse_gradient_stops(parts: &[Vec<Token>], conic: bool) -> Option<Vec<crate::ast::GradientStop>> {
    use crate::ast::{GradLen, GradientStop};
    let mut stops: Vec<GradientStop> = Vec::new();
    for part in parts {
        let mut color: Option<Rgba> = None;
        let mut current = false;
        let mut positions: Vec<GradLen> = Vec::new();
        for val in parse_value_list(part) {
            let pos = match val {
                PropertyValue::Color(c) => {
                    color = Some(c);
                    continue;
                }
                PropertyValue::LightDark(l, _) => {
                    if let PropertyValue::Color(c) = *l {
                        color = Some(c);
                    }
                    continue;
                }
                PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("currentcolor") => {
                    current = true;
                    color = Some(Rgba::new(0, 0, 0, 255));
                    continue;
                }
                PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("transparent") => {
                    color = Some(Rgba::new(0, 0, 0, 0));
                    continue;
                }
                PropertyValue::Calc(_) if !conic => match value_to_gradlen(&val) {
                    Some(l) => l,
                    None => continue,
                },
                PropertyValue::Percent(v) => GradLen::Percent(v),
                PropertyValue::Number(v) if conic => GradLen::Deg(v),
                // A unitless zero is an angle in a conic gradient (`red 25%, green 0`).
                PropertyValue::Px(v) if conic && v == 0.0 => GradLen::Deg(0.0),
                PropertyValue::Number(0.0) => GradLen::Px(0.0),
                PropertyValue::Px(v) if !conic => GradLen::Px(v),
                PropertyValue::Em(v) if !conic => GradLen::Em(v),
                PropertyValue::FontRel(v, u) if !conic => GradLen::Em(v * u.em_estimate()),
                PropertyValue::Rem(v) if !conic => GradLen::Rem(v),
                PropertyValue::Pt(v) if !conic => GradLen::Px(v * (4.0 / 3.0)),
                PropertyValue::Vw(v) if !conic => GradLen::Vw(v),
                PropertyValue::Vh(v) if !conic => GradLen::Vh(v),
                _ => continue,
            };
            positions.push(pos);
        }
        match (color, positions.as_slice()) {
            (Some(c), []) => stops.push(GradientStop { color: c, position: None, current_color: current, hint: false }),
            (Some(c), ps) => {
                // `red 10% 20%` is two stops of the same colour.
                for p in ps.iter().take(2) {
                    stops.push(GradientStop { color: c, position: Some(*p), current_color: current, hint: false });
                }
            }
            (None, [p]) => stops.push(GradientStop { color: Rgba::new(0, 0, 0, 0), position: Some(*p), current_color: false, hint: true }),
            (None, []) => {}
            _ => return None,
        }
    }
    // A hint needs a colour stop on each side, or the gradient is invalid.
    for i in 0..stops.len() {
        if stops[i].hint && (i == 0 || i + 1 == stops.len() || stops[i - 1].hint || stops[i + 1].hint) {
            return None;
        }
    }
    match stops.iter().filter(|s| !s.hint).count() {
        0 => None,
        // CSS Images 4: a single colour stop paints that colour everywhere.
        1 => {
            let mut only = stops[0];
            only.position = None;
            Some(vec![only, only])
        }
        _ => Some(stops),
    }
}

/// Parses `linear-gradient()`, `radial-gradient()`, `conic-gradient()`, their `repeating-*`
/// forms and the legacy `-webkit-`/`-moz-` prefixed forms into a gradient.
/// True when the tokens hold a colour that CSS Color 4 does not call "legacy": `lab()`,
/// `lch()`, `oklab()`, `oklch()`, `color()`, `color-mix()`, or relative colour syntax
/// (`rgb(from ...)`). Gradients between such colours blend in OKLab by default.
fn has_non_legacy_color(tokens: &[Token]) -> bool {
    let mut prev_fn = false;
    for t in tokens {
        match t {
            Token::Function(name) => {
                let n = name.to_ascii_lowercase();
                if matches!(n.as_str(), "lab" | "lch" | "oklab" | "oklch" | "color" | "color-mix") {
                    return true;
                }
                prev_fn = matches!(n.as_str(), "rgb" | "rgba" | "hsl" | "hsla" | "hwb");
            }
            Token::Ident(w) if prev_fn && w.eq_ignore_ascii_case("from") => return true,
            _ => prev_fn = false,
        }
    }
    // A missing component (`rgb(none 255 0)`) only exists in modern syntax, which Blink
    // and WebKit treat as non-legacy for interpolation.
    let mut stack: Vec<bool> = Vec::new();
    for t in tokens {
        match t {
            Token::Function(name) => stack.push(matches!(
                name.to_ascii_lowercase().as_str(),
                "rgb" | "rgba" | "hsl" | "hsla" | "hwb"
            )),
            Token::OpenParen => stack.push(false),
            Token::CloseParen => {
                stack.pop();
            }
            Token::Ident(w) if w.eq_ignore_ascii_case("none") && stack.last() == Some(&true) => return true,
            _ => {}
        }
    }
    false
}

fn parse_gradient_function(name: &str, inner: &[Token]) -> Option<crate::ast::Gradient> {
    use crate::ast::{GradLen, Gradient, GradientKind, RadialShape, RadialSize};
    if tokens_have_var(inner) {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    let mut base = lower.as_str();
    let mut legacy = false;
    for prefix in ["-webkit-", "-moz-", "-o-", "-ms-"] {
        if let Some(rest) = base.strip_prefix(prefix) {
            base = rest;
            legacy = true;
        }
    }
    let repeating = base.starts_with("repeating-");
    let base = base.strip_prefix("repeating-").unwrap_or(base);
    let kind = match base {
        "linear-gradient" => GradientKind::Linear,
        "radial-gradient" => GradientKind::Radial,
        "conic-gradient" => GradientKind::Conic,
        _ => return None,
    };

    let mut parts: Vec<Vec<Token>> = vec![Vec::new()];
    let mut depth = 0usize;
    for tok in inner {
        match tok {
            Token::Comma if depth == 0 => parts.push(Vec::new()),
            Token::Function(_) | Token::OpenParen => {
                depth += 1;
                parts.last_mut()?.push(tok.clone());
            }
            Token::CloseParen => {
                depth = depth.saturating_sub(1);
                parts.last_mut()?.push(tok.clone());
            }
            other => parts.last_mut()?.push(other.clone()),
        }
    }
    if parts.is_empty() {
        return None;
    }

    let mut g = Gradient::linear(180.0, Vec::new());
    g.kind = kind;
    g.repeating = repeating;
    if kind == GradientKind::Conic {
        g.angle_deg = 0.0;
    }

    let mut explicit_interpolation = false;
    // The first part sets the geometry when it holds no colour.
    let first_is_config = !parse_value_list(&parts[0]).iter().any(|v| {
        matches!(v, PropertyValue::Color(_) | PropertyValue::LightDark(_, _))
            || matches!(v, PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("currentcolor") || k.eq_ignore_ascii_case("transparent"))
    });
    if first_is_config {
        let cfg = &parts[0];
        // `in <colour-space> [<hue-method> hue]?` may come before or after the geometry.
        let mut toks: Vec<Token> = Vec::with_capacity(cfg.len());
        let mut in_words: Option<Vec<String>> = None;
        let mut collecting = false;
        for t in cfg {
            match t {
                Token::Ident(w) if w.eq_ignore_ascii_case("in") => {
                    if in_words.is_some() {
                        return None;
                    }
                    in_words = Some(Vec::new());
                    collecting = true;
                }
                Token::Ident(w)
                    if collecting
                        && !w.eq_ignore_ascii_case("at")
                        && !w.eq_ignore_ascii_case("from")
                        && !w.eq_ignore_ascii_case("to") =>
                {
                    in_words.as_mut()?.push(w.clone());
                }
                other => {
                    collecting = false;
                    toks.push(other.clone());
                }
            }
        }
        if let Some(words) = in_words {
            let words: Vec<&str> = words.iter().map(String::as_str).collect();
            g.interpolation = nirvana_core::colorspace::ColorInterp::parse(&words)?;
            explicit_interpolation = true;
        }
        let at = toks.iter().position(|t| matches!(t, Token::Ident(w) if w.eq_ignore_ascii_case("at")));
        let (head, pos) = match at {
            Some(i) => (&toks[..i], Some(&toks[i + 1..])),
            None => (&toks[..], None),
        };
        if let Some(pos) = pos {
            if kind == GradientKind::Linear {
                return None;
            }
            g.position = parse_gradient_position(pos)?;
        }
        match kind {
            GradientKind::Linear => {
                let mut sides: Vec<String> = Vec::new();
                let mut saw_to = false;
                for t in head {
                    match t {
                        Token::Number(v) => {
                            g.angle_deg = if legacy { 90.0 - *v } else { *v };
                        }
                        Token::Ident(w) if w.eq_ignore_ascii_case("to") => saw_to = true,
                        Token::Ident(w) => sides.push(w.to_ascii_lowercase()),
                        _ => return None,
                    }
                }
                if !sides.is_empty() {
                    let mut hx = 0i8;
                    let mut vy = 0i8;
                    for side in &sides {
                        match side.as_str() {
                            "left" => hx = -1,
                            "right" => hx = 1,
                            "top" => vy = -1,
                            "bottom" => vy = 1,
                            "center" => {}
                            _ => return None,
                        }
                    }
                    // Legacy syntax names the side the gradient starts from.
                    if legacy && !saw_to {
                        hx = -hx;
                        vy = -vy;
                    } else if !saw_to {
                        return None;
                    }
                    match (hx, vy) {
                        (0, 0) => {}
                        (0, v) => g.angle_deg = if v < 0 { 0.0 } else { 180.0 },
                        (h, 0) => g.angle_deg = if h > 0 { 90.0 } else { 270.0 },
                        (h, v) => {
                            g.corner = Some((h, v));
                            g.angle_deg = match (h, v) {
                                (1, -1) => 45.0,
                                (1, 1) => 135.0,
                                (-1, 1) => 225.0,
                                _ => 315.0,
                            };
                        }
                    }
                }
            }
            GradientKind::Radial => {
                let mut shape = None;
                let mut size_kw = None;
                let mut lens: Vec<GradLen> = Vec::new();
                for t in gradient_items(head)? {
                    match t {
                        Err(w) => match w.as_str() {
                            "circle" => shape = Some(RadialShape::Circle),
                            "ellipse" => shape = Some(RadialShape::Ellipse),
                            "closest-side" => size_kw = Some(RadialSize::ClosestSide),
                            "farthest-side" => size_kw = Some(RadialSize::FarthestSide),
                            "closest-corner" => size_kw = Some(RadialSize::ClosestCorner),
                            "farthest-corner" | "cover" => size_kw = Some(RadialSize::FarthestCorner),
                            "contain" => size_kw = Some(RadialSize::ClosestSide),
                            // Legacy `-webkit-radial-gradient(center, ...)` positions.
                            "center" | "top" | "bottom" | "left" | "right" if legacy => {}
                            _ => return None,
                        },
                        Ok(len) => lens.push(len),
                    }
                }
                let shape = shape.unwrap_or(if lens.len() == 1 { RadialShape::Circle } else { RadialShape::Ellipse });
                g.shape = shape;
                g.size = match (size_kw, lens.as_slice()) {
                    (Some(_), [_, ..]) => return None,
                    (Some(k), []) => k,
                    (None, []) => RadialSize::FarthestCorner,
                    (None, [r]) if shape == RadialShape::Circle && !matches!(r, GradLen::Percent(_)) => RadialSize::Explicit(*r, *r),
                    (None, [rx, ry]) if shape == RadialShape::Ellipse => RadialSize::Explicit(*rx, *ry),
                    _ => return None,
                };
            }
            GradientKind::Conic => {
                let mut i = 0;
                while i < head.len() {
                    match &head[i] {
                        Token::Ident(w) if w.eq_ignore_ascii_case("from") => {
                            let Some(Token::Number(a)) = head.get(i + 1) else { return None };
                            g.angle_deg = *a;
                            i += 2;
                        }
                        _ => return None,
                    }
                }
            }
        }
    }
    let stop_parts = if first_is_config { &parts[1..] } else { &parts[..] };
    g.stops = parse_gradient_stops(stop_parts, kind == GradientKind::Conic)?;
    g.fallback = g.stops.iter().find(|s| !s.hint).map(|s| s.color).unwrap_or(Rgba::new(0, 0, 0, 0));
    if !explicit_interpolation && stop_parts.iter().any(|p| has_non_legacy_color(p)) {
        g.interpolation = nirvana_core::colorspace::ColorInterp::OKLAB;
    }
    Some(g)
}

fn extract_font_face(decls: &[Declaration]) -> Option<FontFaceRule> {
    let mut family = String::new();
    let mut weight = 400u16;
    let mut italic = false;
    let mut src_urls = Vec::new();
    let mut unicode_ranges = Vec::new();
    for d in decls {
        match d.name.as_str() {
            "font-family" => match &d.value {
                PropertyValue::FontFamily(list) => {
                    if let Some(f) = list.first() {
                        family = f.trim_matches(['"', '\'']).to_string();
                    }
                }
                PropertyValue::Keyword(k) => {
                    family = k.trim_matches(['"', '\'']).to_string();
                }
                _ => {}
            },
            "font-weight" => match &d.value {
                PropertyValue::Number(n) if n.is_finite() => weight = n.clamp(100.0, 900.0) as u16,
                PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("bold") => weight = 700,
                _ => {}
            },
            "font-style" => {
                if let PropertyValue::Keyword(k) = &d.value {
                    italic = k.eq_ignore_ascii_case("italic") || k.eq_ignore_ascii_case("oblique");
                }
            }
            "unicode-range" => {
                if let PropertyValue::Keyword(k) = &d.value {
                    unicode_ranges = parse_unicode_ranges(k);
                }
            }
            "src" => match &d.value {
                PropertyValue::ImageUrl(u) => src_urls.push(u.clone()),
                PropertyValue::Keyword(k) => {
                    for part in k.split('|') {
                        if !part.trim().is_empty() {
                            src_urls.push(part.trim().to_string());
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    if family.is_empty() || src_urls.is_empty() {
        None
    } else {
        Some(FontFaceRule {
            family,
            weight,
            italic,
            src_urls,
            unicode_ranges,
        })
    }
}

/// Parses `U+26`, `U+0-7F`, `U+4??` items (comma separated) into inclusive ranges.
pub fn parse_unicode_ranges(text: &str) -> Vec<(u32, u32)> {
    text.split(',')
        .filter_map(|item| {
            let item = item.trim();
            let body = item.strip_prefix("U+").or_else(|| item.strip_prefix("u+"))?;
            if let Some((a, b)) = body.split_once('-') {
                let lo = u32::from_str_radix(a.trim(), 16).ok()?;
                let hi = u32::from_str_radix(b.trim(), 16).ok()?;
                (lo <= hi).then_some((lo, hi))
            } else if body.contains('?') {
                let lo = u32::from_str_radix(&body.replace('?', "0"), 16).ok()?;
                let hi = u32::from_str_radix(&body.replace('?', "F"), 16).ok()?;
                Some((lo, hi))
            } else {
                let v = u32::from_str_radix(body, 16).ok()?;
                Some((v, v))
            }
        })
        .collect()
}
/// Integer math functions in `@counter-style` descriptors (`range: calc(1 + 1) 5`).
/// Lengths resolve against the initial font size (16px), the only context a
/// descriptor has; the result must be a whole number.
mod counter_math {
    use crate::token::{DimensionUnit, Token};

    const FUNCTIONS: &[&str] = &["calc", "min", "max", "clamp", "abs", "sign", "round", "-webkit-calc"];

    pub(super) fn is_math_function(name: &str) -> bool {
        FUNCTIONS.iter().any(|f| f.eq_ignore_ascii_case(name))
    }

    /// The value of `name(tokens)` when it is an integer number (not a length).
    pub(super) fn eval_function(name: &str, tokens: &[Token]) -> Option<i64> {
        let mut p = Eval { tokens, pos: 0 };
        let v = p.function(name)?;
        if p.pos != tokens.len() || v.length || !v.value.is_finite() {
            return None;
        }
        let r = v.value.round();
        ((v.value - r).abs() < 1e-6 && r.abs() < 1e15).then_some(r as i64)
    }

    #[derive(Clone, Copy)]
    struct Val {
        value: f64,
        /// True for a length (in px); a descriptor needs a plain number.
        length: bool,
    }

    struct Eval<'a> {
        tokens: &'a [Token],
        pos: usize,
    }

    impl Eval<'_> {
        fn peek(&self) -> Option<&Token> {
            self.tokens.get(self.pos)
        }

        fn function(&mut self, name: &str) -> Option<Val> {
            let mut args = vec![self.sum()?];
            while matches!(self.peek(), Some(Token::Comma)) {
                self.pos += 1;
                args.push(self.sum()?);
            }
            let same = args.iter().all(|a| a.length == args[0].length);
            let low = name.to_ascii_lowercase();
            let pick = |f: fn(f64, f64) -> f64| {
                same.then(|| Val { value: args.iter().skip(1).fold(args[0].value, |a, b| f(a, b.value)), length: args[0].length })
            };
            match (low.as_str(), args.len()) {
                ("calc" | "-webkit-calc", 1) => Some(args[0]),
                ("min", _) => pick(f64::min),
                ("max", _) => pick(f64::max),
                ("clamp", 3) if same => {
                    Some(Val { value: args[1].value.min(args[2].value).max(args[0].value), length: args[0].length })
                }
                ("abs", 1) => Some(Val { value: args[0].value.abs(), length: args[0].length }),
                ("sign", 1) => {
                    let v = args[0].value;
                    Some(Val { value: if v > 0.0 { 1.0 } else if v < 0.0 { -1.0 } else { 0.0 }, length: false })
                }
                ("round", 1) if !args[0].length => Some(Val { value: args[0].value.round(), length: false }),
                _ => None,
            }
        }

        fn sum(&mut self) -> Option<Val> {
            let mut acc = self.product()?;
            loop {
                let sign = match self.peek() {
                    Some(Token::Plus) => 1.0,
                    Some(Token::Ident(m)) if m == "-" => -1.0,
                    // `a -1` tokenises the sign into the number; it is still a subtraction.
                    Some(Token::Number(n)) if *n < 0.0 => 0.0,
                    Some(Token::Dimension(n, _)) if *n < 0.0 => 0.0,
                    _ => return Some(acc),
                };
                if sign != 0.0 {
                    self.pos += 1;
                }
                let rhs = self.product()?;
                if rhs.length != acc.length {
                    return None;
                }
                acc.value += if sign == 0.0 { rhs.value } else { sign * rhs.value };
            }
        }

        fn product(&mut self) -> Option<Val> {
            let mut acc = self.term()?;
            loop {
                match self.peek() {
                    Some(Token::Star) => {
                        self.pos += 1;
                        let rhs = self.term()?;
                        if acc.length && rhs.length {
                            return None;
                        }
                        acc = Val { value: acc.value * rhs.value, length: acc.length || rhs.length };
                    }
                    Some(Token::Slash) => {
                        self.pos += 1;
                        let rhs = self.term()?;
                        if rhs.length || rhs.value == 0.0 {
                            return None;
                        }
                        acc.value /= rhs.value;
                    }
                    _ => return Some(acc),
                }
            }
        }

        fn term(&mut self) -> Option<Val> {
            let t = self.tokens.get(self.pos)?.clone();
            self.pos += 1;
            match t {
                Token::Number(n) => Some(Val { value: n as f64, length: false }),
                Token::Dimension(n, unit) => {
                    let px = match unit {
                        DimensionUnit::Px => 1.0,
                        DimensionUnit::Em | DimensionUnit::Rem => 16.0,
                        DimensionUnit::Pt => 4.0 / 3.0,
                        DimensionUnit::Lh => 16.0 * 1.2,
                        _ => return None,
                    };
                    Some(Val { value: n as f64 * px, length: true })
                }
                Token::OpenParen => {
                    let v = self.sum()?;
                    matches!(self.peek(), Some(Token::CloseParen)).then(|| self.pos += 1)?;
                    Some(v)
                }
                Token::Function(f) if is_math_function(&f) => {
                    let v = self.function(&f)?;
                    matches!(self.peek(), Some(Token::CloseParen)).then(|| self.pos += 1)?;
                    Some(v)
                }
                _ => None,
            }
        }
    }
}
