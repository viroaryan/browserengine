#![forbid(unsafe_code)]
//! Direct `nirvana_gfx::DisplayList` -> Multi-Page PDF 1.7 Renderer.
//!
//! Converts Nirvana's 2D paint commands (in top-down CSS pixels) into paginated,
//! print-ready PDF 1.7 documents (in bottom-up PDF points at `72 / 96` pt/px)
//! with configurable page sizes, margins, headers/footers, clipping, transforms,
//! fonts, borders, gradients, and RGBA8 images.

use std::collections::HashMap;
use std::sync::Arc;

use nirvana_core::color::Rgba;
use nirvana_core::geometry::{Point, Rect};
use nirvana_css::ast::{Gradient, GradientKind};
use nirvana_font::ResolvedFont;
use nirvana_gfx::border::{BorderLine, BorderSide};
use nirvana_gfx::display_list::{DisplayCommand, DisplayList, Layer};
use nirvana_gfx::image::DecodedImage;
use nirvana_layout::dimensions::EdgeSizes;

use crate::writer::{
    PdfColor, PdfDocument, PdfError, PdfFont, PdfImage, PdfImageId, PdfLineCap, PdfMetadata,
    PdfPage, PdfStream, StreamEncoding,
};

// ============================================================================
// Constants & Configuration Types
// ============================================================================

/// Conversion factor from CSS pixels (96 DPI) to PDF points (72 DPI): `72.0 / 96.0 = 0.75`.
pub const CSS_PX_TO_PDF_PT: f32 = 72.0 / 96.0;

/// Conversion factor from PDF points (72 DPI) to CSS pixels (96 DPI): `96.0 / 72.0`.
pub const PDF_PT_TO_CSS_PX: f32 = 96.0 / 72.0;

/// Standard paper sizes for PDF export.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum PageSize {
    /// ISO A4: 595.28 x 841.89 pt (210 x 297 mm).
    #[default]
    A4,
    /// US Letter: 612.0 x 792.0 pt (8.5 x 11 in).
    Letter,
    /// US Legal: 612.0 x 1008.0 pt (8.5 x 14 in).
    Legal,
    /// ISO A3: 841.89 x 1190.55 pt (297 x 420 mm).
    A3,
    /// ISO A5: 419.53 x 595.28 pt (148 x 210 mm).
    A5,
    /// Custom page dimensions in PDF points.
    Custom { width_pt: f32, height_pt: f32 },
}

impl PageSize {
    /// Returns `(width_pt, height_pt)` accounting for `landscape` orientation.
    pub fn dimensions_pt(self, landscape: bool) -> (f32, f32) {
        let (w, h) = match self {
            Self::A4 => (595.28, 841.89),
            Self::Letter => (612.0, 792.0),
            Self::Legal => (612.0, 1008.0),
            Self::A3 => (841.89, 1190.55),
            Self::A5 => (419.53, 595.28),
            Self::Custom {
                width_pt,
                height_pt,
            } => (width_pt, height_pt),
        };
        if landscape { (h, w) } else { (w, h) }
    }
}

/// Page margins in PDF points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageMargins {
    pub top_pt: f32,
    pub right_pt: f32,
    pub bottom_pt: f32,
    pub left_pt: f32,
}

impl PageMargins {
    /// Default 0.5-inch (36 pt) margins on all four sides.
    pub const DEFAULT_PT: f32 = 36.0;

    /// Creates uniform margins on all four sides.
    pub const fn uniform(pt: f32) -> Self {
        Self {
            top_pt: pt,
            right_pt: pt,
            bottom_pt: pt,
            left_pt: pt,
        }
    }

    /// Zero margins (full-bleed).
    pub const fn none() -> Self {
        Self::uniform(0.0)
    }

    /// Symmetric vertical/horizontal margins.
    pub const fn symmetric(vertical_pt: f32, horizontal_pt: f32) -> Self {
        Self {
            top_pt: vertical_pt,
            right_pt: horizontal_pt,
            bottom_pt: vertical_pt,
            left_pt: horizontal_pt,
        }
    }
}

impl Default for PageMargins {
    fn default() -> Self {
        Self::uniform(Self::DEFAULT_PT)
    }
}

/// Optional running header and footer templates.
///
/// Template placeholders:
/// - `{page}`: 1-based current page number
/// - `{pages}`: total number of pages
#[derive(Debug, Clone, PartialEq)]
pub struct HeaderFooterConfig {
    pub header_left: Option<String>,
    pub header_right: Option<String>,
    pub footer_left: Option<String>,
    pub footer_right: Option<String>,
    pub font: PdfFont,
    pub font_size_pt: f32,
    pub color: PdfColor,
}

impl Default for HeaderFooterConfig {
    fn default() -> Self {
        Self {
            header_left: None,
            header_right: None,
            footer_left: None,
            footer_right: Some("Page {page} of {pages}".to_string()),
            font: PdfFont::Helvetica,
            font_size_pt: 9.0,
            color: PdfColor::rgb(0.42, 0.45, 0.50),
        }
    }
}

/// Options controlling `DisplayList` -> PDF 1.7 export.
#[derive(Debug, Clone, PartialEq)]
pub struct PdfExportOptions {
    pub page_size: PageSize,
    pub landscape: bool,
    pub margins: PageMargins,
    /// Additional scale factor applied on top of `CSS_PX_TO_PDF_PT` (default `1.0`).
    pub scale: f32,
    /// Optional page background fill (defaults to opaque white).
    pub background: Option<PdfColor>,
    /// Optional running header/footer configuration.
    pub header_footer: Option<HeaderFooterConfig>,
    /// PDF document info metadata.
    pub metadata: PdfMetadata,
    /// Stream compression/encoding mode.
    pub encoding: StreamEncoding,
    /// Safety cap on generated pages (default `500`).
    pub max_pages: usize,
    /// Links on the page, in document CSS px: each becomes a link annotation on every
    /// PDF page its rectangle reaches.
    pub links: Vec<PdfExportLink>,
}

/// A link area of the printed page: a rectangle in document CSS px and its address.
#[derive(Debug, Clone, PartialEq)]
pub struct PdfExportLink {
    pub rect: Rect,
    pub uri: String,
}

impl Default for PdfExportOptions {
    fn default() -> Self {
        Self {
            page_size: PageSize::A4,
            landscape: false,
            margins: PageMargins::default(),
            scale: 1.0,
            background: Some(PdfColor::WHITE),
            header_footer: Some(HeaderFooterConfig::default()),
            metadata: PdfMetadata::default(),
            encoding: StreamEncoding::Flate,
            max_pages: 500,
            links: Vec::new(),
        }
    }
}

/// Summary statistics returned alongside an exported [`PdfDocument`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PdfExportStats {
    pub page_count: usize,
    pub image_count: usize,
    pub command_count: usize,
}

// ============================================================================
// Public Export Functions
// ============================================================================

