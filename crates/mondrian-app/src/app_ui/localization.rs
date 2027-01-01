//! App-owned message formatting; authoring state persists stable IDs only.

use std::cell::OnceCell;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use fluent_bundle::{FluentArgs, FluentBundle, FluentResource};
use mondrian_core::effect_data::EffectType;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use unic_langid::LanguageIdentifier;

const ZH_CN_CATALOG: &str = include_str!("../../locales/zh-CN.ftl");
const EN_US_CATALOG: &str = include_str!("../../locales/en-US.ftl");
static ZH_CN_RESOURCE: OnceLock<Result<Arc<FluentResource>, String>> = OnceLock::new();
static PSEUDO_RESOURCE: OnceLock<Result<Arc<FluentResource>, String>> = OnceLock::new();
static EN_US_RESOURCE: OnceLock<Result<Arc<FluentResource>, String>> = OnceLock::new();

/// A supported product UI locale, independent of Project language metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppUiLocale {
    /// Simplified Chinese, also the complete product fallback.
    ZhCn,
    /// US English.
    EnUs,
    /// Expanded Chinese output for layout and clipping checks.
    Pseudo,
    /// Installed UI language, identified independently of package order.
    Pack(super::extensions::Tag),
}

impl AppUiLocale {
    pub(super) fn language_tag(&self) -> &str {
        match self {
            Self::ZhCn | Self::Pseudo => "zh-CN",
            Self::EnUs => "en-US",
            Self::Pack(tag) => tag.as_str(),
        }
    }
}

#[test]
fn col05_exposure_localization_covers_labels_description_and_options() {
    use std::collections::BTreeSet;

    let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
    let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");
    let labels: [(&str, &str, &str); 14] = [
        ("exposure-channels", "通道", "Channels"),
        ("master-exposure", "曝光度", "Exposure"),
        ("master-offset", "偏移", "Offset"),
        ("master-gamma", "灰度系数校正", "Gamma Correction"),
        ("red-exposure", "红色曝光度", "Red Exposure"),
        ("red-offset", "红色偏移", "Red Offset"),
        ("red-gamma", "红色灰度系数校正", "Red Gamma Correction"),
        ("green-exposure", "绿色曝光度", "Green Exposure"),
        ("green-offset", "绿色偏移", "Green Offset"),
        ("green-gamma", "绿色灰度系数校正", "Green Gamma Correction"),
        ("blue-exposure", "蓝色曝光度", "Blue Exposure"),
        ("blue-offset", "蓝色偏移", "Blue Offset"),
        ("blue-gamma", "蓝色灰度系数校正", "Blue Gamma Correction"),
        (
            "bypass-linear-light",
            "不使用线性光转换",
            "Bypass Linear Light Conversion",
        ),
    ];
    let mut expected_ids = BTreeSet::new();
    for (key, zh_value, en_value) in labels {
        let id = format!("parameter-mondrian-effect-builtin-basic-correction-{key}-label");
        assert_eq!(zh.text(&id), zh_value, "zh-CN {id}");
        assert_eq!(en.text(&id), en_value, "en-US {id}");
        assert!(
            pseudo.requested.get_message(&id).is_some(),
            "missing Pseudo {id}"
        );
        assert!(expected_ids.insert(id));
    }

    let description_id =
        "parameter-mondrian-effect-builtin-basic-correction-bypass-linear-light-description";
    assert_eq!(
            zh.text(description_id),
            "说明：关闭时，控件直接在场景线性 RGB 上运算。开启时，各通道先转换为 sRGB 编码值，在编码域执行同一组控件，再用标准分段 sRGB 传递函数转换回场景线性。此 sRGB 路径是 Mondrian 的自定义约定，并不表示其他应用使用相同传递函数。"
        );
    assert_eq!(
            en.text(description_id),
            "Off: the controls run directly on scene-linear RGB. On: each channel is converted to sRGB-encoded values, the same controls are applied there, and the result is converted back to scene-linear with the standard piecewise sRGB transfer. This sRGB path is a Mondrian choice, not a claim about another application's transfer."
        );
    assert!(pseudo.requested.get_message(description_id).is_some());
    assert!(expected_ids.insert(description_id.to_owned()));
    let address = "mondrian.effect.builtin.basic_correction.bypass_linear_light";
    let en_description = en.text(description_id);
    assert_eq!(
        en.parameter_description(address).as_deref(),
        Some(en_description.as_str())
    );
    assert_eq!(
        zh.parameter_description(address).as_deref(),
        Some(zh.text(description_id)).as_deref()
    );
    assert_eq!(
        en.parameter_description("mondrian.effect.builtin.unknown.value"),
        None
    );

    for (key, zh_value, en_value) in [
        ("master", "主通道", "Master"),
        ("individual-channels", "单个通道", "Individual Channels"),
    ] {
        let id = format!("parameter-builtin-basic-correction-exposure-channels-{key}");
        assert_eq!(zh.text(&id), zh_value, "zh-CN {id}");
        assert_eq!(en.text(&id), en_value, "en-US {id}");
        assert!(
            pseudo.requested.get_message(&id).is_some(),
            "missing Pseudo {id}"
        );
        assert!(expected_ids.insert(id));
    }
    assert_eq!(expected_ids.len(), 17);

    let mut zh_keys = BTreeSet::new();
    for (locale, catalog) in [("zh-CN", ZH_CN_CATALOG), ("en-US", EN_US_CATALOG)] {
        assert!(!catalog.contains('\r'), "{locale} catalog must be LF-only");
        assert!(
            !catalog.starts_with('\u{feff}'),
            "{locale} catalog must not have a BOM"
        );
        assert!(
            !catalog.contains("\\u{"),
            "{locale} catalog must not contain raw escapes"
        );
        let keys = catalog
            .lines()
            .filter_map(|line| {
                line.split_once(" = ").map(|(key, _)| key).or_else(|| line.strip_suffix(" ="))
            })
            .collect::<BTreeSet<_>>();
        for id in &expected_ids {
            assert!(keys.contains(id.as_str()), "{locale} missing {id}");
        }
        assert!(
            zh_keys.is_empty() || zh_keys == keys,
            "{locale} key sets diverged"
        );
        if locale == "zh-CN" {
            zh_keys = keys;
        }
        let trailing: Vec<&str> = catalog.lines().rev().take(8).collect();
        assert!(
            trailing.iter().any(|line| line.starts_with("effect-auto-correct = ")),
            "{locale} Auto Correct block must stay last"
        );
    }

    for (group, zh_group, en_group) in [
        ("Exposure", "曝光", "Exposure"),
        ("Master", "主控", "Master"),
        ("Red", "红色", "Red"),
        ("Green", "绿色", "Green"),
        ("Blue", "蓝色", "Blue"),
    ] {
        let address = format!("mondrian.effect.builtin.basic_correction.{group}");
        assert_eq!(
            zh.parameter_group_text(&address, group),
            zh_group,
            "{address}"
        );
        assert_eq!(
            en.parameter_group_text(&address, group),
            en_group,
            "{address}"
        );
    }
}

#[test]
fn key12_luma_key_localization_covers_workbook_labels_options_and_groups() {
    let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
    let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");
    let labels = [
        ("key-type", "移除范围", "Remove"),
        (
            "threshold-levels",
            "亮度阈值（0–255）",
            "Luma Threshold (0–255)",
        ),
        (
            "tolerance-levels",
            "亮度容差（0–255）",
            "Luma Tolerance (0–255)",
        ),
        (
            "edge-thin",
            "收缩边缘（负值扩张）",
            "Shrink Edges (Negative Expands)",
        ),
        ("edge-feather", "羽化边缘", "Feather Edges"),
    ];
    let mut expected_ids = std::collections::BTreeSet::new();
    for (key, zh_value, en_value) in labels {
        let id = format!("parameter-mondrian-effect-builtin-luma-key-{key}-label");
        assert_eq!(zh.text(&id), zh_value, "zh-CN {id}");
        assert_eq!(en.text(&id), en_value, "en-US {id}");
        assert!(
            pseudo.requested.get_message(&id).is_some(),
            "missing Pseudo {id}"
        );
        assert!(expected_ids.insert(id));
    }
    for (key, zh_value, en_value) in [
        ("brighter", "高于阈值", "Above Threshold"),
        ("darker", "低于阈值", "Below Threshold"),
        ("similar", "容差范围内", "Within Tolerance"),
        ("dissimilar", "容差范围外", "Outside Tolerance"),
    ] {
        let id = format!("parameter-builtin-luma-key-key-type-{key}");
        let address = format!("builtin.luma_key.key_type.{key}");
        assert_eq!(zh.parameter_text(&address, "missing"), zh_value);
        assert_eq!(en.parameter_text(&address, "missing"), en_value);
        assert_eq!(zh.text(&id), zh_value, "zh-CN {id}");
        assert_eq!(en.text(&id), en_value, "en-US {id}");
        assert!(
            pseudo.requested.get_message(&id).is_some(),
            "missing Pseudo {id}"
        );
        assert!(expected_ids.insert(id));
    }
    assert_eq!(expected_ids.len(), 9);
    let address = "mondrian.effect.builtin.luma_key.key_type";
    assert_eq!(
        zh.parameter_group_text(address, "亮度键"),
        "亮度键",
        "{address}"
    );
    assert_eq!(
        en.parameter_group_text(address, "亮度键"),
        "Luma key",
        "{address}"
    );
}

#[test]
fn key14_hsl_keyer_localization_covers_labels_options_and_groups() {
    use std::collections::BTreeSet;

    let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
    let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");
    let effect = mondrian_effects::instantiate_effect_node(mondrian_effects::EffectType::Qualifier)
        .expect("Qualifier definition");
    assert_eq!(
        effect.properties.iter().count(),
        41,
        "HSL Keyer includes all selection, filter and matte controls"
    );

    for (key, zh_value, en_value) in [
        ("blur-radius", "模糊半径", "Blur Radius"),
        ("clean-black", "净化黑场", "Clean Black"),
        ("clean-white", "净化白场", "Clean White"),
        ("denoise-radius", "降噪", "Denoise"),
        ("invert", "反向", "Invert"),
    ] {
        let id = format!("parameter-mondrian-effect-builtin-qualifier-{key}-label");
        assert_eq!(zh.text(&id), zh_value, "zh-CN {id}");
        assert_eq!(en.text(&id), en_value, "en-US {id}");
        assert!(
            pseudo.requested.get_message(&id).is_some(),
            "missing Pseudo {id}"
        );
    }

    let mut expected_ids = BTreeSet::new();
    for (key, zh_value, en_value) in [
        ("use-hue", "使用色相", "Use Hue"),
        ("use-saturation", "使用饱和度", "Use Saturation"),
        ("use-luminance", "使用亮度", "Use Luminance"),
        ("pre-filter", "选色前平滑", "Pre-Selection Smoothing"),
        ("black-clip", "黑场裁切", "Black Clip"),
        ("white-clip", "白场裁切", "White Clip"),
        ("in-out-ratio", "内/外比例", "In/Out Ratio"),
        ("morph-operation", "形态学操作", "Morph Operation"),
        ("morph-shape", "结构元素形状", "Structuring Element"),
        ("morph-radius", "形态学半径", "Morphology Radius"),
        ("morph-iterations", "半径倍数", "Radius Multiplier"),
        ("shadow", "阴影", "Shadow"),
        ("midtone", "中间调", "Midtone"),
        ("highlight", "高光", "Highlight"),
        (
            "post-filter",
            "蒙版保边平滑",
            "Edge-Preserving Matte Smoothing",
        ),
        ("garbage-matte-shape", "蒙版形状", "Matte Shape"),
        ("garbage-matte-softness", "边缘柔化", "Edge Softness"),
        ("garbage-matte-invert", "反向", "Invert"),
        ("garbage-matte-center", "中心", "Center"),
        ("garbage-matte-width", "边框宽度", "Bounding Width"),
        ("garbage-matte-height", "边框高度", "Bounding Height"),
        ("garbage-matte-rotation", "旋转", "Rotation"),
    ] {
        let id = format!("parameter-mondrian-effect-builtin-qualifier-{key}-label");
        assert_eq!(zh.text(&id), zh_value, "zh-CN {id}");
        assert_eq!(en.text(&id), en_value, "en-US {id}");
        assert!(
            pseudo.requested.get_message(&id).is_some(),
            "missing Pseudo {id}"
        );
        assert!(expected_ids.insert(id));
    }
    assert_eq!(
        expected_ids.len(),
        22,
        "twenty Stage-A labels plus two Stage-B labels"
    );

    for (key, zh_value, en_value) in [
        ("morph-operation-shrink", "收缩", "Shrink"),
        ("morph-operation-grow", "扩展", "Grow"),
        ("morph-operation-opening", "开运算", "Opening"),
        ("morph-operation-closing", "闭运算", "Closing"),
        ("morph-shape-circle", "圆形", "Circle"),
        ("morph-shape-square", "方形", "Square"),
        ("morph-shape-diamond", "菱形", "Diamond"),
        ("garbage-matte-shape-none", "无", "None"),
        ("garbage-matte-shape-rectangle", "矩形", "Rectangle"),
        ("garbage-matte-shape-ellipse", "椭圆", "Ellipse"),
    ] {
        let id = format!("parameter-builtin-qualifier-{key}");
        assert_eq!(zh.text(&id), zh_value, "zh-CN {id}");
        assert_eq!(en.text(&id), en_value, "en-US {id}");
        assert!(
            pseudo.requested.get_message(&id).is_some(),
            "missing Pseudo {id}"
        );
        assert!(expected_ids.insert(id));
    }
    // The new enum option address family resolves through parameter_text; the
    // legacy mode option ids stay unchanged and still resolve.
    assert_eq!(
        en.parameter_text("builtin.qualifier.morph_operation.closing", "fallback"),
        "Closing"
    );
    assert_eq!(
        zh.parameter_text("builtin.qualifier.garbage_matte_shape.ellipse", "fallback"),
        "椭圆"
    );
    assert_eq!(
        zh.parameter_text(
            "mondrian.effect.qualifier.mode.three_dimensional",
            "fallback"
        ),
        "三维颜色"
    );

    // Three new group literals map to FTL ids and localize in both catalogs.
    for (literal, message_id, zh_value, en_value) in [
        (
            "HSL Keyer",
            "parameter-group-hsl-keyer",
            "HSL 键控",
            "HSL Keyer",
        ),
        (
            "HSL Keyer · Finesse",
            "parameter-group-hsl-keyer-finesse",
            "HSL 键控 · 蒙版优化",
            "HSL Keyer · Finesse",
        ),
        (
            "HSL Keyer · Garbage Matte",
            "parameter-group-hsl-keyer-garbage-matte",
            "HSL 键控 · 垃圾蒙版",
            "HSL Keyer · Garbage Matte",
        ),
    ] {
        assert_eq!(
            builtin_parameter_group_message_id(literal),
            Some(message_id)
        );
        assert_eq!(zh.text(message_id), zh_value, "zh-CN {message_id}");
        assert_eq!(en.text(message_id), en_value, "en-US {message_id}");
        assert!(pseudo.requested.get_message(message_id).is_some());
        assert!(expected_ids.insert(message_id.to_owned()));
        let address = "mondrian.effect.builtin.qualifier.use_hue";
        assert_eq!(zh.parameter_group_text(address, literal), zh_value);
        assert_eq!(en.parameter_group_text(address, literal), en_value);
    }
    assert_eq!(expected_ids.len(), 35, "22 labels + 10 options + 3 groups");

    for id in [
        "parameter-mondrian-effect-builtin-qualifier-hue-center-label",
        "parameter-mondrian-effect-builtin-qualifier-hue-width-label",
        "parameter-mondrian-effect-builtin-qualifier-hue-softness-label",
        "parameter-mondrian-effect-builtin-qualifier-saturation-low-label",
        "parameter-mondrian-effect-builtin-qualifier-saturation-high-label",
        "parameter-mondrian-effect-builtin-qualifier-saturation-softness-label",
        "parameter-mondrian-effect-builtin-qualifier-luminance-low-label",
        "parameter-mondrian-effect-builtin-qualifier-luminance-high-label",
        "parameter-mondrian-effect-builtin-qualifier-luminance-softness-label",
        "parameter-mondrian-effect-builtin-qualifier-three-d-tolerance-label",
        "parameter-mondrian-effect-builtin-qualifier-three-d-softness-label",
        "parameter-mondrian-effect-builtin-qualifier-matte-preview-label",
        "parameter-group-qualifier-3d",
        "parameter-group-qualifier-matte",
        "parameter-group-qualifier",
    ] {
        assert!(
            pseudo.requested.get_message(id).is_some(),
            "Qualifier copy missing {id}"
        );
    }
}

#[test]
fn key11_chroma_key_localization_covers_workbook_labels_options_and_groups() {
    let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
    let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");
    let labels = [
        ("key-color", "抠像颜色", "Key color"),
        ("similarity", "相似度", "Similarity"),
        ("blend", "边缘混合", "Edge blend"),
        ("threshold", "阈值", "Threshold"),
        ("cutoff", "屏蔽度", "Cutoff"),
        ("smoothing", "平滑", "Smoothing"),
    ];
    let mut expected_ids = std::collections::BTreeSet::new();
    for (key, zh_value, en_value) in labels {
        let id = format!("parameter-mondrian-effect-builtin-chroma-key-{key}-label");
        assert_eq!(zh.text(&id), zh_value, "zh-CN {id}");
        assert_eq!(en.text(&id), en_value, "en-US {id}");
        assert!(
            pseudo.requested.get_message(&id).is_some(),
            "missing Pseudo {id}"
        );
        assert!(expected_ids.insert(id));
    }
    for (key, zh_value, en_value) in [
        ("none", "无", "None"),
        ("low", "弱（1 像素）", "Low (1 px)"),
        ("high", "强（2 像素）", "High (2 px)"),
    ] {
        let id = format!("parameter-builtin-chroma-key-smoothing-{key}");
        let address = format!("builtin.chroma_key.smoothing.{key}");
        assert_eq!(zh.parameter_text(&address, "missing"), zh_value);
        assert_eq!(en.parameter_text(&address, "missing"), en_value);
        assert_eq!(zh.text(&id), zh_value, "zh-CN {id}");
        assert_eq!(en.text(&id), en_value, "en-US {id}");
        assert!(
            pseudo.requested.get_message(&id).is_some(),
            "missing Pseudo {id}"
        );
        assert!(expected_ids.insert(id));
    }
    assert_eq!(expected_ids.len(), 9);
    let address = "mondrian.effect.builtin.chroma_key.key_color";
    assert_eq!(
        zh.parameter_group_text(address, "抠像"),
        "色度键",
        "{address}"
    );
    assert_eq!(
        en.parameter_group_text(address, "抠像"),
        "Chroma key",
        "{address}"
    );
}

#[test]
fn col21_white_balance_localization_covers_workbook_controls() {
    let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
    let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");
    for (key, zh_value, en_value) in [
        ("temperature", "色温", "Temperature"),
        ("tint", "色调", "Tint"),
        ("strength", "强度", "Strength"),
        ("sample-color", "吸管取样", "Eyedropper Sample"),
    ] {
        let id = format!("parameter-mondrian-effect-builtin-white-balance-{key}-label");
        assert_eq!(zh.text(&id), zh_value, "zh-CN {id}");
        assert_eq!(en.text(&id), en_value, "en-US {id}");
        assert!(
            pseudo.requested.get_message(&id).is_some(),
            "missing Pseudo {id}"
        );
    }
    let address = "mondrian.effect.builtin.white_balance.sample_color";
    assert_eq!(zh.parameter_group_text(address, "白平衡"), "白平衡");
    assert_eq!(en.parameter_group_text(address, "白平衡"), "White balance");
}

#[test]
fn res05_deflicker_localization_covers_workbook_controls_and_options() {
    let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
    let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");
    assert_eq!(zh.text("effect-deflicker"), "去闪烁");
    assert_eq!(en.text("effect-deflicker"), "Deflicker");
    for (key, zh_value, en_value) in [
        ("stabilize", "稳定", "Stabilize"),
        ("black-point", "黑场", "Black Point"),
        ("midpoint", "中点", "Midpoint"),
        ("white-point", "白场", "White Point"),
        ("sample-size", "采样半径", "Sample Radius"),
    ] {
        let id = format!("parameter-mondrian-effect-builtin-deflicker-{key}-label");
        assert_eq!(zh.text(&id), zh_value, "zh-CN {id}");
        assert_eq!(en.text(&id), en_value, "en-US {id}");
        assert!(
            pseudo.requested.get_message(&id).is_some(),
            "missing Pseudo {id}"
        );
    }
    for (key, zh_value, en_value) in [
        ("brightness", "亮度", "Brightness"),
        ("levels", "色阶", "Levels"),
        ("curves", "曲线", "Curves"),
    ] {
        let id = format!("parameter-builtin-deflicker-stabilize-{key}");
        assert_eq!(zh.text(&id), zh_value, "zh-CN {id}");
        assert_eq!(en.text(&id), en_value, "en-US {id}");
        assert!(
            pseudo.requested.get_message(&id).is_some(),
            "missing Pseudo {id}"
        );
    }
    // The stabilize menu uses the builtin option address family and resolves
    // through the same parameter presentation path as the labels.
    assert_eq!(
        en.parameter_text("builtin.deflicker.stabilize.levels", "fallback"),
        "Levels"
    );
    assert_eq!(
        zh.parameter_text("builtin.deflicker.stabilize.curves", "fallback"),
        "曲线"
    );
    let address = "mondrian.effect.builtin.deflicker.stabilize";
    assert_eq!(zh.parameter_group_text(address, "去闪烁"), "去闪烁");
    assert_eq!(en.parameter_group_text(address, "去闪烁"), "Deflicker");
}

#[test]
fn res07_simple_wire_removal_localization_covers_controls_and_options() {
    let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
    let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");
    assert_eq!(zh.text("effect-simple-wire-removal"), "简易祛线");
    assert_eq!(en.text("effect-simple-wire-removal"), "Simple Wire Removal");
    for (key, zh_value, en_value) in [
        ("point-a-x", "点 A 的 X 坐标（像素）", "Point A · X (px)"),
        ("point-a-y", "点 A 的 Y 坐标（像素）", "Point A · Y (px)"),
        ("point-b-x", "点 B 的 X 坐标（像素）", "Point B · X (px)"),
        ("point-b-y", "点 B 的 Y 坐标（像素）", "Point B · Y (px)"),
        ("removal-style", "移除样式", "Removal Style"),
        ("thickness", "修补宽度（像素）", "Band Width (px)"),
        ("slope", "边缘柔和度", "Edge Softness"),
        (
            "mirror-blend",
            "镜像混合（仅置换模式）",
            "Mirror Blend (displacement modes)",
        ),
        (
            "frame-offset",
            "采样偏移（帧，仅帧偏移模式）",
            "Sample Offset (frames, Frame Offset only)",
        ),
    ] {
        let id = format!("parameter-mondrian-effect-builtin-simple-wire-removal-{key}-label");
        assert_eq!(zh.text(&id), zh_value, "zh-CN {id}");
        assert_eq!(en.text(&id), en_value, "en-US {id}");
        assert!(
            pseudo.requested.get_message(&id).is_some(),
            "missing Pseudo {id}"
        );
    }
    for (key, zh_value, en_value) in [
        ("fade", "渐隐至透明", "Fade to Transparent"),
        ("frame-offset", "帧偏移", "Frame Offset"),
        ("displace", "沿法线置换", "Displace Across Wire"),
        ("displace-horizontal", "水平置换", "Displace Horizontally"),
    ] {
        let id = format!("parameter-mondrian-effect-simple-wire-removal-removal-style-{key}");
        assert_eq!(zh.text(&id), zh_value, "zh-CN {id}");
        assert_eq!(en.text(&id), en_value, "en-US {id}");
        assert!(
            pseudo.requested.get_message(&id).is_some(),
            "missing Pseudo {id}"
        );
        let address = format!("mondrian.effect.simple_wire_removal.removal_style.{key}");
        assert_eq!(
            zh.parameter_text(&address, "fallback"),
            zh_value,
            "zh address {id}"
        );
        assert_eq!(
            en.parameter_text(&address, "fallback"),
            en_value,
            "en address {id}"
        );
    }
    let address = "mondrian.effect.builtin.simple_wire_removal.thickness";
    assert_eq!(zh.parameter_group_text(address, "简易祛线"), "简易祛线");
    assert_eq!(
        en.parameter_group_text(address, "简易祛线"),
        "Simple Wire Removal"
    );
}

/// Machine-local choice; System resolves once when constructing a UI model.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppUiLocalePreference {
    /// Use the first supported language matching the desktop locale.
    #[default]
    System,
    /// Always show Simplified Chinese.
    ZhCn,
    /// Always show US English.
    EnUs,
    /// Expand translated text to expose insufficient layout space.
    Pseudo,
    /// Installed UI language, identified independently of package order.
    Pack(super::extensions::Tag),
}

impl AppUiLocalePreference {
    /// Resolve the one UI locale from a captured system BCP 47 tag.
    pub fn resolve(self, system_tag: Option<&str>) -> AppUiLocale {
        match self {
            Self::ZhCn => AppUiLocale::ZhCn,
            Self::EnUs => AppUiLocale::EnUs,
            Self::Pseudo => AppUiLocale::Pseudo,
            Self::Pack(tag) => {
                if super::extensions::resource(tag).is_some() {
                    AppUiLocale::Pack(tag)
                } else {
                    AppUiLocale::ZhCn
                }
            }
            Self::System
                if let Some(tag) = system_tag
                    .and_then(|raw| raw.replace('_', "-").parse::<LanguageIdentifier>().ok())
                    .and_then(|tag| super::extensions::Tag::try_from(tag.to_string()).ok())
                    .filter(|tag| super::extensions::resource(*tag).is_some()) =>
            {
                AppUiLocale::Pack(tag)
            }
            Self::System => match system_tag {
                Some(tag)
                    if tag
                        .split(['-', '_'])
                        .next()
                        .is_some_and(|language| language.eq_ignore_ascii_case("en")) =>
                {
                    AppUiLocale::EnUs
                }
                _ => AppUiLocale::ZhCn,
            },
        }
    }
}

/// A malformed bundled catalog or invalid product locale identity.
#[derive(Debug, Error)]
pub enum LocalizationError {
    /// A product-owned locale tag cannot be parsed.
    #[error("invalid product locale tag: {0}")]
    InvalidLocale(String),
    /// A bundled catalog failed Fluent parsing or registration.
    #[error("invalid bundled Fluent catalog for {locale}: {reason}")]
    InvalidCatalog { locale: String, reason: String },
}

type UiBundle = FluentBundle<Arc<FluentResource>>;

// Built-in catalogs never change during a process. Share their message indexes
// on the calling thread, but always resolve installed packs from the current
// extension snapshot so reload and removal stay visible.
fn ui_bundle(locale: AppUiLocale) -> Result<Rc<UiBundle>, LocalizationError> {
    thread_local! {
        static CHINESE: OnceCell<Rc<UiBundle>> = const { OnceCell::new() };
        static ENGLISH: OnceCell<Rc<UiBundle>> = const { OnceCell::new() };
        static PSEUDO: OnceCell<Rc<UiBundle>> = const { OnceCell::new() };
    }
    let slot = match locale {
        AppUiLocale::ZhCn => &CHINESE,
        AppUiLocale::EnUs => &ENGLISH,
        AppUiLocale::Pseudo => &PSEUDO,
        AppUiLocale::Pack(_) => return build_bundle(locale).map(Rc::new),
    };
    slot.with(|cell| {
        if let Some(bundle) = cell.get() {
            return Ok(Rc::clone(bundle));
        }
        let bundle = Rc::new(build_bundle(locale)?);
        Ok(Rc::clone(cell.get_or_init(|| bundle)))
    })
}

/// Immutable formatter for one UI locale snapshot.
pub struct Localizer {
    locale: AppUiLocale,
    requested: Rc<UiBundle>,
    fallback: Rc<UiBundle>,
}

impl Localizer {
    /// Parse built-in catalogs and validate their message registration.
    pub fn new(locale: AppUiLocale) -> Result<Self, LocalizationError> {
        Ok(Self {
            locale,
            requested: ui_bundle(locale)?,
            fallback: ui_bundle(AppUiLocale::ZhCn)?,
        })
    }

    /// Locale captured by this formatter.
    pub const fn locale(&self) -> AppUiLocale {
        self.locale
    }

    /// Format one message without arguments.
    pub fn text(&self, message_id: &str) -> String {
        self.format(message_id, None)
    }

    /// Format one message with named Fluent arguments. Missing or invalid
    /// requested messages fall back to Chinese, then to the stable message ID.
    pub fn format(&self, message_id: &str, args: Option<&FluentArgs<'_>>) -> String {
        format_from(&self.requested, message_id, args)
            .or_else(|| format_from(&self.fallback, message_id, args))
            .unwrap_or_else(|| message_id.to_owned())
    }

    // Only translate presentation addresses in the owned namespaces.
    fn parameter_message_id(address: &str, suffix: &str) -> Option<String> {
        if ![
            "mondrian.title.",
            "mondrian.mask.",
            "mondrian.effect.",
            "builtin.",
        ]
        .iter()
        .any(|prefix| address.starts_with(prefix))
        {
            return None;
        }
        let mut id = String::with_capacity("parameter-".len() + address.len() + suffix.len());
        id.push_str("parameter-");
        id.extend(address.chars().map(|ch| match ch {
            '.' | '_' => '-',
            other => other,
        }));
        id.push_str(suffix);
        Some(id)
    }

    /// Resolve a parameter presentation address without changing its author key.
    /// Unknown vendor addresses retain their declared display fallback.
    pub(crate) fn parameter_text(&self, address: &str, fallback: &str) -> String {
        let direct = format_from(&self.requested, address, None)
            .or_else(|| format_from(&self.fallback, address, None));
        if let Some(text) = direct {
            return text;
        }
        let Some(message_id) = Self::parameter_message_id(address, "") else {
            return fallback.to_owned();
        };
        format_from(&self.requested, &message_id, None)
            .or_else(|| format_from(&self.fallback, &message_id, None))
            .unwrap_or_else(|| fallback.to_owned())
    }

    /// Resolve an optional parameter hover description using the same
    /// presentation-address normalization as parameter labels.
    pub(crate) fn parameter_description(&self, address: &str) -> Option<String> {
        let message_id = Self::parameter_message_id(address, "-description")?;
        format_from(&self.requested, &message_id, None)
            .or_else(|| format_from(&self.fallback, &message_id, None))
    }

    /// Localize a built-in group heading while retaining its definition identity.
    pub(crate) fn parameter_group_text(&self, parameter_id: &str, group: &str) -> String {
        if parameter_id.starts_with("mondrian.effect.builtin.")
            && let Some(message_id) = builtin_parameter_group_message_id(group)
        {
            return self.text(message_id);
        }
        group.to_owned()
    }

    /// Resolve language-neutral status or notification data in this UI locale.
    pub fn message(&self, message: &crate::app::AppMessage) -> String {
        use crate::app::AppMessageValue;
        let mut args = FluentArgs::new();
        for (name, value) in &message.args {
            match value {
                AppMessageValue::Number(value) if value.unsigned_abs() <= (1_u64 << 53) => {
                    args.set(*name, *value as f64);
                }
                AppMessageValue::Number(value) => args.set(*name, value.to_string()),
                AppMessageValue::Text(value) => args.set(*name, value.as_str()),
                AppMessageValue::Message(value) => args.set(*name, self.message(value)),
            }
        }
        self.format(message.id, Some(&args))
    }

    /// Format one display-only text argument for a UI message.
    pub(crate) fn format_text(&self, message_id: &str, argument: &str, value: &str) -> String {
        let mut args = FluentArgs::new();
        args.set(argument, value);
        self.format(message_id, Some(&args))
    }
}

/// Render retained product facts explicitly for Chinese UI assertions in App tests.
#[cfg(test)]
pub(crate) fn chinese_product_message(message: &crate::app::AppMessage) -> String {
    Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog").message(message)
}

/// App-owned caption identity for a typed keyframe interpolation mode.
pub(crate) fn keyframe_interpolation_message_id(
    interpolation: mondrian_core::automation::InterpolationType,
) -> &'static str {
    use mondrian_core::automation::InterpolationType;
    match interpolation {
        InterpolationType::Hold => "keyframe-interpolation-hold",
        InterpolationType::Linear => "keyframe-interpolation-linear",
        InterpolationType::Bezier => "keyframe-interpolation-bezier",
        InterpolationType::AutoBezier => "keyframe-interpolation-auto-bezier",
        InterpolationType::ContinuousBezier => "keyframe-interpolation-continuous-bezier",
        InterpolationType::EaseIn => "keyframe-interpolation-ease-in",
        InterpolationType::EaseOut => "keyframe-interpolation-ease-out",
    }
}

/// Shared product message ID for the exact Export lifecycle phase.
pub(crate) fn export_progress_phase_message_id(
    phase: mondrian_export::ExportProgressPhase,
) -> &'static str {
    use mondrian_export::ExportProgressPhase;
    match phase {
        ExportProgressPhase::Preparing => "export-job-preparing",
        ExportProgressPhase::Rendering => "export-job-rendering",
        ExportProgressPhase::Encoding => "export-job-encoding",
        ExportProgressPhase::Packaging => "export-job-packaging",
        ExportProgressPhase::Validating => "export-job-validating",
        ExportProgressPhase::Publishing => "export-job-publishing",
    }
}

