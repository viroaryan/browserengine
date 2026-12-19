//! The property database behind CSSOM: every supported longhand with its value grammar,
//! initial value and inheritance, the shorthands that expand to them, and the legacy
//! `-webkit-` aliases. `parse_longhand_value` is "parse a CSS value" for one property.

use std::collections::HashMap;
use std::sync::OnceLock;

use super::syntax::{Cv, NumKind, Tok, parse_components, trim_ws};
use super::values::{Canon, canonical, grammar, has_substitution, match_value};

/// One longhand property.
#[derive(Debug, Clone, Copy)]
pub struct Longhand {
    pub name: &'static str,
    pub grammar: &'static str,
    pub initial: &'static str,
    pub inherited: bool,
    pub canon: Canon,
}

macro_rules! line_width {
    () => {
        "<length-nonneg> | thin | medium | thick"
    };
}
macro_rules! line_style {
    () => {
        "none | hidden | dotted | dashed | solid | double | groove | ridge | inset | outset"
    };
}
macro_rules! size_kw {
    () => {
        "<length-percentage-nonneg> | min-content | max-content | fit-content | fit-content( <length-percentage-nonneg> ) | stretch | -webkit-fill-available | -webkit-min-content | -webkit-max-content | -webkit-fit-content | -moz-available | -moz-fit-content | -moz-max-content | -moz-min-content"
    };
}
macro_rules! lp_auto {
    () => {
        "<length-percentage> | auto | anchor( <any> ) | anchor-size( <any> )"
    };
}
macro_rules! self_pos {
    () => {
        "center | start | end | self-start | self-end | flex-start | flex-end | left | right"
    };
}
macro_rules! content_pos {
    () => {
        "center | start | end | flex-start | flex-end | left | right"
    };
}
macro_rules! bg_layer {
    () => {
        "<image> | none"
    };
}
macro_rules! track_size {
    () => {
        "<any>"
    };
}

const fn lh(name: &'static str, grammar: &'static str, initial: &'static str, inherited: bool) -> Longhand {
    Longhand { name, grammar, initial, inherited, canon: Canon::Standard }
}

const fn lh_names(name: &'static str, grammar: &'static str, initial: &'static str, inherited: bool) -> Longhand {
    Longhand { name, grammar, initial, inherited, canon: Canon::PreserveIdents }
}