/// Exports a [`DisplayList`] directly into a valid multi-page PDF 1.7 byte buffer.
pub fn export_display_list_to_pdf(
    display_list: &DisplayList,
    options: &PdfExportOptions,
) -> Result<Vec<u8>, PdfError> {
    let (doc, _stats) = export_display_list_to_document(display_list, options)?;
    Ok(doc.to_bytes())
}

/// Exports a [`DisplayList`] into a [`PdfDocument`] using default A4 options.
pub fn render_display_list_to_pdf_default(display_list: &DisplayList) -> Result<Vec<u8>, PdfError> {
    export_display_list_to_pdf(display_list, &PdfExportOptions::default())
}

/// Exports a [`DisplayList`] into a structured [`PdfDocument`] and [`PdfExportStats`].
pub fn export_display_list_to_document(
    display_list: &DisplayList,
    options: &PdfExportOptions,
) -> Result<(PdfDocument, PdfExportStats), PdfError> {
    validate_options(options)?;

    let (page_w_pt, page_h_pt) = options.page_size.dimensions_pt(options.landscape);
    let content_w_pt = page_w_pt - options.margins.left_pt - options.margins.right_pt;
    let content_h_pt = page_h_pt - options.margins.top_pt - options.margins.bottom_pt;
    let px_to_pt = CSS_PX_TO_PDF_PT * options.scale;
    let page_h_px = content_h_pt / px_to_pt;

    let total_height_px = compute_display_list_height_px(display_list);
    let raw_pages = if total_height_px <= 0.0 {
        1usize
    } else {
        (total_height_px / page_h_px).ceil().max(1.0) as usize
    };
    let page_count = raw_pages.min(options.max_pages.max(1));

    let mut doc = PdfDocument::new();
    doc.set_encoding(options.encoding);
    doc.set_metadata(options.metadata.clone());

    let mut image_cache = ImageCache::new();

    for page_idx in 0..page_count {
        let page_top_px = (page_idx as f32) * page_h_px;
        let page_bottom_px = page_top_px + page_h_px;

        let mut page = PdfPage::new(page_w_pt, page_h_pt);

        // 1. Optional full-page background
        if let Some(bg) = options.background
            && !bg.is_transparent()
        {
            page.stream.save_state();
            page.stream.set_fill_color(bg);
            page.stream.set_alpha(bg.a, bg.a);
            page.stream.rect(0.0, 0.0, page_w_pt, page_h_pt);
            page.stream.fill();
            page.stream.restore_state();
        }

        // 2. Printable body area clipped to margins
        page.stream.save_state();
        page.stream.rect(
            options.margins.left_pt,
            options.margins.bottom_pt,
            content_w_pt,
            content_h_pt,
        );
        page.stream.clip();
        page.stream.end_path();

        let mut ctx = PageRenderContext {
            stream: &mut page.stream,
            doc: &mut doc,
            image_cache: &mut image_cache,
            margins: options.margins,
            page_h_pt,
            page_top_px,
            page_bottom_px,
            px_to_pt,
            transform_stack: Vec::new(),
            opacity_stack: vec![1.0],
            clip_depth: 0,
        };

        render_commands_for_page(display_list, &mut ctx)?;

        // Close any unbalanced clips safely
        while ctx.clip_depth > 0 {
            ctx.stream.restore_state();
            ctx.clip_depth -= 1;
        }

        page.stream.restore_state(); // end printable margin clip

        // Link annotations for the links this page shows, clipped to its printable area.
        for link in &options.links {
            let top = link.rect.origin.y.max(page_top_px);
            let bottom = (link.rect.origin.y + link.rect.size.height).min(page_bottom_px);
            let left = link.rect.origin.x.max(0.0);
            let right = (link.rect.origin.x + link.rect.size.width).min(content_w_pt / px_to_pt);
            if bottom - top < 0.5 || right - left < 0.5 {
                continue;
            }
            let x = options.margins.left_pt + left * px_to_pt;
            let y_bottom = page_h_pt - options.margins.top_pt - (bottom - page_top_px) * px_to_pt;
            page.add_link(x, y_bottom, (right - left) * px_to_pt, (bottom - top) * px_to_pt, link.uri.clone());
        }

        // 3. Running header & footer
        if let Some(hf) = &options.header_footer {
            render_header_footer(&mut page.stream, hf, page_w_pt, page_h_pt, options.margins, page_idx + 1, page_count);
        }

        doc.add_page(page);
    }

    let stats = PdfExportStats {
        page_count,
        image_count: image_cache.len(),
        command_count: display_list.len(),
    };
    Ok((doc, stats))
}

fn validate_options(options: &PdfExportOptions) -> Result<(), PdfError> {
    let (w, h) = options.page_size.dimensions_pt(options.landscape);
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return Err(PdfError::InvalidDimensions(format!(
            "Page dimensions must be positive and finite, got {w}x{h} pt"
        )));
    }
    if !options.scale.is_finite() || options.scale <= 0.0 {
        return Err(PdfError::InvalidDimensions(format!(
            "Export scale must be positive and finite, got {}",
            options.scale
        )));
    }
    let content_w = w - options.margins.left_pt - options.margins.right_pt;
    let content_h = h - options.margins.top_pt - options.margins.bottom_pt;
    if content_w <= 1.0 || content_h <= 1.0 {
        return Err(PdfError::InvalidDimensions(format!(
            "Printable area after margins is too small ({content_w}x{content_h} pt)"
        )));
    }
    Ok(())
}

// ============================================================================
// Coordinate Conversion, Transforms, and State
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct Transform2D {
    tx: f32,
    ty: f32,
    scale_x: f32,
    scale_y: f32,
    origin: Point,
}

impl Transform2D {
    fn apply_point(self, p: Point) -> Point {
        Point::new(
            self.origin.x + (p.x - self.origin.x) * self.scale_x + self.tx,
            self.origin.y + (p.y - self.origin.y) * self.scale_y + self.ty,
        )
    }

    fn apply_rect(self, r: Rect) -> Rect {
        let p0 = self.apply_point(r.origin);
        let p1 = self.apply_point(Point::new(
            r.origin.x + r.size.width,
            r.origin.y + r.size.height,
        ));
        let x0 = p0.x.min(p1.x);
        let y0 = p0.y.min(p1.y);
        let x1 = p0.x.max(p1.x);
        let y1 = p0.y.max(p1.y);
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }
}

/// Embeds each distinct image once. Keyed by the image's address, so the cache also
/// holds a reference to every image it has seen: otherwise an image made only for one
/// draw (a rasterized text run) could be freed and its address reused by the next one,
/// which would then be drawn as the old picture.
struct ImageCache {
    by_ptr: HashMap<usize, (Arc<DecodedImage>, PdfImageId)>,
}

impl ImageCache {
    fn new() -> Self {
        Self {
            by_ptr: HashMap::new(),
        }
    }

    fn len(&self) -> usize {
        self.by_ptr.len()
    }

