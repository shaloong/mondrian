//! Whole-frame cost model for choosing between a GPU spatial chain and the CPU.
//!
//! The driver ([`super::gpu_spatial_chain_plan`]) only answers *can* a chain run
//! on the GPU. This module answers *is it worth it*. The repository's fallback
//! granularity is the whole frame, so exactly two candidates exist for one
//! layer of one frame:
//!
//! * run the lowered chain on the layer's own GPU raster and composite on the
//!   GPU, or
//! * run the layer's effect graph on the CPU, composite on the CPU, and upload
//!   the finished frame once.
//!
//! The two candidates differ only in where that layer's raster is processed, so
//! the model is narrow and explainable: every term is either a per-pixel rate on
//! the layer raster, a per-pass fixed cost, or the one full-frame upload the CPU
//! candidate can never avoid.
//!
//! Units are microseconds in the estimate functions and nanoseconds in the
//! constants, so a rate table can be read straight off a timing harness.
//!
//! All constants live here. [`choose_spatial_chain`] is pure: it never touches a
//! device, never records a command, and never mutates process state, so the same
//! plan, extent, and preference always produce the same choice.

use mondrian_effects::EffectGpuSpatialPass;

use super::{GpuSpatialChainBlocker, GpuSpatialChainPlan, GpuSpatialStagePlan};

/// Environment variable that overrides the estimate for every chain.
pub const SPATIAL_CHAIN_PREFERENCE_ENV: &str = "MONDRIAN_SPATIAL_CHAIN";

/// Fixed cost of preparing one GPU spatial chain (validation, pool bind, encoding).
pub const GPU_CHAIN_SETUP_NS: f64 = 2_000.0;

/// Fixed cost of one recorded render or compute pass (encode and submit).
pub const GPU_PASS_OVERHEAD_NS: f64 = 45_000.0;

/// Conservative per-pixel cost of one spatial texture pass with no measured value.
pub const GPU_DEFAULT_NS_PER_PX: f64 = 0.6;

/// Per-pixel cost of one fused point operation inside a standalone point stage.
pub const GPU_POINT_NS_PER_PX: f64 = 1.2;

/// Effective read plus write bandwidth used by the per-stage copy-out.
///
/// The driver copies each finished stage into a table resource: 32 B per pixel
/// (read plus write) at this rate.
pub const GPU_EFFECTIVE_BANDWIDTH_BYTES_PER_NS: f64 = 200.0;

/// Fixed cost of the whole-frame CPU fallback (session reconfigure and raster allocation).
pub const CPU_CHAIN_SETUP_NS: f64 = 48_000.0;

/// Fixed cost of the staging upload the CPU-composited frame pays every frame.
pub const CPU_FRAME_UPLOAD_SETUP_NS: f64 = 12_000.0;

/// Per-pixel cost of compositing one layer on the CPU.
pub const CPU_COMPOSITE_NS_PER_PX: f64 = 1.0;

/// Effective bandwidth of the upload that returns a CPU-composited frame to the GPU.
pub const CPU_UPLOAD_BANDWIDTH_BYTES_PER_NS: f64 = 200.0;

/// Fixed cost of uploading a CPU-resident layer source before the GPU chain can start.
pub const GPU_SOURCE_UPLOAD_SETUP_NS: f64 = 45_000.0;

/// How much cheaper the CPU must be before the estimate switches paths.
///
/// The margin keeps a steady timeline from flapping between the two paths when
/// the two estimates are within measurement noise of each other.
pub const CPU_CHOICE_HYSTERESIS: f64 = 1.15;

/// How strongly the caller wants to override the estimate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SpatialChainPreference {
    /// Weigh both candidates and take the cheaper one.
    #[default]
    Auto,
    /// Keep the chain on the GPU unless admission refuses it.
    ForceGpu,
    /// Keep the whole frame on the CPU.
    ForceCpu,
}

impl SpatialChainPreference {
    /// Parse the authored override; unknown text is `None`, not an error.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "gpu" => Some(Self::ForceGpu),
            "cpu" => Some(Self::ForceCpu),
            _ => None,
        }
    }

    /// Read [`SPATIAL_CHAIN_PREFERENCE_ENV`], defaulting to [`Self::Auto`].
    ///
    /// Callers read this once per frame: the variable only steers the estimate
    /// and can never make an unsupported chain run on the GPU.
    pub fn from_env() -> Self {
        std::env::var(SPATIAL_CHAIN_PREFERENCE_ENV)
            .ok()
            .and_then(|value| Self::parse(&value))
            .unwrap_or_default()
    }

    /// Stable name used by diagnostics and the environment variable.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::ForceGpu => "gpu",
            Self::ForceCpu => "cpu",
        }
    }
}

/// Which candidate one layer's spatial chain should use this frame.
#[derive(Debug, Clone, PartialEq)]
pub struct SpatialChainChoice {
    /// Whether the chain runs on the GPU this frame.
    pub use_gpu: bool,
    /// Estimated GPU-candidate cost in microseconds.
    pub gpu_us: f64,
    /// Estimated CPU-candidate cost in microseconds.
    pub cpu_us: f64,
    /// Why the estimate (or the override) landed where it did.
    pub reason: SpatialChainChoiceReason,
}

impl SpatialChainChoice {
    /// Microseconds the chosen candidate is expected to save over the other.
    ///
    /// A choice that was never estimated (a refused plan) reports no saving
    /// rather than a fabricated one.
    pub fn estimated_savings_us(&self) -> f64 {
        if self.reason.is_unavailable() {
            return 0.0;
        }
        let savings = if self.use_gpu {
            self.cpu_us - self.gpu_us
        } else {
            self.gpu_us - self.cpu_us
        };
        savings.max(0.0)
    }
}

/// Why one layer's spatial chain runs where it does.
#[derive(Debug, Clone, PartialEq)]
pub enum SpatialChainChoiceReason {
    /// Admission refused the chain, so the CPU is the only correct path.
    PlanUnavailable(GpuSpatialChainBlocker),
    /// The chain is point-only and its source is already GPU-resident, so the
    /// existing fused point path applies unchanged and there is nothing to weigh.
    GpuEverywhere,
    /// The estimate did not prove the CPU cheaper by [`CPU_CHOICE_HYSTERESIS`].
    GpuCheaper,
    /// The CPU is cheaper by at least [`CPU_CHOICE_HYSTERESIS`].
    CpuCheaper {
        /// Fraction of the GPU cost the CPU candidate saves.
        margin: f64,
    },
    /// The authored preference overrode the estimate.
    Forced(SpatialChainPreference),
}

impl SpatialChainChoiceReason {
    /// Machine-readable code for diagnostics.
    pub fn code(&self) -> &'static str {
        match self {
            Self::PlanUnavailable(_) => "spatial_chain_plan_unavailable",
            Self::GpuEverywhere => "spatial_chain_gpu_everywhere",
            Self::GpuCheaper => "spatial_chain_gpu_cheaper",
            Self::CpuCheaper { .. } => "spatial_chain_cpu_cheaper",
            Self::Forced(_) => "spatial_chain_forced",
        }
    }

    fn is_unavailable(&self) -> bool {
        matches!(self, Self::PlanUnavailable(_))
    }
}

/// Accumulated evidence of every spatial-chain choice an owner made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpatialChainChoiceDiagnostics {
    /// Layers whose chain ran on the GPU.
    pub gpu_choices: u64,
    /// Layers whose chain stayed on the whole-frame CPU path.
    pub cpu_choices: u64,
    /// Estimated microseconds saved across every choice.
    pub estimated_savings_us: u64,
}

impl SpatialChainChoiceDiagnostics {
    /// Record one choice and its estimated saving.
    pub fn record(&mut self, choice: &SpatialChainChoice) {
        if choice.use_gpu {
            self.gpu_choices = self.gpu_choices.saturating_add(1);
        } else {
            self.cpu_choices = self.cpu_choices.saturating_add(1);
        }
        let savings = choice.estimated_savings_us().round();
        if savings > 0.0 && savings.is_finite() {
            let savings = savings.min(u64::MAX as f64) as u64;
            self.estimated_savings_us = self.estimated_savings_us.saturating_add(savings);
        }
    }

    /// Merge another accumulator into this one.
    pub fn accumulate(&mut self, other: Self) {
        self.gpu_choices = self.gpu_choices.saturating_add(other.gpu_choices);
        self.cpu_choices = self.cpu_choices.saturating_add(other.cpu_choices);
        self.estimated_savings_us =
            self.estimated_savings_us.saturating_add(other.estimated_savings_us);
    }

    /// Whether nothing was recorded.
    pub fn is_empty(&self) -> bool {
        self.gpu_choices == 0 && self.cpu_choices == 0 && self.estimated_savings_us == 0
    }
}