/// Stable UI message key for a built-in visual effect.
pub(crate) fn builtin_effect_message_id(effect_type: &EffectType) -> Option<String> {
    effect_type
        .key()
        .strip_prefix("builtin.")
        .map(|key| format!("effect-{}", key.replace('_', "-")))
}

/// Category display key; the category path itself remains a stable tree node ID.
pub(crate) fn effect_category_message_id(category: &str) -> Option<&'static str> {
    match category {
        "颜色" => Some("effect-category-color"),
        "调色" => Some("effect-category-grading"),
        "模糊与锐化" => Some("effect-category-blur-sharpen"),
        "风格化" => Some("effect-category-stylize"),
        "变换" => Some("effect-category-transform"),
        "抠像" => Some("effect-category-keying"),
        "插件" => Some("effect-category-plugins"),
        "外部效果" => Some("effect-category-external"),
        "变换与尺寸" => Some("effect-category-transform-and-size"),
        "变形" => Some("effect-category-distort"),
        "修复" => Some("effect-category-restore"),
        "光" => Some("effect-category-light"),
        "时间" => Some("effect-category-time"),
        "光效" => Some("effect-category-glow"),
        "胶片质感" => Some("effect-category-film-look"),
        "边缘效果" => Some("effect-category-edge"),
        "通道" => Some("effect-category-channel"),
        "生成器" => Some("effect-category-generator"),
        "颜色/调色" => Some("effect-category-color-grading"),
        "边缘修补" => Some("effect-category-edge-repair"),
        "擦除物体" => Some("effect-category-object-removal"),
        "粒子与模拟" => Some("effect-category-simulation"),
        _ => None,
    }
}

fn builtin_parameter_group_message_id(group: &str) -> Option<&'static str> {
    match group {
        "ASC CDL" => Some("parameter-group-asc-cdl"),
        "HDR · Blacks" => Some("parameter-group-hdr-blacks"),
        "HDR · Dark" => Some("parameter-group-hdr-dark"),
        "HDR · Global" => Some("parameter-group-hdr-global"),
        "HDR · Highlights" => Some("parameter-group-hdr-highlights"),
        "HDR · Light" => Some("parameter-group-hdr-light"),
        "HDR · Shadows" => Some("parameter-group-hdr-shadows"),
        "HDR · Specular" => Some("parameter-group-hdr-specular"),
        "HSL" => Some("parameter-group-hsl"),
        "JPEG 损坏" => Some("parameter-group-jpeg-damage"),
        "LUT" => Some("parameter-group-lut"),
        "三向色轮 · 输入预调" => Some("parameter-group-color-wheel-input"),
        "三向色轮 · 色彩平衡" => Some("parameter-group-color-wheel-balance"),
        "三向色轮 · 色调范围" => Some("parameter-group-color-wheel-tone-range"),
        "三向色轮 · 主色轮" => Some("parameter-group-color-wheel-master"),
        "三向色轮 · 输入输出色阶" => Some("parameter-group-color-wheel-levels"),
        "三向色轮 · 阴影" => Some("parameter-group-color-wheel-shadows"),
        "三向色轮 · 中间调" => Some("parameter-group-color-wheel-midtones"),
        "三向色轮 · 高光" => Some("parameter-group-color-wheel-highlights"),
        "三向色轮 · 辅助颜色校正" => Some("parameter-group-color-wheel-secondary"),
        "三向色轮 · 仅预览" => Some("parameter-group-color-wheel-preview"),
        "Qualifier" => Some("parameter-group-qualifier"),
        "Qualifier · 3D" => Some("parameter-group-qualifier-3d"),
        "Qualifier · Matte" => Some("parameter-group-qualifier-matte"),
        "HSL Keyer" => Some("parameter-group-hsl-keyer"),
        "HSL Keyer · Finesse" => Some("parameter-group-hsl-keyer-finesse"),
        "HSL Keyer · Garbage Matte" => Some("parameter-group-hsl-keyer-garbage-matte"),
        "VR 转换器" => Some("parameter-group-vr-converter"),
        "VR 旋转球面" => Some("parameter-group-vr-rotate-sphere"),
        "VR 球面到平面" => Some("parameter-group-vr-sphere-to-plane"),
        "VR 平面到球面" => Some("parameter-group-vr-project-2d"),
        "万花筒" => Some("parameter-group-kaleidoscope"),
        "三色调" => Some("parameter-group-tritone"),
        "亮度对比度" => Some("parameter-group-brightness-contrast"),
        "亮度键" => Some("parameter-group-luma-key"),
        "偏移" => Some("parameter-group-offset"),
        "凸出" => Some("parameter-group-bulge"),
        "凹痕" => Some("parameter-group-dent"),
        "弯曲" => Some("parameter-group-warp"),
        "网格变形" => Some("parameter-group-grid-warp"),
        "纹理化" => Some("parameter-group-texturize"),
        "祛线" => Some("parameter-group-wire-removal"),
        "分形噪波" => Some("parameter-group-fractal-noise"),
        "差值遮罩" => Some("parameter-group-difference-matte"),
        "混合" => Some("parameter-group-blend"),
        "复合运算" => Some("parameter-group-compound-arithmetic"),
        "复合模糊" => Some("parameter-group-compound-blur"),
        "矢量模糊" => Some("parameter-group-vector-blur"),
        "光圈属性" => Some("parameter-group-camera-lens-blur-iris"),
        "模糊图" => Some("parameter-group-camera-lens-blur-map"),
        "散景高光" => Some("parameter-group-camera-lens-blur-highlights"),
        "景深模糊" => Some("parameter-group-camera-lens-blur-boundary"),
        "焦散" => Some("parameter-group-caustics"),
        "碎片" => Some("parameter-group-shatter"),
        "泡沫" => Some("parameter-group-foam"),
        "卡片动画" => Some("parameter-group-card-field"),
        "深度模糊" => Some("parameter-group-depth-blur"),
        "高级闪电" => Some("parameter-group-advanced-lightning"),
        "光照环境" => Some("parameter-group-lighting-effects-surface"),
        "液化笔刷" => Some("parameter-group-liquify-brush"),
        "扭曲网格" => Some("parameter-group-liquify-mesh"),
        "绘画笔刷" => Some("parameter-group-paint-brush"),
        "绘画笔触" => Some("parameter-group-paint-stroke"),
        "胶片模糊与偏色" => Some("parameter-group-film-damage-softening"),
        "清洁板" => Some("parameter-group-clean-plate"),
        "坏点修复" => Some("parameter-group-dead-pixel-fixer"),
        "像素爆散" => Some("parameter-group-pixel-burst"),
        "球阵" => Some("parameter-group-sphere-grid"),
        "勾画" => Some("parameter-group-contour-lights"),
        "胶片暗角" => Some("parameter-group-film-damage-vignette"),
        "胶片污迹" => Some("parameter-group-film-damage-dirt"),
        "胶片纤维与曝光" => Some("parameter-group-film-damage-wear"),
        "胶片划痕 1" => Some("parameter-group-film-damage-scratch-1"),
        "胶片划痕 2" => Some("parameter-group-film-damage-scratch-2"),
        "胶片划痕 3" => Some("parameter-group-film-damage-scratch-3"),
        "胶片划痕 4" => Some("parameter-group-film-damage-scratch-4"),
        "胶片划痕 5" => Some("parameter-group-film-damage-scratch-5"),
        "光照凹凸图" => Some("parameter-group-lighting-effects-bump"),
        "光照 1" => Some("parameter-group-lighting-effects-light-1"),
        "光照 2" => Some("parameter-group-lighting-effects-light-2"),
        "光照 3" => Some("parameter-group-lighting-effects-light-3"),
        "光照 4" => Some("parameter-group-lighting-effects-light-4"),
        "光照 5" => Some("parameter-group-lighting-effects-light-5"),
        "闪电光核" => Some("parameter-group-advanced-lightning-core"),
        "闪电辉光" => Some("parameter-group-advanced-lightning-glow"),
        "闪电路径" => Some("parameter-group-advanced-lightning-path"),
        "闪电细节" => Some("parameter-group-advanced-lightning-expert"),
        "射光源" => Some("parameter-group-light-rays-source"),
        "射线形状" => Some("parameter-group-light-rays-shape"),
        "射光外观" => Some("parameter-group-light-rays-appearance"),
        "微光闪烁" => Some("parameter-group-light-rays-shimmer"),
        "大气效果" => Some("parameter-group-light-rays-atmosphere"),
        "射光合成" => Some("parameter-group-light-rays-composite"),
        "分离" => Some("parameter-group-split"),
        "卷积核" => Some("parameter-group-convolution"),
        "反转" => Some("parameter-group-invert"),
        "发光" => Some("parameter-group-glow"),
        "变换" => Some("parameter-group-transform"),
        "画中画" => Some("parameter-group-picture-in-picture"),
        "内部/外部键" => Some("parameter-group-inner-outer-key"),
        "去色带" => Some("parameter-group-deband"),
        "噪点" => Some("parameter-group-noise"),
        "Exposure" => Some("parameter-group-exposure"),
        "Master" => Some("parameter-group-exposure-master"),
        "Red" => Some("parameter-group-exposure-red"),
        "Green" => Some("parameter-group-exposure-green"),
        "Blue" => Some("parameter-group-exposure-blue"),
        "广播安全" => Some("parameter-group-broadcast-safe"),
        "HDR 色调映射" => Some("parameter-group-hdr-tone-mapping"),
        "径向模糊" => Some("parameter-group-radial-blur"),
        "径向阴影" => Some("parameter-group-radial-shadow"),
        "投影" => Some("parameter-group-drop-shadow"),
        "抠像" => Some("parameter-group-chroma-key"),
        "拼贴" => Some("parameter-group-motion-tile"),
        "提取" => Some("parameter-group-extract"),
        "放大" => Some("parameter-group-magnify"),
        "散射" => Some("parameter-group-scatter"),
        "贝塞尔曲线变形" => Some("parameter-group-bezier-warp"),
        "斜面与浮雕" => Some("parameter-group-bevel"),
        "方向模糊" => Some("parameter-group-directional-blur"),
        "方框模糊" => Some("parameter-group-box-blur"),
        "旋转扭曲" => Some("parameter-group-twirl"),
        "暗角" => Some("parameter-group-vignette"),
        "曲线" => Some("parameter-group-curves"),
        "极坐标" => Some("parameter-group-polar-coordinates"),
        "查找边缘" => Some("parameter-group-find-edges"),
        "模糊" => Some("parameter-group-blur"),
        "残影" => Some("parameter-group-echo"),
        "测试信号" => Some("parameter-group-test-signals"),
        "四色渐变" => Some("parameter-group-four-color-gradient"),
        "波形变形" => Some("parameter-group-wave-warp"),
        "波纹" => Some("parameter-group-ripple"),
        "浮雕" => Some("parameter-group-emboss"),
        "渐变" => Some("parameter-group-ramp"),
        "湍流置换" => Some("parameter-group-turbulent-displace"),
        "球面化" => Some("parameter-group-spherize"),
        "画笔描边" => Some("parameter-group-brush-strokes"),
        "白平衡" => Some("parameter-group-white-balance"),
        "线性颜色键" => Some("parameter-group-linear-color-key"),
        "翻转" => Some("parameter-group-flip"),
        "自然饱和度" => Some("parameter-group-vibrance"),
        "色域限制器" => Some("parameter-group-gamut-limiter"),
        "色域映射" => Some("parameter-group-gamut-mapping"),

        "棱镜模糊" => Some("parameter-group-prism-blur"),
        "输入相位" => Some("parameter-group-palette-map-input-phase"),
        "输出循环" => Some("parameter-group-palette-map-output-cycle"),
        "修改" => Some("parameter-group-palette-map-modify"),
        "像素选择" => Some("parameter-group-palette-map-pixel-selection"),
        "遮罩" => Some("parameter-group-palette-map-masking"),
        "色彩浮雕" => Some("parameter-group-color-emboss"),
        "色相饱和度" => Some("parameter-group-hue-saturation"),
        "色调" => Some("parameter-group-tint"),
        "色调分离" => Some("parameter-group-posterize"),
        "色阶" => Some("parameter-group-levels"),
        "照片滤镜" => Some("parameter-group-photo-filter"),
        "转换通道" => Some("parameter-group-shift-channels"),
        "输出" => Some("parameter-group-output"),
        "边角定位" => Some("parameter-group-corner-pin"),
        "裁切" => Some("parameter-group-crop"),
        "通道" => Some("parameter-group-channel"),
        "通道合成器" => Some("parameter-group-channel-combiner"),
        "置换图" => Some("parameter-group-displacement-map"),
        "范围扩散" => Some("parameter-group-grow-bounds"),
        "漩涡条纹" => Some("parameter-group-smear"),
        "改变形状" => Some("parameter-group-reshape"),
        "超分放大" => Some("parameter-group-detail-preserving-upscale"),
        "环境贴图" => Some("parameter-group-environment-map"),
        "曲面几何" => Some("parameter-group-surface-map-geometry"),
        "曲面光照" => Some("parameter-group-surface-map-light"),
        "曲面材质" => Some("parameter-group-surface-map-material"),
        "玻璃表面" => Some("parameter-group-glass-surface"),
        "玻璃灯光" => Some("parameter-group-glass-light"),
        "玻璃着色" => Some("parameter-group-glass-shading"),
        "拼贴布局" => Some("parameter-group-video-collage-layout"),
        "拼贴来源" => Some("parameter-group-video-collage-sources"),
        "播放" => Some("parameter-group-video-collage-playback"),
        "第二图层" => Some("parameter-group-second-layer"),
        "通道混合器" => Some("parameter-group-channel-mixer"),
        "移除颜色遮罩" => Some("parameter-group-remove-color-matting"),
        "遮罩精修" => Some("parameter-group-matte-refine"),
        "阻塞收缩" => Some("parameter-group-choker"),
        "钝化蒙版" => Some("parameter-group-unsharp-mask"),
        "锐化" => Some("parameter-group-sharpen"),
        "镜像" => Some("parameter-group-mirror"),
        "镜头光晕" => Some("parameter-group-lens-flare"),
        "镜头畸变" => Some("parameter-group-lens-distortion"),
        "阈值" => Some("parameter-group-threshold"),
        "颗粒" => Some("parameter-group-grain"),
        "颜色偏移" => Some("parameter-group-color-offset"),
        "保留颜色" => Some("parameter-group-leave-color"),
        "定向改色" => Some("parameter-group-change-to-color"),
        "马赛克" => Some("parameter-group-mosaic"),
        "阴影/高光" => Some("parameter-group-shadow-highlight"),
        "黑白" => Some("parameter-group-black-and-white"),
        "颜色平衡" => Some("parameter-group-color-balance"),
        "中间值" => Some("parameter-group-median"),
        "最小/最大" => Some("parameter-group-minimax"),
        "溢色抑制" => Some("parameter-group-spill-suppressor"),
        "通道模糊" => Some("parameter-group-channel-blur"),
        "可选颜色" => Some("parameter-group-selective-color"),
        "粗糙边缘" => Some("parameter-group-roughen-edges"),
        "吸管填充" => Some("parameter-group-eyedropper-fill"),
        "棋盘" => Some("parameter-group-checkerboard"),
        "网格" => Some("parameter-group-grid"),
        "圆形与椭圆" => Some("parameter-group-circle-ellipse"),
        "蒙版路径描边" => Some("parameter-group-mask-path-stroke"),
        "涂写" => Some("parameter-group-scribble"),
        "书写" => Some("parameter-group-write-on"),
        "波形环境" => Some("parameter-group-wave-world"),
        "无线电波" => Some("parameter-group-radio-waves"),
        "描边" => Some("parameter-group-stroke"),
        "填充" => Some("parameter-group-fill"),
        "单元格图案" => Some("parameter-group-cell-pattern"),
        "分形" => Some("parameter-group-fractal"),
        "曼德布罗特" => Some("parameter-group-mandelbrot"),
        "朱莉娅" => Some("parameter-group-julia"),
        "反转后偏移" => Some("parameter-group-post-inversion-offset"),
        "颜色" => Some("parameter-group-color"),
        "等离子圆形" => Some("parameter-group-plasma-circles"),
        "生成画幅" => Some("parameter-group-generator-aperture"),
        "物体移除" => Some("parameter-group-object-removal"),
        "高品质" => Some("parameter-group-quality"),
        "蒙尘与划痕" => Some("parameter-group-dust-scratches"),
        "键控清理" => Some("parameter-group-key-cleaner"),
        "智能模糊" => Some("parameter-group-smart-blur"),
        "双向模糊" => Some("parameter-group-bilateral-blur"),
        "色差校正" => Some("parameter-group-chromatic-aberration-removal"),
        "基本 3D" => Some("parameter-group-basic-3d"),
        "摄像机视图" => Some("parameter-group-camera-view"),
        "遮幅填充源" => Some("parameter-group-blanking-fill-source"),
        "填充范围" => Some("parameter-group-blanking-fill-extent"),
        "填充外观" => Some("parameter-group-blanking-fill-appearance"),
        "下拉阴影" => Some("parameter-group-blanking-fill-shadow"),
        "边缘拉伸" => Some("parameter-group-blanking-fill-edge-stretch"),
        "抽帧" => Some("parameter-group-posterize-time"),
        "时间置换" => Some("parameter-group-time-displacement"),
        "时间扭曲" => Some("parameter-group-timewarp"),
        "矢量运动" => Some("parameter-group-vector-motion"),
        "运动模糊" => Some("parameter-group-motion-blur"),
        "运动去模糊" => Some("parameter-group-motion-deblur"),
        "平面跟踪" => Some("parameter-group-planar-tracker"),
        "果冻效应修复" => Some("parameter-group-rolling-shutter-repair"),
        "球面稳定" => Some("parameter-group-spherical-stabilizer"),
        "3D 摄像机跟踪" => Some("parameter-group-camera-tracker"),
        "自动改幅" => Some("parameter-group-auto-reframe"),
        "点跟踪" => Some("parameter-group-point-tracker"),
        "画面稳定器" => Some("parameter-group-stabilizer"),
        "去交错" => Some("parameter-group-deinterlace"),
        "水彩" => Some("parameter-group-watercolor"),
        "扫描线" => Some("parameter-group-scanlines"),
        "抽象画" => Some("parameter-group-abstraction"),
        "卡通" => Some("parameter-group-cartoon"),
        "漏光" => Some("parameter-group-light-leak"),
        "高光提取" => Some("parameter-group-highlight"),
        "颜色差值键" => Some("parameter-group-color-difference-key"),
        "对数转换" => Some("parameter-group-cineon-converter"),
        "胶片标定" => Some("parameter-group-film-calibration"),
        "色度适应" => Some("parameter-group-chromatic-adaptation"),
        "星空" => Some("parameter-group-star-burst"),
        "色彩空间转换" => Some("parameter-group-color-space-transform"),
        "自定义输入特性" => Some("parameter-group-custom-input-profile"),
        "OCIO 色彩配置转换" => Some("parameter-group-ocio-color-space-transform"),
        "配置文件转换" => Some("parameter-group-color-profile-converter"),
        "ACES 转换" => Some("parameter-group-aces-transform"),
        "扫光" => Some("parameter-group-light-sweep"),
        "光束" => Some("parameter-group-beam"),
        "频闪" => Some("parameter-group-strobe"),
        "胶片外观" => Some("parameter-group-film-look"),
        "缩放模糊" => Some("parameter-group-zoom-blur"),
        "翻页" => Some("parameter-group-page-turn"),
        "形状" => Some("parameter-group-shape"),
        "固态层合成" => Some("parameter-group-solid-composite"),
        "计算" => Some("parameter-group-calculations"),
        "设置通道" => Some("parameter-group-set-channels"),
        "粒子系统" => Some("parameter-group-particle-system"),
        "降噪" => Some("parameter-group-denoise"),
        "降噪时序滤波" => Some("parameter-group-denoise-temporal"),
        "降噪采样" => Some("parameter-group-denoise-calibration"),
        "降噪混合" => Some("parameter-group-denoise-blend"),
        "降噪预览区域" => Some("parameter-group-denoise-preview"),
        "颗粒预览区域" => Some("parameter-group-grain-preview"),
        "立体 3D" => Some("parameter-group-anaglyph-stereo"),
        "色调均化" => Some("parameter-group-equalize"),
        "自动校正" => Some("parameter-group-auto-correct"),
        "去闪烁" => Some("parameter-group-deflicker"),
        "简易祛线" => Some("parameter-group-simple-wire-removal"),
        "油漆桶" => Some("parameter-group-paint-bucket"),
        "色彩压缩" => Some("parameter-group-color-compressor"),
        "基本校正" => Some("parameter-group-integrated-basic"),
        "创意" => Some("parameter-group-integrated-creative"),
        "HDR 色轮" => Some("parameter-group-integrated-wheels"),
        "HSL 辅助" => Some("parameter-group-integrated-hsl"),
        "晕影" => Some("parameter-group-integrated-vignette"),
        _ => None,
    }
}

fn build_bundle(
    locale: AppUiLocale,
) -> Result<FluentBundle<Arc<FluentResource>>, LocalizationError> {
    let tag = locale.language_tag();
    let invalid = |reason| LocalizationError::InvalidCatalog { locale: tag.to_owned(), reason };
    let bundled = |cache: &'static OnceLock<Result<Arc<FluentResource>, String>>, text: &str| {
        cache
            .get_or_init(|| {
                let source = if locale == AppUiLocale::Pseudo {
                    pseudo_catalog(text)?
                } else {
                    text.to_owned()
                };
                FluentResource::try_new(source)
                    .map(Arc::new)
                    .map_err(|(_, errors)| format!("{errors:?}"))
            })
            .clone()
            .map_err(invalid)
    };
    let resource = match locale {
        AppUiLocale::ZhCn => bundled(&ZH_CN_RESOURCE, ZH_CN_CATALOG)?,
        AppUiLocale::Pseudo => bundled(&PSEUDO_RESOURCE, ZH_CN_CATALOG)?,
        AppUiLocale::EnUs => bundled(&EN_US_RESOURCE, EN_US_CATALOG)?,
        AppUiLocale::Pack(id) => match super::extensions::resource(id) {
            Some(resource) => resource,
            None => return build_bundle(AppUiLocale::ZhCn),
        },
    };
    let langid = tag
        .parse::<LanguageIdentifier>()
        .map_err(|_| LocalizationError::InvalidLocale(tag.to_owned()))?;
    let mut bundle = FluentBundle::new(vec![langid]);
    bundle.add_resource(resource).map_err(|errors| invalid(format!("{errors:?}")))?;
    Ok(bundle)
}

fn format_from(
    bundle: &FluentBundle<Arc<FluentResource>>,
    message_id: &str,
    args: Option<&FluentArgs<'_>>,
) -> Option<String> {
    let pattern = bundle.get_message(message_id)?.value()?;
    let mut errors = Vec::new();
    let text = bundle.format_pattern(pattern, args, &mut errors);
    errors.is_empty().then(|| text.into_owned())
}

// Expand catalog literals once; runtime arguments and Fluent expression
// identities remain exact, including nested already-localized messages.
fn pseudo_catalog(catalog: &str) -> Result<String, String> {
    use fluent_syntax::ast::Entry;
    let mut resource = fluent_syntax::parser::parse(catalog.to_owned())
        .map_err(|(_, errors)| format!("{errors:?}"))?;
    for entry in &mut resource.body {
        match entry {
            Entry::Message(message) => {
                if let Some(value) = &mut message.value {
                    pseudo_pattern(value, true);
                }
                for attribute in &mut message.attributes {
                    pseudo_pattern(&mut attribute.value, true);
                }
            }
            Entry::Term(term) => {
                pseudo_pattern(&mut term.value, false);
                for attribute in &mut term.attributes {
                    pseudo_pattern(&mut attribute.value, false);
                }
            }
            _ => {}
        }
    }
    Ok(fluent_syntax::serializer::serialize(&resource))
}

fn pseudo_pattern(pattern: &mut fluent_syntax::ast::Pattern<String>, boundaries: bool) {
    use fluent_syntax::ast::PatternElement;
    for element in &mut pattern.elements {
        match element {
            PatternElement::TextElement { value } => {
                let mut expanded = String::with_capacity(value.len().saturating_mul(2));
                for character in value.chars() {
                    expanded.push(character);
                    if character.is_alphabetic() {
                        expanded.push('·');
                    }
                }
                *value = expanded;
            }
            PatternElement::Placeable { expression } => pseudo_expression(expression),
        }
    }
    if boundaries {
        pattern
            .elements
            .insert(0, PatternElement::TextElement { value: "⟦".to_owned() });
        pattern.elements.push(PatternElement::TextElement { value: "⟧".to_owned() });
    }
}

fn pseudo_expression(expression: &mut fluent_syntax::ast::Expression<String>) {
    use fluent_syntax::ast::{Expression, InlineExpression};
    match expression {
        Expression::Select { variants, .. } => {
            for variant in variants {
                pseudo_pattern(&mut variant.value, false);
            }
        }
        Expression::Inline(InlineExpression::Placeable { expression }) => {
            pseudo_expression(expression)
        }
        Expression::Inline(_) => {}
    }
}