    fn get_or_insert(
        &mut self,
        doc: &mut PdfDocument,
        image: &Arc<DecodedImage>,
    ) -> Result<PdfImageId, PdfError> {
        let key = Arc::as_ptr(image) as usize;
        if let Some((_, id)) = self.by_ptr.get(&key) {
            return Ok(*id);
        }
        let pdf_img = PdfImage::from_rgba8(image.width, image.height, &image.rgba_pixels)?;
        let id = doc.add_image(pdf_img);
        self.by_ptr.insert(key, (Arc::clone(image), id));
        Ok(id)
    }
}

struct PageRenderContext<'a> {
    stream: &'a mut PdfStream,
    doc: &'a mut PdfDocument,
    image_cache: &'a mut ImageCache,
    margins: PageMargins,
    page_h_pt: f32,
    page_top_px: f32,
    page_bottom_px: f32,
    px_to_pt: f32,
    transform_stack: Vec<Transform2D>,
    opacity_stack: Vec<f32>,
    clip_depth: usize,
}

impl<'a> PageRenderContext<'a> {
    fn current_opacity(&self) -> f32 {
        *self.opacity_stack.last().unwrap_or(&1.0)
    }

    fn map_point_css(&self, mut p: Point) -> Point {
        for t in &self.transform_stack {
            p = t.apply_point(p);
        }
        p
    }

    fn map_rect_css(&self, mut r: Rect) -> Rect {
        for t in &self.transform_stack {
            r = t.apply_rect(r);
        }
        r
    }

    /// Corner radii in PDF points for the device-px box `r`: scaled like the box, fitted
    /// to it (CSS Backgrounds 3 §5.5).
    fn radii_pt(&self, r: Rect, radii: nirvana_core::Radii) -> [(f32, f32); 4] {
        let (sx, sy) = self.effective_scale();
        let px = nirvana_core::Radii(radii.0.map(|(x, y)| (x * sx, y * sy))).fit_uniform(r.size.width, r.size.height);
        px.0.map(|(x, y)| (x * self.px_to_pt, y * self.px_to_pt))
    }

    fn effective_scale(&self) -> (f32, f32) {
        let mut sx = 1.0f32;
        let mut sy = 1.0f32;
        for t in &self.transform_stack {
            sx *= t.scale_x.abs();
            sy *= t.scale_y.abs();
        }
        (sx, sy)
    }

    /// Converts a CSS-px X coordinate to PDF points.
    #[inline]
    fn x_pt(&self, x_css: f32) -> f32 {
        self.margins.left_pt + x_css * self.px_to_pt
    }

    /// Converts a CSS-px Y coordinate (top-down) to PDF points (bottom-up) for the current page.
    #[inline]
    fn y_pt(&self, y_css: f32) -> f32 {
        let local_y_px = y_css - self.page_top_px;
        self.page_h_pt - self.margins.top_pt - local_y_px * self.px_to_pt
    }

    /// Converts a CSS-px `Rect` (top-left origin, +y down) into PDF `(x_pt, y_bottom_pt, w_pt, h_pt)`.
    #[inline]
    fn rect_to_pdf(&self, rect: Rect) -> (f32, f32, f32, f32) {
        let x = self.x_pt(rect.origin.x);
        let w = rect.size.width * self.px_to_pt;
        let h = rect.size.height * self.px_to_pt;
        let y_bottom = self.y_pt(rect.origin.y + rect.size.height);
        (x, y_bottom, w, h)
    }

    /// Returns `true` if a CSS-px vertical span `[y_min, y_max]` overlaps the current page.
    #[inline]
    fn overlaps_page(&self, y_min_css: f32, y_max_css: f32) -> bool {
        y_max_css >= self.page_top_px - 2.0 && y_min_css <= self.page_bottom_px + 2.0
    }

    fn effective_color(&self, rgba: Rgba) -> PdfColor {
        let mut c = PdfColor::from_rgba(rgba);
        c.a = (c.a * self.current_opacity()).clamp(0.0, 1.0);
        c
    }
}

// ============================================================================
// Bounds & Pagination Estimation
// ============================================================================

/// Computes the maximum Y extent (in CSS pixels) of all visible commands in `display_list`.
pub fn compute_display_list_height_px(display_list: &DisplayList) -> f32 {
    let mut max_y = 0.0f32;
    let mut transform_stack: Vec<Transform2D> = Vec::new();

    for cmd in &display_list.commands {
        match cmd {
            DisplayCommand::PushTransform {
                tx,
                ty,
                scale_x,
                scale_y,
                origin,
            } => {
                transform_stack.push(Transform2D {
                    tx: *tx,
                    ty: *ty,
                    scale_x: *scale_x,
                    scale_y: *scale_y,
                    origin: *origin,
                });
            }
            DisplayCommand::PopTransform => {
                transform_stack.pop();
            }
            DisplayCommand::SolidColor { rect, .. }
            | DisplayCommand::Border { rect, .. }
            | DisplayCommand::RoundedRect { rect, .. }
            | DisplayCommand::RoundedBorder { rect, .. }
            | DisplayCommand::StyledBorder { rect, .. }
            | DisplayCommand::DrawImage { rect, .. }
            | DisplayCommand::Gradient { rect, .. }
            | DisplayCommand::TiledGradient { rect, .. }
            | DisplayCommand::Caret { rect, .. }
            | DisplayCommand::TextSelection { rect, .. } => {
                let mut r = *rect;
                for t in &transform_stack {
                    r = t.apply_rect(r);
                }
                max_y = max_y.max(r.origin.y + r.size.height);
            }
            DisplayCommand::BoxShadow {
                rect,
                offset_y,
                blur,
                spread,
                inset,
                ..
            } => {
                if !*inset {
                    let mut r = *rect;
                    for t in &transform_stack {
                        r = t.apply_rect(r);
                    }
                    let extra = offset_y.max(0.0) + blur.max(0.0) + spread.max(0.0);
                    max_y = max_y.max(r.origin.y + r.size.height + extra);
                }
            }
            DisplayCommand::Text {
                origin, font_size, ..
            } => {
                let mut p = *origin;
                for t in &transform_stack {
                    p = t.apply_point(p);
                }
                max_y = max_y.max(p.y + font_size * 0.35);
            }
            _ => {}
        }
    }

    max_y
}

// ============================================================================
// DisplayCommand Rendering
// ============================================================================

