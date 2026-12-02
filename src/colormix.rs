//! 颜色混合器：按颜色分区调节色相、饱和度与明度。
//!
//! 像素转成 HSL 后按色相归属分区，分区边界上的权重平滑过渡，
//! 各分区的调整按权重叠加后一次性写回，避免同一边界被重复调整。

use image::RgbaImage;

/// 颜色分区：色相环上的八段。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Band {
    Red,
    Yellow,
    Orange,
    Green,
    Aqua,
    Blue,
    Purple,
    Magenta,
}

/// 分区数量。
pub const BAND_COUNT: usize = 8;

/// 分区边界的过渡宽度（度）。
const FEATHER: f32 = 12.0;

/// 彩度达到该值时分区调整完全生效，低于此值按比例减弱。
const CHROMA_RANGE: f32 = 0.12;

/// 明度滑块满量程对应的明度增量。
const MAX_LUMINANCE: f32 = 0.4;

/// 色相滑块的取值范围（度）。
pub const HUE_RANGE: f32 = 40.0;

impl Band {
    /// 界面上的排列顺序。
    pub const ALL: [Band; BAND_COUNT] = [
        Band::Red,
        Band::Yellow,
        Band::Orange,
        Band::Green,
        Band::Aqua,
        Band::Blue,
        Band::Purple,
        Band::Magenta,
    ];

    /// 分区在调整表里的下标。
    pub fn index(self) -> usize {
        match self {
            Band::Red => 0,
            Band::Yellow => 1,
            Band::Orange => 2,
            Band::Green => 3,
            Band::Aqua => 4,
            Band::Blue => 5,
            Band::Purple => 6,
            Band::Magenta => 7,
        }
    }

    /// 分区名称。
    pub fn label(self) -> &'static str {
        match self {
            Band::Red => "Red",
            Band::Yellow => "Yellow",
            Band::Orange => "Orange",
            Band::Green => "Green",
            Band::Aqua => "Aqua",
            Band::Blue => "Blue",
            Band::Purple => "Purple",
            Band::Magenta => "Magenta",
        }
    }

    /// 分区在色相环上的中心角（度）。
    fn center(self) -> f32 {
        match self {
            Band::Red => 0.0,
            Band::Orange => 30.0,
            Band::Yellow => 60.0,
            Band::Green => 120.0,
            Band::Aqua => 180.0,
            Band::Blue => 225.0,
            Band::Purple => 270.0,
            Band::Magenta => 320.0,
        }
    }

    /// 分区半宽（度）：核心区间的半径，相邻分区的核心首尾相接。
    fn half_width(self) -> f32 {
        match self {
            Band::Red => 15.0,
            Band::Orange => 15.0,
            Band::Yellow => 15.0,
            Band::Green => 40.0,
            Band::Aqua => 20.0,
            Band::Blue => 23.0,
            Band::Purple => 25.0,
            Band::Magenta => 25.0,
        }
    }

    /// 该色相落在本分区的权重：核心内为 1，越过边界后按过渡带衰减到 0。
    fn weight(self, hue: f32) -> f32 {
        let distance = angular_distance(hue, self.center());
        let raw = ((self.half_width() + FEATHER - distance) / FEATHER).clamp(0.0, 1.0);
        smoothstep(raw)
    }

    /// 分区代表色，用于界面上的色块。
    pub fn swatch(self) -> [u8; 3] {
        match self {
            Band::Red => [219, 68, 55],
            Band::Yellow => [230, 197, 61],
            Band::Orange => [240, 146, 51],
            Band::Green => [77, 187, 111],
            Band::Aqua => [60, 195, 205],
            Band::Blue => [62, 116, 230],
            Band::Purple => [150, 96, 216],
            Band::Magenta => [214, 79, 194],
        }
    }
}

/// 单个分区的调整量。
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Adjust {
    /// 色相偏移（度），正数朝绿色方向转。
    pub hue: f32,
    /// 饱和度增减（-100~100）。
    pub saturation: f32,
    /// 明度增减（-100~100）。
    pub luminance: f32,
}

/// 八个分区的调整量。
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct ColorMixer {
    /// 与 `Band::ALL` 下标一一对应的调整量。
    pub bands: [Adjust; BAND_COUNT],
}

impl ColorMixer {
    /// 是否没有做任何调整。
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// 指定分区的调整量。
    pub fn get(&self, band: Band) -> Adjust {
        self.bands[band.index()]
    }

    /// 写回指定分区的调整量。
    pub fn set(&mut self, band: Band, adjust: Adjust) {
        self.bands[band.index()] = adjust;
    }

