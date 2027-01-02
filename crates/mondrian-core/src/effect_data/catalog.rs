//! Stable authoring metadata. The enum declaration stays separate so adding
//! catalog rows never changes the serialized variant order or the Plugin alias.
//! Execution contracts, operation tags and registry overrides live in effects.

use super::EffectType;
use crate::{ParameterId, ParameterIdError};

struct Metadata<'a> {
    key: &'a str,
    namespace: &'a str,
    label: &'a str,
    category: &'static [&'static str],
}

macro_rules! builtin_catalog {
    ($($kind:ident => ($namespace:literal, $label:literal, [$($category:literal),+]),)+) => {
        impl EffectType {
            /// Built-in authoring types in registration order, excluding external definitions.
            pub const BUILTINS: &'static [Self] = &[$(Self::$kind,)+];

            fn metadata(&self) -> Metadata<'_> {
                match self {
                    $(Self::$kind => Metadata {
                        key: concat!("builtin.", $namespace),
                        namespace: $namespace,
                        label: $label,
                        category: &[$($category),+],
                    },)+
                    Self::External(key) => Metadata {
                        key, namespace: key, label: key, category: &["外部效果"],
                    },
                }
            }

            /// Resolve the canonical key. Preserve unknown provider keys byte for byte.
            pub fn from_key(key: &str) -> Self {
                match key {
                    $(concat!("builtin.", $namespace) => Self::$kind,)+
                    other => Self::External(other.to_owned()),
                }
            }
        }

        // Only the external key owns heap storage. The exhaustive match
        // keeps footprint accounting in sync with the authoring types.
        impl crate::AuthoringFootprint for EffectType {
            fn collect_authoring_footprint(
                &self,
                collector: &mut crate::AuthoringFootprintCollector,
            ) -> Result<(), crate::AuthoringFootprintError> {
                match self {
                    Self::External(key) => collector.collect(key),
                    $(Self::$kind)|+ => Ok(()),
                }
            }
        }
    };
}