/// Choose the candidate for one layer's spatial chain.
///
/// Pure and device-free: [`GpuSpatialChainPlan`] has already proven every stage
/// can run, so this only weighs cost. See [`choose_spatial_chain_for_plan`] for
/// the admission-aware entry point a caller that may have been refused wants.
pub fn choose_spatial_chain(
    plan: &GpuSpatialChainPlan,
    width: u32,
    height: u32,
    source_on_gpu: bool,
    preference: SpatialChainPreference,
) -> SpatialChainChoice {
    let (gpu_ns, cpu_ns) = estimate_ns(plan, width, height, source_on_gpu);
    if preference == SpatialChainPreference::Auto && plan.spatial_passes == 0 && source_on_gpu {
        // A point-only chain on a GPU-resident source is exactly the composite
        // the fused point path already records; there is no second candidate to
        // weigh and no upload to pay, so it stays on the GPU unconditionally.
        return SpatialChainChoice {
            use_gpu: true,
            gpu_us: gpu_ns / 1_000.0,
            cpu_us: cpu_ns / 1_000.0,
            reason: SpatialChainChoiceReason::GpuEverywhere,
        };
    }
    decide(gpu_ns, cpu_ns, preference)
}

/// Choose for a plan that admission may have refused.
///
/// A refused chain always chooses the CPU regardless of the authored preference
/// and still carries the blocker, so "why this frame went CPU" stays observable.
pub fn choose_spatial_chain_for_plan(
    plan: Result<&GpuSpatialChainPlan, &GpuSpatialChainBlocker>,
    width: u32,
    height: u32,
    source_on_gpu: bool,
    preference: SpatialChainPreference,
) -> SpatialChainChoice {
    match plan {
        Ok(plan) => choose_spatial_chain(plan, width, height, source_on_gpu, preference),
        Err(blocker) => SpatialChainChoice {
            use_gpu: false,
            gpu_us: 0.0,
            cpu_us: 0.0,
            reason: SpatialChainChoiceReason::PlanUnavailable(blocker.clone()),
        },
    }
}

fn decide(gpu_ns: f64, cpu_ns: f64, preference: SpatialChainPreference) -> SpatialChainChoice {
    let gpu_us = gpu_ns / 1_000.0;
    let cpu_us = cpu_ns / 1_000.0;
    match preference {
        SpatialChainPreference::ForceGpu => SpatialChainChoice {
            use_gpu: true,
            gpu_us,
            cpu_us,
            reason: SpatialChainChoiceReason::Forced(SpatialChainPreference::ForceGpu),
        },
        SpatialChainPreference::ForceCpu => SpatialChainChoice {
            use_gpu: false,
            gpu_us,
            cpu_us,
            reason: SpatialChainChoiceReason::Forced(SpatialChainPreference::ForceCpu),
        },
        SpatialChainPreference::Auto => {
            if cpu_us * CPU_CHOICE_HYSTERESIS < gpu_us {
                let margin = if gpu_us > 0.0 {
                    (gpu_us - cpu_us) / gpu_us
                } else {
                    0.0
                };
                SpatialChainChoice {
                    use_gpu: false,
                    gpu_us,
                    cpu_us,
                    reason: SpatialChainChoiceReason::CpuCheaper { margin },
                }
            } else {
                SpatialChainChoice {
                    use_gpu: true,
                    gpu_us,
                    cpu_us,
                    reason: SpatialChainChoiceReason::GpuCheaper,
                }
            }
        }
    }
}

/// Estimated GPU and CPU nanoseconds per pixel. HLG requires two extra
/// transfers to limit encoded RGB, but equal primaries reduce it to a clamp.
fn gamut_limiter_rates(grade: &mondrian_effects::GamutLimiterGrade) -> (f64, f64) {
    use mondrian_effects::ResolvedGamutTransfer as Transfer;
    match grade.resolved_current_gamma() {
        Transfer::Rec2100Hlg
            if grade.resolved_current_gamut() == grade.resolved_limiting_gamut() =>
        {
            (0.5, 1.0)
        }
        Transfer::Rec2100Hlg => (8.0, 36.0),
        Transfer::Cmt02(mondrian_effects::ColorSpaceTransformGamma::Linear) => (0.5, 1.0),
        Transfer::Cmt02(mondrian_effects::ColorSpaceTransformGamma::Srgb) => (1.0, 6.0),
        Transfer::Cmt02(_) | Transfer::Gamma25 => (3.0, 6.0),
        Transfer::St2084 => (6.0, 24.0),
        // Compensated exponential curves.
        _ => (3.0, 12.0),
    }
}

/// Estimated total nanoseconds per output pixel. Blur reach is not a tap count:
/// the rolling sum pays setup once per 128 pixels. Each morphology row is
/// visited by a single horizontal level. Divide only the GPU total by draws.
fn qualifier_keyer_rates(keyer: &mondrian_effects::PreparedQualifierKeyer) -> (f64, f64) {
    use mondrian_effects::qualifier_keyer::KeyerGpuStage;
    let samples = if keyer.mode() == mondrian_effects::QualifierMode::ThreeDimensional {
        keyer.samples().len() as f64
    } else {
        0.
    };
    let mut gpu = 3. + 0.45 * samples;
    let mut cpu = 14. + 3. * samples;
    if keyer.pre_filter() > 0. {
        gpu += 2.;
        cpu += 18.;
    }
    if keyer.post_filter() > 0. {
        gpu += 4.;
        cpu += 30.;
    }
    keyer.visit_gpu_stages(|stage| match stage {
        KeyerGpuStage::BoxAxis { radius, .. } => {
            let taps = f64::from(radius * 2 + 1);
            gpu += 1. + 0.24 * if radius > 4 { taps / 128. + 2. } else { taps };
            cpu += 3.;
        }
        KeyerGpuStage::Morph { start, end, .. } => {
            let rows = f64::from(2 * (end - start) - u32::from(start == 0));
            gpu += 0.6 + 0.22 * rows;
            cpu += 1.4 + 0.8 * rows;
        }
        KeyerGpuStage::Direct
        | KeyerGpuStage::Select
        | KeyerGpuStage::Tone
        | KeyerGpuStage::Finish => {}
    });
    (gpu, cpu)
}

