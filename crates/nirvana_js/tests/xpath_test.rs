//! DOM XPath (`document.evaluate`, `XPathEvaluator`): htmx 2 needs it to start, and
//! scripts use it to find nodes. Expected values are what Chrome returns.
use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::runtime::JsRuntime;

fn eval(html: &str, code: &str) -> String {
    let mut rt = JsRuntime::new();
    rt.set_url("https://example.com/");
    rt.bind_dom(Rc::new(RefCell::new(parse_html(html)))).unwrap();
    rt.eval(code).unwrap_or_else(|e| panic!("eval failed: {e}"))
}

const PAGE: &str = r#"<!doctype html><html><body><div id="main"><p lang="en-US">One <b>bold</b></p><p>Two</p><ul><li>a</li><li class="x">b</li><li>c</li></ul><span hx-on:click="x">s</span><!--note--></div></body></html>"#;

const HELPERS: &str = r#"
function all(x, ctx) { var res = document.evaluate(x, ctx || document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null), out = []; for (var i = 0; i < res.snapshotLength; i++) { var n = res.snapshotItem(i); out.push(n.nodeType === 1 ? n.nodeName.toLowerCase() : n.nodeType === 2 ? '@' + n.name : n.nodeType === 3 ? '"' + n.data + '"' : '#' + n.nodeType); } return out.join(' '); }
function val(x) { var res = document.evaluate(x, document, null, XPathResult.ANY_TYPE, null); return res.resultType === 1 ? res.numberValue : res.resultType === 2 ? res.stringValue : res.resultType === 3 ? res.booleanValue : 'nodes'; }
"#;

#[test]
fn location_paths_and_axes() {
    let out = eval(
        PAGE,
        &format!(
            "{HELPERS} [all('//li'), all('//li[2]'), all('//li[last()]'), all('//li[@class=\"x\"]/text()'), all('//p[1]/b'), all('//div[@id=\"main\"]/*[position()<3]'), all('//li[2]/preceding-sibling::li'), all('//li[2]/following::*'), all('//b/ancestor::*'), all('//span/@*'), all('//comment()'), all('/html/body/div/ul/li[1] | //b'), all('.//li', document.querySelector('ul'))].join(' | ')"
        ),
    );
    assert_eq!(
        out,
        "li li li | li | li | \"b\" | b | p p | li | li span | html body div p | @hx-on:click | #8 | b li | li li li"
    );
}

#[test]
fn functions_and_result_types() {
    let out = eval(
        PAGE,
        &format!(
            "{HELPERS} [val('count(//li)'), val('string(//p[2])'), val('concat(\"a\", 1 + 2, \"b\")'), val('//li = \"c\"'), val('normalize-space(\"  a   b \")'), val('substring(\"12345\", 2, 3)'), val('translate(\"abc\", \"ab\", \"AB\")'), val('7 mod 3'), val('10 div 4'), val('string-length(\"hé\")'), val('boolean(//p[lang(\"en\")])'), val('not(//table)'), val('round(2.5)'), val('sum(//li[0])'), document.evaluate('//p', document, null, XPathResult.FIRST_ORDERED_NODE_TYPE, null).singleNodeValue.textContent].join(' | ')"
        ),
    );
    assert_eq!(out, "3 | Two | a3b | true | a b | 234 | ABc | 1 | 2.5 | 2 | true | true | 3 | 0 | One bold");
}

#[test]
fn htmx_expression_and_errors() {
    let out = eval(
        PAGE,
        r#"
        var ex = new XPathEvaluator().createExpression('.//*[@*[ starts-with(name(), "hx-on:") or starts-with(name(), "data-hx-on:") or starts-with(name(), "hx-on-") or starts-with(name(), "data-hx-on-") ]]');
        var it = ex.evaluate(document.body), n, hx = [];
        while ((n = it.iterateNext())) hx.push(n.nodeName);
        var e1; try { document.evaluate('//li[', document); } catch (e) { e1 = e.name; }
        var e2; try { document.evaluate('//li', document, null, XPathResult.NUMBER_TYPE, null).singleNodeValue; } catch (e) { e2 = e.name; }
        [hx.join(' '), e1, e2, typeof document.createExpression, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE].join(',')
        "#,
    );
    assert_eq!(out, "SPAN,SyntaxError,TypeError,function,7");
}