fn render_commands_for_page(
    display_list: &DisplayList,
    ctx: &mut PageRenderContext<'_>,
) -> Result<(), PdfError> {
    for cmd in &display_list.commands {
        match cmd {
            DisplayCommand::SolidColor { rect, color } => {
                render_solid_rect(ctx, *rect, *color);
            }
            DisplayCommand::RoundedRect {
                rect,
                radius,
                color,
            } => {
                render_rounded_rect(ctx, *rect, *radius, *color);
            }
            DisplayCommand::Border {
                rect,
                widths,
                color,
            } => {
                render_uniform_border(ctx, *rect, *widths, *color);
            }
            DisplayCommand::RoundedBorder {
                rect,
                radius,
                widths,
                color,
            } => {
                render_rounded_border(ctx, *rect, *radius, *widths, *color);
            }
            DisplayCommand::StyledBorder {
                rect,
                radius,
                widths,
                sides,
            } => {
                render_styled_border(ctx, *rect, *radius, *widths, *sides);
            }
            DisplayCommand::Text {
                text,
                origin,
                color,
                font_size,
                font,
                letter_spacing,
                underline,
                rtl: _,
            } if !text.chars().all(crate::writer::winansi_encodable) => {
                // Devanagari, CJK, Arabic, emoji…: the PDF base-14 fonts cannot show them,
                // so the run is drawn by the engine's own shaper and embedded as an image.
                render_text_as_image(ctx, text, *origin, *color, *font_size, font, *letter_spacing, *underline)?;
            }
            DisplayCommand::Text {
                text,
                origin,
                color,
                font_size,
                font,
                letter_spacing,
                underline,
                rtl: _,
            } => {
                render_text(
                    ctx,
                    text,
                    *origin,
                    *color,
                    *font_size,
                    font,
                    *letter_spacing,
                    *underline,
                );
            }
            DisplayCommand::DrawImage { rect, image } => {
                render_image(ctx, *rect, image)?;
            }
            DisplayCommand::Gradient { rect, gradient } => {
                render_gradient(ctx, *rect, gradient);
            }
            DisplayCommand::TiledGradient {
                rect,
                tile_w,
                tile_h,
                gradient,
            } => {
                render_tiled_gradient(ctx, *rect, *tile_w, *tile_h, gradient);
            }
            DisplayCommand::BoxShadow {
                rect,
                radius,
                offset_x,
                offset_y,
                blur,
                spread,
                color,
                inset,
            } => {
                render_box_shadow(
                    ctx, *rect, *radius, *offset_x, *offset_y, *blur, *spread, *color, *inset,
                );
            }
            DisplayCommand::Caret { rect, color }
            | DisplayCommand::TextSelection { rect, color } => {
                render_solid_rect(ctx, *rect, *color);
            }
            DisplayCommand::PushClip { rect } => {
                let r = ctx.map_rect_css(*rect);
                let (x, y, w, h) = ctx.rect_to_pdf(r);
                ctx.stream.save_state();
                ctx.stream.rect(x, y, w.max(0.0), h.max(0.0));
                ctx.stream.clip();
                ctx.stream.end_path();
                ctx.clip_depth += 1;
            }
            DisplayCommand::PushRoundedClip { rect, radius } => {
                let r = ctx.map_rect_css(*rect);
                let (x, y, w, h) = ctx.rect_to_pdf(r);
                let radii = ctx.radii_pt(r, *radius);
                ctx.stream.save_state();
                ctx.stream.rounded_rect_path_radii(x, y, w.max(0.0), h.max(0.0), radii);
                ctx.stream.clip();
                ctx.stream.end_path();
                ctx.clip_depth += 1;
            }
            DisplayCommand::PopClip => {
                if ctx.clip_depth > 0 {
                    ctx.stream.restore_state();
                    ctx.clip_depth -= 1;
                }
            }
            DisplayCommand::PushTransform {
                tx,
                ty,
                scale_x,
                scale_y,
                origin,
            } => {
                ctx.transform_stack.push(Transform2D {
                    tx: *tx,
                    ty: *ty,
                    scale_x: *scale_x,
                    scale_y: *scale_y,
                    origin: *origin,
                });
            }
            DisplayCommand::PopTransform => {
                ctx.transform_stack.pop();
            }
            DisplayCommand::PushLayer(layer) => {
                push_layer(ctx, layer);
            }
            DisplayCommand::PopLayer => {
                pop_layer(ctx);
            }
            DisplayCommand::BackdropBlur { .. }
            | DisplayCommand::BackdropFilter { .. }
            | DisplayCommand::FixedBegin
            | DisplayCommand::FixedEnd
            | DisplayCommand::StickyBegin { .. }
            | DisplayCommand::StickyEnd
            | DisplayCommand::HitBox { .. } => {}
        }
    }
    Ok(())
}

fn render_solid_rect(ctx: &mut PageRenderContext<'_>, rect: Rect, color: Rgba) {
    let r = ctx.map_rect_css(rect);
    if r.size.width <= 0.0 || r.size.height <= 0.0 {
        return;
    }
    if !ctx.overlaps_page(r.origin.y, r.origin.y + r.size.height) {
        return;
    }
    let pdf_color = ctx.effective_color(color);
    if pdf_color.is_transparent() {
        return;
    }
    let (x, y, w, h) = ctx.rect_to_pdf(r);
    ctx.stream.save_state();
    ctx.stream.set_fill_color(pdf_color);
    ctx.stream.set_alpha(pdf_color.a, pdf_color.a);
    ctx.stream.rect(x, y, w, h);
    ctx.stream.fill();
    ctx.stream.restore_state();
}

fn render_rounded_rect(ctx: &mut PageRenderContext<'_>, rect: Rect, radius: nirvana_core::Radii, color: Rgba) {
    let r = ctx.map_rect_css(rect);
    if r.size.width <= 0.0 || r.size.height <= 0.0 {
        return;
    }
    if !ctx.overlaps_page(r.origin.y, r.origin.y + r.size.height) {
        return;
    }
    let pdf_color = ctx.effective_color(color);
    if pdf_color.is_transparent() {
        return;
    }
    let (x, y, w, h) = ctx.rect_to_pdf(r);
    let radii = ctx.radii_pt(r, radius);

    ctx.stream.save_state();
    ctx.stream.set_fill_color(pdf_color);
    ctx.stream.set_alpha(pdf_color.a, pdf_color.a);
    ctx.stream.rounded_rect_path_radii(x, y, w, h, radii);
    ctx.stream.fill();
    ctx.stream.restore_state();
}

fn render_uniform_border(
    ctx: &mut PageRenderContext<'_>,
    rect: Rect,
    widths: EdgeSizes,
    color: Rgba,
) {
    let r = ctx.map_rect_css(rect);
    if r.size.width <= 0.0 || r.size.height <= 0.0 {
        return;
    }
    if !ctx.overlaps_page(r.origin.y, r.origin.y + r.size.height) {
        return;
    }
    let pdf_color = ctx.effective_color(color);
    if pdf_color.is_transparent() {
        return;
    }
    let (sx, sy) = ctx.effective_scale();
    let top = widths.top * sy;
    let right = widths.right * sx;
    let bottom = widths.bottom * sy;
    let left = widths.left * sx;

    if top <= 0.0 && right <= 0.0 && bottom <= 0.0 && left <= 0.0 {
        return;
    }

    ctx.stream.save_state();
    ctx.stream.set_fill_color(pdf_color);
    ctx.stream.set_alpha(pdf_color.a, pdf_color.a);

    // Top edge
    if top > 0.0 {
        let (x, y, w, h) = ctx.rect_to_pdf(Rect::new(r.origin.x, r.origin.y, r.size.width, top));
        ctx.stream.rect(x, y, w, h);
    }
    // Bottom edge
    if bottom > 0.0 {
        let (x, y, w, h) = ctx.rect_to_pdf(Rect::new(
            r.origin.x,
            r.origin.y + r.size.height - bottom,
            r.size.width,
            bottom,
        ));
        ctx.stream.rect(x, y, w, h);
    }
    // Left edge
    if left > 0.0 {
        let inner_h = (r.size.height - top - bottom).max(0.0);
        if inner_h > 0.0 {
            let (x, y, w, h) =
                ctx.rect_to_pdf(Rect::new(r.origin.x, r.origin.y + top, left, inner_h));
            ctx.stream.rect(x, y, w, h);
        }
    }
    // Right edge
    if right > 0.0 {
        let inner_h = (r.size.height - top - bottom).max(0.0);
        if inner_h > 0.0 {
            let (x, y, w, h) = ctx.rect_to_pdf(Rect::new(
                r.origin.x + r.size.width - right,
                r.origin.y + top,
                right,
                inner_h,
            ));
            ctx.stream.rect(x, y, w, h);
        }
    }

    ctx.stream.fill();
    ctx.stream.restore_state();
}