/// Candidate costs in nanoseconds, using the raster written by each stage.
fn estimate_ns(
    plan: &GpuSpatialChainPlan,
    width: u32,
    height: u32,
    source_on_gpu: bool,
) -> (f64, f64) {
    let source_pixels = f64::from(width) * f64::from(height);
    let mut pixels = source_pixels;
    let mut gpu = GPU_CHAIN_SETUP_NS;
    let mut cpu = CPU_CHAIN_SETUP_NS;
    for (stage_index, stage) in plan.stages.iter().enumerate() {
        match stage {
            GpuSpatialStagePlan::Spatial {
                pass,
                output_extent,
                scratch_textures,
                draw_passes,
                draw_pixels,
                ..
            } => {
                pixels = f64::from(output_extent.width()) * f64::from(output_extent.height());
                if let EffectGpuSpatialPass::MotionWarp { grade } = pass {
                    gpu += grade.gpu_payload_bytes() as f64 / GPU_EFFECTIVE_BANDWIDTH_BYTES_PER_NS;
                }
                if let EffectGpuSpatialPass::PointTrails { grade, .. } = pass {
                    // One device copy plus the bounded tile candidates. CPU
                    // skips empty tiles in place. Use the existing sparse path
                    // coverage rates until a device-specific estimate exists.
                    let candidates = (*draw_pixels as f64 - pixels).max(0.);
                    let payload = grade.scratch_bytes(*output_extent).unwrap_or(usize::MAX);
                    gpu += GPU_PASS_OVERHEAD_NS + copy_out_ns(pixels);
                    gpu += (payload as f64 + 32.) / GPU_EFFECTIVE_BANDWIDTH_BYTES_PER_NS;
                    gpu += candidates * 0.6;
                    cpu += candidates * 8.;
                    continue;
                }
                // The statistic is paid once per cropped window. Extra merging
                // dispatches visit only that window, never the full raster.
                if let EffectGpuSpatialPass::EyedropperFill { grade } = pass {
                    let samples = grade
                        .sample_window(output_extent.width(), output_extent.height())
                        .map_or(0., |[_, _, w, h]| f64::from(w) * f64::from(h));
                    let (gpu_sample, cpu_sample) = match grade.mode() {
                        mondrian_effects::AverageMode::Mean
                        | mondrian_effects::AverageMode::Luminance => (3., 5.),
                        mondrian_effects::AverageMode::Median => (24., 28.),
                        mondrian_effects::AverageMode::Mode => {
                            (42. + f64::from(draw_passes.saturating_sub(3)) * 6., 52.)
                        }
                    };
                    gpu += samples * gpu_sample;
                    cpu += samples * cpu_sample;
                }
                if let Some(layout) = plan.mask_path_strokes.get(&stage_index) {
                    if layout.is_empty() {
                        continue;
                    }
                    if let crate::mask_path_stroke_gpu::StrokeLayout::Dashes(path) = layout.as_ref()
                    {
                        let (device_tests, scalar_tests) = path.coverage_work();
                        // Device projection preserves binary64 tie breaks.
                        gpu += device_tests as f64 * 18.;
                        cpu += scalar_tests as f64 * 8.;
                    }
                    let uploaded = crate::mask_path_stroke_gpu::payload_bytes(layout) as f64;
                    gpu += uploaded / GPU_EFFECTIVE_BANDWIDTH_BYTES_PER_NS;
                }
                if let Some(packet) = plan.pixel_burst_packets.get(&stage_index) {
                    let (candidates, samples) = packet.coverage_work();
                    gpu += packet.upload_bytes() as f64 / GPU_EFFECTIVE_BANDWIDTH_BYTES_PER_NS;
                    gpu += candidates as f64 * 0.6 + samples as f64 * 3.;
                    cpu += samples as f64 * 24.;
                }
                if let Some(layout) = plan.particle_systems.get(&stage_index) {
                    if layout.is_empty() {
                        continue;
                    }
                    let (device_tests, cpu_tests) = layout.coverage_work();
                    gpu += layout.payload_bytes() as f64 / GPU_EFFECTIVE_BANDWIDTH_BYTES_PER_NS;
                    if matches!(
                        pass,
                        EffectGpuSpatialPass::ParticleSystem { texture: Some(_), .. }
                    ) {
                        // Both paths walk the same candidates and fetch up to four RGBA taps.
                        gpu += device_tests as f64
                            * (0.6 + 64. / GPU_EFFECTIVE_BANDWIDTH_BYTES_PER_NS);
                        cpu += device_tests as f64 * 5. + cpu_tests as f64 * 24.;
                    } else {
                        gpu += device_tests as f64 * 0.6;
                        cpu += cpu_tests as f64 * 5.0;
                    }
                }
                let passes = f64::from(*draw_passes);
                gpu += *draw_pixels as f64 * gpu_ns_per_px(pass) + passes * GPU_PASS_OVERHEAD_NS;
                if *scratch_textures > 0 {
                    gpu += copy_out_ns(pixels);
                }
                // Selected kernels have per-dispatch rates, others include every pass.
                let cpu_pixels = if matches!(
                    pass,
                    EffectGpuSpatialPass::BoxBlur { .. }
                        | EffectGpuSpatialPass::GaussianBlur { .. }
                        | EffectGpuSpatialPass::VrConverter { .. }
                        | EffectGpuSpatialPass::DetailPreservingUpscale { .. }
                        | EffectGpuSpatialPass::Glass { .. }
                        | EffectGpuSpatialPass::VectorBlur { .. }
                        | EffectGpuSpatialPass::LightRays { .. }
                        | EffectGpuSpatialPass::MultiIdMatte { .. }
                        | EffectGpuSpatialPass::DataMatte { .. }
                        | EffectGpuSpatialPass::ChannelExtract { .. }
                        | EffectGpuSpatialPass::AmbientOcclusion { .. }
                        | EffectGpuSpatialPass::FieldDepth { .. }
                        | EffectGpuSpatialPass::CameraLensBlur { .. }
                        | EffectGpuSpatialPass::EnvironmentMap { .. }
                        | EffectGpuSpatialPass::SurfaceMap { .. }
                        | EffectGpuSpatialPass::LightingEffects { .. }
                        | EffectGpuSpatialPass::Caustics { .. }
                        | EffectGpuSpatialPass::CardField { .. }
                        | EffectGpuSpatialPass::Shatter { .. }
                        | EffectGpuSpatialPass::Foam { .. }
                        | EffectGpuSpatialPass::TimeDisplacement { .. }
                        | EffectGpuSpatialPass::StabilizationReprojection { .. }
                        | EffectGpuSpatialPass::WaveWorld { .. }
                        | EffectGpuSpatialPass::Fog3D { .. }
                        | EffectGpuSpatialPass::VideoCollage { .. }
                ) {
                    *draw_pixels as f64
                } else {
                    pixels
                };
                cpu += cpu_pixels * cpu_ns_per_px(pass);
            }
            GpuSpatialStagePlan::PointOps { operations } => {
                gpu += point_stage_ns(pixels, operations.len());
            }
        }
    }
    if !source_on_gpu {
        gpu += upload_ns(source_pixels);
    }
    // Keep the input raster as the proxy for the fixed composite canvas.
    cpu += source_pixels * CPU_COMPOSITE_NS_PER_PX;
    cpu += cpu_upload_full_ns(source_pixels);
    (gpu, cpu)
}

fn sphere_grid_taps(grade: mondrian_effects::SphereGridGrade) -> f64 {
    let filter = if grade.grid_spacing() <= 1.0 {
        1.0
    } else {
        match grade.coloring() {
            mondrian_effects::SphereGridColoring::Crisp => 1.0,
            mondrian_effects::SphereGridColoring::Balanced => 4.0,
            mondrian_effects::SphereGridColoring::Smooth => 16.0,
        }
    };
    std::f64::consts::PI * (grade.ball_size() / 200.0).powi(2) * (filter + 4.0)
}

fn three_way_color_taps(grade: &mondrian_effects::ThreeWayColorGrade) -> f64 {
    let radius = grade.soften_radius();
    let blur = if radius > 0 { 2 * (2 * radius + 1) } else { 0 };
    let edge = if grade.parameters().edge_thinning != 0. {
        9
    } else {
        0
    };
    f64::from(blur + edge)
}

