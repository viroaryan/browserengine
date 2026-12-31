//! Page-load benchmark: `cargo run --release -p nirvana_android --example load_bench`
//! (add `--features mimalloc` to compare allocators). Synthetic news/shop page with
//! 1,200 CSS rules, ~4,800 elements and a small script; new engine per run.

use nirvana_engine::engine::NirvanaEngine;
fn main() {
    let props = [
        "display:flex",
        "flex-direction:column",
        "align-items:center",
        "justify-content:space-between",
        "margin:4px 8px",
        "padding:6px",
        "color:#333",
        "background:#fff",
        "border:1px solid #ddd",
        "border-radius:6px",
        "font-size:14px",
        "font-weight:600",
        "line-height:1.4",
        "text-align:left",
        "width:100%",
        "max-width:320px",
        "height:auto",
        "position:relative",
        "top:0",
        "left:0",
        "z-index:2",
        "opacity:.9",
        "overflow:hidden",
        "box-shadow:0 1px 2px rgba(0,0,0,.2)",
        "transition:opacity .2s",
        "transform:translateX(0)",
        "gap:8px",
        "grid-template-columns:repeat(3,1fr)",
        "white-space:nowrap",
        "text-overflow:ellipsis",
        "cursor:pointer",
        "letter-spacing:.2px",
        "box-sizing:border-box",
        "flex:1 1 auto",
        "order:2",
        "filter:none",
        "visibility:visible",
    ];
    let mut css = String::new();
    for i in 0..600 {
        css.push_str(&format!(".c{} {{", i));
        for k in 0..6 {
            css.push_str(props[(i * 7 + k * 5) % props.len()]);
            css.push(';');
        }
        css.push_str("}\n");
        css.push_str(&format!(
            ".w{} > .c{} {{{};{}}}\n",
            i % 50,
            i,
            props[i % props.len()],
            props[(i + 3) % props.len()]
        ));
    }
    let mut html = String::from("<html><body>");
    for card in 0..40 {
        html.push_str(&format!("<div class='w{} c{}'>", card % 50, card));
        for n in 0..60 {
            html.push_str(&format!(
                "<div class='c{} c{} c{}'><span class='c{}'>t</span></div>",
                (card * 61 + n) % 600,
                (n * 13) % 600,
                (n * 29 + card) % 600,
                (n * 7) % 600
            ));
        }
        html.push_str("</div>");
    }
    html.push_str("</body></html>");
    let script = "<script>var a=[];for(var i=0;i<20000;i++){a.push({i:i,s:'x'+i});}document.body.setAttribute('data-n', a.length);</script>";
    let html = html.replace("</body>", &format!("{script}</body>"));
    let mut best = f64::MAX;
    let mut sum = 0.0;
    let runs = 10;
    for r in 0..runs + 1 {
        let t = std::time::Instant::now();
        let mut engine = NirvanaEngine::new(412, 915);
        engine.load_html(&html, Some(&css));
        engine.render();
        drop(engine);
        let ms = t.elapsed().as_secs_f64() * 1e3;
        if r > 0 {
            best = best.min(ms);
            sum += ms;
        }
    }
    println!(
        "load+render+teardown best {best:.1} ms mean {:.1} ms",
        sum / runs as f64
    );
}