/// A one-colour border with rounded corners: the outer rounded edge less the inner
/// (padding) edge, whose radii are the outer ones less the adjacent widths (CSS
/// Backgrounds 3 §5.2), filled with the even-odd rule so unequal widths come out right.
fn render_rounded_border(
    ctx: &mut PageRenderContext<'_>,
    rect: Rect,
    radius: nirvana_core::Radii,
    widths: EdgeSizes,
    color: Rgba,
) {
    let r = ctx.map_rect_css(rect);
    if r.size.width <= 0.0 || r.size.height <= 0.0 {
        return;
    }
    if !ctx.overlaps_page(r.origin.y, r.origin.y + r.size.height) {
        return;
    }
    let pdf_color = ctx.effective_color(color);
    if pdf_color.is_transparent() {
        return;
    }
    let (sx, sy) = ctx.effective_scale();
    let (t, rt, b, l) = (widths.top * sy, widths.right * sx, widths.bottom * sy, widths.left * sx);
    if t <= 0.0 && rt <= 0.0 && b <= 0.0 && l <= 0.0 {
        return;
    }
    let outer_px = nirvana_core::Radii(radius.0.map(|(x, y)| (x * sx, y * sy))).fit_uniform(r.size.width, r.size.height);
    let inner_px = outer_px.inset(t, rt, b, l);
    let inner = Rect::new(
        r.origin.x + l,
        r.origin.y + t,
        (r.size.width - l - rt).max(0.0),
        (r.size.height - t - b).max(0.0),
    );
    let pt = |radii: nirvana_core::Radii| radii.0.map(|(x, y)| (x * ctx.px_to_pt, y * ctx.px_to_pt));
    let (ox, oy, ow, oh) = ctx.rect_to_pdf(r);
    let (ix, iy, iw, ih) = ctx.rect_to_pdf(inner);
    let (outer_pt, inner_pt) = (pt(outer_px), pt(inner_px));

    ctx.stream.save_state();
    ctx.stream.set_fill_color(pdf_color);
    ctx.stream.set_alpha(pdf_color.a, pdf_color.a);
    ctx.stream.rounded_rect_path_radii(ox, oy, ow, oh, outer_pt);
    if iw > 0.0 && ih > 0.0 {
        ctx.stream.rounded_rect_path_radii(ix, iy, iw, ih, inner_pt);
    }
    ctx.stream.fill_even_odd();
    ctx.stream.restore_state();
}

fn render_styled_border(
    ctx: &mut PageRenderContext<'_>,
    rect: Rect,
    radius: nirvana_core::Radii,
    widths: EdgeSizes,
    sides: [BorderSide; 4],
) {
    let r = ctx.map_rect_css(rect);
    if r.size.width <= 0.0 || r.size.height <= 0.0 {
        return;
    }
    if !ctx.overlaps_page(r.origin.y, r.origin.y + r.size.height) {
        return;
    }
    let (sx, sy) = ctx.effective_scale();
    let edge_widths = [
        widths.top * sy,
        widths.right * sx,
        widths.bottom * sy,
        widths.left * sx,
    ];

    // Sides: [top, right, bottom, left]
    let (x0, y_bottom, w_pt, h_pt) = ctx.rect_to_pdf(r);
    let x1 = x0 + w_pt;
    let y_top = y_bottom + h_pt;

    // Rounded corners: the side strokes are cut to the ring between the outer rounded
    // edge and the inner (padding) edge.
    let outer_px = nirvana_core::Radii(radius.0.map(|(x, y)| (x * sx, y * sy))).fit_uniform(r.size.width, r.size.height);
    let rounded = !outer_px.is_zero();
    if rounded {
        let [t, rt, b, l] = edge_widths;
        let inner_px = outer_px.inset(t, rt, b, l);
        let inner = Rect::new(r.origin.x + l, r.origin.y + t, (r.size.width - l - rt).max(0.0), (r.size.height - t - b).max(0.0));
        let pt = |radii: nirvana_core::Radii| radii.0.map(|(x, y)| (x * ctx.px_to_pt, y * ctx.px_to_pt));
        let (ix, iy, iw, ih) = ctx.rect_to_pdf(inner);
        let (outer_pt, inner_pt) = (pt(outer_px), pt(inner_px));
        ctx.stream.save_state();
        ctx.stream.rounded_rect_path_radii(x0, y_bottom, w_pt, h_pt, outer_pt);
        if iw > 0.0 && ih > 0.0 {
            ctx.stream.rounded_rect_path_radii(ix, iy, iw, ih, inner_pt);
        }
        ctx.stream.clip_even_odd();
    }

    for (idx, side) in sides.iter().enumerate() {
        let w_px = edge_widths[idx];
        if w_px <= 0.0 {
            continue;
        }
        let pdf_color = ctx.effective_color(side.color);
        if pdf_color.is_transparent() {
            continue;
        }
        let w_pt = w_px * ctx.px_to_pt;
        let half = w_pt * 0.5;

        let (sx_pt, sy_pt, ex_pt, ey_pt) = match idx {
            0 => (x0, y_top - half, x1, y_top - half),       // Top
            1 => (x1 - half, y_top, x1 - half, y_bottom),    // Right
            2 => (x0, y_bottom + half, x1, y_bottom + half), // Bottom
            _ => (x0 + half, y_top, x0 + half, y_bottom),    // Left
        };

        ctx.stream.save_state();
        ctx.stream.set_stroke_color(pdf_color);
        ctx.stream.set_alpha(pdf_color.a, pdf_color.a);

        match side.line {
            BorderLine::Solid | BorderLine::Groove | BorderLine::Ridge => {
                ctx.stream.set_line_width(w_pt);
                ctx.stream.move_to(sx_pt, sy_pt);
                ctx.stream.line_to(ex_pt, ey_pt);
                ctx.stream.stroke();
            }
            BorderLine::Dashed => {
                ctx.stream.set_line_width(w_pt);
                ctx.stream.set_dash(&[w_pt * 3.0, w_pt * 2.0], 0.0);
                ctx.stream.move_to(sx_pt, sy_pt);
                ctx.stream.line_to(ex_pt, ey_pt);
                ctx.stream.stroke();
            }
            BorderLine::Dotted => {
                ctx.stream.set_line_width(w_pt);
                ctx.stream.set_line_cap(PdfLineCap::Round);
                ctx.stream.set_dash(&[0.01, w_pt * 2.0], 0.0);
                ctx.stream.move_to(sx_pt, sy_pt);
                ctx.stream.line_to(ex_pt, ey_pt);
                ctx.stream.stroke();
            }
            BorderLine::Double => {
                let single = (w_pt / 3.0).max(0.5);
                ctx.stream.set_line_width(single);
                let offset = w_pt / 3.0;
                match idx {
                    0 | 2 => {
                        ctx.stream.move_to(sx_pt, sy_pt + offset);
                        ctx.stream.line_to(ex_pt, ey_pt + offset);
                        ctx.stream.move_to(sx_pt, sy_pt - offset);
                        ctx.stream.line_to(ex_pt, ey_pt - offset);
                    }
                    _ => {
                        ctx.stream.move_to(sx_pt - offset, sy_pt);
                        ctx.stream.line_to(ex_pt - offset, ey_pt);
                        ctx.stream.move_to(sx_pt + offset, sy_pt);
                        ctx.stream.line_to(ex_pt + offset, ey_pt);
                    }
                }
                ctx.stream.stroke();
            }
        }
        ctx.stream.restore_state();
    }
    if rounded {
        ctx.stream.restore_state();
    }
}

