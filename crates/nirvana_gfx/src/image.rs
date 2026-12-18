//! Image decoding and asset representations using pure-Rust decoders.

use std::collections::HashMap;
use std::sync::Arc;

/// Decoded 32-bit RGBA image representation.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    /// Raw RGBA8 pixel bytes (width * height * 4).
    pub rgba_pixels: Vec<u8>,
    /// The image's natural (CSS px) size when the pixels were made at another size: an
    /// SVG rasterized sharper than its `width`/`height`, or a huge photo shrunk while
    /// decoding. `None` means the pixel size is the natural size.
    pub natural: Option<(f32, f32)>,
    /// For an SVG: its source and natural sizing, so it can be drawn again, sharp, at
    /// whatever size it is shown (`crate::svg::vector_raster`).
    pub vector: Option<Arc<VectorSource>>,
    /// The EXIF orientation the decoder turned the pixels upright by, so
    /// `image-orientation: none` can show them as stored (CSS Images 3 §5.2).
    pub exif: Option<crate::safe_image_decode::ExifOrientation>,
}

/// An SVG image's source and natural sizing (CSS Images 3 §4.1, SVG 2 §8.2). A side
/// given as a percentage or left out has no natural length.
#[derive(Debug, PartialEq)]
pub struct VectorSource {
    /// Hash of `bytes`, used to cache rasters.
    pub id: u64,
    pub bytes: Vec<u8>,
    pub width: Option<f32>,
    pub height: Option<f32>,
    /// width / height.
    pub ratio: Option<f32>,
}

impl DecodedImage {
    /// Constructs a new DecodedImage from dimensions and RGBA8 buffer.
    ///
    /// # Panics
    /// Panics if `rgba_pixels.len() != (width as usize) * (height as usize) * 4`.
    pub fn new(width: u32, height: u32, rgba_pixels: Vec<u8>) -> Self {
        assert_eq!(
            rgba_pixels.len(),
            (width as usize) * (height as usize) * 4,
            "DecodedImage buffer size mismatch: expected {} bytes, got {}",
            (width as usize) * (height as usize) * 4,
            rgba_pixels.len()
        );
        Self {
            width,
            height,
            rgba_pixels,
            natural: None,
            vector: None,
            exif: None,
        }
    }

    /// The same pixels, reporting `(w, h)` as the natural size.
    pub fn with_natural(mut self, w: f32, h: f32) -> Self {
        let same = w == self.width as f32 && h == self.height as f32;
        if !same && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
            self.natural = Some((w, h));
        }
        self
    }

    /// The natural size in CSS px used for layout and background sizing.
    #[inline]
    pub fn natural_size(&self) -> (f32, f32) {
        self.natural
            .unwrap_or((self.width as f32, self.height as f32))
    }

    /// Returns intrinsic dimensions (width, height) in pixels.
    #[inline]
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Returns intrinsic aspect ratio (width / height).
    #[inline]
    pub fn aspect_ratio(&self) -> f32 {
        if self.height == 0 {
            1.0
        } else {
            self.width as f32 / self.height as f32
        }
    }
}

/// Errors that can occur during image decoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageError {
    DecodeFailed(String),
    EmptyData,
    InvalidDimensions,
}

impl std::fmt::Display for ImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ImageError::DecodeFailed(msg) => write!(f, "Image decode failed: {msg}"),
            ImageError::EmptyData => write!(f, "Empty image data"),
            ImageError::InvalidDimensions => write!(f, "Invalid image dimensions"),
        }
    }
}

impl std::error::Error for ImageError {}

/// Maximum supported width and height for decoded images (8192px).
pub const MAX_IMAGE_DIMENSION: u32 = 8192;
/// Longest side, in pixels, an image is kept at after decoding; larger images are scaled down.
pub const MAX_DECODED_LONG_SIDE: u32 = 2048;
/// Maximum uncompressed image buffer size (64 MiB).
pub const MAX_IMAGE_BUFFER_BYTES: usize = 64 * 1024 * 1024;

/// One frame of a multi-frame image animation.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimatedFrame {
    pub image: DecodedImage,
    pub duration_ms: u32,
}

/// Decoded animation sequence returned by [`decode_animated_image`].
#[derive(Debug, Clone, PartialEq)]
pub struct AnimatedImage {
    /// Number of loops (`0` = loop indefinitely).
    pub loop_count: u16,
    pub frames: Vec<AnimatedFrame>,
}

