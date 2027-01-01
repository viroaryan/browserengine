//! DOM objects must read as what they are to page code. Three gaps here broke real sites:
//! `Object.prototype.toString` said `[object Object]` for every node (so Vue wrapped DOM
//! elements in reactive Proxies and Wikipedia's search dialog made its own input inert),
//! `el.outerHTML = ...` did nothing, and a node at the top of a shadow root or fragment
//! reported a parent element.

use nirvana_engine::engine::NirvanaEngine;

fn run(body: &str) -> String {
    let mut e = NirvanaEngine::new(400, 800);
    e.load_html(&format!("<body>{body}</body>"), None);
    e.evaluate_js("window.out").unwrap_or_default()
}

#[test]
fn dom_objects_have_their_interface_tag() {
    let out = run(r#"<div id="t"><input></div><script>
      var ts = function (x) { return Object.prototype.toString.call(x); };
      var t = document.getElementById('t');
      window.out = [ts(t), ts(t.firstChild), ts(document), ts(document.createTextNode('')),
        ts(document.createDocumentFragment()), ts(t.classList), ts(new Event('x')),
        ts(document.createRange()), ts(t.childNodes), String(t), ts({}), ts([])].join(',');
    </script>"#);
    assert_eq!(
        out,
        "[object HTMLDivElement],[object HTMLInputElement],[object HTMLDocument],[object Text],\
         [object DocumentFragment],[object DOMTokenList],[object Event],[object Range],\
         [object NodeList],[object HTMLDivElement],[object Object],[object Array]"
    );
}

#[test]
fn a_framework_that_proxies_plain_objects_leaves_elements_alone() {
    // The check Vue's reactive() makes before it wraps a value in a Proxy, and the walk
    // a modal dialog makes to hide everything around itself.
    let out = run(r#"<div id="page">page</div><div id="layer"><div id="dlg"><input id="q"></div></div><script>
      function reactive(v) {
        if (Object.prototype.toString.call(v) !== '[object Object]') return v;
        return new Proxy(v, { get: function (o, k) { var r = o[k]; return r && typeof r === 'object' ? reactive(r) : r; } });
      }
      var ref = reactive(document.getElementById('dlg'));
      for (var l = ref; l && l !== document.body; l = l.parentElement) {
        Array.prototype.forEach.call(l.parentElement.children, function (a) { if (a !== l) a.setAttribute('inert', ''); });
      }
      window.out = ['page', 'layer', 'dlg'].map(function (id) {
        return id + '=' + document.getElementById(id).hasAttribute('inert');
      }).join(',');
    </script>"#);
    assert_eq!(out, "page=true,layer=false,dlg=false");
}

#[test]
fn outer_html_setter_replaces_and_tree_tops_have_no_parent_element() {
    let out = run(r#"<ul id="l"><li id="a">a</li><li id="b">b</li></ul><script>
      var a = document.getElementById('a');
      a.outerHTML = '<li class="x">1</li><li class="x">2</li>';
      var l = document.getElementById('l');
      var r = [l.children.length, l.children[0].className, l.children[1].textContent, a.parentNode === null];
      var loose = document.createElement('p'); loose.outerHTML = '<b>ignored</b>'; r.push(loose.nodeName);
      var frag = document.createDocumentFragment(); var c = document.createElement('i'); frag.appendChild(c);
      r.push(c.parentNode === frag, c.parentElement === null);
      var host = document.createElement('div'); document.body.appendChild(host);
      var sr = host.attachShadow({ mode: 'open' }); var s = document.createElement('span'); sr.appendChild(s);
      r.push(s.parentNode === sr, s.parentElement === null);
      l.appendChild(s); r.push(s.parentElement === l);
      window.out = r.join(',');
    </script>"#);
    assert_eq!(out, "3,x,2,true,P,true,true,true,true,true");
}
