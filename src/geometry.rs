//! 图片缩放的几何计算：把原始像素尺寸映射到视口，并维护缩放挡位。

/// 最小显示比例（百分比，相对原始像素）。
pub const MIN_ZOOM: f32 = 5.0;
/// 最大显示比例（百分比，相对原始像素）。
pub const MAX_ZOOM: f32 = 800.0;

/// 等比适配视口：整体小于视口时保持原始像素尺寸，否则缩小到视口内。
pub fn fit_px(original: [usize; 2], avail_px: [f32; 2]) -> [f32; 2] {
    let (w, h) = (original[0] as f32, original[1] as f32);
    if w <= avail_px[0] && h <= avail_px[1] {
        [w, h]
    } else {
        let s = (avail_px[0] / w).min(avail_px[1] / h);
        [w * s, h * s]
    }
}

/// 纹理边长不能超过 GPU 上限，超限时等比缩小。
pub fn clamp_to_max(px: [f32; 2], max_side: usize) -> [f32; 2] {
    let longest = px[0].max(px[1]);
    if longest > max_side as f32 {
        let s = max_side as f32 / longest;
        [px[0] * s, px[1] * s]
    } else {
        px
    }
}

/// 适配视口时的显示比例（百分比，100% 表示原始像素 1:1 显示）。
pub fn fit_scale_pct(original: [usize; 2], avail_px: [f32; 2]) -> f32 {
    let fitted = fit_px(original, avail_px);
    let width = original[0].max(1) as f32;
    (fitted[0] / width * 100.0).clamp(MIN_ZOOM, 100.0)
}

/// 平铺窗口的显示比例：等比缩放到刚好不超过视口，允许放大到超过原始像素。
///
/// 与 `fit_scale_pct` 的区别是不封顶 100%：小图会被放大铺满窗口。
pub fn tile_scale_pct(original: [usize; 2], avail_px: [f32; 2]) -> f32 {
    let width = original[0].max(1) as f32;
    let height = original[1].max(1) as f32;
    let s = (avail_px[0] / width).min(avail_px[1] / height);
    (s * 100.0).clamp(MIN_ZOOM, MAX_ZOOM)
}

/// 按显示比例换算纹理像素尺寸，并受 GPU 纹理上限约束。
pub fn scale_px(original: [usize; 2], pct: f32, max_side: usize) -> [f32; 2] {
    let s = pct / 100.0;
    clamp_to_max([original[0] as f32 * s, original[1] as f32 * s], max_side)
}

/// 缩放挡位：以 `anchor`（起始适配比例）为基准的等差阶梯，100% 单独占一档。
///
/// 例如基准 85%、步进 10% 时，放大依次为 85%→95%→100%→110%→120%。
pub fn zoom_gear(anchor: f32, current: f32, step: f32, dir: i32) -> f32 {
    let step = step.clamp(1.0, 100.0);
    const EPS: f32 = 0.5;
    let next = if dir > 0 {
        if current > 100.0 + EPS {
            current + step
        } else if (current - 100.0).abs() <= EPS {
            100.0 + step
        } else {
            let next = current + step;
            if next >= 100.0 - EPS { 100.0 } else { next }
        }
    } else if current > 100.0 + EPS {
        let next = current - step;
        if next <= 100.0 + EPS { 100.0 } else { next }
    } else if (current - 100.0).abs() <= EPS {
        // 100% 往下取基准阶梯中低于 100% 的最大一档。
        let steps = ((100.0 - anchor) / step).floor();
        let mut next = anchor + steps * step;
        if next >= 100.0 - EPS {
            next -= step;
        }
        next
    } else {
        current - step
    };
    next.clamp(MIN_ZOOM, MAX_ZOOM)
}

