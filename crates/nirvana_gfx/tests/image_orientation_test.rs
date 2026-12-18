//! `image-orientation: none` shows an image as stored, undoing the EXIF turn the
//! decoder applied (CSS Images 3 §5.2).

use std::sync::Arc;

use nirvana_gfx::image::{DecodedImage, without_orientation};
use nirvana_gfx::safe_image_decode::{ExifOrientation, apply_exif_orientation_rgba8};

/// A 3x2 image whose every pixel is different, so any wrong turn shows.
fn stored() -> DecodedImage {
    let px: Vec<u8> = (0..6u8).flat_map(|i| [i * 40, 255 - i * 40, i, 255]).collect();
    DecodedImage::new(3, 2, px)
}

fn upright(raw: &DecodedImage, o: ExifOrientation) -> Arc<DecodedImage> {
    let (w, h, px) = apply_exif_orientation_rgba8(&raw.rgba_pixels, raw.width, raw.height, o);
    let mut img = DecodedImage::new(w, h, px);
    img.exif = Some(o);
    Arc::new(img)
}

#[test]
fn every_orientation_turns_back_to_the_stored_pixels() {
    use ExifOrientation as O;
    let raw = stored();
    for o in [O::TopRight, O::BottomRight, O::BottomLeft, O::LeftTop, O::RightTop, O::RightBottom, O::LeftBottom] {
        let turned = upright(&raw, o);
        let back = without_orientation(&turned);
        assert_eq!((back.width, back.height), (3, 2), "{o:?}");
        assert_eq!(back.rgba_pixels, raw.rgba_pixels, "{o:?}");
    }
}

#[test]
fn quarter_turns_swap_the_natural_size_back() {
    let raw = stored();
    let turned = upright(&raw, ExifOrientation::RightTop);
    assert_eq!(turned.natural_size(), (2.0, 3.0));
    assert_eq!(without_orientation(&turned).natural_size(), (3.0, 2.0));
}

#[test]
fn an_image_without_exif_is_returned_as_is() {
    let img = Arc::new(stored());
    assert!(Arc::ptr_eq(&without_orientation(&img), &img));
}

#[test]
fn the_unturned_copy_is_cached() {
    let turned = upright(&stored(), ExifOrientation::BottomRight);
    assert!(Arc::ptr_eq(&without_orientation(&turned), &without_orientation(&turned)));
}
