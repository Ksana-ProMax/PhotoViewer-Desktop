//! 用户设置：背景色、预缓存张数、控制栏显隐、缩放步进与 OCR 选项。
//! 设置写入 eframe 的持久化存储，程序退出后自动恢复。

use std::collections::BTreeMap;

use eframe::egui::Color32;
use serde::{Deserialize, Serialize};

/// 持久化存储中保存设置的键名。
const STORAGE_KEY: &str = "settings";
/// embedding 记录库容量下限。
pub const EMBED_CAP_MIN: usize = 100;
/// embedding 记录库容量上限。
pub const EMBED_CAP_MAX: usize = 100_000;
/// embedding 记录库默认容量。
pub const EMBED_CAP_DEFAULT: usize = 10_000;
/// 相似度查找的结果条数下限。
pub const EMBED_TOP_K_MIN: usize = 1;
/// 相似度查找的结果条数上限。
pub const EMBED_TOP_K_MAX: usize = 10;
/// 相似度查找的结果条数默认值。
pub const EMBED_TOP_K_DEFAULT: usize = 4;

/// 旧存档缺少容量字段时的取值。
fn default_embed_cap() -> usize {
    EMBED_CAP_DEFAULT
}

/// 旧存档缺少结果条数字段时的取值。
fn default_embed_top_k() -> usize {
    EMBED_TOP_K_DEFAULT
}

/// 画布背景色。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Background {
    White,
    Black,
    Beige,
    LightGray,
}

impl Background {
    /// 全部可选背景色，顺序即设置界面中的顺序。
    pub const ALL: [Background; 4] = [
        Background::White,
        Background::Black,
        Background::Beige,
        Background::LightGray,
    ];

    /// 界面显示名。
    pub fn label(self) -> &'static str {
        match self {
            Background::White => "白色",
            Background::Black => "黑色",
            Background::Beige => "米色",
            Background::LightGray => "浅灰色",
        }
    }

    /// 背景色。
    pub fn color(self) -> Color32 {
        match self {
            Background::White => Color32::from_rgb(255, 255, 255),
            Background::Black => Color32::from_rgb(16, 16, 16),
            Background::Beige => Color32::from_rgb(240, 232, 214),
            Background::LightGray => Color32::from_rgb(211, 211, 211),
        }
    }

    /// 背景上的前景色，保证图标与文字可读。
    pub fn foreground(self) -> Color32 {
        match self {
            Background::Black => Color32::from_rgb(232, 232, 232),
            _ => Color32::from_rgb(48, 44, 40),
        }
    }

    /// 窗口内控件的常态底色：前景色的低透明度版本，叠在背景色上。
    pub fn widget_fill(self) -> Color32 {
        let fg = self.foreground();
        Color32::from_rgba_unmultiplied(fg.r(), fg.g(), fg.b(), 36)
    }

    /// 窗口内控件的悬停底色，比常态稍深。
    pub fn widget_fill_hover(self) -> Color32 {
        let fg = self.foreground();
        Color32::from_rgba_unmultiplied(fg.r(), fg.g(), fg.b(), 72)
    }

    /// 对话区块的加深底色：在背景色基础上按比例压暗，深色背景也留出固定差值。
    pub fn block_fill(self) -> Color32 {
        let color = self.color();
        let darken = |value: u8| value.saturating_sub(value / 100 * 15 + 6);
        Color32::from_rgb(darken(color.r()), darken(color.g()), darken(color.b()))
    }
}

/// OCR 文本框的颜色。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum BoxColor {
    Blue,
    Red,
    Green,
    Black,
    White,
}

impl BoxColor {
    /// 全部可选颜色，顺序即设置界面中的顺序。
    pub const ALL: [BoxColor; 5] = [
        BoxColor::Blue,
        BoxColor::Red,
        BoxColor::Green,
        BoxColor::Black,
        BoxColor::White,
    ];

    /// 界面显示名。
    pub fn label(self) -> &'static str {
        match self {
            BoxColor::Blue => "蓝色",
            BoxColor::Red => "红色",
            BoxColor::Green => "绿色",
            BoxColor::Black => "黑色",
            BoxColor::White => "白色",
        }
    }

    /// 框的颜色。
    pub fn color(self) -> Color32 {
        match self {
            BoxColor::Blue => Color32::from_rgb(0, 120, 255),
            BoxColor::Red => Color32::from_rgb(220, 40, 40),
            BoxColor::Green => Color32::from_rgb(30, 160, 60),
            BoxColor::Black => Color32::from_rgb(0, 0, 0),
            BoxColor::White => Color32::from_rgb(255, 255, 255),
        }
    }
}