builtin_catalog! {
    BasicCorrection => ("basic_correction", "基础调色", ["颜色", "调色"]),
    WhiteBalance => ("white_balance", "白平衡", ["颜色", "调色"]),
    Lut3D => ("lut_3d", "3D LUT", ["颜色", "调色"]),
    ColorWheel => ("color_wheel", "Primaries", ["颜色", "调色"]),
    HdrGrading => ("hdr_grading", "HDR Grading", ["颜色", "调色"]),
    AscCdl => ("asc_cdl", "ASC CDL", ["颜色", "调色"]),
    Curves => ("curves", "曲线", ["颜色", "调色"]),
    GamutCompression => ("gamut_compression", "色域压缩", ["颜色", "调色"]),
    HighlightRecovery => ("highlight_recovery", "高光恢复", ["颜色", "调色"]),
    Qualifier => ("qualifier", "Qualifier", ["抠像"]),
    HueSaturationLightness => ("hue_saturation_lightness", "色相/饱和度/亮度", ["颜色", "调色"]),
    Crop => ("crop", "裁切", ["变换"]),
    GaussianBlur => ("gaussian_blur", "高斯模糊", ["颜色", "模糊与锐化"]),
    Sharpen => ("sharpen", "锐化", ["颜色", "模糊与锐化"]),
    Vignette => ("vignette", "暗角", ["颜色", "风格化"]),
    ChromaticAberration => ("chromatic_aberration", "色差", ["颜色", "风格化"]),
    Grain => ("grain", "颗粒", ["颜色", "风格化"]),
    ChromaKey => ("chroma_key", "色度抠像", ["抠像"]),
    LumaKey => ("luma_key", "亮度抠像", ["抠像"]),
    Invert => ("invert", "反转", ["通道"]),
    BoxBlur => ("box_blur", "方框模糊", ["颜色", "模糊与锐化"]),
    UnsharpMask => ("unsharp_mask", "钝化蒙版", ["颜色", "模糊与锐化"]),
    HueSaturation => ("hue_saturation", "色相饱和度", ["颜色", "调色"]),
    BlackAndWhite => ("black_and_white", "黑白", ["颜色", "调色"]),
    ShiftChannels => ("shift_channels", "转换通道", ["通道"]),
    DirectionalBlur => ("directional_blur", "方向模糊", ["颜色", "模糊与锐化"]),
    ChannelMixer => ("channel_mixer", "通道混合器", ["颜色", "调色"]),
    DropShadow => ("drop_shadow", "投影", ["光效"]),
    FindEdges => ("find_edges", "查找边缘", ["风格化"]),
    Emboss => ("emboss", "浮雕", ["风格化"]),
    ColorEmboss => ("color_emboss", "色彩浮雕", ["风格化"]),
    Threshold => ("threshold", "阈值", ["风格化"]),
    Mosaic => ("mosaic", "马赛克", ["风格化"]),
    Posterize => ("posterize", "色调分离", ["风格化"]),
    MotionTile => ("motion_tile", "动态拼贴", ["风格化"]),
    Kaleidoscope => ("kaleidoscope", "万花筒", ["风格化"]),
    Bevel => ("bevel", "斜面与浮雕", ["边缘效果"]),
    Scatter => ("scatter", "散射", ["风格化"]),
    BrushStrokes => ("brush_strokes", "画笔描边", ["风格化"]),
    Tint => ("tint", "色调", ["颜色/调色"]),
    Vibrance => ("vibrance", "自然饱和度", ["颜色/调色"]),
    Tritone => ("tritone", "三色调", ["颜色/调色"]),
    RadialBlur => ("radial_blur", "径向模糊", ["颜色", "模糊与锐化"]),
    Convolution => ("convolution", "卷积核", ["颜色", "调色"]),
    Offset => ("offset", "偏移", ["变换与尺寸"]),
    Twirl => ("twirl", "旋转扭曲", ["变形"]),
    Spherize => ("spherize", "球面化", ["变形"]),
    Noise => ("noise", "噪点", ["胶片质感"]),
    Mirror => ("mirror", "镜像", ["变换"]),
    PolarCoordinates => ("polar_coordinates", "极坐标", ["变形"]),
    LensDistortion => ("lens_distortion", "镜头畸变", ["变形"]),
    Flip => ("flip", "翻转", ["变换与尺寸"]),
    Ripple => ("ripple", "波纹", ["变形"]),
    WaveWarp => ("wave_warp", "波形变形", ["变形"]),
    LensFlare => ("lens_flare", "镜头光晕", ["光效"]),
    Bulge => ("bulge", "凸出", ["变形"]),
    Split => ("split", "分离", ["变形"]),
    LinearColorKey => ("linear_color_key", "线性颜色键", ["抠像"]),
    Extract => ("extract", "提取", ["抠像"]),
    ColorOffset => ("color_offset", "颜色偏移", ["颜色", "调色"]),
    BrightnessContrast => ("brightness_contrast", "亮度对比度", ["颜色", "调色"]),
    Levels => ("levels", "色阶", ["颜色", "调色"]),
    Transform => ("transform", "变换", ["变换"]),
    VectorMotion => ("vector_motion", "矢量运动", ["变换"]),
    CornerPin => ("corner_pin", "边角定位", ["变换"]),
    TurbulentDisplace => ("turbulent_displace", "湍流置换", ["变形"]),
    Deband => ("deband", "去色带", ["修复"]),
    Ramp => ("ramp", "渐变", ["颜色"]),
    Glow => ("glow", "发光", ["光"]),
    FractalNoise => ("fractal_noise", "分形噪波", ["颜色"]),
    ScreenKeyer => ("screen_keyer", "专业抠像", ["抠像"]),
    MatteRefine => ("matte_refine", "遮罩精修", ["抠像"]),
    Echo => ("echo", "残影", ["时间"]),
    Arithmetic => ("arithmetic", "算术", ["通道"]),
    LeaveColor => ("leave_color", "保留颜色", ["颜色"]),
    ChangeToColor => ("change_to_color", "定向改色", ["颜色", "调色"]),
    BroadcastSafe => ("broadcast_safe", "广播安全", ["颜色"]),
    Choker => ("choker", "阻塞收缩", ["抠像"]),
    TestSignals => ("test_signals", "彩条与测试信号", ["生成器"]),
    ColorBalance => ("color_balance", "颜色平衡", ["颜色", "调色"]),
    Minimax => ("minimax", "最小/最大", ["通道"]),
    SpillSuppressor => ("spill_suppressor", "溢色抑制", ["抠像"]),
    ChannelBlur => ("channel_blur", "通道模糊", ["颜色", "模糊与锐化"]),
    Dent => ("dent", "凹痕", ["变形"]),
    Warp => ("warp", "弯曲", ["变形"]),
    GridWarp => ("grid_warp", "网格变形", ["变形"]),
    WireRemoval => ("wire_removal", "祛线", ["修复"]),
    Median => ("median", "中间值", ["颜色", "模糊与锐化"]),
    SelectiveColor => ("selective_color", "可选颜色", ["颜色", "调色"]),
    RoughenEdges => ("roughen_edges", "粗糙边缘", ["风格化"]),
    FourColorGradient => ("four_color_gradient", "四色渐变", ["生成器"]),
    EyedropperFill => ("eyedropper_fill", "吸管填充", ["生成器"]),
    Checkerboard => ("checkerboard", "棋盘", ["生成器"]),
    Grid => ("grid", "网格", ["生成器"]),
    CircleEllipse => ("circle_ellipse", "圆形与椭圆", ["生成器"]),
    Stroke => ("stroke", "轮廓描边", ["生成器"]),
    MaskPathStroke => ("mask_path_stroke", "蒙版路径描边", ["生成器"]),
    ContourLights => ("contour_lights", "勾画", ["生成器"]),
    Scribble => ("scribble", "涂写", ["生成器"]),
    WriteOn => ("write_on", "书写", ["生成器"]),
    RadioWaves => ("radio_waves", "无线电波", ["生成器"]),
    Fill => ("fill", "填充", ["生成器"]),
    Magnify => ("magnify", "放大", ["变形"]),
    DustScratches => ("dust_scratches", "蒙尘与划痕", ["修复"]),
    BezierWarp => ("bezier_warp", "贝塞尔曲线变形", ["变形"]),
    VrConverter => ("vr_converter", "VR 转换器", ["变形"]),
    VrRotateSphere => ("vr_rotate_sphere", "VR 旋转球面", ["变形"]),
    VrSphereToPlane => ("vr_sphere_to_plane", "VR 球面到平面", ["变形"]),
    VrProject2D => ("vr_project_2d", "VR 平面到球面", ["变形"]),
    HdrToneMapping => ("hdr_tone_mapping", "HDR 色调映射", ["颜色", "调色"]),
    CellPattern => ("cell_pattern", "单元格图案", ["生成器"]),
    Fractal => ("fractal", "分形", ["生成器"]),
    RemoveColorMatting => ("remove_color_matting", "移除颜色遮罩", ["通道"]),
    PhotoFilter => ("photo_filter", "照片滤镜", ["颜色"]),
    JpegDamage => ("jpeg_damage", "JPEG 损坏", ["胶片质感"]),
    PaletteMap => ("palette_map", "色光", ["颜色", "调色"]),
    KeyCleaner => ("key_cleaner", "键控清理", ["边缘修补"]),
    ChannelCombiner => ("channel_combiner", "通道合成器", ["通道"]),
    SetMatte => ("set_matte", "设置遮罩", ["通道"]),
    DisplacementMap => ("displacement_map", "置换图", ["变形"]),
    GrowBounds => ("grow_bounds", "范围扩散", ["通道"]),
    Smear => ("smear", "漩涡条纹", ["变形"]),
    Reshape => ("reshape", "改变形状", ["变形"]),
    DetailPreservingUpscale => ("detail_preserving_upscale", "超分放大", ["修复"]),
    Glass => ("glass", "玻璃", ["风格化"]),
    VideoCollage => ("video_collage", "视频拼贴", ["变换"]),
    BilateralBlur => ("bilateral_blur", "双向模糊", ["模糊与锐化"]),
    SmartBlur => ("smart_blur", "智能模糊", ["模糊与锐化"]),
    ChromaticAberrationRemoval => ("chromatic_aberration_removal", "色差校正", ["修复"]),
    Basic3D => ("basic_3d", "基本 3D", ["变换"]),
    CameraView => ("camera_view", "摄像机视图", ["变换"]),
    BlankingFill => ("blanking_fill", "遮幅填充", ["变换"]),
    TimeDisplacement => ("time_displacement", "时间置换", ["时间"]),
    PosterizeTime => ("posterize_time", "抽帧", ["时间"]),
    Timewarp => ("timewarp", "时间扭曲", ["时间"]),
    MotionDeblur => ("motion_deblur", "运动去模糊", ["颜色", "模糊与锐化"]),
    MotionBlur => ("motion_blur", "运动模糊", ["时间"]),
    ParticleSystem => ("particle_system", "粒子系统", ["生成器"]),
    Stabilizer => ("stabilizer", "画面稳定器", ["修复"]),
    Deinterlace => ("deinterlace", "去交错", ["修复"]),
    Watercolor => ("watercolor", "水彩", ["风格化"]),
    Scanlines => ("scanlines", "扫描线与老电视", ["胶片质感"]),
    Abstraction => ("abstraction", "抽象画", ["风格化"]),
    Cartoon => ("cartoon", "卡通", ["风格化"]),
    LightLeak => ("light_leak", "漏光", ["胶片质感"]),
    Highlight => ("highlight", "高光提取", ["光效"]),
    ColorDifferenceKey => ("color_difference_key", "颜色差值键", ["抠像"]),
    CineonConverter => ("cineon_converter", "对数转换", ["颜色"]),
    ChromaticAdaptation => ("chromatic_adaptation", "色度适应", ["颜色"]),
    StarBurst => ("star_burst", "星空", ["生成器"]),
    ColorSpaceTransform => ("color_space_transform", "色彩空间转换", ["颜色"]),
    AcesTransform => ("aces_transform", "ACES 转换", ["颜色"]),
    LightSweep => ("light_sweep", "扫光", ["光效"]),
    Strobe => ("strobe", "频闪", ["风格化"]),
    RadialShadow => ("radial_shadow", "径向阴影", ["光效"]),
    FilmLook => ("film_look", "胶片外观", ["风格化"]),
    ZoomBlur => ("zoom_blur", "缩放模糊", ["颜色", "模糊与锐化"]),
    PageTurn => ("page_turn", "翻页", ["变形"]),
    DifferenceMatte => ("difference_matte", "差值遮罩", ["抠像"]),
    Blend => ("blend", "混合", ["通道"]),
    CompoundArithmetic => ("compound_arithmetic", "复合运算", ["通道"]),
    Calculations => ("calculations", "计算", ["通道"]),
    SetChannels => ("set_channels", "设置通道", ["通道"]),
    AnaglyphStereo => ("anaglyph_stereo", "立体 3D", ["通道"]),
    Equalize => ("equalize", "均衡", ["颜色", "调色"]),
    AutoCorrect => ("auto_correct", "自动校正", ["颜色", "调色"]),
    PaintBucket => ("paint_bucket", "油漆桶", ["生成器"]),
    PixelBurst => ("pixel_burst", "像素爆散", ["粒子与模拟"]),
    SphereGrid => ("sphere_grid", "球阵", ["粒子与模拟"]),
    Plasma => ("plasma", "等离子", ["生成器"]),
    ObjectRemoval => ("object_removal", "物体移除", ["擦除物体"]),
    VectorBlur => ("vector_blur", "矢量模糊", ["模糊与锐化"]),
    LightRays => ("light_rays", "射光", ["光效"]),
    CameraLensBlur => ("camera_lens_blur", "景深模糊", ["模糊与锐化"]),
    AdvancedLightning => ("advanced_lightning", "高级闪电", ["光效"]),
    LightingEffects => ("lighting_effects", "光照效果", ["光效"]),
    Paint => ("paint", "绘画", ["风格化"]),
    Liquify => ("liquify", "液化", ["变形"]),
    FilmDamage => ("film_damage", "胶片损坏", ["胶片质感"]),
    CleanPlate => ("clean_plate", "清洁板", ["抠像"]),
    DeadPixelFixer => ("dead_pixel_fixer", "坏点修复", ["修复"]),
    OcioColorSpaceTransform => ("ocio_color_space_transform", "OCIO 色彩配置转换", ["颜色"]),
    ColorProfileConverter => ("color_profile_converter", "配置文件转换", ["颜色"]),
    CompoundBlur => ("compound_blur", "复合模糊", ["模糊与锐化"]),
    Texturize => ("texturize", "纹理化", ["风格化"]),
    PictureInPicture => ("picture_in_picture", "画中画", ["变换"]),
    Beam => ("beam", "光束", ["光效"]),
    InnerOuterKey => ("inner_outer_key", "内部/外部键", ["抠像"]),
    Shape => ("shape", "形状", ["生成器"]),
    SolidComposite => ("solid_composite", "固态层合成", ["通道"]),
    Denoise => ("denoise", "降噪", ["修复"]),
    Deflicker => ("deflicker", "去闪烁", ["颜色", "调色"]),
    SimpleWireRemoval => ("simple_wire_removal", "简易祛线", ["抠像"]),
    ColorCompressor => ("color_compressor", "色彩压缩", ["颜色", "调色"]),
    GamutMapping => ("gamut_mapping", "色域映射", ["颜色", "调色"]),
    IntegratedColor => ("integrated_color", "综合调色", ["颜色", "调色"]),
    EnvironmentMap => ("environment_map", "环境贴图", ["变形"]),
    SurfaceMap => ("surface_map", "曲面贴图", ["变形"]),
    DepthBlur => ("depth_blur", "深度模糊", ["模糊与锐化"]),
    WaveWorld => ("wave_world", "波形环境", ["粒子与模拟"]),
    Caustics => ("caustics", "焦散", ["粒子与模拟"]),
    CardField => ("card_field", "卡片动画", ["粒子与模拟"]),
    Shatter => ("shatter", "碎片", ["粒子与模拟"]),
    Foam => ("foam", "泡沫", ["粒子与模拟"]),
    PointTracker => ("point_tracker", "点跟踪", ["修复"]),
    PlanarTracker => ("planar_tracker", "平面跟踪", ["修复"]),
    RollingShutterRepair => ("rolling_shutter_repair", "果冻效应修复", ["修复"]),
    AutoReframe => ("auto_reframe", "自动改幅", ["变换"]),
    SphericalStabilizer => ("spherical_stabilizer", "球面稳定", ["修复"]),
    CameraTracker => ("camera_tracker", "3D 摄像机跟踪", ["修复"]),
    DepthMatte => ("depth_matte", "深度遮罩", ["通道"]),
    IdMatte => ("id_matte", "ID 遮罩", ["通道"]),
    FieldDepth => ("field_depth", "场深度", ["模糊与锐化"]),
    ChannelExtract => ("channel_extract", "3D 通道提取", ["通道"]),
    Fog3D => ("fog_3d", "雾 3D", ["通道"]),
    AmbientOcclusion => ("ambient_occlusion", "环境光遮蔽", ["通道"]),
    MultiIdMatte => ("multi_id_matte", "多对象 ID 遮罩", ["通道"]),
}

