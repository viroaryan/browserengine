//! `innerText` follows the rendered text (it returned `textContent`), and the table DOM
//! (`rows`, `cells`, `insertRow`, ...) exists (`table.rows` was undefined).

use nirvana_engine::engine::NirvanaEngine;

fn page(body: &str) -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 400);
    e.load_html(
        &format!(
            "<html><head><style>.h{{display:none}} .u{{text-transform:uppercase}} .v{{visibility:hidden}}</style></head><body>{body}</body></html>"
        ),
        None,
    );
    e.render();
    e
}

fn js(e: &mut NirvanaEngine, code: &str) -> String {
    e.evaluate_js(code).unwrap().trim_matches('"').to_string()
}

/// `innerText` of `#id`, with each newline as `|` and each tab as `T`.
fn text(e: &mut NirvanaEngine, id: &str) -> String {
    js(e, &format!("document.getElementById('{id}').innerText.split('\\n').join('|').split('\\t').join('T')"))
}

#[test]
fn inner_text_drops_hidden_boxes_and_breaks_lines_like_layout() {
    let mut e = page(
        "<div id=a>\n  one<br>two<span class=h>HIDDEN</span> <span class=u>up</span>\n  <p>para</p>tail  </div>",
    );
    assert_eq!(text(&mut e, "a"), "one|two UP||para||tail");
    // textContent is unchanged: every text node, as written.
    assert_eq!(js(&mut e, "document.getElementById('a').textContent.indexOf('HIDDEN') >= 0"), "true");
}

#[test]
fn inner_text_of_pre_lists_tables_and_hidden_parts() {
    let mut e = page(
        "<pre id=p>a  b\n c</pre>\
         <div id=l><div>x</div><div>y</div></div>\
         <table id=t><tr><td>1</td><td>2</td></tr><tr><td>3</td><td>4</td></tr></table>\
         <div id=v><span class=v>gone</span>kept</div>\
         <div id=n class=h>still <b>here</b></div>",
    );
    assert_eq!(text(&mut e, "p"), "a  b| c");
    assert_eq!(text(&mut e, "l"), "x|y");
    assert_eq!(text(&mut e, "t"), "1T2|3T4");
    assert_eq!(text(&mut e, "v"), "kept");
    // An element that is not rendered gives its text content.
    assert_eq!(text(&mut e, "n"), "still here");
}

#[test]
fn inner_text_setter_turns_newlines_into_br() {
    let mut e = page("<div id=s>old</div>");
    assert_eq!(
        js(&mut e, "var s = document.getElementById('s'); s.innerText = 'a\\nb'; s.innerHTML"),
        "a<br>b"
    );
}

#[test]
fn table_rows_cells_and_editing() {
    let mut e = page(
        "<table id=t><caption>c</caption><thead><tr><th>h</th></tr></thead>\
         <tbody><tr><td>1</td><td>2</td></tr><tr><td>3</td></tr></tbody>\
         <tfoot><tr><td>f</td></tr></tfoot></table>",
    );
    let r = js(
        &mut e,
        "var t = document.getElementById('t'); [t.rows.length, t.tBodies.length, t.rows[0].cells[0].textContent,\
         t.rows[3].cells[0].textContent, t.rows[1].cells.length, t.rows[2].rowIndex, t.rows[2].sectionRowIndex,\
         t.rows[1].cells[1].cellIndex, t.caption.textContent, !!t.tHead, !!t.tFoot].join()",
    );
    assert_eq!(r, "4,1,h,f,2,2,1,1,c,true,true");
    let r = js(
        &mut e,
        "var t = document.getElementById('t'); var rows = t.rows; var tr = t.insertRow(2); tr.insertCell().textContent = 'new';\
         var n1 = rows.length; t.deleteRow(-1); var n2 = rows.length;\
         var err = ''; try { t.insertRow(99); } catch (x) { err = x.name; }\
         [n1, n2, t.rows[2].cells[0].textContent, tr.parentNode.localName, err].join()",
    );
    assert_eq!(r, "5,4,new,tbody,IndexSizeError");
    let r = js(
        &mut e,
        "var t2 = document.createElement('table'); var row = t2.insertRow(); row.insertCell(); row.insertCell(0).textContent = 'a';\
         [t2.tBodies.length, row.cells[0].textContent, row.cells.length, t2.createTHead() === t2.tHead].join()",
    );
    assert_eq!(r, "1,a,2,true");
}
