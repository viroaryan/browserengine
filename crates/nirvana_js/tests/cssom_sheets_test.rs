//! Script-level tests for the CSS Object Model: `document.styleSheets`, `style.sheet`,
//! `CSSStyleSheet`, the `CSSRule` interfaces, rule `CSSStyleDeclaration`s, `MediaList`,
//! and the sheet text handed to the style engine after script changes rules.

use nirvana_dom::DomTree;
use nirvana_js::runtime::JsRuntime;
use std::cell::RefCell;
use std::rc::Rc;

fn page() -> (JsRuntime, Rc<RefCell<DomTree>>) {
    let dom = Rc::new(RefCell::new(DomTree::new()));
    let root = dom.borrow().root_id();
    let html = dom.borrow_mut().create_element("html");
    let head = dom.borrow_mut().create_element("head");
    let body = dom.borrow_mut().create_element("body");
    let _ = dom.borrow_mut().append_child(root, html);
    let _ = dom.borrow_mut().append_child(html, head);
    let _ = dom.borrow_mut().append_child(html, body);
    let mut rt = JsRuntime::new();
    rt.bind_dom(dom.clone()).expect("bind_dom");
    (rt, dom)
}

fn eval(rt: &mut JsRuntime, src: &str) -> String {
    let wrapped = format!("(function () {{ try {{ {src} }} catch (e) {{ return 'threw ' + (e && e.name) + ': ' + (e && e.message); }} }})()");
    rt.eval(&wrapped).expect("script")
}

#[test]
fn style_element_sheet_and_document_list() {
    let (mut rt, _) = page();
    let out = eval(
        &mut rt,
        r#"
        var s = document.createElement('style');
        s.textContent = '@import url(a.css) screen; P  >  A { COLOR : Red ; margin:0 } @media print { b { } }';
        document.head.appendChild(s);
        var sheet = s.sheet;
        var r = [sheet instanceof CSSStyleSheet, sheet instanceof StyleSheet, sheet.ownerNode === s,
                 sheet.cssRules.length, sheet.cssRules[1].cssText, sheet.cssRules[1].selectorText,
                 sheet.cssRules[0] instanceof CSSImportRule, sheet.cssRules[0].media.mediaText,
                 sheet.cssRules[2].type, sheet.cssRules[2].media.length,
                 document.styleSheets.length, document.styleSheets[0] === sheet, s.sheet === sheet,
                 sheet.cssRules[1].parentStyleSheet === sheet, sheet.cssRules === sheet.rules];
        return r.join('|');
        "#,
    );
    assert_eq!(out, "true|true|true|3|P > A { color: red; margin: 0px; }|P > A|true|screen|4|1|1|true|true|true|true");
}

#[test]
fn insert_and_delete_rules_with_errors() {
    let (mut rt, _) = page();
    let out = eval(
        &mut rt,
        r#"
        var s = document.createElement('style');
        document.head.appendChild(s);
        var sh = s.sheet, out = [];
        out.push(sh.insertRule('div { color: blue }'));
        out.push(sh.insertRule('span{}', 1));
        out.push(sh.cssRules.length + ':' + sh.cssRules[0].cssText + ':' + sh.cssRules[1].cssText);
        function err(f) { try { f(); return 'ok'; } catch (e) { return e.name; } }
        out.push(err(function () { sh.insertRule('div {', 9); }));
        out.push(err(function () { sh.insertRule('}{'); }));
        out.push(err(function () { sh.insertRule('@import "x.css";', 1); }));
        out.push(err(function () { sh.insertRule('@namespace x url(y);', 0); }));
        out.push(err(function () { sh.deleteRule(5); }));
        sh.deleteRule(0);
        out.push(sh.cssRules.length + ':' + sh.cssRules[0].selectorText);
        out.push(sh.addRule('em', 'color: red'));
        out.push(sh.cssRules[1].cssText);
        return out.join('|');
        "#,
    );
    assert_eq!(out, "0|1|2:div { color: blue; }:span { }|IndexSizeError|SyntaxError|HierarchyRequestError|InvalidStateError|IndexSizeError|1:span|-1|em { color: red; }");
}

#[test]
fn rule_style_declarations_and_engine_text() {
    let (mut rt, dom) = page();
    let out = eval(
        &mut rt,
        r#"
        var s = document.createElement('style');
        s.id = 'st';
        s.textContent = 'p { -x-custom-thing: 1; color: red } q { color: green }';
        document.head.appendChild(s);
        var rule = s.sheet.cssRules[0];
        var st = rule.style;
        var out = [st instanceof CSSStyleDeclaration, st.parentRule === rule, st.length, st[0], st.color];
        st.backgroundColor = 'rgb(1, 2, 3)';
        st.setProperty('margin', '1px 2px', 'IMPORTANT');
        out.push(st.getPropertyValue('margin-left'), st.getPropertyPriority('margin'), st.cssText);
        out.push(st.removeProperty('color'), st.length);
        st.width = '10';
        out.push(st.width === '');
        rule.selectorText = 'p.x';
        rule.selectorText = '!!bad';
        out.push(rule.cssText);
        out.push(s.textContent);
        return out.join('|');
        "#,
    );
    assert_eq!(
        out,
        "true|true|1|color|red|2px|important|color: red; background-color: rgb(1, 2, 3); margin: 1px 2px !important;|red|5|true|p.x { background-color: rgb(1, 2, 3); margin: 1px 2px !important; }|p { -x-custom-thing: 1; color: red } q { color: green }"
    );
    // The engine gets the changed rule's text while the untouched rule keeps its source.
    let d = dom.borrow();
    let html = d.children(d.root_id())[0];
    let head = d.children(html)[0];
    let style = d.children(head)[0];
    assert_eq!(d.tag_name(style), Some("style"));
    let current = "p { -x-custom-thing: 1; color: red } q { color: green }";
    let text = d.sheet_override(style, current).expect("override");
    assert!(text.starts_with("p.x { background-color: rgb(1, 2, 3); margin: 1px 2px !important; }"), "{text}");
    assert!(text.ends_with("q { color: green }"), "{text}");
    assert!(d.sheet_override(style, "something else").is_none());
}