/// 单轴的缩放锚点修正：缩小前先判断会不会露出空白，必要时挪动缩放中心。
///
/// 缩小让图片相对视口变小，锚在光标上的图片会滑出视口，视口边缘于是留下一条空白。
/// 这里按目标比例算出缩小后的偏移，越界时改用刚好盖住视口的锚点，缩放全程不留空白。
///
/// `s_cur`/`s_next` 是当前与目标缩放比例（1 表示原始像素 1:1），
/// `image`/`view` 是图片与视口尺寸（原始像素），
/// `pan` 是当前偏移（原始像素，相对视口中心），
/// `cursor` 是光标位置（原始像素，相对视口中心），
/// `img` 是光标下的图像点（原始像素，相对图片中心）。
/// 返回修正后的 (cursor, img)。
pub fn adjust_anchor(
    s_cur: f32,
    s_next: f32,
    image: f32,
    view: f32,
    pan: f32,
    cursor: f32,
    img: f32,
) -> (f32, f32) {
    if image <= 0.0 || view <= 0.0 {
        return (cursor, img);
    }
    // 图片刚好铺满视口时的缩放比例。
    let fit = view / image;
    // 图片已装进视口（此后只会居中）或本次是放大：都不会露出空白，保持原样。
    if s_cur <= fit || s_next >= s_cur {
        return (cursor, img);
    }
    // 该缩放下允许的最大偏移：图片超出视口的一半。
    let limit = |s: f32| ((image * s - view) * 0.5).max(0.0);
    // 当前偏移越界时先夹回来，避免带着空白继续缩放。
    let pan = pan.clamp(-limit(s_cur), limit(s_cur));
    if s_next >= fit {
        // 目标缩放下图片仍大于视口：终点挪到刚好盖住视口的位置。
        let natural = cursor - img * s_next;
        let target = natural.clamp(-limit(s_next), limit(s_next));
        // 终点本来就在范围内：锚点保持不变。
        if (target - natural).abs() <= 0.001 {
            return (cursor, img);
        }
        let u = (target - pan) / (s_cur - s_next);
        return (pan + u * s_cur, u);
    }
    // 目标缩放下图片已小于视口：锚点直线改从「图片刚好铺满视口」处出发。
    let u = -pan / (s_cur - fit);
    (u * fit, u)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_image_keeps_original_pixels() {
        assert_eq!(fit_px([120, 90], [800.0, 600.0]), [120.0, 90.0]);
    }

    #[test]
    fn large_image_scales_into_viewport() {
        let scaled = fit_px([3000, 2000], [600.0, 600.0]);
        assert_eq!(scaled, [600.0, 400.0]);
    }

    #[test]
    fn texture_side_is_capped() {
        assert_eq!(clamp_to_max([9000.0, 4500.0], 4096), [4096.0, 2048.0]);
        assert_eq!(clamp_to_max([900.0, 450.0], 4096), [900.0, 450.0]);
    }

    #[test]
    fn fit_scale_is_percentage_of_original_pixels() {
        assert_eq!(fit_scale_pct([120, 90], [800.0, 600.0]), 100.0);
        assert_eq!(fit_scale_pct([3000, 2000], [600.0, 600.0]), 20.0);
    }

    #[test]
    fn tile_scale_fills_window_and_allows_enlarge() {
        // 大图缩到视口内：2000x1500 放进 800x600 得到 800x600。
        assert!((tile_scale_pct([2000, 1500], [800.0, 600.0]) - 40.0).abs() < 0.01);
        // 小图允许放大：100x100 放进 800x600 后按高度铺满。
        assert!((tile_scale_pct([100, 100], [800.0, 600.0]) - 600.0).abs() < 0.01);
    }

    #[test]
    fn scale_px_follows_percentage_and_caps_side() {
        assert_eq!(scale_px([1000, 500], 50.0, 4096), [500.0, 250.0]);
        let capped = scale_px([9000, 9000], 200.0, 4096);
        assert!((capped[0] - 4096.0).abs() < 0.01 && (capped[1] - 4096.0).abs() < 0.01);
    }

    #[test]
    fn zoom_in_snaps_to_hundred_percent_gear() {
        let anchor = 85.0;
        let mut level = anchor;
        let mut seen = vec![level];
        for _ in 0..4 {
            level = zoom_gear(anchor, level, 10.0, 1);
            seen.push(level);
        }
        assert_eq!(seen, vec![85.0, 95.0, 100.0, 110.0, 120.0]);
    }

    #[test]
    fn zoom_out_returns_to_previous_gear() {
        let anchor = 85.0;
        assert_eq!(zoom_gear(anchor, 100.0, 10.0, -1), 95.0);
        assert_eq!(zoom_gear(anchor, 95.0, 10.0, -1), 85.0);
        assert_eq!(zoom_gear(anchor, 85.0, 10.0, -1), 75.0);
        assert_eq!(zoom_gear(anchor, 110.0, 10.0, -1), 100.0);
    }

    #[test]
    fn zoom_out_from_hundred_percent_uses_anchor_ladder() {
        assert_eq!(zoom_gear(100.0, 100.0, 10.0, -1), 90.0);
        // 基准 70% 的阶梯为 70/80/90/100，100% 往下取 90%。
        assert_eq!(zoom_gear(70.0, 100.0, 10.0, -1), 90.0);
    }

    /// 锚点直线在缩放比例 s 下的图片中心偏移。
    fn line(cursor: f32, img: f32, s: f32) -> f32 {
        cursor - img * s
    }

    #[test]
    fn zoom_in_keeps_anchor_unchanged() {
        let (cursor, img) = adjust_anchor(0.5, 0.6, 10000.0, 1000.0, 2000.0, 250.0, -3500.0);
        assert_eq!((cursor, img), (250.0, -3500.0));
    }

    #[test]
    fn zoom_out_without_blank_keeps_anchor_unchanged() {
        // 图片远大于视口时缩小不会露边，锚点保持不变。
        let (cursor, img) = adjust_anchor(0.5, 0.4, 10000.0, 1000.0, 0.0, 250.0, 500.0);
        assert_eq!((cursor, img), (250.0, 500.0));
    }

    #[test]
    fn fitting_image_keeps_anchor_unchanged() {
        // 图片装得进视口：始终按视口中心缩放，不做修正。
        let (cursor, img) = adjust_anchor(0.5, 0.4, 1000.0, 1000.0, 0.0, 250.0, 500.0);
        assert_eq!((cursor, img), (250.0, 500.0));
    }

    #[test]
    fn zoom_out_moves_center_when_blank_would_appear() {
        // 长图缩到 40%：自然偏移 1650 会超出上限 1500，顶部露出空白。
        let (cursor, img) = adjust_anchor(0.5, 0.4, 10000.0, 1000.0, 2000.0, 250.0, -3500.0);
        assert!(
            (line(cursor, img, 0.4) - 1500.0).abs() < 0.01,
            "终点应贴在上限上"
        );
        // 修正后整条锚点直线都在覆盖范围内，缩放全程不留空白。
        for step in 0..=10 {
            let s = 0.5 - step as f32 * 0.01;
            let limit = (10000.0 * s - 1000.0) * 0.5;
            assert!(
                line(cursor, img, s).abs() <= limit + 0.01,
                "缩放到 {s} 时偏移超出上限：{} > {limit}",
                line(cursor, img, s)
            );
        }
    }

    #[test]
    fn zoom_out_below_fit_starts_from_centered_anchor() {
        // 目标缩放下图片小于视口：锚点直线改从「刚好铺满视口」处出发。
        let (cursor, img) = adjust_anchor(0.2, 0.05, 10000.0, 1000.0, 500.0, 250.0, -1250.0);
        assert!(
            (line(cursor, img, 0.1) - 0.0).abs() < 0.01,
            "铺满视口时应居中"
        );
        assert!(
            (line(cursor, img, 0.2) - 500.0).abs() < 0.01,
            "当前偏移应保持不变"
        );
    }
}
