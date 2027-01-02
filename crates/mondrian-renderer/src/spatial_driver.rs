//! GPU spatial effect chain admission planning and scratch-texture pooling.
//!
//! A lowered [`CompiledEffectGpuPipeline`] is a per-layer chain of spatial
//! kernels and standalone fused point stages. The compositor can execute that
//! chain on one layer's own working raster, but admission must be decidable
//! before any command is recorded: [`gpu_spatial_chain_plan`] is a pure function
//! that resolves every stage up front, and [`GpuSpatialScratchPool`] owns the
//! ping-pong rasters a chain rotates through.
//!
//! The driver boundary is straight alpha in, straight alpha out. Nothing here
//! premultiplies or unpremultiplies: each spatial kernel performs its own
//! premultiply/unpremultiply pair internally (see `spatial_pass_gpu`), and the
//! point stages and copy-out are bit-exact with respect to coverage.

use std::collections::HashMap;

use mondrian_effects::{
    CompiledEffectGpuPipeline, EffectFrameExtent, EffectGpuPointOp, EffectGpuSpatialPass,
    EffectGpuStage, EffectGraphNodeId, EffectRasterBounds,
};

use crate::product_gpu_working_texture_format;
use crate::spatial_pass_gpu::{EffectSpatialGpu, EffectSpatialGpuError};

mod budget;
pub mod cost;

pub use cost::{
    choose_spatial_chain, choose_spatial_chain_for_plan, SpatialChainChoice,
    SpatialChainChoiceDiagnostics, SpatialChainChoiceReason, SpatialChainPreference,
};

/// Retained scratch-texture byte budget for one compositor pool (512 MiB).
pub const GPU_SPATIAL_SCRATCH_BUDGET_BYTES: u64 = 512 * 1024 * 1024;

/// Largest raster edge a spatial chain admits without consulting a device.
///
/// `8192` is the WebGPU guaranteed `max_texture_dimension_2d`, so rejecting a
/// larger layer keeps admission independent of the physical adapter.
pub const GPU_SPATIAL_MAX_RASTER_DIMENSION: u32 = 8192;

/// Bytes per pixel of the fixed `Rgba32Float` spatial working format.
const GPU_SPATIAL_BYTES_PER_PIXEL: u64 = 16;

/// One destination can always be the frame-table output. Multiple rotating
/// planes require an independent pool and a final copy to the table.
pub(crate) const fn needs_spatial_pool(planes: u32) -> bool {
    planes > 1
}

/// One resolved stage of a GPU spatial effect chain.
#[derive(Debug, Clone, PartialEq)]
pub enum GpuSpatialStagePlan {
    /// Fused pointwise operations recorded as one standalone full-raster pass.
    PointOps {
        /// Fused operations in graph order.
        operations: Vec<EffectGpuPointOp>,
    },
    /// One spatial kernel with independently budgeted draws and temporary planes.
    Spatial {
        /// Kernel to record.
        pass: EffectGpuSpatialPass,
        /// Exact layer placement of the grid read by the stage.
        input_bounds: EffectRasterBounds,
        /// Grid written by the stage.
        output_extent: EffectFrameExtent,
        /// Plane count for the recording API. Zero and one write directly to the table.
        scratch_textures: u32,
        /// Render passes executed, including direct-output stages.
        draw_passes: u32,
        /// Sum of the pixel areas written by the render passes.
        draw_pixels: u64,
        /// Horizontal halo the kernel may read outside its output texel.
        ///
        /// `u32::MAX` marks a kernel that may read any pixel of the frame; this
        /// driver always records the full layer raster, so the value is inert
        /// today and load-bearing only for a future tiled driver.
        horizontal_halo: u32,
        /// Vertical halo the kernel may read outside its output texel.
        vertical_halo: u32,
    },
}

impl GpuSpatialStagePlan {
    /// Spatial kernel of this stage, when it is not a point stage.
    pub fn spatial_pass(&self) -> Option<&EffectGpuSpatialPass> {
        match self {
            Self::PointOps { .. } => None,
            Self::Spatial { pass, .. } => Some(pass),
        }
    }

    /// Fused point operations of this stage, when it is not a spatial kernel.
    pub fn point_operations(&self) -> Option<&[EffectGpuPointOp]> {
        match self {
            Self::PointOps { operations } => Some(operations),
            Self::Spatial { .. } => None,
        }
    }
}

/// Fully resolved admission plan for one GPU spatial effect chain.
#[derive(Debug, Clone, PartialEq)]
pub struct GpuSpatialChainPlan {
    /// Stages in lowering order; the driver must execute them as written.
    pub stages: Vec<GpuSpatialStagePlan>,
    /// Total spatial draw passes across every spatial stage.
    pub spatial_passes: u32,
    /// Number of standalone point stages.
    pub point_stages: u32,
    /// Pool request per extent. Direct and standalone point passes need no pool.
    pub scratch_textures: usize,
    /// Pooled texture bytes and all stage-private workspaces, excluding table outputs.
    pub scratch_bytes: u64,
    /// Every output retained in the frame table until the chain completes.
    pub(crate) stage_outputs: crate::GpuVisualFrameActiveTextureDemand,
    /// Distinct raster extents recorded by pooled spatial stages.
    pub(crate) scratch_extents: usize,
    /// Directly allocated working images. They count against active texture
    /// grants but must never inflate the reusable pool request.
    pub(crate) direct_scratch_textures: u64,
    // Retained immutable payloads are keyed by lowered stage index.
    pub(crate) mask_path_strokes:
        HashMap<usize, std::sync::Arc<crate::mask_path_stroke_gpu::StrokeLayout>>,
    pub(crate) particle_systems:
        HashMap<usize, std::sync::Arc<crate::particle_system_gpu::ParticleGpuLayout>>,
    pub(crate) paint_packets:
        HashMap<usize, std::sync::Arc<mondrian_effects::paint::PaintGpuPacket>>,
    pub(crate) dead_pixel_packets:
        HashMap<usize, std::sync::Arc<mondrian_effects::dead_pixel_fixer::DeadPixelGpuPacket>>,
    pub(crate) liquify_packets:
        HashMap<usize, std::sync::Arc<mondrian_effects::liquify::LiquifyPacket>>,
    pub(crate) pixel_burst_packets:
        HashMap<usize, std::sync::Arc<mondrian_effects::pixel_burst::PixelBurstPacket>>,
    /// Final raster dimensions and pixel origin relative to the input layer.
    pub output_bounds: EffectRasterBounds,
}

impl GpuSpatialChainPlan {
    /// A linear, full-raster chain can alternate its destinations. The previous
    /// layer has already sampled its last destination when the next layer starts.
    /// Keep private planes, skipped stages and changes of grid or usage out.
    pub(crate) fn alternating_output_extent(&self) -> Option<EffectFrameExtent> {
        let extent = self.output_bounds.extent();
        (self.stage_outputs.textures == self.stages.len() as u64
            && self.mask_path_strokes.is_empty()
            && self.particle_systems.is_empty()
            && self.paint_packets.is_empty()
            && self.stages.iter().all(|stage| match stage {
                GpuSpatialStagePlan::PointOps { .. } => true,
                GpuSpatialStagePlan::Spatial {
                    input_bounds,
                    output_extent,
                    scratch_textures,
                    pass,
                    ..
                } => {
                    *scratch_textures == 1
                        && input_bounds.extent() == extent
                        && *output_extent == extent
                        && !EffectSpatialGpu::requires_storage_output(pass)
                }
            }))
        .then_some(extent)
    }

    /// Pooled images across raster sizes plus private intermediate textures.
    pub(crate) fn scratch_texture_demand(&self) -> Option<u64> {
        self.scratch_textures
            .checked_mul(self.scratch_extents)
            .and_then(|n| u64::try_from(n).ok())
            .and_then(|n| n.checked_add(self.direct_scratch_textures))
    }

    /// Scratch textures as the pool's `u32` request.
    pub fn scratch_texture_request(&self) -> u32 {
        u32::try_from(self.scratch_textures).unwrap_or(u32::MAX)
    }
}

/// Why a lowered spatial pipeline cannot be executed as a GPU chain.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GpuSpatialChainBlocker {
    /// The pipeline has no stages to execute.
    #[error("spatial effect chain has no executable stages")]
    EmptyChain,
    /// An auxiliary stage has no admitted raster for its required slot.
    #[error("spatial chain requires auxiliary slot {slot}")]
    MissingAuxiliaryInput {
        /// Graph-declared slot.
        slot: u32,
    },
    /// A spatial kernel has no GPU implementation, or its pass table is unknown.
    #[error("spatial pass `{pass}` cannot run on the GPU: {detail}")]
    UnsupportedPass {
        /// Kernel or guard that refused.
        pass: &'static str,
        /// Full failure text.
        detail: String,
    },
    /// A point stage contains the geometry-only `Crop` operation.
    #[error("point stage contains a Crop geometry operation at node {node_id:?}")]
    CropInPointStage {
        /// Graph node that owns the rejected operation.
        node_id: EffectGraphNodeId,
    },
    /// The layer raster exceeds the largest extent admission can promise.
    #[error("spatial chain extent {width}x{height} exceeds the {limit} px limit")]
    ExtentExceedsDeviceLimit {
        /// Requested raster width.
        width: u32,
        /// Requested raster height.
        height: u32,
        /// Admitted maximum edge.
        limit: u32,
    },
    /// The resolved scratch pool would exceed the retained-byte budget.
    #[error("spatial chain needs {required_bytes} scratch bytes, budget is {budget_bytes}")]
    ScratchBudgetExceeded {
        /// Bytes the resolved chain requires.
        required_bytes: u64,
        /// Bytes the pool may retain.
        budget_bytes: u64,
    },
}

