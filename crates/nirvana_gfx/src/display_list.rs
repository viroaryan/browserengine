//! Display list definitions and painting command abstractions.

use nirvana_core::color::Rgba;
use nirvana_core::geometry::{Point, Rect};
use nirvana_layout::dimensions::EdgeSizes;

/// Individual 2D drawing command in the display list.
#[derive(Debug, Clone, PartialEq)]
pub enum DisplayCommand {
    /// Fills a solid colored rectangle (e.g. background color).
    SolidColor {
        rect: Rect,
        color: Rgba,
    },
    /// Draws borders around a rectangle with specified edge widths and color.
    Border {
        rect: Rect,
        widths: EdgeSizes,
        color: Rgba,
    },
    /// Renders a text string at a given baseline origin with specified color and font size.
    Text {
        text: String,
        origin: Point,
        color: Rgba,
        font_size: f32,
        /// Concrete face plus synthetic bold/italic flags.
        font: nirvana_font::ResolvedFont,
        /// Inter-character spacing in CSS pixels.
        letter_spacing: f32,
        /// Whether to paint a text-decoration underline.
        underline: bool,
        /// Whether this run has right-to-left base direction (`direction: rtl` / `dir="rtl"`).
        rtl: bool,
    },
    /// Draws a rounded colored rectangle.
    RoundedRect {
        rect: Rect,
        radius: nirvana_core::Radii,
        color: Rgba,
    },
    /// Draws rounded borders around a rectangle.
    RoundedBorder {
        rect: Rect,
        radius: nirvana_core::Radii,
        widths: EdgeSizes,
        color: Rgba,
    },
    /// Borders whose sides differ in colour or line style (CSS triangles and arrows,
    /// dashed, dotted, double, groove, ridge, inset and outset borders).
    StyledBorder {
        rect: Rect,
        radius: nirvana_core::Radii,
        widths: EdgeSizes,
        /// Top, right, bottom, left.
        sides: [crate::border::BorderSide; 4],
    },
    /// Draws a decoded image scaled to fit inside the specified rectangle.
    DrawImage {
        rect: Rect,
        image: std::sync::Arc<crate::image::DecodedImage>,
    },
    /// Fills a rectangle with a parsed CSS gradient.
    Gradient {
        rect: Rect,
        gradient: nirvana_css::ast::Gradient,
    },
    /// Draws a text input caret cursor (vertical bar).
    Caret {
        rect: Rect,
        color: Rgba,
    },
    /// Draws a text selection highlight rectangle.
    TextSelection {
        rect: Rect,
        color: Rgba,
    },
    /// Pushes an axis-aligned clip rectangle onto the canvas clip stack.
    PushClip {
        rect: Rect,
    },
    /// Pushes a rounded-rectangle clip mask onto the canvas clip stack (`overflow: hidden` + `border-radius`).
    PushRoundedClip {
        rect: Rect,
        radius: nirvana_core::Radii,
    },
    /// Pops the most recently pushed clip rectangle from the canvas clip stack.
    PopClip,
    /// Runs a `backdrop-filter` list on the framebuffer behind `rect` (rounded by
    /// `radius`), in CSS px.
    BackdropFilter {
        rect: Rect,
        radius: nirvana_core::Radii,
        filters: Vec<nirvana_style::effects::FilterOp>,
        /// The element's opacity: the filtered backdrop is drawn over the original at
        /// this alpha, as part of the element's own content (Filter Effects 2 §3).
        opacity: f32,
    },
    /// Applies a frosted-glass `backdrop-filter: blur(...)` to the framebuffer behind `rect`.
    BackdropBlur {
        rect: Rect,
        radius: nirvana_core::Radii,
        blur_px: f32,
    },
    /// One CSS `box-shadow` layer (CSS Backgrounds 3 §7.1): a Gaussian-blurred copy of
    /// the box. Outer shadows use the border box as `rect` and paint only outside it;
    /// inset shadows use the padding box and paint only inside it. Lengths in CSS px.
    BoxShadow {
        rect: Rect,
        radius: nirvana_core::Radii,
        offset_x: f32,
        offset_y: f32,
        blur: f32,
        spread: f32,
        color: Rgba,
        inset: bool,
    },
    /// Renders a CSS gradient tiled across `rect` at explicit `tile_w x tile_h` cell size.
    TiledGradient {
        rect: Rect,
        tile_w: f32,
        tile_h: f32,
        gradient: nirvana_css::ast::Gradient,
    },
    /// Pushes a 2D CSS transform (`translate` / `scale`) around `origin`.
    PushTransform {
        tx: f32,
        ty: f32,
        scale_x: f32,
        scale_y: f32,
        origin: Point,
    },
    /// Pops the most recently pushed 2D CSS transform.
    PopTransform,
    /// Marks the start of a viewport-fixed (unscrolled) paint region.
    FixedBegin,
    /// Marks the end of a viewport-fixed paint region.
    FixedEnd,
    /// Marks the start of a scroll-pinned `position: sticky` paint region.
    StickyBegin {
        natural_y: f32,
        sticky_top: f32,
        max_y: f32,
    },
    /// Marks the end of a `position: sticky` paint region.
    StickyEnd,
    /// Starts an offscreen compositing layer: everything up to the matching `PopLayer` is
    /// painted into it, then filtered, clipped, transformed and blended onto the page.
    PushLayer(Box<Layer>),
    /// Paints nothing: the area of `node` that takes taps and clicks, in paint order, so
    /// hit testing sees exactly what is painted on top (z-order, clips, scrolling,
    /// fixed and sticky boxes). See [`crate::hit::hit_test`].
    HitBox {
        rect: Rect,
        node: nirvana_dom::NodeId,
    },
    /// Ends the innermost compositing layer and composites it.
    PopLayer,
}

/// Effects applied when a compositing layer is composited.
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    /// The element's border box in page CSS px (filters may paint outside it).
    pub bounds: Rect,
    /// Group opacity (0..1).
    pub opacity: f32,
    pub blend: nirvana_style::values::MixBlendMode,
    pub filters: Vec<nirvana_style::effects::FilterOp>,
    /// Clip polygon in page CSS px (`clip-path`).
    pub clip: Option<Vec<(f32, f32)>>,
    /// Projective 3x3 transform (row-major) in page CSS px, or `None`.
    pub matrix: Option<[f32; 9]>,
    /// `mask-*` layers that scale the layer's coverage (CSS Masking 1 §7).
    pub mask: Option<std::sync::Arc<LayerMask>>,
}

/// One painted mask layer: its image drawn in page CSS px, and how it turns into
/// coverage and joins the layers below it.
#[derive(Debug, Clone, PartialEq)]
pub struct MaskPaint {
    pub list: DisplayList,
    /// Luminance (times alpha) rather than alpha alone.
    pub luminance: bool,
    pub composite: nirvana_style::background::MaskComposite,
}

/// The mask layers of an element, top layer first.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerMask {
    pub layers: Vec<MaskPaint>,
}

/// An ordered sequence of drawing commands representing the visual appearance of a page.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DisplayList {
    pub commands: Vec<DisplayCommand>,
}

impl DisplayList {
    /// Creates an empty `DisplayList`.
    pub fn new() -> Self {
        Self {
            commands: Vec::new(),
        }
    }

    /// Appends a new command to the display list.
    pub fn push(&mut self, command: DisplayCommand) {
        self.commands.push(command);
    }

    /// Returns the number of commands in the display list.
    pub fn len(&self) -> usize {
        self.commands.len()
    }

    /// Returns `true` if the display list contains no commands.
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }
}