#[cfg(test)]
fn checked_catalog_ids<'a>(locale: &str, catalog: &'a str) -> std::collections::BTreeSet<&'a str> {
    use fluent_syntax::ast::Entry;

    const EXPECTED_MESSAGE_COUNT: usize = 7020;
    assert!(!catalog.contains('\r'), "{locale} catalog must be LF-only");
    assert!(
        !catalog.starts_with('\u{feff}'),
        "{locale} catalog must not have a BOM"
    );
    let resource = fluent_syntax::parser::parse(catalog)
        .unwrap_or_else(|(_, errors)| panic!("{locale} invalid catalog: {errors:?}"));
    let mut ids = std::collections::BTreeSet::new();
    for entry in resource.body {
        if let Entry::Message(message) = entry {
            let id = message.id.name;
            assert!(ids.insert(id), "{locale} duplicate message {id}");
        }
    }
    assert_eq!(ids.len(), EXPECTED_MESSAGE_COUNT, "{locale} message count");
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equalize_inspector_localizes_the_authored_pooled_rgb_choice() {
        let node = mondrian_effects::instantiate_effect_node(EffectType::Equalize).unwrap();
        let mode = node.properties.property(&EffectType::Equalize.property_path("mode")).unwrap();
        let option = &mode.descriptor.schema.enum_options[2];
        assert_eq!(option.key, "pooled_rgb");
        assert_eq!(
            option.message_id,
            "mondrian.effect.equalize.mode.pooled_rgb"
        );
        for (locale, expected) in [
            (AppUiLocale::EnUs, "Pooled RGB"),
            (AppUiLocale::ZhCn, "合并 RGB"),
        ] {
            let localizer = Localizer::new(locale).unwrap();
            assert_eq!(
                localizer.parameter_text(&option.message_id, "missing"),
                expected
            );
        }
    }

    #[test]
    fn builtin_parameter_presentations_cover_registered_schemas() {
        use std::collections::BTreeMap;
        let mut declared = BTreeMap::new();
        for kind in mondrian_effects::effect_library_types() {
            if !kind.key().starts_with("builtin.") {
                continue;
            }
            let effect = mondrian_effects::instantiate_effect_node(kind).expect("builtin schema");
            for (_, property) in effect.properties.iter() {
                declared.insert(
                    property.descriptor.schema.message_id.clone(),
                    (
                        property.descriptor.display_name.clone(),
                        property.descriptor.ui_metadata.group_name.clone(),
                    ),
                );
                for option in &property.descriptor.schema.enum_options {
                    declared.insert(
                        option.message_id.clone(),
                        (option.display_name.clone(), None),
                    );
                }
            }
        }
        let mut presentation_addresses = BTreeMap::new();
        for address in declared.keys() {
            let message_id = format!("parameter-{}", address.replace(['.', '_'], "-"));
            assert!(
                presentation_addresses.insert(message_id, address).is_none(),
                "parameter presentation address collision: {address}"
            );
        }
        for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn, AppUiLocale::Pseudo] {
            let localizer = Localizer::new(locale).expect("catalog");
            assert_eq!(
                localizer.parameter_text("vendor.custom.mode", "Vendor mode"),
                "Vendor mode"
            );
            for address in [
                "builtin.unknown.mode",
                "mondrian.effect.custom.missing",
                "external.label",
            ] {
                assert_eq!(
                    localizer.parameter_text(address, "Own caption"),
                    "Own caption"
                );
                assert_eq!(localizer.parameter_description(address), None);
            }
            let unresolved = declared
                .keys()
                .filter(|address| {
                    let id = format!("parameter-{}", address.replace(['.', '_'], "-"));
                    let actual = localizer.parameter_text(address, "<missing>");
                    actual == "<missing>" || actual != localizer.text(&id)
                })
                .collect::<Vec<_>>();
            assert!(
                unresolved.is_empty(),
                "{locale:?} Inspector cannot resolve {unresolved:?}"
            );
            let missing = declared
                .iter()
                .filter(|(address, _)| {
                    let message_id = format!("parameter-{}", address.replace(['.', '_'], "-"));
                    localizer
                        .requested
                        .get_message(&message_id)
                        .and_then(|message| message.value())
                        .is_none()
                })
                .collect::<BTreeMap<_, _>>();
            for (address, (_, group)) in &declared {
                if let Some(group) = group {
                    let message_id = builtin_parameter_group_message_id(group)
                        .expect("registered builtin group");
                    assert!(
                        localizer
                            .requested
                            .get_message(message_id)
                            .and_then(|message| message.value())
                            .is_some(),
                        "missing {locale:?} group {message_id}"
                    );
                    assert_eq!(
                        localizer.parameter_group_text(address, group),
                        localizer.text(message_id)
                    );
                }
            }
            assert_eq!(
                localizer.parameter_group_text("vendor.param", "曲线"),
                "曲线"
            );
            assert!(
                missing.is_empty(),
                "missing registered parameter presentations for {locale:?}: {}",
                serde_json::to_string(&missing).expect("missing presentation diagnostics")
            );
        }
    }

    #[test]
    fn bundled_catalogs_have_identical_message_ids() {
        let chinese = checked_catalog_ids("zh-CN", ZH_CN_CATALOG);
        let english = checked_catalog_ids("en-US", EN_US_CATALOG);
        assert_eq!(chinese, english, "a product string lacks one translation");
    }

    #[test]
    fn blend_mode_catalogs_cover_every_typed_option() {
        let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        let row_id = "inspector-blend-mode";
        assert!(
            chinese.requested.get_message(row_id).is_some(),
            "missing zh-CN: {row_id}"
        );
        assert!(
            english.requested.get_message(row_id).is_some(),
            "missing en-US: {row_id}"
        );
        for option in mondrian_core::display_labels::blend_mode_options() {
            let id = format!("blend-mode-{}", option.value.to_ascii_lowercase());
            assert!(
                chinese.requested.get_message(&id).is_some(),
                "missing zh-CN: {id}"
            );
            assert!(
                english.requested.get_message(&id).is_some(),
                "missing en-US: {id}"
            );
        }
    }

    #[test]
    fn native_file_dialog_messages_exist_in_both_catalogs() {
        let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        for id in [
            "file-dialog-create-project",
            "file-dialog-open-project",
            "file-dialog-import-media",
            "file-dialog-install-clap",
            "file-dialog-install-vst3",
            "file-dialog-install-vst3-bundle",
            "file-dialog-install-openfx-bundle",
            "file-dialog-relink-media",
            "file-dialog-save-as-project",
            "file-dialog-package-project",
            "file-dialog-export-output",
            "file-dialog-import-ancillary",
            "file-dialog-import-pse",
            "file-dialog-select-icc",
            "file-default-untitled",
            "file-default-untitled-project",
            "file-filter-project",
            "file-filter-package",
            "file-filter-video",
            "file-filter-image",
            "file-filter-audio",
            "file-filter-clap",
            "file-filter-vst3",
            "file-filter-media",
            "file-filter-export",
            "file-filter-ancillary",
            "file-filter-pse",
            "file-filter-icc",
        ] {
            assert!(
                chinese.requested.get_message(id).is_some(),
                "missing zh-CN: {id}"
            );
            assert!(
                english.requested.get_message(id).is_some(),
                "missing en-US: {id}"
            );
        }
    }

    #[test]
    fn startup_recovery_messages_exist_in_both_catalogs() {
        let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        for id in [
            "recovery-title",
            "recovery-summary",
            "recovery-time",
            "recovery-saved-at",
            "recovery-source",
            "recovery-target",
            "recovery-target-state",
            "recovery-target-missing",
            "recovery-target-same",
            "recovery-target-older",
            "recovery-target-newer",
            "recovery-safety",
            "recovery-confirm",
            "recovery-cancel",
            "recovery-age-seconds",
            "recovery-age-minutes",
            "recovery-age-hours",
            "recovery-age-days",
            "recovery-row-single",
            "recovery-row-multiple",
            "startup-recent-now",
            "startup-recent-unknown-time",
            "startup-recent-unknown-size",
            "startup-recent-file-unavailable",
            "startup-recent-detail",
        ] {
            assert!(
                chinese.requested.get_message(id).is_some(),
                "missing zh-CN: {id}"
            );
            assert!(
                english.requested.get_message(id).is_some(),
                "missing en-US: {id}"
            );
        }
    }

    #[test]
    fn pending_close_messages_exist_in_both_catalogs() {
        let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        for id in [
            "pending-close-title",
            "pending-close-body-close",
            "pending-close-body-quit",
            "pending-close-save-close",
            "pending-close-save-quit",
            "pending-close-discard",
            "pending-close-cancel",
        ] {
            assert!(
                chinese.requested.get_message(id).is_some(),
                "missing zh-CN: {id}"
            );
            assert!(
                english.requested.get_message(id).is_some(),
                "missing en-US: {id}"
            );
        }
    }

    #[test]
    fn sequence_settings_messages_exist_in_both_catalogs() {
        let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        for id in [
            "sequence-apply",
            "sequence-audio",
            "sequence-audio-discrete",
            "sequence-audio-front-30",
            "sequence-audio-front-31",
            "sequence-audio-milliseconds",
            "sequence-audio-mono",
            "sequence-audio-samples",
            "sequence-audio-speakers",
            "sequence-audio-stereo",
            "sequence-auto-tone-map",
            "sequence-cancel",
            "sequence-color-display-referred",
            "sequence-color-management",
            "sequence-color-scene-referred",
            "sequence-custom-frame-size",
            "sequence-display-frames",
            "sequence-edit-custom",
            "sequence-field-lower",
            "sequence-field-progressive",
            "sequence-field-upper",
            "sequence-format",
            "sequence-height",
            "sequence-metadata-assume-709",
            "sequence-metadata-reject",
            "sequence-name",
            "sequence-name-placeholder",
            "sequence-name-required",
            "sequence-pixel-square",
            "sequence-pixel-unknown",
            "sequence-preview",
            "sequence-preview-cache",
            "sequence-preview-resolution",
            "sequence-project-color-engine",
            "sequence-range-full",
            "sequence-range-legal",
            "sequence-resolution-fhd",
            "sequence-resolution-hd",
            "sequence-settings-description",
            "sequence-settings-title",
            "sequence-start-frame",
            "sequence-static-hdr",
            "sequence-tab-color",
            "sequence-tab-format",
            "sequence-tab-lighting",
            "sequence-tab-camera",
            "sequence-camera-yaw",
            "sequence-camera-pitch",
            "sequence-camera-roll",
            "sequence-camera-fov",
            "sequence-camera-key-add",
            "sequence-camera-key-remove",
            "sequence-camera-solved",
            "sequence-camera-manual",
            "sequence-camera-reset",
            "sequence-camera-frame",
            "sequence-tab-preview",
            "sequence-timecode-start",
            "sequence-tone-map-always",
            "sequence-tone-map-auto",
            "sequence-tone-map-never",
            "sequence-width",
            "scene-light-empty",
            "scene-light-add",
            "scene-light-remove",
            "scene-light-name",
            "scene-light-enabled",
            "scene-light-ambient",
            "scene-light-parallel",
            "scene-light-point",
            "scene-light-spot",
            "scene-light-red",
            "scene-light-green",
            "scene-light-blue",
            "scene-light-intensity",
            "scene-light-position-x",
            "scene-light-position-y",
            "scene-light-position-z",
            "scene-light-target-x",
            "scene-light-target-y",
            "scene-light-target-z",
            "scene-light-cone-angle",
            "scene-light-cone-feather",
            "scene-light-falloff-none",
            "scene-light-falloff-smooth",
            "scene-light-falloff-inverse-square",
            "scene-light-falloff-radius",
            "scene-light-falloff-distance",
            "scene-light-animated",
            "glass-bump-source-current-layer",
        ] {
            assert!(
                chinese.requested.get_message(id).is_some(),
                "missing zh-CN: {id}"
            );
            assert!(
                english.requested.get_message(id).is_some(),
                "missing en-US: {id}"
            );
        }
    }

    #[test]
    fn startup_messages_exist_in_both_catalogs() {
        let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        for id in [
            "startup-heading",
            "startup-new-project",
            "startup-open-project",
            "startup-recoverable-projects",
            "startup-recent-projects",
            "startup-no-recent-projects",
        ] {
            assert!(
                chinese.requested.get_message(id).is_some(),
                "missing zh-CN: {id}"
            );
            assert!(
                english.requested.get_message(id).is_some(),
                "missing en-US: {id}"
            );
        }
    }

    #[test]
    fn new_project_messages_exist_in_both_catalogs() {
        let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        for id in [
            "new-project-title",
            "new-project-untitled",
            "new-project-description",
            "new-project-name",
            "new-project-name-placeholder",
            "new-project-frame-size",
            "new-project-frame-rate",
            "new-project-audio",
            "new-project-color-mode",
            "new-project-resolution-hd",
            "new-project-resolution-fhd",
            "color-custom-ocio",
            "color-select-custom-ocio",
            "new-project-create-proxies",
            "new-project-preview-cache",
            "new-project-cancel",
            "new-project-create",
            "color-choose-ocio-config",
            "color-ocio-config-filter",
        ] {
            assert!(
                chinese.requested.get_message(id).is_some(),
                "missing zh-CN: {id}"
            );
            assert!(
                english.requested.get_message(id).is_some(),
                "missing en-US: {id}"
            );
        }
    }

    #[test]
    fn project_settings_messages_exist_in_both_catalogs() {
        let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        for id in [
            "project-settings-title",
            "project-settings-description",
            "project-settings-builtin-detail",
            "project-settings-aces-detail",
            "project-settings-custom-detail",
            "project-settings-cancel",
            "project-settings-apply",
        ] {
            assert!(
                chinese.requested.get_message(id).is_some(),
                "missing zh-CN: {id}"
            );
            assert!(
                english.requested.get_message(id).is_some(),
                "missing en-US: {id}"
            );
        }
    }

    #[test]
    fn viewer_messages_exist_in_both_catalogs() {
        let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        for id in [
            "panel-viewer",
            "viewer-no-sequence",
            "viewer-no-signal",
            "viewer-fit",
            "viewer-no-sequence-loaded",
            "viewer-frame-count",
            "viewer-loading",
            "viewer-color-rejected",
            "viewer-blocked",
            "viewer-failed",
            "viewer-playing",
            "viewer-ready",
            "viewer-auxiliary-effects-skipped",
            "viewer-auxiliary-detail",
            "viewer-auxiliary-unbound",
            "viewer-auxiliary-unavailable",
            "viewer-auxiliary-grade-before",
            "viewer-auxiliary-grade-after",
            "viewer-auxiliary-transition-outgoing",
            "viewer-auxiliary-transition-incoming",
            "viewer-color-rejection-detail",
        ] {
            assert!(
                chinese.requested.get_message(id).is_some(),
                "missing zh-CN: {id}"
            );
            assert!(
                english.requested.get_message(id).is_some(),
                "missing en-US: {id}"
            );
        }
    }

    #[test]
    fn asset_browser_messages_exist_in_both_catalogs() {
        let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        for id in [
            "panel-assets",
            "asset-library",
            "asset-search",
            "asset-empty-title",
            "asset-empty-description",
            "asset-no-results-title",
            "asset-no-results-description",
            "asset-library-disconnected",
            "asset-library-unavailable",
            "asset-delete-selected",
            "asset-back",
            "asset-parent",
            "asset-all",
            "asset-all-badge",
            "asset-item-count",
            "asset-kind-video",
            "asset-kind-still",
            "asset-kind-audio",
            "asset-kind-adjustment",
            "asset-kind-solid",
            "asset-offline",
            "asset-proxy",
            "asset-interpret",
            "asset-reveal",
            "asset-relink",
            "asset-disable-proxy",
            "asset-enable-proxy",
            "asset-delete",
            "asset-delete-folder",
            "asset-import",
            "asset-new",
            "asset-new-adjustment",
            "asset-new-solid",
            "asset-new-folder",
        ] {
            assert!(
                chinese.requested.get_message(id).is_some(),
                "missing zh-CN: {id}"
            );
            assert!(
                english.requested.get_message(id).is_some(),
                "missing en-US: {id}"
            );
        }
    }

    #[test]
    fn every_builtin_effect_and_category_has_chinese_and_english_copy() {
        let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        for effect_type in mondrian_effects::effect_library_types() {
            if let Some(id) = builtin_effect_message_id(&effect_type) {
                assert!(
                    chinese.requested.get_message(&id).is_some(),
                    "missing zh-CN: {id}"
                );
                assert!(
                    english.requested.get_message(&id).is_some(),
                    "missing en-US: {id}"
                );
            }
            for category in effect_type.category_path() {
                let id = effect_category_message_id(category).expect("known category key");
                assert!(
                    chinese.requested.get_message(id).is_some(),
                    "missing zh-CN: {id}"
                );
                assert!(
                    english.requested.get_message(id).is_some(),
                    "missing en-US: {id}"
                );
            }
        }
        for id in ["effect-empty", "effect-search", "effect-category-external"] {
            assert!(
                chinese.requested.get_message(id).is_some(),
                "missing zh-CN: {id}"
            );
            assert!(
                english.requested.get_message(id).is_some(),
                "missing en-US: {id}"
            );
        }
    }

    #[test]
    fn every_application_menu_row_has_chinese_and_english_copy() {
        use mondrian_ui_widgets::menu::{MenuItem, MenuItemKind};

        fn visit(items: &[MenuItem], chinese: &Localizer, english: &Localizer) {
            for item in items {
                if !matches!(item.kind, MenuItemKind::Separator) {
                    let id = item.message_id.as_deref().expect("application menu row key");
                    assert!(
                        chinese.requested.get_message(id).is_some(),
                        "missing zh-CN: {id}"
                    );
                    assert!(
                        english.requested.get_message(id).is_some(),
                        "missing en-US: {id}"
                    );
                }
                if let MenuItemKind::Submenu { children } = &item.kind {
                    visit(children, chinese, english);
                }
            }
        }

        let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        for (_, items) in crate::app_ui::menu_bar::default_menu_items() {
            visit(&items, &chinese, &english);
        }
        use mondrian_core::automation::InterpolationType;
        for interpolation in [
            InterpolationType::Hold,
            InterpolationType::Linear,
            InterpolationType::Bezier,
            InterpolationType::AutoBezier,
            InterpolationType::ContinuousBezier,
            InterpolationType::EaseIn,
            InterpolationType::EaseOut,
        ] {
            let id = keyframe_interpolation_message_id(interpolation);
            visit(
                &[MenuItem::inert(chinese.text(id)).with_message_id(id)],
                &chinese,
                &english,
            );
            assert_ne!(
                chinese.text(id),
                english.text(id),
                "each keyframe mode must have localized copy"
            );
        }
    }

    #[test]
    fn locale_resolution_keeps_project_independent_and_falls_back() {
        assert_eq!(
            AppUiLocalePreference::System.resolve(Some("en-GB")),
            AppUiLocale::EnUs
        );
        assert_eq!(
            AppUiLocalePreference::System.resolve(Some("ja-JP")),
            AppUiLocale::ZhCn
        );
        assert_eq!(
            AppUiLocalePreference::System.resolve(Some("english")),
            AppUiLocale::ZhCn
        );
        assert_eq!(
            AppUiLocalePreference::ZhCn.resolve(Some("en-US")),
            AppUiLocale::ZhCn
        );
    }

    #[test]
    fn fluent_arguments_plural_selection_and_missing_fallback_work() {
        let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        let mut args = FluentArgs::new();
        args.set("count", 1);
        assert_eq!(
            english.format("notification-import-complete", Some(&args)),
            "Imported one media file"
        );
        args.set("count", 3);
        let plural = english.format("notification-import-complete", Some(&args));
        assert!(plural.contains('3') && plural.contains("media files"));
        let mut partial = FluentArgs::new();
        partial.set("imported", 1);
        partial.set("failed", 1);
        let partial_text = english.format("notification-import-partial", Some(&partial));
        assert!(partial_text.contains("one media file"));
        assert!(partial_text.contains("one failed"));
        assert_eq!(english.text("missing-message"), "missing-message");
        let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        assert!(chinese.format("notification-import-complete", Some(&args)).contains('3'));
    }

    #[test]
    fn exact_time_reasons_localize_without_losing_rational_coordinates() {
        use crate::app::AppMessage;
        use mondrian_core::{timeline_time::TimelineTimeError, MondrianError};
        for reason in [
            TimelineTimeError::ZeroDenominator,
            TimelineTimeError::Overflow,
            TimelineTimeError::InvalidLegacyTimeBase { numerator: i64::MIN, denominator: i64::MAX },
            TimelineTimeError::InvalidFrameRate { numerator: i64::MAX, denominator: i64::MIN },
            TimelineTimeError::DomainMismatch,
            TimelineTimeError::NonInvertibleTransform,
            TimelineTimeError::NegativeDuration,
            TimelineTimeError::NonFiniteInput,
        ] {
            let message = AppMessage::from_error(&MondrianError::InvalidTimelineTime(reason));
            let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese").message(&message);
            for locale in [AppUiLocale::ZhCn, AppUiLocale::EnUs, AppUiLocale::Pseudo] {
                let localizer = Localizer::new(locale).expect("catalog");
                let text = localizer.message(&message);
                assert!(!text.contains("reason-time-"));
                if locale != AppUiLocale::ZhCn {
                    assert_ne!(text, chinese);
                }
                if matches!(
                    reason,
                    TimelineTimeError::InvalidLegacyTimeBase { .. }
                        | TimelineTimeError::InvalidFrameRate { .. }
                ) {
                    assert!(text.contains(&i64::MIN.to_string()));
                    assert!(text.contains(&i64::MAX.to_string()));
                }
            }
        }
    }

    #[test]
    fn typed_core_failures_resolve_in_all_locales_without_parsing_diagnostics() {
        use crate::app::AppMessage;
        use mondrian_core::MondrianError;
        let failures = vec![
            MondrianError::MediaOpen {
                path: "native detail / {file}".to_owned(),
                reason: "native detail / {file}".to_owned(),
            },
            MondrianError::DecodeFailed {
                asset_id: "native detail / {file}".to_owned(),
                reason: "native detail / {file}".to_owned(),
            },
            MondrianError::UnsupportedFormat { format: "native detail / {file}".to_owned() },
            MondrianError::ProxyGenerationFailed { reason: "native detail / {file}".to_owned() },
            MondrianError::TrackNotFound { track_id: "native detail / {file}".to_owned() },
            MondrianError::ClipNotFound { clip_id: "native detail / {file}".to_owned() },
            MondrianError::TimecodeOutOfRange { timecode: "native detail / {file}".to_owned() },
            MondrianError::TrackLocked { track_id: "native detail / {file}".to_owned() },
            MondrianError::ActionNotExecuted {
                action: "native detail / {file}".to_owned(),
                reason: "native detail / {file}".to_owned(),
            },
            MondrianError::GpuInitFailed { reason: "native detail / {file}".to_owned() },
            MondrianError::ShaderCompileFailed {
                shader_name: "native detail / {file}".to_owned(),
                reason: "native detail / {file}".to_owned(),
            },
            MondrianError::TextureUploadFailed { reason: "native detail / {file}".to_owned() },
            MondrianError::EffectGraphEvaluationFailed {
                reason: "native detail / {file}".to_owned(),
            },
            MondrianError::AssetNotFound { asset_id: "native detail / {file}".to_owned() },
            MondrianError::AssetFileMissing { path: "native detail / {file}".to_owned() },
            MondrianError::AssetDbError { reason: "native detail / {file}".to_owned() },
            MondrianError::AiProviderFailed {
                provider: "native detail / {file}".to_owned(),
                reason: "native detail / {file}".to_owned(),
            },
            MondrianError::AiRateLimited { provider: "native detail / {file}".to_owned() },
            MondrianError::WorkflowStepFailed {
                step_id: "native detail / {file}".to_owned(),
                reason: "native detail / {file}".to_owned(),
            },
            MondrianError::WorkflowParseFailed { reason: "native detail / {file}".to_owned() },
            MondrianError::ExportFailed { reason: "native detail / {file}".to_owned() },
            MondrianError::HwEncoderUnavailable { encoder: "native detail / {file}".to_owned() },
            MondrianError::MediaSourceRevisionUnavailable {
                path: "E:/素材/{file}".to_owned(),
                reason: "native detail".to_owned(),
            },
            MondrianError::MediaSourceRevisionChanged {
                path: "E:/素材/{file}".to_owned(),
                expected: Box::default(),
                actual: Box::default(),
            },
            MondrianError::MediaExecutionResourceUnavailable {
                operation: "decode",
                source: std::io::Error::other("native detail"),
                cleanup: None,
            },
            MondrianError::MediaExecutionResourceUnavailable {
                operation: "decode",
                source: std::io::Error::other("native detail"),
                cleanup: Some("cleanup detail".to_owned()),
            },
            MondrianError::DecodeTimeout {
                asset_id: "asset".to_owned(),
                access_mode: "preview".to_owned(),
                budget_ms: u64::MAX,
                frame: u64::MAX,
                secs: 1.25,
            },
            MondrianError::DecodeBudgetExhausted {
                asset_id: "asset".to_owned(),
                access_mode: "seek".to_owned(),
                decoded_frames: u64::MAX,
                budget_frames: u64::MAX,
                target_pts: i64::MIN,
            },
            MondrianError::DecodeTemporalMismatch {
                asset_id: "asset".to_owned(),
                access_mode: "seek".to_owned(),
                requested_pts: Some(i64::MIN),
                selected_pts: None,
                selected_duration_pts: Some(i64::MAX),
            },
            MondrianError::InvalidTimelineTime(
                mondrian_core::TimelineTime::new(1, 0).expect_err("invalid denominator"),
            ),
            MondrianError::Io(std::io::Error::other("native detail")),
            MondrianError::Serialization(
                serde_json::from_str::<serde_json::Value>("{").expect_err("invalid JSON"),
            ),
            MondrianError::Cancelled,
            MondrianError::Other(anyhow::anyhow!("native detail")),
        ];
        for failure in &failures {
            let message = AppMessage::from_error(failure);
            for locale in [AppUiLocale::ZhCn, AppUiLocale::EnUs, AppUiLocale::Pseudo] {
                let localizer = Localizer::new(locale).expect("catalog");
                assert!(
                    localizer.requested.get_message(message.id).is_some(),
                    "missing {}",
                    message.id
                );
                let text = localizer.message(&message);
                assert_ne!(text, message.id, "unresolved {failure:?}");
                if locale == AppUiLocale::EnUs {
                    assert!(text.chars().next().is_some_and(|c| c.is_ascii()), "{text}");
                }
                if matches!(failure, MondrianError::DecodeTimeout { .. }) {
                    assert!(text.contains(&u64::MAX.to_string()));
                    assert!(text.contains("1.250"));
                }
                if matches!(failure, MondrianError::DecodeTemporalMismatch { .. }) {
                    assert!(text.contains(&i64::MIN.to_string()));
                    assert!(text.contains(&i64::MAX.to_string()));
                    if locale == AppUiLocale::EnUs {
                        assert!(text.contains("not supplied"));
                    }
                }
            }
        }
    }

    #[test]
    fn contextual_core_failure_retains_context_and_typed_source_in_each_locale() {
        use crate::app::{AppMessage, AppMessageValue};
        use mondrian_core::MondrianError;
        let source = MondrianError::AssetFileMissing { path: "E:/素材/{file}.mov".to_owned() };
        let error = anyhow::Error::new(source).context("mount metadata").context("project open");
        let message = AppMessage::from_anyhow(&error);
        assert_eq!(message.id, "error-context");
        assert_eq!(
            message.args.get("context"),
            Some(&AppMessageValue::Text("project open".to_owned()))
        );
        for locale in [AppUiLocale::ZhCn, AppUiLocale::EnUs, AppUiLocale::Pseudo] {
            let localizer = Localizer::new(locale).expect("catalog");
            let text = localizer.message(&message);
            assert!(text.contains("project open"));
            assert!(text.contains("mount metadata"));
            assert!(text.contains("E:/素材/{file}.mov"));
            if locale == AppUiLocale::EnUs {
                assert!(text.contains("Asset file moved or deleted"));
            }
        }
        let opaque = anyhow::anyhow!("decoder detail").context("container detail");
        let english = Localizer::new(AppUiLocale::EnUs).expect("English");
        let text = english.message(&AppMessage::from_anyhow(&opaque));
        assert!(text.contains("container detail: decoder detail"));
        let wrapped = MondrianError::Other(error);
        assert_eq!(AppMessage::from_error(&wrapped), message);
    }

    #[test]
    fn source_revision_evidence_distinguishes_failures_with_the_same_path() {
        use crate::app::AppMessage;
        use mondrian_core::{MediaFileFingerprint, MondrianError};
        let first = MondrianError::MediaSourceRevisionChanged {
            path: "source.mov".to_owned(),
            expected: Box::default(),
            actual: Box::default(),
        };
        let changed = MondrianError::MediaSourceRevisionChanged {
            path: "source.mov".to_owned(),
            expected: Box::default(),
            actual: Box::new(MediaFileFingerprint { len: Some(20), ..Default::default() }),
        };
        assert_ne!(
            AppMessage::from_error(&first),
            AppMessage::from_error(&changed)
        );
        let english = Localizer::new(AppUiLocale::EnUs).expect("English");
        assert_eq!(
            english.message(&AppMessage::from_error(&first)),
            english.message(&AppMessage::from_error(&changed))
        );
    }

    #[test]
    fn import_summary_variants_localize_counts_without_empty_interpolations() {
        use crate::app::AppMessage;
        for (id, proxies, failed) in [
            ("status-import-summary", 0, 0),
            ("status-import-summary-proxies", 1, 0),
            ("status-import-summary-partial", 0, 1),
            ("status-import-summary-proxies-partial", 1, 1),
        ] {
            for count in [1, 2] {
                let message = AppMessage::new(id)
                    .with_count("imported", count)
                    .with_count("proxies", proxies * count)
                    .with_count("failed", failed * count);
                for locale in [AppUiLocale::ZhCn, AppUiLocale::EnUs, AppUiLocale::Pseudo] {
                    let localizer = Localizer::new(locale).expect("catalog");
                    let text = localizer.message(&message);
                    assert!(!text.contains("status-import-"), "unresolved: {text}");
                    assert!(
                        !text.contains("\u{2068}\u{2069}"),
                        "empty interpolation: {text}"
                    );
                    if locale == AppUiLocale::EnUs {
                        if count == 1 {
                            assert!(text.contains("Imported one media file"));
                        } else {
                            assert!(text.contains("media files") && text.contains('2'));
                        }
                        assert_eq!(text.contains("generating"), proxies > 0);
                        assert_eq!(text.contains("failed"), failed > 0);
                        if proxies > 0 {
                            assert!(text.contains(if count == 1 {
                                "one proxy"
                            } else {
                                "proxies"
                            }));
                        }
                        if failed > 0 && count == 1 {
                            assert!(text.contains("one failed"));
                        }
                    }
                }
            }
        }
        let english = Localizer::new(AppUiLocale::EnUs).expect("English");
        assert_eq!(
            english.message(&AppMessage::new("status-import-summary").with_count("imported", 1)),
            "Imported one media file"
        );
    }

    #[test]
    fn product_message_resolves_nested_copy_on_each_locale_projection() {
        use crate::app::AppMessage;
        let nested = AppMessage::new("notification-import-complete").with_number("count", 1);
        let message = AppMessage::new("export-status-error").with_message("error", nested.clone());
        let original = message.clone();
        for locale in [AppUiLocale::ZhCn, AppUiLocale::EnUs, AppUiLocale::Pseudo] {
            let localizer = Localizer::new(locale).expect("catalog");
            let inner = localizer.message(&nested);
            let outer = localizer.message(&message);
            assert_eq!(
                outer,
                localizer.format_text("export-status-error", "error", &inner)
            );
            assert!(outer.contains(&inner), "{outer}");
        }
        let english = Localizer::new(AppUiLocale::EnUs).expect("English");
        // Fluent isolates interpolated text for correct bidirectional rendering.
        assert_eq!(
            english.message(&message),
            "Error: \u{2068}Imported one media file\u{2069}"
        );
        assert_eq!(message, original);
    }

    #[test]
    fn product_message_preserves_large_integers_and_opaque_details() {
        use crate::app::AppMessage;
        let detail = "E:/项目/Mixed Case/{clip}.mdp";
        for locale in [AppUiLocale::ZhCn, AppUiLocale::EnUs, AppUiLocale::Pseudo] {
            let localizer = Localizer::new(locale).expect("catalog");
            for value in [i64::MIN, i64::MAX, (1_i64 << 53) + 1] {
                let message = AppMessage::new("export-status-error").with_number("error", value);
                assert!(localizer.message(&message).contains(&value.to_string()));
            }
            let largest_count =
                AppMessage::new("export-status-error").with_count("error", usize::MAX);
            assert!(localizer.message(&largest_count).contains(&usize::MAX.to_string()));
            let message = AppMessage::new("export-status-error").with_text("error", detail);
            assert!(localizer.message(&message).contains(detail));
        }
    }

    #[test]
    fn pseudo_locale_preserves_opaque_arguments_and_nested_status_text() {
        let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("pseudo");
        let status = pseudo.text("status-ready");
        let accessible = pseudo.format_text("status-history-accessibility", "status", &status);
        assert!(accessible.contains(&status), "{accessible}");
        let detail = "E:/项目/Mixed Case/{clip}.mdp · 18446744073709551615";
        let formatted = pseudo.format_text("export-status-error", "error", detail);
        assert!(formatted.contains(detail), "{formatted}");
    }

    #[test]
    fn pseudo_catalog_preserves_selectors_references_and_attributes() {
        let catalog = "-shared = Ready\nnotice = { $count ->\n    [1] Single { $name } { -shared }\n   *[other] Many { $name } { -shared }\n    }\n    .tip = Hint { $name }\n";
        let source = pseudo_catalog(catalog).expect("expand Fluent AST");
        let resource = FluentResource::try_new(source).expect("valid transformed resource");
        let mut bundle = FluentBundle::new(vec!["en-US".parse().expect("locale")]);
        bundle.add_resource(Arc::new(resource)).expect("resource");
        let name = "Untouched File.mdp";
        for (count, literal) in [(1, "S·i·n·g·l·e·"), (2, "M·a·n·y·")] {
            let mut args = FluentArgs::new();
            args.set("count", count);
            args.set("name", name);
            let result = format_from(&bundle, "notice", Some(&args)).expect("selector resolves");
            assert!(result.contains(literal), "{result}");
            assert!(result.contains(name), "{result}");
            assert!(result.contains("R·e·a·d·y·"), "term reference resolves");
            let attribute = bundle
                .get_message("notice")
                .expect("message")
                .get_attribute("tip")
                .expect("attribute");
            let mut errors = Vec::new();
            let tip = bundle.format_pattern(attribute.value(), Some(&args), &mut errors);
            assert!(errors.is_empty(), "{errors:?}");
            assert!(tip.contains(name));
            assert!(tip.contains("H·i·n·t·"));
        }
    }

    #[test]
    fn pseudo_locale_marks_and_expands_boundaries() {
        let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("pseudo catalog");
        let text = pseudo.text("preferences-language");
        assert!(text.starts_with('⟦') && text.ends_with('⟧'));
        assert!(
            text.len()
                > Localizer::new(AppUiLocale::ZhCn)
                    .expect("Chinese catalog")
                    .text("preferences-language")
                    .len()
        );
    }

    #[test]
    fn owned_panel_status_catalog_table_is_complete_in_every_requested_locale() {
        for locale in [AppUiLocale::ZhCn, AppUiLocale::EnUs, AppUiLocale::Pseudo] {
            let localizer = Localizer::new(locale).expect("catalog");
            for id in [
                "timeline-empty-no-sequence",
                "timeline-empty-no-tracks",
                "timeline-invalid-display",
                "inspector-empty-selection",
            ] {
                assert!(
                    localizer
                        .requested
                        .get_message(id)
                        .and_then(|message| message.value())
                        .is_some(),
                    "missing {locale:?} owned panel status {id}; fallback is not coverage"
                );
            }
            let opaque = "vendor.reason 用户🙂 / source=file://camera/name\nnot a catalog address";
            let message =
                crate::app::AppMessage::new("timeline-invalid-display").with_text("reason", opaque);
            let rendered = localizer.message(&message);
            assert!(
                rendered.contains(opaque),
                "opaque reason survives every requested locale including pseudo"
            );
        }
    }

    #[test]
    fn i07_auto_correct_localization_is_complete_utf8_lf_and_ordered_in_both_locales() {
        use std::collections::BTreeSet;

        const KEYS: [&str; 8] = [
            "effect-auto-correct",
            "parameter-group-auto-correct",
            "parameter-mondrian-effect-builtin-auto-correct-temporal-smoothing-label",
            "parameter-mondrian-effect-builtin-auto-correct-scene-detection-label",
            "parameter-mondrian-effect-builtin-auto-correct-trim-black-label",
            "parameter-mondrian-effect-builtin-auto-correct-trim-white-label",
            "parameter-mondrian-effect-builtin-auto-correct-neutral-midtones-label",
            "parameter-mondrian-effect-builtin-auto-correct-blend-with-original-label",
        ];
        const ZH_VALUES: [&str; 8] = [
            "自动校正",
            "自动校正",
            "时域平滑（秒）",
            "场景切换阈值",
            "修剪黑色",
            "修剪白色",
            "对齐中性中间调",
            "与原始图像混合",
        ];
        const EN_VALUES: [&str; 8] = [
            "Auto Correct",
            "Auto Correct",
            "Temporal Smoothing (s)",
            "Scene Cut Threshold",
            "Trim Black",
            "Trim White",
            "Neutralize Midtones",
            "Blend with Original",
        ];
        let mut key_sets = Vec::new();
        for (locale, catalog, values) in [
            (AppUiLocale::ZhCn, ZH_CN_CATALOG, ZH_VALUES),
            (AppUiLocale::EnUs, EN_US_CATALOG, EN_VALUES),
        ] {
            assert_eq!(
                std::str::from_utf8(catalog.as_bytes()).expect("UTF-8 catalog"),
                catalog
            );
            assert!(!catalog.starts_with('\u{feff}'), "catalog has a BOM");
            assert!(!catalog.contains('\r'), "catalog is not LF-only");
            assert!(catalog.ends_with('\n'), "catalog lacks its final LF");
            assert!(!catalog.ends_with("\n\n"), "catalog has a blank tail");
            let lines = catalog.lines().collect::<Vec<_>>();
            let tail = &lines[lines.len() - KEYS.len()..];
            assert_eq!(
                tail.iter()
                    .map(|line| line.split_once(" = ").expect("key/value line").0)
                    .collect::<Vec<_>>(),
                KEYS
            );
            for (line, (key, expected)) in tail.iter().zip(KEYS.iter().zip(values)) {
                assert_eq!(*line, format!("{key} = {expected}"));
            }
            let ids = catalog
                .lines()
                .filter_map(|line| {
                    let (key, _) = line.split_once('=')?;
                    let key = key.trim();
                    (!key.is_empty()
                        && key.bytes().all(|byte| {
                            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                        }))
                    .then_some(key)
                })
                .collect::<BTreeSet<_>>();
            for key in KEYS {
                assert!(ids.contains(key), "missing key {key} in {locale:?}");
            }
            let localizer = Localizer::new(locale).expect("catalog");
            for (key, expected) in KEYS.iter().zip(values) {
                assert_eq!(localizer.text(key), expected);
                assert!(
                    localizer.requested.get_message(key).is_some(),
                    "missing {locale:?} message {key}"
                );
            }
            key_sets.push(ids);
        }
        assert_eq!(key_sets[0], key_sets[1], "catalog key sets diverged");
        let auto_correct_keys = key_sets[0]
            .iter()
            .filter(|key| {
                key.starts_with("effect-auto-correct")
                    || key.starts_with("parameter-group-auto-correct")
                    || key.starts_with("parameter-mondrian-effect-builtin-auto-correct-")
            })
            .count();
        assert_eq!(auto_correct_keys, 8);
        let universe = mondrian_effects::effect_library_types()
            .into_iter()
            .filter(|effect_type| effect_type.key().starts_with("builtin."))
            .map(|effect_type| effect_type.key())
            .collect::<BTreeSet<_>>();
        let registered = mondrian_effects::EffectType::BUILTINS
            .iter()
            .map(mondrian_effects::EffectType::key)
            .collect::<BTreeSet<_>>();
        assert_eq!(registered.len(), 217);
        assert!(registered.contains("builtin.vr_converter"));
        assert!(registered.contains("builtin.environment_map"));
        assert!(registered.contains("builtin.vector_motion"));
        assert!(registered.contains("builtin.time_displacement"));
        assert_eq!(universe, registered);
        assert!(universe.contains("builtin.spherical_stabilizer"));
        assert!(universe.contains("builtin.camera_tracker"));
        assert!(universe.contains("builtin.depth_matte"));
        assert!(universe.contains("builtin.id_matte"));
        assert!(universe.contains("builtin.field_depth"));
        assert!(universe.contains("builtin.channel_extract"));
        assert!(universe.contains("builtin.ambient_occlusion"));
        assert!(universe.contains("builtin.fog_3d"));
        assert!(universe.contains("builtin.multi_id_matte"));
        assert!(universe.contains("builtin.card_field"));
        assert!(universe.contains("builtin.shatter"));
        assert!(universe.contains("builtin.foam"));
        assert!(universe.contains("builtin.caustics"));
        assert!(universe.contains("builtin.depth_blur"));
        assert!(universe.contains("builtin.surface_map"));
        assert!(universe.contains("builtin.integrated_color"));
        assert!(universe.contains("builtin.color_compressor"));
        assert!(universe.contains("builtin.gamut_mapping"));
        assert!(universe.contains("builtin.auto_correct"));
        assert!(universe.contains("builtin.deflicker"));
        assert!(universe.contains("builtin.motion_blur"));
        assert!(universe.contains("builtin.motion_deblur"));
        assert!(universe.contains("builtin.simple_wire_removal"));
        assert!(universe.contains("builtin.paint_bucket"));
        assert!(universe.contains("builtin.pixel_burst"));
        assert!(universe.contains("builtin.plasma"));
        assert!(universe.contains("builtin.object_removal"));
        assert!(universe.contains("builtin.contour_lights"));

        assert_eq!(
            builtin_parameter_group_message_id("自动校正"),
            Some("parameter-group-auto-correct")
        );
        let chinese = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        assert_eq!(
            chinese.parameter_group_text(
                "mondrian.effect.builtin.auto_correct.temporal_smoothing",
                "自动校正"
            ),
            "自动校正"
        );
        let english = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        assert_eq!(
            english.parameter_group_text(
                "mondrian.effect.builtin.auto_correct.temporal_smoothing",
                "自动校正"
            ),
            "Auto Correct"
        );
    }

    #[test]
    fn caustics_sequence_light_preserves_the_original_menu_and_localizes_the_new_mode() {
        let kind = mondrian_effects::EffectType::Caustics;
        let effect = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
        let row = effect.properties.property(&kind.property_path("light_type")).unwrap();
        let options = &row.descriptor.schema.enum_options;
        assert_eq!(
            options.iter().map(|entry| entry.key.as_str()).collect::<Vec<_>>(),
            ["point", "distant", "overhead", "first_sequence"]
        );
        let message = &options[3].message_id;
        for (locale, expected) in [
            (AppUiLocale::ZhCn, "首个序列灯"),
            (AppUiLocale::EnUs, "First Sequence Light"),
        ] {
            assert_eq!(
                Localizer::new(locale).unwrap().parameter_text(message, "missing"),
                expected
            );
        }
    }

    #[test]
    fn caustics_visual_ports_expose_distinct_localized_sources() {
        let kind = mondrian_effects::EffectType::Caustics;
        let effect = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
        let en = Localizer::new(AppUiLocale::EnUs).unwrap();
        let zh = Localizer::new(AppUiLocale::ZhCn).unwrap();
        assert_eq!(effect.properties.iter().count(), 28);
        for (key, chinese, english) in [
            ("bottom", "底部", "Bottom"),
            ("water_surface", "水面", "Water Surface"),
            ("sky", "天空", "Sky"),
        ] {
            let row = effect.properties.property(&kind.property_path(key)).unwrap();
            let schema = &row.descriptor.schema;
            assert_eq!(
                schema.default_value,
                mondrian_core::PropertyValue::VisualSource(
                    mondrian_core::VisualSourceReference::Unbound
                )
            );
            assert!(!schema.is_animatable);
            assert_eq!(zh.parameter_text(&schema.message_id, "missing"), chinese);
            assert_eq!(en.parameter_text(&schema.message_id, "missing"), english);
            assert_eq!(
                en.parameter_group_text(&schema.message_id, "焦散"),
                "Caustics"
            );
        }
    }

    #[test]
    fn foam_localizes_live_sources_and_every_film_material() {
        let kind = mondrian_effects::EffectType::Foam;
        let effect = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
        let en = Localizer::new(AppUiLocale::EnUs).unwrap();
        let zh = Localizer::new(AppUiLocale::ZhCn).unwrap();
        assert_eq!(effect.properties.iter().count(), 35);
        for (key, chinese, english) in [
            ("texture_layer", "气泡纹理图层", "Texture Layer"),
            ("environment", "环境映射", "Environment Map"),
            ("flow_map", "流动映射", "Flow Map"),
        ] {
            let row = effect.properties.property(&kind.property_path(key)).unwrap();
            let schema = &row.descriptor.schema;
            assert!(!schema.is_animatable);
            assert_eq!(zh.parameter_text(&schema.message_id, "missing"), chinese);
            assert_eq!(en.parameter_text(&schema.message_id, "missing"), english);
            assert_eq!(en.parameter_group_text(&schema.message_id, "泡沫"), "Foam");
        }
        let film = effect.properties.property(&kind.property_path("texture")).unwrap();
        let options = &film.descriptor.schema.enum_options;
        assert_eq!(options.len(), 19);
        for option in options {
            assert_ne!(zh.parameter_text(&option.message_id, "missing"), "missing");
            assert_ne!(en.parameter_text(&option.message_id, "missing"), "missing");
        }
        assert_eq!(
            en.parameter_text(&options[2].message_id, "missing"),
            "Soap Film"
        );
    }
    #[test]
    fn card_field_visual_ports_expose_distinct_localized_sources() {
        let kind = mondrian_effects::EffectType::CardField;
        let effect = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
        let en = Localizer::new(AppUiLocale::EnUs).unwrap();
        let zh = Localizer::new(AppUiLocale::ZhCn).unwrap();
        assert_eq!(effect.properties.iter().count(), 55);
        for (key, chinese, english) in [
            ("back_layer", "背面图层", "Back Layer"),
            ("gradient_1", "渐变图层 1", "Gradient Layer 1"),
            ("gradient_2", "渐变图层 2", "Gradient Layer 2"),
        ] {
            let row = effect.properties.property(&kind.property_path(key)).unwrap();
            let schema = &row.descriptor.schema;
            assert_eq!(
                schema.default_value,
                mondrian_core::PropertyValue::VisualSource(
                    mondrian_core::VisualSourceReference::Unbound
                )
            );
            assert!(!schema.is_animatable);
            assert_eq!(zh.parameter_text(&schema.message_id, "missing"), chinese);
            assert_eq!(en.parameter_text(&schema.message_id, "missing"), english);
            assert_eq!(
                en.parameter_group_text(&schema.message_id, "卡片动画"),
                "Card Field"
            );
        }
    }

    #[test]
    fn shatter_visual_ports_expose_distinct_localized_sources() {
        let kind = mondrian_effects::EffectType::Shatter;
        let effect = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
        let en = Localizer::new(AppUiLocale::EnUs).unwrap();
        let zh = Localizer::new(AppUiLocale::ZhCn).unwrap();
        assert_eq!(effect.properties.iter().count(), 58);
        for (key, chinese, english) in [
            ("back_layer", "背面图层", "Back Layer"),
            ("front_layer", "正面图层", "Front Layer"),
            ("side_layer", "侧面图层", "Side Layer"),
            ("custom_map", "自定义碎片图", "Custom Fracture Map"),
            ("gradient_layer", "渐变图层", "Gradient Layer"),
        ] {
            let row = effect.properties.property(&kind.property_path(key)).unwrap();
            let schema = &row.descriptor.schema;
            assert_eq!(
                schema.default_value,
                mondrian_core::PropertyValue::VisualSource(
                    mondrian_core::VisualSourceReference::Unbound
                )
            );
            assert!(!schema.is_animatable);
            assert_eq!(zh.parameter_text(&schema.message_id, "missing"), chinese);
            assert_eq!(en.parameter_text(&schema.message_id, "missing"), english);
            assert_eq!(
                en.parameter_group_text(&schema.message_id, "碎片"),
                "Shatter"
            );
        }
    }

    #[test]
    fn motion_deblur_controls_and_reconstruction_modes_are_localized() {
        let kind = EffectType::MotionDeblur;
        let node = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
        let zh = Localizer::new(AppUiLocale::ZhCn).unwrap();
        let en = Localizer::new(AppUiLocale::EnUs).unwrap();
        let title = builtin_effect_message_id(&kind).unwrap();
        assert_eq!(zh.text(&title), "运动去模糊");
        assert_eq!(en.text(&title), "Motion Deblur");
        for (name, chinese, english) in [
            (
                "duration",
                "模糊持续时间（单侧帧数）",
                "Blur Duration (Frames per Side)",
            ),
            ("method", "去模糊方法", "Deblur Method"),
            ("strength", "强度", "Strength"),
            ("sensitivity", "抖动敏感度", "Shake Sensitivity"),
        ] {
            let row = node.properties.property(&kind.property_path(name)).unwrap();
            let label = &row.descriptor.schema.message_id;
            assert_eq!(zh.parameter_text(label, "missing"), chinese);
            assert_eq!(en.parameter_text(label, "missing"), english);
            assert_eq!(
                en.parameter_group_text(label, "运动去模糊"),
                "Motion Deblur"
            );
        }
        let row = node.properties.property(&kind.property_path("method")).unwrap();
        let options = &row.descriptor.schema.enum_options;
        assert_eq!(options.len(), 2);
        for (option, (key, chinese, english)) in options.iter().zip([
            ("standard", "标准", "Standard"),
            ("high_quality", "高质量", "High Quality"),
        ]) {
            assert_eq!(option.key, key);
            assert_eq!(zh.parameter_text(&option.message_id, "missing"), chinese);
            assert_eq!(en.parameter_text(&option.message_id, "missing"), english);
        }
    }

    #[test]
    fn field_depth_original_channel_controls_are_localized() {
        let kind = EffectType::FieldDepth;
        let node = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
        let zh = Localizer::new(AppUiLocale::ZhCn).unwrap();
        let en = Localizer::new(AppUiLocale::EnUs).unwrap();
        let title = builtin_effect_message_id(&kind).unwrap();
        assert_eq!(zh.text(&title), "场深度");
        assert_eq!(en.text(&title), "Field Depth");
        for (name, chinese, english) in [
            ("focal_plane", "焦平面", "Focal Plane"),
            ("max_radius", "最大半径", "Maximum Radius"),
            (
                "focal_plane_thickness",
                "焦平面厚度",
                "Focal Plane Thickness",
            ),
            ("focal_bias", "焦点偏移", "Focal Bias"),
        ] {
            let control = node.properties.property(&kind.property_path(name)).unwrap();
            let label = &control.descriptor.schema.message_id;
            assert_eq!(zh.parameter_text(label, "missing"), chinese);
            assert_eq!(en.parameter_text(label, "missing"), english);
            assert_eq!(en.parameter_group_text(label, "模糊"), "Blur");
        }
    }

    #[test]
    fn data_matte_inspector_resolves_native_plane_controls_in_both_locales() {
        let zh = Localizer::new(AppUiLocale::ZhCn).unwrap();
        let en = Localizer::new(AppUiLocale::EnUs).unwrap();
        for (kind, title, english_title, controls) in [
            (
                EffectType::MultiIdMatte,
                "多对象 ID 遮罩",
                "Multi-ID Matte",
                &[
                    ("mode", "模式", "Mode"),
                    ("id_list", "ID 列表", "ID List"),
                    ("channel", "输出通道", "Output Channel"),
                    ("preserve_edges", "保留边缘", "Preserve Edges"),
                    ("show_matte", "显示遮罩", "Show Matte"),
                    ("edge_expansion", "边缘扩边", "Edge Expansion"),
                ][..],
            ),
            (
                EffectType::TimeDisplacement,
                "时间置换",
                "Time Displacement",
                &[
                    ("map_source", "时间置换图层", "Time Displacement Map"),
                    (
                        "max_displacement_time",
                        "最大移位时间（秒）",
                        "Maximum Displacement (s)",
                    ),
                    (
                        "time_resolution",
                        "时间分辨率（帧/秒）",
                        "Time Resolution (fps)",
                    ),
                    ("stretch_map", "拉伸置换图以适应画面", "Stretch Map to Fit"),
                ][..],
            ),
            (
                EffectType::Fog3D,
                "雾 3D",
                "Fog 3D",
                &[
                    ("color", "雾颜色", "Fog Color"),
                    ("start_depth", "雾开始深度", "Start Depth"),
                    ("end_depth", "雾结束深度", "End Depth"),
                    ("opacity", "雾不透明度", "Fog Opacity"),
                    ("scattering", "散布浓度", "Scattering Density"),
                    ("fog_background", "多雾背景", "Fog Background"),
                    ("gradient_layer", "渐变图层", "Gradient Layer"),
                    ("layer_contribution", "图层贡献", "Layer Contribution"),
                ][..],
            ),
            (
                EffectType::AmbientOcclusion,
                "环境光遮蔽",
                "Ambient Occlusion",
                &[
                    ("camera", "相机投影", "Camera Projection"),
                    ("eye", "视角", "Eye"),
                    ("focal_x", "手动水平焦距", "Manual Focal Length X"),
                    ("focal_y", "手动垂直焦距", "Manual Focal Length Y"),
                    ("center_x", "手动主点 X", "Manual Principal Point X"),
                    ("center_y", "手动主点 Y", "Manual Principal Point Y"),
                    ("kernel", "采样分布", "Sample Distribution"),
                    ("radius", "遮蔽半径", "Occlusion Radius"),
                    ("samples", "采样数量", "Samples"),
                    ("gamma", "伽马", "Gamma"),
                    ("lift", "提升", "Lift"),
                    ("tint_red", "红色遮蔽强度", "Red Occlusion Strength"),
                    ("tint_green", "绿色遮蔽强度", "Green Occlusion Strength"),
                    ("tint_blue", "蓝色遮蔽强度", "Blue Occlusion Strength"),
                    ("output", "输出模式", "Output Mode"),
                ][..],
            ),
            (
                EffectType::ChannelExtract,
                "3D 通道提取",
                "3D Channel Extract",
                &[
                    ("channel", "3D 通道", "3D Channel"),
                    ("black_point", "黑场", "Black Point"),
                    ("white_point", "白场", "White Point"),
                    ("antialias", "消除锯齿", "Anti-alias"),
                    ("clamp_output", "固定输出", "Clamp Output"),
                    ("invert_depth", "反转景深映射", "Invert Depth Mapping"),
                ][..],
            ),
            (
                EffectType::DepthMatte,
                "深度遮罩",
                "Depth Matte",
                &[
                    ("depth", "深度阈值", "Depth Threshold"),
                    ("feather", "深度羽化", "Depth Feather"),
                    ("invert", "反转遮罩", "Invert Matte"),
                ][..],
            ),
            (
                EffectType::IdMatte,
                "ID 遮罩",
                "ID Matte",
                &[
                    ("channel", "ID 通道", "ID Channel"),
                    ("id", "选取 ID", "Selected ID"),
                    ("feather", "羽化半径", "Feather Radius"),
                    ("invert", "反转遮罩", "Invert Matte"),
                    ("use_coverage", "使用覆盖率", "Use Coverage"),
                ][..],
            ),
        ] {
            let effect = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
            let message = builtin_effect_message_id(&kind).unwrap();
            assert_eq!(zh.text(&message), title);
            assert_eq!(en.text(&message), english_title);
            assert_eq!(effect.properties.iter().count(), controls.len());
            for &(key, chinese, english) in controls {
                let row = effect.properties.property(&kind.property_path(key)).unwrap();
                let label = &row.descriptor.schema.message_id;
                assert_eq!(zh.parameter_text(label, "missing"), chinese);
                assert_eq!(en.parameter_text(label, "missing"), english);
                assert_eq!(en.parameter_group_text(label, "通道"), "Channel");
            }
        }
        for (address, chinese, english) in [
            (
                "mondrian.effect.ambient_occlusion.camera.file",
                "原片矩阵",
                "File Matrices",
            ),
            (
                "mondrian.effect.ambient_occlusion.camera.manual",
                "手动内参",
                "Manual Intrinsics",
            ),
            (
                "mondrian.effect.ambient_occlusion.eye.default",
                "默认视角",
                "Default View",
            ),
            (
                "mondrian.effect.ambient_occlusion.eye.left",
                "左眼",
                "Left Eye",
            ),
            (
                "mondrian.effect.ambient_occlusion.eye.right",
                "右眼",
                "Right Eye",
            ),
            (
                "mondrian.effect.ambient_occlusion.kernel.uniform",
                "均匀",
                "Uniform",
            ),
            (
                "mondrian.effect.ambient_occlusion.kernel.near",
                "靠近中心",
                "Center Weighted",
            ),
            (
                "mondrian.effect.ambient_occlusion.output.multiply",
                "叠加到原片",
                "Multiply over Source",
            ),
            (
                "mondrian.effect.ambient_occlusion.output.visibility",
                "可见度图",
                "Visibility Map",
            ),
        ] {
            assert_eq!(zh.parameter_text(address, "missing"), chinese);
            assert_eq!(en.parameter_text(address, "missing"), english);
        }
        for (key, chinese, english) in [
            ("mode.object", "对象", "Object"),
            ("mode.material", "材质", "Material"),
            ("channel.rgba", "RGBA", "RGBA"),
            ("channel.red", "红", "Red"),
            ("channel.green", "绿", "Green"),
            ("channel.blue", "蓝", "Blue"),
        ] {
            let address = format!("mondrian.effect.multi_id_matte.{key}");
            assert_eq!(zh.parameter_text(&address, "missing"), chinese);
            assert_eq!(en.parameter_text(&address, "missing"), english);
        }
        for (key, chinese, english) in [
            (
                "input_projection.equirectangular",
                "等距柱状",
                "Equirectangular",
            ),
            (
                "output_projection.cube_3x2",
                "立方体（3 × 2）",
                "Cubemap (3 × 2)",
            ),
            (
                "output_projection.equidistant_fisheye",
                "等距鱼眼",
                "Equidistant Fisheye",
            ),
            ("layout.side_by_side", "左右", "Side-by-Side"),
        ] {
            let address = format!("mondrian.effect.vr_converter.{key}");
            assert_eq!(zh.parameter_text(&address, "missing"), chinese);
            assert_eq!(en.parameter_text(&address, "missing"), english);
        }
        for (key, chinese, english) in [
            ("depth", "深度", "Depth"),
            ("texture_uv", "纹理坐标", "Texture UV"),
            ("surface_normal", "表面法线", "Surface Normals"),
            ("coverage", "覆盖率", "Coverage"),
            ("background_rgb", "背景颜色", "Background RGB"),
            ("material_id", "材质 ID", "Material ID"),
            ("object_id", "对象 ID", "Object ID"),
            ("velocity", "速度", "Velocity"),
        ] {
            let address = format!("mondrian.effect.channel_extract.channel.{key}");
            assert_eq!(zh.parameter_text(&address, "missing"), chinese);
            assert_eq!(en.parameter_text(&address, "missing"), english);
        }
        for (key, chinese, english) in [
            ("object", "对象 ID", "Object ID"),
            ("material", "材质 ID", "Material ID"),
        ] {
            let address = format!("mondrian.effect.id_matte.channel.{key}");
            assert_eq!(zh.parameter_text(&address, "missing"), chinese);
            assert_eq!(en.parameter_text(&address, "missing"), english);
        }
    }

    #[test]
    fn depth_blur_labels_cover_the_explicit_image_and_both_sampling_modes() {
        let zh = Localizer::new(AppUiLocale::ZhCn).unwrap();
        let en = Localizer::new(AppUiLocale::EnUs).unwrap();
        assert_eq!(
            builtin_parameter_group_message_id("深度模糊"),
            Some("parameter-group-depth-blur")
        );
        for (key, zh_label, en_label) in [
            ("effect-depth-blur", "深度模糊", "Depth Blur"),
            ("parameter-group-depth-blur", "深度模糊", "Depth Blur"),
            (
                "parameter-mondrian-effect-builtin-depth-blur-depth-source-label",
                "深度来源",
                "Depth Source",
            ),
            (
                "parameter-mondrian-effect-builtin-depth-blur-source-z-focus-label",
                "原片 Z 焦平面",
                "Focal Plane (Source Z Units)",
            ),
            (
                "parameter-mondrian-effect-builtin-depth-blur-source-z-width-label",
                "原片 Z 对焦范围宽度",
                "In-Focus Width (Source Z Units)",
            ),
            (
                "parameter-mondrian-effect-depth-blur-depth-source-visual",
                "深度图",
                "Depth Map",
            ),
            (
                "parameter-mondrian-effect-depth-blur-depth-source-native-z",
                "原片 Z 通道",
                "Original Z Channel",
            ),
            (
                "parameter-mondrian-effect-depth-blur-depth-source-named-z",
                "按名称选择原片 Z",
                "Named Original Z Channel",
            ),
            (
                "parameter-mondrian-effect-builtin-depth-blur-source-z-part-label",
                "原片部件名（可留空）",
                "Part Name (Optional)",
            ),
            (
                "parameter-mondrian-effect-builtin-depth-blur-source-z-channel-label",
                "原片 Z 通道名（如 near.Z）",
                "Z Channel Name (e.g. near.Z)",
            ),
            (
                "parameter-mondrian-effect-builtin-depth-blur-depth-map-label",
                "深度图",
                "Depth Map",
            ),
            (
                "parameter-mondrian-effect-builtin-depth-blur-map-channel-label",
                "深度通道",
                "Depth Channel",
            ),
            (
                "parameter-mondrian-effect-builtin-depth-blur-map-filter-label",
                "深度图采样",
                "Depth Map Sampling",
            ),
            (
                "parameter-mondrian-effect-builtin-depth-blur-lock-xy-label",
                "锁定横纵半径",
                "Link Radii",
            ),
            (
                "parameter-mondrian-effect-builtin-depth-blur-radius-x-label",
                "水平模糊半径",
                "Horizontal Blur Radius",
            ),
            (
                "parameter-mondrian-effect-builtin-depth-blur-radius-y-label",
                "垂直模糊半径",
                "Vertical Blur Radius",
            ),
            (
                "parameter-mondrian-effect-builtin-depth-blur-focal-point-label",
                "焦平面",
                "Focal Plane",
            ),
            (
                "parameter-mondrian-effect-builtin-depth-blur-depth-of-field-label",
                "对焦范围宽度",
                "In-Focus Width",
            ),
            (
                "parameter-mondrian-effect-builtin-depth-blur-z-scale-label",
                "深度缩放",
                "Depth Scale",
            ),
            (
                "parameter-mondrian-effect-depth-blur-map-channel-luminance",
                "亮度",
                "Luminance",
            ),
            (
                "parameter-mondrian-effect-depth-blur-map-channel-red",
                "红色",
                "Red",
            ),
            (
                "parameter-mondrian-effect-depth-blur-map-channel-green",
                "绿色",
                "Green",
            ),
            (
                "parameter-mondrian-effect-depth-blur-map-channel-blue",
                "蓝色",
                "Blue",
            ),
            (
                "parameter-mondrian-effect-depth-blur-map-channel-alpha",
                "Alpha",
                "Alpha",
            ),
            (
                "parameter-mondrian-effect-depth-blur-map-filter-linear",
                "双线性",
                "Bilinear",
            ),
            (
                "parameter-mondrian-effect-depth-blur-map-filter-nearest",
                "最近邻",
                "Nearest Neighbor",
            ),
        ] {
            assert_eq!(zh.text(key), zh_label);
            assert_eq!(en.text(key), en_label);
        }
    }

    #[test]
    fn i08_paint_bucket_localization_covers_labels_and_all_enum_options_in_both_locales() {
        use std::collections::BTreeSet;

        let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");

        for (key, zh_value, en_value) in [
            ("effect-paint-bucket", "油漆桶", "Paint Bucket"),
            ("parameter-group-paint-bucket", "油漆桶", "Paint Bucket"),
            (
                "parameter-mondrian-effect-builtin-paint-bucket-fill-point-label",
                "填充点",
                "Fill Point",
            ),
            (
                "parameter-mondrian-effect-builtin-paint-bucket-fill-selector-label",
                "填充选择器",
                "Fill Selector",
            ),
            (
                "parameter-mondrian-effect-builtin-paint-bucket-tolerance-label",
                "容差",
                "Tolerance",
            ),
            (
                "parameter-mondrian-effect-builtin-paint-bucket-view-threshold-label",
                "蒙版预览强度",
                "Mask Preview Amount",
            ),
            (
                "parameter-mondrian-effect-builtin-paint-bucket-stroke-label",
                "描边",
                "Stroke",
            ),
            (
                "parameter-mondrian-effect-builtin-paint-bucket-context-label",
                "边缘半径",
                "Edge Radius",
            ),
            (
                "parameter-mondrian-effect-builtin-paint-bucket-invert-fill-label",
                "反转填充",
                "Invert Fill",
            ),
            (
                "parameter-mondrian-effect-builtin-paint-bucket-color-label",
                "颜色",
                "Color",
            ),
            (
                "parameter-mondrian-effect-builtin-paint-bucket-opacity-label",
                "不透明度",
                "Opacity",
            ),
            (
                "parameter-mondrian-effect-builtin-paint-bucket-blend-mode-label",
                "混合模式",
                "Blend Mode",
            ),
        ] {
            assert_eq!(zh.text(key), zh_value, "zh-CN key {key}");
            assert_eq!(en.text(key), en_value, "en-US key {key}");
        }

        let mut expected_options = BTreeSet::new();
        for (prefix, options) in [
            (
                "fill-selector",
                &mondrian_effects::PAINT_BUCKET_FILL_SELECTOR_OPTIONS[..],
            ),
            ("stroke", &mondrian_effects::PAINT_BUCKET_STROKE_OPTIONS[..]),
            (
                "blend-mode",
                &mondrian_effects::PAINT_BUCKET_BLEND_MODE_OPTIONS[..],
            ),
        ] {
            for option in options {
                let key = format!(
                    "parameter-mondrian-effect-paint-bucket-{prefix}-{}",
                    option.code
                );
                assert_eq!(zh.text(&key), option.zh, "zh-CN option {key}");
                assert_eq!(en.text(&key), option.en, "en-US option {key}");
                assert!(
                    pseudo.requested.get_message(&key).is_some(),
                    "missing Pseudo option {key}"
                );
                assert!(
                    expected_options.insert(key),
                    "duplicate expected Paint Bucket option key"
                );
            }
        }
        assert_eq!(expected_options.len(), 34);
        assert_eq!(
            mondrian_effects::PAINT_BUCKET_FILL_SELECTOR_OPTIONS.len(),
            6
        );
        assert_eq!(mondrian_effects::PAINT_BUCKET_STROKE_OPTIONS.len(), 5);
        assert_eq!(mondrian_effects::PAINT_BUCKET_BLEND_MODE_OPTIONS.len(), 23);
        assert_eq!(
            zh.text("parameter-mondrian-effect-paint-bucket-blend-mode-1"),
            "仅填充"
        );
        assert_eq!(
            en.text("parameter-mondrian-effect-paint-bucket-blend-mode-1"),
            "Fill Only"
        );
        assert_eq!(
            zh.text("parameter-mondrian-effect-paint-bucket-fill-selector-6"),
            "亮度（项目扩展）"
        );
        assert_eq!(
            en.text("parameter-mondrian-effect-paint-bucket-fill-selector-6"),
            "Luminance (Project Extension)"
        );

        for (locale, catalog) in [("zh-CN", ZH_CN_CATALOG), ("en-US", EN_US_CATALOG)] {
            let keys = catalog
                .lines()
                .filter_map(|line| line.split_once(" = ").map(|(key, _)| key))
                .collect::<BTreeSet<_>>();
            let actual_options = keys
                .iter()
                .filter(|key| key.starts_with("parameter-mondrian-effect-paint-bucket-"))
                .map(|key| (*key).to_owned())
                .collect::<BTreeSet<_>>();
            assert_eq!(
                actual_options, expected_options,
                "{locale} Paint Bucket option keys differ from the authoritative option tables"
            );
            let paint_bucket_keys = keys
                .iter()
                .filter(|key| {
                    key.starts_with("effect-paint-bucket")
                        || key.starts_with("parameter-group-paint-bucket")
                        || key.starts_with("parameter-mondrian-effect-paint-bucket-")
                        || key.starts_with("parameter-mondrian-effect-builtin-paint-bucket-")
                })
                .count();
            assert_eq!(
                paint_bucket_keys, 46,
                "{locale} Paint Bucket key count (2 identity + 10 labels + 34 options)"
            );
        }

        assert_eq!(
            builtin_parameter_group_message_id("油漆桶"),
            Some("parameter-group-paint-bucket")
        );
        assert_eq!(
            zh.parameter_group_text("mondrian.effect.builtin.paint_bucket.tolerance", "油漆桶"),
            "油漆桶"
        );
        assert_eq!(
            en.parameter_group_text("mondrian.effect.builtin.paint_bucket.tolerance", "油漆桶"),
            "Paint Bucket"
        );
    }

    #[test]
    fn sim08_pixel_burst_localization_covers_labels_and_all_object_options_in_both_locales() {
        use std::collections::BTreeSet;

        let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");

        for (key, zh_value, en_value) in [
            ("effect-pixel-burst", "像素爆散", "Pixel Burst"),
            ("parameter-group-pixel-burst", "像素爆散", "Pixel Burst"),
            (
                "parameter-mondrian-effect-builtin-pixel-burst-force-label",
                "初速度（像素/秒）",
                "Launch Speed (px/s)",
            ),
            (
                "parameter-mondrian-effect-builtin-pixel-burst-gravity-label",
                "重力加速度（像素/帧²）",
                "Gravity (px/frame²)",
            ),
            (
                "parameter-mondrian-effect-builtin-pixel-burst-spinning-label",
                "旋转速度（度/秒）",
                "Spin (°/s)",
            ),
            (
                "parameter-mondrian-effect-builtin-pixel-burst-force-center-label",
                "力中心",
                "Force Center",
            ),
            (
                "parameter-mondrian-effect-builtin-pixel-burst-direction-randomness-label",
                "方向随机性",
                "Direction Randomness",
            ),
            (
                "parameter-mondrian-effect-builtin-pixel-burst-speed-randomness-label",
                "速度随机性",
                "Speed Randomness",
            ),
            (
                "parameter-mondrian-effect-builtin-pixel-burst-grid-spacing-label",
                "网格间距",
                "Grid Spacing",
            ),
            (
                "parameter-mondrian-effect-builtin-pixel-burst-object-label",
                "碎片形状",
                "Object",
            ),
            (
                "parameter-mondrian-effect-builtin-pixel-burst-start-time-label",
                "开始时间（秒）",
                "Start Time (sec)",
            ),
        ] {
            assert_eq!(zh.text(key), zh_value, "zh-CN {key}");
            assert_eq!(en.text(key), en_value, "en-US {key}");
            assert!(
                pseudo.requested.get_message(key).is_some(),
                "missing Pseudo {key}"
            );
        }

        let mut zh_labels = BTreeSet::new();
        let mut en_labels = BTreeSet::new();
        for key in [
            "parameter-mondrian-effect-builtin-pixel-burst-force-label",
            "parameter-mondrian-effect-builtin-pixel-burst-gravity-label",
            "parameter-mondrian-effect-builtin-pixel-burst-spinning-label",
            "parameter-mondrian-effect-builtin-pixel-burst-force-center-label",
            "parameter-mondrian-effect-builtin-pixel-burst-direction-randomness-label",
            "parameter-mondrian-effect-builtin-pixel-burst-speed-randomness-label",
            "parameter-mondrian-effect-builtin-pixel-burst-grid-spacing-label",
            "parameter-mondrian-effect-builtin-pixel-burst-object-label",
            "parameter-mondrian-effect-builtin-pixel-burst-start-time-label",
        ] {
            assert!(
                zh_labels.insert(zh.text(key)),
                "duplicate zh-CN label {key}"
            );
            assert!(
                en_labels.insert(en.text(key)),
                "duplicate en-US label {key}"
            );
        }
        assert_eq!(zh_labels.len(), 9);
        assert_eq!(en_labels.len(), 9);

        let expected_codes = [1_u8, 2, 3, 4, 5];
        assert_eq!(
            mondrian_effects::PIXEL_BURST_OBJECT_OPTIONS.map(|option| option.code),
            expected_codes
        );
        let mut expected_options = BTreeSet::new();
        for option in mondrian_effects::PIXEL_BURST_OBJECT_OPTIONS {
            let key = format!(
                "parameter-mondrian-effect-pixel-burst-object-{}",
                option.code
            );
            assert_eq!(zh.text(&key), option.zh);
            assert_eq!(en.text(&key), option.en);
            assert!(
                pseudo.requested.get_message(&key).is_some(),
                "missing Pseudo option {key}"
            );
            assert!(
                expected_options.insert(key),
                "duplicate expected Pixel Burst option key"
            );
        }
        assert_eq!(expected_options.len(), 5);

        assert_eq!(zh.text("effect-category-simulation"), "粒子与模拟");
        assert_eq!(en.text("effect-category-simulation"), "Simulation");
        assert_eq!(
            effect_category_message_id("粒子与模拟"),
            Some("effect-category-simulation")
        );
        assert_eq!(
            builtin_parameter_group_message_id("像素爆散"),
            Some("parameter-group-pixel-burst")
        );
        assert_eq!(
            zh.parameter_group_text(
                "mondrian.effect.builtin.pixel_burst.grid_spacing",
                "像素爆散"
            ),
            "像素爆散"
        );
        assert_eq!(
            en.parameter_group_text(
                "mondrian.effect.builtin.pixel_burst.grid_spacing",
                "像素爆散"
            ),
            "Pixel Burst"
        );

        for (locale, catalog) in [("zh-CN", ZH_CN_CATALOG), ("en-US", EN_US_CATALOG)] {
            assert!(!catalog.contains('\r'), "{locale} catalog must be LF-only");
            assert!(
                !catalog.contains("\\u{"),
                "{locale} catalog must not contain raw escapes"
            );
            let keys = catalog
                .lines()
                .filter_map(|line| line.split_once(" = ").map(|(key, _)| key))
                .collect::<BTreeSet<_>>();
            let actual_options = keys
                .iter()
                .filter(|key| key.starts_with("parameter-mondrian-effect-pixel-burst-object-"))
                .map(|key| (*key).to_owned())
                .collect::<BTreeSet<_>>();
            assert_eq!(
                actual_options, expected_options,
                "{locale} Pixel Burst option keys differ from the authoritative option table"
            );
            let pixel_burst_keys = keys
                .iter()
                .filter(|key| {
                    key.starts_with("effect-pixel-burst")
                        || key.starts_with("parameter-group-pixel-burst")
                        || key.starts_with("parameter-mondrian-effect-pixel-burst-")
                        || key.starts_with("parameter-mondrian-effect-builtin-pixel-burst-")
                })
                .count();
            assert_eq!(
                pixel_burst_keys, 16,
                "{locale} Pixel Burst key count (2 identity + 9 labels + 5 options)"
            );
            assert_eq!(
                keys.iter().filter(|key| **key == "effect-category-simulation").count(),
                1
            );
        }
    }

    #[test]
    fn sim07_sphere_grid_localization_covers_labels_and_all_option_tables_in_both_locales() {
        use std::collections::BTreeSet;

        let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");

        for (key, zh_value, en_value) in [
            ("effect-sphere-grid", "球阵", "Sphere Grid"),
            ("parameter-group-sphere-grid", "球阵", "Sphere Grid"),
            (
                "parameter-mondrian-effect-builtin-sphere-grid-grid-spacing-label",
                "网格间距",
                "Grid Spacing",
            ),
            (
                "parameter-mondrian-effect-builtin-sphere-grid-ball-size-label",
                "球体大小",
                "Ball Size",
            ),
            (
                "parameter-mondrian-effect-builtin-sphere-grid-coloring-label",
                "纹理采样",
                "Texture Sampling",
            ),
            (
                "parameter-mondrian-effect-builtin-sphere-grid-shading-label",
                "凹凸强度",
                "Relief",
            ),
            (
                "parameter-mondrian-effect-builtin-sphere-grid-scatter-label",
                "散布半径",
                "Scatter Radius",
            ),
            (
                "parameter-mondrian-effect-builtin-sphere-grid-scatter-motion-label",
                "散布角度",
                "Scatter Angle",
            ),
            (
                "parameter-mondrian-effect-builtin-sphere-grid-displace-label",
                "径向位移",
                "Radial Displacement",
            ),
            (
                "parameter-mondrian-effect-builtin-sphere-grid-displace-property-label",
                "位移依据",
                "Displacement Source",
            ),
            (
                "parameter-mondrian-effect-builtin-sphere-grid-twist-angle-label",
                "扭转角度",
                "Twist Angle",
            ),
            (
                "parameter-mondrian-effect-builtin-sphere-grid-twist-property-label",
                "扭转依据",
                "Twist Source",
            ),
            (
                "parameter-mondrian-effect-builtin-sphere-grid-rotation-axis-label",
                "旋转轴",
                "Rotation Axis",
            ),
            (
                "parameter-mondrian-effect-builtin-sphere-grid-rotation-label",
                "旋转角度",
                "Rotation Angle",
            ),
        ] {
            assert_eq!(zh.text(key), zh_value, "zh-CN {key}");
            assert_eq!(en.text(key), en_value, "en-US {key}");
            assert!(
                pseudo.requested.get_message(key).is_some(),
                "missing Pseudo {key}"
            );
        }

        let groups: [(&str, &[mondrian_effects::SphereGridOption]); 4] = [
            ("coloring", &mondrian_effects::SPHERE_GRID_COLORING_OPTIONS),
            (
                "displace-property",
                &mondrian_effects::SPHERE_GRID_DISPLACE_PROPERTY_OPTIONS,
            ),
            (
                "twist-property",
                &mondrian_effects::SPHERE_GRID_TWIST_PROPERTY_OPTIONS,
            ),
            (
                "rotation-axis",
                &mondrian_effects::SPHERE_GRID_ROTATION_AXIS_OPTIONS,
            ),
        ];
        let mut expected_options = BTreeSet::new();
        for (group, options) in groups {
            for option in options {
                let key = format!(
                    "parameter-mondrian-effect-sphere-grid-{group}-{}",
                    option.code
                );
                assert_eq!(zh.text(&key), option.zh, "zh-CN {key}");
                assert_eq!(en.text(&key), option.en, "en-US {key}");
                assert!(
                    pseudo.requested.get_message(&key).is_some(),
                    "missing Pseudo option {key}"
                );
                assert!(
                    expected_options.insert(key),
                    "duplicate Sphere Grid option key"
                );
            }
        }
        assert_eq!(expected_options.len(), 34);

        assert_eq!(zh.text("effect-category-simulation"), "粒子与模拟");
        assert_eq!(en.text("effect-category-simulation"), "Simulation");
        assert_eq!(
            builtin_parameter_group_message_id("球阵"),
            Some("parameter-group-sphere-grid")
        );

        for (locale, catalog) in [("zh-CN", ZH_CN_CATALOG), ("en-US", EN_US_CATALOG)] {
            assert!(!catalog.contains('\r'), "{locale} catalog must be LF-only");
            assert!(
                !catalog.starts_with('\u{feff}'),
                "{locale} catalog must not have a BOM"
            );
            assert!(
                !catalog.contains("\\u{"),
                "{locale} catalog must not contain raw escapes"
            );
            let keys = catalog
                .lines()
                .filter_map(|line| line.split_once(" = ").map(|(key, _)| key))
                .collect::<BTreeSet<_>>();
            let actual_options = keys
                .iter()
                .filter(|key| key.starts_with("parameter-mondrian-effect-sphere-grid-"))
                .map(|key| (*key).to_owned())
                .collect::<BTreeSet<_>>();
            assert_eq!(
                actual_options, expected_options,
                "{locale} Sphere Grid option keys differ from the authoritative option tables"
            );
            let sphere_grid_keys = keys
                .iter()
                .filter(|key| {
                    key.starts_with("effect-sphere-grid")
                        || key.starts_with("parameter-group-sphere-grid")
                        || key.starts_with("parameter-mondrian-effect-sphere-grid-")
                        || key.starts_with("parameter-mondrian-effect-builtin-sphere-grid-")
                })
                .count();
            assert_eq!(
                sphere_grid_keys, 48,
                "{locale} Sphere Grid key count (2 identity + 12 labels + 34 options)"
            );
            let trailing: Vec<&str> = catalog.lines().rev().take(8).collect();
            assert!(
                trailing.iter().any(|line| line.starts_with("effect-auto-correct = ")),
                "{locale} Auto Correct block must stay last"
            );
        }
    }

    #[test]
    fn gen14_scribble_mask_controls_use_inspector_labels_and_animated_booleans() {
        use mondrian_core::PropertyValue;
        use mondrian_effects::{instantiate_effect_node, EffectType};

        let effect = instantiate_effect_node(EffectType::Scribble).unwrap();
        let zh = Localizer::new(AppUiLocale::ZhCn).unwrap();
        let en = Localizer::new(AppUiLocale::EnUs).unwrap();
        for (name, default, chinese, english) in [
            ("path_overlap", 0., "路径重叠", "Path Overlap"),
            (
                "path_overlap_variation",
                5.,
                "路径重叠变化",
                "Path Overlap Variation",
            ),
        ] {
            let row = effect.properties.property(&effect.effect_type.property_path(name)).unwrap();
            let schema = &row.descriptor.schema;
            assert!(schema.is_animatable);
            assert_eq!(schema.default_value, PropertyValue::Float(default));
            assert_eq!(row.descriptor.display_name, chinese);
            assert_eq!(zh.parameter_text(&schema.message_id, "missing"), chinese);
            assert_eq!(en.parameter_text(&schema.message_id, "missing"), english);
        }
        for (name, default, chinese, english) in [
            ("all_masks", false, "所有蒙版", "All Masks"),
            (
                "sequential_fill",
                true,
                "顺序填充路径",
                "Fill Paths Sequentially",
            ),
        ] {
            let row = effect.properties.property(&effect.effect_type.property_path(name)).unwrap();
            let schema = &row.descriptor.schema;
            assert!(schema.is_animatable);
            assert_eq!(schema.default_value, PropertyValue::Bool(default));
            assert_eq!(row.descriptor.display_name, chinese);
            assert_eq!(zh.parameter_text(&schema.message_id, "missing"), chinese);
            assert_eq!(en.parameter_text(&schema.message_id, "missing"), english);
        }
    }

    #[test]
    fn gen16_contour_lights_localization_covers_labels_and_all_option_tables_in_both_locales() {
        use std::collections::BTreeSet;

        let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");

        let labels: [(&str, &str, &str); 26] = [
            ("stroke", "轮廓来源", "Contour Source"),
            ("input-layer", "输入图层", "Input Layer"),
            ("invert-input", "反转输入", "Invert Input"),
            (
                "if-layer-size-differs",
                "如果图层大小不同",
                "If Layer Size Differs",
            ),
            ("channel", "通道", "Channel"),
            ("threshold", "阈值", "Threshold"),
            ("preblur", "预模糊", "Pre-Blur"),
            ("tolerance", "容差", "Tolerance"),
            ("render", "渲染", "Render"),
            ("selected-contour", "选定轮廓", "Selected Contour"),
            ("if-shorter-contour", "短轮廓处理", "Short Contours"),
            ("path", "路径相位", "Path Phase"),
            ("segments", "片段", "Segments"),
            ("length", "长度", "Length"),
            ("segment-distribution", "片段分布", "Segment Distribution"),
            ("rotation", "旋转", "Rotation"),
            ("random-phase", "随机相位", "Random Phase"),
            ("random-seed", "随机种子", "Random Seed"),
            ("blend-mode", "混合模式", "Blend Mode"),
            ("color", "颜色", "Color"),
            ("width", "宽度", "Width"),
            ("hardness", "硬度", "Hardness"),
            ("start-opacity", "起始点不透明度", "Start Opacity"),
            ("mid-opacity", "中点不透明度", "Midpoint Opacity"),
            ("mid-position", "中点位置", "Midpoint Position"),
            ("end-opacity", "结束点不透明度", "End Opacity"),
        ];
        let mut expected_labels = BTreeSet::new();
        for (key, zh_value, en_value) in labels {
            let message_id =
                format!("parameter-mondrian-effect-builtin-contour-lights-{key}-label");
            assert_eq!(zh.text(&message_id), zh_value, "zh-CN {message_id}");
            assert_eq!(en.text(&message_id), en_value, "en-US {message_id}");
            assert!(
                pseudo.requested.get_message(&message_id).is_some(),
                "missing Pseudo {message_id}"
            );
            assert!(
                expected_labels.insert(message_id.clone()),
                "duplicate ContourLights label key {message_id}"
            );
            // The Inspector resolves the parameter's schema message, including the label
            // suffix, rather than synthesizing the message id from the parameter id.
            let address = format!(
                "mondrian.effect.builtin.contour_lights.{}.label",
                key.replace('-', "_")
            );
            assert_eq!(
                zh.parameter_text(&address, zh_value),
                zh_value,
                "zh-CN {address}"
            );
            assert_eq!(
                en.parameter_text(&address, "zh fallback"),
                en_value,
                "en-US {address}"
            );
        }
        assert_eq!(expected_labels.len(), 26);

        for (key, zh_value, en_value) in [
            ("effect-contour-lights", "勾画", "Contour Lights"),
            ("parameter-group-contour-lights", "勾画", "Contour Lights"),
        ] {
            assert_eq!(zh.text(key), zh_value, "zh-CN {key}");
            assert_eq!(en.text(key), en_value, "en-US {key}");
            assert!(
                pseudo.requested.get_message(key).is_some(),
                "missing Pseudo {key}"
            );
        }

        let groups: [(&str, &[mondrian_effects::ContourLightsOption]); 7] = [
            ("stroke", &mondrian_effects::CONTOUR_LIGHTS_STROKE_OPTIONS),
            (
                "if-layer-size-differs",
                &mondrian_effects::CONTOUR_LIGHTS_SIZE_OPTIONS,
            ),
            ("channel", &mondrian_effects::CONTOUR_LIGHTS_CHANNEL_OPTIONS),
            ("render", &mondrian_effects::CONTOUR_LIGHTS_RENDER_OPTIONS),
            (
                "if-shorter-contour",
                &mondrian_effects::CONTOUR_LIGHTS_SHORTER_OPTIONS,
            ),
            (
                "segment-distribution",
                &mondrian_effects::CONTOUR_LIGHTS_DISTRIBUTION_OPTIONS,
            ),
            (
                "blend-mode",
                &mondrian_effects::CONTOUR_LIGHTS_BLEND_OPTIONS,
            ),
        ];
        let mut expected_options = BTreeSet::new();
        for (group, options) in groups {
            for option in options {
                let key = format!(
                    "parameter-mondrian-effect-contour-lights-{group}-{}",
                    option.code
                );
                assert_eq!(zh.text(&key), option.zh, "zh-CN {key}");
                assert_eq!(en.text(&key), option.en, "en-US {key}");
                assert!(
                    pseudo.requested.get_message(&key).is_some(),
                    "missing Pseudo option {key}"
                );
                assert!(
                    expected_options.insert(key.clone()),
                    "duplicate ContourLights option key {key}"
                );
                let address = format!(
                    "mondrian.effect.contour_lights.{}.{}",
                    group.replace('-', "_"),
                    option.code
                );
                assert_eq!(
                    zh.parameter_text(&address, ""),
                    option.zh,
                    "zh-CN {address}"
                );
                assert_eq!(
                    en.parameter_text(&address, ""),
                    option.en,
                    "en-US {address}"
                );
            }
        }
        assert_eq!(expected_options.len(), 23);

        // The group heading and the visual-source picker wording exist in both locales; the
        // unbound input_layer default has no extra option message.
        assert_eq!(
            builtin_parameter_group_message_id("勾画"),
            Some("parameter-group-contour-lights")
        );
        assert_eq!(
            zh.parameter_group_text("mondrian.effect.builtin.contour_lights.stroke", "勾画"),
            "勾画"
        );
        assert_eq!(
            en.parameter_group_text("mondrian.effect.builtin.contour_lights.stroke", "勾画"),
            "Contour Lights"
        );
        assert_eq!(
            en.parameter_text(
                "mondrian.effect.builtin.contour_lights.input_layer.label",
                "输入图层",
            ),
            "Input Layer"
        );

        let mut zh_keys = BTreeSet::new();
        for (locale, catalog) in [("zh-CN", ZH_CN_CATALOG), ("en-US", EN_US_CATALOG)] {
            assert!(!catalog.contains('\r'), "{locale} catalog must be LF-only");
            assert!(
                !catalog.starts_with('\u{feff}'),
                "{locale} catalog must not have a BOM"
            );
            assert!(
                !catalog.contains("\\u{"),
                "{locale} catalog must not contain raw escapes"
            );
            let lines: Vec<&str> = catalog
                .lines()
                .filter(|line| {
                    line.starts_with("effect-contour-lights")
                        || line.starts_with("parameter-group-contour-lights")
                        || line.starts_with("parameter-mondrian-effect-contour-lights-")
                        || line.starts_with("parameter-mondrian-effect-builtin-contour-lights-")
                })
                .collect();
            assert_eq!(
                lines.len(),
                51,
                "{locale} ContourLights key count (2 identity + 26 labels + 23 options)"
            );
            let keys = catalog
                .lines()
                .filter_map(|line| {
                    line.split_once(" = ").map(|(key, _)| key).or_else(|| line.strip_suffix(" ="))
                })
                .collect::<BTreeSet<_>>();
            assert!(
                zh_keys.is_empty() || zh_keys == keys,
                "{locale} catalog key sets diverged"
            );
            if locale == "zh-CN" {
                zh_keys = keys;
            }
            let trailing: Vec<&str> = catalog.lines().rev().take(8).collect();
            assert!(
                trailing.iter().any(|line| line.starts_with("effect-auto-correct = ")),
                "{locale} Auto Correct block must stay last"
            );
        }
    }

    #[test]
    fn gen09_circle_ellipse_localization_covers_labels_and_all_edge_options_in_both_locales() {
        use std::collections::BTreeSet;

        use mondrian_effects::EffectNodeExt as _;

        let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");

        // Fresh schema declares eleven controls and the five-mode Edge menu;
        // every declared message resolves in both catalogs and in Pseudo.
        let effect_type = mondrian_effects::EffectType::CircleEllipse;
        let effect = mondrian_effects::instantiate_effect_node(effect_type.clone())
            .expect("Circle & Ellipse definition");
        assert_eq!(effect.properties.iter().count(), 11);
        let mut labels = BTreeSet::new();
        let mut options = BTreeSet::new();
        for (_, property) in effect.properties.iter() {
            let descriptor = &property.descriptor;
            let message = format!(
                "parameter-{}",
                descriptor.schema.message_id.replace(['.', '_'], "-")
            );
            assert!(labels.insert(message.clone()), "duplicate label {message}");
            assert!(
                zh.requested.get_message(&message).is_some()
                    && en.requested.get_message(&message).is_some()
                    && pseudo.requested.get_message(&message).is_some(),
                "missing Circle & Ellipse label {message}"
            );
            for option in &descriptor.schema.enum_options {
                let message = format!("parameter-{}", option.message_id.replace(['.', '_'], "-"));
                assert!(
                    options.insert(message.clone()),
                    "duplicate option {message}"
                );
                assert!(
                    zh.requested.get_message(&message).is_some()
                        && en.requested.get_message(&message).is_some()
                        && pseudo.requested.get_message(&message).is_some(),
                    "missing Circle & Ellipse option {message}"
                );
            }
        }
        assert_eq!(labels.len(), 11);
        assert_eq!(options.len(), 31, "26 blend-mode + 5 Edge options");

        // The fresh edge_mode menu keeps the host order and stable keys.
        let edge_mode = effect
            .properties
            .property(&effect_type.property_path("edge_mode"))
            .expect("edge_mode property");
        assert_eq!(
            edge_mode
                .descriptor
                .schema
                .enum_options
                .iter()
                .map(|option| (option.key.as_str(), option.message_id.as_str()))
                .collect::<Vec<_>>(),
            [
                ("none", "mondrian.effect.circle_ellipse.edge_mode.none"),
                (
                    "edge_radius",
                    "mondrian.effect.circle_ellipse.edge_mode.edge_radius",
                ),
                (
                    "thickness",
                    "mondrian.effect.circle_ellipse.edge_mode.thickness",
                ),
                (
                    "thickness_radius",
                    "mondrian.effect.circle_ellipse.edge_mode.thickness_radius",
                ),
                (
                    "thickness_feather_radius",
                    "mondrian.effect.circle_ellipse.edge_mode.thickness_feather_radius",
                ),
            ]
        );
        for (address, zh_value, en_value) in [
            (
                "mondrian.effect.builtin.circle_ellipse.invert.label",
                "反转",
                "Invert",
            ),
            (
                "mondrian.effect.builtin.circle_ellipse.radius_y.label",
                "半径 Y",
                "Radius Y",
            ),
            (
                "mondrian.effect.builtin.circle_ellipse.edge_mode.label",
                "边缘",
                "Edge",
            ),
            (
                "mondrian.effect.circle_ellipse.edge_mode.none",
                "无",
                "None",
            ),
            (
                "mondrian.effect.circle_ellipse.edge_mode.edge_radius",
                "边缘半径",
                "Edge Radius",
            ),
            (
                "mondrian.effect.circle_ellipse.edge_mode.thickness",
                "厚度",
                "Thickness",
            ),
            (
                "mondrian.effect.circle_ellipse.edge_mode.thickness_radius",
                "厚度 × 半径",
                "Thickness * Radius",
            ),
            (
                "mondrian.effect.circle_ellipse.edge_mode.thickness_feather_radius",
                "厚度与羽化 × 半径",
                "Thickness & Feather * Radius",
            ),
        ] {
            assert_eq!(
                zh.parameter_text(address, "missing"),
                zh_value,
                "zh {address}"
            );
            assert_eq!(
                en.parameter_text(address, "missing"),
                en_value,
                "en {address}"
            );
            let message = format!("parameter-{}", address.replace(['.', '_'], "-"));
            assert!(
                pseudo.requested.get_message(&message).is_some(),
                "Pseudo {message}"
            );
        }

        let fresh = mondrian_effects::EffectNode::with_defaults(effect_type.clone());
        assert!(fresh.properties.property(&effect_type.property_path("edge")).is_none());
        assert!(fresh.properties.property(&effect_type.property_path("edge_mode")).is_some());
        assert!(fresh.properties.property(&effect_type.property_path("radius_y")).is_some());

        // Effect identity, group mapping and the complete key block.
        assert_eq!(zh.text("effect-circle-ellipse"), "圆形与椭圆");
        assert_eq!(en.text("effect-circle-ellipse"), "Circle and Ellipse");
        assert_eq!(
            builtin_parameter_group_message_id("圆形与椭圆"),
            Some("parameter-group-circle-ellipse")
        );
        assert_eq!(zh.text("parameter-group-circle-ellipse"), "圆形与椭圆");
        assert_eq!(
            en.text("parameter-group-circle-ellipse"),
            "Circle and Ellipse"
        );
        assert_eq!(
            zh.parameter_group_text(
                "mondrian.effect.builtin.circle_ellipse.radius_y",
                "圆形与椭圆",
            ),
            "圆形与椭圆"
        );
        assert_eq!(
            en.parameter_group_text(
                "mondrian.effect.builtin.circle_ellipse.radius_y",
                "圆形与椭圆",
            ),
            "Circle and Ellipse"
        );
        let mut zh_keys = BTreeSet::new();
        for (locale, catalog) in [("zh-CN", ZH_CN_CATALOG), ("en-US", EN_US_CATALOG)] {
            assert!(!catalog.contains('\r'), "{locale} catalog must be LF-only");
            let lines: Vec<&str> = catalog
                .lines()
                .filter(|line| {
                    line.starts_with("effect-circle-ellipse")
                        || line.starts_with("parameter-group-circle-ellipse")
                        || line.starts_with("parameter-mondrian-effect-circle-ellipse-")
                        || line.starts_with("parameter-mondrian-effect-builtin-circle-ellipse-")
                })
                .collect();
            assert_eq!(
                lines.len(),
                44,
                "{locale} Circle & Ellipse key count (2 identity + 11 labels + 31 options)"
            );
            let keys = catalog
                .lines()
                .filter_map(|line| {
                    line.split_once(" = ").map(|(key, _)| key).or_else(|| line.strip_suffix(" ="))
                })
                .collect::<BTreeSet<_>>();
            assert!(
                zh_keys.is_empty() || zh_keys == keys,
                "{locale} catalog key sets diverged"
            );
            if locale == "zh-CN" {
                zh_keys = keys;
            }
        }
    }

    #[test]
    fn sty17_prism_blur_localization_covers_all_six_controls_and_group() {
        use std::collections::BTreeSet;

        use mondrian_effects::EffectNodeExt as _;

        let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");

        // A single Vec2 position owns the two center coordinates.
        let effect_type = mondrian_effects::EffectType::ChromaticAberration;
        let effect = mondrian_effects::instantiate_effect_node(effect_type.clone())
            .expect("Chromatic Aberration definition");
        assert_eq!(effect.properties.iter().count(), 6);
        let mut labels = BTreeSet::new();
        for (_, property) in effect.properties.iter() {
            let descriptor = &property.descriptor;
            let message = format!(
                "parameter-{}",
                descriptor.schema.message_id.replace(['.', '_'], "-")
            );
            assert!(labels.insert(message.clone()), "duplicate label {message}");
            assert!(
                zh.requested.get_message(&message).is_some()
                    && en.requested.get_message(&message).is_some()
                    && pseudo.requested.get_message(&message).is_some(),
                "missing Chromatic Aberration label {message}"
            );
        }
        assert_eq!(labels.len(), 6);
        for name in [
            "amount",
            "x_position",
            "y_position",
            "xy_position",
            "center_x_pos",
            "center_y_pos",
        ] {
            assert!(
                effect.properties.property(&effect_type.property_path(name)).is_none(),
                "unexpected property {name}"
            );
        }
        assert_eq!(
            mondrian_effects::EffectNode::with_defaults(EffectType::ChromaticAberration)
                .properties
                .iter()
                .count(),
            6
        );
        for (address, zh_value, en_value) in [
            (
                "mondrian.effect.builtin.chromatic_aberration.position.label",
                "位置",
                "X/Y Position",
            ),
            (
                "mondrian.effect.builtin.chromatic_aberration.blur_strength.label",
                "模糊强度",
                "Blur Strength",
            ),
            (
                "mondrian.effect.builtin.chromatic_aberration.aberration_distance.label",
                "像差距离",
                "Aberration Distance",
            ),
            (
                "mondrian.effect.builtin.chromatic_aberration.aberration_strength.label",
                "像差强度",
                "Aberration Strength",
            ),
            (
                "mondrian.effect.builtin.chromatic_aberration.vignette_size.label",
                "暗角大小",
                "Vignette Size",
            ),
            (
                "mondrian.effect.builtin.chromatic_aberration.vignette_sharpness.label",
                "暗角锐度",
                "Vignette Sharpness",
            ),
        ] {
            assert_eq!(
                zh.parameter_text(address, "missing"),
                zh_value,
                "zh {address}"
            );
            assert_eq!(
                en.parameter_text(address, "missing"),
                en_value,
                "en {address}"
            );
            let message = format!("parameter-{}", address.replace(['.', '_'], "-"));
            assert!(
                pseudo.requested.get_message(&message).is_some(),
                "Pseudo {message}"
            );
        }
        // Preserve the Chinese fallback for the center handle.
        assert_eq!(
            effect
                .properties
                .property(&effect_type.property_path("position"))
                .expect("position row")
                .descriptor
                .display_name,
            "位置"
        );

        assert_eq!(
            builtin_parameter_group_message_id("棱镜模糊"),
            Some("parameter-group-prism-blur")
        );

        assert_eq!(zh.text("parameter-group-prism-blur"), "棱镜模糊");
        assert_eq!(en.text("parameter-group-prism-blur"), "Prism Blur");

        assert_eq!(
            zh.parameter_group_text(
                "mondrian.effect.builtin.chromatic_aberration.position",
                "棱镜模糊",
            ),
            "棱镜模糊"
        );
        assert_eq!(
            en.parameter_group_text(
                "mondrian.effect.builtin.chromatic_aberration.position",
                "棱镜模糊",
            ),
            "Prism Blur"
        );

        let new_keys = [
            "effect-chromatic-aberration",
            "parameter-group-prism-blur",
            "parameter-mondrian-effect-builtin-chromatic-aberration-position-label",
            "parameter-mondrian-effect-builtin-chromatic-aberration-blur-strength-label",
            "parameter-mondrian-effect-builtin-chromatic-aberration-aberration-distance-label",
            "parameter-mondrian-effect-builtin-chromatic-aberration-aberration-strength-label",
            "parameter-mondrian-effect-builtin-chromatic-aberration-vignette-size-label",
            "parameter-mondrian-effect-builtin-chromatic-aberration-vignette-sharpness-label",
        ];
        let mut zh_keys = BTreeSet::new();
        for (locale, catalog) in [("zh-CN", ZH_CN_CATALOG), ("en-US", EN_US_CATALOG)] {
            assert!(!catalog.contains('\r'), "{locale} catalog must be LF-only");
            let keys = catalog
                .lines()
                .filter_map(|line| {
                    line.split_once(" = ").map(|(key, _)| key).or_else(|| line.strip_suffix(" ="))
                })
                .collect::<BTreeSet<_>>();
            for key in new_keys {
                assert!(keys.contains(key), "{locale} is missing {key}");
            }

            let trailing: Vec<&str> = catalog.lines().rev().take(8).collect();
            assert!(
                trailing.iter().any(|line| line.starts_with("effect-auto-correct = ")),
                "{locale} Auto Correct block must stay last"
            );
            assert!(
                zh_keys.is_empty() || zh_keys == keys,
                "{locale} catalog key sets diverged"
            );
            if locale == "zh-CN" {
                zh_keys = keys;
            }
        }
    }

    #[test]
    fn cmt13_color_matrix_localization_covers_table_copy_and_cell_semantics() {
        let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");
        let static_keys = [
            ("inspector-channel-matrix-title", "矩阵表（%）", "Matrix (%)"),
            (
                "inspector-channel-matrix-help",
                "以百分比编辑正向 3×3 矩阵和偏移。勾选「反向矩阵」时按逆仿射执行，本表仍显示正向系数。",
                "Edit the forward 3×3 matrix and offset in percent. Invert Matrix applies the inverse; this table still shows the forward coefficients.",
            ),
            ("inspector-channel-matrix-column-red", "红", "Red"),
            ("inspector-channel-matrix-column-green", "绿", "Green"),
            ("inspector-channel-matrix-column-blue", "蓝", "Blue"),
            ("inspector-channel-matrix-column-offset", "偏移", "Offset"),
            ("inspector-channel-matrix-row-red", "红输出", "Red output"),
            ("inspector-channel-matrix-row-green", "绿输出", "Green output"),
            ("inspector-channel-matrix-row-blue", "蓝输出", "Blue output"),
            ("inspector-channel-matrix-actions", "矩阵操作", "Matrix actions"),
            (
                "inspector-channel-matrix-reset-identity",
                "重置为恒等矩阵",
                "Reset to Identity",
            ),
            (
                "inspector-channel-matrix-reset-help",
                "将十二个权重恢复为默认恒等值并清除其动画；不改变单色与反向。",
                "Restore the twelve weights to the identity defaults and clear their animation; Monochrome and Invert Matrix are unchanged.",
            ),
        ];
        for (key, zh_value, en_value) in static_keys {
            assert_eq!(zh.text(key), zh_value, "zh-CN {key}");
            assert_eq!(en.text(key), en_value, "en-US {key}");
            assert!(
                pseudo.requested.get_message(key).is_some(),
                "Pseudo is missing {key}"
            );
            assert!(
                !zh.text(key).contains("{ $") && !en.text(key).contains("{ $"),
                "{key} must resolve every Fluent variable"
            );
        }
        for (key, row, column, expected) in [
            (
                "inspector-channel-matrix-cell-name",
                "红输出",
                "红",
                "红输出：红",
            ),
            (
                "inspector-channel-matrix-cell-name",
                "绿输出",
                "绿",
                "绿输出：绿",
            ),
            (
                "inspector-channel-matrix-cell-name",
                "蓝输出",
                "蓝",
                "蓝输出：蓝",
            ),
            (
                "inspector-channel-matrix-cell-name",
                "红输出",
                "偏移",
                "红输出：偏移",
            ),
            (
                "inspector-channel-matrix-cell-name",
                "Red output",
                "Red",
                "Red output: Red",
            ),
            (
                "inspector-channel-matrix-cell-name",
                "Green output",
                "Offset",
                "Green output: Offset",
            ),
            (
                "inspector-channel-matrix-cell-name",
                "Blue output",
                "Blue",
                "Blue output: Blue",
            ),
        ] {
            let localizer = if expected.starts_with("Red")
                || expected.starts_with("Green")
                || expected.starts_with("Blue")
            {
                &en
            } else {
                &zh
            };
            let mut args = FluentArgs::new();
            args.set("row", row);
            args.set("column", column);
            let rendered = localizer.format(key, Some(&args));
            // Fluent isolates interpolated arguments for bidi rendering; the
            // visible accessible name is the localized row/column pair.
            let visible = rendered.replace(['\u{2068}', '\u{2069}'], "");
            assert_eq!(visible, expected);
            assert!(
                !rendered.contains("{ $"),
                "{key} left an unresolved variable"
            );
            assert!(
                localizer.requested.get_message(key).is_some(),
                "missing {key}"
            );
            let mut pseudo_args = FluentArgs::new();
            pseudo_args.set("row", row);
            pseudo_args.set("column", column);
            assert!(
                !pseudo.format(key, Some(&pseudo_args)).contains("{ $"),
                "Pseudo {key} left an unresolved variable"
            );
        }
        for (locale, catalog) in [("zh-CN", ZH_CN_CATALOG), ("en-US", EN_US_CATALOG)] {
            assert!(
                !catalog.contains('\r'),
                "{locale} FTL keeps LF-only endings"
            );
            assert!(!catalog.starts_with('\u{feff}'), "{locale} FTL has no BOM");
            for (key, _, _) in static_keys {
                assert!(
                    catalog.lines().any(|line| line.starts_with(&format!("{key} = "))),
                    "{locale} catalog lost {key}"
                );
            }
            assert!(
                catalog.contains("inspector-channel-matrix-cell-name = "),
                "{locale} catalog lost the parameterized cell name"
            );
        }
    }

    #[test]
    fn cmt08_gamut_limiter_localizes_three_menus_and_their_group() {
        use std::collections::BTreeSet;

        use mondrian_core::automation::PropertyValue;

        let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");

        let effect_type = mondrian_effects::EffectType::GamutCompression;
        let effect = mondrian_effects::instantiate_effect_node(effect_type.clone())
            .expect("Gamut Compression definition");
        assert_eq!(effect.properties.iter().count(), 3);
        assert!(effect.properties.property(&effect_type.property_path("amount")).is_none());
        for (parameter, option_count, default_key) in [
            ("current_gamut", 11usize, "timeline"),
            ("current_gamma", 14, "timeline"),
            ("limiting_gamut", 11, "timeline"),
        ] {
            let row = effect
                .properties
                .property(&effect_type.property_path(parameter))
                .expect("fresh menu row");
            let schema = &row.descriptor.schema;
            assert_eq!(
                schema.parameter_id.as_str(),
                format!("mondrian.effect.builtin.gamut_compression.{parameter}")
            );
            assert_eq!(
                schema.default_value,
                PropertyValue::Enum(default_key.to_owned())
            );
            assert!(
                !schema.is_animatable,
                "{parameter} must be a non-animatable menu"
            );
            assert_eq!(
                schema.enum_options.len(),
                option_count,
                "{parameter} option count"
            );
            for option in &schema.enum_options {
                let message = format!("parameter-{}", option.message_id.replace(['.', '_'], "-"));
                assert!(
                    zh.requested.get_message(&message).is_some()
                        && en.requested.get_message(&message).is_some()
                        && pseudo.requested.get_message(&message).is_some(),
                    "missing Gamut Limiter option copy {message}"
                );
            }
        }

        // Fresh labels use the existing builtin address allowlist and both
        // catalogs resolve each of the three new label keys.
        for (parameter, zh_label, en_label) in [
            ("current_gamut", "当前色域", "Current Gamut"),
            ("current_gamma", "当前伽马", "Current Gamma"),
            ("limiting_gamut", "限制色域到", "Limit Gamut to"),
        ] {
            let address = format!("mondrian.effect.builtin.gamut_compression.{parameter}.label");
            assert_eq!(
                zh.parameter_text(&address, "missing"),
                zh_label,
                "{parameter} zh"
            );
            assert_eq!(
                en.parameter_text(&address, "missing"),
                en_label,
                "{parameter} en"
            );
            let message = format!("parameter-{}", address.replace(['.', '_'], "-"));
            assert!(
                pseudo.requested.get_message(&message).is_some(),
                "Pseudo {message}"
            );
        }

        // Every one of the 36 option keys resolves through the builtin
        // `builtin.gamut_compression.` allowlist, not through its raw key.
        let gamut_options = [
            ("timeline", "时间线工作色域", "Timeline working gamut"),
            ("rec709", "Rec.709", "Rec.709"),
            ("srgb", "sRGB", "sRGB"),
            ("p3d65", "P3 D65", "P3 D65"),
            ("p3dci", "P3 DCI", "P3 DCI"),
            ("rec2020", "Rec.2020", "Rec.2020"),
            ("aces_ap1", "ACES AP1", "ACES AP1"),
            ("aces_ap0", "ACES AP0", "ACES AP0"),
            (
                "davinci_wide_gamut",
                "DaVinci Wide Gamut",
                "DaVinci Wide Gamut",
            ),
            ("arri_wide_gamut3", "ARRI Wide Gamut 3", "ARRI Wide Gamut 3"),
            ("arri_wide_gamut4", "ARRI Wide Gamut 4", "ARRI Wide Gamut 4"),
        ];
        let gamma_options = [
            ("timeline", "时间线（线性）", "Timeline (linear)"),
            ("linear", "线性", "Linear"),
            ("srgb", "sRGB", "sRGB"),
            ("rec709", "Rec.709", "Rec.709"),
            ("gamma_2_2", "Gamma 2.2", "Gamma 2.2"),
            ("gamma_2_4", "Gamma 2.4", "Gamma 2.4"),
            ("gamma_2_6", "Gamma 2.6", "Gamma 2.6"),
            ("gamma_2_5", "Gamma 2.5", "Gamma 2.5"),
            ("acescct", "ACEScct", "ACEScct"),
            (
                "davinci_intermediate",
                "DaVinci Intermediate",
                "DaVinci Intermediate",
            ),
            ("st2084", "ST2084", "ST2084"),
            ("rec2100_hlg", "Rec.2100 HLG", "Rec.2100 HLG"),
            ("arri_logc3", "ARRI LogC3", "ARRI LogC3"),
            ("arri_logc4", "ARRI LogC4", "ARRI LogC4"),
        ];
        let mut option_keys = BTreeSet::new();
        for parameter in ["current_gamut", "limiting_gamut"] {
            for (key, zh_label, en_label) in gamut_options {
                let address = format!("builtin.gamut_compression.{parameter}.{key}");
                assert_eq!(
                    zh.parameter_text(&address, "missing"),
                    zh_label,
                    "{address} zh"
                );
                assert_eq!(
                    en.parameter_text(&address, "missing"),
                    en_label,
                    "{address} en"
                );
                option_keys.insert(format!("parameter-{}", address.replace(['.', '_'], "-")));
            }
        }
        for (key, zh_label, en_label) in gamma_options {
            let address = format!("builtin.gamut_compression.current_gamma.{key}");
            assert_eq!(
                zh.parameter_text(&address, "missing"),
                zh_label,
                "{address} zh"
            );
            assert_eq!(
                en.parameter_text(&address, "missing"),
                en_label,
                "{address} en"
            );
            option_keys.insert(format!("parameter-{}", address.replace(['.', '_'], "-")));
        }
        assert_eq!(option_keys.len(), 36, "11 + 14 + 11 option copy addresses");

        assert_eq!(
            builtin_parameter_group_message_id("色域限制器"),
            Some("parameter-group-gamut-limiter")
        );
        assert_eq!(zh.text("parameter-group-gamut-limiter"), "色域限制器");
        assert_eq!(en.text("parameter-group-gamut-limiter"), "Gamut Limiter");
        assert_eq!(
            zh.parameter_group_text(
                "mondrian.effect.builtin.gamut_compression.current_gamut",
                "色域限制器",
            ),
            "色域限制器"
        );
        assert_eq!(
            en.parameter_group_text(
                "mondrian.effect.builtin.gamut_compression.current_gamut",
                "色域限制器",
            ),
            "Gamut Limiter"
        );
        let mut new_keys = BTreeSet::new();
        new_keys.insert("parameter-group-gamut-limiter".to_owned());
        for parameter in ["current_gamut", "current_gamma", "limiting_gamut"] {
            new_keys.insert(format!(
                "parameter-mondrian-effect-builtin-gamut-compression-{}-label",
                parameter.replace('_', "-")
            ));
        }
        new_keys.extend(option_keys.iter().cloned());
        assert_eq!(new_keys.len(), 40, "3 labels + 36 options + 1 group");
        for (locale, catalog) in [("zh-CN", ZH_CN_CATALOG), ("en-US", EN_US_CATALOG)] {
            assert!(!catalog.contains('\r'), "{locale} catalog must be LF-only");
            let keys = catalog
                .lines()
                .filter_map(|line| {
                    line.split_once(" = ").map(|(key, _)| key).or_else(|| line.strip_suffix(" ="))
                })
                .collect::<BTreeSet<_>>();
            for key in &new_keys {
                assert!(keys.contains(key.as_str()), "{locale} is missing {key}");
            }
            assert!(keys.contains("effect-gamut-compression"));
            assert!(!keys.contains("parameter-group-gamut-compression"));
            assert!(
                !keys.contains("parameter-mondrian-effect-builtin-gamut-compression-amount-label")
            );
        }
    }

    #[test]
    fn flm01_film_grain_localization_covers_every_active_control_and_option() {
        use std::collections::BTreeSet;

        use mondrian_core::automation::PropertyValue;

        let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");

        let effect_type = mondrian_effects::EffectType::Grain;
        let effect = mondrian_effects::instantiate_effect_node(effect_type.clone())
            .expect("Grain definition");
        assert_eq!(
            effect.properties.iter().count(),
            51,
            "31 lattice, 11 matte, 7 preset and preview and 2 source controls"
        );

        assert_eq!(
            builtin_parameter_group_message_id("颗粒"),
            Some("parameter-group-grain")
        );
        assert_eq!(zh.text("parameter-group-grain"), "颗粒");
        assert_eq!(en.text("parameter-group-grain"), "Grain");

        let labels = [
            ("intensity", "强度", "Intensity"),
            ("grain_size", "颗粒大小", "Grain size"),
            ("softness", "柔和度", "Softness"),
            ("aspect_ratio", "长宽比", "Aspect Ratio"),
            ("red_strength", "红色强度", "Red Intensity"),
            ("green_strength", "绿色强度", "Green Intensity"),
            ("blue_strength", "蓝色强度", "Blue Intensity"),
            ("red_size", "红色大小", "Red Size"),
            ("green_size", "绿色大小", "Green Size"),
            ("blue_size", "蓝色大小", "Blue Size"),
            ("monochrome", "单色", "Monochromatic"),
            ("saturation", "饱和度", "Saturation"),
            ("tint_amount", "色调量", "Tint Amount"),
            ("tint_color", "色调颜色", "Tint Color"),
            ("blend_mode", "混合模式", "Blending Mode"),
            ("shadows", "阴影", "Shadows"),
            ("midtones", "中间调", "Midtones"),
            ("highlights", "高光", "Highlights"),
            ("midpoint", "中点", "Midpoint"),
            ("red_shadows", "红色阴影", "Red Shadows"),
            ("red_midtones", "红色中间调", "Red Midtones"),
            ("red_highlights", "红色高光", "Red Highlights"),
            ("green_shadows", "绿色阴影", "Green Shadows"),
            ("green_midtones", "绿色中间调", "Green Midtones"),
            ("green_highlights", "绿色高光", "Green Highlights"),
            ("blue_shadows", "蓝色阴影", "Blue Shadows"),
            ("blue_midtones", "蓝色中间调", "Blue Midtones"),
            ("blue_highlights", "蓝色高光", "Blue Highlights"),
            ("animation_speed", "动画速度", "Animation Speed"),
            ("animation_smoothly", "帧间平滑度", "Frame interpolation"),
            ("random_seed", "随机种子", "Random seed"),
            ("blend_amount", "数量", "Amount"),
            (
                "matte_combination",
                "结合匹配和蒙版使用",
                "Combine Match and Mask Using",
            ),
            ("matte_blur", "模糊遮罩", "Blur Matte"),
            ("match_mode", "匹配颜色使用", "Match Color Using"),
            ("match_color", "匹配颜色", "Matching Color"),
            ("match_tolerance", "匹配容差", "Matching Tolerance"),
            ("match_softness", "匹配柔和度", "Matching Softness"),
            ("match_invert", "反转匹配", "Invert Match"),
            ("matte_source", "蒙版图层", "Mask Layer"),
            ("matte_channel", "蒙版模式", "Masking Mode"),
            ("matte_size", "如果蒙版大小不同", "If Mask Size Differs"),
            ("source_match", "匹配原片颗粒", "Match Source Grain"),
            ("sample_frame", "原片采样帧", "Source Sample Frame"),
        ];
        assert_eq!(labels.len(), 44);
        let mut label_keys = BTreeSet::new();
        for (parameter, zh_label, en_label) in labels {
            assert!(
                mondrian_effects::FILM_GRAIN_V2_PARAMETER_IDS.contains(&parameter)
                    || mondrian_effects::FILM_GRAIN_STAGE_C_PARAMETER_IDS.contains(&parameter)
                    || matches!(parameter, "source_match" | "sample_frame"),
                "{parameter} is a declared grain id"
            );
            let address = format!("mondrian.effect.builtin.grain.{parameter}.label");
            assert_eq!(
                zh.parameter_text(&address, "missing"),
                zh_label,
                "{address} zh"
            );
            assert_eq!(
                en.parameter_text(&address, "missing"),
                en_label,
                "{address} en"
            );
            let message = format!("parameter-{}", address.replace(['.', '_'], "-"));
            assert!(
                pseudo.requested.get_message(&message).is_some(),
                "missing Pseudo {message}"
            );
            label_keys.insert(message);
            let row = effect
                .properties
                .property(&effect_type.property_path(parameter))
                .expect("fresh Stage-A/B row");
            assert_eq!(
                row.descriptor.ui_metadata.group_name.as_deref(),
                Some("颗粒"),
                "{parameter} reuses the existing 颗粒 group"
            );
            assert_eq!(
                row.descriptor.schema.message_id, address,
                "{parameter} schema message id"
            );
            assert_eq!(
                row.descriptor.display_name, zh_label,
                "{parameter} display name"
            );
        }
        // Stage D: seven labels. `preset` stays under the existing 颗粒 group;
        // the six viewer-only rows use the new 颗粒预览区域 group.
        let stage_d_labels = [
            ("preset", "预设", "Preset", "颗粒"),
            ("view", "查看模式", "Viewing Mode", "颗粒预览区域"),
            (
                "preview_center",
                "预览中心",
                "Preview center",
                "颗粒预览区域",
            ),
            ("preview_width", "宽度", "Width", "颗粒预览区域"),
            ("preview_height", "高度", "Height", "颗粒预览区域"),
            ("preview_border", "显示方框", "Show Box", "颗粒预览区域"),
            (
                "preview_border_color",
                "方框颜色",
                "Box Color",
                "颗粒预览区域",
            ),
        ];
        assert_eq!(stage_d_labels.len(), 7);
        for (parameter, zh_label, en_label, group) in stage_d_labels {
            assert!(
                mondrian_effects::FILM_GRAIN_STAGE_D_PARAMETER_IDS.contains(&parameter),
                "{parameter} is a declared Stage D id"
            );
            let address = format!("mondrian.effect.builtin.grain.{parameter}.label");
            assert_eq!(
                zh.parameter_text(&address, "missing"),
                zh_label,
                "{address} zh"
            );
            assert_eq!(
                en.parameter_text(&address, "missing"),
                en_label,
                "{address} en"
            );
            let message = format!("parameter-{}", address.replace(['.', '_'], "-"));
            assert!(
                pseudo.requested.get_message(&message).is_some(),
                "missing Pseudo {message}"
            );
            label_keys.insert(message);
            let row = effect
                .properties
                .property(&effect_type.property_path(parameter))
                .unwrap_or_else(|| panic!("fresh Stage D row {parameter}"));
            assert_eq!(
                row.descriptor.ui_metadata.group_name.as_deref(),
                Some(group),
                "{parameter} Stage D group"
            );
            assert_eq!(
                row.descriptor.schema.message_id, address,
                "{parameter} schema message id"
            );
            assert_eq!(
                row.descriptor.display_name, zh_label,
                "{parameter} display name"
            );
        }
        assert_eq!(
            label_keys.len(),
            51,
            "42 Stage-A/B/C + 7 Stage D + 2 source label ids"
        );
        assert_eq!(
            builtin_parameter_group_message_id("颗粒预览区域"),
            Some("parameter-group-grain-preview")
        );
        assert_eq!(zh.text("parameter-group-grain-preview"), "颗粒预览区域");
        assert_eq!(en.text("parameter-group-grain-preview"), "Preview Region");

        // Resolve all five blend modes by the authored option identity.
        let blend_options = [
            ("film", "胶片", "Film"),
            ("multiply", "正片叠底", "Multiply"),
            ("add", "相加", "Add"),
            ("screen", "滤色", "Screen"),
            ("overlay", "叠加", "Overlay"),
        ];
        let mut option_keys = BTreeSet::new();
        for (key, zh_label, en_label) in blend_options {
            let address = format!("builtin.grain.blend_mode.{key}");
            assert_eq!(
                zh.parameter_text(&address, "missing"),
                zh_label,
                "{address} zh"
            );
            assert_eq!(
                en.parameter_text(&address, "missing"),
                en_label,
                "{address} en"
            );
            let message = format!("parameter-{}", address.replace(['.', '_'], "-"));
            assert!(
                pseudo.requested.get_message(&message).is_some(),
                "missing Pseudo {message}"
            );
            option_keys.insert(message);
        }
        assert_eq!(option_keys.len(), 5, "five blend option ids");

        let blend_row = effect
            .properties
            .property(&effect_type.property_path("blend_mode"))
            .expect("fresh blend_mode row");
        let blend_schema = &blend_row.descriptor.schema;
        assert_eq!(
            blend_schema.default_value,
            PropertyValue::Enum("film".to_owned())
        );
        assert!(!blend_schema.is_animatable, "blend_mode is a menu");
        assert_eq!(
            blend_schema
                .enum_options
                .iter()
                .map(|option| option.key.as_str())
                .collect::<Vec<_>>(),
            ["film", "multiply", "add", "screen", "overlay"],
            "documented AE mode order"
        );
        for option in &blend_schema.enum_options {
            assert_eq!(
                option.message_id,
                format!("builtin.grain.blend_mode.{}", option.key),
                "blend option message id"
            );
        }

        // Stage C: sixteen new option messages across the four protection
        // menus. `builtin.grain.` is already on the parameter allowlist, and
        // FTL keys normalize the repeated underscores in inverted_* keys.
        let stage_c_options = [
            ("matte_combination", "multiply", "正片叠底", "Multiply"),
            ("matte_combination", "screen", "滤色", "Screen"),
            ("match_mode", "off", "关闭", "Off"),
            ("match_mode", "rgb", "RGB", "RGB"),
            ("match_mode", "hue", "色相", "Hue"),
            ("match_mode", "chroma", "色度", "Chroma"),
            ("match_mode", "luminance", "亮度", "Luminance"),
            ("match_mode", "red", "红色通道", "Red Channel"),
            ("match_mode", "green", "绿色通道", "Green Channel"),
            ("match_mode", "blue", "蓝色通道", "Blue Channel"),
            ("matte_channel", "intensity", "强度", "Intensity"),
            ("matte_channel", "alpha", "Alpha", "Alpha"),
            (
                "matte_channel",
                "inverted_intensity",
                "反转强度",
                "Inverted Intensity",
            ),
            (
                "matte_channel",
                "inverted_alpha",
                "反转 Alpha",
                "Inverted Alpha",
            ),
            ("matte_size", "center", "居中", "Center"),
            ("matte_size", "stretch", "拉伸以适合", "Stretch to Fit"),
        ];
        for (parameter, key, zh_label, en_label) in stage_c_options {
            let address = format!("builtin.grain.{parameter}.{key}");
            assert_eq!(
                zh.parameter_text(&address, "missing"),
                zh_label,
                "{address} zh"
            );
            assert_eq!(
                en.parameter_text(&address, "missing"),
                en_label,
                "{address} en"
            );
            let message = format!("parameter-{}", address.replace(['.', '_'], "-"));
            assert!(
                pseudo.requested.get_message(&message).is_some(),
                "missing Pseudo {message}"
            );
            option_keys.insert(message);
        }
        assert_eq!(
            option_keys.len(),
            21,
            "five blend options + sixteen Stage C option ids"
        );

        // Stage D: fourteen clean-room preset option captions and two viewing
        // mode option captions. The stock labels exactly match the .grain
        // header titles in both catalogs; only `none` is localized.
        let stage_d_preset_options = [
            ("none", "无", "None"),
            (
                "eastman_exr_50d_5245",
                "Eastman EXR 50D (5245)",
                "Eastman EXR 50D (5245)",
            ),
            (
                "eastman_color_neg_ii_100t_5247",
                "Eastman Color Neg II 100T (5247)",
                "Eastman Color Neg II 100T (5247)",
            ),
            (
                "eastman_exr_100t_5248",
                "Eastman EXR 100T (5248)",
                "Eastman EXR 100T (5248)",
            ),
            (
                "eastman_color_neg_100t_5254",
                "Eastman Color Neg 100T (5254)",
                "Eastman Color Neg 100T (5254)",
            ),
            (
                "kodak_vision_200t_5274",
                "Kodak Vision 200T (5274)",
                "Kodak Vision 200T (5274)",
            ),
            (
                "kodak_vision_250d_5246",
                "Kodak Vision 250D (5246)",
                "Kodak Vision 250D (5246)",
            ),
            (
                "kodak_vision_320t_5277",
                "Kodak Vision 320T (5277)",
                "Kodak Vision 320T (5277)",
            ),
            (
                "eastman_color_high_speed_neg_400t_5294",
                "Eastman Color High Speed Neg 400T (5294)",
                "Eastman Color High Speed Neg 400T (5294)",
            ),
            (
                "kodak_vision_500t_5279",
                "Kodak Vision 500T (5279)",
                "Kodak Vision 500T (5279)",
            ),
            (
                "kodak_expression_500t_5284",
                "Kodak Expression 500T (5284)",
                "Kodak Expression 500T (5284)",
            ),
            (
                "eastman_exr_500t_5296",
                "Eastman EXR 500T (5296)",
                "Eastman EXR 500T (5296)",
            ),
            (
                "kodak_vision_800t_5289",
                "Kodak Vision 800T (5289)",
                "Kodak Vision 800T (5289)",
            ),
            ("kodak_sfx_200t", "Kodak SFX 200T", "Kodak SFX 200T"),
        ];
        assert_eq!(stage_d_preset_options.len(), 14);
        for (key, zh_label, en_label) in stage_d_preset_options {
            let address = format!("builtin.grain.preset.{key}");
            assert_eq!(
                zh.parameter_text(&address, "missing"),
                zh_label,
                "{address} zh"
            );
            assert_eq!(
                en.parameter_text(&address, "missing"),
                en_label,
                "{address} en"
            );
            let message = format!("parameter-{}", address.replace(['.', '_'], "-"));
            assert!(
                pseudo.requested.get_message(&message).is_some(),
                "missing Pseudo {message}"
            );
            option_keys.insert(message);
        }
        for (key, zh_label, en_label) in [
            ("final", "最终输出", "Final Output"),
            ("preview", "预览", "Preview"),
        ] {
            let address = format!("builtin.grain.view.{key}");
            assert_eq!(
                zh.parameter_text(&address, "missing"),
                zh_label,
                "{address} zh"
            );
            assert_eq!(
                en.parameter_text(&address, "missing"),
                en_label,
                "{address} en"
            );
            let message = format!("parameter-{}", address.replace(['.', '_'], "-"));
            assert!(
                pseudo.requested.get_message(&message).is_some(),
                "missing Pseudo {message}"
            );
            option_keys.insert(message);
        }
        assert_eq!(
            option_keys.len(),
            37,
            "five blend + sixteen Stage C + fourteen preset + two view option ids"
        );

        // Both catalogs carry the 89 FLM-01 keys (51 labels +
        // 37 options and the preview region group).
        let mut new_keys = label_keys;
        new_keys.extend(option_keys);
        new_keys.insert("parameter-group-grain-preview".to_owned());
        assert_eq!(
            new_keys.len(),
            89,
            "51 labels + 5 blend + 16 Stage C + 16 Stage D options + 1 preview group"
        );
        for (locale, catalog) in [("zh-CN", ZH_CN_CATALOG), ("en-US", EN_US_CATALOG)] {
            assert!(!catalog.contains('\r'), "{locale} catalog must be LF-only");
            let keys = catalog
                .lines()
                .filter_map(|line| {
                    line.split_once(" = ").map(|(key, _)| key).or_else(|| line.strip_suffix(" ="))
                })
                .collect::<BTreeSet<_>>();
            for key in &new_keys {
                assert!(keys.contains(key.as_str()), "{locale} is missing {key}");
            }
            for required in ["parameter-group-grain", "effect-grain"] {
                assert!(keys.contains(required), "{locale} lost {required}");
            }
            for retired in [
                "parameter-mondrian-effect-builtin-grain-amount-label",
                "parameter-mondrian-effect-builtin-grain-size-label",
            ] {
                assert!(!keys.contains(retired), "{locale} contains {retired}");
            }
        }
    }

    #[test]
    fn flm01_film_grain_stage_c_menu_schema_and_catalog_counts_match() {
        use mondrian_core::automation::PropertyValue;

        let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        let effect = mondrian_effects::instantiate_effect_node(mondrian_effects::EffectType::Grain)
            .expect("Grain definition");
        struct Menu {
            parameter: &'static str,
            default_key: &'static str,
            options: &'static [(&'static str, &'static str, &'static str)],
        }
        let cases = [
            Menu {
                parameter: "matte_combination",
                default_key: "multiply",
                options: &[
                    ("multiply", "正片叠底", "Multiply"),
                    ("screen", "滤色", "Screen"),
                ],
            },
            Menu {
                parameter: "match_mode",
                default_key: "rgb",
                options: &[
                    ("off", "关闭", "Off"),
                    ("rgb", "RGB", "RGB"),
                    ("hue", "色相", "Hue"),
                    ("chroma", "色度", "Chroma"),
                    ("luminance", "亮度", "Luminance"),
                    ("red", "红色通道", "Red Channel"),
                    ("green", "绿色通道", "Green Channel"),
                    ("blue", "蓝色通道", "Blue Channel"),
                ],
            },
            Menu {
                parameter: "matte_channel",
                default_key: "intensity",
                options: &[
                    ("intensity", "强度", "Intensity"),
                    ("alpha", "Alpha", "Alpha"),
                    ("inverted_intensity", "反转强度", "Inverted Intensity"),
                    ("inverted_alpha", "反转 Alpha", "Inverted Alpha"),
                ],
            },
            Menu {
                parameter: "matte_size",
                default_key: "center",
                options: &[
                    ("center", "居中", "Center"),
                    ("stretch", "拉伸以适合", "Stretch to Fit"),
                ],
            },
        ];
        for Menu { parameter, default_key, options } in cases {
            let row = effect
                .properties
                .property(&mondrian_effects::EffectType::Grain.property_path(parameter))
                .unwrap_or_else(|| panic!("Stage C row {parameter}"));
            let schema = &row.descriptor.schema;
            assert_eq!(
                schema.value_type,
                mondrian_core::PropertyValueType::Enum,
                "{parameter}"
            );
            assert_eq!(
                schema.default_value,
                PropertyValue::Enum(default_key.to_owned()),
                "{parameter} default"
            );
            assert!(!schema.is_animatable, "{parameter} is a static menu");
            assert_eq!(
                schema.enum_options.len(),
                options.len(),
                "{parameter} menu length"
            );
            for (option, (key, zh_label, en_label)) in schema.enum_options.iter().zip(options) {
                assert_eq!(option.key, *key, "{parameter} stable key order");
                let address = format!("builtin.grain.{parameter}.{}", option.key);
                assert_eq!(option.message_id, address, "{parameter} option message id");
                assert_eq!(
                    zh.parameter_text(&option.message_id, "missing"),
                    *zh_label,
                    "{address} zh"
                );
                assert_eq!(
                    en.parameter_text(&option.message_id, "missing"),
                    *en_label,
                    "{address} en"
                );
            }
        }
        for (locale, catalog) in [("zh-CN", ZH_CN_CATALOG), ("en-US", EN_US_CATALOG)] {
            let _ = checked_catalog_ids(locale, catalog);
        }
    }

    #[test]
    fn flm01_film_grain_stage_d_menu_schema_and_catalog_counts_match() {
        use mondrian_core::automation::PropertyValue;

        let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
        let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
        let effect_type = mondrian_effects::EffectType::Grain;
        let effect = mondrian_effects::instantiate_effect_node(effect_type.clone())
            .expect("Grain definition");
        let row = |parameter: &str| {
            effect
                .properties
                .property(&effect_type.property_path(parameter))
                .unwrap_or_else(|| panic!("fresh Stage D row {parameter}"))
        };

        let preset_keys = [
            "none",
            "eastman_exr_50d_5245",
            "eastman_color_neg_ii_100t_5247",
            "eastman_exr_100t_5248",
            "eastman_color_neg_100t_5254",
            "kodak_vision_200t_5274",
            "kodak_vision_250d_5246",
            "kodak_vision_320t_5277",
            "eastman_color_high_speed_neg_400t_5294",
            "kodak_vision_500t_5279",
            "kodak_expression_500t_5284",
            "eastman_exr_500t_5296",
            "kodak_vision_800t_5289",
            "kodak_sfx_200t",
        ];
        let preset_zh = [
            "无",
            "Eastman EXR 50D (5245)",
            "Eastman Color Neg II 100T (5247)",
            "Eastman EXR 100T (5248)",
            "Eastman Color Neg 100T (5254)",
            "Kodak Vision 200T (5274)",
            "Kodak Vision 250D (5246)",
            "Kodak Vision 320T (5277)",
            "Eastman Color High Speed Neg 400T (5294)",
            "Kodak Vision 500T (5279)",
            "Kodak Expression 500T (5284)",
            "Eastman EXR 500T (5296)",
            "Kodak Vision 800T (5289)",
            "Kodak SFX 200T",
        ];
        let preset_en = [
            "None",
            "Eastman EXR 50D (5245)",
            "Eastman Color Neg II 100T (5247)",
            "Eastman EXR 100T (5248)",
            "Eastman Color Neg 100T (5254)",
            "Kodak Vision 200T (5274)",
            "Kodak Vision 250D (5246)",
            "Kodak Vision 320T (5277)",
            "Eastman Color High Speed Neg 400T (5294)",
            "Kodak Vision 500T (5279)",
            "Kodak Expression 500T (5284)",
            "Eastman EXR 500T (5296)",
            "Kodak Vision 800T (5289)",
            "Kodak SFX 200T",
        ];
        let preset_row = row("preset");
        let schema = &preset_row.descriptor.schema;
        assert_eq!(schema.value_type, mondrian_core::PropertyValueType::Enum);
        assert_eq!(schema.default_value, PropertyValue::Enum("none".to_owned()));
        assert!(!schema.is_animatable, "preset is a static menu");
        assert_eq!(schema.enum_options.len(), 14, "none + thirteen stocks");
        assert_eq!(
            schema.enum_options.iter().map(|option| option.key.as_str()).collect::<Vec<_>>(),
            preset_keys
        );
        for ((option, zh_label), en_label) in
            schema.enum_options.iter().zip(preset_zh).zip(preset_en)
        {
            let address = format!("builtin.grain.preset.{}", option.key);
            assert_eq!(option.message_id, address);
            assert_eq!(zh.parameter_text(&option.message_id, "missing"), zh_label);
            assert_eq!(en.parameter_text(&option.message_id, "missing"), en_label);
        }

        let view_row = row("view");
        let view = &view_row.descriptor.schema;
        assert_eq!(view.value_type, mondrian_core::PropertyValueType::Enum);
        assert_eq!(view.default_value, PropertyValue::Enum("final".to_owned()));
        assert!(!view.is_animatable);
        assert_eq!(
            view.enum_options.iter().map(|option| option.key.as_str()).collect::<Vec<_>>(),
            ["final", "preview"],
            "no matte or samples view option in this stage"
        );
        for (option, (zh_label, en_label)) in view
            .enum_options
            .iter()
            .zip([("最终输出", "Final Output"), ("预览", "Preview")])
        {
            let address = format!("builtin.grain.view.{}", option.key);
            assert_eq!(option.message_id, address);
            assert_eq!(zh.parameter_text(&option.message_id, "missing"), zh_label);
            assert_eq!(en.parameter_text(&option.message_id, "missing"), en_label);
        }

        let mut catalog_key_sets = Vec::new();
        for (locale, catalog) in [("zh-CN", ZH_CN_CATALOG), ("en-US", EN_US_CATALOG)] {
            let keys = checked_catalog_ids(locale, catalog);
            assert_eq!(
                keys.iter()
                    .filter(|key| key.starts_with("parameter-builtin-grain-preset-"))
                    .count(),
                14,
                "{locale} must carry the 14 preset option captions"
            );
            assert_eq!(
                keys.iter()
                    .filter(|key| key.starts_with("parameter-builtin-grain-view-"))
                    .count(),
                2,
                "{locale} must carry the two viewing mode captions"
            );
            for label in [
                "parameter-mondrian-effect-builtin-grain-preset-label",
                "parameter-mondrian-effect-builtin-grain-view-label",
                "parameter-mondrian-effect-builtin-grain-preview-center-label",
                "parameter-mondrian-effect-builtin-grain-preview-width-label",
                "parameter-mondrian-effect-builtin-grain-preview-height-label",
                "parameter-mondrian-effect-builtin-grain-preview-border-label",
                "parameter-mondrian-effect-builtin-grain-preview-border-color-label",
                "parameter-group-grain-preview",
            ] {
                assert!(keys.contains(label), "{locale} missing {label}");
            }
            catalog_key_sets.push(keys);
        }
        assert_eq!(
            catalog_key_sets[0], catalog_key_sets[1],
            "catalog key sets must match"
        );
    }
}

