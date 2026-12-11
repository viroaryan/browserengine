//! CSS Color 4 colour spaces and interpolation (`in oklab`, `in hsl longer hue`, ...).
//!
//! Gradients and `color-mix()` blend colours in a chosen space. This module converts
//! between gamma-encoded sRGB (what the rest of the engine stores) and every space CSS
//! names, and blends two colours the way CSS Color 4 §12 says:
//! - colours are converted into the interpolation space;
//! - a powerless hue (grey in a polar space) is "missing" and takes the other colour's hue;
//! - hues are fixed up by the hue interpolation method (shorter, longer, increasing,
//!   decreasing);
//! - non-hue components are premultiplied by alpha, blended, and divided again;
//! - the result goes back to sRGB and is clipped into its gamut.
//!
//! Matrices and transfer functions follow the CSS Color 4 sample code.

/// A colour space that CSS can interpolate in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorSpace {
    #[default]
    Srgb,
    SrgbLinear,
    DisplayP3,
    A98Rgb,
    ProphotoRgb,
    Rec2020,
    Lab,
    Oklab,
    XyzD65,
    XyzD50,
    Hsl,
    Hwb,
    Lch,
    Oklch,
}

/// How hues travel round the colour wheel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HueMethod {
    #[default]
    Shorter,
    Longer,
    Increasing,
    Decreasing,
}

/// `in <space> [<hue-method> hue]?`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ColorInterp {
    pub space: ColorSpace,
    pub hue: HueMethod,
}

impl ColorInterp {
    pub const SRGB: Self = Self { space: ColorSpace::Srgb, hue: HueMethod::Shorter };
    pub const OKLAB: Self = Self { space: ColorSpace::Oklab, hue: HueMethod::Shorter };

    /// Parses the words after `in` (`["oklch", "longer", "hue"]`). Hue methods are only
    /// valid for polar spaces.
    pub fn parse(words: &[&str]) -> Option<Self> {
        let (first, rest) = words.split_first()?;
        let space = ColorSpace::parse(first)?;
        let hue = match rest {
            [] => HueMethod::Shorter,
            [m, h] if h.eq_ignore_ascii_case("hue") && space.hue_index().is_some() => {
                match m.to_ascii_lowercase().as_str() {
                    "shorter" => HueMethod::Shorter,
                    "longer" => HueMethod::Longer,
                    "increasing" => HueMethod::Increasing,
                    "decreasing" => HueMethod::Decreasing,
                    _ => return None,
                }
            }
            _ => return None,
        };
        Some(Self { space, hue })
    }
}

impl ColorSpace {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name.to_ascii_lowercase().as_str() {
            "srgb" => Self::Srgb,
            "srgb-linear" => Self::SrgbLinear,
            "display-p3" => Self::DisplayP3,
            "a98-rgb" => Self::A98Rgb,
            "prophoto-rgb" => Self::ProphotoRgb,
            "rec2020" => Self::Rec2020,
            "lab" => Self::Lab,
            "oklab" => Self::Oklab,
            "xyz" | "xyz-d65" => Self::XyzD65,
            "xyz-d50" => Self::XyzD50,
            "hsl" => Self::Hsl,
            "hwb" => Self::Hwb,
            "lch" => Self::Lch,
            "oklch" => Self::Oklch,
            _ => return None,
        })
    }

    /// Which component is the hue, for polar spaces.
    pub fn hue_index(self) -> Option<usize> {
        match self {
            Self::Hsl | Self::Hwb => Some(0),
            Self::Lch | Self::Oklch => Some(2),
            _ => None,
        }
    }
}

type M3 = [[f64; 3]; 3];

