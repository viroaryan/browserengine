use nirvana_core::arena::Id;
use nirvana_core::color::Rgba;
use nirvana_css::parser::parse_css;
use nirvana_dom::node::Node;
use nirvana_dom::DomTree;
use nirvana_html::parse_html;
use nirvana_style::compute::compute_styles;
use nirvana_style::values::{Display, Length};

fn find_first_by_tag(dom: &DomTree, root: Id<Node>, tag: &str) -> Option<Id<Node>> {
    for child in dom.children(root) {
        if dom.tag_name(child).is_some_and(|t| t.eq_ignore_ascii_case(tag)) {
            return Some(child);
        }
        if let Some(found) = find_first_by_tag(dom, child, tag) {
            return Some(found);
        }
    }
    None
}

#[test]
fn test_user_agent_default_styles() {
    let html = "<html><head></head><body><div><p>Paragraph</p><span>Span</span></div></body></html>";
    let dom = parse_html(html);
    let style_tree = compute_styles(&dom, &[]);

    let div_id = find_first_by_tag(&dom, dom.root_id(), "div").expect("div found");
    let div_style = style_tree.get_style(div_id).unwrap();
    assert_eq!(div_style.display, Display::Block);

    let p_id = find_first_by_tag(&dom, div_id, "p").expect("p found");
    let p_style = style_tree.get_style(p_id).unwrap();
    assert_eq!(p_style.display, Display::Block);

    let span_id = find_first_by_tag(&dom, div_id, "span").expect("span found");
    let span_style = style_tree.get_style(span_id).unwrap();
    assert_eq!(span_style.display, Display::Inline);

    // Head/script/style should be Display::None
    let head_id = find_first_by_tag(&dom, dom.root_id(), "head").expect("head found");
    let head_style = style_tree.get_style(head_id).unwrap();
    assert_eq!(head_style.display, Display::None);
}

