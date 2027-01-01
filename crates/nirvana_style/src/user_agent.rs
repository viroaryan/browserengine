//! Default User-Agent stylesheet according to HTML and CSS specifications.

use nirvana_css::ast::StyleSheet;
use nirvana_css::parser::parse_css;
use std::sync::OnceLock;

/// Default styles from the HTML Living Standard, §15 "Rendering", with the values
/// Chromium uses where the standard leaves them to the user agent (the default font,
/// link colours, form-control metrics, monospace sizing).
const USER_AGENT_CSS: &str = r#"
html, address, blockquote, body, center, dialog, div, figure, figcaption, footer, form,
header, hr, legend, listing, main, p, plaintext, pre, search, xmp,
article, aside, h1, h2, h3, h4, h5, h6, hgroup, nav, section,
dir, dd, dl, dt, menu, ol, ul, details, summary, fieldset, optgroup {
    display: block;
}

head, script, style, noscript, link, meta, title, template, datalist, desc,
defs, symbol, clippath, lineargradient, radialgradient, metadata, mask, option, optgroup,
source, area, track, param, base, col, colgroup, rp {
    display: none;
}

dialog:not([open]) {
    display: none;
}

dialog {
    position: absolute;
    left: 0;
    right: 0;
    width: fit-content;
    height: fit-content;
    margin: auto;
    border: solid;
    padding: 1em;
    background-color: canvas;
    color: canvastext;
}

:focus-visible {
    outline: auto 2px rgb(0, 122, 255);
}

/* The fullscreen element fills the screen (Fullscreen API §5). */
:not(:root):fullscreen {
    object-fit: contain;
    position: fixed !important;
    top: 0 !important;
    right: 0 !important;
    bottom: 0 !important;
    left: 0 !important;
    box-sizing: border-box !important;
    min-width: 0 !important;
    max-width: none !important;
    min-height: 0 !important;
    max-height: none !important;
    width: 100% !important;
    height: 100% !important;
    margin: 0 !important;
    transform: none !important;
}
iframe:fullscreen {
    border: none !important;
    padding: 0 !important;
}

dialog:modal {
    position: fixed;
    top: 0;
    bottom: 0;
    overflow: auto;
}

[popover]:not(:popover-open):not(dialog[open]) {
    display: none;
}

[popover] {
    position: fixed;
    top: 0;
    right: 0;
    bottom: 0;
    left: 0;
    width: fit-content;
    height: fit-content;
    margin: auto;
    border: solid;
    padding: 0.25em;
    overflow: auto;
    color: canvastext;
    background-color: canvas;
}

template[shadowrootmode], template[shadowroot] {
    display: contents;
}

slot {
    display: contents;
}

[hidden]:not([hidden="until-found"]):not(embed) {
    display: none;
}

/* HTML §15.3.1: a hidden="until-found" element keeps its box but not its contents, and
   find-in-page or a fragment link reveals it (Wikipedia's collapsed mobile sections). */
[hidden="until-found"]:not(embed) {
    content-visibility: hidden;
}

html {
    font-family: serif;
    font-size: 16px;
    color: canvastext;
    line-height: normal;
}

body {
    margin: 8px;
}

p, blockquote, figure, listing, plaintext, pre, xmp, dl, ol, ul, menu, dir {
    margin-top: 1em;
    margin-bottom: 1em;
}

blockquote, figure {
    margin-left: 40px;
    margin-right: 40px;
}

dd {
    margin-left: 40px;
}

ol, ul, menu, dir {
    padding-left: 40px;
}

ul ul, ul ol, ol ul, ol ol, ul menu, ol menu, menu ul, menu ol, menu menu,
ul dir, ol dir, dir ul, dir ol, dir dir, dl dl {
    margin-top: 0;
    margin-bottom: 0;
}

li {
    display: list-item;
}

ul, menu, dir {
    list-style-type: disc;
}

ol {
    list-style-type: decimal;
}

ol, ul, menu, dir {
    counter-reset: list-item;
}

ol[reversed] {
    counter-reset: reversed(list-item);
}

details > summary {
    display: list-item;
    counter-increment: list-item 0;
    list-style: disclosure-closed inside;
}

details[open] > summary {
    list-style-type: disclosure-open;
}

q::before {
    content: open-quote;
}

q::after {
    content: close-quote;
}

h1, h2, h3, h4, h5, h6 {
    font-weight: bold;
}

h1 {
    font-size: 2em;
    margin-top: 0.67em;
    margin-bottom: 0.67em;
}