#[test]
fn col14_shadow_highlight_localization_covers_all_labels_and_group() {
    use std::collections::BTreeSet;

    let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
    let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");

    let effect_type = mondrian_effects::EffectType::HighlightRecovery;
    let effect = mondrian_effects::instantiate_effect_node(effect_type.clone())
        .expect("Highlight Recovery definition");
    assert_eq!(effect.properties.iter().count(), 14);
    let labels = [
        ("auto_amounts", "自动数量", "Auto Amounts"),
        ("shadow_amount", "阴影数量", "Shadow Amount"),
        ("highlight_amount", "高光数量", "Highlight Amount"),
        ("shadow_tonal_width", "阴影色调宽度", "Shadow Tonal Width"),
        ("shadow_radius", "阴影半径", "Shadow Radius"),
        (
            "highlight_tonal_width",
            "高光色调宽度",
            "Highlight Tonal Width",
        ),
        ("highlight_radius", "高光半径", "Highlight Radius"),
        ("color_correction", "颜色校正", "Color Correction"),
        ("midtone_contrast", "中间调对比度", "Midtone Contrast"),
        ("black_clip", "修剪黑色", "Black Clip"),
        ("white_clip", "修剪白色", "White Clip"),
        (
            "blend_with_original",
            "与原始图像混合",
            "Blend with Original",
        ),
        (
            "temporal_smoothing",
            "时域平滑（秒）",
            "Temporal Smoothing (s)",
        ),
        ("scene_detection", "场景切换阈值", "Scene Cut Threshold"),
    ];
    assert_eq!(labels.len(), 14);
    assert_eq!(
        labels.map(|(parameter, _, _)| parameter),
        mondrian_effects::SHADOW_HIGHLIGHT_PARAMETER_IDS
    );
    let mut label_keys = BTreeSet::new();
    for (parameter, zh_label, en_label) in labels {
        let address = format!("mondrian.effect.builtin.highlight_recovery.{parameter}.label");
        assert_eq!(
            zh.parameter_text(&address, "missing"),
            zh_label,
            "{address} zh"
        );
        assert_eq!(
            en.parameter_text(&address, "missing"),
            en_label,
            "{address} en"
        );
        let message = format!("parameter-{}", address.replace(['.', '_'], "-"));
        assert!(
            pseudo.requested.get_message(&message).is_some(),
            "missing Pseudo {message}"
        );
        label_keys.insert(message);
        let row = effect
            .properties
            .property(&effect_type.property_path(parameter))
            .expect("fresh Stage-A row");
        assert_eq!(
            row.descriptor.ui_metadata.group_name.as_deref(),
            Some("阴影/高光"),
            "{parameter} uses the new Shadow/Highlight group"
        );
        assert_eq!(
            row.descriptor.schema.message_id, address,
            "{parameter} schema message id"
        );
        assert_eq!(
            row.descriptor.display_name, zh_label,
            "{parameter} display name"
        );
    }
    assert_eq!(label_keys.len(), 14, "14 new label ids");

    assert_eq!(
        builtin_parameter_group_message_id("阴影/高光"),
        Some("parameter-group-shadow-highlight")
    );
    assert_eq!(zh.text("parameter-group-shadow-highlight"), "阴影/高光");
    assert_eq!(
        en.text("parameter-group-shadow-highlight"),
        "Shadow/Highlight"
    );
    assert_eq!(
        zh.parameter_group_text(
            "mondrian.effect.builtin.highlight_recovery.shadow_amount",
            "阴影/高光",
        ),
        "阴影/高光"
    );
    assert_eq!(
        en.parameter_group_text(
            "mondrian.effect.builtin.highlight_recovery.shadow_amount",
            "阴影/高光",
        ),
        "Shadow/Highlight"
    );
    let mut new_keys = label_keys;
    new_keys.insert("parameter-group-shadow-highlight".to_owned());
    assert_eq!(new_keys.len(), 15, "14 labels + 1 group");
    for (locale, catalog) in [("zh-CN", ZH_CN_CATALOG), ("en-US", EN_US_CATALOG)] {
        assert!(!catalog.contains('\r'), "{locale} catalog must be LF-only");
        let keys = catalog
            .lines()
            .filter_map(|line| {
                line.split_once(" = ").map(|(key, _)| key).or_else(|| line.strip_suffix(" ="))
            })
            .collect::<BTreeSet<_>>();
        for key in &new_keys {
            assert!(keys.contains(key.as_str()), "{locale} is missing {key}");
        }
        for legacy in [
            "parameter-group-highlight-recovery",
            "parameter-mondrian-effect-builtin-highlight-recovery-threshold-label",
            "parameter-mondrian-effect-builtin-highlight-recovery-rolloff-label",
            "parameter-mondrian-effect-builtin-highlight-recovery-strength-label",
        ] {
            assert!(
                !keys.contains(legacy),
                "{locale} retained retired key {legacy}"
            );
        }
        assert!(keys.contains("effect-highlight-recovery"));
    }
}