fn finish_decoded(decoded: crate::codec::Rgba8Image) -> Result<DecodedImage, ImageError> {
    // A phone never shows an image wider than ~2000 device pixels: shrink huge photos while
    // decoding so a page of camera-sized JPEGs stays within memory.
    let long = decoded.width.max(decoded.height);
    let natural = (decoded.width, decoded.height);
    let decoded = if long > MAX_DECODED_LONG_SIDE {
        let scale = MAX_DECODED_LONG_SIDE as f32 / long as f32;
        let nw = ((decoded.width as f32 * scale).round() as u32).max(1);
        let nh = ((decoded.height as f32 * scale).round() as u32).max(1);
        crate::codec::downscale(&decoded, nw, nh)
    } else {
        decoded
    };

    let (width, height) = (decoded.width, decoded.height);
    if width == 0 || height == 0 || width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return Err(ImageError::InvalidDimensions);
    }
    Ok(DecodedImage::new(width, height, decoded.pixels).with_natural(natural.0 as f32, natural.1 as f32))
}

/// A decoder offered by the host platform for formats the engine has no codec for, such
/// as HEIC/HEIF on Android: `(bytes, max_pixels) -> RGBA8 image`.
pub type PlatformDecoder = fn(&[u8], usize) -> Option<crate::codec::Rgba8Image>;

static PLATFORM_DECODER: std::sync::OnceLock<PlatformDecoder> = std::sync::OnceLock::new();

/// Installs the platform decoder used after the engine's own codecs give up.
pub fn set_platform_decoder(decoder: PlatformDecoder) {
    let _ = PLATFORM_DECODER.set(decoder);
}

/// The image as stored, before the decoder turned it upright by its EXIF orientation
/// (`image-orientation: none`). Cached per decoded image, as pages draw it many times.
pub fn without_orientation(img: &Arc<DecodedImage>) -> Arc<DecodedImage> {
    use crate::safe_image_decode::ExifOrientation as O;
    let Some(orient) = img.exif else { return img.clone() };
    thread_local! {
        static CACHE: std::cell::RefCell<Vec<(std::sync::Weak<DecodedImage>, Arc<DecodedImage>)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }
    if let Some(hit) = CACHE.with(|c| {
        c.borrow().iter().find(|(k, _)| std::ptr::eq(k.as_ptr(), Arc::as_ptr(img))).map(|(_, v)| v.clone())
    }) {
        return hit;
    }
    // Undo the turn: a quarter turn one way is undone by a quarter turn the other way;
    // every other orientation is its own inverse.
    let inverse = match orient {
        O::RightTop => O::LeftBottom,
        O::LeftBottom => O::RightTop,
        other => other,
    };
    let (w, h, px) = crate::safe_image_decode::apply_exif_orientation_rgba8(&img.rgba_pixels, img.width, img.height, inverse);
    let (nw, nh) = img.natural_size();
    let natural = if inverse.swaps_axes() { (nh, nw) } else { (nw, nh) };
    let raw = Arc::new(DecodedImage::new(w, h, px).with_natural(natural.0, natural.1));
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        c.retain(|(k, _)| k.strong_count() > 0);
        if c.len() >= 64 {
            c.remove(0);
        }
        c.push((Arc::downgrade(img), raw.clone()));
    });
    raw
}

/// Decodes raw image bytes into an RGBA8 `DecodedImage`: SVG, PNG, GIF, JPEG, WebP, BMP,
/// ICO, AVIF, JPEG XL and TIFF with the engine's codecs, then the platform's decoder
/// (if one is installed) for anything else or anything they reject.
pub fn decode_image(bytes: &[u8]) -> Result<DecodedImage, ImageError> {
    if bytes.is_empty() {
        return Err(ImageError::EmptyData);
    }
    if crate::svg::is_svg_bytes(bytes) {
        return crate::svg::decode_svg(bytes);
    }

    let max_pixels = (MAX_IMAGE_BUFFER_BYTES / 4).max(1);
    let own = crate::codec::decode(bytes, max_pixels);
    let decoded = match own {
        Some(Ok(img)) => img,
        other => match PLATFORM_DECODER.get().and_then(|d| d(bytes, max_pixels)) {
            Some(img) if img.pixels.len() == img.width as usize * img.height as usize * 4 => img,
            _ => {
                return Err(match other {
                    Some(Err(e)) => ImageError::DecodeFailed(e.0),
                    _ => ImageError::DecodeFailed("unsupported image format".into()),
                });
            }
        },
    };
    finish_decoded(decoded)
}