h2 {
    font-size: 1.5em;
    margin-top: 0.83em;
    margin-bottom: 0.83em;
}

h3 {
    font-size: 1.17em;
    margin-top: 1em;
    margin-bottom: 1em;
}

h4 {
    margin-top: 1.33em;
    margin-bottom: 1.33em;
}

h5 {
    font-size: 0.83em;
    margin-top: 1.67em;
    margin-bottom: 1.67em;
}

h6 {
    font-size: 0.67em;
    margin-top: 2.33em;
    margin-bottom: 2.33em;
}

address, cite, dfn, em, i, var {
    font-style: italic;
}

b, strong {
    font-weight: bolder;
}

th {
    font-weight: bold;
}

pre, code, kbd, samp, tt, listing, plaintext, xmp {
    font-family: monospace;
}

pre, listing, plaintext, xmp {
    white-space: pre;
}

small, sub, sup {
    font-size: smaller;
}

big {
    font-size: larger;
}

sub {
    vertical-align: sub;
}

sup {
    vertical-align: super;
}

center {
    text-align: center;
}

center > table {
    margin-left: auto;
    margin-right: auto;
}

center table {
    text-align: left;
}

hr {
    height: 0;
    margin-top: 0.5em;
    margin-bottom: 0.5em;
    border: 1px solid #c0c0c0;
}

a[href] {
    color: linktext;
    text-decoration: underline;
}

u, ins {
    text-decoration: underline;
}

mark {
    background-color: #ffff00;
    color: #000000;
}

table {
    display: table;
    border-spacing: 2px;
    /* Chromium's html.css: a table's width includes its border, so a bordered
       `width: 100%` table fits the screen. */
    box-sizing: border-box;
}

table[rules] {
    border-collapse: collapse;
}

caption {
    display: table-caption;
    text-align: center;
}

tbody {
    display: table-row-group;
}

thead {
    display: table-header-group;
}

tfoot {
    display: table-footer-group;
}

tr {
    display: table-row;
}

td, th {
    display: table-cell;
    padding: 1px;
}

th {
    text-align: center;
}

img, svg {
    display: inline;
}

fieldset {
    margin-left: 2px;
    margin-right: 2px;
    padding: 0.35em 0.75em 0.625em 0.75em;
    border: 2px solid #c0c0c0;
}

/* Form controls: Chromium's refreshed (2020+) control look. */
input, textarea, select, button {
    font-family: Arial, sans-serif;
    font-size: 13.333px;
    font-weight: normal;
    /* System colours follow `color-scheme`, so controls turn dark on a dark page. */
    color: FieldText;
    line-height: normal;
}

input, textarea, select {
    display: inline-block;
    border: 1px solid #767676;
    border-color: ButtonBorder;
    background-color: Field;
    border-radius: 2px;
}

input, textarea {
    padding: 1px 2px;
}

input[type="hidden"] {
    display: none !important;
}

/* Checkboxes, radios and sliders draw a native widget and no box of their own. */
input[type="checkbox"], input[type="radio"] {
    border: 0;
    background-color: transparent;
    padding: 0;
    border-radius: 0;
    margin: 3px 3px 3px 4px;
    box-sizing: border-box;
}
input[type="range"] {
    border: 0;
    background-color: transparent;
    padding: 0;
    margin: 2px;
}
input[type="color"] {
    background-color: ButtonFace;
    padding: 1px 2px;
}
progress {
    display: inline-block;
    width: 10em;
    height: 1em;
    vertical-align: -0.2em;
}
meter {
    display: inline-block;
    width: 5em;
    height: 1em;
    vertical-align: -0.2em;
}

button, input[type="submit"], input[type="button"], input[type="reset"] {
    display: inline-block;
    border: 1px solid #767676;
    border-color: ButtonBorder;
    background-color: ButtonFace;
    padding: 1px 6px;
    border-radius: 2px;
    text-align: center;
}

/* Chromium sizes buttons and selects by their border box (html.css), so a
   `width: 100%` button fits its container instead of overflowing by its chrome. */
button, input[type="submit"], input[type="button"], input[type="reset"], select {
    box-sizing: border-box;
}
"#;

/// Returns the singleton User-Agent default stylesheet.
pub fn user_agent_stylesheet() -> &'static StyleSheet {
    static UA_SHEET: OnceLock<StyleSheet> = OnceLock::new();
    UA_SHEET.get_or_init(|| parse_css(USER_AGENT_CSS))
}
