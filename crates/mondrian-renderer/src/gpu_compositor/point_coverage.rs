//! Coverage facts for the fused renderer. Source alpha can change between
//! operations. Matching the scalar kernels requires deciding whether to visit
//! an uncovered sample at each stage, independently of opaque fast-path safety.

use mondrian_effects::{
    BroadcastSafeMode, ChannelCombinerSlot, ChannelSource, CompiledEffectGpuPlan, EffectGpuPointOp,
    LevelsChannel, ShapeBooleanMode, MAX_FUSED_GPU_EFFECT_OPS,
};

// One bit per step in the existing pass-control word, including standalone
// intermediate passes whose hidden RGB may be read by a later spatial stage.
const _: () = assert!(MAX_FUSED_GPU_EFFECT_OPS <= u32::BITS as usize);

pub(super) fn uncovered_operations(operations: &[EffectGpuPointOp]) -> u32 {
    operations.iter().enumerate().fold(0, |bits, (index, op)| {
        bits | (u32::from(coverage(op).visit_uncovered) << index)
    })
}

pub(super) fn visits_uncovered(plan: &CompiledEffectGpuPlan) -> bool {
    plan.operations().iter().any(|op| coverage(op).visit_uncovered)
}

pub(super) fn effect_plan_preserves_full_coverage(plan: Option<&CompiledEffectGpuPlan>) -> bool {
    plan.is_none_or(|plan| plan.operations().iter().all(|op| coverage(op).preserves_opaque))
}

struct Coverage {
    visit_uncovered: bool,
    preserves_opaque: bool,
}

fn coverage(op: &EffectGpuPointOp) -> Coverage {
    use EffectGpuPointOp::*;
    let covered = |preserves_opaque| Coverage { visit_uncovered: false, preserves_opaque };
    let all = |preserves_opaque| Coverage { visit_uncovered: true, preserves_opaque };
    match op {
        ColorAdjust { .. }
        | ExposureGrade { .. }
        | WhiteBalance { .. }
        | Primaries { .. }
        | HdrGrading { .. }
        | AscCdl { .. }
        | GamutCompression { .. }
        | ColorCompressor { .. }
        | GamutMapping { .. }
        | HighlightRecovery { .. }
        | ColorCurves { .. }
        | Vignette { .. }
        | VignetteControlled { .. }
        | Grain { .. }
        | HueSaturationLightness { .. }
        | HueSaturation { .. }
        | BlackAndWhite { .. }
        | Threshold { .. }
        | Posterize { .. }
        | Tint { .. }
        | Vibrance { .. }
        | Extract { .. }
        | BrightnessContrast { .. }
        | Ramp { .. }
        | Arithmetic { .. }
        | LeaveColor { .. }
        | HdrToneMapping { .. }
        | RemoveColorMatting { .. }
        | PhotoFilter { .. }
        | JpegDamage { .. }
        | ColorBalance { .. }
        | SpillSuppressor { .. }
        | ChangeToColor { .. }
        | Noise { .. }
        | Tritone { .. }
        | ChannelMixer { .. }
        | LightLeak { .. }
        | ColorSpaceTransform { .. }
        | LightSweep { .. }
        | Beam { .. }
        | Scanlines { .. }
        | Lut3D { .. } => covered(true),
        Invert { flags, .. } => covered(flags & 1 == 0),
        ShiftChannels { grade } => covered(grade.outputs()[3] == ChannelSource::Alpha),
        BroadcastSafe { grade } => covered(!matches!(
            grade.mode(),
            BroadcastSafeMode::KeyOutUnsafe | BroadcastSafeMode::KeyOutSafe
        )),
        Strobe { .. } | ColorDifferenceKey { .. } => covered(false),
        Levels { grade } if grade.channel() != LevelsChannel::Alpha => covered(true),
        Levels { .. } | Crop { .. } | CropFeather { .. } => all(false),
        Colorama { grade } => Coverage {
            visit_uncovered: grade.paints_empty_pixels(),
            preserves_opaque: !grade.writes_alpha(),
        },
        ChannelCombiner { grade } => all(grade.solid_alpha() == 1.0
            || (grade.solid_alpha() == 0.0
                && (grade.slots()[3] == ChannelCombinerSlot::Keep
                    || (grade.slots()[3] == ChannelCombinerSlot::Channel(3) && !grade.invert())))),
        Shape { grade } => all(matches!(
            grade.parameters().boolean_mode,
            ShapeBooleanMode::Add
        )),
        SolidComposite { grade } => all(grade.preserves_opaque_input()),
        Calculations { grade } => all(grade.unary_preserves_opaque_input()),
        SetChannels { grade } => all(grade.unary_preserves_opaque_input()),
        // These conversions transform straight RGB even under zero alpha.
        CineonConverter { .. }
        | ChromaticAdaptation { .. }
        | AcesTransform { .. }
        | TestSignals { .. }
        | FourColorGradient { .. }
        | Checkerboard { .. }
        | Grid { .. }
        | CircleEllipse { .. }
        | CircleEllipseV2 { .. }
        | Fill { .. }
        | CellPattern { .. }
        | Fractal { .. }
        | StarBurst { .. } => all(true),
    }
}