#[test]
fn col23_color_compressor_localization_covers_title_group_and_six_labels_in_both_locales() {
    use std::collections::BTreeSet;

    let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
    let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");

    let effect_type = mondrian_effects::EffectType::ColorCompressor;
    let effect = mondrian_effects::instantiate_effect_node(effect_type.clone())
        .expect("Color Compressor definition");
    assert_eq!(
        effect.properties.iter().count(),
        6,
        "fresh Color Compressor carries exactly the six workbook controls"
    );
    assert_eq!(effect_type.key(), "builtin.color_compressor");
    assert_eq!(effect_type.display_name(), "色彩压缩");

    // The new effect title localizes directly in both catalogs and in Pseudo.
    assert_eq!(zh.text("effect-color-compressor"), "色彩压缩");
    assert_eq!(en.text("effect-color-compressor"), "Color Compressor");
    assert!(
        pseudo.requested.get_message("effect-color-compressor").is_some(),
        "missing Pseudo effect title"
    );

    // The new 色彩压缩 group maps to its FTL id and localizes in both locales.
    assert_eq!(
        builtin_parameter_group_message_id("色彩压缩"),
        Some("parameter-group-color-compressor")
    );
    assert_eq!(zh.text("parameter-group-color-compressor"), "色彩压缩");
    assert_eq!(
        en.text("parameter-group-color-compressor"),
        "Color Compressor"
    );
    assert!(
        pseudo.requested.get_message("parameter-group-color-compressor").is_some(),
        "missing Pseudo group heading"
    );

    // Six workbook-order labels, each with the definition's message id, copy
    // and group literal; no option ids are added.
    let labels = [
        ("target_red", "目标色红色分量", "Target Red"),
        ("target_green", "目标色绿色分量", "Target Green"),
        ("target_blue", "目标色蓝色分量", "Target Blue"),
        ("hue_compression", "压缩色相", "Compress Hue"),
        (
            "saturation_compression",
            "压缩饱和度",
            "Compress Saturation",
        ),
        ("luminance_compression", "压缩亮度", "Compress Luminance"),
    ];
    assert_eq!(labels.len(), 6);
    assert_eq!(
        labels.map(|(parameter, _, _)| parameter),
        mondrian_effects::COLOR_COMPRESSOR_PARAMETER_IDS
    );
    let mut label_keys = BTreeSet::new();
    for (parameter, zh_label, en_label) in labels {
        let address = format!("mondrian.effect.builtin.color_compressor.{parameter}.label");
        assert_eq!(
            zh.parameter_text(&address, "missing"),
            zh_label,
            "{address} zh"
        );
        assert_eq!(
            en.parameter_text(&address, "missing"),
            en_label,
            "{address} en"
        );
        let message = format!("parameter-{}", address.replace(['.', '_'], "-"));
        assert!(
            pseudo.requested.get_message(&message).is_some(),
            "missing Pseudo {message}"
        );
        label_keys.insert(message);
        let row = effect
            .properties
            .property(&effect_type.property_path(parameter))
            .expect("fresh Color Compressor row");
        assert_eq!(
            row.descriptor.ui_metadata.group_name.as_deref(),
            Some("色彩压缩"),
            "{parameter} uses the new 色彩压缩 group"
        );
        assert_eq!(
            row.descriptor.schema.message_id, address,
            "{parameter} schema message id"
        );
        assert_eq!(
            row.descriptor.display_name, zh_label,
            "{parameter} display name"
        );
        assert!(row.descriptor.schema.is_animatable);
        assert!(row.descriptor.schema.enum_options.is_empty());
    }
    assert_eq!(label_keys.len(), 6, "six new label ids");

    // Parameter group text resolves the new group address for both locales.
    assert_eq!(
        zh.parameter_group_text(
            "mondrian.effect.builtin.color_compressor.target_red",
            "色彩压缩",
        ),
        "色彩压缩"
    );
    assert_eq!(
        en.parameter_group_text(
            "mondrian.effect.builtin.color_compressor.target_red",
            "色彩压缩",
        ),
        "Color Compressor"
    );

    // Both catalogs carry the eight new keys (title + group + six labels) and
    // keep every CMT-08 Gamut Limiter key untouched. Both are LF-only and
    // BOM-free with identical key sets.
    let mut new_keys = label_keys;
    new_keys.insert("effect-color-compressor".to_owned());
    new_keys.insert("parameter-group-color-compressor".to_owned());
    assert_eq!(new_keys.len(), 8, "title + group + six labels");
    let mut catalog_key_sets = Vec::new();
    for (locale, catalog) in [("zh-CN", ZH_CN_CATALOG), ("en-US", EN_US_CATALOG)] {
        assert!(!catalog.contains('\r'), "{locale} catalog must be LF-only");
        assert!(
            !catalog.starts_with('\u{feff}'),
            "{locale} catalog must be BOM-free"
        );
        assert!(
            catalog.ends_with('\n'),
            "{locale} catalog needs its final LF"
        );
        assert!(
            !catalog.ends_with("\n\n"),
            "{locale} catalog has a blank tail"
        );
        let keys = catalog
            .lines()
            .filter_map(|line| {
                line.split_once(" = ").map(|(key, _)| key).or_else(|| line.strip_suffix(" ="))
            })
            .collect::<BTreeSet<_>>();
        for key in &new_keys {
            assert!(keys.contains(key.as_str()), "{locale} is missing {key}");
        }
        for key in [
            "effect-gamut-compression",
            "parameter-group-gamut-limiter",
            "parameter-mondrian-effect-builtin-gamut-compression-current-gamut-label",
        ] {
            assert!(keys.contains(key), "{locale} lost CMT-08 key {key}");
        }
        catalog_key_sets.push(keys);
    }
    assert_eq!(
        catalog_key_sets[0], catalog_key_sets[1],
        "catalog key sets must match"
    );
}