    /// 把调整套到整张图上，透明度保持不变。
    pub fn apply(&self, img: &RgbaImage) -> RgbaImage {
        if self.is_default() {
            return img.clone();
        }
        let mut out = img.clone();
        for pixel in out.pixels_mut() {
            let (hue, sat, lum) = rgb_to_hsl(pixel.0[0], pixel.0[1], pixel.0[2]);
            let (hue_shift, sat_delta, lum_delta) = self.accumulate(hue);
            if hue_shift == 0.0 && sat_delta == 0.0 && lum_delta == 0.0 {
                continue;
            }
            // 近中性像素的色相不稳定，按彩度减弱色相与明度的影响。
            let chroma = smoothstep((sat / CHROMA_RANGE).clamp(0.0, 1.0));
            let rgb = hsl_to_rgb(
                (hue + hue_shift * chroma).rem_euclid(360.0),
                (sat * (1.0 + sat_delta)).clamp(0.0, 1.0),
                // 明度按亮度的平方根缩放：暗部少动，亮部多动。
                (lum + lum_delta * chroma * lum.max(0.05).sqrt()).clamp(0.0, 1.0),
            );
            pixel.0[0] = rgb[0];
            pixel.0[1] = rgb[1];
            pixel.0[2] = rgb[2];
        }
        out
    }

    /// 按色相算出该像素受到的调整量：权重归一化后叠加各分区的调整。
    fn accumulate(&self, hue: f32) -> (f32, f32, f32) {
        let mut weights = [0.0f32; BAND_COUNT];
        let mut total = 0.0;
        for (i, band) in Band::ALL.iter().enumerate() {
            let w = band.weight(hue);
            weights[i] = w;
            total += w;
        }
        // 权重之和恒为零说明该色相不落在任何分区内，保持原样。
        if total <= f32::EPSILON {
            return (0.0, 0.0, 0.0);
        }
        let mut hue_shift = 0.0;
        let mut sat_delta = 0.0;
        let mut lum_delta = 0.0;
        for (i, adjust) in self.bands.iter().enumerate() {
            let weight = weights[i] / total;
            hue_shift += weight * adjust.hue;
            sat_delta += weight * adjust.saturation / 100.0;
            lum_delta += weight * adjust.luminance / 100.0 * MAX_LUMINANCE;
        }
        (hue_shift, sat_delta, lum_delta)
    }
}

/// RGB 转 HSL：色相 0~360 度，饱和度与明度 0~1。
fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let r = r as f32 / 255.0;
    let g = g as f32 / 255.0;
    let b = b as f32 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let lum = (max + min) * 0.5;
    let delta = max - min;
    if delta <= f32::EPSILON {
        return (0.0, 0.0, lum);
    }
    let sat = delta / (1.0 - (2.0 * lum - 1.0).abs());
    let hue = if max == r {
        ((g - b) / delta).rem_euclid(6.0)
    } else if max == g {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    };
    (hue * 60.0, sat, lum)
}

