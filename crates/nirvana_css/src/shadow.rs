//! Scoping a shadow root's stylesheet to its host.
//!
//! The engine keeps shadow content as children of the host element, so a `<style>` that
//! a component puts in its shadow root would otherwise style the whole document. Every
//! selector is rewritten to apply only under the host: `a` becomes `x-card a`,
//! `:host(.big)` becomes `x-card.big`, and `::slotted(p)` becomes
//! `x-card > p:-nirvana-slotted` (a light-DOM child of the host, never a node of a shadow tree). Rules in
//! `@media`, `@supports`, `@container` and `@layer` blocks are scoped too; `@keyframes`,
//! `@font-face` and other non-selector blocks are kept as they are.

/// Returns `css` with each rule's selectors scoped under elements named `host_tag`.
pub fn scope_shadow_css(css: &str, host_tag: &str) -> String {
    let tag = host_tag.to_ascii_lowercase();
    let b = css.as_bytes();
    scope_range(css, b, 0, b.len(), &tag)
}

fn skip_string(b: &[u8], mut i: usize) -> usize {
    let q = b[i];
    i += 1;
    while i < b.len() {
        if b[i] == b'\\' {
            i += 2;
            continue;
        }
        i += 1;
        if b[i - 1] == q {
            break;
        }
    }
    i.min(b.len())
}

fn skip_comment(b: &[u8], i: usize) -> usize {
    let mut j = i + 2;
    while j + 1 < b.len() {
        if b[j] == b'*' && b[j + 1] == b'/' {
            return j + 2;
        }
        j += 1;
    }
    b.len()
}