/// All longhands, in the order `getComputedStyle` enumerates them (alphabetical).
pub static LONGHANDS: &[Longhand] = &[
    lh("accent-color", "auto | <color>", "auto", true),
    lh("align-content", concat!("normal | baseline | first baseline | last baseline | space-between | space-around | space-evenly | stretch | [ unsafe | safe ]? [ ", content_pos!(), " ]"), "normal", false),
    lh("align-items", concat!("normal | stretch | baseline | first baseline | last baseline | anchor-center | [ unsafe | safe ]? [ ", self_pos!(), " ]"), "normal", false),
    lh("align-self", concat!("auto | normal | stretch | baseline | first baseline | last baseline | anchor-center | [ unsafe | safe ]? [ ", self_pos!(), " ]"), "auto", false),
    lh("alignment-baseline", "auto | baseline | before-edge | text-before-edge | middle | central | after-edge | text-after-edge | ideographic | alphabetic | hanging | mathematical | text-top | text-bottom | top | bottom | center", "auto", false),
    lh_names("anchor-name", "none | <dashed-ident>#", "none", false),
    lh_names("anchor-scope", "none | all | <dashed-ident>#", "none", false),
    lh("animation-composition", "[ replace | add | accumulate ]#", "replace", false),
    lh("animation-delay", "<time>#", "0s", false),
    lh("animation-direction", "[ normal | reverse | alternate | alternate-reverse ]#", "normal", false),
    lh("animation-duration", "[ auto | <time-nonneg> ]#", "auto", false),
    lh("animation-fill-mode", "[ none | forwards | backwards | both ]#", "none", false),
    lh("animation-iteration-count", "[ infinite | <number-nonneg> ]#", "1", false),
    lh_names("animation-name", "[ none | <custom-ident> | <string> ]#", "none", false),
    lh("animation-play-state", "[ running | paused ]#", "running", false),
    lh_names("animation-range-end", "[ normal | <length-percentage> | <custom-ident> <length-percentage>? ]#", "normal", false),
    lh_names("animation-range-start", "[ normal | <length-percentage> | <custom-ident> <length-percentage>? ]#", "normal", false),
    lh_names("animation-timeline", "[ auto | none | <dashed-ident> | scroll( <any> ) | view( <any> ) | scroll() | view() ]#", "auto", false),
    lh("animation-timing-function", "<easing-function>#", "ease", false),
    lh("appearance", "none | auto | menulist-button | textfield | base-select | button | checkbox | radio | listbox | menulist | meter | progress-bar | push-button | searchfield | slider-horizontal | square-button | textarea | inner-spin-button | sliderthumb-horizontal", "none", false),
    lh("aspect-ratio", "auto || <ratio>", "auto", false),
    lh("backdrop-filter", "none | <filter-value-list>", "none", false),
    lh("backface-visibility", "visible | hidden", "visible", false),
    lh("background-attachment", "[ scroll | fixed | local ]#", "scroll", false),
    lh("background-blend-mode", "[ normal | multiply | screen | overlay | darken | lighten | color-dodge | color-burn | hard-light | soft-light | difference | exclusion | hue | saturation | color | luminosity ]#", "normal", false),
    lh("background-clip", "[ border-box | padding-box | content-box | text | border-area ]#", "border-box", false),
    lh("background-color", "<color>", "transparent", false),
    lh("background-image", concat!("[ ", bg_layer!(), " ]#"), "none", false),
    lh("background-origin", "[ border-box | padding-box | content-box ]#", "padding-box", false),
    lh("background-position-x", "[ center | [ left | right | x-start | x-end ] <length-percentage>? | <length-percentage> ]#", "0%", false),
    lh("background-position-y", "[ center | [ top | bottom | y-start | y-end ] <length-percentage>? | <length-percentage> ]#", "0%", false),
    lh("background-repeat", "[ repeat-x | repeat-y | [ repeat | space | round | no-repeat ]{1,2} ]#", "repeat", false),
    lh("background-size", "[ [ <length-percentage-nonneg> | auto ]{1,2} | cover | contain ]#", "auto", false),
    lh("baseline-shift", "<length-percentage> | sub | super | baseline | top | center | bottom", "0px", false),
    lh("baseline-source", "auto | first | last", "auto", false),
    lh("block-size", concat!("auto | ", size_kw!()), "auto", false),
    lh("border-block-end-color", "<color>", "currentcolor", false),
    lh("border-block-end-style", line_style!(), "none", false),
    lh("border-block-end-width", line_width!(), "medium", false),
    lh("border-block-start-color", "<color>", "currentcolor", false),
    lh("border-block-start-style", line_style!(), "none", false),
    lh("border-block-start-width", line_width!(), "medium", false),
    lh("border-bottom-color", "<color>", "currentcolor", false),
    lh("border-bottom-left-radius", "<length-percentage-nonneg>{1,2}", "0px", false),
    lh("border-bottom-right-radius", "<length-percentage-nonneg>{1,2}", "0px", false),
    lh("border-bottom-style", line_style!(), "none", false),
    lh("border-bottom-width", line_width!(), "medium", false),
    lh("border-collapse", "collapse | separate", "separate", true),
    lh("border-end-end-radius", "<length-percentage-nonneg>{1,2}", "0px", false),
    lh("border-end-start-radius", "<length-percentage-nonneg>{1,2}", "0px", false),
    lh("border-image-outset", "[ <length-nonneg> | <number-nonneg> ]{1,4}", "0", false),
    lh("border-image-repeat", "[ stretch | repeat | round | space ]{1,2}", "stretch", false),
    lh("border-image-slice", "[ <number-nonneg> | <percentage-nonneg> ]{1,4} && fill?", "100%", false),
    lh("border-image-source", "none | <image>", "none", false),
    lh("border-image-width", "[ <length-percentage-nonneg> | <number-nonneg> | auto ]{1,4}", "1", false),
    lh("border-inline-end-color", "<color>", "currentcolor", false),
    lh("border-inline-end-style", line_style!(), "none", false),
    lh("border-inline-end-width", line_width!(), "medium", false),
    lh("border-inline-start-color", "<color>", "currentcolor", false),
    lh("border-inline-start-style", line_style!(), "none", false),
    lh("border-inline-start-width", line_width!(), "medium", false),
    lh("border-left-color", "<color>", "currentcolor", false),
    lh("border-left-style", line_style!(), "none", false),
    lh("border-left-width", line_width!(), "medium", false),
    lh("border-right-color", "<color>", "currentcolor", false),
    lh("border-right-style", line_style!(), "none", false),
    lh("border-right-width", line_width!(), "medium", false),
    lh("border-spacing", "<length-nonneg>{1,2}", "0px 0px", true),
    lh("border-start-end-radius", "<length-percentage-nonneg>{1,2}", "0px", false),
    lh("border-start-start-radius", "<length-percentage-nonneg>{1,2}", "0px", false),
    lh("border-top-color", "<color>", "currentcolor", false),
    lh("border-top-left-radius", "<length-percentage-nonneg>{1,2}", "0px", false),
    lh("border-top-right-radius", "<length-percentage-nonneg>{1,2}", "0px", false),
    lh("border-top-style", line_style!(), "none", false),
    lh("border-top-width", line_width!(), "medium", false),
    lh("bottom", lp_auto!(), "auto", false),
    lh("box-decoration-break", "slice | clone", "slice", false),
    lh("box-shadow", "none | [ inset? && <length>{2,4} && <color>? ]#", "none", false),
    lh("box-sizing", "content-box | border-box", "content-box", false),
    lh("break-after", "auto | avoid | always | all | avoid-page | page | left | right | recto | verso | avoid-column | column | avoid-region | region", "auto", false),
    lh("break-before", "auto | avoid | always | all | avoid-page | page | left | right | recto | verso | avoid-column | column | avoid-region | region", "auto", false),
    lh("break-inside", "auto | avoid | avoid-page | avoid-column | avoid-region", "auto", false),
    lh("caption-side", "top | bottom", "top", true),
    lh("caret-color", "auto | <color>", "auto", true),
    lh("clear", "none | left | right | both | inline-start | inline-end", "none", false),
    lh("clip", "auto | rect( <any> )", "auto", false),
    lh("clip-path", "none | <url> | <basic-shape> [ border-box | padding-box | content-box | margin-box | fill-box | stroke-box | view-box ]? | border-box | padding-box | content-box | margin-box | fill-box | stroke-box | view-box", "none", false),
    lh("clip-rule", "nonzero | evenodd", "nonzero", true),
    lh("color", "<color>", "canvastext", true),
    lh("color-interpolation", "auto | srgb | linearrgb", "srgb", true),
    lh("color-interpolation-filters", "auto | srgb | linearrgb", "linearrgb", true),
    lh_names("color-scheme", "normal | [ light | dark | <custom-ident> ]+ && only?", "normal", true),
    lh("column-count", "auto | <integer-positive>", "auto", false),
    lh("column-fill", "auto | balance | balance-all", "balance", false),
    lh("column-gap", "normal | <length-percentage-nonneg>", "normal", false),
    lh("column-rule-color", "<color>", "currentcolor", false),
    lh("column-rule-style", line_style!(), "none", false),
    lh("column-rule-width", line_width!(), "medium", false),
    lh("column-span", "none | all", "none", false),
    lh("column-width", "auto | <length-nonneg>", "auto", false),
    lh("contain", "none | strict | content | [ [ size | inline-size ] || layout || style || paint ]", "none", false),
    lh("contain-intrinsic-block-size", "auto? [ none | <length-nonneg> ]", "none", false),
    lh("contain-intrinsic-height", "auto? [ none | <length-nonneg> ]", "none", false),
    lh("contain-intrinsic-inline-size", "auto? [ none | <length-nonneg> ]", "none", false),
    lh("contain-intrinsic-width", "auto? [ none | <length-nonneg> ]", "none", false),
    lh_names("container-name", "none | <custom-ident>+", "none", false),
    lh("container-type", "normal | [ size | inline-size ] || scroll-state | scroll-state", "normal", false),
    lh_names("content", "normal | none | [ <string> | <counter> | <attr> | <url> | <image> | open-quote | close-quote | no-open-quote | no-close-quote | counter( <any> ) | counters( <any> ) | leader( <any> ) | content( <any> ) ]+ [ / [ <string> | <counter> | <attr> ]+ ]?", "normal", false),
    lh("content-visibility", "visible | auto | hidden", "visible", false),
    lh_names("counter-increment", "none | [ <custom-ident> <integer>? ]+", "none", false),
    lh_names("counter-reset", "none | [ <custom-ident> <integer>? | reversed( <custom-ident> ) <integer>? ]+", "none", false),
    lh_names("counter-set", "none | [ <custom-ident> <integer>? ]+", "none", false),
    lh("cursor", "[ [ <url> | <image> ] [ <number> <number> ]? , ]* [ auto | default | none | context-menu | help | pointer | progress | wait | cell | crosshair | text | vertical-text | alias | copy | move | no-drop | not-allowed | grab | grabbing | e-resize | n-resize | ne-resize | nw-resize | s-resize | se-resize | sw-resize | w-resize | ew-resize | ns-resize | nesw-resize | nwse-resize | col-resize | row-resize | all-scroll | zoom-in | zoom-out | -webkit-grab | -webkit-grabbing | -webkit-zoom-in | -webkit-zoom-out ]", "auto", true),
    lh("cx", "<length-percentage>", "0px", false),
    lh("cy", "<length-percentage>", "0px", false),
    lh("d", "none | path( <string> )", "none", false),
    lh("direction", "ltr | rtl", "ltr", true),
    lh("display", "[ block | inline | run-in ] || [ flow | flow-root | table | flex | grid | ruby | math ] || list-item | contents | none | inline-block | inline-table | inline-flex | inline-grid | inline-list-item | flow-root | table-row-group | table-header-group | table-footer-group | table-row | table-cell | table-column-group | table-column | table-caption | ruby-base | ruby-text | ruby-base-container | ruby-text-container | -webkit-box | -webkit-inline-box | -webkit-flex | -webkit-inline-flex | -moz-box | -moz-inline-box", "inline", false),
    lh("dominant-baseline", "auto | text-bottom | alphabetic | ideographic | middle | central | mathematical | hanging | text-top | use-script | no-change | reset-size", "auto", true),
    lh("dynamic-range-limit", "standard | no-limit | constrained | constrained-high | dynamic-range-limit-mix( <any> )", "no-limit", true),
    lh("empty-cells", "show | hide", "show", true),
    lh("field-sizing", "fixed | content", "fixed", false),
    lh("fill", "none | <color> | <url> [ none | <color> ]? | context-fill | context-stroke", "black", true),
    lh("fill-opacity", "<number> | <percentage>", "1", true),
    lh("fill-rule", "nonzero | evenodd", "nonzero", true),
    lh("filter", "none | <filter-value-list>", "none", false),
    lh("flex-basis", concat!("auto | content | ", size_kw!()), "auto", false),
    lh("flex-direction", "row | row-reverse | column | column-reverse", "row", false),
    lh("flex-grow", "<number-nonneg>", "0", false),
    lh("flex-shrink", "<number-nonneg>", "1", false),
    lh("flex-wrap", "nowrap | wrap | wrap-reverse", "nowrap", false),
    lh("float", "none | left | right | inline-start | inline-end", "none", false),
    lh("flood-color", "<color>", "black", false),
    lh("flood-opacity", "<number> | <percentage>", "1", false),
    Longhand { name: "font-family", grammar: "[ <family-name> | <string> | <custom-ident>+ ]#", initial: "serif", inherited: true, canon: Canon::FontFamily },
    lh("font-feature-settings", "normal | [ <string> [ <integer> | on | off ]? ]#", "normal", true),
    lh("font-kerning", "auto | normal | none", "auto", true),
    lh("font-language-override", "normal | <string>", "normal", true),
    lh("font-optical-sizing", "auto | none", "auto", true),
    lh_names("font-palette", "normal | light | dark | <dashed-ident> | palette-mix( <any> )", "normal", true),
    lh("font-size", "xx-small | x-small | small | medium | large | x-large | xx-large | xxx-large | larger | smaller | <length-percentage-nonneg> | math | -webkit-xxx-large", "medium", true),
    lh("font-size-adjust", "none | [ ex-height | cap-height | ch-width | ic-width | ic-height ]? [ from-font | <number-nonneg> ]", "none", true),
    lh("font-stretch", "normal | <percentage-nonneg> | ultra-condensed | extra-condensed | condensed | semi-condensed | semi-expanded | expanded | extra-expanded | ultra-expanded", "normal", true),
    lh("font-style", "normal | italic | oblique <angle>?", "normal", true),
    lh("font-synthesis-position", "auto | none", "auto", true),
    lh("font-synthesis-small-caps", "auto | none", "auto", true),
    lh("font-synthesis-style", "auto | none | oblique-only", "auto", true),
    lh("font-synthesis-weight", "auto | none", "auto", true),
    lh_names("font-variant-alternates", "normal | [ historical-forms || stylistic( <any> ) || styleset( <any> ) || character-variant( <any> ) || swash( <any> ) || ornaments( <any> ) || annotation( <any> ) ]", "normal", true),
    lh("font-variant-caps", "normal | small-caps | all-small-caps | petite-caps | all-petite-caps | unicase | titling-caps", "normal", true),
    lh("font-variant-east-asian", "normal | [ jis78 | jis83 | jis90 | jis04 | simplified | traditional ] || [ full-width | proportional-width ] || ruby", "normal", true),
    lh("font-variant-emoji", "normal | text | emoji | unicode", "normal", true),
    lh("font-variant-ligatures", "normal | none | [ common-ligatures | no-common-ligatures ] || [ discretionary-ligatures | no-discretionary-ligatures ] || [ historical-ligatures | no-historical-ligatures ] || [ contextual | no-contextual ]", "normal", true),
    lh("font-variant-numeric", "normal | [ lining-nums | oldstyle-nums ] || [ proportional-nums | tabular-nums ] || [ diagonal-fractions | stacked-fractions ] || ordinal || slashed-zero", "normal", true),
    lh("font-variant-position", "normal | sub | super", "normal", true),
    lh("font-variation-settings", "normal | [ <string> <number> ]#", "normal", true),
    lh("font-weight", "normal | bold | bolder | lighter | <number>", "normal", true),
    lh("forced-color-adjust", "auto | none | preserve-parent-color", "auto", true),
    lh("grid-auto-columns", concat!(track_size!()), "auto", false),
    lh("grid-auto-flow", "[ row | column ] || dense", "row", false),
    lh("grid-auto-rows", concat!(track_size!()), "auto", false),
    lh_names("grid-column-end", "auto | <custom-ident> | [ <integer> && <custom-ident>? ] | [ span && [ <integer-positive> || <custom-ident> ] ]", "auto", false),
    lh_names("grid-column-start", "auto | <custom-ident> | [ <integer> && <custom-ident>? ] | [ span && [ <integer-positive> || <custom-ident> ] ]", "auto", false),
    lh_names("grid-row-end", "auto | <custom-ident> | [ <integer> && <custom-ident>? ] | [ span && [ <integer-positive> || <custom-ident> ] ]", "auto", false),
    lh_names("grid-row-start", "auto | <custom-ident> | [ <integer> && <custom-ident>? ] | [ span && [ <integer-positive> || <custom-ident> ] ]", "auto", false),
    lh("grid-template-areas", "none | <string>+", "none", false),
    lh_names("grid-template-columns", "<any>", "none", false),
    lh_names("grid-template-rows", "<any>", "none", false),
    lh("hanging-punctuation", "none | [ first || [ force-end | allow-end ] || last ]", "none", true),
    lh("height", concat!("auto | ", size_kw!()), "auto", false),
    lh("hyphenate-character", "auto | <string>", "auto", true),
    lh("hyphens", "none | manual | auto", "manual", true),
    lh("image-orientation", "from-image | none | [ <angle> || flip ]", "from-image", true),
    lh("image-rendering", "auto | smooth | high-quality | pixelated | crisp-edges | -webkit-optimize-contrast | optimizespeed | optimizequality", "auto", true),
    lh("inline-size", concat!("auto | ", size_kw!()), "auto", false),
    lh("inset-block-end", lp_auto!(), "auto", false),
    lh("inset-block-start", lp_auto!(), "auto", false),
    lh("inset-inline-end", lp_auto!(), "auto", false),
    lh("inset-inline-start", lp_auto!(), "auto", false),
    lh("interpolate-size", "numeric-only | allow-keywords", "numeric-only", true),
    lh("isolation", "auto | isolate", "auto", false),
    lh("justify-content", concat!("normal | space-between | space-around | space-evenly | stretch | [ unsafe | safe ]? [ ", content_pos!(), " ]"), "normal", false),
    lh("justify-items", concat!("normal | stretch | baseline | first baseline | last baseline | anchor-center | legacy | legacy && [ left | right | center ] | [ unsafe | safe ]? [ ", self_pos!(), " ]"), "legacy", false),
    lh("justify-self", concat!("auto | normal | stretch | baseline | first baseline | last baseline | anchor-center | [ unsafe | safe ]? [ ", self_pos!(), " ]"), "auto", false),
    lh("left", lp_auto!(), "auto", false),
    lh("letter-spacing", "normal | <length-percentage>", "normal", true),
    lh("lighting-color", "<color>", "white", false),
    lh("line-break", "auto | loose | normal | strict | anywhere", "auto", true),
    lh("line-clamp", "none | [ <integer-positive> || [ auto | no-ellipsis | <string> ] ] -webkit-legacy?", "none", false),
    lh("line-height", "normal | <number-nonneg> | <length-percentage-nonneg>", "normal", true),
    lh("list-style-image", "none | <image>", "none", true),
    lh("list-style-position", "inside | outside", "outside", true),
    lh_names("list-style-type", "<counter-style-name> | <string> | none | symbols( <any> )", "disc", true),
    lh("margin-block-end", lp_auto!(), "0px", false),
    lh("margin-block-start", lp_auto!(), "0px", false),
    lh("margin-bottom", lp_auto!(), "0px", false),
    lh("margin-inline-end", lp_auto!(), "0px", false),
    lh("margin-inline-start", lp_auto!(), "0px", false),
    lh("margin-left", lp_auto!(), "0px", false),
    lh("margin-right", lp_auto!(), "0px", false),
    lh("margin-top", lp_auto!(), "0px", false),
    lh("marker-end", "none | <url>", "none", true),
    lh("marker-mid", "none | <url>", "none", true),
    lh("marker-start", "none | <url>", "none", true),
    lh("mask-clip", "[ border-box | padding-box | content-box | fill-box | stroke-box | view-box | no-clip | text ]#", "border-box", false),
    lh("mask-composite", "[ add | subtract | intersect | exclude ]#", "add", false),
    lh("mask-image", concat!("[ ", bg_layer!(), " ]#"), "none", false),
    lh("mask-mode", "[ alpha | luminance | match-source ]#", "match-source", false),
    lh("mask-origin", "[ border-box | padding-box | content-box | fill-box | stroke-box | view-box ]#", "border-box", false),
    lh("mask-position", "<position>#", "0% 0%", false),
    lh("mask-repeat", "[ repeat-x | repeat-y | [ repeat | space | round | no-repeat ]{1,2} ]#", "repeat", false),
    lh("mask-size", "[ [ <length-percentage-nonneg> | auto ]{1,2} | cover | contain ]#", "auto", false),
    lh("mask-type", "luminance | alpha", "luminance", false),
    lh("math-depth", "auto-add | add( <integer> ) | <integer>", "0", true),
    lh("math-shift", "normal | compact", "normal", true),
    lh("math-style", "normal | compact", "normal", true),
    lh("max-block-size", concat!("none | ", size_kw!()), "none", false),
    lh("max-height", concat!("none | ", size_kw!()), "none", false),
    lh("max-inline-size", concat!("none | ", size_kw!()), "none", false),
    lh("max-width", concat!("none | ", size_kw!()), "none", false),
    lh("min-block-size", concat!("auto | ", size_kw!()), "auto", false),
    lh("min-height", concat!("auto | ", size_kw!()), "auto", false),
    lh("min-inline-size", concat!("auto | ", size_kw!()), "auto", false),
    lh("min-width", concat!("auto | ", size_kw!()), "auto", false),
    lh("mix-blend-mode", "normal | multiply | screen | overlay | darken | lighten | color-dodge | color-burn | hard-light | soft-light | difference | exclusion | hue | saturation | color | luminosity | plus-darker | plus-lighter", "normal", false),
    lh("object-fit", "fill | contain | cover | none | scale-down", "fill", false),
    lh("object-position", "<position>", "50% 50%", false),
    lh("object-view-box", "none | <basic-shape>", "none", false),
    lh("offset-anchor", "auto | <position>", "auto", false),
    lh("offset-distance", "<length-percentage>", "0px", false),
    lh("offset-path", "none | <any>", "none", false),
    lh("offset-position", "normal | auto | <position>", "normal", false),
    lh("offset-rotate", "[ auto | reverse ] || <angle>", "auto", false),
    lh("opacity", "<number> | <percentage>", "1", false),
    lh("order", "<integer>", "0", false),
    lh("orphans", "<integer-positive>", "2", true),
    lh("outline-color", "auto | <color>", "auto", false),
    lh("outline-offset", "<length>", "0px", false),
    lh("outline-style", "auto | none | dotted | dashed | solid | double | groove | ridge | inset | outset", "none", false),
    lh("outline-width", line_width!(), "medium", false),
    lh("overflow-anchor", "auto | none", "auto", false),
    lh("overflow-block", "visible | hidden | clip | scroll | auto", "visible", false),
    lh("overflow-clip-margin", "<visual-box> || <length-nonneg>", "0px", false),
    lh("overflow-inline", "visible | hidden | clip | scroll | auto", "visible", false),
    lh("overflow-wrap", "normal | break-word | anywhere", "normal", true),
    lh("overflow-x", "visible | hidden | clip | scroll | auto | overlay | -webkit-paged-x | -webkit-paged-y", "visible", false),
    lh("overflow-y", "visible | hidden | clip | scroll | auto | overlay | -webkit-paged-x | -webkit-paged-y", "visible", false),
    lh("overlay", "none | auto", "none", false),
    lh("overscroll-behavior-block", "contain | none | auto", "auto", false),
    lh("overscroll-behavior-inline", "contain | none | auto", "auto", false),
    lh("overscroll-behavior-x", "contain | none | auto", "auto", false),
    lh("overscroll-behavior-y", "contain | none | auto", "auto", false),
    lh("padding-block-end", "<length-percentage-nonneg>", "0px", false),
    lh("padding-block-start", "<length-percentage-nonneg>", "0px", false),
    lh("padding-bottom", "<length-percentage-nonneg>", "0px", false),
    lh("padding-inline-end", "<length-percentage-nonneg>", "0px", false),
    lh("padding-inline-start", "<length-percentage-nonneg>", "0px", false),
    lh("padding-left", "<length-percentage-nonneg>", "0px", false),
    lh("padding-right", "<length-percentage-nonneg>", "0px", false),
    lh("padding-top", "<length-percentage-nonneg>", "0px", false),
    lh_names("page", "auto | <custom-ident>", "auto", false),
    lh("paint-order", "normal | [ fill || stroke || markers ]", "normal", true),
    lh("perspective", "none | <length-nonneg>", "none", false),
    lh("perspective-origin", "<position>", "50% 50%", false),
    lh("pointer-events", "auto | bounding-box | visiblepainted | visiblefill | visiblestroke | visible | painted | fill | stroke | all | none", "auto", true),
    lh("position", "static | relative | absolute | sticky | fixed | -webkit-sticky", "static", false),
    lh_names("position-anchor", "auto | <dashed-ident>", "auto", false),
    lh_names("position-area", "none | <custom-ident>{1,2}", "none", false),
    lh_names("position-try-fallbacks", "none | <any>", "none", false),
    lh("position-try-order", "normal | most-width | most-height | most-block-size | most-inline-size", "normal", false),
    lh("position-visibility", "always | [ anchors-valid || anchors-visible || no-overflow ]", "anchors-visible", false),
    lh("print-color-adjust", "economy | exact", "economy", true),
    lh("quotes", "auto | none | [ <string> <string> ]+", "auto", true),
    lh("r", "<length-percentage>", "0px", false),
    lh("resize", "none | both | horizontal | vertical | block | inline", "none", false),
    lh("right", lp_auto!(), "auto", false),
    lh("rotate", "none | <angle> | [ x | y | z | <number>{3} ] && <angle>", "none", false),
    lh("row-gap", "normal | <length-percentage-nonneg>", "normal", false),
    lh("ruby-align", "start | center | space-between | space-around", "space-around", true),
    lh("ruby-position", "[ alternate || [ over | under ] ] | inter-character", "alternate", true),
    lh("rx", "auto | <length-percentage>", "auto", false),
    lh("ry", "auto | <length-percentage>", "auto", false),
    lh("scale", "none | [ <number> | <percentage> ]{1,3}", "none", false),
    lh("scroll-behavior", "auto | smooth", "auto", false),
    lh("scroll-margin-block-end", "<length>", "0px", false),
    lh("scroll-margin-block-start", "<length>", "0px", false),
    lh("scroll-margin-bottom", "<length>", "0px", false),
    lh("scroll-margin-inline-end", "<length>", "0px", false),
    lh("scroll-margin-inline-start", "<length>", "0px", false),
    lh("scroll-margin-left", "<length>", "0px", false),
    lh("scroll-margin-right", "<length>", "0px", false),
    lh("scroll-margin-top", "<length>", "0px", false),
    lh("scroll-padding-block-end", "auto | <length-percentage-nonneg>", "auto", false),
    lh("scroll-padding-block-start", "auto | <length-percentage-nonneg>", "auto", false),
    lh("scroll-padding-bottom", "auto | <length-percentage-nonneg>", "auto", false),
    lh("scroll-padding-inline-end", "auto | <length-percentage-nonneg>", "auto", false),
    lh("scroll-padding-inline-start", "auto | <length-percentage-nonneg>", "auto", false),
    lh("scroll-padding-left", "auto | <length-percentage-nonneg>", "auto", false),
    lh("scroll-padding-right", "auto | <length-percentage-nonneg>", "auto", false),
    lh("scroll-padding-top", "auto | <length-percentage-nonneg>", "auto", false),
    lh("scroll-snap-align", "[ none | start | end | center ]{1,2}", "none", false),
    lh("scroll-snap-stop", "normal | always", "normal", false),
    lh("scroll-snap-type", "none | [ x | y | block | inline | both ] [ mandatory | proximity ]?", "none", false),
    lh_names("scroll-timeline-axis", "[ block | inline | x | y ]#", "block", false),
    lh_names("scroll-timeline-name", "[ none | <dashed-ident> ]#", "none", false),
    lh("scrollbar-color", "auto | <color>{2}", "auto", true),
    lh("scrollbar-gutter", "auto | stable && both-edges?", "auto", false),
    lh("scrollbar-width", "auto | thin | none", "auto", false),
    lh("shape-image-threshold", "<number> | <percentage>", "0", false),
    lh("shape-margin", "<length-percentage-nonneg>", "0px", false),
    lh("shape-outside", "none | [ <basic-shape> || [ margin-box | border-box | padding-box | content-box ] ] | <image>", "none", false),
    lh("shape-rendering", "auto | optimizespeed | crispedges | geometricprecision", "auto", true),
    lh("speak", "none | normal | spell-out", "normal", true),
    lh("stop-color", "<color>", "black", false),
    lh("stop-opacity", "<number> | <percentage>", "1", false),
    lh("stroke", "none | <color> | <url> [ none | <color> ]? | context-fill | context-stroke", "none", true),
    lh("stroke-dasharray", "none | [ <length-percentage-nonneg> | <number-nonneg> ]#", "none", true),
    lh("stroke-dashoffset", "<length-percentage> | <number>", "0px", true),
    lh("stroke-linecap", "butt | round | square", "butt", true),
    lh("stroke-linejoin", "miter | round | bevel | miter-clip | arcs", "miter", true),
    lh("stroke-miterlimit", "<number-nonneg>", "4", true),
    lh("stroke-opacity", "<number> | <percentage>", "1", true),
    lh("stroke-width", "<length-percentage-nonneg> | <number-nonneg>", "1px", true),
    lh("tab-size", "<number-nonneg> | <length-nonneg>", "8", true),
    lh("table-layout", "auto | fixed", "auto", false),
    lh("text-align", "start | end | left | right | center | justify | match-parent | -webkit-left | -webkit-right | -webkit-center | -webkit-match-parent | -moz-center", "start", true),
    lh("text-align-last", "auto | start | end | left | right | center | justify | match-parent", "auto", true),
    lh("text-anchor", "start | middle | end", "start", true),
    lh("text-autospace", "normal | no-autospace | auto | [ ideograph-alpha || ideograph-numeric || punctuation ] || [ insert | replace ]", "normal", true),
    lh("text-box-edge", "auto | [ text | cap | ex | ideographic | ideographic-ink ] [ text | alphabetic | ideographic | ideographic-ink ]?", "auto", true),
    lh("text-box-trim", "none | trim-start | trim-end | trim-both", "none", false),
    lh("text-combine-upright", "none | all | digits <integer>?", "none", true),
    lh("text-decoration-color", "<color>", "currentcolor", false),
    lh("text-decoration-line", "none | [ underline || overline || line-through || blink ] | spelling-error | grammar-error", "none", false),
    lh("text-decoration-skip-ink", "auto | none | all", "auto", true),
    lh("text-decoration-style", "solid | double | dotted | dashed | wavy", "solid", false),
    lh("text-decoration-thickness", "auto | from-font | <length-percentage>", "auto", false),
    lh("text-emphasis-color", "<color>", "currentcolor", true),
    lh("text-emphasis-position", "[ over | under ] && [ right | left ]? | auto", "over", true),
    lh("text-emphasis-style", "none | [ [ filled | open ] || [ dot | circle | double-circle | triangle | sesame ] ] | <string>", "none", true),
    lh("text-indent", "<length-percentage> && hanging? && each-line?", "0px", true),
    lh("text-orientation", "mixed | upright | sideways | sideways-right", "mixed", true),
    lh("text-overflow", "[ clip | ellipsis | <string> | fade | fade( <any> ) ]{1,2}", "clip", false),
    lh("text-rendering", "auto | optimizespeed | optimizelegibility | geometricprecision", "auto", true),
    lh("text-shadow", "none | [ <length>{2,3} && <color>? ]#", "none", true),
    lh("text-size-adjust", "none | auto | <percentage-nonneg>", "auto", true),
    lh("text-spacing-trim", "normal | space-all | space-first | trim-start | trim-both | trim-all | auto", "normal", true),
    lh("text-transform", "none | [ capitalize | uppercase | lowercase ] || full-width || full-size-kana | math-auto", "none", true),
    lh("text-underline-offset", "auto | <length-percentage>", "auto", true),
    lh("text-underline-position", "auto | from-font | [ under || [ left | right ] ]", "auto", true),
    lh("text-wrap-mode", "wrap | nowrap", "wrap", true),
    lh("text-wrap-style", "auto | balance | stable | pretty | avoid-orphans", "auto", true),
    lh("timeline-scope", "none | all | <dashed-ident>#", "none", false),
    lh("top", lp_auto!(), "auto", false),
    lh("touch-action", "auto | none | [ [ pan-x | pan-left | pan-right ] || [ pan-y | pan-up | pan-down ] || pinch-zoom ] | manipulation", "auto", false),
    lh("transform", "none | <transform-list>", "none", false),
    lh("transform-box", "content-box | border-box | fill-box | stroke-box | view-box", "view-box", false),
    lh("transform-origin", "[ left | center | right | top | bottom | <length-percentage> ] | [ [ left | center | right | <length-percentage> ] [ top | center | bottom | <length-percentage> ] <length>? ] | [ [ center | left | right ] && [ center | top | bottom ] ] <length>?", "50% 50% 0px", false),
    lh("transform-style", "flat | preserve-3d", "flat", false),
    lh("transition-behavior", "[ normal | allow-discrete ]#", "normal", false),
    lh("transition-delay", "<time>#", "0s", false),
    lh("transition-duration", "<time-nonneg>#", "0s", false),
    lh_names("transition-property", "none | [ all | <custom-ident> ]#", "all", false),
    lh("transition-timing-function", "<easing-function>#", "ease", false),
    lh("translate", "none | <length-percentage> [ <length-percentage> <length>? ]?", "none", false),
    lh("unicode-bidi", "normal | embed | isolate | bidi-override | isolate-override | plaintext | -webkit-isolate | -webkit-isolate-override | -webkit-plaintext", "normal", false),
    lh("user-select", "auto | text | none | contain | all", "auto", false),
    lh("vector-effect", "none | non-scaling-stroke | non-scaling-size | non-rotation | fixed-position", "none", false),
    lh("vertical-align", "baseline | sub | super | text-top | text-bottom | middle | top | bottom | <length-percentage>", "baseline", false),
    lh_names("view-timeline-axis", "[ block | inline | x | y ]#", "block", false),
    lh_names("view-timeline-inset", "[ [ auto | <length-percentage> ]{1,2} ]#", "auto", false),
    lh_names("view-timeline-name", "[ none | <dashed-ident> ]#", "none", false),
    lh_names("view-transition-class", "none | <custom-ident>+", "none", false),
    lh_names("view-transition-name", "none | auto | match-element | <custom-ident>", "none", false),
    lh("visibility", "visible | hidden | collapse", "visible", true),
    lh("white-space-collapse", "collapse | discard | preserve | preserve-breaks | preserve-spaces | break-spaces", "collapse", true),
    lh("widows", "<integer-positive>", "2", true),
    lh("width", concat!("auto | ", size_kw!()), "auto", false),
    lh_names("will-change", "auto | [ scroll-position | contents | <custom-ident> ]#", "auto", false),
    lh("word-break", "normal | keep-all | break-all | break-word | auto-phrase", "normal", true),
    lh("word-spacing", "normal | <length-percentage>", "0px", true),
    lh("writing-mode", "horizontal-tb | vertical-rl | vertical-lr | sideways-rl | sideways-lr | lr | lr-tb | rl | rl-tb | tb | tb-rl", "horizontal-tb", true),
    lh("x", "<length-percentage>", "0px", false),
    lh("y", "<length-percentage>", "0px", false),
    lh("z-index", "auto | <integer>", "auto", false),
    lh("zoom", "normal | reset | <number-nonneg> | <percentage-nonneg>", "1", false),
    // Legacy WebKit longhands that pages still set.
    lh("-webkit-box-align", "start | end | center | baseline | stretch", "stretch", false),
    lh("-webkit-box-decoration-break", "slice | clone", "slice", false),
    lh("-webkit-box-direction", "normal | reverse", "normal", true),
    lh("-webkit-box-flex", "<number>", "0", false),
    lh("-webkit-box-ordinal-group", "<integer-positive>", "1", false),
    lh("-webkit-box-orient", "horizontal | vertical | inline-axis | block-axis", "horizontal", false),
    lh("-webkit-box-pack", "start | end | center | justify", "start", false),
    lh("-webkit-font-smoothing", "auto | none | antialiased | subpixel-antialiased", "auto", true),
    lh("-webkit-line-clamp", "none | <integer-positive>", "none", false),
    lh("-webkit-locale", "auto | <string>", "auto", true),
    lh("-webkit-tap-highlight-color", "<color>", "rgba(0, 0, 0, 0.18)", true),
    lh("-webkit-text-fill-color", "<color>", "currentcolor", true),
    lh("-webkit-text-security", "none | disc | circle | square", "none", true),
    lh("-webkit-text-stroke-color", "<color>", "currentcolor", true),
    lh("-webkit-text-stroke-width", "<length-nonneg> | thin | medium | thick", "0px", true),
    lh("-webkit-user-drag", "auto | none | element", "auto", false),
    lh("-webkit-user-modify", "read-only | read-write | read-write-plaintext-only", "read-only", true),
];