fn mul(m: &M3, v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

const LIN_SRGB_TO_XYZ: M3 = [
    [506752.0 / 1228815.0, 87881.0 / 245763.0, 12673.0 / 70218.0],
    [87098.0 / 409605.0, 175762.0 / 245763.0, 12673.0 / 175545.0],
    [7918.0 / 409605.0, 87881.0 / 737289.0, 1001167.0 / 1053270.0],
];
const XYZ_TO_LIN_SRGB: M3 = [
    [12831.0 / 3959.0, -329.0 / 214.0, -1974.0 / 3959.0],
    [-851781.0 / 878810.0, 1648619.0 / 878810.0, 36519.0 / 878810.0],
    [705.0 / 12673.0, -2585.0 / 12673.0, 705.0 / 667.0],
];
const LIN_P3_TO_XYZ: M3 = [
    [608311.0 / 1250200.0, 189793.0 / 714400.0, 198249.0 / 1000160.0],
    [35783.0 / 156275.0, 247089.0 / 357200.0, 198249.0 / 2500400.0],
    [0.0, 32229.0 / 714400.0, 5220557.0 / 5000800.0],
];
const XYZ_TO_LIN_P3: M3 = [
    [446124.0 / 178915.0, -333277.0 / 357830.0, -72051.0 / 178915.0],
    [-14852.0 / 17905.0, 63121.0 / 35810.0, 423.0 / 17905.0],
    [11844.0 / 330415.0, -50337.0 / 660830.0, 316169.0 / 330415.0],
];
const LIN_A98_TO_XYZ: M3 = [
    [573536.0 / 994567.0, 263643.0 / 1420810.0, 187206.0 / 994567.0],
    [591459.0 / 1989134.0, 6239551.0 / 9945670.0, 374412.0 / 4972835.0],
    [53769.0 / 1989134.0, 351524.0 / 4972835.0, 4929758.0 / 4972835.0],
];
const XYZ_TO_LIN_A98: M3 = [
    [1829569.0 / 896150.0, -506331.0 / 896150.0, -308931.0 / 896150.0],
    [-851781.0 / 878810.0, 1648619.0 / 878810.0, 36519.0 / 878810.0],
    [16779.0 / 1248040.0, -147721.0 / 1248040.0, 1266979.0 / 1248040.0],
];
// ProPhoto is defined against D50.
const LIN_PROPHOTO_TO_XYZ50: M3 = [
    [0.797_766_644_900_642_3, 0.135_181_297_400_533_08, 0.031_347_734_128_392_2],
    [0.288_074_828_819_401_3, 0.711_835_234_241_873, 0.000_089_936_938_725_64],
    [0.0, 0.0, 0.825_104_602_510_460_2],
];
const XYZ50_TO_LIN_PROPHOTO: M3 = [
    [1.345_786_881_647_158_3, -0.255_572_087_379_794_64, -0.051_101_864_975_545_26],
    [-0.544_630_705_124_901_9, 1.508_247_742_845_146_8, 0.020_527_447_436_421_39],
    [0.0, 0.0, 1.211_967_545_638_945_2],
];
const LIN_2020_TO_XYZ: M3 = [
    [63426534.0 / 99577255.0, 20160776.0 / 139408157.0, 47086771.0 / 278816314.0],
    [26158966.0 / 99577255.0, 472592308.0 / 697040785.0, 8267143.0 / 139408157.0],
    [0.0, 19567812.0 / 697040785.0, 295819943.0 / 278816314.0],
];
const XYZ_TO_LIN_2020: M3 = [
    [30757411.0 / 17917100.0, -6372589.0 / 17917100.0, -4539589.0 / 17917100.0],
    [-19765991.0 / 29648200.0, 47925759.0 / 29648200.0, 467509.0 / 29648200.0],
    [792561.0 / 44930125.0, -1921689.0 / 44930125.0, 42328811.0 / 44930125.0],
];
// Bradford chromatic adaptation.
const D65_TO_D50: M3 = [
    [1.047_929_792_544_996_9, 0.022_946_870_601_609_652, -0.050_192_266_289_205_24],
    [0.029_627_808_770_055_99, 0.990_434_426_753_879_9, -0.017_073_799_063_418_826],
    [-0.009_243_040_646_204_504, 0.015_055_191_490_298_152, 0.751_874_281_428_137_1],
];
const D50_TO_D65: M3 = [
    [0.955_473_421_488_075, -0.023_098_454_948_764_71, 0.063_259_243_200_570_72],
    [-0.028_369_709_333_863_7, 1.009_995_398_081_304_1, 0.021_041_441_191_917_323],
    [0.012_314_014_864_481_998, -0.020_507_649_298_898_964, 1.330_365_926_242_124],
];
const XYZ_TO_LMS: M3 = [
    [0.819_022_437_996_703_0, 0.361_906_260_052_890_4, -0.128_873_781_520_987_9],
    [0.032_983_653_932_388_5, 0.929_286_861_586_343_4, 0.036_144_666_350_642_4],
    [0.048_177_189_359_624_2, 0.264_239_531_752_730_8, 0.633_547_828_469_430_9],
];
const LMS_TO_XYZ: M3 = [
    [1.226_879_875_845_924_3, -0.557_814_994_460_217_1, 0.281_391_045_665_964_7],
    [-0.040_575_745_214_800_8, 1.112_286_803_280_317_0, -0.071_711_058_065_516_4],
    [-0.076_372_936_674_660_1, -0.421_493_332_402_243_2, 1.586_924_019_836_781_6],
];
const LMS_TO_OKLAB: M3 = [
    [0.210_454_268_309_314_0, 0.793_617_774_702_305_4, -0.004_072_043_011_619_3],
    [1.977_998_532_431_168_4, -2.428_592_242_048_579_9, 0.450_593_709_617_411_0],
    [0.025_904_042_465_547_8, 0.782_771_712_457_529_6, -0.808_675_754_978_803_6],
];
const OKLAB_TO_LMS: M3 = [
    [1.0, 0.396_337_777_376_174_9, 0.215_803_757_309_913_6],
    [1.0, -0.105_561_345_815_658_6, -0.063_854_172_825_813_3],
    [1.0, -0.089_484_177_529_811_9, -1.291_485_548_019_409_2],
];
const D50_WHITE: [f64; 3] = [0.3457 / 0.3585, 1.0, (1.0 - 0.3457 - 0.3585) / 0.3585];

fn signed(v: f64, f: impl Fn(f64) -> f64) -> f64 {
    v.signum() * f(v.abs())
}

/// sRGB (and Display P3) transfer: encoded to linear.
fn srgb_to_linear(v: f64) -> f64 {
    signed(v, |a| if a <= 0.040_45 { a / 12.92 } else { ((a + 0.055) / 1.055).powf(2.4) })
}

fn linear_to_srgb(v: f64) -> f64 {
    signed(v, |a| if a <= 0.003_130_8 { 12.92 * a } else { 1.055 * a.powf(1.0 / 2.4) - 0.055 })
}

fn a98_to_linear(v: f64) -> f64 {
    signed(v, |a| a.powf(563.0 / 256.0))
}

fn linear_to_a98(v: f64) -> f64 {
    signed(v, |a| a.powf(256.0 / 563.0))
}

fn prophoto_to_linear(v: f64) -> f64 {
    signed(v, |a| if a <= 16.0 / 512.0 { a / 16.0 } else { a.powf(1.8) })
}

fn linear_to_prophoto(v: f64) -> f64 {
    signed(v, |a| if a >= 1.0 / 512.0 { a.powf(1.0 / 1.8) } else { 16.0 * a })
}

const REC2020_ALPHA: f64 = 1.099_296_826_809_44;
const REC2020_BETA: f64 = 0.018_053_968_510_807;

fn rec2020_to_linear(v: f64) -> f64 {
    signed(v, |a| {
        if a < REC2020_BETA * 4.5 { a / 4.5 } else { ((a + REC2020_ALPHA - 1.0) / REC2020_ALPHA).powf(1.0 / 0.45) }
    })
}

fn linear_to_rec2020(v: f64) -> f64 {
    signed(v, |a| if a < REC2020_BETA { 4.5 * a } else { REC2020_ALPHA * a.powf(0.45) - (REC2020_ALPHA - 1.0) })
}

fn map3(v: [f64; 3], f: fn(f64) -> f64) -> [f64; 3] {
    [f(v[0]), f(v[1]), f(v[2])]
}

fn xyz50_to_lab(xyz: [f64; 3]) -> [f64; 3] {
    const E: f64 = 216.0 / 24389.0;
    const K: f64 = 24389.0 / 27.0;
    let f = |i: usize| {
        let v = xyz[i] / D50_WHITE[i];
        if v > E { v.cbrt() } else { (K * v + 16.0) / 116.0 }
    };
    let (fx, fy, fz) = (f(0), f(1), f(2));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

fn lab_to_xyz50(lab: [f64; 3]) -> [f64; 3] {
    const E: f64 = 216.0 / 24389.0;
    const K: f64 = 24389.0 / 27.0;
    let fy = (lab[0] + 16.0) / 116.0;
    let fx = lab[1] / 500.0 + fy;
    let fz = fy - lab[2] / 200.0;
    let x = if fx.powi(3) > E { fx.powi(3) } else { (116.0 * fx - 16.0) / K };
    let y = if lab[0] > K * E { fy.powi(3) } else { lab[0] / K };
    let z = if fz.powi(3) > E { fz.powi(3) } else { (116.0 * fz - 16.0) / K };
    [x * D50_WHITE[0], y * D50_WHITE[1], z * D50_WHITE[2]]
}

fn xyz_to_oklab(xyz: [f64; 3]) -> [f64; 3] {
    let lms = mul(&XYZ_TO_LMS, xyz);
    mul(&LMS_TO_OKLAB, map3(lms, f64::cbrt))
}

fn oklab_to_xyz(lab: [f64; 3]) -> [f64; 3] {
    let lms = mul(&OKLAB_TO_LMS, lab);
    mul(&LMS_TO_XYZ, map3(lms, |v| v * v * v))
}

fn to_polar(v: [f64; 3]) -> [f64; 3] {
    let c = (v[1] * v[1] + v[2] * v[2]).sqrt();
    let h = v[2].atan2(v[1]).to_degrees().rem_euclid(360.0);
    [v[0], c, h]
}

fn from_polar(v: [f64; 3]) -> [f64; 3] {
    let r = v[2].to_radians();
    [v[0], v[1] * r.cos(), v[1] * r.sin()]
}

/// sRGB (encoded, 0..1) to HSL with s and l in 0..1. Hue is NaN when powerless.
fn srgb_to_hsl(c: [f64; 3]) -> [f64; 3] {
    let max = c[0].max(c[1]).max(c[2]);
    let min = c[0].min(c[1]).min(c[2]);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d.abs() < 1e-9 {
        return [f64::NAN, 0.0, l];
    }
    let s = if l == 0.0 || l == 1.0 { 0.0 } else { (max - l) / l.min(1.0 - l) };
    let h = if max == c[0] {
        (c[1] - c[2]) / d + if c[1] < c[2] { 6.0 } else { 0.0 }
    } else if max == c[1] {
        (c[2] - c[0]) / d + 2.0
    } else {
        (c[0] - c[1]) / d + 4.0
    };
    [h * 60.0, s, l]
}

fn hsl_to_srgb(hsl: [f64; 3]) -> [f64; 3] {
    let h = if hsl[0].is_nan() { 0.0 } else { hsl[0].rem_euclid(360.0) };
    let (s, l) = (hsl[1], hsl[2]);
    let f = |n: f64| {
        let k = (n + h / 30.0) % 12.0;
        let a = s * l.min(1.0 - l);
        l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    };
    [f(0.0), f(8.0), f(4.0)]
}

fn srgb_to_hwb(c: [f64; 3]) -> [f64; 3] {
    let hsl = srgb_to_hsl(c);
    let w = c[0].min(c[1]).min(c[2]);
    let b = 1.0 - c[0].max(c[1]).max(c[2]);
    let h = if w + b >= 1.0 - 1e-9 { f64::NAN } else { hsl[0] };
    [h, w, b]
}

fn hwb_to_srgb(hwb: [f64; 3]) -> [f64; 3] {
    let (w, b) = (hwb[1], hwb[2]);
    if w + b >= 1.0 {
        let g = w / (w + b);
        return [g, g, g];
    }
    let rgb = hsl_to_srgb([hwb[0], 1.0, 0.5]);
    rgb.map(|v| v * (1.0 - w - b) + w)
}

/// Gamma-encoded sRGB (0..1) into `space`. A powerless hue comes back as NaN.
pub fn from_srgb(space: ColorSpace, c: [f64; 3]) -> [f64; 3] {
    let lin = || map3(c, srgb_to_linear);
    let xyz = || mul(&LIN_SRGB_TO_XYZ, lin());
    match space {
        ColorSpace::Srgb => c,
        ColorSpace::SrgbLinear => lin(),
        ColorSpace::DisplayP3 => map3(mul(&XYZ_TO_LIN_P3, xyz()), linear_to_srgb),
        ColorSpace::A98Rgb => map3(mul(&XYZ_TO_LIN_A98, xyz()), linear_to_a98),
        ColorSpace::ProphotoRgb => map3(mul(&XYZ50_TO_LIN_PROPHOTO, mul(&D65_TO_D50, xyz())), linear_to_prophoto),
        ColorSpace::Rec2020 => map3(mul(&XYZ_TO_LIN_2020, xyz()), linear_to_rec2020),
        ColorSpace::XyzD65 => xyz(),
        ColorSpace::XyzD50 => mul(&D65_TO_D50, xyz()),
        ColorSpace::Lab => xyz50_to_lab(mul(&D65_TO_D50, xyz())),
        ColorSpace::Oklab => xyz_to_oklab(xyz()),
        ColorSpace::Lch => {
            let mut p = to_polar(xyz50_to_lab(mul(&D65_TO_D50, xyz())));
            if p[1] < 0.0015 {
                p[2] = f64::NAN;
            }
            p
        }
        ColorSpace::Oklch => {
            let mut p = to_polar(xyz_to_oklab(xyz()));
            if p[1] < 1e-5 {
                p[2] = f64::NAN;
            }
            p
        }
        ColorSpace::Hsl => srgb_to_hsl(c),
        ColorSpace::Hwb => srgb_to_hwb(c),
    }
}

/// `space` coordinates back to gamma-encoded sRGB (unclipped).
pub fn to_srgb(space: ColorSpace, v: [f64; 3]) -> [f64; 3] {
    let from_xyz = |xyz: [f64; 3]| map3(mul(&XYZ_TO_LIN_SRGB, xyz), linear_to_srgb);
    match space {
        ColorSpace::Srgb => v,
        ColorSpace::SrgbLinear => map3(v, linear_to_srgb),
        ColorSpace::DisplayP3 => from_xyz(mul(&LIN_P3_TO_XYZ, map3(v, srgb_to_linear))),
        ColorSpace::A98Rgb => from_xyz(mul(&LIN_A98_TO_XYZ, map3(v, a98_to_linear))),
        ColorSpace::ProphotoRgb => from_xyz(mul(&D50_TO_D65, mul(&LIN_PROPHOTO_TO_XYZ50, map3(v, prophoto_to_linear)))),
        ColorSpace::Rec2020 => from_xyz(mul(&LIN_2020_TO_XYZ, map3(v, rec2020_to_linear))),
        ColorSpace::XyzD65 => from_xyz(v),
        ColorSpace::XyzD50 => from_xyz(mul(&D50_TO_D65, v)),
        ColorSpace::Lab => from_xyz(mul(&D50_TO_D65, lab_to_xyz50(v))),
        ColorSpace::Oklab => from_xyz(oklab_to_xyz(v)),
        ColorSpace::Lch => {
            let h = if v[2].is_nan() { 0.0 } else { v[2] };
            from_xyz(mul(&D50_TO_D65, lab_to_xyz50(from_polar([v[0], v[1], h]))))
        }
        ColorSpace::Oklch => {
            let h = if v[2].is_nan() { 0.0 } else { v[2] };
            from_xyz(oklab_to_xyz(from_polar([v[0], v[1], h])))
        }
        ColorSpace::Hsl => hsl_to_srgb(v),
        ColorSpace::Hwb => hwb_to_srgb(v),
    }
}

/// Moves hue `a` or `b` by a turn so that going from `a` to `b` follows `method`.
fn fix_hues(a: f64, b: f64, method: HueMethod) -> (f64, f64) {
    let (mut a, mut b) = (a.rem_euclid(360.0), b.rem_euclid(360.0));
    let d = b - a;
    match method {
        HueMethod::Shorter => {
            if d > 180.0 {
                a += 360.0;
            } else if d < -180.0 {
                b += 360.0;
            }
        }
        HueMethod::Longer => {
            if 0.0 < d && d < 180.0 {
                a += 360.0;
            } else if -180.0 < d && d <= 0.0 {
                b += 360.0;
            }
        }
        HueMethod::Increasing => {
            if d < 0.0 {
                b += 360.0;
            }
        }
        HueMethod::Decreasing => {
            if d > 0.0 {
                a += 360.0;
            }
        }
    }
    (a, b)
}

/// Blends straight-alpha sRGB colours `a` and `b` (components and alpha 0..1) at `t`
/// (0 = `a`) in `interp`, and returns a straight-alpha sRGB colour clipped to 0..1.
pub fn mix(interp: ColorInterp, a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let t = f64::from(t);
    let (aa, ab) = (f64::from(a[3]), f64::from(b[3]));
    let alpha = aa + (ab - aa) * t;
    if interp.space == ColorSpace::Srgb && interp.hue == HueMethod::Shorter {
        // Fast path: plain premultiplied sRGB.
        if alpha <= 0.0 {
            return [0.0; 4];
        }
        let mut out = [0.0f32; 4];
        for k in 0..3 {
            let v = (f64::from(a[k]) * aa + (f64::from(b[k]) * ab - f64::from(a[k]) * aa) * t) / alpha;
            out[k] = v.clamp(0.0, 1.0) as f32;
        }
        out[3] = alpha.clamp(0.0, 1.0) as f32;
        return out;
    }
    let srgb = |c: [f32; 4]| [f64::from(c[0]), f64::from(c[1]), f64::from(c[2])];
    let mut ca = from_srgb(interp.space, srgb(a));
    let mut cb = from_srgb(interp.space, srgb(b));
    let hue = interp.space.hue_index();
    if let Some(h) = hue {
        // A missing hue takes the other colour's (CSS Color 4 §12.2).
        match (ca[h].is_nan(), cb[h].is_nan()) {
            (true, true) => {
                ca[h] = 0.0;
                cb[h] = 0.0;
            }
            (true, false) => ca[h] = cb[h],
            (false, true) => cb[h] = ca[h],
            (false, false) => {}
        }
        let (x, y) = fix_hues(ca[h], cb[h], interp.hue);
        ca[h] = x;
        cb[h] = y;
    }
    let mut out = [0.0f64; 3];
    for k in 0..3 {
        out[k] = if Some(k) == hue {
            ca[k] + (cb[k] - ca[k]) * t
        } else if alpha > 0.0 {
            (ca[k] * aa + (cb[k] * ab - ca[k] * aa) * t) / alpha
        } else {
            ca[k] + (cb[k] - ca[k]) * t
        };
    }
    let rgb = to_srgb(interp.space, out);
    let ch = |v: f64| if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) as f32 };
    [ch(rgb[0]), ch(rgb[1]), ch(rgb[2]), alpha.clamp(0.0, 1.0) as f32]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f64; 3], b: [f64; 3], eps: f64) -> bool {
        a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() < eps)
    }

    #[test]
    fn round_trips_through_every_space() {
        let samples = [[1.0, 0.0, 0.0], [0.2, 0.6, 0.9], [0.5, 0.5, 0.5], [0.0, 0.0, 0.0], [1.0, 1.0, 1.0], [0.9, 0.8, 0.1]];
        let spaces = [
            ColorSpace::Srgb,
            ColorSpace::SrgbLinear,
            ColorSpace::DisplayP3,
            ColorSpace::A98Rgb,
            ColorSpace::ProphotoRgb,
            ColorSpace::Rec2020,
            ColorSpace::Lab,
            ColorSpace::Oklab,
            ColorSpace::XyzD65,
            ColorSpace::XyzD50,
            ColorSpace::Hsl,
            ColorSpace::Hwb,
            ColorSpace::Lch,
            ColorSpace::Oklch,
        ];
        for s in spaces {
            for c in samples {
                let back = to_srgb(s, from_srgb(s, c));
                assert!(close(back, c, 1e-4), "{s:?} {c:?} -> {back:?}");
            }
        }
    }

    #[test]
    fn known_values() {
        // sRGB red in OKLab and Lab (CSS Color 4 examples).
        let ok = from_srgb(ColorSpace::Oklab, [1.0, 0.0, 0.0]);
        assert!(close(ok, [0.62796, 0.22486, 0.12585], 2e-4), "{ok:?}");
        let lab = from_srgb(ColorSpace::Lab, [1.0, 0.0, 0.0]);
        assert!(close(lab, [54.29, 80.81, 69.89], 0.1), "{lab:?}");
        let p3 = from_srgb(ColorSpace::DisplayP3, [1.0, 0.0, 0.0]);
        assert!(close(p3, [0.9175, 0.2003, 0.1386], 2e-3), "{p3:?}");
    }

    #[test]
    fn hue_methods() {
        assert_eq!(fix_hues(10.0, 350.0, HueMethod::Shorter), (370.0, 350.0));
        assert_eq!(fix_hues(10.0, 50.0, HueMethod::Longer), (370.0, 50.0));
        assert_eq!(fix_hues(50.0, 10.0, HueMethod::Increasing), (50.0, 370.0));
        assert_eq!(fix_hues(10.0, 50.0, HueMethod::Decreasing), (370.0, 50.0));
    }

    #[test]
    fn oklab_midpoint_of_blue_and_white_is_not_purple_grey() {
        let m = mix(ColorInterp::OKLAB, [0.0, 0.0, 1.0, 1.0], [1.0, 1.0, 1.0, 1.0], 0.5);
        // sRGB mixing gives (0.5, 0.5, 1.0), a purplish blue; OKLab leans to sky blue
        // (green above red), about rgb(116, 163, 255) in other engines.
        assert!(m[2] > 0.99 && m[1] > m[0] + 0.1, "{m:?}");
        assert!((m[0] - 0.453).abs() < 0.01 && (m[1] - 0.638).abs() < 0.01, "{m:?}");
    }

    #[test]
    fn grey_takes_the_other_hue() {
        let interp = ColorInterp { space: ColorSpace::Hsl, hue: HueMethod::Shorter };
        // white (powerless hue) to red: hsl(0 50% 75%), a pink, never a cyan.
        let m = mix(interp, [1.0, 1.0, 1.0, 1.0], [1.0, 0.0, 0.0, 1.0], 0.5);
        assert!((m[0] - 0.875).abs() < 1e-3 && (m[1] - 0.625).abs() < 1e-3 && (m[1] - m[2]).abs() < 1e-3, "{m:?}");
    }

    #[test]
    fn transparent_does_not_darken() {
        let m = mix(ColorInterp::OKLAB, [1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0, 0.0], 0.5);
        assert!(m[0] > 0.99 && m[1] < 0.01 && (m[3] - 0.5).abs() < 1e-6, "{m:?}");
    }

    #[test]
    fn parses_interpolation() {
        assert_eq!(
            ColorInterp::parse(&["oklch", "longer", "hue"]),
            Some(ColorInterp { space: ColorSpace::Oklch, hue: HueMethod::Longer })
        );
        assert_eq!(ColorInterp::parse(&["srgb"]), Some(ColorInterp::SRGB));
        assert_eq!(ColorInterp::parse(&["oklab", "longer", "hue"]), None);
        assert_eq!(ColorInterp::parse(&["nope"]), None);
    }
}