/// Per-pixel GPU cost of one texture pass of this kernel.
fn gpu_ns_per_px(pass: &EffectGpuSpatialPass) -> f64 {
    if let EffectGpuSpatialPass::AmbientOcclusion { grade, .. } = pass {
        return 3.0 + f64::from(grade.settings().samples) * 0.7;
    }
    if let EffectGpuSpatialPass::FieldDepth { grade, .. } = pass {
        // Input taps sample a depth and color pair. Coarse taps read two
        // compact buffers. Count the bounded aperture footprint only once.
        return 0.8 * f64::from(grade.estimated_cost()) / f64::from(1 + grade.coarse_levels());
    }
    if let EffectGpuSpatialPass::MotionWarp { grade } = pass {
        // Geometry estimate includes a different inverse for each mode.
        return 0.9 + f64::from(grade.estimated_cost()) / 24.;
    }
    if let EffectGpuSpatialPass::SphereGrid { grade } = pass {
        // Area fraction times the per-hit filter footprint. Scattering
        // adds a projection and an ordered gather over adjacent bins.
        let shifted = grade.displace() != 0.0 || grade.scatter() != 0.0;
        return (if shifted { 1.4 } else { 0.5 }) + 0.07 * sphere_grid_taps(*grade);
    }
    if let EffectGpuSpatialPass::PaintBucket { grade } = pass {
        // The dispatch grid already accounts for each tile and seam level.
        // Weight the full-raster shaping passes by their axis footprint.
        let selection = if grade.has_global_selection() {
            0.5
        } else {
            0.9
        };
        let tap = if grade.stroke() == 2 { 0.055 } else { 0.01 };
        return selection + tap * f64::from(grade.stroke_radius());
    }
    if let EffectGpuSpatialPass::ThreeWayColor { grade } = pass {
        // The output draw evaluates the four wheels. Account for selection
        // and each mask tap once across the complete pass schedule.
        let selection = if grade.parameters().stage_b_is_neutral() {
            0.
        } else {
            1.5
        };
        let draws = crate::spatial_pass_gpu::ThreeWayColorPlan::new(grade).draws();
        return (4.5 + selection + 0.1 * three_way_color_taps(grade)) / f64::from(draws);
    }
    if matches!(pass, EffectGpuSpatialPass::ChromaticAberration { .. }) {
        return 1.1;
    }
    if let EffectGpuSpatialPass::PrismBlur { grade } = pass {
        // Charge the optical pass once and each axis by its actual tap count.
        let optics = if grade.is_dispersion_active() {
            2.5
        } else {
            0.
        };
        let blur = if grade.is_blur_active() {
            2. * (0.35 + 0.1 * (2 * grade.gaussian_radius() + 1) as f64)
        } else {
            0.
        };
        let draws = crate::spatial_pass_gpu::PrismPlan::Prism(*grade).draws();
        return (0.4 + optics + blur) / f64::from(draws);
    }
    if let EffectGpuSpatialPass::ColorOffset { grade } = pass {
        return 0.3 + 0.15 * f64::from(grade.source_taps());
    }
    if let EffectGpuSpatialPass::Offset { grade } = pass {
        return if grade.may_require_filtering() {
            0.6
        } else {
            0.3
        };
    }
    // Scale the previous four-texel estimate by the contracted footprint.
    if let EffectGpuSpatialPass::Magnify { grade } = pass {
        return 0.2 * f64::from(grade.scaling().texel_bound());
    }
    if matches!(pass, EffectGpuSpatialPass::EyedropperFill { .. }) {
        return 0.5;
    }
    if let EffectGpuSpatialPass::GamutLimiter { grade } = pass {
        return gamut_limiter_rates(grade).0;
    }
    if let EffectGpuSpatialPass::KeyMatte { producer, feather, .. } = pass {
        if let mondrian_effects::GpuMatteSelection::QualifierKeyer(keyer) = producer {
            let (selection, _) = qualifier_keyer_rates(keyer);
            let passes = f64::from(keyer.gpu_pass_count());
            return feather.map_or(selection / passes, |kernel| {
                let axes =
                    2. * f64::from(mondrian_effects::box_blur::MatteFeatherKernel::ITERATIONS);
                let taps = 2. * f64::from(kernel.box_radius().ceil()) + 1.;
                (selection + axes * (0.6 + 0.23 * taps) + 0.6) / (passes + axes + 1.)
            });
        }
        let reach = producer.required_input_halo_pixels();
        let selection = 1.5 + f64::from(reach);
        return feather.map_or(selection, |kernel| {
            // The driver multiplies this rate by the total number of pixels drawn.
            let passes = 2. * f64::from(mondrian_effects::box_blur::MatteFeatherKernel::ITERATIONS);
            let taps = 2. * f64::from(kernel.box_radius().ceil()) + 1.;
            (selection + passes * (0.6 + 0.23 * taps) + 0.6) / (passes + 2.)
        });
    }
    if matches!(pass, EffectGpuSpatialPass::Sharpen { .. }) {
        return 2.5;
    }
    if let EffectGpuSpatialPass::RadialBlur { grade } = pass {
        return 1. + 0.38 * f64::from(grade.taps());
    }
    if let EffectGpuSpatialPass::DirectionalBlur { length, direction_degrees } = pass {
        // The two axial cases use a single window pass. An oblique
        // exposure touches approximately 2–3 texels per unit length.
        return if *direction_degrees % 90. == 0. {
            2.5
        } else {
            1. + 0.14 * f64::from(*length)
        };
    }
    let window = match pass {
        EffectGpuSpatialPass::BoxBlur { radius, .. } => {
            Some(mondrian_effects::box_blur::BoxKernel::new(*radius))
        }
        EffectGpuSpatialPass::GaussianBlur { grade } => Some(grade.kernel()),
        _ => None,
    };
    if let Some(kernel) = window {
        // Price one axis. A wide window shares its interior across 128
        // outputs rather than sampling the full width for every pixel.
        return if crate::spatial_pass_gpu::BoxBlurPlan::wide_window(kernel.whole_radius()) {
            2.5
        } else {
            0.5 + 0.05 * f64::from(kernel.whole_radius() + u32::from(kernel.fraction() > 0.))
        };
    }
    if let EffectGpuSpatialPass::SimpleWireRemoval { grade } = pass {
        // All pixels read their own texel. Only covered lanes sample two
        // bilinear footprints and a second scanline record.
        return if grade.style().uses_mirror_blend() {
            1.5
        } else {
            0.75
        };
    }
    if let EffectGpuSpatialPass::ShadowHighlight { grade } = pass {
        let [a, b] = grade.local_radii();
        // Shared horizontal tile, then 64-row vertical strips. The second
        // radius adds a running sum without another texture pass.
        return 5.
            + f64::from(grade.parameters().auto_amounts)
            + 2. * f64::from(a != b)
            + f64::from(a.max(b)) / 32.;
    }
    if let EffectGpuSpatialPass::IntegratedColor { grade } = pass {
        let plan = grade.device_plan();
        return 2.
            + f64::from(plan.draws())
            + 1.5 * f64::from(plan.median)
            + 4.0 * f64::from(plan.local)
            + 0.12 * f64::from(plan.radius);
    }
    if let EffectGpuSpatialPass::FilmGrain { grade, .. } = pass {
        // One texel fetch, tone shaping and four integer hashes per sample.
        return 1. + 0.5 * f64::from(grade.lattice_samples());
    }
    if let EffectGpuSpatialPass::LensFlare { grade } = pass {
        return 1.5 + 0.3 * f64::from(grade.lens().ghost_count());
    }
    if let EffectGpuSpatialPass::LensDistortion { grade } = pass {
        return 2. * f64::from(grade.samples_per_axis()).powi(2);
    }
    if let EffectGpuSpatialPass::WaveWarp { grade } = pass {
        return 2.5 * f64::from(grade.quality().samples_per_axis()).powi(2);
    }
    if let EffectGpuSpatialPass::Plasma { controls, .. } = pass {
        // Four radial profiles and a colour oscillator, without source loads.
        return 2.5 + 0.125 * f64::from(controls.echo_taps());
    }
    if let EffectGpuSpatialPass::PolarCoordinates { grade } = pass {
        let projection = match grade.conversion() {
            mondrian_effects::PolarConversion::RectToPolar => 1.,
            mondrian_effects::PolarConversion::PolarToRect => 2.5,
        };
        return projection
            + if grade.interpolation() == mondrian_effects::PolarInterpolation::Bilinear {
                1.
            } else {
                0.
            };
    }
    if let EffectGpuSpatialPass::Flip { grade } = pass {
        return if grade.is_frame_permutation() {
            0.5
        } else {
            1.5
        };
    }
    if let EffectGpuSpatialPass::Mirror { grade } = pass {
        return if grade.is_axis_aligned() { 1. } else { 2. };
    }
    if matches!(pass, EffectGpuSpatialPass::Ripple { .. }) {
        // Axis terms, fixed-point root and sine profiles, then one associated sample.
        return 5.;
    }
    if matches!(pass, EffectGpuSpatialPass::Twirl { .. }) {
        // Two axis terms, two interpolated trigonometric lookups, one bilinear sample.
        return 4.;
    }
    if matches!(pass, EffectGpuSpatialPass::Spherize { .. }) {
        // Axis and profile reads followed by one associated bilinear sample.
        return 2.5;
    }
    if let EffectGpuSpatialPass::Bulge { grade } = pass {
        return if grade.antialias() { 8. } else { 2. };
    }
    if let EffectGpuSpatialPass::BrushStrokes { grade } = pass {
        // Two jitter axes once per output, then a clamped load per tap.
        return 1.5 + 0.35 * f64::from(grade.taps());
    }
    if let EffectGpuSpatialPass::Scatter { grade } = pass {
        // A centre read, then a pair of direction lookups and one
        // independently addressed source sample per copy.
        return 1.0 + 2.0 * f64::from(grade.copies());
    }
    if let EffectGpuSpatialPass::UnsharpMask { gain, radius, .. } = pass {
        if *gain == 0.0 {
            return GPU_DEFAULT_NS_PER_PX;
        }
        let [whole, ..] = mondrian_effects::unsharp_mask::unsharp_mask_blur_controls(*radius);
        // The GPU sums each window; the CPU maintains a sliding accumulator.
        return 0.9 + 0.35 * f64::from(2.0 * whole + 3.0);
    }
    match pass.name() {
        // Separable blurs and multi-pass morphology stay close to the two
        // texture reads and one write that bound every pass.
        "channel_blur" => 0.5,
        // Neighbourhood kernels and whole-chain morphology jobs cost more.
        "bevel" | "convolution" | "emboss" | "color_emboss" | "find_edges" | "glow"
        | "matte_refine" | "deband" | "fill_matte" => 0.9,
        // The key cleaner is three separable morphology passes: one axis of
        // taps per pass, against the two reads and one write that bound it.
        "key_cleaner" => 0.9,
        // The inner/outer key samples two authoring points in the matte pass
        // (four bilinear loads each) and then costs one plane read per choke or
        // feather tap, so it sits above the key cleaner's single alpha plane.
        "inner_outer_key" => 3.0,
        // Smart blur is up to two hundred and three taps per pixel per axis, but
        // the gate usually short-circuits the sum; the average tap is cheaper
        // than a convolution tap because there is no tap table to read.
        "smart_blur" => 1.4,
        "spatial_grain" => 2.0,
        // Two separable tent passes plus a four-read combine. The taps match
        // smart blur's window but the gate is a single luma difference, so the
        // average tap is cheaper still.
        "cartoon" => 1.4,
        // Up to eight clamped loads and one write; the taps are a fixed
        // fraction of a bilinear sample each.
        "deinterlace" => 1.2,
        // A nine by nine window at the radius ceiling: eighty-one clamped
        // loads, two guide evaluations and one write per pixel.
        "watercolor" => 6.0,
        // Two 17-tap separable passes and a five-read redraw.
        "abstraction" => 3.2,
        // The ray is points bilinear reads, four loads each, plus the window
        // arithmetic; the documented default is four samples.
        "highlight" => 4.5,
        // One projection and one centre bilinear read by default; a soft
        // shadow adds eight ring taps, so the tap budget only reaches twelve,
        // which keeps the pass below the two-pass neighbourhood kernels.
        "radial_shadow" => 2.2,
        "mosaic" => 1.0,
        // Two image traversals plus the small cumulative scan are already
        // charged through draw_pixels. Allow for tile atomics and LUT loads.
        "equalize" => 1.5,
        "auto_correct" => 2.5,
        // Two shared axis indices and one unfiltered source load.
        "motion_tile" => 1.0,
        // At most six short spans per row and one unfiltered texel.
        "kaleidoscope" => 1.6,
        // The plan already counts the six axis draws and reduced block grids.
        "drop_shadow" => match pass {
            EffectGpuSpatialPass::DropShadow { grade } if grade.blur_radius() >= 32.0 => 4.0,
            EffectGpuSpatialPass::DropShadow { grade } if grade.blur_radius() > 0.0 => 2.0,
            _ => 1.1,
        },
        // Three full-screen draws: two separable tents that each fold the
        // highlight extraction into their taps, plus the grade combine.
        "film_look" => 2.4,
        // One full-screen draw folds the tap sweep, the premultiplied bilinear
        // read and the composite together.
        "zoom_blur" => 1.6,
        // One full-screen draw folds the fold partition, the premultiplied
        // bilinear tap and the paper lighting together.
        "page_turn" => 1.8,
        "bilateral_blur" => 70.0,
        // The arc remap is a four-tap bilinear read and one write.
        "warp" => 0.6,
        // One active footprint except where a pixel straddles both edges.
        "split" => 1.2,
        // Wire removal reads up to two bilinear taps and writes one pixel.
        "wire_removal" => 0.6,
        // Roughen edges folds a two-octave fractal field, one bilinear tap and
        // one write per pixel.
        "roughen_edges" => 1.2,
        // Selective colour is one pass of arithmetic per pixel: ten uniform
        // cell reads and one write, with no neighbour taps.
        "selective_color" => 0.6,
        // Stroke scans up to a hundred and twelve taps per pixel before the
        // band composite, so it sits far above one-pass arithmetic.
        "stroke" | "mask_path_stroke" | "contour_lights_path" => 3.0,
        "particle_system" | "stabilization_warp" => 1.0,
        // The median gathers the whole window eight times over, so it costs more
        // than a separable blur pass despite the small GPU radius cap.
        "median" => 4.0,
        // Dust & scratches gathers the same window as the median, so it carries
        // the same cap and the same rate; the gate is a few extra comparisons on
        // top of the selection.
        "dust_scratches" => 4.0,
        // The bezier warp runs up to thirteen Newton iterations per pixel, and
        // every iteration evaluates the patch, both partials, and the corners.
        "bezier_warp" => 6.0,
        // Four taps clipped against the kept source rectangle.
        "crop_zoom" => 1.0,
        // Two clamped bilinear reads with alpha weighting and radial coordinates.
        "chromatic_aberration_removal" => 1.4,
        // One inverse perspective lookup and optional view-dependent lighting.
        "basic_3d" => 2.0,
        "camera_view" => 1.4,
        "channel_combiner_layer" => 1.2,
        "set_matte" => 1.2,
        "displacement_map" => 2.4,
        // Two difference gathers plus one matte composite on the blurred
        // chain; the unblurred chain is a single composite.
        "difference_matte" => 3.0,
        // One clamped or bilinear reference sample, the five grade branches and
        // the straight-alpha write: the same bound as the neighbourhood jobs.
        "blend" => 0.9,
        // One auxiliary sample, the fifteen-operator switch, the overflow and
        // channel branches and the premultiplied mix: the same single-draw
        // bound as the blend composite.
        "compound_arithmetic" | "calculations" | "set_channels" => 0.9,
        // One bilinear map read, the luma dot product and 25 premultiplied
        // bilinear source taps: the disc sampling is the expensive half, so the
        // draw sits above the single-tap composites.
        "compound_blur" => 3.5,
        // Four bilinear map reads in the central difference plus the one
        // premultiplied source load; the taps are single-texel steps, so the
        // draw sits below the compound-blur disc and above the one-tap
        // composites.
        "texturize" => 2.2,
        // One full-screen draw folds the window and shadow distance fields, the
        // premultiplied bilinear resample and the shadow, fill, content and
        // border composite together, so it costs roughly two texturize draws
        // without the map traffic.
        "picture_in_picture" => 4.0,
        "grow_bounds" => 0.8,
        "smear" | "reshape" => 2.4,
        "detail_preserving_upscale" => 28.0,
        "glass" => 18.0,
        "vector_blur" => 28.0,
        "multi_id_matte" => 6.0,
        "data_matte" => 4.0,
        "channel_extract" => 6.0,
        "time_displacement" => 1.0,
        "fog_3d" => 8.0,
        "camera_lens_blur" => 120.0,
        "environment_map" => 22.0,
        "surface_map" => 82.0,
        "lighting_effects" => 30.0,
        "paint" => 35.0,
        "dead_pixel_fixer" => 20.0,
        "liquify" => 14.0,
        "pixel_burst" => 1.0,
        "ocio_color_space_transform" => 4.0,
        "advanced_lightning" => 18.0,
        "film_damage" => 24.0,
        // Up to three 32-tap integrals, each sampling two emitter levels.
        "light_rays" => match pass {
            EffectGpuSpatialPass::LightRays { grade, .. } if grade.needs_mips() => 85.0,
            _ => 1.5,
        },
        "caustics" => 3.5,
        "foam" => 2.4,
        "card_field" => 6.0,
        "shatter" => 14.0,
        "video_collage" => 2.0,
        "blanking_fill" => match pass {
            EffectGpuSpatialPass::BlankingFill { grade } if grade.warps_top_layer() => 1.4,
            _ => 3.6,
        },
        // The sphere rotation is one trigonometric remap and one bilinear tap
        // per pixel; there is no window or iteration on top of it.
        "vr_converter" => 5.0,
        "vr_rotate_sphere" => 1.2,
        // The sphere to plane projection is the same arithmetic without the
        // longitude wrap branch: a ray, a matrix and one bilinear tap.
        "vr_sphere_to_plane" => 1.2,
        // The plane to sphere projection adds the destination patch test and the
        // feather band to the same ray, matrix and bilinear tap.
        "vr_project_2d" => 1.5,
        _ => GPU_DEFAULT_NS_PER_PX,
    }
}