#[allow(clippy::too_many_arguments)]
/// How much sharper than CSS pixels a text run is rasterized for [`render_text_as_image`].
const TEXT_IMAGE_SCALE: f32 = 3.0;

/// Draws a text run the PDF standard fonts cannot encode by rasterizing it with the
/// engine's own text pipeline (shaping, fallback fonts, conjuncts) and placing the
/// result as an image. The text stays legible in print but is not selectable.
#[allow(clippy::too_many_arguments)]
fn render_text_as_image(
    ctx: &mut PageRenderContext<'_>,
    text: &str,
    origin: Point,
    color: Rgba,
    font_size: f32,
    resolved: &ResolvedFont,
    letter_spacing: f32,
    underline: bool,
) -> Result<(), PdfError> {
    if text.trim().is_empty() || font_size <= 0.0 || color.a == 0 {
        return Ok(());
    }
    let font_size = font_size.min(400.0);
    let chars = text.chars().count() as f32;
    // A display-list text origin is the top of the run's line box, not its baseline;
    // keep a little room above it for marks such as Devanagari vowel signs.
    let pad = font_size * 0.3;
    let width_px = (chars * (font_size * 1.3 + letter_spacing.max(0.0)) + 4.0).min(4000.0);
    let height_px = font_size * 1.9;
    let (w, h) = ((width_px * TEXT_IMAGE_SCALE).ceil() as u32, (height_px * TEXT_IMAGE_SCALE).ceil() as u32);
    if w == 0 || h == 0 {
        return Ok(());
    }
    let mut list = DisplayList::new();
    list.commands.push(DisplayCommand::Text {
        text: text.to_string(),
        origin: Point::new(0.0, pad),
        color,
        font_size,
        font: resolved.clone(),
        letter_spacing,
        underline,
        rtl: false,
    });
    let mut canvas = nirvana_gfx::canvas::Canvas::new(w, h);
    canvas.render_display_list_with_scale(&list, 0.0, 0.0, TEXT_IMAGE_SCALE);
    // Trim to the inked columns so the image box matches the text's real advance.
    let mut used = 0u32;
    for y in 0..h {
        for x in (used..w).rev() {
            if canvas.pixels[((y * w + x) * 4 + 3) as usize] != 0 {
                used = x + 1;
                break;
            }
        }
    }
    if used == 0 {
        return Ok(());
    }
    let mut rgba = Vec::with_capacity((used * h * 4) as usize);
    for y in 0..h {
        let row = (y * w * 4) as usize;
        rgba.extend_from_slice(&canvas.pixels[row..row + (used * 4) as usize]);
    }
    let image = Arc::new(DecodedImage { width: used, height: h, rgba_pixels: rgba, natural: None, vector: None, exif: None });
    let rect = Rect::new(origin.x, origin.y - pad, used as f32 / TEXT_IMAGE_SCALE, height_px);
    render_image(ctx, rect, &image)
}

fn render_text(
    ctx: &mut PageRenderContext<'_>,
    text: &str,
    origin: Point,
    color: Rgba,
    font_size: f32,
    resolved: &ResolvedFont,
    letter_spacing: f32,
    underline: bool,
) {
    if text.is_empty() || font_size <= 0.0 {
        return;
    }
    // A display-list text origin is the top of the run's line box; the PDF text origin
    // is the baseline, which the engine places one ascent of the run's font below it.
    let baseline = Point::new(origin.x, origin.y + resolved.face.font.ascent(font_size));
    let p = ctx.map_point_css(baseline);
    let (_, sy) = ctx.effective_scale();
    let scaled_font_px = font_size * sy;
    if !ctx.overlaps_page(p.y - scaled_font_px, p.y + scaled_font_px * 0.35) {
        return;
    }
    let pdf_color = ctx.effective_color(color);
    if pdf_color.is_transparent() {
        return;
    }

    let pdf_font = map_resolved_font(resolved);
    let font_size_pt = scaled_font_px * ctx.px_to_pt;
    let letter_spacing_pt = letter_spacing * sy * ctx.px_to_pt;
    let x_pt = ctx.x_pt(p.x);
    let y_pt = ctx.y_pt(p.y);

    ctx.stream.save_state();
    ctx.stream.set_fill_color(pdf_color);
    ctx.stream.set_alpha(pdf_color.a, pdf_color.a);
    ctx.stream.begin_text();
    ctx.stream.set_font(pdf_font, font_size_pt);
    if letter_spacing_pt.abs() > 0.001 {
        ctx.stream.set_char_spacing(letter_spacing_pt);
    }
    ctx.stream.move_text(x_pt, y_pt);
    ctx.stream.show_text(text);
    ctx.stream.end_text();

    if underline {
        let text_w_pt = pdf_font.measure_text(font_size_pt, text, letter_spacing_pt);
        let ul_y = y_pt - font_size_pt * 0.12;
        let ul_thick = (font_size_pt * 0.07).max(0.5);
        ctx.stream.set_stroke_color(pdf_color);
        ctx.stream.set_line_width(ul_thick);
        ctx.stream.move_to(x_pt, ul_y);
        ctx.stream.line_to(x_pt + text_w_pt, ul_y);
        ctx.stream.stroke();
    }

    ctx.stream.restore_state();
}