/// How a shorthand distributes its value to its longhands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShorthandKind {
    /// `top right bottom left`, 1 to 4 values (`margin`, `border-width`).
    Box4,
    /// Two values, the second defaulting to the first (`gap`, `overflow`, `place-*`).
    Pair,
    /// Components in any order, each matched against one longhand's grammar
    /// (`outline`, `list-style`, `border-top`, `columns`, `text-decoration`).
    AnyOrder,
    /// `border`: width, style and color for all four sides, and resets border-image.
    Border,
    /// `border-radius`: up to 4 horizontal radii, optional `/` and 4 vertical.
    BorderRadius,
    /// `background-position`: a `<position>` list split into x and y lists.
    Position,
    /// `background` with comma-separated layers.
    Background,
    /// `mask` with comma-separated layers.
    Mask,
    /// `font`.
    Font,
    /// `font-variant`.
    FontVariant,
    /// `font-synthesis`.
    FontSynthesis,
    /// `flex`.
    Flex,
    /// `transition` with comma-separated items.
    Transition,
    /// `animation` with comma-separated items.
    Animation,
    /// `grid-row`/`grid-column`: `start / end`.
    GridLine,
    /// `grid-area`: up to four lines separated by `/`.
    GridArea,
    /// `grid-template` and `grid`: kept as their parts' raw text.
    GridTemplate,
    /// `white-space`.
    WhiteSpace,
    /// `text-wrap`.
    TextWrap,
    /// `container`: `name [ / type ]`.
    Container,
    /// `contain-intrinsic-size`.
    ContainIntrinsicSize,
    /// `border-image`.
    BorderImage,
    /// `text-emphasis`.
    TextEmphasis,
    /// `-webkit-text-stroke`.
    TextStroke,
    /// `scroll-timeline`, `view-timeline`.
    Timeline,
    /// `offset`.
    Offset,
    /// `page-break-*` legacy shorthands of `break-*`.
    PageBreak,
    /// `overscroll-behavior`.
    Overscroll,
    /// `position-try`.
    PositionTry,
    /// `animation-range`.
    AnimationRange,
    /// `columns`.
    Columns,
    /// `list-style`.
    ListStyle,
}

