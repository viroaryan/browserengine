use nirvana_gfx::canvas2d::rasterize_canvas2d;
use nirvana_gfx::ImageMap;

fn px(img: &nirvana_gfx::DecodedImage, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * img.width + x) * 4) as usize;
    [img.rgba_pixels[i], img.rgba_pixels[i + 1], img.rgba_pixels[i + 2], img.rgba_pixels[i + 3]]
}

#[test]
fn fills_clears_and_clips() {
    let ops = "F 1 source-over c%3Ared nonzero M,0,0;L,20,0;L,20,20;L,0,20;Z\n\
               X M,5,5;L,10,5;L,10,10;L,5,10;Z\n\
               V\n\
               P nonzero M,10,0;L,20,0;L,20,20;L,10,20;Z\n\
               F 1 source-over c%3A%230000ff nonzero M,0,15;L,20,15;L,20,20;L,0,20;Z\n\
               W\n";
    let img = rasterize_canvas2d(20, 20, ops, &ImageMap::new()).unwrap();
    assert_eq!(px(&img, 2, 2), [255, 0, 0, 255]);
    assert_eq!(px(&img, 7, 7)[3], 0, "clearRect leaves transparent pixels");
    assert_eq!(px(&img, 15, 17), [0, 0, 255, 255], "inside the clip");
    assert_eq!(px(&img, 3, 17), [255, 0, 0, 255], "outside the clip keeps red");
}

#[test]
fn linear_gradient_runs_between_its_stops() {
    let style = "l%3A0%2C0%2C100%2C0%3A1%2C0%2C0%2C1%2C0%2C0%3B0%7C%23000000%3B1%7C%23ffffff";
    let ops = format!("F 1 source-over {style} nonzero M,0,0;L,100,0;L,100,4;L,0,4;Z\n");
    let img = rasterize_canvas2d(100, 4, &ops, &ImageMap::new()).unwrap();
    assert!(px(&img, 2, 1)[0] < 20);
    assert!(px(&img, 97, 1)[0] > 235);
    let mid = px(&img, 50, 1)[0];
    assert!((100..160).contains(&mid), "mid {mid}");
}
