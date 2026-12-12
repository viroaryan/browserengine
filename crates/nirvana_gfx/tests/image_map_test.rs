//! The image map hashes long keys by sampling them; lookups must still tell keys apart.
use nirvana_gfx::image::{DecodedImage, ImageMap};
use std::sync::Arc;

fn img(v: u8) -> Arc<DecodedImage> {
    Arc::new(DecodedImage::new(1, 1, vec![v, v, v, 255]))
}

#[test]
fn long_keys_differing_only_where_the_hash_does_not_look_stay_apart() {
    let base = format!("data:image/png;base64,{}", "A".repeat(3_000_000));
    let mut other = base.clone().into_bytes();
    // Somewhere between the sampled windows.
    other[1_500_007] = b'B';
    let other = String::from_utf8(other).unwrap();
    let mut map = ImageMap::new();
    map.insert(base.clone(), img(1));
    map.insert(other.clone(), img(2));
    assert_eq!(map.len(), 2);
    assert_eq!(map.get(base.as_str()).unwrap().rgba_pixels[0], 1);
    assert_eq!(map.get(other.as_str()).unwrap().rgba_pixels[0], 2);
    assert!(map.get(&base[..base.len() - 1]).is_none());
}

#[test]
fn looking_up_a_huge_key_is_cheap() {
    let key = format!("data:image/png;base64,{}", "Q".repeat(8_000_000));
    let mut map = ImageMap::new();
    map.insert(key.clone(), img(3));
    let t = std::time::Instant::now();
    for _ in 0..200 {
        assert!(map.get(key.as_str()).is_some());
    }
    // 200 full-key hashes would take seconds; sampling leaves only the final key compare.
    assert!(t.elapsed().as_millis() < 2_000, "{:?}", t.elapsed());
}

#[test]
fn short_keys_behave_like_a_normal_map() {
    let mut map = ImageMap::new();
    for i in 0..1000u32 {
        map.insert(format!("https://img.example/{i}.png"), img(i as u8));
    }
    assert_eq!(map.len(), 1000);
    assert_eq!(map.get("https://img.example/77.png").unwrap().rgba_pixels[0], 77);
    map.remove("https://img.example/77.png");
    assert!(!map.contains_key("https://img.example/77.png"));
}