/// Per-pixel CPU cost of one whole kernel, as measured by the effects harness.
///
/// Rates are effective multi-core rates, so they already include the row-band
/// parallelism `throughput.rs` reports.
fn cpu_ns_per_px(pass: &EffectGpuSpatialPass) -> f64 {
    if let EffectGpuSpatialPass::AmbientOcclusion { grade, .. } = pass {
        return f64::from(grade.estimated_cost());
    }
    if let EffectGpuSpatialPass::FieldDepth { grade, .. } = pass {
        return 10. * f64::from(grade.estimated_cost()) / f64::from(1 + grade.coarse_levels());
    }
    if let EffectGpuSpatialPass::MotionWarp { grade } = pass {
        return f64::from(grade.estimated_cost());
    }
    if let EffectGpuSpatialPass::SphereGrid { grade } = pass {
        return 10.0 + 4.0 * sphere_grid_taps(*grade);
    }
    if let EffectGpuSpatialPass::PaintBucket { grade } = pass {
        // CPU morphology uses sliding counts. Only Gaussian work grows
        // proportionally with radius.
        let grow = if grade.has_global_selection() {
            4.
        } else {
            24.
        };
        let shape = if grade.stroke() == 2 {
            2. * f64::from(grade.stroke_radius())
        } else {
            8.
        };
        return grow + shape + 6.;
    }
    if let EffectGpuSpatialPass::ThreeWayColor { grade } = pass {
        let selection = if grade.parameters().stage_b_is_neutral() {
            0.
        } else {
            12.
        };
        return 48. + selection + three_way_color_taps(grade);
    }
    if matches!(pass, EffectGpuSpatialPass::ChromaticAberration { .. }) {
        return 9.;
    }
    if let EffectGpuSpatialPass::PrismBlur { grade } = pass {
        let optics = if grade.is_dispersion_active() {
            32.
        } else {
            0.
        };
        let blur = if grade.is_blur_active() {
            2. * (2 * grade.gaussian_radius() + 1) as f64
        } else {
            0.
        };
        return 5. + optics + blur;
    }
    if let EffectGpuSpatialPass::ColorOffset { grade } = pass {
        return 1. + 0.65 * f64::from(grade.source_taps());
    }
    if let EffectGpuSpatialPass::Offset { grade } = pass {
        return if grade.may_require_filtering() {
            3.0
        } else {
            1.0
        };
    }
    if let EffectGpuSpatialPass::Magnify { grade } = pass {
        return 0.75 * f64::from(grade.scaling().texel_bound());
    }
    if matches!(pass, EffectGpuSpatialPass::EyedropperFill { .. }) {
        return 3.;
    }
    if let EffectGpuSpatialPass::GamutLimiter { grade } = pass {
        return gamut_limiter_rates(grade).1;
    }
    if let EffectGpuSpatialPass::KeyMatte { producer, feather, .. } = pass {
        let selection = match producer {
            mondrian_effects::GpuMatteSelection::QualifierKeyer(keyer) => {
                qualifier_keyer_rates(keyer).1
            }
            _ => 8. + 5. * f64::from(producer.required_input_halo_pixels()),
        };
        return selection + if feather.is_some() { 36. } else { 0. };
    }
    if matches!(pass, EffectGpuSpatialPass::Sharpen { .. }) {
        return 8.;
    }
    if let EffectGpuSpatialPass::RadialBlur { grade } = pass {
        let tap = match grade.mode() {
            mondrian_effects::RadialBlurMode::Spin => 4.5,
            mondrian_effects::RadialBlurMode::Zoom => 2.2,
        };
        return 6. + tap * f64::from(grade.taps());
    }
    if let EffectGpuSpatialPass::DirectionalBlur { length, direction_degrees } = pass {
        return if *direction_degrees % 90. == 0. {
            7.5
        } else {
            6. + 0.27 * f64::from(*length)
        };
    }
    if let EffectGpuSpatialPass::ShadowHighlight { grade } = pass {
        let [a, b] = grade.local_radii();
        // Sliding raw sums need one update per output at either radius.
        return 15. + f64::from(grade.parameters().auto_amounts) + 6. * f64::from(a != b);
    }
    if let EffectGpuSpatialPass::IntegratedColor { grade } = pass {
        let plan = grade.device_plan();
        return 8.
            + 4. * f64::from(plan.draws())
            + 12. * f64::from(plan.median)
            + 9. * f64::from(plan.local)
            + 1.4 * f64::from(plan.radius);
    }
    if let EffectGpuSpatialPass::FilmGrain { grade, .. } = pass {
        return 4. + 2. * f64::from(grade.lattice_samples());
    }
    if let EffectGpuSpatialPass::LensFlare { grade } = pass {
        return 4. + 0.5 * f64::from(grade.lens().ghost_count());
    }
    if let EffectGpuSpatialPass::SimpleWireRemoval { grade } = pass {
        // CPU visits only the repair strip, staging the result for displacement.
        return if grade.style().uses_mirror_blend() {
            2.5
        } else {
            1.
        };
    }
    if let EffectGpuSpatialPass::LensDistortion { grade } = pass {
        return 2. + 6. * f64::from(grade.samples_per_axis()).powi(2);
    }
    if let EffectGpuSpatialPass::WaveWarp { grade } = pass {
        return 2. + 7. * f64::from(grade.quality().samples_per_axis()).powi(2);
    }
    if let EffectGpuSpatialPass::Mirror { grade } = pass {
        return if grade.is_axis_aligned() { 1.5 } else { 6. };
    }
    if let EffectGpuSpatialPass::PolarCoordinates { grade } = pass {
        let projection = match grade.conversion() {
            mondrian_effects::PolarConversion::RectToPolar => 2.,
            mondrian_effects::PolarConversion::PolarToRect => 4.,
        };
        return projection
            + if grade.interpolation() == mondrian_effects::PolarInterpolation::Bilinear {
                5.
            } else {
                0.
            };
    }
    if let EffectGpuSpatialPass::Plasma { controls, .. } = pass {
        return 5.0 + 0.6 * f64::from(controls.echo_taps());
    }
    if let EffectGpuSpatialPass::Flip { grade } = pass {
        return if grade.is_frame_permutation() {
            1.0
        } else {
            6.0
        };
    }
    if let EffectGpuSpatialPass::Bulge { grade } = pass {
        return if grade.antialias() { 32. } else { 8. };
    }
    if let EffectGpuSpatialPass::BrushStrokes { grade } = pass {
        return 3.0 + 0.9 * f64::from(grade.taps());
    }
    if let EffectGpuSpatialPass::Scatter { grade } = pass {
        return 2.0 + 6.0 * f64::from(grade.copies());
    }
    if let EffectGpuSpatialPass::OcioColorSpaceTransform { route } = pass {
        return 30.0 * route.pass_count() as f64;
    }
    match pass.name() {
        "box_blur" | "gaussian_blur" => 4.5,
        "split" => 4.0,
        "channel_blur" => 3.0,
        "convolution" | "glow" | "fractal_noise" | "deband" => 3.0,
        "spherize" => 8.,
        "twirl" => 10.,
        "ripple" => 12.,
        "dent" | "lens_distortion" => 2.0,
        "crop_zoom" => 2.0,
        "chromatic_aberration_removal" => 2.6,
        "deinterlace" => 2.4,
        "watercolor" => 9.0,
        "abstraction" => 5.0,
        "highlight" => 3.0,
        // One clamped bilinear tap, or the twelve-tap average when the shadow
        // is soft, plus the straight-alpha composite the kernel writes back.
        "radial_shadow" => 4.0,
        "mosaic" => 3.0,
        "equalize" => 5.,
        "auto_correct" => 12.,
        "motion_tile" => 2.0,
        "kaleidoscope" => 4.0,
        "drop_shadow" => match pass {
            EffectGpuSpatialPass::DropShadow { grade } if grade.blur_radius() > 0. => 24.0,
            _ => 5.0,
        },
        // Three row-band passes over the whole frame: two tent sweeps plus the
        // grade that reads the source, the plane and the grain hash.
        "film_look" => 4.2,
        // The same tap sweep over the straight frame, with a premultiplied
        // staging copy and a per-tap straight-alpha rebuild.
        "zoom_blur" => 3.0,
        // One row-band sweep with a premultiplied staging copy, one clamped
        // bilinear tap per folded pixel and the straight-alpha rebuild.
        "page_turn" => 3.4,
        "basic_3d" => 4.0,
        "camera_view" => 2.6,
        "grow_bounds" => 1.1,
        "smear" | "reshape" => 24.0,
        "detail_preserving_upscale" => 110.0,
        "glass" => 75.0,
        "vector_blur" => 115.0,
        "multi_id_matte" => 34.0,
        "data_matte" => 25.0,
        "channel_extract" => 32.0,
        "time_displacement" => 4.0,
        "fog_3d" => 48.0,
        "camera_lens_blur" => 600.0,
        "environment_map" => 105.0,
        "surface_map" => 520.0,
        "lighting_effects" => 170.0,
        "paint" => 180.0,
        "dead_pixel_fixer" => 115.0,
        "liquify" => 75.0,
        "pixel_burst" => 2.0,
        "advanced_lightning" => 130.0,
        "film_damage" => 145.0,
        "light_rays" => match pass {
            EffectGpuSpatialPass::LightRays { grade, .. } if grade.needs_mips() => 420.0,
            _ => 4.0,
        },
        "caustics" => 28.0,
        "foam" => 21.0,
        "card_field" => 45.0,
        "shatter" => 180.0,
        "video_collage" => 12.0,
        "blanking_fill" => match pass {
            EffectGpuSpatialPass::BlankingFill { grade } if grade.warps_top_layer() => 3.0,
            _ => 12.0,
        },
        "warp" => 2.0,
        // Includes the blend-mode branch, roughly fifty percent above a pure
        // remap of the same footprint.
        // Up to two bilinear taps averaged behind a per-row band test.
        "wire_removal" => 2.0,
        // Two fractal octaves, a central difference and a bilinear tap.
        "roughen_edges" => 4.0,
        // Nine weights, nine folded rows, and one CMYK round trip per pixel.
        "selective_color" => 2.0,
        // Fifty-six to a hundred and twelve nearest-neighbour taps with a
        // bracket decision per tap: the most expensive CPU kernel in the family.
        "stroke" | "mask_path_stroke" | "contour_lights_path" => 6.0,
        "particle_system" => 2.0,
        "stabilization_warp" => 4.0,
        "fill_matte" => 2.5,
        "channel_combiner_layer" => 3.0,
        "set_matte" => 3.0,
        "displacement_map" => 6.0,
        // One bilinear reference sample per blurred tap, then the matte.
        "difference_matte" => 6.0,
        // One reference sample, one luma pair, one chroma flip and the grade
        // mix; the reference is read straight, so there is no staging copy.
        "blend" => 2.0,
        // One auxiliary sample and the same single-texel grade, but the fifteen
        // operator branches, the 8-bit quantization and the overflow rule cost
        // more per pixel than the five blend modes, even in the scalar CPU
        // kernel.
        "compound_arithmetic" | "calculations" | "set_channels" => 2.6,
        // The map sample plus 25 bilinear premultiplied taps per pixel, and the
        // scalar kernel premultiplies the whole frame up front.
        "compound_blur" => 8.0,
        // The scalar kernel shades the frame in place without a premultiply pass and
        // reads four bilinear map taps per pixel for the central difference; that
        // sample count sits far below the compound-blur disc.
        "texturize" => 5.0,
        // The scalar kernel premultiplies the frame, resamples the
        // premultiplied copy with one bilinear read per window pixel, and
        // unassociates the whole frame again, so the two full-frame staging
        // passes dominate the single-draw arithmetic.
        "picture_in_picture" => 7.5,
        // The sliding histogram touches each window twice per axis.
        "median" => 3.0,
        // Same sliding histogram as the median plus the deviation gate.
        "dust_scratches" => 3.0,
        // Thirteen f64 Newton iterations in the worst case; far above a remap.
        "bezier_warp" => 8.0,
        // Two transcendental chains, the matrix product and one per-pixel
        // unpremultiply.
        "vr_converter" => 70.0,
        "vr_rotate_sphere" => 6.0,
        // The same trigonometric chain as the sphere rotation, minus the
        // longitude wrap and the layout branch.
        "vr_sphere_to_plane" => 6.0,
        // One more matrix and the feather band per pixel than the sphere
        // projection, so the f64 chain is slightly above it.
        "vr_project_2d" => 7.0,
        "turbulent_displace" | "screen_keyer" | "matte_refine" => 4.0,
        "minimax" | "choker" | "find_edges" | "bevel" | "emboss" | "color_emboss" => 2.5,
        // Two separable minimum filters plus the softening and the composite,
        // all over a single alpha plane.
        "key_cleaner" => 2.5,
        // Two point estimates in the matte pass, one clamped read per choke or
        // feather tap, and the despill mix in the composite: the same tap budget
        // as key cleaner plus the estimate sampling.
        "inner_outer_key" => 6.0,
        // Two separable passes with a luma gate per tap: the same tap count as a
        // box blur, plus the dot product and the comparison.
        "smart_blur" => 4.0,
        "spatial_grain" => 5.0,
        "unsharp_mask" => 9.0,
        // Two separable tent passes over the radius plus the quantising
        // combine; the loop body is cheaper than smart blur's gated taps, so it
        // lands just under it.
        "cartoon" => 2.6,
        "bilateral_blur" => 200.0,
        _ => 2.0,
    }
}