/// Index just past the `}` that closes the `{` at `open`.
fn block_end(b: &[u8], open: usize) -> usize {
    let mut depth = 0usize;
    let mut i = open;
    while i < b.len() {
        match b[i] {
            b'"' | b'\'' => {
                i = skip_string(b, i);
                continue;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = skip_comment(b, i);
                continue;
            }
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    b.len()
}

fn scope_range(css: &str, b: &[u8], from: usize, to: usize, tag: &str) -> String {
    let mut out = String::with_capacity(to.saturating_sub(from) + 64);
    let mut i = from;
    while i < to {
        let c = b[i];
        if c.is_ascii_whitespace() {
            out.push(c as char);
            i += 1;
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'*') {
            let e = skip_comment(b, i).min(to);
            out.push_str(&css[i..e]);
            i = e;
            continue;
        }
        // Find the end of this rule's prelude: `{`, or `;`/`}` for a statement.
        let mut j = i;
        let mut depth = 0i32;
        while j < to {
            match b[j] {
                b'"' | b'\'' => {
                    j = skip_string(b, j);
                    continue;
                }
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth -= 1,
                b'{' | b';' | b'}' if depth <= 0 => break,
                _ => {}
            }
            j += 1;
        }
        if j >= to || b[j] != b'{' {
            let e = (j + 1).min(to);
            out.push_str(&css[i..e]);
            i = e;
            continue;
        }
        let prelude = &css[i..j];
        let end = block_end(b, j).min(to);
        if let Some(at) = prelude.strip_prefix('@') {
            let name: String = at
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-')
                .collect::<String>()
                .to_ascii_lowercase();
            if matches!(name.as_str(), "media" | "supports" | "container" | "layer" | "document") {
                out.push_str(prelude);
                out.push('{');
                out.push_str(&scope_range(css, b, j + 1, end.saturating_sub(1).max(j + 1), tag));
                out.push('}');
            } else {
                out.push_str(&css[i..end]);
            }
        } else {
            let scoped: Vec<String> = split_top_level(prelude).iter().map(|s| scope_selector(s, tag)).collect();
            out.push_str(&scoped.join(", "));
            out.push_str(&css[j..end]);
        }
        i = end;
    }
    out
}

fn split_top_level(sel: &str) -> Vec<&str> {
    let b = sel.as_bytes();
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' | b'\'' => {
                i = skip_string(b, i);
                continue;
            }
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b',' if depth == 0 => {
                parts.push(&sel[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(&sel[start..]);
    parts
}

/// `::slotted(X)` matches only the host's own light-DOM children that carry `X`. The scoped
/// form keeps the host part of the selector (`:host([a])` becomes `x-card[a]`) and drops the
/// shadow-side ancestors, which a light child never has; `:-nirvana-slotted` keeps it from
/// matching the host's shadow children, which sit under the host in the same tree.
fn scope_slotted(s: &str, pos: usize, tag: &str) -> String {
    let inner = &s[pos + "::slotted(".len()..];
    let Some(close) = matching_paren(inner) else {
        return format!("{tag} {s}");
    };
    let arg = inner[..close].trim();
    let arg = if arg.is_empty() { "*" } else { arg };
    let rest = &inner[close + 1..];
    let prefix = &s[..pos];
    let host = match prefix.rfind(":host") {
        Some(h) => {
            let after = &prefix[h + ":host".len()..];
            let token_len = if let Some(p) = after.strip_prefix("-context(") {
                matching_paren(p).map_or(after.len(), |c| "-context(".len() + c + 1)
            } else if let Some(p) = after.strip_prefix('(') {
                matching_paren(p).map_or(after.len(), |c| 1 + c + 1)
            } else {
                0
            };
            replace_host(&prefix[h..h + ":host".len() + token_len], tag)
        }
        None => tag.to_string(),
    };
    format!("{} > {arg}:-nirvana-slotted{rest}", host.trim())
}

fn scope_selector(sel: &str, tag: &str) -> String {
    let s = sel.trim();
    if s.is_empty() {
        return String::new();
    }
    if let Some(pos) = s.find("::slotted(") {
        return scope_slotted(s, pos, tag);
    }
    if s.contains(":host") {
        return replace_host(s, tag);
    }
    format!("{tag} {s}")
}

/// Byte index of the `)` closing a parenthesis opened just before `s`.
fn matching_paren(s: &str) -> Option<usize> {
    let mut depth = 1i32;
    for (i, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// `:host` → `tag`, `:host(sel)` → `tag` + `sel`, `:host-context(sel)` → `sel tag`.
fn replace_host(s: &str, tag: &str) -> String {
    let mut out = String::with_capacity(s.len() + tag.len());
    let mut rest = s;
    while let Some(pos) = rest.find(":host") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 5..];
        if let Some(inner) = after.strip_prefix("-context(")
            && let Some(close) = matching_paren(inner)
        {
            out.push_str(inner[..close].trim());
            out.push(' ');
            out.push_str(tag);
            rest = &inner[close + 1..];
        } else if let Some(inner) = after.strip_prefix('(')
            && let Some(close) = matching_paren(inner)
        {
            let compound = inner[..close].trim();
            out.push_str(tag);
            // `:host(x-card)` names the host itself; other compounds attach to it.
            if !compound.eq_ignore_ascii_case(tag) {
                out.push_str(compound);
            }
            rest = &inner[close + 1..];
        } else {
            out.push_str(tag);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::scope_shadow_css;

    #[test]
    fn scopes_rules_under_the_host() {
        let css = ":host{display:block} a,b > i{display:grid} :host(.big) p{x:1} ::slotted(span){y:2} .wrap > ::slotted(em){y:3}";
        assert_eq!(
            scope_shadow_css(css, "X-CARD"),
            "x-card{display:block} x-card a, x-card b > i{display:grid} x-card.big p{x:1} x-card > span:-nirvana-slotted{y:2} x-card > em:-nirvana-slotted{y:3}"
        );
    }

    #[test]
    fn scopes_inside_conditional_blocks_only() {
        let css = "@media (min-width:1px){a{c:1}} @keyframes k{from{o:0}to{o:1}} @import url(x.css);";
        assert_eq!(
            scope_shadow_css(css, "x-a"),
            "@media (min-width:1px){x-a a{c:1}} @keyframes k{from{o:0}to{o:1}} @import url(x.css);"
        );
    }

    #[test]
    fn keeps_strings_and_attribute_selectors_intact() {
        let css = "a[title=\"x,y\"]::before{content:\"}{\"}";
        assert_eq!(scope_shadow_css(css, "x-a"), "x-a a[title=\"x,y\"]::before{content:\"}{\"}");
    }

    #[test]
    fn slotted_keeps_the_host_part_and_matches_children_only() {
        let css = ":host([configuration='quicklinks']) ::slotted(*){display:flex} :host(.a) .w ::slotted([slot='t'])::before{c:1} ::slotted(){x:1}";
        assert_eq!(
            scope_shadow_css(css, "store-nav"),
            "store-nav[configuration='quicklinks'] > *:-nirvana-slotted{display:flex} store-nav.a > [slot='t']:-nirvana-slotted::before{c:1} store-nav > *:-nirvana-slotted{x:1}"
        );
    }
}