impl GpuSpatialChainBlocker {
    /// Machine-readable code for diagnostics.
    pub fn code(&self) -> &'static str {
        match self {
            Self::EmptyChain => "spatial_chain_empty",
            Self::MissingAuxiliaryInput { .. } => "spatial_auxiliary_missing",
            Self::UnsupportedPass { .. } => "spatial_pass_unsupported",
            Self::CropInPointStage { .. } => "spatial_crop_in_point_stage",
            Self::ExtentExceedsDeviceLimit { .. } => "spatial_extent_exceeds_device_limit",
            Self::ScratchBudgetExceeded { .. } => "spatial_scratch_budget_exceeded",
        }
    }
}

/// Resolve a lowered spatial pipeline into an executable chain plan.
///
/// Pure: no device is consulted and no command is recorded. Every stage's
/// texture-pass count is resolved here, so a chain that reaches the compositor
/// has already proven it can allocate and run every stage.
pub fn gpu_spatial_chain_plan(
    pipeline: &CompiledEffectGpuPipeline,
    width: u32,
    height: u32,
) -> Result<GpuSpatialChainPlan, GpuSpatialChainBlocker> {
    gpu_spatial_chain_plan_with_auxiliary(pipeline, width, height, &[])
}

/// Plan a primary chain with the caller's admitted external texture slots.
pub fn gpu_spatial_chain_plan_with_auxiliary(
    pipeline: &CompiledEffectGpuPipeline,
    width: u32,
    height: u32,
    auxiliary_slots: &[u32],
) -> Result<GpuSpatialChainPlan, GpuSpatialChainBlocker> {
    if width == 0 || height == 0 {
        // An empty raster has no chain to run; the compositor rejects zero-sized
        // composites before this point, so this is a defensive refusal.
        return Err(GpuSpatialChainBlocker::EmptyChain);
    }
    if width > GPU_SPATIAL_MAX_RASTER_DIMENSION || height > GPU_SPATIAL_MAX_RASTER_DIMENSION {
        return Err(GpuSpatialChainBlocker::ExtentExceedsDeviceLimit {
            width,
            height,
            limit: GPU_SPATIAL_MAX_RASTER_DIMENSION,
        });
    }

    let mut stages = Vec::with_capacity(pipeline.stages().len());
    let mut mask_path_strokes = HashMap::new();
    let mut particle_systems = HashMap::new();
    let mut paint_packets = HashMap::new();
    let mut dead_pixel_packets = HashMap::new();
    let mut liquify_packets = HashMap::new();
    let mut pixel_burst_packets = HashMap::new();
    let mut spatial_passes = 0_u32;
    let mut point_stages = 0_u32;
    let mut largest_plane_count = 0_u32;
    let mut single_plane_working_set = 0_u64;
    let mut direct_scratch_textures = 0_u64;
    let mut retain_planes = |count: u64| {
        direct_scratch_textures = direct_scratch_textures.saturating_add(count);
    };
    let mut output_bounds = EffectRasterBounds::from_extent(EffectFrameExtent::new(width, height));
    let primary_extent = output_bounds.extent();
    let mut workspace = budget::ChainWorkspace::new(primary_extent);
    let mut scratch_extents = std::collections::HashSet::new();
    for stage in pipeline.stages() {
        match stage {
            EffectGpuStage::PointOps { operations, node_ids } => {
                if let Some(index) = operations
                    .iter()
                    .position(|operation| matches!(operation, EffectGpuPointOp::Crop { .. }))
                {
                    // A standalone full-raster point pass would silently drop the
                    // crop geometry that the layer draw folds into its source rect.
                    let node_id = node_ids
                        .get(index)
                        .or_else(|| node_ids.first())
                        .copied()
                        .unwrap_or(EffectGraphNodeId(0));
                    return Err(GpuSpatialChainBlocker::CropInPointStage { node_id });
                }
                point_stages = point_stages.saturating_add(1);
                // Standalone point stages render into a fresh table resource.
                // Their dynamic uniforms belong to the compositor page arena.
                workspace.table_output(output_bounds.extent());
                stages.push(GpuSpatialStagePlan::PointOps { operations: operations.clone() });
            }
            EffectGpuStage::Spatial { pass, .. } => {
                if pass.auxiliary_slot() == Some(None) {
                    return Err(GpuSpatialChainBlocker::UnsupportedPass {
                        pass: pass.name(),
                        detail: "a graph-local auxiliary input requires the graph dispatcher"
                            .into(),
                    });
                }
                for slot in pass.external_slots() {
                    if !auxiliary_slots.contains(&slot) {
                        return Err(GpuSpatialChainBlocker::MissingAuxiliaryInput { slot });
                    }
                }
                let input_bounds = output_bounds;
                let input_extent = input_bounds.extent();
                output_bounds =
                    output_bounds.checked_apply(pass.raster_change()).ok_or_else(|| {
                        GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "output raster geometry overflow".into(),
                        }
                    })?;
                let output = output_bounds.extent();
                if output.width() > GPU_SPATIAL_MAX_RASTER_DIMENSION
                    || output.height() > GPU_SPATIAL_MAX_RASTER_DIMENSION
                {
                    return Err(GpuSpatialChainBlocker::ExtentExceedsDeviceLimit {
                        width: output.width(),
                        height: output.height(),
                        limit: GPU_SPATIAL_MAX_RASTER_DIMENSION,
                    });
                }
                let mut minimum_draw_passes = 1;
                let mut exact_draw_pixels = None;
                let storage_payload = |bytes| {
                    if !crate::storage_remap::StorageRemap::fits(bytes, &wgpu::Limits::default()) {
                        return Err(GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "Spatial payload exceeds device storage limits".into(),
                        });
                    }
                    Ok(Some(bytes))
                };
                let mut resolved = pass.clone();
                if let EffectGpuSpatialPass::Plasma { controls, sampling } = &mut resolved {
                    if sampling.is_none() {
                        return Err(GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "Plasma requires image sampling".into(),
                        });
                    }
                    **controls = controls.with_stage(primary_extent, output_bounds);
                }
                if let EffectGpuSpatialPass::PointTrails { grade, .. } = &mut resolved {
                    // Bind once to the original layer and the current half-pixel origin.
                    // Budget admission and direct recording must index the same tiles.
                    *grade = std::sync::Arc::new(grade.with_stage(primary_extent, output_bounds));
                }
                let direct_controls = match &resolved {
                    EffectGpuSpatialPass::MotionWarp { grade } => {
                        storage_payload(grade.gpu_payload_bytes())?
                    }
                    EffectGpuSpatialPass::PointTrails { .. } => {
                        let plan =
                            crate::point_trails_gpu::plan(&resolved, output).map_err(|error| {
                                GpuSpatialChainBlocker::UnsupportedPass {
                                    pass: pass.name(),
                                    detail: error.to_string(),
                                }
                            })?;
                        if !plan.fits(&wgpu::Limits::default()) {
                            return Err(GpuSpatialChainBlocker::UnsupportedPass {
                                pass: pass.name(),
                                detail: "Point trail storage exceeds device limits".into(),
                            });
                        }
                        exact_draw_pixels = Some(plan.draw_pixels);
                        Some(plan.scratch_bytes)
                    }
                    EffectGpuSpatialPass::GaussianBlur { .. }
                    | EffectGpuSpatialPass::BoxBlur { .. } => {
                        let plan =
                            crate::spatial_pass_gpu::BoxBlurPlan::new(pass).map_err(|error| {
                                GpuSpatialChainBlocker::UnsupportedPass {
                                    pass: pass.name(),
                                    detail: error.to_string(),
                                }
                            })?;
                        minimum_draw_passes = plan.draws();
                        retain_planes(u64::from(plan.planes().saturating_sub(1)));
                        Some(plan.scratch_bytes(output))
                    }
                    EffectGpuSpatialPass::DirectionalBlur { length, direction_degrees } => {
                        let plan =
                            mondrian_effects::DirectionalBlurPlan::new(*length, *direction_degrees)
                                .ok_or_else(|| GpuSpatialChainBlocker::UnsupportedPass {
                                    pass: pass.name(),
                                    detail: "invalid directional blur parameters".into(),
                                })?;
                        if let Some(axis) = crate::spatial_pass_gpu::BoxBlurPlan::axial(plan) {
                            retain_planes(u64::from(axis.planes().saturating_sub(1)));
                            Some(axis.scratch_bytes(output))
                        } else {
                            storage_payload(plan.gpu_packet_byte_limit())?
                        }
                    }
                    EffectGpuSpatialPass::ShadowHighlight { grade } => {
                        let budget = crate::shadow_highlight_gpu::budget(
                            grade,
                            output,
                            1,
                            &wgpu::Limits::default(),
                        )
                        .ok_or_else(|| {
                            GpuSpatialChainBlocker::UnsupportedPass {
                                pass: pass.name(),
                                detail: "shadow/highlight window exceeds device limits".into(),
                            }
                        })?;
                        minimum_draw_passes = budget.draws;
                        retain_planes(budget.textures);
                        // One luma histogram, optional mass scan, two sliding passes
                        // and a single 256-lane reduction of the clip anchors.
                        exact_draw_pixels = Some(
                            (3 + u64::from(grade.parameters().auto_amounts))
                                * u64::from(output.width())
                                * u64::from(output.height())
                                + 256,
                        );
                        Some(budget.bytes)
                    }
                    EffectGpuSpatialPass::AutoCorrect { grade } => {
                        let budget = crate::auto_correct_gpu::budget(
                            grade,
                            output,
                            1,
                            &wgpu::Limits::default(),
                        )
                        .filter(|_| grade.execution_admission().is_ok())
                        .ok_or_else(|| {
                            GpuSpatialChainBlocker::UnsupportedPass {
                                pass: pass.name(),
                                detail: "histogram limits or unresolved temporal window".into(),
                            }
                        })?;
                        minimum_draw_passes = budget.draws;
                        // The detector works on its fitted grid, never a full-frame
                        // pyramid. Charge one output vector per device invocation.
                        let inference = grade.face_metering().map_or(0, |profile| {
                            mondrian_effects::face_detection::FacePlan::new(profile, output)
                                .steps()
                                .iter()
                                .map(|s| u64::from(s[1]) * u64::from(s[2]) * u64::from(s[3] / 4))
                                .sum::<u64>()
                                + 64
                        });
                        exact_draw_pixels = Some(
                            2 * u64::from(output.width()) * u64::from(output.height())
                                + inference
                                + 768
                                + if grade.neutral_midtones() > 0. {
                                    2 * 768
                                } else {
                                    0
                                },
                        );
                        Some(budget.bytes)
                    }
                    EffectGpuSpatialPass::SphereGrid { grade } => {
                        let plan = crate::spatial_pass_gpu::SphereGridPlan::new(*grade, output)
                            .ok_or_else(|| GpuSpatialChainBlocker::UnsupportedPass {
                                pass: pass.name(),
                                detail: "ball projection exceeds address, precision or work limits"
                                    .into(),
                            })?;
                        minimum_draw_passes = plan.dispatches();
                        exact_draw_pixels = Some(plan.draw_pixels());
                        Some(plan.scratch_bytes())
                    }
                    EffectGpuSpatialPass::PaintBucket { grade } => {
                        let plan = crate::spatial_pass_gpu::PaintBucketPlan::new(*grade, output)
                            .ok_or_else(|| GpuSpatialChainBlocker::UnsupportedPass {
                                pass: pass.name(),
                                detail: "paint bucket component address space exceeded".into(),
                            })?;
                        minimum_draw_passes = plan.dispatches();
                        exact_draw_pixels = Some(plan.draw_pixels());
                        Some(plan.scratch_bytes())
                    }
                    EffectGpuSpatialPass::Equalize { grade } => {
                        let plan = crate::equalize_gpu::EqualizePlan::new(*grade, output)
                            .ok_or_else(|| GpuSpatialChainBlocker::UnsupportedPass {
                                pass: pass.name(),
                                detail: "equalize histogram counter capacity exceeded".into(),
                            })?;
                        minimum_draw_passes = crate::equalize_gpu::EqualizePlan::DISPATCHES;
                        exact_draw_pixels = Some(plan.draw_pixels());
                        Some(crate::equalize_gpu::EqualizePlan::SCRATCH_BYTES)
                    }
                    EffectGpuSpatialPass::EyedropperFill { grade } => {
                        let plan = crate::spatial_pass_gpu::EyedropperPlan::new(
                            *grade,
                            output.width(),
                            output.height(),
                            &wgpu::Limits::default(),
                        )
                        .map_err(|error| {
                            GpuSpatialChainBlocker::UnsupportedPass {
                                pass: pass.name(),
                                detail: error.to_string(),
                            }
                        })?;
                        minimum_draw_passes = plan.draws();
                        exact_draw_pixels = Some(plan.draw_pixels());
                        Some(plan.scratch_bytes())
                    }
                    EffectGpuSpatialPass::KeyMatte { producer, feather, .. } => {
                        minimum_draw_passes = producer.gpu_pass_count();
                        let size = [output.width(), output.height()];
                        if let mondrian_effects::GpuMatteSelection::QualifierKeyer(keyer) = producer
                            && !crate::spatial_pass_gpu::qualifier_keyer::fits(
                                keyer,
                                size,
                                &wgpu::Limits::default(),
                            )
                        {
                            return Err(GpuSpatialChainBlocker::UnsupportedPass {
                                pass: pass.name(),
                                detail: "qualifier matte exceeds device binding limits".into(),
                            });
                        }
                        let mut bytes =
                            producer.scratch_bytes(u64::from(size[0]) * u64::from(size[1]));
                        if feather.is_some() {
                            retain_planes(1);
                            let blur_draws =
                                2 * mondrian_effects::box_blur::MatteFeatherKernel::ITERATIONS;
                            minimum_draw_passes += blur_draws + 1;
                            let raster = u64::from(output.width())
                                .saturating_mul(u64::from(output.height()))
                                .saturating_mul(GPU_SPATIAL_BYTES_PER_PIXEL);
                            bytes = bytes
                                .saturating_add(raster)
                                .saturating_add(
                                    u64::from(blur_draws) * EffectSpatialGpu::SPATIAL_UNIFORM_BYTES,
                                )
                                .saturating_add(
                                    crate::gpu_compositor::MASK_COMPOSITE_CONTROL_BYTES,
                                );
                        }
                        Some(bytes)
                    }
                    EffectGpuSpatialPass::Sharpen { grade } => {
                        Some(std::mem::size_of_val(&grade.gpu_controls()) as u64)
                    }
                    EffectGpuSpatialPass::Split { grade } => {
                        storage_payload(grade.projection_bytes(output.width(), output.height()))?
                    }
                    EffectGpuSpatialPass::Magnify { .. } => {
                        storage_payload(mondrian_effects::MagnifyGrade::gpu_upload_bytes(
                            output.width(),
                            output.height(),
                        ))?
                    }
                    EffectGpuSpatialPass::RadialBlur { grade } => storage_payload(
                        grade.projection_bytes(output.width(), output.height()).max(48) as u64,
                    )?,
                    EffectGpuSpatialPass::LensDistortion { grade } => {
                        storage_payload(grade.gpu_upload_bytes(output.width(), output.height()))?
                    }
                    EffectGpuSpatialPass::LensFlare { .. } => {
                        storage_payload(mondrian_effects::LensFlareGrade::GPU_BYTES)?
                    }
                    EffectGpuSpatialPass::IntegratedColor { grade } => {
                        let plan = grade.device_plan();
                        minimum_draw_passes = plan.draws();
                        retain_planes(
                            crate::spatial_pass_gpu::IntegratedColorGpu::scratch_textures(plan),
                        );
                        Some(crate::spatial_pass_gpu::IntegratedColorGpu::scratch_bytes(
                            plan,
                            [output.width(), output.height()],
                        ))
                    }
                    EffectGpuSpatialPass::FilmGrain { grade, .. } => {
                        storage_payload(grade.gpu_upload_bytes(output.width(), output.height()))?
                    }
                    EffectGpuSpatialPass::SimpleWireRemoval { grade } => {
                        storage_payload(grade.gpu_upload_bytes(output.width(), output.height()))?
                    }
                    EffectGpuSpatialPass::WaveWarp { grade } => {
                        storage_payload(grade.gpu_upload_bytes(output.width(), output.height()))?
                    }
                    EffectGpuSpatialPass::Plasma { .. } => storage_payload(
                        mondrian_effects::plasma::PlasmaGpuControls::gpu_upload_bytes(
                            output.width(),
                            output.height(),
                        ),
                    )?,
                    EffectGpuSpatialPass::Scatter { .. } => {
                        storage_payload(mondrian_effects::ScatterGrade::GPU_BYTES)?
                    }
                    EffectGpuSpatialPass::BrushStrokes { .. } => {
                        storage_payload(mondrian_effects::BrushStrokesGrade::GPU_BYTES)?
                    }
                    EffectGpuSpatialPass::Ripple { .. } => {
                        storage_payload(mondrian_effects::RippleGrade::gpu_upload_bytes(
                            output.width(),
                            output.height(),
                        ))?
                    }
                    EffectGpuSpatialPass::Spherize { .. } => {
                        storage_payload(mondrian_effects::SpherizeGrade::gpu_upload_bytes(
                            output.width(),
                            output.height(),
                        ))?
                    }
                    EffectGpuSpatialPass::PolarCoordinates { grade } => {
                        storage_payload(grade.gpu_upload_bytes(output.width()))?
                    }
                    EffectGpuSpatialPass::Twirl { .. } => {
                        storage_payload(mondrian_effects::TwirlGrade::gpu_upload_bytes(
                            output.width(),
                            output.height(),
                        ))?
                    }
                    EffectGpuSpatialPass::Mirror { .. } => {
                        storage_payload(mondrian_effects::MirrorGrade::gpu_upload_bytes(
                            output.width(),
                            output.height(),
                        ))?
                    }
                    EffectGpuSpatialPass::ThreeWayColor { grade } => {
                        let plan = crate::spatial_pass_gpu::ThreeWayColorPlan::new(grade);
                        minimum_draw_passes = plan.draws();
                        retain_planes(plan.scratch_textures());
                        Some(plan.scratch_bytes(output))
                    }
                    EffectGpuSpatialPass::ChromaticAberration { amount } => {
                        let plan = crate::spatial_pass_gpu::PrismPlan::Legacy(*amount);
                        storage_payload(plan.packet_bytes(output.width(), output.height()))?
                    }
                    EffectGpuSpatialPass::PrismBlur { grade } => {
                        let plan = crate::spatial_pass_gpu::PrismPlan::Prism(*grade);
                        minimum_draw_passes = plan.draws();
                        let bytes = plan.packet_bytes(output.width(), output.height());
                        retain_planes(u64::from(plan.scratch_planes() > 1));
                        let intermediate = if plan.scratch_planes() > 1 {
                            u64::from(output.width())
                                * u64::from(output.height())
                                * GPU_SPATIAL_BYTES_PER_PIXEL
                        } else {
                            0
                        };
                        storage_payload(bytes)?.map(|controls| controls + intermediate)
                    }
                    EffectGpuSpatialPass::Bulge { .. } => {
                        storage_payload(mondrian_effects::BulgeGrade::gpu_upload_bytes(
                            output.width(),
                            output.height(),
                        ))?
                    }
                    EffectGpuSpatialPass::MotionTile { .. } => storage_payload(
                        crate::storage_remap::motion_tile_bytes(output.width(), output.height()),
                    )?,
                    EffectGpuSpatialPass::Kaleidoscope { .. } => storage_payload(
                        mondrian_effects::KaleidoscopeGrade::gpu_upload_bytes(output.height()),
                    )?,
                    EffectGpuSpatialPass::Mosaic { grade } => {
                        let plan = crate::mosaic_gpu::MosaicPlan::new(*grade, output);
                        minimum_draw_passes = plan.draws();
                        exact_draw_pixels = Some(plan.draw_pixels());
                        retain_planes(u64::from(plan.draws() - 1));
                        Some(plan.scratch_bytes())
                    }
                    EffectGpuSpatialPass::DropShadow { grade } => {
                        let plan = crate::drop_shadow_gpu::ShadowPlan::new(*grade, output);
                        minimum_draw_passes = plan.draws();
                        exact_draw_pixels = Some(plan.draw_pixels());
                        retain_planes(plan.scratch_textures());
                        Some(plan.scratch_bytes())
                    }
                    EffectGpuSpatialPass::GamutLimiter { .. } => {
                        Some(EffectSpatialGpu::GAMUT_LIMITER_BYTES)
                    }
                    EffectGpuSpatialPass::VrConverter { grade } => {
                        if !grade.accepts_input(input_extent) {
                            return Err(GpuSpatialChainBlocker::UnsupportedPass {
                                pass: pass.name(),
                                detail: "incomplete packed projection".into(),
                            });
                        }
                        Some(EffectSpatialGpu::SPATIAL_UNIFORM_BYTES)
                    }
                    EffectGpuSpatialPass::CropZoom { .. }
                    | EffectGpuSpatialPass::Convolution { .. }
                    | EffectGpuSpatialPass::Emboss { .. }
                    | EffectGpuSpatialPass::ColorEmboss { .. }
                    | EffectGpuSpatialPass::FindEdges { .. }
                    | EffectGpuSpatialPass::Offset { .. }
                    | EffectGpuSpatialPass::ColorOffset { .. }
                    | EffectGpuSpatialPass::Bevel { .. }
                    | EffectGpuSpatialPass::Flip { .. } => {
                        Some(EffectSpatialGpu::SPATIAL_UNIFORM_BYTES)
                    }
                    EffectGpuSpatialPass::EnvironmentMap { sampling: None, .. }
                    | EffectGpuSpatialPass::SurfaceMap { sampling: None, .. }
                    | EffectGpuSpatialPass::LightingEffects { sampling: None, .. } => {
                        return Err(GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "mapped surface requires image sampling".into(),
                        });
                    }
                    EffectGpuSpatialPass::EnvironmentMap { .. } => {
                        Some(crate::mapped_surface_gpu::ENVIRONMENT_MAP_CONTROL_BYTES)
                    }
                    EffectGpuSpatialPass::SurfaceMap { .. } => {
                        Some(crate::mapped_surface_gpu::SURFACE_MAP_CONTROL_BYTES)
                    }
                    EffectGpuSpatialPass::LightingEffects { .. } => {
                        Some(crate::mapped_surface_gpu::LIGHTING_CONTROL_BYTES)
                    }
                    _ => None,
                };
                let passes = if let EffectGpuSpatialPass::DetailPreservingUpscale { grade } = pass {
                    let plan = crate::detail_preserving_upscale_gpu::UpscaleGpuPlan::new(
                        *grade,
                        input_extent,
                    )
                    .filter(|plan| plan.fits(&wgpu::Limits::default()))
                    .ok_or_else(|| {
                        GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "upscale pyramid exceeds the texture or binding limits".into(),
                        }
                    })?;
                    retain_planes(u64::from(plan.passes.saturating_sub(1)));
                    minimum_draw_passes = plan.passes;
                    exact_draw_pixels = Some(plan.draw_pixels);
                    workspace.dedicated(output, plan.working_bytes, plan.scratch_bytes);
                    0
                } else if let EffectGpuSpatialPass::ParticleSystem {
                    particles,
                    blend,
                    paths,
                    sampling,
                    texture,
                } = pass
                {
                    let reject = |detail| GpuSpatialChainBlocker::UnsupportedPass {
                        pass: pass.name(),
                        detail,
                    };
                    let sampling = sampling.ok_or_else(|| {
                        reject("actual source image sampling was not bound".into())
                    })?;
                    let raster =
                        mondrian_effects::particle_system::ParticleRaster::prepare_with_paths(
                            particles,
                            input_extent,
                            sampling,
                            paths.clone(),
                        )
                        .map_err(|error| reject(error.to_string()))?;
                    let limits = wgpu::Limits::default();
                    let index_limit =
                        limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
                    let index_limit = if blend.uses_tiled_cpu() {
                        index_limit
                            .min(mondrian_effects::particle_system::PARTICLE_BRUSH_INDEX_BYTES)
                    } else {
                        index_limit
                    };
                    let checkpoint = || Ok::<_, std::convert::Infallible>(());
                    let index = if texture.is_some() && raster.wave_image().is_none() {
                        raster.textured_tile_index(index_limit, checkpoint)
                    } else {
                        raster.tile_index(index_limit, checkpoint)
                    }
                    .map_err(|error| reject(error.to_string()))?;
                    let layout = crate::particle_system_gpu::ParticleGpuLayout::new(
                        &raster,
                        index,
                        *blend,
                        texture.is_some(),
                    )
                    .map_err(|error| reject(error.to_string()))?;
                    layout.check_limits(&limits).map_err(|error| reject(error.to_string()))?;
                    if layout.is_empty() {
                        minimum_draw_passes = 0;
                    } else {
                        workspace.direct(output, layout.payload_bytes());
                    }
                    particle_systems.insert(stages.len(), std::sync::Arc::new(layout));
                    0
                } else if pass.multi_source_slots().is_some() || pass.data_plane().is_some() {
                    // The projection belongs to the original layer. Freeze the stage's
                    // true origin once, before both budget admission and recording.
                    if let EffectGpuSpatialPass::Caustics { grade, .. } = &mut resolved
                        && grade.requires_projection()
                        && output_bounds.origin_half_pixels() != [0, 0]
                    {
                        *grade = std::sync::Arc::new(grade.with_stage(output_bounds));
                    }
                    let plan = if let Some((grade, _)) = resolved.data_plane() {
                        crate::data_plane_gpu::plan(grade, output)
                    } else {
                        crate::multi_source_gpu::plan(&resolved, output)
                    }
                    .map_err(|error| {
                        GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: error.to_string(),
                        }
                    })?;
                    if !plan.fits(&wgpu::Limits::default()) {
                        return Err(GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "Multi-source stage exceeds device buffer limits".into(),
                        });
                    }
                    minimum_draw_passes = plan.draws;
                    retain_planes(u64::from(plan.private_textures));
                    exact_draw_pixels = Some(plan.draw_pixels);
                    workspace.dedicated(output, plan.working_bytes(output), plan.scratch_bytes);
                    0
                } else if matches!(pass, EffectGpuSpatialPass::Glass { .. }) {
                    let plan =
                        crate::glass_gpu::GlassGpuPlan::new(pass, primary_extent, output_bounds)
                            .map_err(|error| GpuSpatialChainBlocker::UnsupportedPass {
                                pass: pass.name(),
                                detail: error.to_string(),
                            })?;
                    if !plan.fits(&wgpu::Limits::default()) {
                        return Err(GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "Glass exceeds texture or light storage limits".into(),
                        });
                    }
                    retain_planes(u64::from(plan.draws - 1));
                    minimum_draw_passes = plan.draws;
                    exact_draw_pixels = Some(plan.draw_pixels);
                    workspace.dedicated(output, plan.working_bytes, plan.scratch_bytes);
                    0
                } else if matches!(pass, EffectGpuSpatialPass::VectorBlur { .. }) {
                    let plan = crate::glass_gpu::VectorBlurGpuPlan::new(
                        pass,
                        primary_extent,
                        output_bounds,
                    )
                    .map_err(|error| {
                        GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: error.to_string(),
                        }
                    })?;
                    if !plan.fits(&wgpu::Limits::default()) {
                        return Err(GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "Vector Blur exceeds texture or uniform limits".into(),
                        });
                    }
                    retain_planes(u64::from(plan.draws - 1));
                    minimum_draw_passes = plan.draws;
                    exact_draw_pixels = Some(plan.draw_pixels);
                    workspace.dedicated(output, plan.working_bytes, plan.scratch_bytes);
                    0
                } else if matches!(pass, EffectGpuSpatialPass::CameraLensBlur { .. }) {
                    let plan = crate::camera_lens_blur_gpu::LensBlurGpuBudget::new(
                        pass,
                        output,
                        &wgpu::Limits::default(),
                    )
                    .map_err(|error| {
                        GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: error.to_string(),
                        }
                    })?;
                    retain_planes(1);
                    minimum_draw_passes = plan.mips + 1;
                    exact_draw_pixels = Some(plan.draw_pixels);
                    workspace.dedicated(output, plan.working_bytes, plan.scratch_bytes);
                    0
                } else if let Some(payload) = direct_controls {
                    workspace.direct(output, payload);
                    0
                } else if let EffectGpuSpatialPass::Paint { grade, sampling } = pass {
                    let sampling =
                        sampling.ok_or_else(|| GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "Paint requires image sampling".into(),
                        })?;
                    let packet = grade
                        .gpu_packet(primary_extent, output_bounds, sampling)
                        .map_err(|error| GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: error.to_string(),
                        })?;
                    if packet.is_empty() {
                        minimum_draw_passes = 0;
                    } else {
                        if !crate::paint_gpu::PaintGpu::packet_fits(
                            &packet,
                            &wgpu::Limits::default(),
                        ) {
                            return Err(GpuSpatialChainBlocker::UnsupportedPass {
                                pass: pass.name(),
                                detail: "Paint exceeds device storage limits".into(),
                            });
                        }
                        workspace.direct(output, packet.upload_bytes());
                    }
                    paint_packets.insert(stages.len(), std::sync::Arc::new(packet));
                    0
                } else if let EffectGpuSpatialPass::OcioColorSpaceTransform { route } = pass {
                    let pixels =
                        u64::from(output.width()).saturating_mul(u64::from(output.height()));
                    let pass_count = route.pass_count() as u64;
                    let raster_bytes = pixels.saturating_mul(GPU_SPATIAL_BYTES_PER_PIXEL);
                    let intermediate = pass_count.saturating_sub(1);
                    retain_planes(intermediate);
                    workspace.direct(output, raster_bytes.saturating_mul(intermediate));
                    minimum_draw_passes = pass_count as u32;
                    exact_draw_pixels = Some(pixels.saturating_mul(pass_count));
                    0
                } else if let EffectGpuSpatialPass::DeadPixelFixer { grade, sampling } = pass {
                    let sampling =
                        sampling.ok_or_else(|| GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "Dead Pixel Fixer requires image sampling".into(),
                        })?;
                    let packet = grade
                        .gpu_packet(primary_extent, output_bounds, sampling)
                        .map_err(|error| GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: error.to_string(),
                        })?;
                    if !crate::dead_pixel_fixer_gpu::DeadPixelFixerGpu::packet_fits(
                        &packet,
                        &wgpu::Limits::default(),
                    ) {
                        return Err(GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "Dead Pixel Fixer exceeds device storage limits".into(),
                        });
                    }
                    let payload = 32
                        + packet
                            .storage_bytes()
                            .into_iter()
                            .zip([48, 8, 4])
                            .map(|(size, minimum)| size.max(minimum))
                            .sum::<u64>();
                    workspace.direct(output, payload);
                    dead_pixel_packets.insert(stages.len(), std::sync::Arc::new(packet));
                    0
                } else if let EffectGpuSpatialPass::PixelBurst { grade } = pass {
                    let limits = wgpu::Limits::default();
                    let limit = limits
                        .max_storage_buffer_binding_size
                        .min(limits.max_buffer_size)
                        .min(workspace.packet_capacity(output)?);
                    let packet = mondrian_effects::pixel_burst::PixelBurstPacket::prepare(
                        grade,
                        input_extent,
                        limit,
                    )
                    .ok_or_else(|| {
                        GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "Pixel Burst geometry exceeds its storage or tile work budget"
                                .into(),
                        }
                    })?;
                    workspace.direct(output, packet.upload_bytes());
                    pixel_burst_packets.insert(stages.len(), std::sync::Arc::new(packet));
                    0
                } else if let EffectGpuSpatialPass::Liquify { grade, sampling } = pass {
                    let sampling =
                        sampling.ok_or_else(|| GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "Liquify requires image sampling".into(),
                        })?;
                    let packet = grade
                        .gpu_packet(primary_extent, output_bounds, sampling)
                        .map_err(|error| GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: error.to_string(),
                        })?;
                    if !crate::storage_remap::StorageRemap::fits(
                        packet.upload_bytes(),
                        &wgpu::Limits::default(),
                    ) {
                        return Err(GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "Liquify exceeds device storage limits".into(),
                        });
                    }
                    workspace.direct(output, packet.upload_bytes());
                    liquify_packets.insert(stages.len(), packet);
                    0
                } else if let EffectGpuSpatialPass::FilmDamage { grade, sampling } = pass {
                    if sampling.is_none() {
                        return Err(GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "Film Damage requires image sampling".into(),
                        });
                    }
                    let raster_bytes = u64::from(output.width())
                        .saturating_mul(u64::from(output.height()))
                        .saturating_mul(GPU_SPATIAL_BYTES_PER_PIXEL);
                    let intermediate = u64::from(grade.has_blur());
                    let scratch = raster_bytes
                        .saturating_mul(intermediate)
                        .saturating_add(crate::film_damage_gpu::FILM_DAMAGE_CONTROL_BYTES);
                    retain_planes(intermediate);
                    workspace.direct(output, scratch);
                    minimum_draw_passes = 1 + u32::from(grade.has_blur());
                    0
                } else if let EffectGpuSpatialPass::AdvancedLightning { grade, sampling } = pass {
                    if sampling.is_none() {
                        return Err(GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "actual source image sampling was not bound".into(),
                        });
                    }
                    let geometry = crate::advanced_lightning_gpu::geometry_bytes(
                        **grade,
                        &wgpu::Limits::default(),
                    )
                    .map_err(|error| {
                        GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: error.to_string(),
                        }
                    })?;
                    workspace.direct(output, geometry);
                    0
                } else if matches!(pass, EffectGpuSpatialPass::LightRays { .. }) {
                    let plan = crate::light_rays_gpu::LightRaysGpuPlan::from_pass(pass, output)
                        .map_err(|error| GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: error.to_string(),
                        })?;
                    if !plan.fits(&wgpu::Limits::default()) {
                        return Err(GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "Light Rays exceeds texture or uniform limits".into(),
                        });
                    }
                    retain_planes(1);
                    minimum_draw_passes = plan.draws();
                    exact_draw_pixels = Some(plan.draw_pixels);
                    workspace.dedicated(output, plan.working_bytes, plan.scratch_bytes);
                    0
                } else if let EffectGpuSpatialPass::BilateralBlur { grade } = pass {
                    let plan = crate::bilateral_gpu::BilateralGpuPlan::new(
                        *grade,
                        output.width(),
                        output.height(),
                    )
                    .filter(|plan| {
                        plan.fits(wgpu::Limits::default().max_storage_buffer_binding_size)
                    })
                    .ok_or_else(|| {
                        GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "bilateral grid exceeds the storage binding limit".into(),
                        }
                    })?;
                    workspace.dedicated(output, plan.working_bytes, plan.scratch_bytes);
                    0
                } else if let Some(layout) =
                    crate::mask_path_stroke_gpu::StrokeLayout::prepare(pass, input_extent).map_err(
                        |detail| GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail,
                        },
                    )?
                {
                    let reject = |detail| GpuSpatialChainBlocker::UnsupportedPass {
                        pass: pass.name(),
                        detail,
                    };
                    crate::mask_path_stroke_gpu::check_limits(&layout, &wgpu::Limits::default())
                        .map_err(|error| reject(error.to_string()))?;
                    if layout.is_empty() {
                        minimum_draw_passes = 0;
                    } else {
                        workspace
                            .direct(output, crate::mask_path_stroke_gpu::payload_bytes(&layout));
                    }
                    mask_path_strokes.insert(stages.len(), std::sync::Arc::new(layout));
                    0
                } else if let EffectGpuSpatialPass::Smear { grade, sampling }
                | EffectGpuSpatialPass::Reshape { grade, sampling } = pass
                {
                    if sampling.is_none() {
                        return Err(GpuSpatialChainBlocker::UnsupportedPass {
                            pass: pass.name(),
                            detail: "actual source image sampling was not bound".into(),
                        });
                    }
                    workspace.direct(output, grade.gpu_payload_byte_limit(output));
                    0
                } else {
                    match EffectSpatialGpu::texture_pass_count(pass) {
                        Ok(passes) => {
                            match passes {
                                0 => workspace.direct(output, 0),
                                1 => {
                                    // The input and output are distinct frame-table handles.
                                    // Keep the per-kernel raster limit, without charging
                                    // either handle again as a pooled texture.
                                    single_plane_working_set = single_plane_working_set.max(
                                        texture_bytes(input_extent.width(), input_extent.height())
                                            .saturating_add(texture_bytes(
                                                output.width(),
                                                output.height(),
                                            )),
                                    );
                                    workspace.table_output(output);
                                }
                                _ => {
                                    scratch_extents.insert(output);
                                    workspace.table_output(output);
                                }
                            }
                            passes
                        }
                        Err(EffectSpatialGpuError::UnsupportedPass(name)) => {
                            return Err(GpuSpatialChainBlocker::UnsupportedPass {
                                pass: name,
                                detail: format!("spatial pass `{name}` has no GPU implementation"),
                            });
                        }
                        Err(error) => {
                            return Err(GpuSpatialChainBlocker::UnsupportedPass {
                                pass: "spatial_pass",
                                detail: error.to_string(),
                            });
                        }
                    }
                };
                // Stop retaining geometry and private planes as soon as
                // their subtotal alone is known to exceed the chain limit.
                workspace.remaining(0)?;
                // Draw cost is independent of how often a kernel reuses a plane.
                // Some kernels can even leave a reserved plane untouched.
                let draw_passes = match pass {
                    EffectGpuSpatialPass::Glow { grade } => {
                        2 + grade.dimensions().axis_count() * mondrian_effects::GLOW_BLUR_ITERATIONS
                    }
                    EffectGpuSpatialPass::ScreenKeyer { grade } => {
                        2 + 2
                            * (u32::from(grade.preblur() > 0.0)
                                + u32::from(grade.shrink_radius() > 0)
                                + u32::from(grade.edge_feather() > 0.0))
                    }
                    EffectGpuSpatialPass::MatteRefine { grade } => grade.pass_count(),
                    EffectGpuSpatialPass::Choker { .. } => 3,
                    EffectGpuSpatialPass::KeyCleaner { grade } => {
                        3 + u32::from(grade.chatter_pixels() > 0)
                    }
                    EffectGpuSpatialPass::InnerOuterKey { grade } => grade.draw_pass_count(),
                    EffectGpuSpatialPass::UnsharpMask { gain, .. } if *gain > 0.0 => {
                        2 * mondrian_effects::unsharp_mask::UNSHARP_MASK_BLUR_ITERATIONS + 1
                    }
                    _ => passes.max(minimum_draw_passes),
                };
                let draw_pixels = exact_draw_pixels.unwrap_or_else(|| {
                    u64::from(output.width()) * u64::from(output.height()) * u64::from(draw_passes)
                });
                spatial_passes = spatial_passes.saturating_add(draw_passes);
                largest_plane_count = largest_plane_count.max(passes);
                if let EffectGpuSpatialPass::FilmGrain { origin, .. } = &mut resolved {
                    // Keep the lattice fixed when an earlier stage expands
                    // the allocation beyond the original image.
                    *origin = output_bounds.origin();
                }
                stages.push(GpuSpatialStagePlan::Spatial {
                    pass: resolved,
                    input_bounds,
                    output_extent: output,
                    scratch_textures: passes,
                    draw_passes,
                    draw_pixels,
                    horizontal_halo: pass.horizontal_halo(),
                    vertical_halo: pass.vertical_halo(),
                });
            }
        }
    }
    if stages.is_empty() {
        return Err(GpuSpatialChainBlocker::EmptyChain);
    }

    // A nonempty pool needs one extra plane to avoid aliasing.
    let scratch_textures = if !needs_spatial_pool(largest_plane_count) {
        0
    } else {
        usize::try_from(largest_plane_count).unwrap_or(usize::MAX).saturating_add(1)
    };
    let pixels = scratch_extents.iter().fold(0u64, |pixels, extent| {
        pixels.saturating_add(u64::from(extent.width()) * u64::from(extent.height()))
    });
    let scratch_bytes = u64::try_from(scratch_textures)
        .unwrap_or(u64::MAX)
        .saturating_mul(pixels)
        .saturating_mul(GPU_SPATIAL_BYTES_PER_PIXEL);
    workspace.remaining(scratch_bytes.max(single_plane_working_set))?;

    Ok(GpuSpatialChainPlan {
        stages,
        spatial_passes,
        point_stages,
        scratch_textures,
        scratch_bytes: scratch_bytes.saturating_add(workspace.private_bytes),
        stage_outputs: workspace.outputs,
        scratch_extents: scratch_extents.len(),
        direct_scratch_textures,
        mask_path_strokes,
        particle_systems,
        paint_packets,
        dead_pixel_packets,
        liquify_packets,
        pixel_burst_packets,
        output_bounds,
    })
}