impl EffectType {
    /// Requires one media clip's original samples, timing and interpretation.
    /// Such effects have no unambiguous owner on a shared grade graph.
    pub const fn requires_clip_media(&self) -> bool {
        matches!(
            self,
            Self::Stabilizer
                | Self::PointTracker
                | Self::PlanarTracker
                | Self::RollingShutterRepair
                | Self::SphericalStabilizer
                | Self::CameraTracker
                | Self::AutoReframe
                | Self::DepthMatte
                | Self::IdMatte
                | Self::FieldDepth
                | Self::ChannelExtract
                | Self::TimeDisplacement
                | Self::Fog3D
                | Self::MultiIdMatte
                | Self::AmbientOcclusion
        )
    }

    /// Requires the editable contours of a title before pixel effects run.
    pub const fn requires_title_geometry(&self) -> bool {
        matches!(self, Self::VectorMotion)
    }

    /// Borrow the canonical definition key for lookup without allocating.
    pub fn as_key(&self) -> &str {
        self.metadata().key
    }

    /// Own the canonical definition key for persisted or retained state.
    pub fn key(&self) -> String {
        self.as_key().to_owned()
    }

    /// Fallback name when a registered definition is unavailable.
    pub fn display_name(&self) -> &str {
        self.metadata().label
    }

