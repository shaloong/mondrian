//! Stable render-operation identities. Authoring types and executable operations
//! are not one-to-one. A signature includes control values, a shape does not.
//! Preserve both historical number spaces, including gaps and retired versions.

use super::{hash_json_value, CustomEffectProcessorBinding, EffectRenderOp};
use std::hash::{Hash, Hasher};

// Explicit repr discriminants make duplicates in either column a compile error.
// The exhaustive match also rejects a new operation without an identity.
macro_rules! operation_tags {
    ($($op:ident => ($signature:literal, $shape:literal),)+) => {
        #[derive(Clone, Copy)]
        #[repr(u8)]
        pub(crate) enum SignatureTag { $($op = $signature,)+ }

        #[repr(u8)]
        enum ShapeTag { $($op = $shape,)+ }

        impl EffectRenderOp {
            const fn tags(&self) -> (SignatureTag, ShapeTag) {
                match self {
                    $(Self::$op { .. } => (SignatureTag::$op, ShapeTag::$op),)+
                }
            }
        }
    };
}

// (signature, shape), sorted by shape. ColorAdjust retired signature 0.
// The pre-merge Invert and Plasma values collided with ColorAdjust and
// GaussianBlurControlled. Their new signatures invalidate those stale entries.
operation_tags! {
    ColorAdjust => (21, 1),
    GaussianBlur => (1, 2),
    Sharpen => (2, 3),
    Vignette => (3, 4),
    ChromaticAberration => (4, 5),
    Grain => (5, 6),
    TemporalFrameBlend => (8, 7),
    Lut3D => (6, 8),
    Custom => (7, 9),
    Crop => (9, 10),
    WhiteBalance => (10, 11),
    Primaries => (11, 12),
    AscCdl => (12, 13),
    ColorCurves => (13, 14),
    Qualifier => (14, 15),
    MattePreview => (15, 16),
    GamutCompression => (16, 17),
    HighlightRecovery => (17, 18),
    HdrGrading => (18, 19),
    HueSaturationLightness => (19, 20),
    ChromaKey => (20, 21),
    Invert => (205, 22),
    BoxBlur => (22, 23),
    UnsharpMask => (23, 24),
    HueSaturation => (24, 25),
    BlackAndWhite => (25, 26),
    ShiftChannels => (26, 27),
    DirectionalBlur => (27, 28),
    ChannelMixer => (28, 29),
    DropShadow => (29, 30),
    FindEdges => (30, 31),
    Emboss => (31, 32),
    ColorEmboss => (32, 33),
    Threshold => (33, 34),
    Mosaic => (34, 35),
    Posterize => (35, 36),
    MotionTile => (36, 37),
    Kaleidoscope => (37, 38),
    Bevel => (38, 39),
    Scatter => (39, 40),
    BrushStrokes => (40, 41),
    Tint => (41, 42),
    Vibrance => (42, 43),
    Tritone => (43, 44),
    RadialBlur => (44, 45),
    Convolution => (45, 46),
    Offset => (46, 47),
    Twirl => (47, 48),
    Spherize => (48, 49),
    Noise => (49, 50),
    Mirror => (50, 51),
    PolarCoordinates => (51, 52),
    LensFlare => (52, 53),
    Bulge => (53, 54),
    Split => (54, 55),
    LinearColorKey => (55, 56),
    Extract => (56, 57),
    ColorOffset => (57, 58),
    LensDistortion => (58, 59),
    Flip => (59, 60),
    Ripple => (60, 61),
    WaveWarp => (61, 62),
    BrightnessContrast => (62, 63),
    Levels => (63, 64),
    Transform => (64, 65),
    CornerPin => (65, 66),
    TurbulentDisplace => (66, 67),
    Deband => (67, 68),
    Ramp => (68, 69),
    Glow => (69, 70),
    FractalNoise => (70, 71),
    Keylight => (71, 72),
    MatteRefine => (72, 73),
    Arithmetic => (73, 74),
    LeaveColor => (74, 75),
    BroadcastSafe => (75, 76),
    Choker => (76, 77),
    TestSignals => (77, 78),
    ColorBalance => (78, 79),
    Minimax => (79, 80),
    SpillSuppressor => (80, 81),
    ChannelBlur => (81, 82),
    Dent => (82, 83),
    ChangeToColor => (83, 84),
    Warp => (84, 85),
    GridWarp => (85, 86),
    WireRemoval => (86, 87),
    Median => (87, 88),
    FourColorGradient => (88, 89),
    SelectiveColor => (89, 90),
    RoughenEdges => (90, 91),
    EyedropperFill => (91, 92),
    Checkerboard => (92, 93),
    Grid => (93, 94),
    CircleEllipse => (94, 95),
    Stroke => (95, 96),
    Fill => (96, 97),
    DustScratches => (97, 98),
    Magnify => (98, 99),
    BezierWarp => (99, 100),
    VrRotateSphere => (100, 101),
    VrSphereToPlane => (101, 102),
    VrProject2D => (102, 103),
    HdrToneMapping => (103, 104),
    CellPattern => (104, 105),
    Fractal => (105, 106),
    RemoveColorMatting => (106, 107),
    PhotoFilter => (107, 108),
    JpegDamage => (108, 109),
    Colorama => (109, 110),
    KeyCleaner => (110, 111),
    ChannelCombiner => (111, 112),
    SmartBlur => (112, 113),
    DisplacementMap => (113, 114),
    ChromaticAberrationRemoval => (114, 115),
    Basic3D => (115, 116),
    CameraView => (116, 117),
    BlankingFill => (117, 118),
    GrowBounds => (118, 119),
    BilateralBlur => (119, 120),
    SetMatte => (120, 121),
    Smear => (121, 122),
    Reshape => (122, 123),
    DetailPreservingUpscale => (123, 124),
    Glass => (124, 125),
    VideoCollage => (125, 126),
    Deinterlace => (126, 127),
    Watercolor => (127, 128),
    Scanlines => (128, 129),
    Abstraction => (129, 130),
    LightLeak => (130, 131),
    Highlight => (131, 132),
    ColorDifferenceKey => (132, 133),
    CineonConverter => (133, 134),
    ChromaticAdaptation => (134, 135),
    StarBurst => (135, 136),
    ColorSpaceTransform => (136, 137),
    AcesTransform => (137, 138),
    LightSweep => (138, 139),
    Cartoon => (139, 140),
    Strobe => (140, 141),
    RadialShadow => (141, 142),
    FilmLook => (142, 143),
    ZoomBlur => (143, 144),
    PageTurn => (145, 145),
    DifferenceMatte => (146, 146),
    Blend => (147, 147),
    CompoundArithmetic => (148, 148),
    CompoundBlur => (149, 149),
    Texturize => (150, 150),
    Beam => (151, 151),
    PictureInPicture => (152, 152),
    InnerOuterKey => (153, 153),
    Shape => (154, 154),
    MaskPathStroke => (155, 155),
    TemporalGrain => (156, 156),
    SpatialGrain => (157, 157),
    TemporalFrameResample => (158, 158),
    ParticleSystem => (159, 159),
    StabilizationWarp => (160, 160),
    SolidComposite => (161, 161),
    Calculations => (162, 162),
    SetChannels => (163, 163),
    VectorBlur => (164, 164),
    LightRays => (165, 165),
    CameraLensBlur => (166, 166),
    AdvancedLightning => (167, 167),
    LightingEffects => (168, 168),
    Paint => (169, 169),
    FilmDamage => (170, 170),
    CleanPlate => (171, 171),
    DeadPixelFixer => (172, 172),
    OcioColorSpaceTransform => (173, 173),
    ColorProfileConverter => (174, 174),
    Liquify => (175, 175),
    AnaglyphStereo => (176, 176),
    Equalize => (177, 177),
    AutoCorrect => (178, 178),
    PaintBucket => (179, 179),
    PixelPolly => (180, 180),
    BallAction => (181, 181),
    Vegas => (182, 182),
    Plasma => (206, 183),
    GaussianBlurControlled => (183, 184),
    CropControlled => (185, 185),
    VignetteControlled => (186, 186),
    ExposureGrade => (187, 187),
    LumaKeyMatte => (188, 188),
    ChromaKeyWorkbook => (189, 189),
    WhiteBalanceWorkbook => (190, 190),
    Deflicker => (191, 191),
    SimpleWireRemoval => (192, 192),
    AutoCorrectTemporal => (193, 193),
    CircleEllipseV2 => (194, 194),
    PrismBlur => (195, 195),
    GamutLimiter => (196, 196),
    FilmGrain => (197, 197),
    ShadowHighlight => (198, 198),
    ColorCompressor => (199, 199),
    ShadowHighlightTemporal => (200, 200),
    GamutMapping => (201, 201),
    QualifierKeyer => (202, 202),
    ThreeWayColor => (203, 203),
    LumetriColor => (204, 204),
    SurfaceMap => (207, 205),
    DepthBlur => (208, 206),
    Caustics => (209, 207),
    CardDance => (210, 208),
    PointTrails => (211, 209),
    MotionWarp => (212, 210),
    DataMatte => (213, 211),
    FieldDepth => (214, 212),
    ChannelExtract => (215, 213),
    Fog3D => (216, 214),
    MultiIdMatte => (217, 215),
    MotionBlur => (218, 216),
    AmbientOcclusion => (219, 217),
    MotionDeblur => (220, 218),
    TimeDisplacement => (221, 219),
    VrConverter => (222, 220),
    EnvironmentMap => (223, 221),
    Shatter => (224, 222),
    Foam => (225, 223),
    WaveWorld => (226, 224),
    MotionInterpolate => (227, 225),
}