/// Retained scratch-texture evidence for one compositor pool.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GpuSpatialScratchPoolDiagnostics {
    /// Distinct raster extents currently retained.
    pub extents: u32,
    /// Scratch textures currently retained across every extent.
    pub retained_textures: u32,
    /// Bytes those retained textures occupy.
    pub retained_bytes: u64,
    /// Peak retained textures since pool construction.
    pub peak_textures: u32,
    /// Peak retained bytes since pool construction.
    pub peak_bytes: u64,
}

struct GpuSpatialScratchExtent {
    textures: Vec<wgpu::Texture>,
    last_used: u64,
}

/// Per-compositor pool of straight-alpha `Rgba32Float` spatial scratch rasters.
///
/// Entries are keyed by raster extent and only ever grow, so a frame that asks
/// for a chain it already ran allocates nothing. Extents are evicted least
/// recently used first before growing the pool. Oversized requests bypass retention.
pub struct GpuSpatialScratchPool {
    entries: HashMap<(u32, u32), GpuSpatialScratchExtent>,
    budget_bytes: u64,
    retained_bytes: u64,
    peak_textures: u32,
    peak_bytes: u64,
    tick: u64,
}

impl Default for GpuSpatialScratchPool {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuSpatialScratchPool {
    /// Create a pool with the product scratch-byte budget.
    pub fn new() -> Self {
        Self::with_budget(GPU_SPATIAL_SCRATCH_BUDGET_BYTES)
    }

