//! `<dialog>` and popovers follow HTML: `showModal()` puts the dialog in the top layer
//! (so `:modal` matches), `close()` takes it out, sets `returnValue` and fires `close`
//! later; popovers show and hide with `beforetoggle`/`toggle`, auto popovers close each
//! other and on a tap outside, and `popovertarget` buttons work. Before, `showModal()`
//! only set `open`, and `showPopover()` did nothing.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::JsRuntime;

const PAGE: &str = r#"<button id=outside>x</button>
<dialog id=d><form method=dialog><input id=name><button id=ok value=yes>OK</button></form></dialog>
<dialog id=plain>p</dialog>
<div id=p1 popover>one <span id=inner>in</span></div><div id=p2 popover=auto>two</div><div id=m popover=manual>m</div>
<button id=t popovertarget=p1>toggle</button><div id=nop>no popover</div>"#;

fn page() -> JsRuntime {
    let mut rt = JsRuntime::with_dom(Rc::new(RefCell::new(parse_html(PAGE))));
    rt.set_url("https://app.example/");
    rt
}

fn eval(rt: &mut JsRuntime, code: &str) -> String {
    rt.eval(code).unwrap_or_else(|e| panic!("{code}: {e}")).trim_matches('"').to_string()
}

#[test]
fn modal_dialog_uses_the_top_layer() {
    let mut rt = page();
    eval(&mut rt, "var d = document.getElementById('d'); var log = []; d.addEventListener('close', function () { log.push('close:' + d.returnValue); });");
    assert_eq!(eval(&mut rt, "d.showModal(); [d.open, d.matches(':modal'), document.activeElement.id].join()"), "true,true,name");
    assert_eq!(eval(&mut rt, "try { d.show(); 'no' } catch (e) { e.name }"), "InvalidStateError");
    assert_eq!(eval(&mut rt, "d.showModal(); document.querySelectorAll(':modal').length"), "1");
    assert_eq!(eval(&mut rt, "d.close('done'); [d.open, d.matches(':modal'), d.returnValue, log.length].join()"), "false,false,done,0");
    rt.step_timers(16);
    assert_eq!(eval(&mut rt, "log.join()"), "close:done");
    // A non-modal dialog isn't in the top layer and can't then become modal.
    assert_eq!(
        eval(&mut rt, "var p = document.getElementById('plain'); p.show(); var r = p.matches(':modal'); try { p.showModal(); r += ',no' } catch (e) { r += ',' + e.name } r"),
        "false,InvalidStateError"
    );
    // requestClose fires a cancelable cancel first.
    assert_eq!(eval(&mut rt, "p.addEventListener('cancel', function (e) { e.preventDefault(); }); p.requestClose(); p.open"), "true");
    // method=dialog forms close their dialog with the submitter's value.
    assert_eq!(eval(&mut rt, "d.showModal(); __nirvanaDialogSubmit(d.querySelector('form'), document.getElementById('ok')); d.open + ',' + d.returnValue"), "false,yes");
}

#[test]
fn popovers_show_hide_and_light_dismiss() {
    let mut rt = page();
    eval(&mut rt, "var p1 = document.getElementById('p1'), p2 = document.getElementById('p2'), m = document.getElementById('m'); var ev = []; p1.addEventListener('beforetoggle', function (e) { ev.push('before:' + e.newState); }); p1.addEventListener('toggle', function (e) { ev.push('toggle:' + e.oldState + '>' + e.newState); });");
    assert_eq!(eval(&mut rt, "[p1.popover, m.popover, document.getElementById('nop').popover].join()"), "auto,manual,");
    assert_eq!(eval(&mut rt, "p1.showPopover(); m.showPopover(); [p1.matches(':popover-open'), ev.join()].join('|')"), "true|before:open");
    rt.step_timers(16);
    assert_eq!(eval(&mut rt, "ev.join()"), "before:open,toggle:closed>open");
    // Opening another auto popover closes the first; a manual one stays.
    assert_eq!(eval(&mut rt, "p2.showPopover(); [p1.matches(':popover-open'), p2.matches(':popover-open'), m.matches(':popover-open')].join()"), "false,true,true");
    // A tap outside closes auto popovers, a tap inside keeps them.
    eval(&mut rt, "p1.showPopover();");
    assert_eq!(eval(&mut rt, "document.getElementById('inner').dispatchEvent(new PointerEvent('pointerdown', { bubbles: true })); p1.matches(':popover-open')"), "true");
    assert_eq!(eval(&mut rt, "document.getElementById('outside').dispatchEvent(new PointerEvent('pointerdown', { bubbles: true })); [p1.matches(':popover-open'), m.matches(':popover-open')].join()"), "false,true");
    // popovertarget buttons toggle; togglePopover returns the new state; errors.
    assert_eq!(eval(&mut rt, "document.getElementById('t').click(); var a = p1.matches(':popover-open'); document.getElementById('t').click(); a + ',' + p1.matches(':popover-open')"), "true,false");
    assert_eq!(eval(&mut rt, "[m.togglePopover(), m.togglePopover(true)].join()"), "false,true");
    assert_eq!(eval(&mut rt, "try { document.getElementById('nop').showPopover(); 'no' } catch (e) { e.name }"), "NotSupportedError");
    // beforetoggle can stop it opening.
    assert_eq!(eval(&mut rt, "p2.hidePopover(); p2.addEventListener('beforetoggle', function (e) { if (e.newState === 'open') e.preventDefault(); }); p2.showPopover(); p2.matches(':popover-open')"), "false");
}