#[test]
fn test_cascade_and_specificity_override() {
    let html = r#"<div id="content" class="box alert">Text</div>"#;
    let dom = parse_html(html);
    let css = r#"
        div { color: #000000; background-color: #ffffff; }
        .box { color: #0000ff; }
        #content { color: #ff0000; }
        .alert { background-color: #ffff00; }
    "#;
    let stylesheet = parse_css(css);
    let style_tree = compute_styles(&dom, &[&stylesheet]);

    let div_id = find_first_by_tag(&dom, dom.root_id(), "div").expect("div found");
    let style = style_tree.get_style(div_id).unwrap();

    // ID selector (#content) beats class (.box) and tag (div)
    assert_eq!(style.color, Rgba::new(255, 0, 0, 255));
    // Class selector (.alert) beats tag (div)
    assert_eq!(style.background_color, Rgba::new(255, 255, 0, 255));
}

#[test]
fn test_text_color_inheritance() {
    let html = r#"<div><p>Inherited Text</p></div>"#;
    let dom = parse_html(html);
    let css = "div { color: #ff0000; margin-left: 20px; }";
    let stylesheet = parse_css(css);
    let style_tree = compute_styles(&dom, &[&stylesheet]);

    let div_id = find_first_by_tag(&dom, dom.root_id(), "div").expect("div found");
    let p_id = find_first_by_tag(&dom, div_id, "p").expect("p found");

    let p_style = style_tree.get_style(p_id).unwrap();
    // Color inherits from div
    assert_eq!(p_style.color, Rgba::new(255, 0, 0, 255));
    // Margin does NOT inherit (defaults to 0px)
    assert_eq!(p_style.margin_left, Length::Px(0.0));
}

#[test]
fn test_source_order_tiebreaker() {
    let html = r#"<div class="box">Box</div>"#;
    let dom = parse_html(html);
    // Two rules with identical specificity (0, 1, 0)
    let css = r#"
        .box { color: #0000ff; }
        .box { color: #00ff00; }
    "#;
    let stylesheet = parse_css(css);
    let style_tree = compute_styles(&dom, &[&stylesheet]);

    let div_id = find_first_by_tag(&dom, dom.root_id(), "div").expect("div found");
    let style = style_tree.get_style(div_id).unwrap();

    // Later rule in source order wins
    assert_eq!(style.color, Rgba::new(0, 255, 0, 255));
}

#[test]
fn test_inline_style_overrides_id_and_class() {
    let html = r#"<div id="main" class="box" style="color: #00ff00; margin-top: 15px;">Text</div>"#;
    let dom = parse_html(html);
    let css = r#"
        #main { color: #ff0000; margin-top: 50px; }
        .box { color: #0000ff; }
    "#;
    let stylesheet = parse_css(css);
    let style_tree = compute_styles(&dom, &[&stylesheet]);

    let div_id = find_first_by_tag(&dom, dom.root_id(), "div").expect("div found");
    let style = style_tree.get_style(div_id).unwrap();

    // Inline style (#00ff00) beats ID selector (#ff0000)
    assert_eq!(style.color, Rgba::new(0, 255, 0, 255));
    assert_eq!(style.margin_top, Length::Px(15.0));
}

fn style_of(html: &str, css: &str, tag: &str) -> nirvana_style::values::ComputedValues {
    let dom = parse_html(html);
    let sheet = parse_css(css);
    let tree = compute_styles(&dom, &[&sheet]);
    let id = find_first_by_tag(&dom, dom.root_id(), tag).expect("element");
    (*tree.get_style(id).unwrap()).clone()
}

#[test]
fn unitless_line_height_inherits_as_a_factor() {
    // CSS 2 §10.8.1: the number is inherited, not the parent's computed pixels.
    let s = style_of(
        "<body><h2>Title</h2></body>",
        "body { font-size: 16px; line-height: 1.5 } h2 { font-size: 40px }",
        "h2",
    );
    assert!((s.line_height - 60.0).abs() < 0.01, "got {}", s.line_height);
}

#[test]
fn px_line_height_inherits_as_pixels() {
    let s = style_of(
        "<body><h2>Title</h2></body>",
        "body { font-size: 16px; line-height: 24px } h2 { font-size: 40px }",
        "h2",
    );
    assert!((s.line_height - 24.0).abs() < 0.01, "got {}", s.line_height);
}

#[test]
fn line_height_uses_final_font_size_whatever_the_rule_order() {
    // The line-height rule loses to nothing, but the font-size comes from a more
    // specific rule applied later in cascade order.
    let s = style_of(
        r#"<body><p class="big">x</p></body>"#,
        "p { line-height: 1.25; margin-top: 1em } p.big { font-size: 32px }",
        "p",
    );
    assert!((s.line_height - 40.0).abs() < 0.01, "got {}", s.line_height);
    assert_eq!(s.margin_top, Length::Px(32.0));
}

#[test]
fn rem_resolves_against_the_root_font_size() {
    let s = style_of(
        "<html><body><h1>x</h1></body></html>",
        "html { font-size: 62.5% } h1 { font-size: 3rem }",
        "h1",
    );
    assert!((s.font_size - 30.0).abs() < 0.01, "got {}", s.font_size);
}

#[test]
fn font_shorthand_sets_size_and_line_height_and_resets_weight() {
    let s = style_of(
        "<body><p>x</p></body>",
        "body { font-weight: bold; line-height: 3 } p { font: 1.25rem/1.4 Georgia, serif }",
        "p",
    );
    assert!((s.font_size - 20.0).abs() < 0.01, "size {}", s.font_size);
    assert!((s.line_height - 28.0).abs() < 0.01, "lh {}", s.line_height);
    assert_eq!(s.font_weight, 400);
}

#[test]
fn font_shorthand_without_line_height_resets_it_to_normal() {
    let s = style_of(
        "<body><p>x</p></body>",
        "body { line-height: 3 } p { font: italic 600 14px Arial }",
        "p",
    );
    assert_eq!(s.line_height, 0.0);
    assert_eq!(s.line_height_factor, None);
    assert_eq!(s.font_weight, 600);
    assert!(s.font_style_italic);
}

#[test]
fn bolder_and_lighter_are_relative_to_the_parent() {
    let s = style_of(
        "<body><b><span>x</span></b></body>",
        "b { font-weight: 300 } span { font-weight: bolder }",
        "span",
    );
    assert_eq!(s.font_weight, 400);
}

#[test]
fn calc_keeps_the_percentage_and_resolves_font_units() {
    use nirvana_style::values::{CalcLength, CalcOp};
    let s = style_of(
        "<html><body><div>x</div></body></html>",
        "html { font-size: 10px } div { width: calc(100% - 2rem); max-width: min(100%, 60em); font-size: 20px }",
        "div",
    );
    assert_eq!(s.width, Length::Calc(CalcLength::linear(-20.0, 100.0)));
    match s.max_width {
        Length::Calc(c) => {
            assert_eq!(c.op, CalcOp::Min);
            assert_eq!(c.resolve(500.0), 500.0);
            assert_eq!(c.resolve(5000.0), 1200.0);
        }
        other => panic!("max-width {other:?}"),
    }
}

#[test]
fn calc_without_percentages_folds_to_pixels() {
    let s = style_of(
        "<body><p>x</p></body>",
        "p { font-size: 20px; margin-top: calc(1em + 4px); padding-left: clamp(2px, 1em, 8px) }",
        "p",
    );
    assert_eq!(s.margin_top, Length::Px(24.0));
    assert_eq!(s.padding_left, Length::Px(8.0));
}

#[test]
fn calc_with_variables_keeps_percentages() {
    let s = style_of(
        "<body><div>x</div></body>",
        ":root { --gutter: 5% } div { width: calc(100% - var(--gutter) * 2) }",
        "div",
    );
    assert_eq!(s.width, Length::Percent(90.0));
}

#[test]
fn color_mix_resolves_literals_and_variables() {
    let s = style_of(
        "<body><div>x</div></body>",
        ":root { --brand: #0000ff } div { color: color-mix(in srgb, red 25%, blue); \
         background-color: color-mix(in srgb, var(--brand) 50%, white) }",
        "div",
    );
    assert_eq!(s.color, Rgba::new(64, 0, 191, 255));
    assert_eq!(s.background_color, Rgba::new(128, 128, 255, 255));
}

#[test]
fn color_mix_with_transparent_fades_alpha() {
    let s = style_of(
        "<body><div>x</div></body>",
        "div { background-color: color-mix(in oklab, #000 40%, transparent) }",
        "div",
    );
    assert_eq!(s.background_color.a, 102);
    assert_eq!((s.background_color.r, s.background_color.g, s.background_color.b), (0, 0, 0));
}

#[test]
fn color_mix_inside_a_custom_property_resolves() {
    let s = style_of(
        "<body><div>x</div></body>",
        ":root { --base: #ff0000; --soft: color-mix(in srgb, var(--base) 50%, #00ff00) } \
         div { background: var(--soft) }",
        "div",
    );
    assert_eq!(s.background_color, Rgba::new(128, 128, 0, 255));
}

#[test]
fn font_family_through_a_variable_keeps_the_whole_stack() {
    let s = style_of(
        "<body><code>x</code></body>",
        ":root { --mono: \"Source Code Pro\", Consolas, monospace } code { font-family: var(--mono) }",
        "code",
    );
    assert_eq!(&s.font_family[..], ["Source Code Pro", "Consolas", "monospace"]);
}

#[test]
fn percentage_size_attributes_on_images_become_hints() {
    let s = style_of("<body><img width='100%' height='50%'></body>", "", "img");
    assert_eq!(s.width, Length::Percent(100.0));
    assert_eq!(s.height, Length::Percent(50.0));
}

#[test]
fn reddit_defined_prevents_visibility_hidden_on_html_and_body() {
    let dom = parse_html("<html><body><div>Visible</div><x-unreg></x-unreg></body></html>");
    let sheet = parse_css(":not(:defined):not(faceplate-auto-height-animator){visibility:hidden}");
    let tree = compute_styles(&dom, &[&sheet]);
    let html = find_first_by_tag(&dom, dom.root_id(), "html").unwrap();
    let div = find_first_by_tag(&dom, dom.root_id(), "div").unwrap();
    let unreg = find_first_by_tag(&dom, dom.root_id(), "x-unreg").unwrap();
    assert!(!tree.get_style(html).unwrap().visibility_hidden);
    assert!(!tree.get_style(div).unwrap().visibility_hidden);
    assert!(tree.get_style(unreg).unwrap().visibility_hidden);
}

#[test]
fn tailwind_utilities_and_youtube_css_vars_resolve() {
    let dom = parse_html(
        r#"<html><body>
            <div class="flex">
                <input class="min-w-[0px] w-full border-1 right-10">
            </div>
            <div id="pill"></div>
        </body></html>"#,
    );
    let css = r#"
        @property --tw-border-style { syntax: "*"; inherits: false; initial-value: solid; }
        @layer theme, base, components, utilities;
        @layer theme { :root, :host { --spacing: 0.25rem; } }
        @layer base { *, ::before, ::after { border: 0 solid; } }
        @layer utilities {
            .min-w-\[0px\] { min-width: 0px; }
            .w-full { width: 100%; }
            .border-1 { border-style: var(--tw-border-style); border-width: 1px; }
            .right-10 { right: calc(var(--spacing) * 10); }
        }
        :root {
            --yt-rgb: 33, 33, 33;
            --yt-shadow: 0 2px 6px rgba(0, 0, 0, 0.25);
            --yt-border: 1px solid rgba(var(--yt-rgb), 0.5);
        }
        #pill {
            background: rgba(var(--yt-rgb), 0.1);
            box-shadow: var(--yt-shadow);
            border: var(--yt-border);
        }
    "#;
    let sheet = parse_css(css);
    let tree = compute_styles(&dom, &[&sheet]);

    let inp = find_first_by_tag(&dom, dom.root_id(), "input").unwrap();
    let inp_s = tree.get_style(inp).unwrap();
    assert_eq!(inp_s.min_width, Length::Px(0.0));
    assert_eq!(inp_s.width, Length::Percent(100.0));
    assert_eq!(inp_s.border_width, 1.0);
    assert_eq!(inp_s.right, Length::Px(40.0));

    let pill = dom
        .nodes()
        .find(|&id| dom.get_attribute(id, "id") == Some("pill"))
        .unwrap();
    let pill_s = tree.get_style(pill).unwrap();
    assert_eq!(pill_s.background_color, Rgba::new(33, 33, 33, 26));
    assert_eq!(
        pill_s.box_shadow,
        Some((0.0, 2.0, 6.0, Rgba::new(0, 0, 0, 64)))
    );
    assert_eq!(pill_s.border_width, 1.0);
    assert_eq!(pill_s.border_colors, [Some(Rgba::new(33, 33, 33, 128)); 4]);
}

#[test]
fn mask_image_from_custom_property_reaches_pseudo_elements() {
    let dom = nirvana_html::parse_html(r#"<html><body><div class=w><button class=b data-m=x>X</button></div></body></html>"#);
    let sheet = nirvana_css::parser::parse_css(
        r#".w{--ic:url(/icons/a.svg)} .b:before{content:"";background:currentcolor;mask-image:var(--ic)} .b{-webkit-mask-image:var(--ic)}"#,
    );
    let st = nirvana_style::compute::compute_styles(&dom, &[&sheet]);
    let b = dom.nodes().find(|&id| dom.get_attribute(id, "data-m").is_some()).unwrap();
    let pseudo = st.pseudo_style(b, nirvana_style::compute::PseudoKind::Before).unwrap();
    assert_eq!(pseudo.mask_image_url.as_deref(), Some("/icons/a.svg"));
    assert_eq!(st.get_style(b).unwrap().mask_image_url.as_deref(), Some("/icons/a.svg"));
    assert!(st.background_image_urls().iter().any(|u| u == "/icons/a.svg"));
}

#[test]
fn mask_shorthand_extracts_repeat_position_and_size() {
    let dom = nirvana_html::parse_html(r#"<html><body><input id="q"/><span id="s"></span></body></html>"#);
    let sheet = nirvana_css::parser::parse_css(
        "#q { mask: url(/search.svg) no-repeat 12px center / 16px 16px; }
         #s { -webkit-mask-image: url(/i.svg); -webkit-mask-repeat: no-repeat; -webkit-mask-position: center; -webkit-mask-size: contain; }",
    );
    let st = nirvana_style::compute::compute_styles(&dom, &[&sheet]);
    let q = dom.nodes().find(|&id| dom.get_attribute(id, "id") == Some("q")).unwrap();
    let qs = st.get_style(q).unwrap();
    assert_eq!(qs.mask_image_url.as_deref(), Some("/search.svg"));
    use nirvana_style::background::{BgSize, RepeatAxis, SizeAxis};
    let qm = &qs.mask.as_ref().unwrap().lists;
    assert_eq!(qm.repeats[0], (RepeatAxis::NoRepeat, RepeatAxis::NoRepeat));
    assert_eq!(qm.sizes[0], BgSize::Axes(SizeAxis::Px(16.0), SizeAxis::Px(16.0)));
    assert!((qm.positions[0].x.px - 12.0).abs() < 0.01);
    assert!((qm.positions[0].y.pct - 0.5).abs() < 0.01);

    let s = dom.nodes().find(|&id| dom.get_attribute(id, "id") == Some("s")).unwrap();
    let ss = st.get_style(s).unwrap();
    assert_eq!(ss.mask_image_url.as_deref(), Some("/i.svg"));
    let sm = &ss.mask.as_ref().unwrap().lists;
    assert_eq!(sm.repeats[0], (RepeatAxis::NoRepeat, RepeatAxis::NoRepeat));
    assert_eq!(sm.sizes[0], BgSize::Contain);
    assert!((sm.positions[0].x.pct - 0.5).abs() < 0.01);
}

#[test]
fn center_table_alignment_absolute_blockify_and_background_clip_text() {
    let dom = nirvana_html::parse_html(
        r#"<html><body>
            <center><p id="cp">hi</p><table><tr><td id="ctd">cell</td></tr></table></center>
            <div id="box"><span id="abs">x</span></div>
            <span id="grad">Progressive</span>
        </body></html>"#,
    );
    let sheet = nirvana_css::parser::parse_css(
        "#abs { position: absolute; }
         #box::before { content: ''; position: absolute; width: 40px; height: 40px; }
         #grad { background: linear-gradient(315deg, #42d392 25%, #647eff); -webkit-background-clip: text; background-clip: text; -webkit-text-fill-color: transparent; }",
    );
    let st = nirvana_style::compute::compute_styles(&dom, &[&sheet]);
    let by_id = |name: &str| dom.nodes().find(|&id| dom.get_attribute(id, "id") == Some(name)).unwrap();

    // <center> centers paragraphs but resets text-align inside nested <table>
    assert_eq!(st.get_style(by_id("cp")).unwrap().text_align, nirvana_style::values::TextAlign::Center);
    assert_eq!(st.get_style(by_id("ctd")).unwrap().text_align, nirvana_style::values::TextAlign::Left);

    // CSS 2.1 §9.7: position: absolute blockifies display: inline on both elements and ::before
    assert_eq!(st.get_style(by_id("abs")).unwrap().display, nirvana_style::values::Display::Block);
    let before = st.pseudo_style(by_id("box"), nirvana_style::compute::PseudoKind::Before).unwrap();
    assert_eq!(before.display, nirvana_style::values::Display::Block);

    // background-clip: text + transparent fill resolves to a visible gradient stop color
    let grad = st.get_style(by_id("grad")).unwrap();
    assert!(grad.background_clip_text);
    assert!(grad.painted_color().a > 0);
}

#[test]
fn svg_stop_color_resolves_css_var() {
    let dom = nirvana_html::parse_html(
        r#"<html><body><svg width="20" height="20"><defs><linearGradient id="g"><stop id="st" offset="0" stop-color="var(--brand-tint)"/></linearGradient></defs><rect width="20" height="20" fill="url(#g)"/></svg></body></html>"#,
    );
    let sheet = nirvana_css::parser::parse_css(":root { --brand-tint: #ff3366; }");
    let st = nirvana_style::compute::compute_styles(&dom, &[&sheet]);
    let stop_id = dom.nodes().find(|&id| dom.get_attribute(id, "id") == Some("st")).unwrap();
    let stop_style = st.get_style(stop_id).unwrap();
    assert_eq!(stop_style.svg_stop_color.as_deref(), Some("rgba(255,51,102,1)"));
}