fn render_image(
    ctx: &mut PageRenderContext<'_>,
    rect: Rect,
    image: &Arc<DecodedImage>,
) -> Result<(), PdfError> {
    let r = ctx.map_rect_css(rect);
    if r.size.width <= 0.0 || r.size.height <= 0.0 || image.width == 0 || image.height == 0 {
        return Ok(());
    }
    if !ctx.overlaps_page(r.origin.y, r.origin.y + r.size.height) {
        return Ok(());
    }
    let img_id = ctx.image_cache.get_or_insert(ctx.doc, image)?;
    let (x, y_bottom, w, h) = ctx.rect_to_pdf(r);
    let opacity = ctx.current_opacity();

    ctx.stream.save_state();
    ctx.stream.set_alpha(opacity, opacity);
    ctx.stream.draw_image(img_id, x, y_bottom, w, h);
    ctx.stream.restore_state();
    Ok(())
}

fn render_gradient(ctx: &mut PageRenderContext<'_>, rect: Rect, gradient: &Gradient) {
    let r = ctx.map_rect_css(rect);
    if r.size.width <= 0.0 || r.size.height <= 0.0 {
        return;
    }
    if !ctx.overlaps_page(r.origin.y, r.origin.y + r.size.height) {
        return;
    }

    if gradient.stops.len() < 2 {
        let fb = ctx.effective_color(gradient.fallback);
        if !fb.is_transparent() {
            render_solid_rect(ctx, rect, gradient.fallback);
        }
        return;
    }

    let (x, y_bottom, w, h) = ctx.rect_to_pdf(r);
    let opacity = ctx.current_opacity();

    // Clip to target rectangle and paint smooth multi-band interpolation
    ctx.stream.save_state();
    ctx.stream.rect(x, y_bottom, w, h);
    ctx.stream.clip();
    ctx.stream.end_path();

    let steps = 24usize;
    match gradient.kind {
        GradientKind::Linear => {
            // Normalize angle: CSS 0deg = bottom-to-top, 180deg = top-to-bottom, 90deg = left-to-right
            let rad = gradient.angle_deg.to_radians();
            let dx = rad.sin();
            let dy = -rad.cos();
            let horizontal = dx.abs() > dy.abs();

            for i in 0..steps {
                let t0 = (i as f32) / (steps as f32);
                let t1 = ((i + 1) as f32) / (steps as f32);
                let t_mid = (t0 + t1) * 0.5;
                let sample = sample_gradient_color(gradient, t_mid, opacity);
                if sample.is_transparent() {
                    continue;
                }
                ctx.stream.set_fill_color(sample);
                ctx.stream.set_alpha(sample.a, sample.a);
                if horizontal {
                    let frac0 = if dx >= 0.0 { t0 } else { 1.0 - t1 };
                    let band_x = x + frac0 * w;
                    let band_w = (w / (steps as f32)) + 0.5;
                    ctx.stream.rect(band_x, y_bottom, band_w, h);
                } else {
                    // CSS dy > 0 means top-to-bottom; in PDF bottom-up, top is y_bottom + h
                    let band_h = (h / (steps as f32)) + 0.5;
                    let band_y = if dy >= 0.0 {
                        y_bottom + h - t1 * h
                    } else {
                        y_bottom + t0 * h
                    };
                    ctx.stream.rect(x, band_y, w, band_h);
                }
                ctx.stream.fill();
            }
        }
        GradientKind::Radial | GradientKind::Conic => {
            // Concentric / fallback banded fill from outer to inner stop
            let cx = x + w * 0.5;
            let cy = y_bottom + h * 0.5;
            let max_r = (w * w + h * h).sqrt() * 0.5;
            for i in (0..steps).rev() {
                let t = (i as f32) / ((steps - 1) as f32);
                let sample = sample_gradient_color(gradient, t, opacity);
                if sample.is_transparent() {
                    continue;
                }
                let rad_cur = max_r * ((i + 1) as f32 / steps as f32);
                ctx.stream.set_fill_color(sample);
                ctx.stream.set_alpha(sample.a, sample.a);
                ctx.stream.rounded_rect_path(
                    cx - rad_cur,
                    cy - rad_cur,
                    rad_cur * 2.0,
                    rad_cur * 2.0,
                    rad_cur,
                );
                ctx.stream.fill();
            }
        }
    }

    ctx.stream.restore_state();
}

fn render_tiled_gradient(
    ctx: &mut PageRenderContext<'_>,
    rect: Rect,
    tile_w: f32,
    tile_h: f32,
    gradient: &Gradient,
) {
    let r = ctx.map_rect_css(rect);
    if r.size.width <= 0.0 || r.size.height <= 0.0 || tile_w <= 0.0 || tile_h <= 0.0 {
        return;
    }
    if !ctx.overlaps_page(r.origin.y, r.origin.y + r.size.height) {
        return;
    }
    // Render a single representative tile clipped to rect when many tiny tiles exist,
    // or iterate tiles up to a reasonable limit.
    let cols = (rect.size.width / tile_w).ceil().max(1.0) as usize;
    let rows = (rect.size.height / tile_h).ceil().max(1.0) as usize;
    if cols.saturating_mul(rows) > 64 {
        render_gradient(ctx, rect, gradient);
        return;
    }
    let (x, y_bottom, w, h) = ctx.rect_to_pdf(r);
    ctx.stream.save_state();
    ctx.stream.rect(x, y_bottom, w, h);
    ctx.stream.clip();
    ctx.stream.end_path();

    for row in 0..rows {
        for col in 0..cols {
            let tile_rect = Rect::new(
                rect.origin.x + (col as f32) * tile_w,
                rect.origin.y + (row as f32) * tile_h,
                tile_w,
                tile_h,
            );
            render_gradient(ctx, tile_rect, gradient);
        }
    }

    ctx.stream.restore_state();
}

#[allow(clippy::too_many_arguments)]
fn render_box_shadow(
    ctx: &mut PageRenderContext<'_>,
    rect: Rect,
    radius: nirvana_core::Radii,
    offset_x: f32,
    offset_y: f32,
    blur: f32,
    spread: f32,
    color: Rgba,
    inset: bool,
) {
    if inset {
        return;
    }
    let r = ctx.map_rect_css(rect);
    let shadow_rect = Rect::new(
        r.origin.x + offset_x - spread,
        r.origin.y + offset_y - spread,
        (r.size.width + spread * 2.0).max(0.0),
        (r.size.height + spread * 2.0).max(0.0),
    );
    if shadow_rect.size.width <= 0.0 || shadow_rect.size.height <= 0.0 {
        return;
    }
    let blur_pos = blur.max(0.0);
    if !ctx.overlaps_page(
        shadow_rect.origin.y - blur_pos,
        shadow_rect.origin.y + shadow_rect.size.height + blur_pos,
    ) {
        return;
    }

    let base_color = ctx.effective_color(color);
    if base_color.is_transparent() {
        return;
    }

    let layers = if blur_pos > 0.5 { 4 } else { 1 };
    let (sx, sy) = ctx.effective_scale();
    let base_radii = nirvana_core::Radii(radius.0.map(|(x, y)| (x * sx, y * sy))).fit_uniform(r.size.width, r.size.height);

    ctx.stream.save_state();
    for i in 0..layers {
        let frac = (i as f32 + 1.0) / (layers as f32);
        let expand = blur_pos * 0.5 * (1.0 - frac);
        let layer_alpha = base_color.a / (layers as f32 * 1.15);
        let layer_rect = Rect::new(
            shadow_rect.origin.x - expand,
            shadow_rect.origin.y - expand,
            shadow_rect.size.width + expand * 2.0,
            shadow_rect.size.height + expand * 2.0,
        );
        let (x, y, w, h) = ctx.rect_to_pdf(layer_rect);
        // Each corner grows with the spread (CSS Backgrounds 3 §7.1.1).
        let grown = base_radii
            .outset_in(spread + expand, r.size.width, r.size.height)
            .fit_uniform(layer_rect.size.width, layer_rect.size.height);
        let radii = grown.0.map(|(rx, ry)| (rx * ctx.px_to_pt, ry * ctx.px_to_pt));

        ctx.stream.set_fill_color(base_color);
        ctx.stream.set_alpha(layer_alpha, layer_alpha);
        ctx.stream.rounded_rect_path_radii(x, y, w, h, radii);
        ctx.stream.fill();
    }
    ctx.stream.restore_state();
}