impl SignatureTag {
    pub(crate) fn write(self, state: &mut impl Hasher) {
        // Slot 6 belongs to legacy LUTs. The v2 wire signature is a string.
        if matches!(self, Self::Lut3D) {
            "mondrian.effect.render-op.lut-3d.v2".hash(state);
        } else {
            (self as u8).hash(state);
        }
    }
}

impl EffectRenderOp {
    pub(crate) const fn shape_tag(&self) -> u8 {
        self.tags().1 as u8
    }

    /// Stream the operation kind followed by only its semantic controls.
    pub fn hash_signature<H: std::hash::Hasher>(&self, state: &mut H) {
        self.tags().0.write(state);
        match self {
            EffectRenderOp::ColorAdjust {
                exposure,
                contrast,
                saturation,
                working_color_space,
            } => {
                exposure.to_bits().hash(state);
                contrast.to_bits().hash(state);
                saturation.to_bits().hash(state);
                working_color_space.hash(state);
            }
            EffectRenderOp::ExposureGrade { grade } => {
                let controls = grade.gpu_controls();
                (controls.channel_code as u8).hash(state);
                (controls.bypass_flag as u8).hash(state);
                for stage in [controls.master, controls.red, controls.green, controls.blue] {
                    for value in stage {
                        value.to_bits().hash(state);
                    }
                }
            }
            EffectRenderOp::WhiteBalance { grade } => {
                for value in grade.matrix().into_iter().flatten() {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::WhiteBalanceWorkbook { grade } => {
                grade.semantic_fingerprint().hash(state);
            }
            EffectRenderOp::Primaries { grade } => {
                for value in grade
                    .offset()
                    .into_iter()
                    .chain(grade.lift_delta())
                    .chain(grade.inverse_gamma())
                    .chain(grade.gain())
                {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::ThreeWayColor { grade } => {
                // COL-09 takes the next free pair after KEY-14's 202. The tag
                // byte is followed by the canonical 50-field control stream
                // (35 Stage A + 15 Stage B; Stage A bags carry neutral
                // defaults) and the working-space luminance coefficients.
                // Legacy Primaries keeps tag 11 and its untouched field stream.
                grade.hash_state(state);
            }
            EffectRenderOp::HdrGrading { grade } => {
                grade.semantic_fingerprint().hash(state);
            }
            EffectRenderOp::AscCdl { grade } => {
                for value in grade
                    .slope()
                    .into_iter()
                    .chain(grade.offset())
                    .chain(grade.power())
                    .chain([grade.saturation()])
                {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::GamutCompression { grade } => {
                grade.amount().to_bits().hash(state);
                grade.working_color_space().hash(state);
            }
            EffectRenderOp::GamutLimiter { grade } => {
                // CMT-08 additive v2 tag 196, the next free pair after STY-17's
                // 195. Only the three effective menu selections and the working
                // space are hashed; the inert legacy `amount` is deliberately
                // absent, and the resolved matrices are a deterministic function
                // of those choices.
                grade.hash_state(state);
            }
            EffectRenderOp::HighlightRecovery { grade } => {
                grade.threshold().to_bits().hash(state);
                grade.rolloff().to_bits().hash(state);
                grade.strength().to_bits().hash(state);
                for value in grade.luminance_coefficients() {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::ShadowHighlight { grade } => {
                grade.hash_static_controls(state);
            }
            EffectRenderOp::ShadowHighlightTemporal { grade, plan } => {
                // COL-14 Stage-B bounded temporal tag 200, the next free pair
                // after COL-23's 199. Tag, the Bool, all thirteen Floats
                // (eleven Stage-A plus temporal smoothing/scene detection) and
                // the working-space coefficients are followed by the resolved
                // plan's sample count and exact shifts.
                grade.temporal_hash_state(state);
                plan.hash_signature(state);
            }
            EffectRenderOp::ColorCompressor { grade } => {
                // COL-23 takes hash tag 199, the next free pair after COL-14's
                // 198. The tag byte is followed by exactly the six canonical
                // control bit patterns in schema order; there is no working
                // space, target-derived flag or legacy payload.
                grade.hash_state(state);
            }
            EffectRenderOp::GamutMapping { grade } => {
                // CMT-07 takes hash tag 201, the next free pair after COL-14
                // Stage B's 200. The tag byte is followed by the fourteen
                // canonical control values in schema order and the working
                // space; derived coefficients and matrices are not hashed.
                grade.hash_state(state);
            }
            EffectRenderOp::LumetriColor { grade } => {
                // COL-01 Stage A+B+C takes hash tag 204, the next free pair
                // after COL-09's 203. The tag byte is followed by the
                // thirty-six canonical controls in schema order (Bool bytes,
                // Look byte, Float and Color RGB bits) and the three
                // working-space luminance coefficients; derived values are not
                // hashed.
                grade.hash_state(state);
            }
            EffectRenderOp::ColorCurves { curves } => {
                curves.semantic_fingerprint().hash(state);
            }
            EffectRenderOp::HueSaturationLightness { grade } => {
                for value in grade.controls() {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::Qualifier { qualifier } => {
                qualifier.semantic_fingerprint().hash(state);
            }
            EffectRenderOp::QualifierKeyer { keyer } => {
                // KEY-14 Stage A/B keeps hash tag 202, the next free pair after
                // CMT-07 Gamut Mapping's 201. The tag byte is followed by the
                // SHA-256 fingerprint over all 41 fresh controls (including
                // both inert-at-zero Stage-B filters), samples and
                // working-space luminance coefficients. Legacy Qualifier keeps
                // tag 14 and its untouched fingerprint.
                keyer.semantic_fingerprint().hash(state);
            }
            EffectRenderOp::ChromaKey { keyer } => {
                for value in keyer.controls() {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::ChromaKeyWorkbook { keyer } => {
                keyer.semantic_fingerprint().hash(state);
            }
            EffectRenderOp::LumaKeyMatte { prepared } => {
                prepared.semantic_fingerprint().hash(state);
            }
            EffectRenderOp::MattePreview { invert } => {
                invert.hash(state);
            }
            EffectRenderOp::GaussianBlur { radius } => {
                radius.to_bits().hash(state);
            }
            EffectRenderOp::GaussianBlurControlled { grade } => {
                grade.hash_controls(state);
            }
            EffectRenderOp::CropControlled { grade } => {
                grade.hash_controls(state);
            }
            EffectRenderOp::Sharpen { amount } => {
                amount.to_bits().hash(state);
            }
            EffectRenderOp::Vignette { intensity, feather } => {
                intensity.to_bits().hash(state);
                feather.to_bits().hash(state);
            }
            EffectRenderOp::VignetteControlled { grade } => {
                grade.hash_controls(state);
            }
            EffectRenderOp::ChromaticAberration { amount } => {
                amount.to_bits().hash(state);
            }
            EffectRenderOp::PrismBlur { grade } => {
                // Additive v2 tag 195, the first free pair after GEN-09's 194.
                // All seven canonical effective controls are hashed in fixed
                // order; the inert legacy `amount` and frame dimensions are
                // deliberately absent (the Gaussian sigma is fixed in pixels).
                (*grade).hash_controls(state);
            }
            EffectRenderOp::Grain { amount } => {
                amount.to_bits().hash(state);
            }
            EffectRenderOp::FilmGrain { grade } => {
                // FLM-01 Stage A additive v2 tag 197, the first free pair after
                // CMT-08's 196. All 22 effective controls and the compiled
                // per-frame sample indices/weight are hashed; the inert legacy
                // amount and size are deliberately absent.
                grade.hash_controls(state);
            }
            EffectRenderOp::Invert { channels, blend_with_original } => {
                channels.hash(state);
                blend_with_original.to_bits().hash(state);
            }
            EffectRenderOp::BoxBlur { radius, iterations, direction, repeat_edge_pixels } => {
                radius.to_bits().hash(state);
                iterations.hash(state);
                direction.hash(state);
                u8::from(*repeat_edge_pixels).hash(state);
            }
            EffectRenderOp::BlackAndWhite { grade } => {
                for value in grade.gpu_controls() {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::FindEdges { grade } => {
                grade.blend_with_original().to_bits().hash(state);
                u8::from(grade.invert()).hash(state);
            }
            EffectRenderOp::Posterize { grade } => {
                grade.levels().hash(state);
            }
            EffectRenderOp::Scatter { grade } => {
                grade.amount_pixels().to_bits().hash(state);
                grade.copies().hash(state);
                grade.randomness().to_bits().hash(state);
            }
            EffectRenderOp::BrushStrokes { grade } => {
                grade.angle_degrees().to_bits().hash(state);
                grade.size().to_bits().hash(state);
                grade.length().to_bits().hash(state);
                grade.density().to_bits().hash(state);
                grade.randomness().to_bits().hash(state);
                grade.surface().hash(state);
                grade.blend_with_original().to_bits().hash(state);
            }
            EffectRenderOp::Bevel { grade } => {
                grade.thickness().to_bits().hash(state);
                grade.angle_degrees().to_bits().hash(state);
                for value in grade.light_color() {
                    value.to_bits().hash(state);
                }
                grade.intensity().to_bits().hash(state);
            }
            EffectRenderOp::Kaleidoscope { grade } => {
                for value in grade.center() {
                    value.to_bits().hash(state);
                }
                grade.size_percent().to_bits().hash(state);
                grade.mirroring().hash(state);
                grade.rotation_degrees().to_bits().hash(state);
                u8::from(grade.floating_center()).hash(state);
            }
            EffectRenderOp::MotionTile { grade } => {
                for value in grade.center() {
                    value.to_bits().hash(state);
                }
                for value in [
                    grade.tile_width_percent(),
                    grade.tile_height_percent(),
                    grade.output_width_percent(),
                    grade.output_height_percent(),
                    grade.phase(),
                    grade.horizontal_phase(),
                ] {
                    value.to_bits().hash(state);
                }
                u8::from(grade.mirror_edges()).hash(state);
            }
            EffectRenderOp::Mosaic { grade } => {
                grade.horizontal().hash(state);
                grade.vertical().hash(state);
                u8::from(grade.sharp_colors()).hash(state);
            }
            EffectRenderOp::Threshold { grade } => {
                grade.level().to_bits().hash(state);
                for value in grade.luminance_coefficients() {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::Tint { grade } => {
                for value in grade.black() {
                    value.to_bits().hash(state);
                }
                for value in grade.white() {
                    value.to_bits().hash(state);
                }
                grade.amount().to_bits().hash(state);
                for value in grade.luminance_coefficients() {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::Vibrance { grade } => {
                grade.vibrance().to_bits().hash(state);
                grade.saturation().to_bits().hash(state);
                for value in grade.luminance_coefficients() {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::Tritone { grade } => {
                for value in grade.shadows() {
                    value.to_bits().hash(state);
                }
                for value in grade.midtones() {
                    value.to_bits().hash(state);
                }
                for value in grade.highlights() {
                    value.to_bits().hash(state);
                }
                grade.blend_with_original().to_bits().hash(state);
                for value in grade.luminance_coefficients() {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::RadialBlur { grade } => {
                grade.amount().to_bits().hash(state);
                for value in grade.centre() {
                    value.to_bits().hash(state);
                }
                grade.mode().as_u8().hash(state);
                grade.antialiasing().hash(state);
                grade.seed().hash(state);
                grade.reference_grid().hash(state);
            }
            EffectRenderOp::Mirror { grade } => {
                grade.angle_degrees().to_bits().hash(state);
                for value in grade.centre() {
                    value.to_bits().hash(state);
                }
                grade.reference_grid().hash(state);
            }
            EffectRenderOp::Convolution { grade } => {
                for value in grade.kernel() {
                    value.to_bits().hash(state);
                }
                grade.absolute_values().hash(state);
                grade.blend_with_original().to_bits().hash(state);
            }
            EffectRenderOp::Split { grade } => {
                if grade.geometry() != crate::split::Geometry::Legacy {
                    grade.geometry().hash(state);
                }
                let (params, extra) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                extra.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::ColorOffset { grade } => {
                for phase in grade.phases() {
                    phase.to_bits().hash(state);
                }
                grade.overflow().as_u32().hash(state);
                if grade.sampling() != crate::color_offset::Sampling::Legacy {
                    grade.sampling().hash(state);
                }
            }
            EffectRenderOp::Extract { grade } => {
                let (params, color, extra) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                color.map(f32::to_bits).hash(state);
                extra.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::LinearColorKey { grade } => {
                let (params, extra) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                extra.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::Bulge { grade } => {
                let (params, extra) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                extra.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::Flip { grade } => {
                let (params, extra) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                extra.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::Ripple { grade } => {
                let (params, extra) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                extra.map(f32::to_bits).hash(state);
                if let Some(grid) = grade.reference_grid() {
                    grid.hash(state);
                }
            }
            EffectRenderOp::WaveWarp { grade } => grade.hash_signature(state),
            EffectRenderOp::BrightnessContrast { grade } => {
                let (params, extra) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                extra.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::Levels { grade } => {
                let (params, extra) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                extra.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::Transform { grade } => {
                let (anchor_x, anchor_y) = (grade.anchor()[0], grade.anchor()[1]);
                let (position_x, position_y) = (grade.position()[0], grade.position()[1]);
                [
                    anchor_x,
                    anchor_y,
                    position_x,
                    position_y,
                    grade.uniform_scale(),
                    grade.scale_width(),
                    grade.scale_height(),
                    grade.skew_degrees(),
                    grade.skew_axis_degrees(),
                    grade.rotation_degrees(),
                    grade.opacity_percent(),
                    grade.shutter_angle_degrees(),
                ]
                .map(f32::to_bits)
                .hash(state);
                grade.use_composition_shutter().hash(state);
                grade.sampling().as_u32().hash(state);
            }
            EffectRenderOp::StabilizationWarp { warp } => {
                warp.gpu_controls().map(f32::to_bits).hash(state);
                warp.source().hash(state);
            }
            EffectRenderOp::CornerPin { grade } => {
                grade.corners().map(|corner| corner.map(f32::to_bits)).hash(state);
            }
            EffectRenderOp::TurbulentDisplace { grade } => {
                let (params, extra, aces) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                extra.map(f32::to_bits).hash(state);
                aces.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::Deband { grade } => {
                let (params, extra) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                extra.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::Ramp { grade } => {
                let (params, color, extra0, extra1) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                color.map(f32::to_bits).hash(state);
                extra0.map(f32::to_bits).hash(state);
                extra1.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::Glow { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::FractalNoise { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::Keylight { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::MatteRefine { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::Arithmetic { grade } => {
                let (params, extra0) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                extra0.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::LeaveColor { grade } => {
                let (params, color) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                color.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::ChangeToColor { grade } => {
                let (params, color) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                color.map(f32::to_bits).hash(state);
                grade.gpu_source().map(f32::to_bits).hash(state);
                grade.gpu_view().to_bits().hash(state);
            }
            EffectRenderOp::BroadcastSafe { grade } => {
                let (params, extra0) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                extra0.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::HdrToneMapping { grade } => {
                let (params, extra0) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                extra0.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::Choker { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::TestSignals { grade } => {
                let (params, extra0) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                extra0.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::ColorBalance { grade } => {
                let (params, color, extra0) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                color.map(f32::to_bits).hash(state);
                extra0.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::Minimax { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::SpillSuppressor { grade } => {
                let (params, color, extra0) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                color.map(f32::to_bits).hash(state);
                extra0.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::ChannelBlur { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::Median { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::SelectiveColor { grade } => {
                let (deltas, method) = grade.gpu_controls();
                deltas.map(|row| row.map(f32::to_bits)).hash(state);
                method.hash(state);
            }
            EffectRenderOp::RoughenEdges { grade } => {
                let (params, extra, extra1) = grade.gpu_controls();
                for cell in [params, extra, extra1, grade.aces_controls()] {
                    cell.map(f32::to_bits).hash(state);
                }
            }
            EffectRenderOp::EyedropperFill { grade } => {
                grade.sample().map(f32::to_bits).hash(state);
                grade.radius().to_bits().hash(state);
                grade.mode().as_u32().hash(state);
                grade.preserve_alpha().hash(state);
                grade.blend_with_original().to_bits().hash(state);
                grade.luminance_coefficients().map(f32::to_bits).hash(state);
                if let Some(grid) = grade.reference_grid() {
                    grid.hash(state);
                }
            }
            EffectRenderOp::Checkerboard { grade } => {
                let (params, color, extra0) = grade.gpu_controls();
                for cell in [params, color, extra0] {
                    cell.map(f32::to_bits).hash(state);
                }
                // `size_from` and `blend_mode` live in the uniform header, not
                // in `gpu_controls`, so the effect cache has to see them here.
                grade.size_from().index().hash(state);
                grade.blend_mode().hash(state);
            }
            EffectRenderOp::CellPattern { grade } => {
                let (params, color, extra0, _extra1) = grade.gpu_controls();
                for cell in [params, color, extra0] {
                    cell.map(f32::to_bits).hash(state);
                }
                // The cell type, overflow mode and the three flags live in the
                // uniform header, not in `gpu_controls`, so the effect cache has
                // to see them here.
                grade.pattern().index().hash(state);
                grade.overflow().index().hash(state);
                grade.invert().hash(state);
                grade.tiling().hash(state);
                grade.cycle_evolution().hash(state);
            }
            EffectRenderOp::Fractal { grade } => {
                // The set, equation and effective iteration count live in the
                // uniform header and are therefore hashed explicitly here.
                grade.set_choice().index().hash(state);
                grade.equation().index().hash(state);
                grade.effective_iterations().hash(state);
                let (params, color, extra0, extra1, extra2) = grade.gpu_controls();
                for value in
                    params.into_iter().chain(color).chain(extra0).chain(extra1).chain(extra2)
                {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::Grid { grade } => {
                let (params, color, extra0, extra1) = grade.gpu_controls();
                for cell in [params, color, extra0, extra1] {
                    cell.map(f32::to_bits).hash(state);
                }
                // `size_from`, `blend_mode` and `invert` live in the uniform
                // header, not in `gpu_controls`, so the effect cache has to
                // see them here.
                grade.size_from().index().hash(state);
                grade.blend_mode().hash(state);
                grade.invert().hash(state);
            }
            EffectRenderOp::CircleEllipse { grade } => {
                let (params, color, extra0, extra1) = grade.gpu_controls();
                for cell in [params, color, extra0, extra1] {
                    cell.map(f32::to_bits).hash(state);
                }
                // `blend_mode` and `invert` live in the uniform header, not in
                // `gpu_controls`, so the effect cache has to see them here.
                grade.blend_mode().hash(state);
                grade.invert().hash(state);
            }
            EffectRenderOp::CircleEllipseV2 { grade } => {
                // The v2 dialect starts at tag 194; the legacy circle keeps
                // its frozen 94. The tag was 193 in the pre-COL-18 design and
                // moved to the next free value when temporal Auto Correct
                // claimed 193.
                let (params, color, extra0, _) = grade.gpu_controls();
                for cell in [params, color, extra0] {
                    for value in cell {
                        value.to_bits().hash(state);
                    }
                }
                // `blend_mode`, `edge_mode` and `invert` live in the uniform
                // header, not in `gpu_controls`, so the effect cache has to
                // see them here. The constructor canonicalises the inactive
                // context slider in `none` to zero before this point.
                grade.blend_mode().hash(state);
                grade.edge_mode().index().hash(state);
                grade.invert().hash(state);
            }
            EffectRenderOp::Stroke { grade } => {
                let (control, color, geometry) = grade.gpu_controls();
                control.hash(state);
                for cell in [color, geometry] {
                    cell.map(f32::to_bits).hash(state);
                }
            }
            EffectRenderOp::ParticleSystem { particles, blend } => {
                blend.hash(state);
                particles.len().hash(state);
                for particle in &**particles {
                    particle.hash_signature(state);
                }
            }
            EffectRenderOp::MaskPathStroke { geometry } => {
                geometry.hash_signature(state);
            }
            EffectRenderOp::Vegas { grade, masks } => {
                grade.hash_signature(state);
                // Mask geometry frames only describe the path source: ghost,
                // expansion, feather and opacity never reach this list. Their
                // authored geometry must still change graph identity, so the
                // resolved shapes are hashed by variant and bit pattern.
                masks.len().hash(state);
                for mask in &**masks {
                    crate::graph::shape_variant_hash(mask, state);
                }
            }
            EffectRenderOp::Fill { grade } => {
                let (params, color) = grade.gpu_controls();
                for cell in [params, color] {
                    cell.map(f32::to_bits).hash(state);
                }
                // `invert` lives in the uniform header, not in `gpu_controls`,
                // so the effect cache has to see it here.
                grade.invert().hash(state);
            }
            EffectRenderOp::DustScratches { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::KeyCleaner { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::FourColorGradient { grade } => {
                let (params, color, extra0, extra1, extra2, extra3) = grade.gpu_controls();
                for cell in [params, color, extra0, extra1, extra2, extra3] {
                    cell.map(f32::to_bits).hash(state);
                }
            }
            EffectRenderOp::LensDistortion { grade } => {
                let (params, _) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                grade.direction().as_u32().hash(state);
                grade.resize().as_u32().hash(state);
                grade.samples_per_axis().hash(state);
                grade.reference_grid().hash(state);
            }
            EffectRenderOp::LensFlare { grade } => {
                let (params, extra) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                extra.map(f32::to_bits).hash(state);
                grade.reference_grid().hash(state);
            }
            EffectRenderOp::PolarCoordinates { grade } => {
                for value in grade.gpu_controls() {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::Offset { grade } => {
                if let Some(grid) = grade.reference_grid() {
                    grid.hash(state);
                }
                for value in grade.gpu_controls() {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::Twirl { grade } => {
                for value in grade.centre() {
                    value.to_bits().hash(state);
                }
                grade.radius_percent().to_bits().hash(state);
                grade.angle_degrees().to_bits().hash(state);
                grade.reference_grid().hash(state);
            }
            EffectRenderOp::Noise { grade } => {
                for value in grade.gpu_controls() {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::Spherize { grade } => {
                for value in grade.gpu_controls() {
                    value.to_bits().hash(state);
                }
                grade.reference_grid().hash(state);
            }
            EffectRenderOp::Magnify { grade } => {
                if let Some(grid) = grade.reference_grid() {
                    grid.hash(state);
                }
                let (params, extra, aces, extra1) = grade.gpu_controls();
                for value in params.into_iter().chain(extra).chain(aces).chain(extra1) {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::Dent { grade } => {
                let (params, extra) = grade.gpu_controls();
                for value in params.into_iter().chain(extra) {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::Warp { grade } => {
                let (params, extra) = grade.gpu_controls();
                for value in params.into_iter().chain(extra) {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::GridWarp { grade } => {
                grade.columns().hash(state);
                grade.rows().hash(state);
                grade.quality().hash(state);
            }
            EffectRenderOp::BezierWarp { grade } => {
                for cell in grade.gpu_controls().0 {
                    cell.map(f32::to_bits).hash(state);
                }
                grade.quality().hash(state);
            }
            EffectRenderOp::VrRotateSphere { grade } => {
                let (params, extra, aces, extra1) = grade.gpu_controls();
                for value in params.into_iter().chain(extra).chain(aces).chain(extra1) {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::VrSphereToPlane { grade } => {
                let (params, extra, aces, extra1) = grade.gpu_controls();
                for value in params.into_iter().chain(extra).chain(aces).chain(extra1) {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::VrProject2D { grade } => {
                let (params, extra, aces, extra1) = grade.gpu_controls();
                for value in params.into_iter().chain(extra).chain(aces).chain(extra1) {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::WireRemoval { grade } => {
                let (params, extra) = grade.gpu_controls();
                for value in params.into_iter().chain(extra) {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::ColorEmboss { grade } => {
                for value in grade.gpu_controls() {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::Emboss { grade } => {
                for value in grade.gpu_controls() {
                    value.to_bits().hash(state);
                }
                for value in grade.luminance_coefficients() {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::DropShadow { grade } => {
                for value in grade.color() {
                    value.to_bits().hash(state);
                }
                grade.opacity().to_bits().hash(state);
                grade.direction_degrees().to_bits().hash(state);
                grade.distance().to_bits().hash(state);
                grade.softness().to_bits().hash(state);
                u8::from(grade.shadow_only()).hash(state);
            }
            EffectRenderOp::ChannelMixer { grade } => {
                for value in grade.weights() {
                    value.to_bits().hash(state);
                }
                u8::from(grade.monochrome()).hash(state);
            }
            EffectRenderOp::DirectionalBlur { length, direction_degrees } => {
                length.to_bits().hash(state);
                crate::directional_blur::line_angle(*direction_degrees).to_bits().hash(state);
            }
            EffectRenderOp::ShiftChannels { grade } => {
                grade.packed_sources().hash(state);
                for value in grade.luminance_coefficients() {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::HueSaturation { grade } => {
                grade.band().key().hash(state);
                for value in grade.author_controls() {
                    value.to_bits().hash(state);
                }
            }
            EffectRenderOp::UnsharpMask { gain, radius, threshold } => {
                gain.to_bits().hash(state);
                radius.to_bits().hash(state);
                threshold.to_bits().hash(state);
            }
            EffectRenderOp::Crop { left, top, right, bottom } => {
                left.to_bits().hash(state);
                top.to_bits().hash(state);
                right.to_bits().hash(state);
                bottom.to_bits().hash(state);
            }
            EffectRenderOp::TemporalFrameBlend { sample_offset, mix } => {
                sample_offset.hash(state);
                mix.to_bits().hash(state);
            }
            EffectRenderOp::TemporalFrameResample { first, following, weight } => {
                first.hash(state);
                following.hash(state);
                weight.to_bits().hash(state);
            }
            EffectRenderOp::TemporalGrain { grade } => {
                grade.hash_controls(state);
            }
            EffectRenderOp::MotionBlur { grade } => grade.hash_controls(state),
            EffectRenderOp::MotionDeblur { grade } => grade.hash_controls(state),
            EffectRenderOp::MotionInterpolate { grade } => grade.hash_controls(state),
            EffectRenderOp::Deflicker { grade } => {
                grade.semantic_fingerprint().hash(state);
            }
            EffectRenderOp::SimpleWireRemoval { grade, frame_shift } => {
                grade.semantic_fingerprint(*frame_shift).hash(state);
            }
            EffectRenderOp::SpatialGrain { grade } => {
                grade.hash_controls(state);
            }
            EffectRenderOp::RemoveColorMatting { grade } => {
                // Every channel of the authored color, alpha included, so two
                // grades that differ in a value the author can see never share
                // a cache entry.
                grade.background_color().map(f32::to_bits).hash(state);
                // The switch is a uniform header flag rather than part of the
                // color payload, so the cache has to see it separately.
                grade.clip().hash(state);
            }
            EffectRenderOp::PhotoFilter { grade } => {
                // The gain is a pure function of the colour and the density, so
                // hashing it as well would only make the signature more fragile.
                grade.colour().map(f32::to_bits).hash(state);
                grade.density().to_bits().hash(state);
                // The switch is a uniform header flag rather than part of the
                // color payload, so the cache has to see it separately.
                grade.preserve_luminosity().hash(state);
            }
            EffectRenderOp::JpegDamage { grade } => {
                // The five fields are packed into the three uniform cells, so
                // the cache has to see all of them; the phase grid and the
                // derived steps are pure functions of these.
                grade.quality().to_bits().hash(state);
                grade.resolution().to_bits().hash(state);
                grade.macroblock_aspect().to_bits().hash(state);
                grade.frequency_scale().to_bits().hash(state);
                grade.scaling_component().index().hash(state);
            }
            EffectRenderOp::Colorama { grade } => {
                // All nineteen authored controls reach the kernel; none is a
                // pure function of another, so the cache sees every one.
                grade.get_phase_from().index().hash(state);
                grade.add_phase().to_bits().hash(state);
                grade.add_phase_from().index().hash(state);
                grade.add_mode().index().hash(state);
                grade.phase_shift().to_bits().hash(state);
                grade.preset_palette().index().hash(state);
                grade.cycle_repetitions().to_bits().hash(state);
                grade.interpolate().hash(state);
                grade.modify().index().hash(state);
                grade.modify_alpha().to_bits().hash(state);
                grade.change_empty_pixels().to_bits().hash(state);
                grade.matching_color().map(f32::to_bits).hash(state);
                grade.matching_tolerance().to_bits().hash(state);
                grade.matching_softness().to_bits().hash(state);
                grade.matching_mode().index().hash(state);
                grade.mask_layer().to_bits().hash(state);
                grade.mask_mode().index().hash(state);
                grade.composite_on_layer().to_bits().hash(state);
                grade.blend_with_original().to_bits().hash(state);
            }
            EffectRenderOp::ChannelCombiner { grade } => {
                // The normalized slots, the derived pair, inversion, the solid
                // alpha and the colour-space weights all reach the kernel.
                grade.hash(state);
            }
            EffectRenderOp::BilateralBlur { grade } => {
                grade.hash_signature(state);
            }
            EffectRenderOp::SmartBlur { grade } => {
                // Radius, threshold and mode all change the kernel weights, so
                // they are hashed as raw bits rather than as a rounded packing.
                grade.hash_state(state);
            }
            EffectRenderOp::Deinterlace { grade } => {
                // The softness alone selects the tap count, so its raw bits are
                // the whole identity of the kernel.
                grade.hash_state(state);
            }
            EffectRenderOp::Abstraction { grade } => {
                // The blur window, the quantisation grid and the edge map
                // all read the authored values, so the grade hashes them all.
                grade.hash_state(state);
            }
            EffectRenderOp::Cartoon { grade } => {
                // The shade grid, the ink edges and the render mode all read
                // the authored values, so the grade hashes them all.
                grade.hash_state(state);
            }
            EffectRenderOp::ColorDifferenceKey { grade } => {
                // The key colour, the two partial mattes and the mask levels
                // all read the authored values, so the grade hashes them all.
                grade.hash_state(state);
            }
            EffectRenderOp::ChromaticAdaptation { grade } => {
                // The transform, both white points and the transfer function all
                // read the authored values, so the grade hashes them all.
                grade.hash_state(state);
            }
            EffectRenderOp::StarBurst { grade } => {
                // The lattice, the star shape and the blend all read the authored
                // values, so the grade hashes them all.
                grade.hash_state(state);
            }
            EffectRenderOp::ColorSpaceTransform { grade } => {
                // Every space, transfer function and mapping setting changes the
                // pixels, so the grade hashes the whole configuration.
                grade.hash_state(state);
            }
            EffectRenderOp::AcesTransform { grade } => {
                // Every ACES version, transform, exposure and tone control
                // changes the pixels, so the grade hashes the whole
                // configuration.
                grade.hash_state(state);
            }
            EffectRenderOp::LightSweep { grade } => {
                // Every beam control and reception mode changes the pixels,
                // so the grade hashes the whole configuration.
                grade.hash_state(state);
            }
            EffectRenderOp::Strobe { grade } => {
                // Every flash control, the mode and the operator change the
                // pixels, so the grade hashes the whole configuration.
                grade.hash_state(state);
            }
            EffectRenderOp::RadialShadow { grade } => {
                // The light, the projection distance, the softness and the
                // render mode all read the authored values, so the grade
                // hashes every one of them.
                grade.hash_state(state);
            }
            EffectRenderOp::FilmLook { grade } => {
                // The stock, the strengths, the tint, the contrast and the
                // per-frame grain seed all read the authored values, so the
                // grade hashes every one of them.
                grade.hash_state(state);
            }
            EffectRenderOp::ZoomBlur { grade } => {
                // The smoothing, the zoom amount, the blur type, the centre,
                // the quality and the border rule all read the authored
                // values, so the grade hashes every one of them.
                grade.hash_state(state);
            }
            EffectRenderOp::PageTurn { grade } => {
                // The controls, the fold, the light, the render mode, the back
                // page and the paper colour all read the authored values, so
                // the grade hashes every one of them.
                grade.hash_state(state);
            }
            EffectRenderOp::DifferenceMatte { grade } => {
                // The layer slot, the size mode, the tolerance, the softness
                // and the blur all reach the GPU through the packed controls,
                // so the hash covers the whole packing.
                let (params, extra) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                extra.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::Blend { grade } => {
                // The layer slot, the mode, the mix with the original and the
                // size mode all read the authored values, so the grade hashes
                // every one of them.
                grade.hash_state(state);
            }
            EffectRenderOp::SetChannels { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::AnaglyphStereo { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::CleanPlate { grade } => {
                grade.hash(state);
            }
            EffectRenderOp::DeadPixelFixer { grade } => {
                grade.hash(state);
            }
            EffectRenderOp::OcioColorSpaceTransform { route } => {
                route.hash(state);
            }
            EffectRenderOp::ColorProfileConverter { lut, sqrt_input } => {
                lut.semantic_fingerprint().hash(state);
                sqrt_input.hash(state);
            }
            EffectRenderOp::Calculations { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::CompoundArithmetic { grade } => {
                // The layer slot, the operator, the channel set, the overflow
                // rule, the fit and the mix all read the authored values, so
                // the grade hashes every one of them.
                grade.hash_state(state);
            }
            EffectRenderOp::CompoundBlur { grade } => {
                // The layer slot, the largest radius, the size mode and the
                // invert flag all read the authored values, so the grade hashes
                // every one of them.
                grade.hash_state(state);
            }
            EffectRenderOp::Texturize { grade } => {
                // The layer slot, the light direction, the contrast and the
                // placement all read the authored values, so the grade hashes
                // every one of them.
                grade.hash_state(state);
            }
            EffectRenderOp::PictureInPicture { grade } => {
                // All thirty-five controls change the pixels, so the grade hashes
                // every one of them.
                grade.hash_state(state);
            }
            EffectRenderOp::Beam { grade } => {
                // Every endpoint, thickness, falloff and tint control changes
                // the pixels, so the grade hashes the whole configuration.
                grade.hash_state(state);
            }
            EffectRenderOp::InnerOuterKey { grade } => {
                // All nine controls, including both authored points, change the
                // pixels, so the grade hashes every one of them.
                grade.hash_state(state);
            }
            EffectRenderOp::SolidComposite { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::Shape { grade } => {
                // Every geometry, colour and boolean control changes the pixels,
                // so the grade hashes the whole configuration.
                grade.hash_state(state);
            }
            EffectRenderOp::CineonConverter { grade } => {
                // The direction, the four points, the gamma and the highlight
                // roll-off all read the authored values, so the grade hashes
                // them all.
                grade.hash_state(state);
            }
            EffectRenderOp::Highlight { grade } => {
                // The threshold window, the streak ray and the merge controls
                // all read the authored values, so the grade hashes them all.
                grade.hash_state(state);
            }
            EffectRenderOp::LightLeak { grade } => {
                // The streak geometry, the tint and the flicker all read the
                // authored values, so the grade hashes every one of them.
                grade.hash_state(state);
            }
            EffectRenderOp::Scanlines { grade } => {
                // The band pattern is a pure function of the whole authored
                // configuration, so the grade hashes every value it carries.
                grade.hash_state(state);
            }
            EffectRenderOp::Watercolor { grade } => {
                // The channel tag and the raw smoothness bits select the
                // guide, the window and the blend, so both are hashed.
                grade.hash_state(state);
            }
            EffectRenderOp::SetMatte { grade } => {
                grade.hash(state);
            }
            EffectRenderOp::DisplacementMap { grade } => {
                let (params, extra) = grade.gpu_controls();
                params.map(f32::to_bits).hash(state);
                extra.map(f32::to_bits).hash(state);
            }
            EffectRenderOp::ChromaticAberrationRemoval { grade } => {
                grade.lateral().to_bits().hash(state);
                grade.longitudinal().to_bits().hash(state);
                grade.edge_scale().to_bits().hash(state);
                grade.centre().map(f32::to_bits).hash(state);
            }
            EffectRenderOp::Basic3D { grade } => {
                grade.authored_values().map(f32::to_bits).hash(state);
            }
            EffectRenderOp::CameraView { grade } => {
                grade.authored_values().map(f32::to_bits).hash(state);
            }
            EffectRenderOp::BlankingFill { grade } => {
                grade.hash_controls(state);
            }
            EffectRenderOp::GrowBounds { grade } => {
                grade.hash(state);
            }
            EffectRenderOp::Smear { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::Reshape { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::DetailPreservingUpscale { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::VectorBlur { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::LightRays { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::CameraLensBlur { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::DepthBlur { grade } => grade.0.hash_state(state),
            EffectRenderOp::AdvancedLightning { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::EnvironmentMap { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::SurfaceMap { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::LightingEffects { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::Paint { grade } => {
                grade.hash(state);
            }
            EffectRenderOp::Liquify { grade } => {
                grade.hash(state);
            }
            EffectRenderOp::FilmDamage { grade } => {
                grade.hash_state(state);
            }
            EffectRenderOp::Glass { grade, lighting, projection } => {
                grade.hash_state(state);
                lighting.is_some().hash(state);
                if let Some(lighting) = lighting {
                    lighting.hash_state(state);
                }
                projection.is_some().hash(state);
                if let Some(projection) = projection {
                    projection.hash_state(state);
                }
            }
            EffectRenderOp::Caustics { grade } => grade.hash_state(state),
            EffectRenderOp::CardDance { grade } => grade.hash_state(state),
            EffectRenderOp::Shatter { grade } => grade.hash_state(state),
            EffectRenderOp::Foam { grade } => grade.hash_state(state),
            EffectRenderOp::PointTrails { grade } => grade.hash_state(state),
            EffectRenderOp::MotionWarp { grade } => grade.hash_state(state),
            EffectRenderOp::MultiIdMatte { grade, .. } => grade.hash(state),
            EffectRenderOp::DataMatte { grade } => grade.hash(state),
            EffectRenderOp::ChannelExtract { grade } => grade.hash(state),
            EffectRenderOp::AmbientOcclusion { grade } => grade.hash(state),
            EffectRenderOp::TimeDisplacement { grade } => grade.hash(state),
            EffectRenderOp::VrConverter { grade } => grade.hash(state),
            EffectRenderOp::WaveWorld { grade } => grade.hash(state),
            EffectRenderOp::Fog3D { grade } => grade.hash(state),
            EffectRenderOp::FieldDepth { grade } => grade.hash(state),
            EffectRenderOp::VideoCollage { grade } => {
                grade.hash_signature(state);
            }
            EffectRenderOp::Lut3D { lut, intensity, options } => {
                lut.semantic_fingerprint().hash(state);
                intensity.to_bits().hash(state);
                options.hash_semantics(state);
            }
            EffectRenderOp::Equalize { grade } => {
                grade.hash_signature(state);
            }
            EffectRenderOp::AutoCorrect { grade } => {
                grade.hash_signature(state);
            }
            EffectRenderOp::AutoCorrectTemporal { grade, plan } => {
                grade.hash_signature(state);
                plan.hash_signature(state);
            }
            EffectRenderOp::PaintBucket { grade } => {
                grade.hash_signature(state);
            }
            EffectRenderOp::PixelPolly { grade } => {
                grade.hash_signature(state);
            }
            EffectRenderOp::BallAction { grade } => {
                grade.hash_signature(state);
            }
            EffectRenderOp::Plasma { grade } => {
                grade.hash_signature(state);
            }
            EffectRenderOp::Custom { key, params, cache_key, cache_policy, processor } => {
                key.hash(state);
                processor.as_ref().map(CustomEffectProcessorBinding::revision).hash(state);
                processor.as_ref().map(CustomEffectProcessorBinding::alpha_contract).hash(state);
                processor
                    .as_ref()
                    .map(CustomEffectProcessorBinding::image_scale_requirement)
                    .hash(state);
                processor
                    .as_ref()
                    .and_then(CustomEffectProcessorBinding::project_geometry)
                    .hash(state);
                processor
                    .as_ref()
                    .and_then(CustomEffectProcessorBinding::runtime_owner_revision)
                    .hash(state);
                processor
                    .as_ref()
                    .map(CustomEffectProcessorBinding::requires_input_service)
                    .hash(state);
                cache_policy.hash(state);
                // `cache_key` identifies stable external/custom implementation
                // semantics; it never replaces the evaluated frame parameters.
                // Omitting `params` here would let animated values reuse a
                // compiled graph containing an earlier frame's payload.
                hash_json_value(params, state);
                if let Some(values) =
                    processor.as_ref().and_then(|binding| binding.binary_parameters())
                {
                    // The following cache-key tag is 0 or 1. A distinct tag
                    // keeps the ordinary parameter signature unchanged.
                    2u8.hash(state);
                    values.len().hash(state);
                    for (id, parameter) in values {
                        id.hash(state);
                        parameter.value.sha256().hash(state);
                        parameter.curve.as_ref().map(|curve| curve.digest).hash(state);
                    }
                }
                if let Some(cache_key) = cache_key {
                    1u8.hash(state);
                    cache_key.hash(state);
                } else {
                    0u8.hash(state);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Prefix(Option<u8>);

    impl Hasher for Prefix {
        fn write(&mut self, bytes: &[u8]) {
            if self.0.is_none() {
                self.0 = bytes.first().copied();
            }
        }
        fn finish(&self) -> u64 {
            u64::from(self.0.expect("signature must contain a prefix"))
        }
    }

    #[test]
    fn conflicting_branch_signatures_move_without_changing_shape_or_develop_slots() {
        let invert = EffectRenderOp::Invert {
            channels: crate::InvertChannels::Rgb,
            blend_with_original: 0.0,
        };
        let plasma = EffectRenderOp::Plasma { grade: crate::PlasmaGrade::default() };
        for (op, signature, shape) in [(invert, 205, 22), (plasma, 206, 183)] {
            let mut state = Prefix::default();
            op.hash_signature(&mut state);
            assert_eq!(state.finish(), signature);
            assert_eq!(op.shape_tag(), shape);
        }
        assert_eq!(SignatureTag::ColorAdjust as u8, 21);
        assert_eq!(SignatureTag::GaussianBlurControlled as u8, 183);
    }
}
