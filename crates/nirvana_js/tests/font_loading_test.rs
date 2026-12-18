//! Script-level tests for CSS Font Loading: `FontFace`, `document.fonts`
//! (`FontFaceSet`), `FontFaceSetLoadEvent`, and the font registry they feed.

use nirvana_dom::DomTree;
use nirvana_js::runtime::JsRuntime;
use std::cell::RefCell;
use std::rc::Rc;

/// A runtime bound to an empty `<html><head></head><body></body></html>` document.
fn page() -> JsRuntime {
    let dom = Rc::new(RefCell::new(DomTree::new()));
    let root = dom.borrow().root_id();
    let html = dom.borrow_mut().create_element("html");
    let head = dom.borrow_mut().create_element("head");
    let body = dom.borrow_mut().create_element("body");
    let _ = dom.borrow_mut().append_child(root, html);
    let _ = dom.borrow_mut().append_child(html, head);
    let _ = dom.borrow_mut().append_child(html, body);
    let mut rt = JsRuntime::new();
    rt.bind_dom(dom).expect("bind_dom");
    rt
}

/// Puts the engine's bundled font into the page as `globalThis.__fontBytes`.
fn give_font_bytes(rt: &mut JsRuntime) {
    let vm = rt.vm_mut();
    let buf = priti12::typed_array::new_array_buffer(vm, nirvana_font::DEFAULT_FONT_BYTES.to_vec());
    let g = priti12::Value::Object(vm.global);
    vm.set(&g, std::rc::Rc::from("__fontBytes"), buf, false).expect("set global");
}

/// Runs an async script that stores its result in `globalThis.__out`, giving timers and
/// microtasks time to settle.
fn run_async(rt: &mut JsRuntime, body: &str) -> String {
    let script = format!(
        "globalThis.__out = 'pending'; (async function () {{ try {{ {body} }} catch (e) {{ globalThis.__out = 'threw ' + e; }} }})(); 'scheduled'"
    );
    assert_eq!(rt.eval(&script).expect("script"), "scheduled");
    for _ in 0..40 {
        rt.flush_microtasks();
        rt.step_timers(16);
        if rt.eval("globalThis.__out").expect("out") != "pending" {
            break;
        }
    }
    rt.eval("globalThis.__out").expect("out")
}

#[test]
fn descriptors_parse_and_serialize_like_css() {
    let mut rt = page();
    let out = rt
        .eval(
            r#"
        const f = new FontFace('My Font', 'url(a.woff2)', {
            weight: 'bold', style: 'oblique 10deg', unicodeRange: 'U+0020-007F, U+00A?',
            featureSettings: "'liga' 1, 'smcp' off", variationSettings: "'wght' 850",
            width: 'condensed', stretch: 'expanded', display: 'swap'
        });
        const r = [f.family, f.weight, f.style, f.unicodeRange, f.featureSettings, f.variationSettings,
                   f.stretch, f.width, f.display, f.status, f.ascentOverride, f.sizeAdjust];
        let threw = '';
        try { f.weight = 'heavy'; } catch (e) { threw = e.name; }
        r.push(threw, f.weight);
        f.weight = '300 500';
        r.push(f.weight);
        r.push(new FontFace('serif', 'url(x)').family, new FontFace('inherit x', 'url(x)').family);
        r.join('|')
    "#,
        )
        .expect("eval");
    assert_eq!(
        out,
        "My Font|bold|oblique 10deg|U+20-7F, U+A0-AF|\"liga\", \"smcp\" 0|\"wght\" 850|condensed|condensed|swap|unloaded|normal|100%|SyntaxError|bold|300 500|\"serif\"|\"inherit x\""
    );
}

#[test]
fn invalid_construction_errors_the_face_without_throwing() {
    let mut rt = page();
    let out = run_async(
        &mut rt,
        r#"
        const bad = new FontFace('A', 'url(x)', { weight: 'nope' });
        const badSrc = new FontFace('A', 'url(x) format(');
        const badBuf = new FontFace('A', new Uint8Array([1, 2, 3, 4]));
        const r = [bad.status, badSrc.status, badBuf.status];
        for (const f of [bad, badSrc, badBuf]) {
            try { await f.loaded; r.push('resolved'); } catch (e) { r.push(e.name); }
        }
        r.push(badBuf.status);
        globalThis.__out = r.join('|');
    "#,
    );
    assert_eq!(out, "error|error|loading|SyntaxError|SyntaxError|SyntaxError|error");
}

#[test]
fn buffer_sources_load_register_and_report_variations() {
    let mut rt = page();
    give_font_bytes(&mut rt);
    let out = run_async(
        &mut rt,
        r#"
        const f = new FontFace('Nirvana Buffer Face', __fontBytes);
        const first = f.status;
        const same = await f.loaded;
        document.fonts.add(f);
        const r = [first, same === f, f.status, document.fonts.size, document.fonts.has(f),
                   document.fonts.check('16px "Nirvana Buffer Face"'),
                   typeof f.variations.size, f.palettes.length >= 0];
        const loaded = await document.fonts.load('16px "Nirvana Buffer Face"');
        r.push(loaded.length, loaded[0] === f);
        globalThis.__out = r.join('|');
    "#,
    );
    assert_eq!(out, "loading|true|loaded|1|true|true|number|true|1|true");
}