/// 应用设置。
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Settings {
    pub background: Background,
    /// 前后各预缓存的图片张数。
    pub cache_count: usize,
    /// 是否自动隐藏底部控制栏。
    pub hide_controls: bool,
    /// 滚轮缩放一档的百分比。
    pub zoom_step: f32,
    /// OCR 文本框的颜色。
    pub ocr_box_color: BoxColor,
    /// OCR 结果缓存的图片张数上限。
    pub ocr_cache_cap: usize,
    /// 切换图片时是否自动保存未保存的编辑。
    #[serde(default)]
    pub auto_save_edit: bool,
    /// 图片与窗口四边的间距（物理像素）。
    #[serde(default)]
    pub padding: u32,
    /// embedding 记录库的最大记录数。
    /// 旧存档没有这个字段时取默认容量，而不是 0。
    #[serde(default = "default_embed_cap")]
    pub embed_db_cap: usize,
    /// 打开图片时是否自动计算向量。
    #[serde(default)]
    pub auto_embed: bool,
    /// 相似度查找返回的结果条数。
    /// 旧存档没有这个字段时取默认条数，而不是 0。
    #[serde(default = "default_embed_top_k")]
    pub embed_top_k: usize,
    /// 模型文件路径覆盖：键见 model_paths::ModelFile::key，空串视为未设置。
    #[serde(default)]
    pub model_paths: BTreeMap<String, String>,
    /// 是否禁用 CPU 推理：模型只能用 CPU 时直接拒绝推理。
    #[serde(default)]
    pub no_cpu_inference: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            background: Background::Beige,
            cache_count: 1,
            hide_controls: false,
            zoom_step: 10.0,
            ocr_box_color: BoxColor::Blue,
            ocr_cache_cap: crate::ocr_cache::DEFAULT_CACHE_CAP,
            auto_save_edit: false,
            padding: 0,
            embed_db_cap: EMBED_CAP_DEFAULT,
            auto_embed: false,
            embed_top_k: EMBED_TOP_K_DEFAULT,
            model_paths: BTreeMap::new(),
            no_cpu_inference: false,
        }
    }
}

impl Settings {
    /// 从持久化存储读取设置；没有存档或存档损坏时返回默认值。
    pub fn load(storage: Option<&dyn eframe::Storage>) -> Self {
        let Some(storage) = storage else {
            return Self::default();
        };
        if storage.get_string(STORAGE_KEY).is_none() {
            eprintln!("[settings] 首次运行，使用默认设置");
            return Self::default();
        }
        match eframe::get_value(storage, STORAGE_KEY) {
            Some(saved) => {
                eprintln!("[settings] 读取存档成功: {saved:?}");
                let mut saved: Settings = saved;
                saved.clamp();
                saved
            }
            None => {
                eprintln!("[settings] 存档解析失败，使用默认设置");
                Self::default()
            }
        }
    }

    /// 把数值字段钳制到允许范围：超出范围时按边界取值并记录日志。
    pub fn clamp(&mut self) {
        let cap = self.embed_db_cap.clamp(EMBED_CAP_MIN, EMBED_CAP_MAX);
        if cap != self.embed_db_cap {
            eprintln!(
                "[settings] 向量库容量 {} 超出 {EMBED_CAP_MIN}~{EMBED_CAP_MAX}，已钳制为 {cap}",
                self.embed_db_cap
            );
            self.embed_db_cap = cap;
        }
        let top_k = self.embed_top_k.clamp(EMBED_TOP_K_MIN, EMBED_TOP_K_MAX);
        if top_k != self.embed_top_k {
            eprintln!(
                "[settings] 图片查询结果条数 {} 超出 {EMBED_TOP_K_MIN}~{EMBED_TOP_K_MAX}，已钳制为 {top_k}",
                self.embed_top_k
            );
            self.embed_top_k = top_k;
        }
    }