/// GPU cost of one standalone full-raster point stage.
fn point_stage_ns(pixels: f64, operations: usize) -> f64 {
    let operations = f64::from(u32::try_from(operations).unwrap_or(u32::MAX));
    GPU_PASS_OVERHEAD_NS + pixels * GPU_POINT_NS_PER_PX * operations.max(1.0)
}

/// GPU cost of copying one finished stage into a table resource.
fn copy_out_ns(pixels: f64) -> f64 {
    pixels * 32.0 / GPU_EFFECTIVE_BANDWIDTH_BYTES_PER_NS
}

/// GPU cost of uploading a CPU-resident layer source.
fn upload_ns(pixels: f64) -> f64 {
    GPU_SOURCE_UPLOAD_SETUP_NS + pixels * 16.0 / GPU_EFFECTIVE_BANDWIDTH_BYTES_PER_NS
}

/// CPU cost of uploading the composited frame back to the GPU.
fn cpu_upload_full_ns(pixels: f64) -> f64 {
    CPU_FRAME_UPLOAD_SETUP_NS + pixels * 16.0 / CPU_UPLOAD_BANDWIDTH_BYTES_PER_NS
}

#[cfg(test)]
mod tests {
    use mondrian_effects::{
        ChannelBlurDirection, ChannelBlurGrade, EffectFrameExtent, EffectGpuPointOp,
        EffectRasterBounds, TwirlGrade,
    };