/// One shorthand.
#[derive(Debug, Clone, Copy)]
pub struct Shorthand {
    pub name: &'static str,
    pub kind: ShorthandKind,
    pub longhands: &'static [&'static str],
}

const fn sh(name: &'static str, kind: ShorthandKind, longhands: &'static [&'static str]) -> Shorthand {
    Shorthand { name, kind, longhands }
}

use ShorthandKind as K;

pub static SHORTHANDS: &[Shorthand] = &[
    sh("animation", K::Animation, &["animation-name", "animation-duration", "animation-timing-function", "animation-delay", "animation-iteration-count", "animation-direction", "animation-fill-mode", "animation-play-state", "animation-timeline", "animation-range-start", "animation-range-end", "animation-composition"]),
    sh("animation-range", K::AnimationRange, &["animation-range-start", "animation-range-end"]),
    sh("background-position", K::Position, &["background-position-x", "background-position-y"]),
    sh("background", K::Background, &["background-image", "background-position-x", "background-position-y", "background-size", "background-repeat", "background-attachment", "background-origin", "background-clip", "background-color"]),
    sh("border", K::Border, &["border-top-width", "border-right-width", "border-bottom-width", "border-left-width", "border-top-style", "border-right-style", "border-bottom-style", "border-left-style", "border-top-color", "border-right-color", "border-bottom-color", "border-left-color", "border-image-source", "border-image-slice", "border-image-width", "border-image-outset", "border-image-repeat"]),
    sh("border-block", K::Border, &["border-block-start-width", "border-block-end-width", "border-block-start-style", "border-block-end-style", "border-block-start-color", "border-block-end-color"]),
    sh("border-block-color", K::Pair, &["border-block-start-color", "border-block-end-color"]),
    sh("border-block-end", K::AnyOrder, &["border-block-end-width", "border-block-end-style", "border-block-end-color"]),
    sh("border-block-start", K::AnyOrder, &["border-block-start-width", "border-block-start-style", "border-block-start-color"]),
    sh("border-block-style", K::Pair, &["border-block-start-style", "border-block-end-style"]),
    sh("border-block-width", K::Pair, &["border-block-start-width", "border-block-end-width"]),
    sh("border-bottom", K::AnyOrder, &["border-bottom-width", "border-bottom-style", "border-bottom-color"]),
    sh("border-color", K::Box4, &["border-top-color", "border-right-color", "border-bottom-color", "border-left-color"]),
    sh("border-image", K::BorderImage, &["border-image-source", "border-image-slice", "border-image-width", "border-image-outset", "border-image-repeat"]),
    sh("border-inline", K::Border, &["border-inline-start-width", "border-inline-end-width", "border-inline-start-style", "border-inline-end-style", "border-inline-start-color", "border-inline-end-color"]),
    sh("border-inline-color", K::Pair, &["border-inline-start-color", "border-inline-end-color"]),
    sh("border-inline-end", K::AnyOrder, &["border-inline-end-width", "border-inline-end-style", "border-inline-end-color"]),
    sh("border-inline-start", K::AnyOrder, &["border-inline-start-width", "border-inline-start-style", "border-inline-start-color"]),
    sh("border-inline-style", K::Pair, &["border-inline-start-style", "border-inline-end-style"]),
    sh("border-inline-width", K::Pair, &["border-inline-start-width", "border-inline-end-width"]),
    sh("border-left", K::AnyOrder, &["border-left-width", "border-left-style", "border-left-color"]),
    sh("border-radius", K::BorderRadius, &["border-top-left-radius", "border-top-right-radius", "border-bottom-right-radius", "border-bottom-left-radius"]),
    sh("border-right", K::AnyOrder, &["border-right-width", "border-right-style", "border-right-color"]),
    sh("border-style", K::Box4, &["border-top-style", "border-right-style", "border-bottom-style", "border-left-style"]),
    sh("border-top", K::AnyOrder, &["border-top-width", "border-top-style", "border-top-color"]),
    sh("border-width", K::Box4, &["border-top-width", "border-right-width", "border-bottom-width", "border-left-width"]),
    sh("column-rule", K::AnyOrder, &["column-rule-width", "column-rule-style", "column-rule-color"]),
    sh("columns", K::Columns, &["column-width", "column-count"]),
    sh("contain-intrinsic-size", K::ContainIntrinsicSize, &["contain-intrinsic-width", "contain-intrinsic-height"]),
    sh("container", K::Container, &["container-name", "container-type"]),
    sh("flex", K::Flex, &["flex-grow", "flex-shrink", "flex-basis"]),
    sh("flex-flow", K::AnyOrder, &["flex-direction", "flex-wrap"]),
    sh("font", K::Font, &["font-style", "font-variant-caps", "font-weight", "font-stretch", "font-size", "line-height", "font-family", "font-size-adjust", "font-kerning", "font-feature-settings", "font-optical-sizing", "font-variant-alternates", "font-variant-east-asian", "font-variant-emoji", "font-variant-ligatures", "font-variant-numeric", "font-variant-position", "font-variation-settings", "font-language-override"]),
    sh("font-synthesis", K::FontSynthesis, &["font-synthesis-weight", "font-synthesis-style", "font-synthesis-small-caps", "font-synthesis-position"]),
    sh("font-variant", K::FontVariant, &["font-variant-ligatures", "font-variant-caps", "font-variant-alternates", "font-variant-numeric", "font-variant-east-asian", "font-variant-position", "font-variant-emoji"]),
    sh("gap", K::Pair, &["row-gap", "column-gap"]),
    sh("grid", K::GridTemplate, &["grid-template-rows", "grid-template-columns", "grid-template-areas", "grid-auto-rows", "grid-auto-columns", "grid-auto-flow"]),
    sh("grid-area", K::GridArea, &["grid-row-start", "grid-column-start", "grid-row-end", "grid-column-end"]),
    sh("grid-column", K::GridLine, &["grid-column-start", "grid-column-end"]),
    sh("grid-row", K::GridLine, &["grid-row-start", "grid-row-end"]),
    sh("grid-template", K::GridTemplate, &["grid-template-rows", "grid-template-columns", "grid-template-areas"]),
    sh("inset", K::Box4, &["top", "right", "bottom", "left"]),
    sh("inset-block", K::Pair, &["inset-block-start", "inset-block-end"]),
    sh("inset-inline", K::Pair, &["inset-inline-start", "inset-inline-end"]),
    sh("list-style", K::ListStyle, &["list-style-position", "list-style-image", "list-style-type"]),
    sh("margin", K::Box4, &["margin-top", "margin-right", "margin-bottom", "margin-left"]),
    sh("margin-block", K::Pair, &["margin-block-start", "margin-block-end"]),
    sh("margin-inline", K::Pair, &["margin-inline-start", "margin-inline-end"]),
    sh("mask", K::Mask, &["mask-image", "mask-position", "mask-size", "mask-repeat", "mask-origin", "mask-clip", "mask-composite", "mask-mode"]),
    sh("offset", K::Offset, &["offset-position", "offset-path", "offset-distance", "offset-rotate", "offset-anchor"]),
    sh("outline", K::AnyOrder, &["outline-width", "outline-style", "outline-color"]),
    sh("overflow", K::Pair, &["overflow-x", "overflow-y"]),
    sh("overscroll-behavior", K::Overscroll, &["overscroll-behavior-x", "overscroll-behavior-y"]),
    sh("padding", K::Box4, &["padding-top", "padding-right", "padding-bottom", "padding-left"]),
    sh("padding-block", K::Pair, &["padding-block-start", "padding-block-end"]),
    sh("padding-inline", K::Pair, &["padding-inline-start", "padding-inline-end"]),
    sh("page-break-after", K::PageBreak, &["break-after"]),
    sh("page-break-before", K::PageBreak, &["break-before"]),
    sh("page-break-inside", K::PageBreak, &["break-inside"]),
    sh("place-content", K::Pair, &["align-content", "justify-content"]),
    sh("place-items", K::Pair, &["align-items", "justify-items"]),
    sh("place-self", K::Pair, &["align-self", "justify-self"]),
    sh("position-try", K::PositionTry, &["position-try-order", "position-try-fallbacks"]),
    sh("scroll-margin", K::Box4, &["scroll-margin-top", "scroll-margin-right", "scroll-margin-bottom", "scroll-margin-left"]),
    sh("scroll-margin-block", K::Pair, &["scroll-margin-block-start", "scroll-margin-block-end"]),
    sh("scroll-margin-inline", K::Pair, &["scroll-margin-inline-start", "scroll-margin-inline-end"]),
    sh("scroll-padding", K::Box4, &["scroll-padding-top", "scroll-padding-right", "scroll-padding-bottom", "scroll-padding-left"]),
    sh("scroll-padding-block", K::Pair, &["scroll-padding-block-start", "scroll-padding-block-end"]),
    sh("scroll-padding-inline", K::Pair, &["scroll-padding-inline-start", "scroll-padding-inline-end"]),
    sh("scroll-timeline", K::Timeline, &["scroll-timeline-name", "scroll-timeline-axis"]),
    sh("text-decoration", K::AnyOrder, &["text-decoration-line", "text-decoration-thickness", "text-decoration-style", "text-decoration-color"]),
    sh("text-emphasis", K::TextEmphasis, &["text-emphasis-style", "text-emphasis-color"]),
    sh("text-wrap", K::TextWrap, &["text-wrap-mode", "text-wrap-style"]),
    sh("transition", K::Transition, &["transition-property", "transition-duration", "transition-timing-function", "transition-delay", "transition-behavior"]),
    sh("view-timeline", K::Timeline, &["view-timeline-name", "view-timeline-axis"]),
    sh("white-space", K::WhiteSpace, &["white-space-collapse", "text-wrap-mode"]),
    sh("-webkit-text-stroke", K::TextStroke, &["-webkit-text-stroke-width", "-webkit-text-stroke-color"]),
];

/// Legacy names that set another property (`word-wrap` is `overflow-wrap`).
pub static ALIASES: &[(&str, &str)] = &[
    ("word-wrap", "overflow-wrap"),
    ("grid-gap", "gap"),
    ("grid-row-gap", "row-gap"),
    ("grid-column-gap", "column-gap"),
    ("font-width", "font-stretch"),
    ("-webkit-align-content", "align-content"),
    ("-webkit-align-items", "align-items"),
    ("-webkit-align-self", "align-self"),
    ("-webkit-animation", "animation"),
    ("-webkit-animation-delay", "animation-delay"),
    ("-webkit-animation-direction", "animation-direction"),
    ("-webkit-animation-duration", "animation-duration"),
    ("-webkit-animation-fill-mode", "animation-fill-mode"),
    ("-webkit-animation-iteration-count", "animation-iteration-count"),
    ("-webkit-animation-name", "animation-name"),
    ("-webkit-animation-play-state", "animation-play-state"),
    ("-webkit-animation-timing-function", "animation-timing-function"),
    ("-webkit-appearance", "appearance"),
    ("-webkit-backface-visibility", "backface-visibility"),
    ("-webkit-background-clip", "background-clip"),
    ("-webkit-background-origin", "background-origin"),
    ("-webkit-background-size", "background-size"),
    ("-webkit-border-bottom-left-radius", "border-bottom-left-radius"),
    ("-webkit-border-bottom-right-radius", "border-bottom-right-radius"),
    ("-webkit-border-radius", "border-radius"),
    ("-webkit-border-top-left-radius", "border-top-left-radius"),
    ("-webkit-border-top-right-radius", "border-top-right-radius"),
    ("-webkit-box-shadow", "box-shadow"),
    ("-webkit-box-sizing", "box-sizing"),
    ("-webkit-clip-path", "clip-path"),
    ("-webkit-column-count", "column-count"),
    ("-webkit-column-gap", "column-gap"),
    ("-webkit-column-rule", "column-rule"),
    ("-webkit-column-span", "column-span"),
    ("-webkit-column-width", "column-width"),
    ("-webkit-columns", "columns"),
    ("-webkit-filter", "filter"),
    ("-webkit-flex", "flex"),
    ("-webkit-flex-basis", "flex-basis"),
    ("-webkit-flex-direction", "flex-direction"),
    ("-webkit-flex-flow", "flex-flow"),
    ("-webkit-flex-grow", "flex-grow"),
    ("-webkit-flex-shrink", "flex-shrink"),
    ("-webkit-flex-wrap", "flex-wrap"),
    ("-webkit-font-feature-settings", "font-feature-settings"),
    ("-webkit-hyphens", "hyphens"),
    ("-webkit-justify-content", "justify-content"),
    ("-webkit-mask", "mask"),
    ("-webkit-mask-clip", "mask-clip"),
    ("-webkit-mask-composite", "mask-composite"),
    ("-webkit-mask-image", "mask-image"),
    ("-webkit-mask-origin", "mask-origin"),
    ("-webkit-mask-position", "mask-position"),
    ("-webkit-mask-repeat", "mask-repeat"),
    ("-webkit-mask-size", "mask-size"),
    ("-webkit-order", "order"),
    ("-webkit-perspective", "perspective"),
    ("-webkit-perspective-origin", "perspective-origin"),
    ("-webkit-print-color-adjust", "print-color-adjust"),
    ("-webkit-text-combine", "text-combine-upright"),
    ("-webkit-text-emphasis", "text-emphasis"),
    ("-webkit-text-emphasis-color", "text-emphasis-color"),
    ("-webkit-text-emphasis-position", "text-emphasis-position"),
    ("-webkit-text-emphasis-style", "text-emphasis-style"),
    ("-webkit-text-orientation", "text-orientation"),
    ("-webkit-text-size-adjust", "text-size-adjust"),
    ("-webkit-transform", "transform"),
    ("-webkit-transform-origin", "transform-origin"),
    ("-webkit-transform-style", "transform-style"),
    ("-webkit-transition", "transition"),
    ("-webkit-transition-delay", "transition-delay"),
    ("-webkit-transition-duration", "transition-duration"),
    ("-webkit-transition-property", "transition-property"),
    ("-webkit-transition-timing-function", "transition-timing-function"),
    ("-webkit-user-select", "user-select"),
    ("-webkit-writing-mode", "writing-mode"),
    ("-moz-box-sizing", "box-sizing"),
    ("-moz-user-select", "user-select"),
    ("-moz-transform", "transform"),
    ("-moz-transition", "transition"),
    ("-moz-animation", "animation"),
    ("-ms-transform", "transform"),
    ("-o-transform", "transform"),
];

/// What a property name refers to.
#[derive(Debug, Clone, Copy)]
pub enum Property {
    Longhand(&'static Longhand),
    Shorthand(&'static Shorthand),
    /// `--*`: any value.
    Custom,
    /// `all`: CSS-wide keywords only, resets every longhand but `direction` and
    /// `unicode-bidi`.
    All,
}

struct Index {
    longhands: HashMap<&'static str, &'static Longhand>,
    shorthands: HashMap<&'static str, &'static Shorthand>,
    aliases: HashMap<&'static str, &'static str>,
    /// For each longhand, the shorthands that include it, longest first (CSSOM's
    /// "preferred order").
    owners: HashMap<&'static str, Vec<&'static Shorthand>>,
}

fn index() -> &'static Index {
    static INDEX: OnceLock<Index> = OnceLock::new();
    INDEX.get_or_init(|| {
        let longhands = LONGHANDS.iter().map(|l| (l.name, l)).collect();
        let shorthands = SHORTHANDS.iter().map(|s| (s.name, s)).collect();
        let aliases = ALIASES.iter().copied().collect();
        let mut owners: HashMap<&'static str, Vec<&'static Shorthand>> = HashMap::new();
        for s in SHORTHANDS {
            for l in s.longhands {
                owners.entry(l).or_default().push(s);
            }
        }
        for list in owners.values_mut() {
            list.sort_by(|a, b| b.longhands.len().cmp(&a.longhands.len()).then(a.name.cmp(b.name)));
        }
        Index { longhands, shorthands, aliases, owners }
    })
}

/// Resolves a property name (ASCII case-insensitive except custom properties) to its
/// canonical name, following legacy aliases.
pub fn canonical_name(name: &str) -> Option<String> {
    if name.starts_with("--") {
        return Some(name.to_string());
    }
    let lower = name.to_ascii_lowercase();
    let idx = index();
    let resolved = idx.aliases.get(lower.as_str()).map_or(lower.as_str(), |a| *a);
    if lower == "all" || idx.longhands.contains_key(resolved) || idx.shorthands.contains_key(resolved) {
        Some(resolved.to_string())
    } else {
        None
    }
}

/// Looks a property up by its canonical name.
pub fn lookup(name: &str) -> Option<Property> {
    if name.starts_with("--") {
        return Some(Property::Custom);
    }
    if name == "all" {
        return Some(Property::All);
    }
    let idx = index();
    if let Some(l) = idx.longhands.get(name) {
        return Some(Property::Longhand(l));
    }
    idx.shorthands.get(name).map(|s| Property::Shorthand(s))
}

pub fn longhand(name: &str) -> Option<&'static Longhand> {
    index().longhands.get(name).copied()
}

/// Every longhand in the order `getComputedStyle` lists them (CSSOM §6.7.2): standard
/// names alphabetically, then the vendor-prefixed ones alphabetically.
pub fn computed_longhand_order() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = LONGHANDS.iter().map(|l| l.name).collect();
    names.sort_by(|a, b| a.starts_with('-').cmp(&b.starts_with('-')).then(a.cmp(b)));
    names.dedup();
    names
}