fn push_layer(ctx: &mut PageRenderContext<'_>, layer: &Layer) {
    let next_opacity = (ctx.current_opacity() * layer.opacity).clamp(0.0, 1.0);
    ctx.opacity_stack.push(next_opacity);
    ctx.stream.save_state();

    if let Some(poly) = &layer.clip
        && poly.len() >= 3
    {
        for (i, &(px, py)) in poly.iter().enumerate() {
            let mapped = ctx.map_point_css(Point::new(px, py));
            let x_pt = ctx.x_pt(mapped.x);
            let y_pt = ctx.y_pt(mapped.y);
            if i == 0 {
                ctx.stream.move_to(x_pt, y_pt);
            } else {
                ctx.stream.line_to(x_pt, y_pt);
            }
        }
        ctx.stream.close_path();
        ctx.stream.clip();
        ctx.stream.end_path();
    }
}

fn pop_layer(ctx: &mut PageRenderContext<'_>) {
    if ctx.opacity_stack.len() > 1 {
        ctx.opacity_stack.pop();
        ctx.stream.restore_state();
    }
}

// ============================================================================
// Header / Footer Rendering
// ============================================================================

fn render_header_footer(
    stream: &mut PdfStream,
    hf: &HeaderFooterConfig,
    page_w_pt: f32,
    page_h_pt: f32,
    margins: PageMargins,
    page_num: usize,
    total_pages: usize,
) {
    let format_tmpl = |s: &str| -> String {
        s.replace("{page}", &page_num.to_string())
            .replace("{pages}", &total_pages.to_string())
    };

    let header_y = page_h_pt - (margins.top_pt * 0.5).max(hf.font_size_pt + 4.0);
    let footer_y = (margins.bottom_pt * 0.5).max(10.0);

    stream.save_state();
    stream.set_fill_color(hf.color);
    stream.set_alpha(hf.color.a, hf.color.a);

    if let Some(left) = &hf.header_left {
        let text = format_tmpl(left);
        stream.draw_text(
            hf.font,
            hf.font_size_pt,
            margins.left_pt,
            header_y,
            hf.color,
            &text,
        );
    }
    if let Some(right) = &hf.header_right {
        let text = format_tmpl(right);
        let w = hf.font.measure_text(hf.font_size_pt, &text, 0.0);
        let x = (page_w_pt - margins.right_pt - w).max(margins.left_pt);
        stream.draw_text(hf.font, hf.font_size_pt, x, header_y, hf.color, &text);
    }
    if let Some(left) = &hf.footer_left {
        let text = format_tmpl(left);
        stream.draw_text(
            hf.font,
            hf.font_size_pt,
            margins.left_pt,
            footer_y,
            hf.color,
            &text,
        );
    }
    if let Some(right) = &hf.footer_right {
        let text = format_tmpl(right);
        let w = hf.font.measure_text(hf.font_size_pt, &text, 0.0);
        let x = (page_w_pt - margins.right_pt - w).max(margins.left_pt);
        stream.draw_text(hf.font, hf.font_size_pt, x, footer_y, hf.color, &text);
    }

    stream.restore_state();
}

// ============================================================================
// Font & Color Helpers
// ============================================================================

/// Maps a [`ResolvedFont`] to the closest PDF Standard-14 Type 1 font.
pub fn map_resolved_font(resolved: &ResolvedFont) -> PdfFont {
    let family_lower = resolved.face.family.to_ascii_lowercase();
    let is_bold = resolved.effective_weight() >= 600;
    let is_italic = resolved.face.italic || resolved.synthetic_italic;

    let is_mono = family_lower.contains("mono")
        || family_lower.contains("courier")
        || family_lower.contains("consolas")
        || family_lower.contains("fira code")
        || family_lower.contains("jetbrains");

    let is_serif = !is_mono
        && (family_lower.contains("serif")
            || family_lower.contains("times")
            || family_lower.contains("georgia")
            || family_lower.contains("garamond"))
        && !family_lower.contains("sans-serif");

    if is_mono {
        match (is_bold, is_italic) {
            (true, true) => PdfFont::CourierBoldOblique,
            (true, false) => PdfFont::CourierBold,
            (false, true) => PdfFont::CourierOblique,
            (false, false) => PdfFont::Courier,
        }
    } else if is_serif {
        match (is_bold, is_italic) {
            (true, true) => PdfFont::TimesBoldItalic,
            (true, false) => PdfFont::TimesBold,
            (false, true) => PdfFont::TimesItalic,
            (false, false) => PdfFont::TimesRoman,
        }
    } else {
        match (is_bold, is_italic) {
            (true, true) => PdfFont::HelveticaBoldOblique,
            (true, false) => PdfFont::HelveticaBold,
            (false, true) => PdfFont::HelveticaOblique,
            (false, false) => PdfFont::Helvetica,
        }
    }
}

fn sample_gradient_color(gradient: &Gradient, t: f32, layer_opacity: f32) -> PdfColor {
    let stops = &gradient.stops;
    if stops.is_empty() {
        let mut c = PdfColor::from_rgba(gradient.fallback);
        c.a = (c.a * layer_opacity).clamp(0.0, 1.0);
        return c;
    }
    if stops.len() == 1 {
        let mut c = PdfColor::from_rgba(stops[0].color);
        c.a = (c.a * layer_opacity).clamp(0.0, 1.0);
        return c;
    }

    let t = t.clamp(0.0, 1.0);
    let scaled = t * ((stops.len() - 1) as f32);
    let idx = (scaled.floor() as usize).min(stops.len() - 2);
    let frac = scaled - (idx as f32);

    let c0 = PdfColor::from_rgba(stops[idx].color);
    let c1 = PdfColor::from_rgba(stops[idx + 1].color);

    PdfColor::rgba(
        c0.r + (c1.r - c0.r) * frac,
        c0.g + (c1.g - c0.g) * frac,
        c0.b + (c1.b - c0.b) * frac,
        ((c0.a + (c1.a - c0.a) * frac) * layer_opacity).clamp(0.0, 1.0),
    )
}