    /// Create a pool with an explicit retained-byte budget.
    pub fn with_budget(budget_bytes: u64) -> Self {
        Self {
            entries: HashMap::new(),
            budget_bytes,
            retained_bytes: 0,
            peak_textures: 0,
            peak_bytes: 0,
            tick: 0,
        }
    }

    /// Acquire `count` scratch textures for one raster extent.
    ///
    /// A cacheable entry grows to `count` and is never shrunk, so repeated frames reuse
    /// the same backend textures. The returned textures are ordered and stable
    /// within an extent; a caller must not sample and render to the same index.
    pub fn acquire(
        &mut self,
        device: &wgpu::Device,
        width: u32,
        height: u32,
        count: u32,
    ) -> Vec<wgpu::Texture> {
        self.try_acquire_with(width, height, count, || {
            Ok::<_, std::convert::Infallible>(create_spatial_scratch(device, width, height))
        })
        .unwrap_or_else(|never| match never {})
    }

    /// Reuse planes within this pool's lifetime. A frame-scoped owner can
    /// allocate through its table while keeping the same pre-growth eviction.
    pub(crate) fn try_acquire_with<E>(
        &mut self,
        width: u32,
        height: u32,
        count: u32,
        mut allocate: impl FnMut() -> Result<wgpu::Texture, E>,
    ) -> Result<Vec<wgpu::Texture>, E> {
        if count == 0 {
            return Ok(Vec::new());
        }
        let key = (width, height);
        let wanted = count as usize;
        let bytes = texture_bytes(width, height);
        if bytes.saturating_mul(u64::from(count)) > self.budget_bytes {
            // An explicit retention grant may be smaller than a legal working
            // set. Return transient handles without evicting unrelated hot entries.
            return (0..count).map(|_| allocate()).collect();
        }
        let held = self.entries.get(&key).map_or(0, |entry| entry.textures.len());
        let growth = bytes * wanted.saturating_sub(held) as u64;
        // Release stale handles before allocating at the new resolution.
        self.make_room(key, growth);
        // A failed frame-table allocation must leave the cached extent and
        // retained-byte accounting in agreement.
        let additional = (held..wanted).map(|_| allocate()).collect::<Result<Vec<_>, E>>()?;
        let tick = self.next_tick();
        let entry = self
            .entries
            .entry(key)
            .or_insert_with(|| GpuSpatialScratchExtent { textures: Vec::new(), last_used: tick });
        entry.last_used = tick;
        entry.textures.extend(additional);
        let planes = entry.textures[..wanted].to_vec();
        self.retained_bytes += growth;
        self.observe_peak();
        Ok(planes)
    }