#[test]
fn custom_input_profile_and_generator_aperture_localize_separately() {
    use mondrian_effects::{instantiate_effect_node, EffectType};
    let zh = Localizer::new(AppUiLocale::ZhCn).unwrap();
    let en = Localizer::new(AppUiLocale::EnUs).unwrap();
    for (kind, group, count) in [
        (EffectType::ColorSpaceTransform, "自定义输入特性", 11),
        (EffectType::Plasma, "生成画幅", 4),
    ] {
        let node = instantiate_effect_node(kind).unwrap();
        let mut rows = 0;
        let group_id = builtin_parameter_group_message_id(group).unwrap();
        assert_eq!(zh.text(group_id), group);
        assert_ne!(en.text(group_id), group);
        for (_, property) in node.properties.iter() {
            let descriptor = &property.descriptor;
            if descriptor.ui_metadata.group_name.as_deref() == Some(group) {
                rows += 1;
                let id = &descriptor.schema.message_id;
                assert_eq!(zh.parameter_text(id, "missing"), descriptor.display_name);
                let english = en.parameter_text(id, "missing");
                assert_ne!(english, "missing");
                assert_ne!(english, descriptor.display_name);
            }
            for option in &descriptor.schema.enum_options {
                if option.key == "custom" {
                    assert_eq!(
                        zh.parameter_text(&option.message_id, "missing"),
                        option.display_name
                    );
                    assert_ne!(en.parameter_text(&option.message_id, "missing"), "missing");
                }
            }
        }
        assert_eq!(rows, count);
    }
}

