//! `performance` is a real Performance with User Timing 3 and Performance Timeline 2:
//! measures between named marks, options objects, sorted entries, observers, and the
//! Resource Timing buffer methods (GitHub's navigation calls `clearResourceTimings`).
//! Also `el.hidden` reflects "until-found".

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::JsRuntime;

fn rt() -> JsRuntime {
    JsRuntime::with_dom(Rc::new(RefCell::new(parse_html("<html><body><div id='d'>x</div></body></html>"))))
}

#[test]
fn user_timing_measures_and_entries() {
    let mut rt = rt();
    let out = rt
        .eval(
            r#"
            var out = [performance instanceof Performance, performance instanceof EventTarget,
                       typeof performance.clearResourceTimings, typeof performance.setResourceTimingBufferSize,
                       PerformanceObserver.supportedEntryTypes.join('/')];
            performance.mark('a', { startTime: 10, detail: { x: 1 } });
            performance.mark('b', { startTime: 35 });
            var m = performance.measure('m', 'a', 'b');
            out.push(m.entryType, m.startTime, m.duration);
            out.push(performance.measure('m2', { start: 'a', duration: 5, detail: 7 }).duration);
            out.push(performance.measure('m3', { start: 'a', end: 'b' }).duration);
            out.push(performance.measure('m4', { end: 'b', duration: 20 }).startTime);
            try { performance.measure('x', 'nope'); out.push('no'); } catch (e) { out.push(e.name); }
            try { performance.mark('navigationStart'); out.push('no'); } catch (e) { out.push(e.name); }
            try { performance.measure('y', { start: 'a' }, 'b'); out.push('no'); } catch (e) { out.push(e.name); }
            out.push(performance.getEntriesByType('mark').map(function (e) { return e.name; }).join(''));
            out.push(performance.getEntriesByName('a')[0].detail.x);
            out.push(performance.getEntriesByType('measure').map(function (e) { return e.startTime; }).join(' '));
            out.push(performance.getEntriesByType('navigation').length);
            performance.clearMarks('a');
            performance.clearResourceTimings();
            out.push(performance.getEntriesByType('mark').length);
            out.join(',');
            "#,
        )
        .unwrap();
    assert_eq!(
        out,
        "true,true,function,function,mark/measure/navigation/paint/resource,measure,10,25,5,25,15,SyntaxError,SyntaxError,TypeError,ab,1,10 10 10 15,1,1"
    );
}

#[test]
fn observers_get_entries_in_a_later_task() {
    let mut rt = rt();
    rt.eval(
        r#"
        globalThis.seen = [];
        performance.mark('early');
        var po = new PerformanceObserver(function (list, obs) {
          list.getEntries().forEach(function (e) { seen.push(e.entryType + ':' + e.name); });
          seen.push(obs === po);
        });
        po.observe({ type: 'mark', buffered: true });
        new PerformanceObserver(function (list) { seen.push('measures:' + list.getEntriesByType('measure').length); }).observe({ entryTypes: ['measure'] });
        performance.mark('late');
        performance.measure('m', 'early', 'late');
        globalThis.sync = seen.length;
        "#,
    )
    .unwrap();
    assert_eq!(rt.eval("sync").unwrap(), "0", "nothing is delivered synchronously");
    for _ in 0..3 {
        rt.step_timers(16);
    }
    assert_eq!(rt.eval("seen.join(',')").unwrap(), "mark:early,mark:late,true,measures:1");
}

#[test]
fn hidden_reflects_until_found() {
    let mut rt = rt();
    let out = rt
        .eval(
            r#"
            var d = document.getElementById('d'), r = [d.hidden];
            d.hidden = 'until-found'; r.push(d.hidden, d.getAttribute('hidden'));
            d.hidden = 'yes'; r.push(d.hidden, JSON.stringify(d.getAttribute('hidden')));
            d.hidden = false; r.push(d.hidden, d.getAttribute('hidden'));
            d.setAttribute('hidden', 'UNTIL-FOUND'); r.push(d.hidden);
            r.join(',');
            "#,
        )
        .unwrap();
    assert_eq!(out, "false,until-found,until-found,true,\"\",false,,until-found");
}