    /// Current retained-texture evidence.
    pub fn diagnostics(&self) -> GpuSpatialScratchPoolDiagnostics {
        let retained_textures =
            self.entries.values().map(|entry| entry.textures.len()).sum::<usize>();
        GpuSpatialScratchPoolDiagnostics {
            extents: u32::try_from(self.entries.len()).unwrap_or(u32::MAX),
            retained_textures: u32::try_from(retained_textures).unwrap_or(u32::MAX),
            retained_bytes: self.retained_bytes,
            peak_textures: self.peak_textures,
            peak_bytes: self.peak_bytes,
        }
    }

    /// Drop every retained extent.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.retained_bytes = 0;
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.saturating_add(1);
        self.tick
    }

    fn observe_peak(&mut self) {
        let retained = self.entries.values().map(|entry| entry.textures.len()).sum::<usize>();
        self.peak_textures = self.peak_textures.max(u32::try_from(retained).unwrap_or(u32::MAX));
        self.peak_bytes = self.peak_bytes.max(self.retained_bytes);
    }

    fn make_room(&mut self, keep: (u32, u32), growth: u64) {
        while self.retained_bytes > self.budget_bytes - growth {
            let victim = self
                .entries
                .iter()
                .filter(|(key, _)| **key != keep)
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| *key);
            let Some(victim) = victim else {
                // The extent that just grew cannot be evicted without breaking
                // the caller that asked for it.
                break;
            };
            if let Some(removed) = self.entries.remove(&victim) {
                let bytes =
                    texture_bytes(victim.0, victim.1).saturating_mul(removed.textures.len() as u64);
                self.retained_bytes = self.retained_bytes.saturating_sub(bytes);
            }
        }
    }
}