/// HSL 转 RGB。
fn hsl_to_rgb(hue: f32, sat: f32, lum: f32) -> [u8; 3] {
    let chroma = (1.0 - (2.0 * lum - 1.0).abs()) * sat;
    let sector = (hue / 60.0).rem_euclid(6.0);
    let x = chroma * (1.0 - (sector % 2.0 - 1.0).abs());
    let (r, g, b) = match sector as u32 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let m = lum - chroma * 0.5;
    [
        ((r + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

/// 两个色相角之间的最短夹角（度）。
fn angular_distance(a: f32, b: f32) -> f32 {
    let delta = (a - b).abs() % 360.0;
    delta.min(360.0 - delta)
}

/// 平滑插值：两端速度为零，权重过渡不会突变。
fn smoothstep(x: f32) -> f32 {
    x * x * (3.0 - 2.0 * x)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 按色相造一个纯色像素。
    fn pixel(hue: f32, sat: f32, lum: f32) -> [u8; 3] {
        hsl_to_rgb(hue.rem_euclid(360.0), sat, lum)
    }

    /// 造一张单像素图。
    fn sample(rgb: [u8; 3]) -> RgbaImage {
        let mut img = RgbaImage::new(1, 1);
        img.put_pixel(0, 0, image::Rgba([rgb[0], rgb[1], rgb[2], 255]));
        img
    }

    /// 读回像素的 HSL。
    fn read_hsl(img: &RgbaImage) -> (f32, f32, f32) {
        let p = img.get_pixel(0, 0).0;
        rgb_to_hsl(p[0], p[1], p[2])
    }

    #[test]
    fn default_mixer_keeps_pixels() {
        let img = sample(pixel(0.0, 1.0, 0.5));
        let out = ColorMixer::default().apply(&img);
        assert_eq!(out.get_pixel(0, 0).0, img.get_pixel(0, 0).0);
    }

    #[test]
    fn red_band_hue_moves_toward_green() {
        let mut mixer = ColorMixer::default();
        mixer.set(
            Band::Red,
            Adjust {
                hue: 30.0,
                ..Default::default()
            },
        );
        let out = mixer.apply(&sample(pixel(0.0, 1.0, 0.5)));
        let (hue, _, _) = read_hsl(&out);
        assert!((hue - 30.0).abs() < 1.0, "色相应接近 30 度，实际 {hue}");
    }

    #[test]
    fn green_band_leaves_red_untouched() {
        let mut mixer = ColorMixer::default();
        mixer.set(
            Band::Green,
            Adjust {
                hue: 30.0,
                ..Default::default()
            },
        );
        let out = mixer.apply(&sample(pixel(0.0, 1.0, 0.5)));
        let (hue, _, _) = read_hsl(&out);
        assert!(
            (hue - 0.0).abs() < 1.0,
            "红色像素不应被绿色分区影响，实际 {hue}"
        );
    }

    #[test]
    fn saturation_scales_channel_only() {
        let mut mixer = ColorMixer::default();
        mixer.set(
            Band::Red,
            Adjust {
                saturation: -100.0,
                ..Default::default()
            },
        );
        let out = mixer.apply(&sample(pixel(0.0, 1.0, 0.5)));
        let (_, sat, _) = read_hsl(&out);
        assert!(sat < 0.01, "饱和度应被压到接近 0，实际 {sat}");
    }

    #[test]
    fn luminance_scales_lightness() {
        let mut mixer = ColorMixer::default();
        mixer.set(
            Band::Red,
            Adjust {
                luminance: 50.0,
                ..Default::default()
            },
        );
        let out = mixer.apply(&sample(pixel(0.0, 1.0, 0.5)));
        let (_, _, lum) = read_hsl(&out);
        // 明度按亮度的平方根缩放：0.5 明度加 0.2×√0.5。
        let expected = 0.5 + 0.2 * 0.5f32.sqrt();
        assert!(
            (lum - expected).abs() < 0.02,
            "明度应接近 {expected}，实际 {lum}"
        );
    }

    #[test]
    fn gray_pixels_are_untouched() {
        let mut mixer = ColorMixer::default();
        mixer.set(
            Band::Red,
            Adjust {
                hue: 60.0,
                saturation: -100.0,
                luminance: 100.0,
            },
        );
        let out = mixer.apply(&sample([128, 128, 128]));
        assert_eq!(out.get_pixel(0, 0).0, [128, 128, 128, 255]);
    }

    #[test]
    fn alpha_is_preserved() {
        let mut img = RgbaImage::new(1, 1);
        img.put_pixel(0, 0, image::Rgba([255, 0, 0, 77]));
        let mut mixer = ColorMixer::default();
        mixer.set(
            Band::Red,
            Adjust {
                luminance: 50.0,
                ..Default::default()
            },
        );
        let out = mixer.apply(&img);
        assert_eq!(out.get_pixel(0, 0).0[3], 77);
    }

    #[test]
    fn boundary_weights_are_continuous() {
        let mut mixer = ColorMixer::default();
        mixer.set(
            Band::Red,
            Adjust {
                hue: 60.0,
                ..Default::default()
            },
        );
        // 红色与橙色的分界在 30 度附近，两侧色相偏移应连续过渡。
        let mut previous: Option<f32> = None;
        for step in 0..=30 {
            let hue = 20.0 + step as f32;
            let out = mixer.apply(&sample(pixel(hue, 1.0, 0.5)));
            let (moved, _, _) = read_hsl(&out);
            // 偏移量归一到 -180~180 度，回绕时不产生假跳变。
            let mut shift = (moved - hue).rem_euclid(360.0);
            if shift > 180.0 {
                shift -= 360.0;
            }
            if let Some(last) = previous {
                assert!(
                    (shift - last).abs() < 12.0,
                    "色相 {hue} 处的偏移 {shift} 与上一步 {last} 跳变过大"
                );
            }
            previous = Some(shift);
        }
    }

    #[test]
    fn every_band_covers_part_of_the_hue_circle() {
        let mut mixer = ColorMixer::default();
        for band in Band::ALL {
            mixer.set(
                band,
                Adjust {
                    luminance: 100.0,
                    ..Default::default()
                },
            );
        }
        // 八个分区合起来覆盖整个色相环，任意色相都要被某个分区影响。
        for step in 0..72 {
            let hue = step as f32 * 5.0;
            let out = mixer.apply(&sample(pixel(hue, 1.0, 0.5)));
            let (_, _, lum) = read_hsl(&out);
            assert!(lum > 0.6, "色相 {hue} 处没有被任何分区覆盖，明度 {lum}");
        }
    }
}