pub fn shorthand(name: &str) -> Option<&'static Shorthand> {
    index().shorthands.get(name).copied()
}

/// The shorthands containing `longhand`, largest first.
pub fn shorthands_of(longhand: &str) -> &'static [&'static Shorthand] {
    index().owners.get(longhand).map_or(&[], |v| v.as_slice())
}

/// Every longhand `all` resets.
pub fn all_longhands() -> impl Iterator<Item = &'static Longhand> {
    LONGHANDS.iter().filter(|l| l.name != "direction" && l.name != "unicode-bidi")
}

/// Whether `value` is a CSS-wide keyword.
pub fn css_wide_keyword(cvs: &[Cv]) -> Option<&'static str> {
    let items = trim_ws(cvs);
    if items.len() != 1 {
        return None;
    }
    ["initial", "inherit", "unset", "revert", "revert-layer", "revert-rule"].into_iter().find(|k| items[0].is_ident(k))
}

/// The grammar for `<counter-style-name>` and similar names that the value grammar
/// language treats as `<custom-ident>`.
fn expand_grammar(g: &'static str) -> &'static str {
    match g {
        "<counter-style-name> | <string> | none | symbols( <any> )" => "<custom-ident> | <string> | none | symbols( <any> )",
        "<visual-box> || <length-nonneg>" => "[ content-box | padding-box | border-box ] || <length-nonneg>",
        _ => g,
    }
}

/// Parses `value` for longhand `prop`: the canonical text, or `None` when invalid.
pub fn parse_longhand_value(prop: &Longhand, cvs: &[Cv]) -> Option<String> {
    let cvs = trim_ws(cvs);
    if cvs.is_empty() {
        return None;
    }
    if let Some(k) = css_wide_keyword(cvs) {
        return Some(k.to_string());
    }
    if has_substitution(cvs) {
        // Pending-substitution values keep their text and are checked at computed time.
        return Some(super::syntax::serialize_cvs(cvs));
    }
    let g = grammar(expand_grammar(prop.grammar));
    let items: Vec<&Cv> = cvs.iter().filter(|c| !c.is_ws()).collect();
    if !match_value(g, &items) {
        return None;
    }
    // A unitless zero that the grammar can only read as a length serializes as `0px`
    // (it could be a number if a non-zero integer in its place still matches).
    let zero_slots: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, c)| matches!(c, Cv::Token(Tok::Number { value, .. }) if *value == 0.0))
        .map(|(k, _)| k)
        .collect();
    if zero_slots.is_empty() {
        return Some(canonical(cvs, prop.canon));
    }
    let two = Cv::Token(Tok::Number { value: 2.0, kind: NumKind::Integer, signed: false });
    let px_zero = Cv::Token(Tok::Dimension { value: 0.0, kind: NumKind::Integer, unit: "px".into(), signed: false });
    let mut fixed: Vec<Cv> = Vec::with_capacity(items.len());
    for (k, c) in items.iter().enumerate() {
        if zero_slots.contains(&k) {
            let mut probe = items.clone();
            probe[k] = &two;
            if !match_value(g, &probe) {
                fixed.push(px_zero.clone());
                continue;
            }
        }
        fixed.push((*c).clone());
    }
    Some(canonical(&fixed, prop.canon))
}