    /// 把设置写入持久化存储。
    pub fn save(&self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, STORAGE_KEY, self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::Storage as _;
    use std::collections::HashMap;

    /// 内存版存储，用于验证设置能真正写入并读回。
    struct MemoryStorage {
        kv: HashMap<String, String>,
    }

    impl eframe::Storage for MemoryStorage {
        fn get_string(&self, key: &str) -> Option<String> {
            self.kv.get(key).cloned()
        }

        fn set_string(&mut self, key: &str, value: String) {
            self.kv.insert(key.to_owned(), value);
        }

        fn remove_string(&mut self, key: &str) {
            self.kv.remove(key);
        }

        fn flush(&mut self) {}
    }

    #[test]
    fn defaults_match_spec() {
        let s = Settings::default();
        assert_eq!(s.background, Background::Beige);
        assert_eq!(s.cache_count, 1);
        assert!(!s.hide_controls);
        assert_eq!(s.zoom_step, 10.0);
        assert_eq!(s.ocr_box_color, BoxColor::Blue);
        assert_eq!(s.ocr_cache_cap, 100);
        assert!(!s.auto_save_edit);
        assert_eq!(s.padding, 0);
        assert_eq!(s.embed_db_cap, EMBED_CAP_DEFAULT);
        assert!(!s.auto_embed);
        assert_eq!(s.embed_top_k, EMBED_TOP_K_DEFAULT);
        assert!(s.model_paths.is_empty(), "默认不覆盖任何模型路径");
        assert!(!s.no_cpu_inference, "默认允许 CPU 推理");
    }

    /// 旧存档没有内边距字段，加载时按默认值补齐，不应整份设置作废。
    #[test]
    fn missing_padding_field_falls_back_to_default() {
        let mut storage = MemoryStorage {
            kv: HashMap::new(),
        };
        storage.set_string(
            STORAGE_KEY,
            "(background: Beige, cache_count: 1, hide_controls: false, zoom_step: 10.0, \
             ocr_box_color: Blue, ocr_cache_cap: 100, auto_save_edit: false)"
                .to_string(),
        );
        let loaded = Settings::load(Some(&storage));
        assert_eq!(loaded.padding, 0, "缺少内边距字段时应取默认值");
        assert_eq!(loaded.background, Background::Beige, "其余设置应正常读回");
    }

    /// 旧存档没有向量相关字段，加载时按默认值补齐。
    #[test]
    fn missing_embedding_fields_fall_back_to_default() {
        let mut storage = MemoryStorage {
            kv: HashMap::new(),
        };
        storage.set_string(
            STORAGE_KEY,
            "(background: Beige, cache_count: 1, hide_controls: false, zoom_step: 10.0, \
             ocr_box_color: Blue, ocr_cache_cap: 100, auto_save_edit: false, padding: 0)"
                .to_string(),
        );
        let loaded = Settings::load(Some(&storage));
        assert_eq!(loaded.embed_db_cap, EMBED_CAP_DEFAULT);
        assert!(!loaded.auto_embed);
        assert_eq!(loaded.padding, 0);
        assert_eq!(
            loaded.embed_top_k, EMBED_TOP_K_DEFAULT,
            "缺少结果条数字段时应取默认值"
        );
    }

    /// 旧存档没有模型路径与 CPU 开关时，加载时按默认值补齐。
    #[test]
    fn missing_model_fields_fall_back_to_default() {
        let mut storage = MemoryStorage {
            kv: HashMap::new(),
        };
        storage.set_string(
            STORAGE_KEY,
            "(background: Beige, cache_count: 1, hide_controls: false, zoom_step: 10.0, \
             ocr_box_color: Blue, ocr_cache_cap: 100, auto_save_edit: false, padding: 0, \
             embed_db_cap: 2000, auto_embed: false, embed_top_k: 4)"
                .to_string(),
        );
        let loaded = Settings::load(Some(&storage));
        assert!(loaded.model_paths.is_empty(), "缺少模型路径时应为空");
        assert!(!loaded.no_cpu_inference, "缺少 CPU 开关时应为 false");
    }

    /// 结果条数超出范围时要钳制到边界。
    #[test]
    fn embed_top_k_is_clamped() {
        let mut settings = Settings::default();
        settings.embed_top_k = 0;
        settings.clamp();
        assert_eq!(settings.embed_top_k, EMBED_TOP_K_MIN);

        settings.embed_top_k = 99;
        settings.clamp();
        assert_eq!(settings.embed_top_k, EMBED_TOP_K_MAX);

        settings.embed_top_k = 7;
        settings.clamp();
        assert_eq!(settings.embed_top_k, 7, "范围内的值不应被改动");
    }

    /// 存档里的结果条数越界时，加载阶段就要钳制。
    #[test]
    fn out_of_range_top_k_in_archive_is_clamped_on_load() {
        let mut storage = MemoryStorage {
            kv: HashMap::new(),
        };
        storage.set_string(
            STORAGE_KEY,
            "(background: Beige, cache_count: 1, hide_controls: false, zoom_step: 10.0, \
             ocr_box_color: Blue, ocr_cache_cap: 100, auto_save_edit: false, padding: 0, \
             embed_db_cap: 2000, auto_embed: false, embed_top_k: 50)"
                .to_string(),
        );
        let loaded = Settings::load(Some(&storage));
        assert_eq!(loaded.embed_top_k, EMBED_TOP_K_MAX);
    }

    /// 向量库容量超出范围时要钳制到边界。
    #[test]
    fn embed_cap_is_clamped() {
        let mut settings = Settings::default();
        settings.embed_db_cap = 5;
        settings.clamp();
        assert_eq!(settings.embed_db_cap, EMBED_CAP_MIN);

        settings.embed_db_cap = 999_999;
        settings.clamp();
        assert_eq!(settings.embed_db_cap, EMBED_CAP_MAX);

        settings.embed_db_cap = 500;
        settings.clamp();
        assert_eq!(settings.embed_db_cap, 500, "范围内的值不应被改动");
    }

    /// 存档里的容量越界时，加载阶段就要钳制。
    #[test]
    fn out_of_range_cap_in_archive_is_clamped_on_load() {
        let mut storage = MemoryStorage {
            kv: HashMap::new(),
        };
        storage.set_string(
            STORAGE_KEY,
            "(background: Beige, cache_count: 1, hide_controls: false, zoom_step: 10.0, \
             ocr_box_color: Blue, ocr_cache_cap: 100, auto_save_edit: false, padding: 0, \
             embed_db_cap: 1, auto_embed: false)"
                .to_string(),
        );
        let loaded = Settings::load(Some(&storage));
        assert_eq!(loaded.embed_db_cap, EMBED_CAP_MIN);
    }

    #[test]
    fn settings_round_trip_through_storage() {
        let mut storage = MemoryStorage {
            kv: HashMap::new(),
        };
        let mut saved = Settings::default();
        saved.background = Background::Black;
        saved.cache_count = 7;
        saved.hide_controls = true;
        saved.zoom_step = 25.0;
        saved.ocr_box_color = BoxColor::Green;
        saved.ocr_cache_cap = 42;
        saved.auto_save_edit = true;
        saved.padding = 12;
        saved.embed_db_cap = 2000;
        saved.auto_embed = true;
        saved.embed_top_k = 6;
        saved
            .model_paths
            .insert("ocr.det".to_string(), "D:/models/det.onnx".to_string());
        saved.no_cpu_inference = true;
        saved.save(&mut storage);
        storage.flush();

        let loaded = Settings::load(Some(&storage));
        assert_eq!(loaded, saved);
    }

    #[test]
    fn missing_storage_falls_back_to_defaults() {
        assert_eq!(Settings::load(None), Settings::default());
        let storage = MemoryStorage {
            kv: HashMap::new(),
        };
        assert_eq!(Settings::load(Some(&storage)), Settings::default());
    }

    #[test]
    fn box_color_palette_is_distinct() {
        let colors: Vec<Color32> = BoxColor::ALL.iter().map(|c| c.color()).collect();
        for (i, a) in colors.iter().enumerate() {
            for (j, b) in colors.iter().enumerate() {
                if i != j {
                    assert_ne!(a, b, "颜色 {} 与 {} 不应相同", i, j);
                }
            }
        }
    }

    /// 加深底色必须比背景色更暗，且随各背景色变化。
    #[test]
    fn block_fill_is_darker_than_background() {
        for bg in Background::ALL {
            let base = bg.color();
            let block = bg.block_fill();
            assert!(
                block.r() < base.r() && block.g() < base.g() && block.b() < base.b(),
                "背景 {bg:?} 的区块底色应整体更暗"
            );
        }
        assert_ne!(
            Background::White.block_fill(),
            Background::LightGray.block_fill(),
            "不同背景色的加深底色应各不相同"
        );
    }

    /// 背景色各有不同，且浅灰色已加入可选列表。
    #[test]
    fn background_palette_is_distinct() {
        let colors: Vec<Color32> = Background::ALL.iter().map(|b| b.color()).collect();
        for (i, a) in colors.iter().enumerate() {
            for (j, b) in colors.iter().enumerate() {
                if i != j {
                    assert_ne!(a, b, "背景色 {} 与 {} 不应相同", i, j);
                }
            }
        }
        assert!(
            Background::ALL.contains(&Background::LightGray),
            "可选背景色应包含浅灰色"
        );
        // 深色底用浅字，浅色底用深字。
        assert!(Background::Black.foreground().g() > 200);
        assert!(Background::LightGray.foreground().g() < 100);
    }
}