#[test]
fn grouping_keyframes_and_nesting() {
    let (mut rt, _) = page();
    let out = eval(
        &mut rt,
        r#"
        var sh = new CSSStyleSheet();
        sh.replaceSync('@media screen { a { color: red } } @keyframes spin { from { opacity: 0 } to { opacity: 1 } } .c { color: red; &:hover { color: blue } }');
        var m = sh.cssRules[0], k = sh.cssRules[1], c = sh.cssRules[2];
        var out = [m instanceof CSSMediaRule, m instanceof CSSConditionRule, m instanceof CSSGroupingRule, m.conditionText];
        m.insertRule('b { }', 1);
        out.push(m.cssRules.length, m.cssRules[1].parentRule === m, m.cssText);
        m.media.appendMedium('print');
        out.push(m.media.mediaText);
        try { m.media.deleteMedium('tv'); } catch (e) { out.push(e.name); }
        out.push(k.name, k.length, k[0].keyText, k.findRule('to').keyText);
        k.appendRule('50% { opacity: 0.5 }');
        k.deleteRule('from');
        out.push(k.cssRules.length, k[0].keyText);
        try { k[0].keyText = 'bogus'; } catch (e) { out.push(e.name); }
        out.push(c.cssRules.length, c.cssRules[0].selectorText, c.cssRules[0].parentRule === c);
        c.insertRule('width: 1px', 1);
        out.push(c.cssRules[1] instanceof CSSNestedDeclarations, c.cssRules[1].style.width);
        return out.join('|');
        "#,
    );
    assert_eq!(
        out,
        "true|true|true|screen|2|true|@media screen {\n  a { color: red; }\n  b { }\n}|screen, print|NotFoundError|spin|2|0%|100%|2|100%|SyntaxError|1|&:hover|true|true|1px"
    );
}

#[test]
fn constructed_sheets_and_adoption() {
    let (mut rt, _) = page();
    let out = eval(
        &mut rt,
        r#"
        var out = [];
        var sh = new CSSStyleSheet({ media: 'screen', disabled: true });
        out.push(sh.media.mediaText, sh.disabled, sh.href, sh.ownerNode, sh.cssRules.length);
        sh.replaceSync('@import "a.css"; p { color: red }');
        out.push(sh.cssRules.length);
        try { sh.insertRule('@import "b.css";'); } catch (e) { out.push(e.name); }
        var s = document.createElement('style');
        document.head.appendChild(s);
        try { s.sheet.replaceSync('p{}'); } catch (e) { out.push(e.name); }
        try { document.adoptedStyleSheets = [s.sheet]; } catch (e) { out.push(e.name); }
        try { document.adoptedStyleSheets = [{}]; } catch (e) { out.push(e.name); }
        sh.disabled = false;
        document.adoptedStyleSheets = [sh];
        out.push(document.adoptedStyleSheets.length);
        var holder = document.querySelector('style[data-nirvana-adopted]');
        out.push(holder ? holder.textContent : 'none');
        sh.cssRules[0].style.color = 'blue';
        holder = document.querySelector('style[data-nirvana-adopted]');
        out.push(holder ? holder.textContent : 'none');
        out.push(document.styleSheets.length);
        return out.join('|');
        "#,
    );
    assert_eq!(
        out,
        "screen|true|||0|1|SyntaxError|NotAllowedError|NotAllowedError|TypeError|1|@media screen {\np { color: red }\n}|@media screen {\np { color: blue; }\n}|1"
    );
}

#[test]
fn interfaces_and_constants() {
    let (mut rt, _) = page();
    let out = eval(
        &mut rt,
        r#"
        var out = [CSSRule.STYLE_RULE, CSSRule.prototype.KEYFRAMES_RULE, typeof CSSStyleRule, typeof CSSLayerBlockRule];
        try { new CSSRule(); } catch (e) { out.push(e.name); }
        var sh = new CSSStyleSheet();
        sh.replaceSync('@layer a, b.c; @font-face { font-family: X; src: url(x.woff) } @page :first { margin: 1in } @namespace svg url(http://www.w3.org/2000/svg);');
        out.push(sh.cssRules.length, sh.cssRules[0].nameList.join(','), sh.cssRules[1].style.getPropertyValue('font-family'),
                 sh.cssRules[2].selectorText, sh.cssRules[2].style.margin);
        sh.cssRules[2].selectorText = ':left';
        out.push(sh.cssRules[2].cssText);
        out.push(Object.prototype.toString.call(sh.cssRules), Object.prototype.toString.call(sh.cssRules[0]));
        out.push('backgroundColor' in CSSStyleDeclaration.prototype, 'webkitTransform' in CSSStyleDeclaration.prototype);
        return out.join('|');
        "#,
    );
    assert_eq!(out, "1|7|function|function|TypeError|3|a,b.c|X|:first|1in|@page :left { margin: 1in; }|[object CSSRuleList]|[object CSSLayerStatementRule]|true|true");
}