#[test]
fn font_face_set_is_setlike_and_checks_matching_faces() {
    let mut rt = page();
    let out = rt
        .eval(
            r#"
        const fs = document.fonts;
        const a = new FontFace('Alpha', 'url(a.woff2)');
        const b = new FontFace('Beta', 'url(b.woff2)', { weight: '700' });
        fs.add(a).add(b).add(a);
        const r = [fs.size, fs.has(a), [...fs].length, [...fs.keys()][1] === b, [...fs.entries()][0][1] === a];
        let seen = 0; fs.forEach((v, k, set) => { if (v === k && set === fs) seen++; });
        r.push(seen);
        r.push(fs.check('16px Alpha'), fs.check('16px Gamma'), fs.check('bold 16px Beta'));
        let threw = ''; try { fs.check('16px'); } catch (e) { threw = e.name; }
        r.push(threw);
        threw = ''; try { fs.check('inherit'); } catch (e) { threw = e.name; }
        r.push(threw);
        r.push(fs.delete(a), fs.delete(a), fs.size);
        fs.clear();
        r.push(fs.size, fs.status);
        threw = ''; try { new FontFaceSet([]); } catch (e) { threw = e.name; }
        r.push(threw, Object.prototype.toString.call(fs), fs instanceof EventTarget);
        r.join('|')
    "#,
        )
        .expect("eval");
    assert_eq!(out, "2|true|2|true|true|2|false|true|false|SyntaxError|SyntaxError|true|false|1|0|loaded|TypeError|[object FontFaceSet]|true");
}

#[test]
fn loading_events_fire_and_ready_settles() {
    let mut rt = page();
    give_font_bytes(&mut rt);
    let out = run_async(
        &mut rt,
        r#"
        const log = [];
        const fs = document.fonts;
        fs.onloading = () => log.push('loading');
        fs.addEventListener('loadingdone', e => log.push('done:' + e.fontfaces.length + ':' + (e instanceof FontFaceSetLoadEvent)));
        fs.onloadingerror = e => log.push('error:' + e.fontfaces.length);
        const good = new FontFace('Event Good', __fontBytes);
        const bad = new FontFace('Event Bad', new Uint8Array(32));
        fs.add(good); fs.add(bad);
        const status = fs.status;
        await fs.ready;
        log.push(status, fs.status, good.status, bad.status);
        globalThis.__out = log.join('|');
    "#,
    );
    assert_eq!(out, "loading|done:1:true|error:1|loading|loaded|loaded|error");
}

#[test]
fn css_connected_faces_come_from_style_sheets() {
    let mut rt = page();
    let out = rt
        .eval(
            r#"
        const style = document.createElement('style');
        style.textContent = "@font-face { font-family: 'Sheet Face'; src: url(sheet.woff2) format('woff2'); font-weight: 600; }"
            + "@media screen { @font-face { font-family: Other; src: local(Nope); unicode-range: U+0041; } }";
        document.head.appendChild(style);
        const faces = [...document.fonts];
        const r = [faces.length, faces[0].family, faces[0].weight, faces[1].family, faces[1].unicodeRange, faces[0].status];
        r.push(document.fonts.delete(faces[0]), document.fonts.size);
        document.fonts.clear();
        r.push(document.fonts.size);
        let threw = ''; try { document.fonts.add(faces[0]); } catch (e) { threw = 'threw'; }
        r.push(threw || 'ok');
        style.remove();
        r.push(document.fonts.size);
        r.join('|')
    "#,
        )
        .expect("eval");
    assert_eq!(out, "2|Sheet Face|600|Other|U+41|unloaded|false|2|2|ok|0");
}

#[test]
fn load_event_constructor_copies_and_freezes_its_list() {
    let mut rt = page();
    let out = rt
        .eval(
            r#"
        const f = new FontFace('X', 'url(x)');
        const list = [f];
        const e = new FontFaceSetLoadEvent('loadingdone', { fontfaces: list });
        list.push(f);
        const r = [e.type, e.fontfaces.length, Object.isFrozen(e.fontfaces), e.fontfaces === e.fontfaces,
                   new FontFaceSetLoadEvent('x').fontfaces.length];
        let threw = ''; try { new FontFaceSetLoadEvent('x', { fontfaces: [{}] }); } catch (err) { threw = err.name; }
        r.push(threw);
        r.join('|')
    "#,
        )
        .expect("eval");
    assert_eq!(out, "loadingdone|1|true|true|0|TypeError");
}

#[test]
fn renamed_faces_move_in_the_font_registry() {
    let mut rt = page();
    give_font_bytes(&mut rt);
    let out = run_async(
        &mut rt,
        r#"
        const f = new FontFace('Nirvana Rename Before', __fontBytes);
        document.fonts.add(f);
        await f.loaded;
        f.family = 'Nirvana Rename After';
        globalThis.__out = 'ok';
    "#,
    );
    assert_eq!(out, "ok");
    let reg = nirvana_font::registry();
    let after = reg.resolve(&["Nirvana Rename After".to_string()], 400, false);
    assert_eq!(after.face.family, "Nirvana Rename After", "the new family name draws the face");
    let before = reg.resolve(&["Nirvana Rename Before".to_string()], 400, false);
    assert_ne!(before.face.family, "Nirvana Rename Before", "the old family name no longer does");
}

#[test]
fn dom_exception_exists_in_every_realm() {
    let mut rt = JsRuntime::new();
    let out = rt
        .eval(
            r#"
        const e = new DOMException('m', 'SyntaxError');
        [typeof DOMException, e.name, e.code, e.message, e instanceof Error, DOMException.SYNTAX_ERR].join('|')
    "#,
        )
        .expect("eval");
    assert_eq!(out, "function|SyntaxError|12|m|true|12");
}