    use super::*;

    #[test]
    fn shadow_highlight_prunes_a_single_manual_mask_and_shares_equal_windows() {
        use mondrian_effects::{ShadowHighlightGrade, ShadowHighlightParameters};
        let make = |auto, radius, amount| EffectGpuSpatialPass::ShadowHighlight {
            grade: ShadowHighlightGrade::new(
                ShadowHighlightParameters {
                    auto_amounts: auto,
                    shadow_radius: 10.,
                    highlight_radius: radius,
                    highlight_amount: amount,
                    ..Default::default()
                },
                mondrian_core::WorkingColorSpace::LinearRec709,
            )
            .unwrap(),
        };
        for rate in [cpu_ns_per_px, gpu_ns_per_px] {
            assert_eq!(rate(&make(false, 100., 0.)), rate(&make(false, 10., 100.)));
            assert!(rate(&make(false, 10., 100.)) < rate(&make(false, 100., 100.)));
            assert!(rate(&make(false, 100., 100.)) < rate(&make(true, 100., 100.)));
        }
    }

    #[test]
    fn integrated_color_prunes_unused_passes_from_both_cost_estimates() {
        use mondrian_effects::{IntegratedColorGrade, IntegratedColorParameters};
        let make = |blur| EffectGpuSpatialPass::IntegratedColor {
            grade: IntegratedColorGrade::new(
                IntegratedColorParameters {
                    hsl_blur: blur,
                    hsl_show_mask: true,
                    hsl_set_color: [0.1, 0.4, 0.3, 1.],
                    ..Default::default()
                },
                mondrian_core::WorkingColorSpace::LinearRec709,
            )
            .unwrap()
            .into(),
        };
        for rate in [gpu_ns_per_px, cpu_ns_per_px] {
            assert!(rate(&make(0.)) < rate(&make(1.)));
            assert_eq!(rate(&make(1.)), rate(&make(20.)));
            assert!(rate(&make(20.)) < rate(&make(1000.)));
        }
    }

    #[test]
    fn film_grain_cost_tracks_fields_and_temporal_interpolation() {
        use mondrian_effects::{FilmGrainGrade, FilmGrainParameters};
        for (monochrome, time, samples) in [
            (true, 2.0, 1),
            (true, 2.5, 2),
            (false, 2.0, 3),
            (false, 2.5, 6),
        ] {
            let grade = FilmGrainGrade::new(
                FilmGrainParameters {
                    monochrome,
                    animation_smoothly: 1.,
                    ..Default::default()
                },
                time,
            )
            .unwrap();
            assert_eq!(grade.lattice_samples(), samples);
            let pass = EffectGpuSpatialPass::FilmGrain { grade: grade.into(), origin: [0, 0] };
            assert_eq!(gpu_ns_per_px(&pass), 1. + 0.5 * f64::from(samples));
            assert_eq!(cpu_ns_per_px(&pass), 4. + 2. * f64::from(samples));
        }
    }

    fn spatial_stage(
        pass: EffectGpuSpatialPass,
        passes: u32,
        width: u32,
        height: u32,
    ) -> GpuSpatialStagePlan {
        let input_extent = EffectFrameExtent::new(width, height);
        let output_extent = EffectRasterBounds::from_extent(input_extent)
            .checked_apply(pass.raster_change())
            .unwrap()
            .extent();
        GpuSpatialStagePlan::Spatial {
            scratch_textures: passes,
            draw_passes: passes.max(1),
            draw_pixels: u64::from(passes.max(1))
                * u64::from(output_extent.width())
                * u64::from(output_extent.height()),
            horizontal_halo: pass.horizontal_halo(),
            vertical_halo: pass.vertical_halo(),
            input_bounds: EffectRasterBounds::from_extent(input_extent),
            output_extent,
            pass,
        }
    }

    /// Resolve the plan the way `gpu_spatial_chain_plan` would for these stages.
    fn chain_plan(stages: Vec<GpuSpatialStagePlan>) -> GpuSpatialChainPlan {
        let mut spatial_passes = 0_u32;
        let mut point_stages = 0_u32;
        let mut largest = 0_u32;
        for stage in &stages {
            match stage {
                GpuSpatialStagePlan::Spatial { scratch_textures, .. } => {
                    spatial_passes = spatial_passes.saturating_add(*scratch_textures);
                    largest = largest.max(*scratch_textures);
                }
                GpuSpatialStagePlan::PointOps { .. } => {
                    point_stages = point_stages.saturating_add(1);
                }
            }
        }
        GpuSpatialChainPlan {
            stages,
            mask_path_strokes: Default::default(),
            particle_systems: Default::default(),
            paint_packets: Default::default(),
            dead_pixel_packets: Default::default(),
            liquify_packets: Default::default(),
            pixel_burst_packets: Default::default(),
            spatial_passes,
            point_stages,
            stage_outputs: Default::default(),
            scratch_textures: usize::try_from(largest).unwrap_or(usize::MAX).saturating_add(1),
            scratch_bytes: 0,
            scratch_extents: 1,
            direct_scratch_textures: 0,
            output_bounds: mondrian_effects::EffectRasterBounds::from_extent(
                mondrian_effects::EffectFrameExtent::new(0, 0),
            ),
        }
    }

    /// A one-pass Twirl chain, matching the `9x7` compositor fixture.
    fn twirl_plan(width: u32, height: u32) -> GpuSpatialChainPlan {
        let grade = TwirlGrade::new(45.0, 80.0, [width as f32 * 0.5, height as f32 * 0.5])
            .expect("valid twirl grade");
        chain_plan(vec![spatial_stage(
            EffectGpuSpatialPass::Twirl { grade },
            1,
            width,
            height,
        )])
    }