/// Bytes one `Rgba32Float` scratch texture occupies at this extent.
fn texture_bytes(width: u32, height: u32) -> u64 {
    u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(GPU_SPATIAL_BYTES_PER_PIXEL)
}

fn create_spatial_scratch(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("mondrian.effect-spatial.scratch"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: product_gpu_working_texture_format().to_wgpu(),
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_effects::{
        compile_reference_render_graph, lower_effect_graph_to_gpu_pipeline,
        ChromaticAberrationRemovalGrade, EffectGraphBuilderState, EffectRenderOp,
    };

    fn chromatic_aberration_removal_pipeline() -> CompiledEffectGpuPipeline {
        let grade = ChromaticAberrationRemovalGrade::new(5.0, -5.0, 10.0, [0.0, 1.0]).unwrap();
        let mut graph = EffectGraphBuilderState::new();
        graph.append_unary(EffectRenderOp::ChromaticAberrationRemoval { grade });
        let graph = compile_reference_render_graph(graph.finish()).unwrap();
        lower_effect_graph_to_gpu_pipeline(&graph).unwrap()
    }

    #[test]
    fn spatial_chain_counts_private_planes_independently_from_the_pool() {
        use mondrian_effects::{IntegratedColorGrade, IntegratedColorParameters, PrismBlurGrade};
        let mut graph = EffectGraphBuilderState::new();
        let grade = IntegratedColorGrade::new(
            IntegratedColorParameters {
                hsl_set_color: [0.8, 0.25, 0.1, 1.],
                hsl_blur: 12.,
                hsl_show_mask: true,
                ..Default::default()
            },
            mondrian_core::WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        graph.append_unary(EffectRenderOp::IntegratedColor { grade });
        graph.append_unary(EffectRenderOp::PrismBlur { grade: PrismBlurGrade::default() });
        graph.append_unary(EffectRenderOp::ChromaticAberrationRemoval {
            grade: ChromaticAberrationRemovalGrade::new(5.0, -5.0, 10.0, [0.0, 1.0]).unwrap(),
        });
        let graph = compile_reference_render_graph(graph.finish()).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let plan = gpu_spatial_chain_plan(&pipeline, 1280, 720).unwrap();
        // Grading uses one colour image and two masks. The optical pass
        // needs one more colour image. The last stage writes to the table.
        assert_eq!(plan.scratch_texture_request(), 0);
        assert_eq!(plan.direct_scratch_textures, 4);
        assert_eq!(plan.scratch_texture_demand(), Some(4));
    }

    #[test]
    fn spatial_chain_calibrated_grain_fits_dci_4k() {
        use mondrian_effects::grain_spatial::{GrainSpatialGrade, GrainSpatialShaping};
        let grade = GrainSpatialGrade::new(
            [0.025; 3],
            [1.0; 3],
            GrainSpatialShaping { size_bias: 1.0, ..Default::default() },
        )
        .unwrap();
        let mut graph = EffectGraphBuilderState::new();
        graph.append_unary(EffectRenderOp::SpatialGrain { grade });
        let graph = compile_reference_render_graph(graph.finish()).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let plan = gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
        assert_eq!(plan.spatial_passes, 1);
        assert_eq!(plan.scratch_textures, 0);
        assert_eq!(plan.scratch_bytes, 0);
        assert_eq!(plan.stage_outputs.bytes * 2, 283_115_520);
        assert!(matches!(
            gpu_spatial_chain_plan(&pipeline, 8192, 2160),
            Err(GpuSpatialChainBlocker::ScratchBudgetExceeded { .. })
        ));
    }

    #[test]
    fn spatial_chain_chromatic_aberration_removal_fits_dci_4k() {
        let plan =
            gpu_spatial_chain_plan(&chromatic_aberration_removal_pipeline(), 4096, 2160).unwrap();
        assert_eq!(plan.scratch_bytes, 0);
        assert_eq!(plan.stage_outputs.bytes * 2, 283_115_520);
        assert_eq!(plan.scratch_textures, 0);
        assert_eq!(plan.spatial_passes, 1);
        assert_eq!(plan.point_stages, 0);
        assert_eq!(plan.stages.len(), 1);
    }

    #[test]
    fn spatial_chain_chromatic_aberration_removal_rejects_an_over_budget_raster() {
        let error = gpu_spatial_chain_plan(&chromatic_aberration_removal_pipeline(), 8192, 2160)
            .unwrap_err();
        assert_eq!(
            error,
            GpuSpatialChainBlocker::ScratchBudgetExceeded {
                required_bytes: 566_231_040,
                budget_bytes: 536_870_912,
            }
        );
        assert_eq!(error.code(), "spatial_scratch_budget_exceeded");
    }

    #[test]
    fn spatial_chain_chromatic_aberration_removal_accepts_the_exact_budget_boundary() {
        let plan =
            gpu_spatial_chain_plan(&chromatic_aberration_removal_pipeline(), 8192, 2048).unwrap();
        assert_eq!(plan.scratch_bytes, 0);
        assert_eq!(plan.stage_outputs.bytes * 2, 536_870_912);
    }

    #[test]

    fn spatial_chain_point_trails_use_original_layer_after_growth_and_odd_upscale() {
        use mondrian_core::{ImageSampling, TimelineTime};
        use mondrian_effects::{
            point_trails::PointTrailsGrade,
            tracking::{
                trajectories::{PointSample, PointSeeds, PointTracks, TrackRequest},
                PointMatch, PointTrackingSettings,
            },
            DetailPreservingUpscaleGrade, GrowBoundsGrade, UpscaleAlpha,
        };

        let time = TimelineTime::new(0, 1).unwrap();
        let request = TrackRequest {
            reference: 0,
            seeds: PointSeeds::Automatic(1),
            matching: PointTrackingSettings::default(),
        };
        let sample = PointSample {
            time,
            observations: Box::new([PointMatch::Tracked {
                position: [0.25, 0.375],
                confidence: 1.,
                round_trip_error_px: 0.,
            }]),
        };
        let tracks: PointTracks = serde_json::from_value(serde_json::json!({
            "request": request, "raster": [32, 24], "samples": [sample],
        }))
        .unwrap();
        let grade = PointTrailsGrade::new(&tracks, time, 0).unwrap().unwrap();
        let mut graph = EffectGraphBuilderState::new();
        graph.append_unary(EffectRenderOp::GrowBounds { grade: GrowBoundsGrade::new(2.).unwrap() });
        graph.append_unary(EffectRenderOp::DetailPreservingUpscale {
            grade: DetailPreservingUpscaleGrade::new(125., 0., 0., UpscaleAlpha::Bilinear).unwrap(),
        });
        graph.append_unary(EffectRenderOp::PointTrails { grade: std::sync::Arc::new(grade) });
        let graph = compile_reference_render_graph(graph.finish()).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        assert!(gpu_spatial_chain_plan(&pipeline, 32, 24).is_err());
        let pipeline = pipeline.with_image_sampling(ImageSampling::UNIT_SQUARE);
        let plan = gpu_spatial_chain_plan(&pipeline, 32, 24).unwrap();
        assert_eq!(plan.output_bounds.origin_half_pixels(), [-13, -11]);
        let Some(GpuSpatialStagePlan::Spatial {
            pass: pass @ EffectGpuSpatialPass::PointTrails { grade, sampling: Some(sampling) },
            output_extent,
            scratch_textures,
            draw_pixels,
            ..
        }) = plan.stages.last()
        else {
            panic!("missing bound track stage")
        };
        assert_eq!(*output_extent, EffectFrameExtent::new(45, 35));
        assert_eq!(*scratch_textures, 0);
        assert!(EffectSpatialGpu::requires_storage_output(pass));
        let packet = grade.packet(*output_extent, *sampling).unwrap();
        assert_eq!(packet.marks[0][0], [14.5; 4]);
        assert_eq!(*draw_pixels, 45 * 35 + packet.candidate_pixels);
    }

    #[test]
    fn spatial_chain_scene_lighting_rebases_caustics_after_growth_before_admission() {
        use mondrian_core::{ImageSampling, SceneLightFalloff, SceneLightSample, SceneLightSource};
        use mondrian_effects::{
            caustics::{CausticsParameters, Light},
            CausticsGrade, GrowBoundsGrade, MultiSourceEffect, SceneLighting, SceneProjection,
        };
        use std::sync::Arc;
        let sampling = ImageSampling::UNIT_SQUARE;
        let key = Arc::new(
            SceneLighting::freeze(&[SceneLightSample {
                source: SceneLightSource::Point {
                    position: [4., 5., 6.],
                    falloff: SceneLightFalloff::None,
                },
                ..Default::default()
            }])
            .unwrap(),
        );
        let grade = CausticsGrade::new(CausticsParameters {
            light_type: Light::FirstSequence,
            ..Default::default()
        })
        .unwrap();
        let mut graph = EffectGraphBuilderState::new();
        graph.append_unary(EffectRenderOp::GrowBounds { grade: GrowBoundsGrade::new(2.).unwrap() });
        graph.append_multi_source(
            MultiSourceEffect::Caustics(Arc::new(grade.clone())),
            [None; 3],
        );
        let graph = compile_reference_render_graph(graph.finish())
            .unwrap()
            .bind_scene_lighting(Some(&key), None);
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph)
            .unwrap()
            .with_image_sampling(sampling);
        assert!(pipeline.requires_scene_projection());
        assert!(gpu_spatial_chain_plan(&pipeline, 16, 12).is_err());
        let projected = pipeline.with_scene_projection(Some(
            SceneProjection::from_layer([2., 1., 8., 0., -1., 3.], sampling).unwrap(),
        ));
        let plan = gpu_spatial_chain_plan(&projected, 16, 12).unwrap();
        let Some(GpuSpatialStagePlan::Spatial {
            pass: EffectGpuSpatialPass::Caustics { grade: actual, .. },
            ..
        }) = plan.stages.last()
        else {
            panic!("missing projected caustics stage")
        };
        let expected = grade.with_scene_lighting(key).with_projection(Some(
            SceneProjection::from_layer([2., 1., 2., 0., -1., 5.], sampling).unwrap(),
        ));
        assert_eq!(actual.as_ref(), &expected);
    }

    #[test]
    fn spatial_chain_glass_budgets_scalar_planes_at_maximum_softness() {
        use mondrian_effects::{GlassChannel, GlassEffectLight, GlassGrade, GlassMaterial};

        let grade = GlassGrade::new(
            GlassChannel::Lightness,
            500.0,
            25.0,
            100.0,
            100.0,
            [1.0; 3],
            GlassEffectLight::Distant { direction_degrees: -45.0, height: 65.0 },
            GlassMaterial {
                ambient: 50.0,
                diffuse: 50.0,
                specular: 50.0,
                roughness: 0.025,
                metal: 100.0,
            },
            false,
        )
        .unwrap();
        let mut graph = EffectGraphBuilderState::new();
        graph.append_unary(EffectRenderOp::Glass { grade, lighting: None, projection: None });
        let graph = compile_reference_render_graph(graph.finish()).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph)
            .unwrap()
            .with_image_sampling(mondrian_core::ImageSampling::UNIT_SQUARE);
        let plan = gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
        assert_eq!(plan.spatial_passes, 10);
        assert_eq!(plan.scratch_textures, 0);
        assert_eq!(plan.scratch_bytes, 47_202_592);
        assert_eq!(
            plan.output_bounds.extent(),
            EffectFrameExtent::new(4096, 2160)
        );
        assert!(matches!(
            gpu_spatial_chain_plan(&pipeline, 7680, 4320),
            Err(GpuSpatialChainBlocker::ScratchBudgetExceeded { .. })
        ));
    }

    #[test]
    fn spatial_chain_vr_converter_admits_only_complete_source_faces_and_exact_target_size() {
        use mondrian_effects::{VrConverterGrade, VrFrameLayout, VrProjection};
        let pipeline = |width| {
            let grade = VrConverterGrade::new(
                VrProjection::Cube,
                VrProjection::Fisheye,
                VrFrameLayout::OverUnder,
                width,
                180.,
                [0.; 3],
                false,
            )
            .unwrap();
            let mut graph = EffectGraphBuilderState::new();
            graph.append_unary(EffectRenderOp::VrConverter { grade });
            lower_effect_graph_to_gpu_pipeline(
                &compile_reference_render_graph(graph.finish()).unwrap(),
            )
            .unwrap()
        };
        let plan = gpu_spatial_chain_plan(&pipeline(257), 800, 400).unwrap();
        assert_eq!(
            plan.output_bounds.extent(),
            EffectFrameExtent::new(257, 514)
        );
        assert_eq!(plan.output_bounds.origin_half_pixels(), [543, -114]);
        assert_eq!(plan.spatial_passes, 1);
        assert_eq!(plan.scratch_textures, 0);
        assert_eq!(plan.scratch_bytes, EffectSpatialGpu::SPATIAL_UNIFORM_BYTES);
        assert!(matches!(
            gpu_spatial_chain_plan(&pipeline(257), 17, 3),
            Err(GpuSpatialChainBlocker::UnsupportedPass { .. })
        ));
        assert!(matches!(
            gpu_spatial_chain_plan(&pipeline(16384), 800, 400),
            Err(GpuSpatialChainBlocker::ExtentExceedsDeviceLimit { .. })
        ));
    }

    #[test]
    fn spatial_chain_detail_preserving_upscale_checks_extent_and_working_bytes() {
        use mondrian_effects::{DetailPreservingUpscaleGrade, UpscaleAlpha};

        let make_pipeline = |scale| {
            let mut graph = EffectGraphBuilderState::new();
            graph.append_unary(EffectRenderOp::DetailPreservingUpscale {
                grade: DetailPreservingUpscaleGrade::new(scale, 0.0, 50.0, UpscaleAlpha::Bicubic)
                    .unwrap(),
            });
            lower_effect_graph_to_gpu_pipeline(
                &compile_reference_render_graph(graph.finish()).unwrap(),
            )
            .unwrap()
        };
        let pipeline = make_pipeline(200.0);
        let admitted = gpu_spatial_chain_plan(&pipeline, 2048, 1080).unwrap();
        assert_eq!(
            admitted.output_bounds.extent(),
            EffectFrameExtent::new(4096, 2160)
        );
        assert_eq!(admitted.spatial_passes, 1);
        assert_eq!(admitted.scratch_textures, 0);
        assert_eq!(admitted.scratch_bytes, 16 + 8 * (4096 + 2160));
        assert!(matches!(
            gpu_spatial_chain_plan(&pipeline, 4096, 2160),
            Err(GpuSpatialChainBlocker::ScratchBudgetExceeded { .. })
        ));
        assert!(matches!(
            gpu_spatial_chain_plan(&make_pipeline(30_000.0), 1920, 1080),
            Err(GpuSpatialChainBlocker::ExtentExceedsDeviceLimit { .. })
        ));
    }

    #[test]
    fn spatial_chain_video_collage_sixty_four_tiles_use_one_direct_output() {
        use mondrian_effects::{
            compile_reference_render_graph, lower_effect_graph_to_gpu_pipeline,
            EffectGraphBuilderState, VideoCollageGrade,
        };
        let mut builder = EffectGraphBuilderState::new();
        builder.append_video_collage(
            VideoCollageGrade::new(8, 8, 8.0, 0.0, 0.0, [0.0, 0.0, 0.0, 1.0]).unwrap(),
            vec![None; 64],
        );
        let graph = compile_reference_render_graph(builder.finish()).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph)
            .unwrap()
            .with_image_sampling(mondrian_core::ImageSampling::UNIT_SQUARE);
        let plan = gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
        assert_eq!(plan.spatial_passes, 1);
        assert_eq!(plan.scratch_textures, 0);
        assert_eq!(plan.scratch_bytes, 64 * 96);
        assert_eq!(
            plan.output_bounds.extent(),
            EffectFrameExtent::new(4096, 2160)
        );
        assert!(matches!(
            gpu_spatial_chain_plan(&pipeline, 7680, 4320),
            Err(GpuSpatialChainBlocker::ScratchBudgetExceeded { .. })
        ));
    }

    #[test]
    fn spatial_chain_chromatic_aberration_removal_checks_device_extent_first() {
        let error = gpu_spatial_chain_plan(&chromatic_aberration_removal_pipeline(), 8193, 2160)
            .unwrap_err();
        assert_eq!(
            error,
            GpuSpatialChainBlocker::ExtentExceedsDeviceLimit {
                width: 8193,
                height: 2160,
                limit: 8192
            }
        );
    }

    #[test]
    fn spatial_chain_chromatic_aberration_removal_reports_the_halo_on_both_axes() {
        let plan =
            gpu_spatial_chain_plan(&chromatic_aberration_removal_pipeline(), 4096, 2160).unwrap();
        assert!(matches!(
            plan.stages.as_slice(),
            [GpuSpatialStagePlan::Spatial {
                pass: EffectGpuSpatialPass::ChromaticAberrationRemoval { .. },
                scratch_textures: 1,
                horizontal_halo: 16,
                vertical_halo: 16,
                input_bounds,
                output_extent,
                ..
            }] if input_bounds.extent() == EffectFrameExtent::new(4096, 2160)
                && *output_extent == input_bounds.extent()
        ));
    }

    #[test]
    fn spatial_chain_basic_3d_fits_dci_4k_with_full_frame_halo() {
        let grade = mondrian_effects::Basic3DGrade::new(24.0, -37.0, 20.0, 0.8).unwrap();
        let mut graph = EffectGraphBuilderState::new();
        graph.append_unary(EffectRenderOp::Basic3D { grade });
        let graph = compile_reference_render_graph(graph.finish()).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let plan = gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
        assert_eq!(plan.scratch_bytes, 0);
        assert_eq!(plan.stage_outputs.bytes * 2, 283_115_520);
        assert_eq!(plan.scratch_textures, 0);
        assert_eq!(plan.spatial_passes, 1);
        assert_eq!(plan.point_stages, 0);
        assert!(matches!(
            plan.stages.as_slice(),
            [GpuSpatialStagePlan::Spatial {
                pass: EffectGpuSpatialPass::Basic3D { .. },
                scratch_textures: 1,
                horizontal_halo: u32::MAX,
                vertical_halo: u32::MAX,
                ..
            }]
        ));
    }

    #[test]
    fn spatial_chain_unsharp_mask_reuses_two_planes_at_dci_4k() {
        let mut graph = EffectGraphBuilderState::new();
        graph.append_unary(EffectRenderOp::UnsharpMask {
            gain: 0.5,
            radius: 23.75,
            threshold: 0.03,
        });
        let graph = compile_reference_render_graph(graph.finish()).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let plan = gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
        assert_eq!(plan.spatial_passes, 7);
        assert_eq!(plan.scratch_textures, 3);
        assert_eq!(plan.scratch_bytes, 424_673_280);
        assert!(matches!(
            plan.stages.as_slice(),
            [GpuSpatialStagePlan::Spatial { scratch_textures: 2, draw_passes: 7, .. }]
        ));
    }

    #[test]
    fn spatial_chain_camera_view_fits_dci_4k_with_full_frame_halo() {
        let grade = mondrian_effects::CameraViewGrade::new(
            [22.0, -10.0, 16.0],
            580.0,
            2.0,
            110.0,
            [1.0; 4],
            0.5,
        )
        .unwrap();
        let mut graph = EffectGraphBuilderState::new();
        graph.append_unary(EffectRenderOp::CameraView { grade });
        let graph = compile_reference_render_graph(graph.finish()).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let plan = gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
        assert_eq!(plan.scratch_bytes, 0);
        assert_eq!(plan.stage_outputs.bytes * 2, 283_115_520);
        assert_eq!(plan.scratch_textures, 0);
        assert_eq!(plan.spatial_passes, 1);
        assert_eq!(plan.point_stages, 0);
        assert!(matches!(
            plan.stages.as_slice(),
            [GpuSpatialStagePlan::Spatial {
                pass: EffectGpuSpatialPass::CameraView { .. },
                scratch_textures: 1,
                horizontal_halo: u32::MAX,
                vertical_halo: u32::MAX,
                ..
            }]
        ));
    }

    #[test]
    fn spatial_chain_blanking_fill_budgets_only_the_textures_its_mode_uses() {
        use mondrian_effects::{BlankingFillGrade, BlankingFillMode, BlankingFillParameters};

        for (mode, passes, scratch_bytes) in [
            (BlankingFillMode::Stretch, 2_u32, 424_673_280),
            (BlankingFillMode::Warp, 1, 0),
        ] {
            let grade = BlankingFillGrade::new(BlankingFillParameters {
                mode,
                ..BlankingFillParameters::default()
            })
            .unwrap();
            let mut graph = EffectGraphBuilderState::new();
            graph.append_unary(EffectRenderOp::BlankingFill { grade });
            let graph = compile_reference_render_graph(graph.finish()).unwrap();
            let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
            let plan = gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
            assert_eq!(plan.scratch_bytes, scratch_bytes);
            assert_eq!(plan.scratch_textures, if passes == 1 { 0 } else { 3 });
            assert_eq!(plan.spatial_passes, passes);
            assert_eq!(plan.point_stages, 0);
            assert!(matches!(
                plan.stages.as_slice(),
                [GpuSpatialStagePlan::Spatial {
                    pass: EffectGpuSpatialPass::BlankingFill { .. },
                    scratch_textures,
                    horizontal_halo: u32::MAX,
                    vertical_halo: u32::MAX,
                    ..
                }] if *scratch_textures == passes
            ));
        }
    }
}