/// Decodes all frames of an animated image — animated WebP, GIF or APNG — or falls back
/// to 1 frame for static images.
pub fn decode_animated_image(bytes: &[u8]) -> Result<AnimatedImage, ImageError> {
    if bytes.is_empty() {
        return Err(ImageError::EmptyData);
    }
    let max_pixels = (MAX_IMAGE_BUFFER_BYTES / 4).max(1);
    let anim = if crate::codec::webp::is_webp(bytes) {
        let a = crate::codec::webp::decode_animated(bytes, max_pixels)
            .map_err(|e| ImageError::DecodeFailed(e.0))?;
        let mut frames = Vec::with_capacity(a.frames.len());
        for f in a.frames {
            frames.push(AnimatedFrame { image: finish_decoded(f.image)?, duration_ms: f.duration_ms });
        }
        (a.loop_count, frames)
    } else if crate::codec::gif::is_gif(bytes) {
        let a = crate::codec::gif::decode_animated(bytes, max_pixels)
            .map_err(|e| ImageError::DecodeFailed(e.0))?;
        let mut frames = Vec::with_capacity(a.frames.len());
        for f in a.frames {
            frames.push(AnimatedFrame { image: finish_decoded(f.image)?, duration_ms: f.duration_ms });
        }
        (a.loop_count, frames)
    } else if crate::codec::png::is_png(bytes) {
        let a = crate::codec::png::decode_animated(bytes, max_pixels)
            .map_err(|e| ImageError::DecodeFailed(e.0))?;
        let mut frames = Vec::with_capacity(a.frames.len());
        for f in a.frames {
            frames.push(AnimatedFrame { image: finish_decoded(f.image)?, duration_ms: f.duration_ms });
        }
        (a.loop_count, frames)
    } else {
        let single = decode_image(bytes)?;
        (0, vec![AnimatedFrame { image: single, duration_ms: 0 }])
    };
    Ok(AnimatedImage { loop_count: anim.0, frames: anim.1 })
}

/// Map associating resolved image URLs to decoded image assets.
///
/// Keys can be multi-megabyte `data:` URLs, and the map is looked up for every image box on
/// every paint, so its hasher reads a long key's length, ends and an even sample of its
/// middle instead of every byte ([`UrlKeyState`]). Lookups still compare whole keys.
#[derive(Debug, Clone, Default)]
pub struct ImageMap(HashMap<String, Arc<DecodedImage>, UrlKeyState>);

impl ImageMap {
    pub fn new() -> Self {
        Self::default()
    }
}

impl std::ops::Deref for ImageMap {
    type Target = HashMap<String, Arc<DecodedImage>, UrlKeyState>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for ImageMap {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Builds [`SampledHasher`]s: keyed per map like the standard hasher, so collisions can't be
/// planned ahead, but cheap on very long keys.
#[derive(Debug, Clone, Default)]
pub struct UrlKeyState(std::hash::RandomState);

impl std::hash::BuildHasher for UrlKeyState {
    type Hasher = SampledHasher;
    fn build_hasher(&self) -> SampledHasher {
        SampledHasher(self.0.build_hasher())
    }
}

/// Hashes writes of up to [`SampledHasher::FULL`] bytes whole; longer ones by their length,
/// first and last [`SampledHasher::EDGE`] bytes and [`SampledHasher::SAMPLES`] evenly spaced
/// 16-byte windows in between.
pub struct SampledHasher(std::hash::DefaultHasher);

impl SampledHasher {
    pub const FULL: usize = 4096;
    pub const EDGE: usize = 1024;
    pub const SAMPLES: usize = 64;
}

impl std::hash::Hasher for SampledHasher {
    fn finish(&self) -> u64 {
        self.0.finish()
    }

    fn write(&mut self, bytes: &[u8]) {
        let n = bytes.len();
        if n <= Self::FULL {
            self.0.write(bytes);
            return;
        }
        self.0.write_usize(n);
        self.0.write(&bytes[..Self::EDGE]);
        self.0.write(&bytes[n - Self::EDGE..]);
        let middle = &bytes[Self::EDGE..n - Self::EDGE];
        let step = middle.len() / Self::SAMPLES;
        for i in 0..Self::SAMPLES {
            let at = i * step;
            self.0.write(&middle[at..(at + 16).min(middle.len())]);
        }
    }

    fn write_u8(&mut self, i: u8) {
        self.0.write_u8(i);
    }

    fn write_usize(&mut self, i: usize) {
        self.0.write_usize(i);
    }
}

/// Decodes an image and, when it has multiple frames, its full animation too.
/// Animated bytes (GIF / APNG / animated WebP) decode once — frame 0 is the still —
/// so this never costs more than a plain decode; other formats fall through to
/// [`decode_image`].
pub fn decode_image_with_animation(
    bytes: &[u8],
) -> Result<(DecodedImage, Option<AnimatedImage>), ImageError> {
    let may_animate =
        crate::codec::gif::is_gif(bytes) || crate::codec::png::is_png(bytes) || crate::codec::webp::is_webp(bytes);
    if may_animate
        && let Ok(anim) = decode_animated_image(bytes)
    {
        let mut frames = anim.frames;
        if frames.len() > 1 {
            let still = frames[0].image.clone();
            let loop_count = anim.loop_count;
            return Ok((still, Some(AnimatedImage { loop_count, frames })));
        }
        if let Some(first) = frames.pop() {
            return Ok((first.image, None));
        }
    }
    decode_image(bytes).map(|img| (img, None))
}
