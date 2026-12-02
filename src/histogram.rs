//! 颜色直方图：按通道统计亮度分布，用于信息面板里的 RGB 曲线。
//!
//! 采样策略与 lightcraft 的 raster/histogram 一致：桶数为 256，
//! 像素过多时按步长抽样，把参与统计的像素数压到一百万以内。

use image::RgbaImage;

/// 每个通道的桶数，与亮度级 0~255 一一对应。
pub const BINS: usize = 256;

/// 参与统计的像素数上限，超出则按步长抽样。
const SAMPLE_LIMIT: u64 = 1_000_000;

/// 各通道的亮度分布。
#[derive(Clone, PartialEq, Debug)]
pub struct Histogram {
    /// 红通道的计数。
    pub r: [u32; BINS],
    /// 绿通道的计数。
    pub g: [u32; BINS],
    /// 蓝通道的计数。
    pub b: [u32; BINS],
    /// 实际参与统计的像素数。
    pub total: u32,
}

impl Histogram {
    /// 统计整幅图片的直方图。
    pub fn of_image(image: &RgbaImage) -> Histogram {
        let mut hist = Histogram {
            r: [0; BINS],
            g: [0; BINS],
            b: [0; BINS],
            total: 0,
        };
        let pixels = image.width() as u64 * image.height() as u64;
        // 步长取平方根：横纵各跳同样步数，采样量落在上限附近。
        let step = ((pixels as f64 / SAMPLE_LIMIT as f64).sqrt().ceil() as u64).max(1);
        let raw = image.as_raw();
        let width = image.width() as usize;
        for y in (0..image.height()).step_by(step as usize) {
            for x in (0..image.width()).step_by(step as usize) {
                let index = (y as usize * width + x as usize) * 4;
                hist.r[raw[index] as usize] += 1;
                hist.g[raw[index + 1] as usize] += 1;
                hist.b[raw[index + 2] as usize] += 1;
                hist.total += 1;
            }
        }
        hist
    }

    /// 三个通道里的最大计数，用于把三条曲线归一化到同一高度。
    pub fn peak(&self) -> u32 {
        self.r
            .iter()
            .chain(self.g.iter())
            .chain(self.b.iter())
            .copied()
            .max()
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 纯色图片的计数全部落在一个桶里。
    #[test]
    fn solid_color_lands_in_one_bin() {
        let image = RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255]));
        let hist = Histogram::of_image(&image);
        assert_eq!(hist.total, 64);
        assert_eq!(hist.r[10], 64);
        assert_eq!(hist.g[20], 64);
        assert_eq!(hist.b[30], 64);
        assert_eq!(hist.peak(), 64);
    }

    /// 左右两半不同颜色时，两个桶各占一半。
    #[test]
    fn two_halves_split_the_counts() {
        let mut image = RgbaImage::new(10, 10);
        for y in 0..10 {
            for x in 0..10 {
                let value = if x < 5 { 0 } else { 255 };
                image.put_pixel(x, y, image::Rgba([value, value, value, 255]));
            }
        }
        let hist = Histogram::of_image(&image);
        assert_eq!(hist.r[0], 50);
        assert_eq!(hist.r[255], 50);
    }

    /// 像素数超过上限时按步长抽样，参与统计的像素数随之下降。
    #[test]
    fn large_image_is_sampled() {
        let image = RgbaImage::from_pixel(2000, 2000, image::Rgba([1, 2, 3, 255]));
        let hist = Histogram::of_image(&image);
        assert!(hist.total > 0);
        assert!(
            hist.total < 4_000_000,
            "抽样后参与统计的像素应少于总数：{}",
            hist.total
        );
        assert_eq!(hist.r[1], hist.total);
    }
}