#[test]
fn gen05_plasma_clock_localizes_the_authored_rate_and_its_unit() {
    let kind = mondrian_effects::EffectType::Plasma;
    let node = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
    let row = node.properties.property(&kind.property_path("phase_speed")).unwrap();
    let id = &row.descriptor.schema.message_id;
    assert_eq!(id, "mondrian.effect.builtin.plasma.phase_speed.label");
    for (locale, expected) in [
        (AppUiLocale::ZhCn, "相位速度（周期/秒）"),
        (AppUiLocale::EnUs, "Phase Speed (cycles/s)"),
    ] {
        let localizer = Localizer::new(locale).unwrap();
        assert_eq!(localizer.parameter_text(id, "missing"), expected);
    }
    let pseudo = Localizer::new(AppUiLocale::Pseudo).unwrap();
    assert!(pseudo
        .requested
        .get_message("parameter-mondrian-effect-builtin-plasma-phase-speed-label")
        .is_some());
}

#[test]
fn col01_integrated_color_localization_covers_title_groups_labels_and_look_options_in_both_locales()
{
    use std::collections::BTreeSet;

    let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
    let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");

    let effect_type = mondrian_effects::EffectType::IntegratedColor;
    let effect = mondrian_effects::instantiate_effect_node(effect_type.clone())
        .expect("Integrated Color definition");
    assert_eq!(
        effect.properties.iter().count(),
        63,
        "fresh Integrated Color must expose all six sections"
    );
    assert_eq!(effect_type.key(), "builtin.integrated_color");
    assert_eq!(effect_type.display_name(), "综合调色");
    assert_eq!(effect_type.property_namespace(), "integrated_color");
    assert_eq!(effect_type.category_path(), ["颜色", "调色"]);

    // The new effect title localizes directly in both catalogs and in Pseudo.
    assert_eq!(
        builtin_effect_message_id(&effect_type),
        Some("effect-integrated-color".to_owned())
    );
    assert_eq!(zh.text("effect-integrated-color"), "综合调色");
    assert_eq!(en.text("effect-integrated-color"), "Integrated Color");
    assert!(
        pseudo.requested.get_message("effect-integrated-color").is_some(),
        "missing Pseudo effect title"
    );
    assert!(zh.requested.get_message("effect-integrated-color").is_some());
    assert!(en.requested.get_message("effect-integrated-color").is_some());

    // The six sections include the shared curve editor heading.
    for (literal, message_id, zh_label, en_label) in [
        (
            "基本校正",
            "parameter-group-integrated-basic",
            "基本校正",
            "Basic Correction",
        ),
        (
            "创意",
            "parameter-group-integrated-creative",
            "创意",
            "Creative",
        ),
        ("曲线", "parameter-group-curves", "曲线", "Curves"),
        (
            "HDR 色轮",
            "parameter-group-integrated-wheels",
            "HDR 色轮",
            "HDR Wheels",
        ),
        (
            "HSL 辅助",
            "parameter-group-integrated-hsl",
            "HSL 辅助",
            "HSL Secondary",
        ),
        (
            "晕影",
            "parameter-group-integrated-vignette",
            "晕影",
            "Vignette",
        ),
    ] {
        assert_eq!(
            builtin_parameter_group_message_id(literal),
            Some(message_id)
        );
        assert_eq!(zh.text(message_id), zh_label, "{message_id} zh");
        assert_eq!(en.text(message_id), en_label, "{message_id} en");
        assert!(
            pseudo.requested.get_message(message_id).is_some(),
            "missing Pseudo group heading {message_id}"
        );
    }
    assert_eq!(
        zh.parameter_group_text(
            "mondrian.effect.builtin.integrated_color.temperature.label",
            "基本校正",
        ),
        "基本校正"
    );
    assert_eq!(
        en.parameter_group_text(
            "mondrian.effect.builtin.integrated_color.temperature.label",
            "基本校正",
        ),
        "Basic Correction"
    );
    assert_eq!(
        zh.parameter_group_text(
            "mondrian.effect.builtin.integrated_color.look.label",
            "创意"
        ),
        "创意"
    );
    assert_eq!(
        en.parameter_group_text(
            "mondrian.effect.builtin.integrated_color.look.label",
            "创意"
        ),
        "Creative"
    );
    assert_eq!(
        zh.parameter_group_text(
            "mondrian.effect.builtin.integrated_color.hsl_denoise.label",
            "HSL 辅助",
        ),
        "HSL 辅助"
    );
    assert_eq!(
        en.parameter_group_text(
            "mondrian.effect.builtin.integrated_color.hsl_denoise.label",
            "HSL 辅助",
        ),
        "HSL Secondary"
    );
    assert_eq!(
        zh.parameter_group_text(
            "mondrian.effect.builtin.integrated_color.vignette_amount.label",
            "晕影",
        ),
        "晕影"
    );
    assert_eq!(
        en.parameter_group_text(
            "mondrian.effect.builtin.integrated_color.vignette_amount.label",
            "晕影",
        ),
        "Vignette"
    );

    // Integrated Color labels with the definition's message id, copy,
    // default and animation flag.
    let labels: [(
        &str,
        &str,
        &str,
        mondrian_core::automation::PropertyValue,
        bool,
    ); 63] = [
        (
            "basic_enabled",
            "启用基本校正",
            "Enable Basic Correction",
            mondrian_core::automation::PropertyValue::Bool(true),
            false,
        ),
        (
            "input_lut",
            "输入 LUT",
            "Input LUT",
            mondrian_core::automation::PropertyValue::Resource(
                mondrian_core::automation::ParameterResourceReference::Unbound,
            ),
            false,
        ),
        (
            "input_lut_space",
            "输入 LUT 处理空间",
            "Input LUT Processing Space",
            mondrian_core::automation::PropertyValue::Enum("scene_linear".into()),
            false,
        ),
        (
            "high_dynamic_range",
            "高动态范围",
            "High Dynamic Range",
            mondrian_core::automation::PropertyValue::Bool(false),
            false,
        ),
        (
            "basic_hdr_white",
            "基本校正·HDR 白色",
            "Basic Correction · HDR White",
            mondrian_core::automation::PropertyValue::Float(100.0),
            true,
        ),
        (
            "white_balance",
            "白平衡",
            "White Balance",
            mondrian_core::automation::PropertyValue::Color(mondrian_core::Color {
                r: 192.0 / 255.0,
                g: 192.0 / 255.0,
                b: 192.0 / 255.0,
                a: 1.0,
            }),
            true,
        ),
        (
            "temperature",
            "颜色·色温",
            "Color · Temperature",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "tint",
            "颜色·色调",
            "Color · Tint",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "basic_saturation",
            "颜色·饱和度",
            "Color · Saturation",
            mondrian_core::automation::PropertyValue::Float(100.0),
            true,
        ),
        (
            "exposure",
            "曝光度",
            "Exposure",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "contrast",
            "亮度·对比度",
            "Light · Contrast",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "highlights",
            "高光",
            "Highlights",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "shadows",
            "阴影",
            "Shadows",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "whites",
            "白色",
            "Whites",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "blacks",
            "黑色",
            "Blacks",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "hdr_specular",
            "HDR 高光",
            "HDR Specular",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "auto_balance",
            "自动色阶",
            "Auto Levels",
            mondrian_core::automation::PropertyValue::Bool(false),
            false,
        ),
        (
            "auto_balance_strength",
            "自动色阶强度",
            "Auto Levels Strength",
            mondrian_core::automation::PropertyValue::Float(50.0),
            true,
        ),
        (
            "face_detection",
            "人脸优先测光",
            "Face Priority Metering",
            mondrian_core::automation::PropertyValue::Bool(false),
            false,
        ),
        (
            "face_model",
            "人脸检测模型",
            "Face Detection Model",
            mondrian_core::automation::PropertyValue::Enum("yunet_2023".to_owned()),
            false,
        ),
        (
            "creative_enabled",
            "启用创意调色",
            "Enable Creative Adjustments",
            mondrian_core::automation::PropertyValue::Bool(true),
            false,
        ),
        (
            "look",
            "Look",
            "Look",
            mondrian_core::automation::PropertyValue::Enum("none".to_owned()),
            false,
        ),
        (
            "look_intensity",
            "创意·强度",
            "Creative · Intensity",
            mondrian_core::automation::PropertyValue::Float(100.0),
            true,
        ),
        (
            "faded_film",
            "淡化胶片",
            "Faded Film",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "creative_sharpen",
            "调整·锐化",
            "Adjustments · Sharpen",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "vibrance",
            "自然饱和度",
            "Vibrance",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "creative_saturation",
            "调整·饱和度",
            "Adjustments · Saturation",
            mondrian_core::automation::PropertyValue::Float(100.0),
            true,
        ),
        (
            "tint_balance",
            "色调平衡",
            "Tint Balance",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "curves_enabled",
            "启用曲线",
            "Enable Curves",
            mondrian_core::automation::PropertyValue::Bool(true),
            false,
        ),
        (
            "hue_vs_saturation",
            "色相对饱和度",
            "Hue vs Saturation",
            mondrian_core::PropertyValue::Curve(mondrian_core::NormalizedCurve::flat(0.5).unwrap()),
            false,
        ),
        (
            "hue_vs_hue",
            "色相对色相",
            "Hue vs Hue",
            mondrian_core::PropertyValue::Curve(mondrian_core::NormalizedCurve::flat(0.5).unwrap()),
            false,
        ),
        (
            "hue_vs_luma",
            "色相对亮度",
            "Hue vs Luma",
            mondrian_core::PropertyValue::Curve(mondrian_core::NormalizedCurve::flat(0.5).unwrap()),
            false,
        ),
        (
            "luma_vs_saturation",
            "亮度对饱和度",
            "Luma vs Saturation",
            mondrian_core::PropertyValue::Curve(mondrian_core::NormalizedCurve::flat(0.5).unwrap()),
            false,
        ),
        (
            "saturation_vs_saturation",
            "饱和度对饱和度",
            "Saturation vs Saturation",
            mondrian_core::PropertyValue::Curve(mondrian_core::NormalizedCurve::flat(0.5).unwrap()),
            false,
        ),
        (
            "wheels_enabled",
            "启用 HDR 色轮",
            "Enable HDR Wheels",
            mondrian_core::PropertyValue::Bool(true),
            false,
        ),
        (
            "wheels_hdr_white",
            "色轮·HDR 白色",
            "HDR Wheels Reference White",
            mondrian_core::PropertyValue::Float(100.),
            true,
        ),
        (
            "hdr_range",
            "白场以上过渡范围",
            "Transition Above White",
            mondrian_core::PropertyValue::Float(100.),
            true,
        ),
        (
            "shadow_wheel",
            "阴影色轮",
            "Shadows Wheel",
            mondrian_core::PropertyValue::Color(mondrian_core::Color::WHITE),
            true,
        ),
        (
            "shadow_exposure",
            "阴影曝光",
            "Shadows Exposure",
            mondrian_core::PropertyValue::Float(0.),
            true,
        ),
        (
            "midtone_wheel",
            "中间调色轮",
            "Midtones Wheel",
            mondrian_core::PropertyValue::Color(mondrian_core::Color::WHITE),
            true,
        ),
        (
            "midtone_exposure",
            "中间调曝光",
            "Midtones Exposure",
            mondrian_core::PropertyValue::Float(0.),
            true,
        ),
        (
            "highlight_wheel",
            "高光色轮",
            "Highlights Wheel",
            mondrian_core::PropertyValue::Color(mondrian_core::Color::WHITE),
            true,
        ),
        (
            "highlight_exposure",
            "高光曝光",
            "Highlights Exposure",
            mondrian_core::PropertyValue::Float(0.),
            true,
        ),
        (
            "specular_wheel",
            "镜面高光色轮",
            "Specular Wheel",
            mondrian_core::PropertyValue::Color(mondrian_core::Color::WHITE),
            true,
        ),
        (
            "specular_exposure",
            "镜面高光曝光",
            "Specular Exposure",
            mondrian_core::PropertyValue::Float(0.),
            true,
        ),
        (
            "hsl_enabled",
            "启用 HSL 辅助",
            "Enable HSL Secondary",
            mondrian_core::automation::PropertyValue::Bool(true),
            false,
        ),
        (
            "hsl_set_color",
            "设置颜色",
            "Set Color",
            mondrian_core::automation::PropertyValue::Color(mondrian_core::Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            }),
            true,
        ),
        (
            "hsl_add_color",
            "添加颜色",
            "Add Color",
            mondrian_core::automation::PropertyValue::Color(mondrian_core::Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            }),
            true,
        ),
        (
            "hsl_remove_color",
            "移除颜色",
            "Remove Color",
            mondrian_core::automation::PropertyValue::Color(mondrian_core::Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            }),
            true,
        ),
        (
            "hsl_show_mask",
            "显示蒙版",
            "Show Mask",
            mondrian_core::automation::PropertyValue::Bool(false),
            false,
        ),
        (
            "hsl_invert_mask",
            "反转蒙版",
            "Invert Mask",
            mondrian_core::automation::PropertyValue::Bool(false),
            false,
        ),
        (
            "hsl_denoise",
            "蒙版降噪",
            "Mask Denoise",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "hsl_blur",
            "蒙版模糊",
            "Mask Blur",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "hsl_correction_temperature",
            "更正·色温",
            "Correction · Temperature",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "hsl_correction_tint",
            "更正·色调",
            "Correction · Tint",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "hsl_correction_contrast",
            "更正·对比度",
            "Correction · Contrast",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "hsl_correction_sharpen",
            "更正·锐化",
            "Correction · Sharpen",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "hsl_correction_saturation",
            "更正·饱和度",
            "Correction · Saturation",
            mondrian_core::automation::PropertyValue::Float(100.0),
            true,
        ),
        (
            "vignette_enabled",
            "启用晕影",
            "Enable Vignette",
            mondrian_core::automation::PropertyValue::Bool(true),
            false,
        ),
        (
            "vignette_amount",
            "数量",
            "Amount",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "vignette_midpoint",
            "中点",
            "Midpoint",
            mondrian_core::automation::PropertyValue::Float(50.0),
            true,
        ),
        (
            "vignette_roundness",
            "圆度",
            "Roundness",
            mondrian_core::automation::PropertyValue::Float(0.0),
            true,
        ),
        (
            "vignette_feather",
            "羽化",
            "Feather",
            mondrian_core::automation::PropertyValue::Float(50.0),
            true,
        ),
    ];
    assert_eq!(labels.len(), 63);
    assert_eq!(
        labels.iter().map(|(parameter, _, _, _, _)| *parameter).collect::<Vec<_>>(),
        mondrian_effects::INTEGRATED_COLOR_PARAMETER_IDS.to_vec()
    );
    let mut label_keys = BTreeSet::new();
    for (index, (parameter, zh_label, en_label, default, animatable)) in
        labels.into_iter().enumerate()
    {
        let expected_group = if index < 20 {
            "基本校正"
        } else if index < 28 {
            "创意"
        } else if index < 34 {
            "曲线"
        } else if index < 45 {
            "HDR 色轮"
        } else if index < 58 {
            "HSL 辅助"
        } else {
            "晕影"
        };
        let address = format!("mondrian.effect.builtin.integrated_color.{parameter}.label");
        assert_eq!(
            zh.parameter_text(&address, "missing"),
            zh_label,
            "{address} zh"
        );
        assert_eq!(
            en.parameter_text(&address, "missing"),
            en_label,
            "{address} en"
        );
        let message = format!("parameter-{}", address.replace(['.', '_'], "-"));
        assert!(
            pseudo.requested.get_message(&message).is_some(),
            "missing Pseudo {message}"
        );
        assert!(
            message.starts_with("parameter-mondrian-effect-builtin-integrated-color-"),
            "unexpected label message id {message}"
        );
        label_keys.insert(message);
        let row = effect
            .properties
            .property(&effect_type.property_path(parameter))
            .expect("fresh Integrated Color row");
        assert_eq!(
            row.descriptor.ui_metadata.group_name.as_deref(),
            Some(expected_group),
            "{parameter} uses its workbook group"
        );
        assert_eq!(
            row.descriptor.schema.message_id, address,
            "{parameter} schema message id"
        );
        assert_eq!(
            row.descriptor.display_name, zh_label,
            "{parameter} display name"
        );
        assert_eq!(
            row.descriptor.schema.default_value, default,
            "{parameter} schema default"
        );
        assert_eq!(
            row.descriptor.schema.is_animatable, animatable,
            "{parameter} animation flag"
        );
    }
    assert_eq!(label_keys.len(), 63, "one label id per control");

    // The eight clean-room Look options: stable key order, message ids, FTL
    // copy and Pseudo coverage in both locales.
    let look_row = effect
        .properties
        .property(&effect_type.property_path("look"))
        .expect("fresh Look row");
    let look_schema = &look_row.descriptor.schema;
    assert_eq!(
        look_schema.value_type,
        mondrian_core::automation::PropertyValueType::Enum
    );
    assert_eq!(
        look_schema.default_value,
        mondrian_core::automation::PropertyValue::Enum("none".to_owned())
    );
    assert!(!look_schema.is_animatable, "look is static");
    let look_keys = [
        "none",
        "warm_film",
        "cool_film",
        "faded_matte",
        "high_contrast",
        "bleach_bypass",
        "monochrome",
        "teal_orange",
    ];
    let look_zh = [
        "无",
        "暖调胶片",
        "冷调胶片",
        "褪色哑光",
        "高对比",
        "漂白旁路",
        "单色",
        "青橙",
    ];
    let look_en = [
        "None",
        "Warm Film",
        "Cool Film",
        "Faded Matte",
        "High Contrast",
        "Bleach Bypass",
        "Monochrome",
        "Teal & Orange",
    ];
    assert_eq!(
        look_schema
            .enum_options
            .iter()
            .map(|option| option.key.as_str())
            .collect::<Vec<_>>(),
        look_keys.to_vec(),
        "look keys in menu order"
    );
    assert_eq!(
        look_schema.enum_options.len(),
        8,
        "eight clean-room look options"
    );
    let mut option_keys = BTreeSet::new();
    for ((option, zh_label), en_label) in look_schema.enum_options.iter().zip(look_zh).zip(look_en)
    {
        let address = format!("builtin.integrated_color.look.{}", option.key);
        assert_eq!(option.message_id, address, "look option message id");
        assert_eq!(option.display_name, zh_label, "{address} display name");
        assert_eq!(
            zh.parameter_text(&option.message_id, "missing"),
            zh_label,
            "{address} zh"
        );
        assert_eq!(
            en.parameter_text(&option.message_id, "missing"),
            en_label,
            "{address} en"
        );
        let message = format!("parameter-{}", address.replace(['.', '_'], "-"));
        assert!(
            message.starts_with("parameter-builtin-integrated-color-look-"),
            "unexpected look option message id {message}"
        );
        assert!(
            pseudo.requested.get_message(&message).is_some(),
            "missing Pseudo {message}"
        );
        option_keys.insert(message);
    }
    assert_eq!(option_keys.len(), 8, "eight look option message ids");

    let model_row = effect
        .properties
        .property(&effect_type.property_path("face_model"))
        .expect("face metering model");
    let [model] = model_row.descriptor.schema.enum_options.as_slice() else {
        panic!("expected one bundled detector")
    };
    assert_eq!(model.key, "yunet_2023");
    assert_eq!(
        model.message_id,
        "builtin.integrated_color.face_model.yunet_2023"
    );
    for locale in [&zh, &en] {
        assert_eq!(
            locale.parameter_text(&model.message_id, "missing"),
            "YuNet 2023"
        );
    }
    let model_key = "parameter-builtin-integrated-color-face-model-yunet-2023";
    assert!(pseudo.requested.get_message(model_key).is_some());
    option_keys.insert(model_key.to_owned());

    // No Stage C option menu copy, no short Integrated alias, no stale legacy
    // look-message family beyond the eight clean-room keys.
    for (locale, catalog) in [("zh-CN", ZH_CN_CATALOG), ("en-US", EN_US_CATALOG)] {
        let look_id_count = catalog
            .lines()
            .filter(|line| line.starts_with("parameter-builtin-integrated-color-look-"))
            .count();
        assert_eq!(
            look_id_count, 8,
            "{locale} must carry exactly eight look option ids"
        );
        for forbidden in [
            "parameter-group-integrated-hsl",
            "parameter-group-integrated-vignette",
            "effect-integrated",
        ] {
            let present = catalog.lines().any(|line| line.starts_with(&format!("{forbidden} =")));
            if forbidden.starts_with("parameter-group-integrated-") {
                assert!(
                    present,
                    "{locale} must carry the Stage C group copy {forbidden}"
                );
            } else {
                assert!(!present, "{locale} must not carry alias copy {forbidden}");
            }
        }
        for forbidden_prefix in [
            "parameter-builtin-integrated-color-hsl-",
            "parameter-builtin-integrated-color-vignette-",
        ] {
            assert!(
                !catalog.lines().any(|line| line.starts_with(forbidden_prefix)),
                "{locale} must not carry Stage C option copy {forbidden_prefix}"
            );
        }
    }

    // Include the curve editor heading. Processing-space options share the
    // standalone LUT vocabulary already checked by the resource editor.
    let mut new_keys = label_keys;
    new_keys.extend(option_keys);
    for key in [
        "effect-integrated-color",
        "parameter-group-integrated-basic",
        "parameter-group-integrated-creative",
        "parameter-group-curves",
        "parameter-group-integrated-wheels",
        "parameter-group-integrated-hsl",
        "parameter-group-integrated-vignette",
    ] {
        new_keys.insert(key.to_owned());
    }
    assert_eq!(
        new_keys.len(),
        79,
        "title + 6 groups + 63 labels + 8 Look options + 1 face model"
    );
    let mut catalog_key_sets = Vec::new();
    for (locale, catalog) in [("zh-CN", ZH_CN_CATALOG), ("en-US", EN_US_CATALOG)] {
        assert!(!catalog.contains('\r'), "{locale} catalog must be LF-only");
        assert!(
            !catalog.starts_with('\u{feff}'),
            "{locale} catalog must be BOM-free"
        );
        assert!(
            catalog.ends_with('\n'),
            "{locale} catalog needs its final LF"
        );
        assert!(
            !catalog.ends_with("\n\n"),
            "{locale} catalog has a blank tail"
        );
        let keys = checked_catalog_ids(locale, catalog);
        for key in &new_keys {
            assert!(keys.contains(key.as_str()), "{locale} is missing {key}");
        }
        for untouched in [
            "effect-color-compressor",
            "effect-gamut-mapping",
            "parameter-group-color-compressor",
            "parameter-group-gamut-mapping",
            "parameter-mondrian-effect-builtin-gamut-mapping-gamma-label",
            "parameter-mondrian-effect-builtin-color-compressor-target-red-label",
        ] {
            assert!(
                keys.contains(untouched),
                "{locale} lost earlier key {untouched}"
            );
        }
        catalog_key_sets.push(keys);
    }
    assert_eq!(
        catalog_key_sets[0], catalog_key_sets[1],
        "catalog key sets must match"
    );
}