/// Parses a longhand value given as text.
pub fn parse_longhand_text(name: &str, text: &str) -> Option<String> {
    let l = longhand(name)?;
    parse_longhand_value(l, &parse_components(text))
}

/// Whether `name` is a property this engine knows (for `CSS.supports` and the
/// `CSSStyleDeclaration` named properties).
pub fn is_known(name: &str) -> bool {
    canonical_name(name).is_some()
}

/// `camelCase` attribute name (CSSOM §6.7.1 "CSS property to IDL attribute").
pub fn idl_attribute(name: &str) -> String {
    let mut out = String::new();
    let mut upper = false;
    let name = name.strip_prefix('-').map_or(name.to_string(), |rest| {
        // `-webkit-foo` reads `webkitFoo` (lowercase first letter).
        rest.to_string()
    });
    for c in name.chars() {
        if c == '-' {
            upper = true;
        } else if upper {
            out.push(c.to_ascii_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// Every name `CSSStyleDeclaration` exposes as an attribute: the property, its
/// camelCase form, and the `webkit`-cased form of `-webkit-` names.
pub fn all_idl_names() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut push = |prop: &str| {
        out.push((prop.to_string(), prop.to_string()));
        let camel = idl_attribute(prop);
        if camel != prop {
            out.push((camel, prop.to_string()));
        }
        if let Some(rest) = prop.strip_prefix("-webkit-") {
            let mut w = String::from("Webkit");
            w.push_str(&idl_attribute(rest).chars().enumerate().map(|(i, c)| if i == 0 { c.to_ascii_uppercase() } else { c }).collect::<String>());
            out.push((w, prop.to_string()));
        }
    };
    for l in LONGHANDS {
        push(l.name);
    }
    for s in SHORTHANDS {
        push(s.name);
    }
    for (alias, _) in ALIASES {
        push(alias);
    }
    push("all");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_sorted_and_unique() {
        let mut names: Vec<&str> = LONGHANDS.iter().map(|l| l.name).collect();
        let n = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), n, "duplicate longhand");
        for s in SHORTHANDS {
            for l in s.longhands {
                assert!(longhand(l).is_some(), "{} lists unknown longhand {l}", s.name);
            }
        }
        for (alias, target) in ALIASES {
            assert!(lookup(target).is_some(), "alias {alias} points to unknown {target}");
        }
    }

    #[test]
    fn every_initial_value_parses() {
        for l in LONGHANDS {
            assert!(parse_longhand_text(l.name, l.initial).is_some(), "initial value of {} ({}) does not parse", l.name, l.initial);
        }
    }

    #[test]
    fn values_validate_and_canonicalize() {
        assert_eq!(parse_longhand_text("width", "10PX").as_deref(), Some("10px"));
        assert_eq!(parse_longhand_text("width", "red"), None);
        assert_eq!(parse_longhand_text("width", "-1px"), None);
        assert_eq!(parse_longhand_text("margin-top", "-1px").as_deref(), Some("-1px"));
        assert_eq!(parse_longhand_text("color", "#FFF").as_deref(), Some("rgb(255, 255, 255)"));
        assert_eq!(parse_longhand_text("line-height", "-0").as_deref(), Some("0"));
        assert_eq!(parse_longhand_text("animation-name", "Foo, bar").as_deref(), Some("Foo, bar"));
        assert_eq!(parse_longhand_text("display", "INLINE-BLOCK").as_deref(), Some("inline-block"));
        assert_eq!(parse_longhand_text("display", "block flow").as_deref(), Some("block flow"));
        assert_eq!(parse_longhand_text("z-index", "1.5"), None);
        assert_eq!(parse_longhand_text("width", "var(--x)").as_deref(), Some("var(--x)"));
        assert_eq!(parse_longhand_text("width", "inherit").as_deref(), Some("inherit"));
                assert_eq!(parse_longhand_text("transform", "translate(1px) rotate(2deg)").as_deref(), Some("translate(1px) rotate(2deg)"));
    }

    #[test]
    fn names_resolve() {
        assert_eq!(canonical_name("WORD-WRAP").as_deref(), Some("overflow-wrap"));
        assert_eq!(canonical_name("--Foo").as_deref(), Some("--Foo"));
        assert_eq!(canonical_name("bogus"), None);
        assert_eq!(idl_attribute("background-color"), "backgroundColor");
        assert_eq!(idl_attribute("-webkit-line-clamp"), "webkitLineClamp");
        assert!(matches!(lookup("margin"), Some(Property::Shorthand(_))));
        assert_eq!(shorthands_of("border-top-width")[0].name, "border");
    }
}

#[cfg(test)]
mod order_tests {
    use super::*;

    #[test]
    fn computed_order_puts_prefixed_names_last() {
        let names = computed_longhand_order();
        assert!(names.len() > 100);
        let first_prefixed = names.iter().position(|n| n.starts_with('-')).unwrap_or(names.len());
        assert!(names[first_prefixed..].iter().all(|n| n.starts_with('-')));
        assert!(names[..first_prefixed].windows(2).all(|w| w[0] < w[1]));
        assert!(names.contains(&"color") && !names.contains(&"margin"));
    }
}