    /// Authoring library path, from the root to the final category.
    pub fn category_path(&self) -> Vec<&str> {
        self.metadata().category.to_vec()
    }

    /// Stable property namespace without the built-in registry prefix.
    pub fn property_namespace(&self) -> String {
        self.metadata().namespace.to_owned()
    }

    /// Build the compatibility path for a property in this effect's namespace.
    pub fn property_path(&self, parameter: &str) -> String {
        format!("effect.{}.{}", self.metadata().namespace, parameter)
    }

    /// Build the stable parameter identity owned by this effect definition.
    pub fn parameter_id(&self, parameter: &str) -> Result<ParameterId, ParameterIdError> {
        ParameterId::new(format!("mondrian.effect.{}.{}", self.as_key(), parameter))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn builtin_identities_are_unique_round_trips_in_both_namespaces_and_on_wire() {
        let mut keys = HashSet::new();
        for kind in EffectType::BUILTINS {
            assert!(keys.insert(kind.as_key()), "{kind:?}");
            assert_eq!(EffectType::from_key(kind.as_key()), *kind);
            assert_eq!(
                kind.as_key(),
                format!("builtin.{}", kind.property_namespace())
            );
            assert!(!kind.display_name().is_empty());
            assert!(!kind.category_path().is_empty());
            let wire = serde_json::to_value(kind).unwrap();
            assert_eq!(wire.as_str(), Some(format!("{kind:?}").as_str()));
            assert_eq!(serde_json::from_value::<EffectType>(wire).unwrap(), *kind);
        }
    }

    #[test]
    fn unknown_and_vendor_keys_remain_external() {
        for key in ["builtin.unknown_effect", "vendor.plugin.name", ""] {
            let kind = EffectType::from_key(key);
            assert_eq!(kind, EffectType::External(key.to_owned()));
            assert_eq!(kind.as_key(), key);
            assert_eq!(kind.property_namespace(), key);
            assert_eq!(kind.display_name(), key);
            assert_eq!(
                serde_json::to_value(kind).unwrap(),
                serde_json::json!({"Plugin": key})
            );
        }
    }
}
