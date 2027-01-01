#![forbid(unsafe_code)]
//! Pure-Rust typography: font loading, family matching, fallback, metrics, and glyph rasterization.

pub mod color;
pub mod color_emoji_fonts;
pub mod css_font_loading;
pub mod font;
pub mod intl_shaping_bidi;
pub mod metrics;
pub mod rasterizer;
pub mod registry;
pub mod run;
pub mod shaper;
pub mod ttc;
pub mod webfont;
pub mod woff;

pub use font::{DEFAULT_FONT_BYTES, FaceInfo, Font, ShapedGlyph, read_face_info};
pub use metrics::TextMetrics;
pub use rasterizer::GlyphBitmap;
pub use registry::{
    FontFace, FontRegistry, ResolvedFont, default_resolved, font_generation, normalize_family,
    registry, resolve_font,
};
pub use run::{
    FontUnits, PlacedGlyph, TextPath, font_for_char, font_units, text_path, line_break_opportunities, measure_run, measure_run_directed,
    rasterize_run, rasterize_run_directed, space_width,
};
pub use webfont::{
    warm_web_font,
    WebFontCheck, check_web_font, register_local_alias, register_script_font, register_web_font, unregister_script_font,
};
pub use color_emoji_fonts::{
    Affine2x3, BigGlyphMetrics, BitmapStrike, CbdtCblcDecoder, CbdtError, CbdtGlyphSpec,
    CbdtStrikeSpec, CbdtTable, CblcCbdtBuilder, CblcIndexSubTable, CblcTable, ClipBox,
    ColorEmojiFormat, ColorLine, ColorStop, ColrError, ColrEvalConfig, ColrPaint, ColrV1Builder,
    ColrV1Evaluator, ColrV1Table, CompositeMode, CpalBuilder, CpalPaletteType, CpalTable,
    CssFontShorthand, EmojiBitmapGlyph, EmojiBitmapPayload, ExtendMode, FontDataLoader,
    FontDisplay, FontDisplayPhase, FontDisplayTimeline, FontFace as CssFontFace,
    FontFaceDescriptors, FontFaceError, FontFaceId, FontFaceLoadStatus, FontFaceSet,
    FontFaceSetEvent, FontFaceSetLoadStatus, FontFormat, FontLoadMetrics, FontRenderAction,
    FontSource, FontStretchRange, FontStyleValue, FontWeightRange, GlyphOutline,
    GlyphOutlineProvider, InMemoryFontLoader, PaintNodeSpec, RgbaCanvas, RgbaColor,
    SbitLineMetrics, SfntTableDirectory, SimpleGlyphOutlines, SmallGlyphMetrics, SubsetDescriptor,
    SubsetLoadPlan, SubsetLoadPlanner, UnicodeRange, UnicodeRangeError, UnicodeRangeSet,
};
pub use intl_shaping_bidi::{
    ArabicForm, ArabicJoiningEngine, ArabicShapedGlyph, BIDI_MAX_DEPTH,
    BIDI_MAX_PAIRED_BRACKET_DEPTH, BidiAnalyzer, BidiCharInfo, BidiClass, BidiDirection,
    BidiPairedBracketType, BidiParagraph, BidiRun, BidiVisualChar, BracketPair,
    BracketPairResolver, BreakOpportunity, CjkThaiSegmenter, FeatureTag, FontVariantCaps,
    FontVariantConfig, FontVariantLigatures, FontVariantNumeric, FontVariantPosition,
    FontVariantProcessor, GposAnchor, GposValueRecord, GsubContextualRule, HyphenationLanguage,
    IntlLayoutError, JoinedChar, JoiningType, KinsokuLevel, KinsokuRules, LigatureLookupMap,
    LineBreakClass, LineBreakOptions, LineBreakPoint, LineHyphenator, NumericFigure, NumericFraction,
    NumericSpacing, OpenTypeGposTable, OpenTypeGsubTable, OpenTypeShaper, ParagraphBaseDirection,
    ParsedSfntShapingData, ScriptRun, ScriptRunIterator, SegmentedWord,
    ShapedGlyph as IntlShapedGlyph, ShapedParagraph, ShapedRun, ShapingFeature, ShapingOptions,
    TextOrientation, Uax14LineBreaker, UnicodeScript, VariantToken, VerticalCjkLayout,
    VerticalOrientation, VerticalPositionedGlyph, VerticalRun, WritingMode, arabic_joining_type,
    bidi_class, bidi_mirror_glyph, bidi_paired_bracket, line_break_class, script_extensions,
    unicode_script, vertical_orientation, vertical_presentation_char,
};