#[test]
fn col09_three_way_color_localization_covers_trim_wheels_and_preview() {
    use std::collections::BTreeSet;

    use mondrian_core::automation::PropertyValue;

    let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
    let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");

    let effect_type = mondrian_effects::EffectType::ColorWheel;
    let effect = mondrian_effects::instantiate_effect_node(effect_type.clone())
        .expect("Color Wheel definition");
    assert_eq!(
        effect.properties.iter().count(),
        55,
        "all grading, comparison and RGB trim controls"
    );

    assert_eq!(zh.text("effect-color-wheel"), "主色轮");
    assert_eq!(en.text("effect-color-wheel"), "Primaries");
    assert_eq!(
        builtin_effect_message_id(&effect_type).as_deref(),
        Some("effect-color-wheel")
    );
    // Schema order, message IDs, groups and animation flags.
    let labels: [(&str, &str, &str, &str); 55] = [
        (
            "black_balance",
            "黑平衡",
            "Black Balance",
            "三向色轮 · 色彩平衡",
        ),
        (
            "gray_balance",
            "灰平衡",
            "Gray Balance",
            "三向色轮 · 色彩平衡",
        ),
        (
            "white_balance",
            "白平衡",
            "White Balance",
            "三向色轮 · 色彩平衡",
        ),
        (
            "shadow_threshold",
            "阴影阈值",
            "Shadow Threshold",
            "三向色轮 · 色调范围",
        ),
        (
            "shadow_softness",
            "阴影柔和度",
            "Shadow Softness",
            "三向色轮 · 色调范围",
        ),
        (
            "highlight_threshold",
            "高光阈值",
            "Highlight Threshold",
            "三向色轮 · 色调范围",
        ),
        (
            "highlight_softness",
            "高光柔和度",
            "Highlight Softness",
            "三向色轮 · 色调范围",
        ),
        (
            "master_hue_angle",
            "色相角度",
            "Master Hue Angle",
            "三向色轮 · 主色轮",
        ),
        (
            "master_balance_magnitude",
            "平衡数量级",
            "Master Balance Magnitude",
            "三向色轮 · 主色轮",
        ),
        (
            "master_balance_gain",
            "平衡增益",
            "Master Balance Gain",
            "三向色轮 · 主色轮",
        ),
        (
            "master_balance_angle",
            "平衡角度",
            "Master Balance Angle",
            "三向色轮 · 主色轮",
        ),
        (
            "master_saturation",
            "饱和度",
            "Master Saturation",
            "三向色轮 · 主色轮",
        ),
        (
            "input_black_level",
            "输入黑色阶",
            "Input Black Level",
            "三向色轮 · 输入输出色阶",
        ),
        (
            "input_black_picker",
            "输入黑色拾色器",
            "Input Black Picker",
            "三向色轮 · 输入输出色阶",
        ),
        (
            "input_gray_level",
            "输入灰色阶",
            "Input Gray Level",
            "三向色轮 · 输入输出色阶",
        ),
        (
            "input_gray_picker",
            "输入灰色拾色器",
            "Input Gray Picker",
            "三向色轮 · 输入输出色阶",
        ),
        (
            "input_white_level",
            "输入白色阶",
            "Input White Level",
            "三向色轮 · 输入输出色阶",
        ),
        (
            "input_white_picker",
            "输入白色拾色器",
            "Input White Picker",
            "三向色轮 · 输入输出色阶",
        ),
        (
            "output_black_level",
            "输出黑色阶",
            "Output Black Level",
            "三向色轮 · 输入输出色阶",
        ),
        (
            "output_white_level",
            "输出白色阶",
            "Output White Level",
            "三向色轮 · 输入输出色阶",
        ),
        (
            "shadow_hue_angle",
            "色相角度",
            "Shadow Hue Angle",
            "三向色轮 · 阴影",
        ),
        (
            "shadow_balance_magnitude",
            "平衡数量级",
            "Shadow Balance Magnitude",
            "三向色轮 · 阴影",
        ),
        (
            "shadow_balance_gain",
            "平衡增益",
            "Shadow Balance Gain",
            "三向色轮 · 阴影",
        ),
        (
            "shadow_balance_angle",
            "平衡角度",
            "Shadow Balance Angle",
            "三向色轮 · 阴影",
        ),
        (
            "shadow_saturation",
            "饱和度",
            "Shadow Saturation",
            "三向色轮 · 阴影",
        ),
        (
            "midtone_hue_angle",
            "色相角度",
            "Midtone Hue Angle",
            "三向色轮 · 中间调",
        ),
        (
            "midtone_balance_magnitude",
            "平衡数量级",
            "Midtone Balance Magnitude",
            "三向色轮 · 中间调",
        ),
        (
            "midtone_balance_gain",
            "平衡增益",
            "Midtone Balance Gain",
            "三向色轮 · 中间调",
        ),
        (
            "midtone_balance_angle",
            "平衡角度",
            "Midtone Balance Angle",
            "三向色轮 · 中间调",
        ),
        (
            "midtone_saturation",
            "饱和度",
            "Midtone Saturation",
            "三向色轮 · 中间调",
        ),
        (
            "highlight_hue_angle",
            "色相角度",
            "Highlight Hue Angle",
            "三向色轮 · 高光",
        ),
        (
            "highlight_balance_magnitude",
            "平衡数量级",
            "Highlight Balance Magnitude",
            "三向色轮 · 高光",
        ),
        (
            "highlight_balance_gain",
            "平衡增益",
            "Highlight Balance Gain",
            "三向色轮 · 高光",
        ),
        (
            "highlight_balance_angle",
            "平衡角度",
            "Highlight Balance Angle",
            "三向色轮 · 高光",
        ),
        (
            "highlight_saturation",
            "饱和度",
            "Highlight Saturation",
            "三向色轮 · 高光",
        ),
        (
            "hue_start_threshold",
            "色相·起始阈值",
            "Hue Start Threshold",
            "三向色轮 · 辅助颜色校正",
        ),
        (
            "hue_start_softness",
            "色相·起始柔和度",
            "Hue Start Softness",
            "三向色轮 · 辅助颜色校正",
        ),
        (
            "hue_end_threshold",
            "色相·结尾阈值",
            "Hue End Threshold",
            "三向色轮 · 辅助颜色校正",
        ),
        (
            "hue_end_softness",
            "色相·结尾柔和度",
            "Hue End Softness",
            "三向色轮 · 辅助颜色校正",
        ),
        (
            "saturation_start_threshold",
            "饱和度·起始阈值",
            "Saturation Start Threshold",
            "三向色轮 · 辅助颜色校正",
        ),
        (
            "saturation_start_softness",
            "饱和度·起始柔和度",
            "Saturation Start Softness",
            "三向色轮 · 辅助颜色校正",
        ),
        (
            "saturation_end_threshold",
            "饱和度·结尾阈值",
            "Saturation End Threshold",
            "三向色轮 · 辅助颜色校正",
        ),
        (
            "saturation_end_softness",
            "饱和度·结尾柔和度",
            "Saturation End Softness",
            "三向色轮 · 辅助颜色校正",
        ),
        (
            "luminance_start_threshold",
            "亮度·起始阈值",
            "Luminance Start Threshold",
            "三向色轮 · 辅助颜色校正",
        ),
        (
            "luminance_start_softness",
            "亮度·起始柔和度",
            "Luminance Start Softness",
            "三向色轮 · 辅助颜色校正",
        ),
        (
            "luminance_end_threshold",
            "亮度·结尾阈值",
            "Luminance End Threshold",
            "三向色轮 · 辅助颜色校正",
        ),
        (
            "luminance_end_softness",
            "亮度·结尾柔和度",
            "Luminance End Softness",
            "三向色轮 · 辅助颜色校正",
        ),
        ("soften", "柔化", "Soften", "三向色轮 · 辅助颜色校正"),
        (
            "edge_thinning",
            "薄化边缘",
            "Edge Thinning",
            "三向色轮 · 辅助颜色校正",
        ),
        ("invert", "反转", "Invert", "三向色轮 · 辅助颜色校正"),
        (
            "split_view",
            "显示拆分视图",
            "Show Split View",
            "三向色轮 · 仅预览",
        ),
        (
            "split_layout",
            "拆分布局",
            "Split Layout",
            "三向色轮 · 仅预览",
        ),
        (
            "split_percent",
            "调色区域占比",
            "Graded Area",
            "三向色轮 · 仅预览",
        ),
        ("gain", "RGB 增益", "RGB Gain", "三向色轮 · 输入预调"),
        ("offset", "RGB 偏移", "RGB Offset", "三向色轮 · 输入预调"),
    ];
    assert_eq!(labels.len(), 55);
    assert_eq!(
        labels.iter().map(|(parameter, _, _, _)| *parameter).collect::<Vec<_>>(),
        mondrian_effects::THREE_WAY_COLOR_PARAMETER_IDS
            .into_iter()
            .chain(mondrian_effects::three_way_color::THREE_WAY_COLOR_PREVIEW_PARAMETER_IDS)
            .chain(mondrian_effects::THREE_WAY_COLOR_INPUT_PARAMETER_IDS)
            .collect::<Vec<_>>()
    );
    let mut label_keys = BTreeSet::new();
    for (parameter, zh_label, en_label, group) in labels {
        let address = format!("mondrian.effect.builtin.color_wheel.{parameter}.label");
        assert_eq!(
            zh.parameter_text(&address, "missing"),
            zh_label,
            "{address} zh"
        );
        assert_eq!(
            en.parameter_text(&address, "missing"),
            en_label,
            "{address} en"
        );
        let message = format!("parameter-{}", address.replace(['.', '_'], "-"));
        assert!(
            pseudo.requested.get_message(&message).is_some(),
            "missing Pseudo {message}"
        );
        label_keys.insert(message);
        let row = effect
            .properties
            .property(&effect_type.property_path(parameter))
            .unwrap_or_else(|| panic!("fresh Color Wheel row {parameter}"));
        assert_eq!(
            row.descriptor.ui_metadata.group_name.as_deref(),
            Some(group),
            "{parameter} has the expected inspector group"
        );
        assert_eq!(
            row.descriptor.schema.message_id, address,
            "{parameter} schema message id"
        );
        assert_eq!(
            row.descriptor.schema.is_animatable,
            !matches!(parameter, "invert" | "split_view" | "split_layout"),
            "animation support for {parameter}"
        );
    }
    assert_eq!(label_keys.len(), 55);
    let groups: [(&str, &str, &str, &str, &str); 10] = [
        (
            "三向色轮 · 色彩平衡",
            "parameter-group-color-wheel-balance",
            "三向色轮 · 色彩平衡",
            "Three-Way Color · Balance",
            "black_balance",
        ),
        (
            "三向色轮 · 色调范围",
            "parameter-group-color-wheel-tone-range",
            "三向色轮 · 色调范围",
            "Three-Way Color · Tonal Range",
            "shadow_threshold",
        ),
        (
            "三向色轮 · 主色轮",
            "parameter-group-color-wheel-master",
            "三向色轮 · 主色轮",
            "Three-Way Color · Master Wheel",
            "master_hue_angle",
        ),
        (
            "三向色轮 · 输入输出色阶",
            "parameter-group-color-wheel-levels",
            "三向色轮 · 输入输出色阶",
            "Three-Way Color · Input/Output Levels",
            "input_black_level",
        ),
        (
            "三向色轮 · 阴影",
            "parameter-group-color-wheel-shadows",
            "三向色轮 · 阴影",
            "Three-Way Color · Shadows",
            "shadow_hue_angle",
        ),
        (
            "三向色轮 · 中间调",
            "parameter-group-color-wheel-midtones",
            "三向色轮 · 中间调",
            "Three-Way Color · Midtones",
            "midtone_hue_angle",
        ),
        (
            "三向色轮 · 高光",
            "parameter-group-color-wheel-highlights",
            "三向色轮 · 高光",
            "Three-Way Color · Highlights",
            "highlight_hue_angle",
        ),
        (
            "三向色轮 · 辅助颜色校正",
            "parameter-group-color-wheel-secondary",
            "三向色轮 · 辅助颜色校正",
            "Three-Way Color · Secondary Color Correction",
            "hue_start_threshold",
        ),
        (
            "三向色轮 · 仅预览",
            "parameter-group-color-wheel-preview",
            "三向色轮 · 仅预览",
            "Three-Way Color · Preview Only",
            "split_view",
        ),
        (
            "三向色轮 · 输入预调",
            "parameter-group-color-wheel-input",
            "三向色轮 · 输入预调",
            "Three-Way Color · Input Trim",
            "gain",
        ),
    ];
    let mut group_keys = BTreeSet::new();
    for (literal, key, zh_group, en_group, representative) in groups {
        assert_eq!(
            builtin_parameter_group_message_id(literal),
            Some(key),
            "group arm {literal}"
        );
        assert_eq!(zh.text(key), zh_group, "{key} zh");
        assert_eq!(en.text(key), en_group, "{key} en");
        assert!(
            pseudo.requested.get_message(key).is_some(),
            "missing Pseudo group {key}"
        );
        group_keys.insert(key.to_owned());
        let address = format!("mondrian.effect.builtin.color_wheel.{representative}.label");
        assert_eq!(
            zh.parameter_group_text(&address, literal),
            zh_group,
            "{literal} zh heading"
        );
        assert_eq!(
            en.parameter_group_text(&address, literal),
            en_group,
            "{literal} en heading"
        );
    }
    assert_eq!(group_keys.len(), 10);

    // The single Stage B enum has three localized menu labels, distinct
    // messages, in schema order, and resolves through parameter_text.
    let invert_row = effect
        .properties
        .property(&effect_type.property_path("invert"))
        .expect("fresh invert row");
    assert_eq!(
        invert_row.descriptor.schema.default_value,
        PropertyValue::Enum("none".to_owned())
    );
    assert_eq!(
        invert_row.descriptor.schema.enum_options.len(),
        3,
        "invert has the three documented options"
    );
    let options: [(&str, &str, &str, &str); 3] = [
        (
            "none",
            "无",
            "None",
            "parameter-builtin-color-wheel-invert-none",
        ),
        (
            "invert_limit_color",
            "细化前反转选区",
            "Invert Selection Before Refinement",
            "parameter-builtin-color-wheel-invert-invert-limit-color",
        ),
        (
            "invert_mask",
            "细化后反转蒙版",
            "Invert Mask After Refinement",
            "parameter-builtin-color-wheel-invert-invert-mask",
        ),
    ];
    let mut option_keys = BTreeSet::new();
    for (option, (key, zh_label, en_label, ftl_key)) in
        invert_row.descriptor.schema.enum_options.iter().zip(options.iter())
    {
        assert_eq!(option.key, *key, "invert option key");
        assert_eq!(
            option.display_name, *zh_label,
            "invert option display label"
        );
        assert_eq!(
            option.message_id,
            format!("builtin.color_wheel.invert.{key}"),
            "invert option message id"
        );
        assert_eq!(zh.parameter_text(&option.message_id, "missing"), *zh_label);
        assert_eq!(en.parameter_text(&option.message_id, "missing"), *en_label);
        assert!(
            pseudo.requested.get_message(ftl_key).is_some(),
            "missing Pseudo option {ftl_key}"
        );
        assert_eq!(zh.text(ftl_key), *zh_label);
        assert_eq!(en.text(ftl_key), *en_label);
        option_keys.insert((*ftl_key).to_owned());
    }
    assert_eq!(option_keys.len(), 3, "three new invert option ids");
    let layout = effect.properties.property(&effect_type.property_path("split_layout")).unwrap();
    let options = &layout.descriptor.schema.enum_options;
    assert_eq!(options.len(), 2);
    for (option, (key, chinese, english)) in options.iter().zip([
        ("vertical", "左右（左侧调色）", "Side by Side (Grade Left)"),
        ("horizontal", "上下（上侧调色）", "Stacked (Grade Top)"),
    ]) {
        assert_eq!(option.key, key);
        assert_eq!(option.display_name, chinese);
        assert_eq!(
            option.message_id,
            format!("builtin.color_wheel.split_layout.{key}")
        );
        assert_eq!(zh.parameter_text(&option.message_id, "missing"), chinese);
        assert_eq!(en.parameter_text(&option.message_id, "missing"), english);
        let ftl_key = format!("parameter-builtin-color-wheel-split-layout-{key}");
        assert!(pseudo.requested.get_message(&ftl_key).is_some());
        option_keys.insert(ftl_key);
    }
    assert_eq!(option_keys.len(), 5);

    let mut new_keys = label_keys;
    new_keys.extend(group_keys);
    new_keys.extend(option_keys);
    assert_eq!(new_keys.len(), 70, "55 labels + 5 options + 10 groups");
    let mut catalog_key_sets = Vec::new();
    for (locale, catalog) in [("zh-CN", ZH_CN_CATALOG), ("en-US", EN_US_CATALOG)] {
        assert!(!catalog.contains('\r'), "{locale} catalog must be LF-only");
        assert!(
            catalog.ends_with('\n'),
            "{locale} catalog needs its final LF"
        );
        let keys = checked_catalog_ids(locale, catalog);
        for key in &new_keys {
            assert!(keys.contains(key.as_str()), "{locale} is missing {key}");
        }
        for untouched in ["effect-color-wheel", "effect-color-balance"] {
            assert!(
                keys.contains(untouched),
                "{locale} lost earlier key {untouched}"
            );
        }
        catalog_key_sets.push(keys);
    }
    assert_eq!(
        catalog_key_sets[0], catalog_key_sets[1],
        "catalog key sets must match"
    );
}

#[test]
fn cineon_converter_localizes_the_animated_highlight_width() {
    let zh = Localizer::new(AppUiLocale::ZhCn).unwrap();
    let en = Localizer::new(AppUiLocale::EnUs).unwrap();
    let ty = mondrian_effects::EffectType::CineonConverter;
    let effect = mondrian_effects::instantiate_effect_node(ty.clone()).unwrap();
    assert_eq!(effect.properties.iter().count(), 16);
    let width = effect.properties.property(&ty.property_path("highlight")).unwrap();
    assert!(width.descriptor.schema.is_animatable);
    let address = &width.descriptor.schema.message_id;
    assert_eq!(zh.parameter_text(address, "missing"), "高光滤除");
    assert_eq!(en.parameter_text(address, "missing"), "Highlight roll-off");
}

#[test]
fn cineon_converter_localizes_the_film_calibration_controls_and_directions() {
    let zh = Localizer::new(AppUiLocale::ZhCn).unwrap();
    let en = Localizer::new(AppUiLocale::EnUs).unwrap();
    let ty = mondrian_effects::EffectType::CineonConverter;
    let effect = mondrian_effects::instantiate_effect_node(ty.clone()).unwrap();
    let group = builtin_parameter_group_message_id("胶片标定").unwrap();
    assert_eq!(zh.text(group), "胶片标定");
    assert_eq!(en.text(group), "Film calibration");
    for (id, chinese, english) in [
        ("red_lad", "红色 LAD 码值", "Red LAD code"),
        ("green_lad", "绿色 LAD 码值", "Green LAD code"),
        ("blue_lad", "蓝色 LAD 码值", "Blue LAD code"),
        ("red_middle_gray", "红色线性中灰", "Red linear middle gray"),
        (
            "green_middle_gray",
            "绿色线性中灰",
            "Green linear middle gray",
        ),
        (
            "blue_middle_gray",
            "蓝色线性中灰",
            "Blue linear middle gray",
        ),
        ("red_film_gamma", "红色胶片伽马", "Red film gamma"),
        ("green_film_gamma", "绿色胶片伽马", "Green film gamma"),
        ("blue_film_gamma", "蓝色胶片伽马", "Blue film gamma"),
    ] {
        let property = effect.properties.property(&ty.property_path(id)).unwrap();
        let address = &property.descriptor.schema.message_id;
        assert_eq!(zh.parameter_text(address, "missing"), chinese);
        assert_eq!(en.parameter_text(address, "missing"), english);
    }
    let conversion = effect.properties.property(&ty.property_path("conversion")).unwrap();
    let options = &conversion.descriptor.schema.enum_options;
    for (key, chinese, english) in [
        (
            "film_log_to_linear",
            "标定胶片对数转线性",
            "Calibrated film log to linear",
        ),
        (
            "linear_to_film_log",
            "线性转标定胶片对数",
            "Linear to calibrated film log",
        ),
    ] {
        let option = options.iter().find(|option| option.key == key).unwrap();
        assert_eq!(zh.parameter_text(&option.message_id, "missing"), chinese);
        assert_eq!(en.parameter_text(&option.message_id, "missing"), english);
    }
}

#[test]
fn cmt07_gamut_mapping_localization_covers_title_group_labels_and_options_in_both_locales() {
    use std::collections::BTreeSet;

    use mondrian_core::automation::PropertyValue;

    let zh = Localizer::new(AppUiLocale::ZhCn).expect("Chinese catalog");
    let en = Localizer::new(AppUiLocale::EnUs).expect("English catalog");
    let pseudo = Localizer::new(AppUiLocale::Pseudo).expect("Pseudo catalog");

    let effect_type = mondrian_effects::EffectType::GamutMapping;
    let effect = mondrian_effects::instantiate_effect_node(effect_type.clone())
        .expect("Gamut Mapping definition");
    assert_eq!(
        effect.properties.iter().count(),
        14,
        "fresh Gamut Mapping carries exactly the fourteen workbook controls"
    );
    assert_eq!(effect_type.key(), "builtin.gamut_mapping");
    assert_eq!(effect_type.display_name(), "色域映射");
    assert_eq!(effect_type.property_namespace(), "gamut_mapping");
    assert_eq!(effect_type.category_path(), ["颜色", "调色"]);

    // The new effect title localizes directly in both catalogs and in Pseudo.
    assert_eq!(zh.text("effect-gamut-mapping"), "色域映射");
    assert_eq!(en.text("effect-gamut-mapping"), "Gamut Mapping");
    assert!(
        pseudo.requested.get_message("effect-gamut-mapping").is_some(),
        "missing Pseudo effect title"
    );

    // The new 色域映射 group maps to its FTL id and localizes in both locales.
    assert_eq!(
        builtin_parameter_group_message_id("色域映射"),
        Some("parameter-group-gamut-mapping")
    );
    assert_eq!(zh.text("parameter-group-gamut-mapping"), "色域映射");
    assert_eq!(en.text("parameter-group-gamut-mapping"), "Gamut Mapping");
    assert!(
        pseudo.requested.get_message("parameter-group-gamut-mapping").is_some(),
        "missing Pseudo group heading"
    );
    assert_eq!(
        zh.parameter_group_text("mondrian.effect.builtin.gamut_mapping.gamma", "色域映射",),
        "色域映射"
    );
    assert_eq!(
        en.parameter_group_text("mondrian.effect.builtin.gamut_mapping.gamma", "色域映射",),
        "Gamut Mapping"
    );

    // Fourteen workbook-order labels with the definition's message id, copy,
    // type, default and animation flag. The four menus are non-animatable.
    let labels: [(&str, &str, &str, PropertyValue, bool); 14] = [
        (
            "gamma",
            "伽马",
            "Gamma",
            PropertyValue::Enum("timeline".to_owned()),
            false,
        ),
        (
            "tone_mapping_method",
            "色调映射方式",
            "Tone Mapping Method",
            PropertyValue::Enum("adaptive_chroma".to_owned()),
            false,
        ),
        (
            "max_input_luminance",
            "最大输入亮度",
            "Max. Input Luminance",
            PropertyValue::Float(100.0),
            true,
        ),
        (
            "max_output_luminance",
            "最大输出亮度",
            "Max. Output Luminance",
            PropertyValue::Float(100.0),
            true,
        ),
        (
            "average_input_luminance",
            "平均输入亮度",
            "Avg. Input Luminance",
            PropertyValue::Float(9.0),
            true,
        ),
        (
            "dynamic_range",
            "动态范围",
            "Dynamic Range",
            PropertyValue::Enum("compress".to_owned()),
            false,
        ),
        (
            "saturation_rolloff_start",
            "饱和度过渡开始（尼特）",
            "Sat. Rolloff Start (nits)",
            PropertyValue::Float(100.0),
            true,
        ),
        (
            "saturation_rolloff_limit",
            "饱和度过渡限制（尼特）",
            "Sat. Rolloff Limit (nits)",
            PropertyValue::Float(10_000.0),
            true,
        ),
        (
            "gamut_mapping_method",
            "色域映射方式",
            "Gamut Mapping Method",
            PropertyValue::Enum("none".to_owned()),
            false,
        ),
        (
            "saturation_knee",
            "饱和度拐点",
            "Saturation Knee",
            PropertyValue::Float(0.9),
            true,
        ),
        (
            "saturation_max",
            "饱和度最大值",
            "Saturation Max.",
            PropertyValue::Float(1.0),
            true,
        ),
        (
            "advanced",
            "高级",
            "Advanced",
            PropertyValue::Float(1.0),
            true,
        ),
        (
            "apply_forward_ootf",
            "应用正向OOTF",
            "Apply Forward OOTF",
            PropertyValue::Float(0.0),
            true,
        ),
        (
            "apply_inverse_ootf",
            "应用反向OOTF",
            "Apply Inverse OOTF",
            PropertyValue::Float(0.0),
            true,
        ),
    ];
    assert_eq!(labels.len(), 14);
    assert_eq!(
        labels.iter().map(|(parameter, _, _, _, _)| *parameter).collect::<Vec<_>>(),
        mondrian_effects::GAMUT_MAPPING_PARAMETER_IDS.to_vec()
    );
    let mut label_keys = BTreeSet::new();
    for (parameter, zh_label, en_label, default, animatable) in labels {
        let address = format!("mondrian.effect.builtin.gamut_mapping.{parameter}.label");
        assert_eq!(
            zh.parameter_text(&address, "missing"),
            zh_label,
            "{address} zh"
        );
        assert_eq!(
            en.parameter_text(&address, "missing"),
            en_label,
            "{address} en"
        );
        let message = format!("parameter-{}", address.replace(['.', '_'], "-"));
        assert!(
            pseudo.requested.get_message(&message).is_some(),
            "missing Pseudo {message}"
        );
        label_keys.insert(message);
        let row = effect
            .properties
            .property(&effect_type.property_path(parameter))
            .expect("fresh Gamut Mapping row");
        assert_eq!(
            row.descriptor.ui_metadata.group_name.as_deref(),
            Some("色域映射"),
            "{parameter} uses the new 色域映射 group"
        );
        assert_eq!(
            row.descriptor.schema.message_id, address,
            "{parameter} schema message id"
        );
        assert_eq!(
            row.descriptor.display_name, zh_label,
            "{parameter} display name"
        );
        assert_eq!(
            row.descriptor.schema.default_value, default,
            "{parameter} schema default"
        );
        assert_eq!(
            row.descriptor.schema.is_animatable, animatable,
            "{parameter} animation flag"
        );
    }
    assert_eq!(label_keys.len(), 14, "fourteen new label ids");

    // The seven SDR choices keep their exact positions. Extended curves
    // use the same built-in option lookup and pseudo-localization contract.
    let gamma_options = [
        ("timeline", "使用时间线", "Use timeline"),
        ("linear", "线性", "Linear"),
        ("srgb", "sRGB", "sRGB"),
        ("rec709", "Rec.709", "Rec.709"),
        ("gamma_2_2", "Gamma 2.2", "Gamma 2.2"),
        ("gamma_2_4", "Gamma 2.4", "Gamma 2.4"),
        ("gamma_2_6", "Gamma 2.6", "Gamma 2.6"),
        ("gamma_2_5", "Gamma 2.5", "Gamma 2.5"),
        ("acescct", "ACEScct", "ACEScct"),
        (
            "davinci_intermediate",
            "DaVinci Intermediate",
            "DaVinci Intermediate",
        ),
        ("st2084", "ST2084", "ST2084"),
        ("rec2100_hlg", "Rec.2100 HLG", "Rec.2100 HLG"),
        ("arri_logc3", "ARRI LogC3", "ARRI LogC3"),
        ("arri_logc4", "ARRI LogC4", "ARRI LogC4"),
    ];
    let tone_options = [
        ("none", "无", "None"),
        ("clip", "裁切", "Clip"),
        ("simple", "简单", "Simple"),
        ("luminance_mapping", "亮度映射", "Luminance Mapping"),
        ("adaptive_chroma", "自适应色度", "Adaptive Chroma"),
        (
            "saturation_preserving",
            "保留饱和度",
            "Saturation Preserving",
        ),
    ];
    let dynamic_range_options = [
        ("compress", "压缩", "Compress"),
        ("expand", "扩展", "Expand"),
    ];
    let gamut_options = [
        ("none", "无", "None"),
        (
            "saturation_compression",
            "饱和度压缩",
            "Saturation Compression",
        ),
        ("clip", "裁切", "Clip"),
    ];
    let option_tables = [
        ("gamma", gamma_options.as_slice()),
        ("tone_mapping_method", tone_options.as_slice()),
        ("dynamic_range", dynamic_range_options.as_slice()),
        ("gamut_mapping_method", gamut_options.as_slice()),
    ];
    let mut option_keys = BTreeSet::new();
    for (parameter, options) in option_tables {
        let row = effect
            .properties
            .property(&effect_type.property_path(parameter))
            .expect("fresh menu row");
        assert_eq!(
            row.descriptor
                .schema
                .enum_options
                .iter()
                .map(|option| option.key.as_str())
                .collect::<Vec<_>>(),
            options.iter().map(|(key, _, _)| *key).collect::<Vec<_>>(),
            "{parameter} option order"
        );
        for (index, (key, zh_label, en_label)) in options.iter().enumerate() {
            let option = &row.descriptor.schema.enum_options[index];
            assert_eq!(
                option.message_id,
                format!("builtin.gamut_mapping.{parameter}.{key}"),
                "{parameter}.{key} option message id"
            );
            assert_eq!(
                option.display_name, *en_label,
                "{parameter}.{key} schema fallback caption"
            );
            let address = format!("builtin.gamut_mapping.{parameter}.{key}");
            assert_eq!(
                zh.parameter_text(&address, "missing"),
                *zh_label,
                "{address} zh"
            );
            assert_eq!(
                en.parameter_text(&address, "missing"),
                *en_label,
                "{address} en"
            );
            let message = format!("parameter-{}", address.replace(['.', '_'], "-"));
            assert!(
                pseudo.requested.get_message(&message).is_some(),
                "missing Pseudo {message}"
            );
            option_keys.insert(message);
        }
    }
    assert_eq!(
        option_keys.len(),
        25,
        "14 + 6 + 2 + 3 option copy addresses"
    );

    // Existing limiter and compression keys must stay unchanged.
    let mut new_keys = label_keys;
    new_keys.extend(option_keys);
    new_keys.insert("effect-gamut-mapping".to_owned());
    new_keys.insert("parameter-group-gamut-mapping".to_owned());
    assert_eq!(new_keys.len(), 41, "title + group + 14 labels + 25 options");
    let mut catalog_key_sets = Vec::new();
    for (locale, catalog) in [("zh-CN", ZH_CN_CATALOG), ("en-US", EN_US_CATALOG)] {
        assert!(!catalog.contains('\r'), "{locale} catalog must be LF-only");
        assert!(
            !catalog.starts_with('\u{feff}'),
            "{locale} catalog must be BOM-free"
        );
        assert!(
            catalog.ends_with('\n'),
            "{locale} catalog needs its final LF"
        );
        assert!(
            !catalog.ends_with("\n\n"),
            "{locale} catalog has a blank tail"
        );
        let keys = catalog
            .lines()
            .filter_map(|line| {
                line.split_once(" = ").map(|(key, _)| key).or_else(|| line.strip_suffix(" ="))
            })
            .collect::<BTreeSet<_>>();
        for key in &new_keys {
            assert!(keys.contains(key.as_str()), "{locale} is missing {key}");
        }
        for untouched in [
            "effect-gamut-compression",
            "parameter-group-gamut-limiter",
            "parameter-mondrian-effect-builtin-gamut-compression-current-gamut-label",
            "effect-color-compressor",
            "parameter-group-color-compressor",
        ] {
            assert!(
                keys.contains(untouched),
                "{locale} lost earlier key {untouched}"
            );
        }
        catalog_key_sets.push(keys);
    }
    assert_eq!(
        catalog_key_sets[0], catalog_key_sets[1],
        "catalog key sets must match"
    );
}
