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

fn conic_style(start: f32, cx: f32, cy: f32, matrix: &str, stops: &[(f32, &str)]) -> String {
    let mut s = format!("k:{start},{cx},{cy}:{matrix}");
    for (o, c) in stops {
        s.push_str(&format!(";{o}|{c}"));
    }
    s.replace(':', "%3A").replace(',', "%2C").replace(';', "%3B").replace('|', "%7C").replace('#', "%23")
}

#[test]
fn conic_gradient_sweeps_clockwise_from_the_start_angle() {
    // Red at t=0 (pointing along +x), blue at t=1. Canvas y points down, so a quarter turn
    // clockwise is straight down from the centre.
    let style = conic_style(0.0, 50.0, 50.0, "1,0,0,1,0,0", &[(0.0, "#ff0000"), (1.0, "#0000ff")]);
    let ops = format!("F 1 source-over {style} nonzero M,0,0;L,100,0;L,100,100;L,0,100;Z\n");
    let img = rasterize_canvas2d(100, 100, &ops, &ImageMap::new()).unwrap();
    let right_just_below_axis = px(&img, 95, 51);
    assert!(right_just_below_axis[0] > 240 && right_just_below_axis[2] < 15, "{right_just_below_axis:?}");
    let down = px(&img, 50, 95); // t ~ 0.25
    assert!((175..205).contains(&down[0]) && (50..80).contains(&down[2]), "{down:?}");
    let left = px(&img, 5, 50); // t ~ 0.5
    assert!((110..145).contains(&left[0]) && (110..145).contains(&left[2]), "{left:?}");
    let right_just_above_axis = px(&img, 95, 48); // t ~ 0.99
    assert!(right_just_above_axis[2] > 235, "{right_just_above_axis:?}");
    assert_eq!(px(&img, 10, 10)[3], 255);
}

#[test]
fn conic_gradient_start_angle_and_transform_move_the_seam() {
    // Start a quarter turn round: the seam now points straight down; translate the centre.
    let style = conic_style(std::f32::consts::FRAC_PI_2, 0.0, 0.0, "1,0,0,1,50,50", &[(0.0, "#ff0000"), (1.0, "#0000ff")]);
    let ops = format!("F 1 source-over {style} nonzero M,0,0;L,100,0;L,100,100;L,0,100;Z\n");
    let img = rasterize_canvas2d(100, 100, &ops, &ImageMap::new()).unwrap();
    let below_left = px(&img, 48, 95);
    assert!(below_left[0] > 240, "just past the seam is red: {below_left:?}");
    let below_right = px(&img, 52, 95);
    assert!(below_right[2] > 235, "just before the seam is blue: {below_right:?}");
}

#[test]
fn conic_gradient_fills_only_the_shape_and_strokes_work() {
    let style = conic_style(0.0, 50.0, 50.0, "1,0,0,1,0,0", &[(0.0, "#00ff00"), (1.0, "#00ff00")]);
    let ops = format!(
        "F 1 source-over {style} nonzero M,10,10;L,40,10;L,40,40;L,10,40;Z\n\
         S 1 source-over {style} 4 butt miter 10 - 0 M,60,80;L,95,80\n"
    );
    let img = rasterize_canvas2d(100, 100, &ops, &ImageMap::new()).unwrap();
    assert_eq!(px(&img, 20, 20), [0, 255, 0, 255]);
    assert_eq!(px(&img, 70, 20)[3], 0, "outside the shape stays clear");
    assert_eq!(px(&img, 80, 80), [0, 255, 0, 255], "stroke painted");
    assert_eq!(px(&img, 80, 86)[3], 0, "stroke is 4px wide");
}