    #[test]
    fn cost_chooses_gpu_for_a_single_cheap_pass() {
        let plan = twirl_plan(9, 7);
        let choice = choose_spatial_chain(&plan, 9, 7, true, SpatialChainPreference::Auto);

        assert!(
            choice.use_gpu,
            "a one-pass chain on a GPU source must stay on the GPU"
        );
        assert_eq!(choice.reason, SpatialChainChoiceReason::GpuCheaper);
        assert!(
            choice.gpu_us < choice.cpu_us,
            "GPU estimate must be the cheaper one"
        );
    }

    #[test]
    fn cost_chooses_gpu_for_a_4k_blur_chain() {
        let grade = ChannelBlurGrade::new(12.0, 12.0, 12.0, 12.0, 0.5, ChannelBlurDirection::Both)
            .expect("valid channel blur grade");
        let plan = chain_plan(vec![spatial_stage(
            EffectGpuSpatialPass::ChannelBlur { grade },
            2,
            3840,
            2160,
        )]);
        let choice = choose_spatial_chain(&plan, 3840, 2160, true, SpatialChainPreference::Auto);

        assert!(
            choice.use_gpu,
            "a 4K separable blur is far cheaper on the GPU"
        );
        assert_eq!(choice.reason, SpatialChainChoiceReason::GpuCheaper);
        assert!(choice.cpu_us > choice.gpu_us);
    }

    #[test]
    fn cost_charges_expanded_stages_and_uploads_the_original_source() {
        use mondrian_effects::GrowBoundsGrade;

        let expansion =
            EffectGpuSpatialPass::GrowBounds { grade: GrowBoundsGrade::new(4.0).unwrap() };
        let later_expansion =
            EffectGpuSpatialPass::GrowBounds { grade: GrowBoundsGrade::new(2.0).unwrap() };
        let plan = chain_plan(vec![
            spatial_stage(expansion.clone(), 1, 10, 6),
            GpuSpatialStagePlan::PointOps {
                operations: vec![EffectGpuPointOp::Grain { amount: 0.05 }],
            },
            spatial_stage(later_expansion.clone(), 1, 18, 14),
        ]);
        let (source_pixels, first_pixels, final_pixels) = (60.0, 252.0, 396.0);
        let (gpu, cpu) = estimate_ns(&plan, 10, 6, false);
        let expected_gpu = GPU_CHAIN_SETUP_NS
            + first_pixels * gpu_ns_per_px(&expansion)
            + GPU_PASS_OVERHEAD_NS
            + copy_out_ns(first_pixels)
            + point_stage_ns(first_pixels, 1)
            + final_pixels * gpu_ns_per_px(&later_expansion)
            + GPU_PASS_OVERHEAD_NS
            + copy_out_ns(final_pixels)
            + upload_ns(source_pixels);
        let expected_cpu = CPU_CHAIN_SETUP_NS
            + first_pixels * cpu_ns_per_px(&expansion)
            + final_pixels * cpu_ns_per_px(&later_expansion)
            + source_pixels * CPU_COMPOSITE_NS_PER_PX
            + cpu_upload_full_ns(source_pixels);
        assert!((gpu - expected_gpu).abs() < 1.0e-8);
        assert!((cpu - expected_cpu).abs() < 1.0e-8);
    }

    #[test]
    fn cost_chooses_cpu_when_the_source_is_on_the_cpu_and_the_chain_is_one_point_stage() {
        let plan = chain_plan(vec![GpuSpatialStagePlan::PointOps {
            operations: vec![EffectGpuPointOp::Grain { amount: 0.05 }],
        }]);
        let choice = choose_spatial_chain(&plan, 1, 1, false, SpatialChainPreference::Auto);

        assert!(
            !choice.use_gpu,
            "the upload dominates a 1x1 CPU-resident source"
        );
        assert!(
            matches!(choice.reason, SpatialChainChoiceReason::CpuCheaper { margin } if margin > 0.0),
            "unexpected reason {:?}",
            choice.reason
        );
        assert!(choice.cpu_us * CPU_CHOICE_HYSTERESIS < choice.gpu_us);
    }

    #[test]
    fn forced_preferences_override_the_estimate() {
        let plan = twirl_plan(9, 7);
        let forced_gpu = choose_spatial_chain(&plan, 9, 7, true, SpatialChainPreference::ForceGpu);
        assert!(forced_gpu.use_gpu);
        assert_eq!(
            forced_gpu.reason,
            SpatialChainChoiceReason::Forced(SpatialChainPreference::ForceGpu)
        );

        // The tiny CPU-resident point chain the estimate rejects.
        let point_plan = chain_plan(vec![GpuSpatialStagePlan::PointOps {
            operations: Vec::new(),
        }]);
        let forced_cpu =
            choose_spatial_chain(&point_plan, 1, 1, false, SpatialChainPreference::ForceCpu);
        assert!(!forced_cpu.use_gpu);
        assert_eq!(
            forced_cpu.reason,
            SpatialChainChoiceReason::Forced(SpatialChainPreference::ForceCpu)
        );
        let auto = choose_spatial_chain(&point_plan, 1, 1, false, SpatialChainPreference::Auto);
        assert!(!auto.use_gpu);
        assert_ne!(auto.reason, forced_cpu.reason);
    }

    #[test]
    fn plan_blockers_always_choose_cpu() {
        let blocker = GpuSpatialChainBlocker::ScratchBudgetExceeded {
            required_bytes: 1_064_000_000,
            budget_bytes: super::super::GPU_SPATIAL_SCRATCH_BUDGET_BYTES,
        };
        for preference in [
            SpatialChainPreference::Auto,
            SpatialChainPreference::ForceGpu,
            SpatialChainPreference::ForceCpu,
        ] {
            let choice = choose_spatial_chain_for_plan(Err(&blocker), 3840, 2160, true, preference);
            assert!(
                !choice.use_gpu,
                "{preference:?} must not override a refused chain"
            );
            assert_eq!(
                choice.reason,
                SpatialChainChoiceReason::PlanUnavailable(blocker.clone())
            );
            assert_eq!(choice.estimated_savings_us(), 0.0);
        }
    }

    #[test]
    fn hysteresis_prevents_a_flip_within_15_percent() {
        let gpu_ns = 1_000_000.0;

        // The CPU is only 5% cheaper, which is inside the band: the GPU keeps
        // the frame instead of flapping on measurement noise.
        let inside = decide(gpu_ns, gpu_ns * 0.95, SpatialChainPreference::Auto);
        assert!(
            inside.use_gpu,
            "a 5% saving is inside the 15% hysteresis band"
        );
        assert_eq!(inside.reason, SpatialChainChoiceReason::GpuCheaper);

        // The same holds when the CPU is the more expensive candidate.
        let dearer = decide(gpu_ns, gpu_ns * 1.05, SpatialChainPreference::Auto);
        assert!(dearer.use_gpu);

        // Past the band the estimate does flip.
        let flipped = decide(gpu_ns, gpu_ns * 0.80, SpatialChainPreference::Auto);
        assert!(!flipped.use_gpu);
        assert!(matches!(
            flipped.reason,
            SpatialChainChoiceReason::CpuCheaper { margin } if (margin - 0.2).abs() < 1e-9
        ));
    }

    #[test]
    fn cost_preference_parses_the_environment_override() {
        assert_eq!(
            SpatialChainPreference::parse("auto"),
            Some(SpatialChainPreference::Auto)
        );
        assert_eq!(
            SpatialChainPreference::parse("GPU"),
            Some(SpatialChainPreference::ForceGpu)
        );
        assert_eq!(
            SpatialChainPreference::parse(" cpu "),
            Some(SpatialChainPreference::ForceCpu)
        );
        assert_eq!(SpatialChainPreference::parse("gpu-ish"), None);
        assert_eq!(SpatialChainPreference::parse(""), None);
        for preference in [
            SpatialChainPreference::Auto,
            SpatialChainPreference::ForceGpu,
            SpatialChainPreference::ForceCpu,
        ] {
            assert_eq!(
                SpatialChainPreference::parse(preference.as_str()),
                Some(preference)
            );
        }
    }

    #[test]
    fn cost_diagnostics_record_both_directions() {
        let plan = twirl_plan(9, 7);
        let gpu = choose_spatial_chain(&plan, 9, 7, true, SpatialChainPreference::Auto);
        let cpu = choose_spatial_chain(&plan, 9, 7, true, SpatialChainPreference::ForceCpu);
        let mut diagnostics = SpatialChainChoiceDiagnostics::default();
        diagnostics.record(&gpu);
        diagnostics.record(&cpu);
        assert_eq!(diagnostics.gpu_choices, 1);
        assert_eq!(diagnostics.cpu_choices, 1);
        assert!(diagnostics.estimated_savings_us > 0);
        assert!(!diagnostics.is_empty());
        let mut again = SpatialChainChoiceDiagnostics::default();
        again.accumulate(diagnostics);
        assert_eq!(again, diagnostics);
    }
}
