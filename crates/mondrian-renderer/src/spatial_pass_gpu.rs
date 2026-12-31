//! GPU execution of built-in spatial effect passes.
//!
//! The effect graph lowering decides *which* spatial passes run and in which
//! order (`mondrian_effects::CompiledEffectGpuPipeline`). This module turns one
//! [`EffectGpuSpatialPass`] into render passes over working-format textures so a
//! spatial effect never has to leave the GPU when it owns GPU mathematics.
//!
//! Contract:
//! - Input and output are the product working format (`Rgba32Float`). The pass
//!   never quantizes to 8-bit and never changes the color domain.
//! - The working seam is straight alpha. Box blur is a linear filter, so the
//!   executor premultiplies on the first pass, keeps the intermediate
//!   premultiplied, and unpremultiplies on the last pass. That is exactly what
//!   the CPU kernel does and keeps transparent neighbors from tinting visible
//!   pixels.
//! - Edge behavior follows the authored `repeat_edge_pixels` flag: out-of-frame
//!   samples either repeat the edge pixel or count as zero coverage, and the
//!   divisor always uses the authored normalization `2r + 1 + 2f`.
//! - Directional blur integrates the line through the source's bilinear
//!   reconstruction. Axial exposures share the box machinery, oblique
//!   exposures use a symmetric stencil of integer offsets.

mod box_filter;
mod compute;
mod paint_bucket;
mod sphere_grid;
pub(crate) use box_filter::BoxBlurPlan;
pub(crate) use compute::{ImageStages, ScratchImageCompute};
pub(crate) use paint_bucket::PaintBucketPlan;
pub(crate) use sphere_grid::SphereGridPlan;
mod eyedropper_fill;
mod integrated_color;
pub(crate) use integrated_color::IntegratedColorGpu;
mod luma_key;
pub(crate) use eyedropper_fill::EyedropperPlan;
mod key_matte;
mod prism;
pub(crate) mod qualifier_keyer;
pub(crate) use prism::PrismPlan;
mod three_way_color;
pub(crate) use three_way_color::ThreeWayColorPlan;
mod pipelines;
use pipelines::{Kernel, Pipelines};

use mondrian_effects::box_blur::BoxKernel;
use mondrian_effects::{
    AuxiliaryCoordinateMapping, AuxiliaryFilter, AuxiliaryOutOfBounds, EffectGpuSpatialPass,
};
use wgpu::util::DeviceExt as _;

/// One GPU spatial pass could not be executed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum EffectSpatialGpuError {
    #[error(transparent)]
    DataMatte(#[from] mondrian_effects::data_plane::DataMatteError),
    #[error(transparent)]
    FieldDepth(#[from] mondrian_effects::field_depth::FieldDepthError),
    /// The pass has no GPU mathematics yet.
    #[error("spatial pass `{0}` has no GPU implementation")]
    UnsupportedPass(&'static str),
    /// The frame geometry is empty.
    #[error("spatial pass needs a non-empty frame")]
    EmptyFrame,
    /// This kernel requires a second raster supplied by its caller.
    #[error("spatial pass requires an auxiliary raster")]
    MissingAuxiliaryInput,
    /// The source adapter must bind the sampling of the selected grid.
    #[error("spatial pass requires the actual source image sampling")]
    MissingImageSampling,
    /// Building the bounded inverse lattice failed.
    #[error("{0}")]
    MaskDeformation(#[from] mondrian_effects::mask_deformation::MaskDeformationError),
    #[error(transparent)]
    Glass(#[from] mondrian_effects::GlassError),
    #[error(transparent)]
    VideoCollage(#[from] mondrian_effects::VideoCollageError),
    #[error(transparent)]
    CardField(#[from] mondrian_effects::CardFieldError),
    #[error(transparent)]
    Shatter(#[from] mondrian_effects::ShatterError),
    #[error(transparent)]
    Foam(#[from] mondrian_effects::FoamError),
    #[error(transparent)]
    WaveWorld(#[from] mondrian_effects::wave_world::WaveWorldError),
    #[error(transparent)]
    Fog3D(#[from] mondrian_effects::fog3d::Fog3DError),
    #[error(transparent)]
    Caustics(#[from] mondrian_effects::CausticsError),
    #[error(transparent)]
    FilmDamage(#[from] mondrian_effects::film_damage::FilmDamageError),
    #[error(transparent)]
    DeadPixelFixer(#[from] mondrian_effects::dead_pixel_fixer::DeadPixelFixerError),
    #[error(transparent)]
    Liquify(#[from] mondrian_effects::liquify::LiquifyError),
    #[error(transparent)]
    PointTrails(#[from] mondrian_effects::point_trails::PointTrailsError),
}

/// Reusable pipelines for GPU spatial effect passes.
pub(crate) struct EffectSpatialGpu {
    wide_box: std::sync::OnceLock<box_filter::WideBox>,
    sharpen: std::sync::OnceLock<compute::Sharpen>,
    qualifier_keyer: qualifier_keyer::KeyerGpu,
    chroma_key: std::sync::OnceLock<compute::ImageCompute<[[f32; 4]; 3]>>,
    eyedropper_fill: std::sync::OnceLock<eyedropper_fill::EyedropperGpu>,
    luma_key: std::sync::OnceLock<compute::ImageCompute<[[u32; 4]; 2]>>,
    bilateral: std::sync::OnceLock<crate::bilateral_gpu::BilateralGpu>,
    mask_deformation: std::sync::OnceLock<crate::mask_deformation_gpu::MaskDeformationGpu>,
    dashed_paths: std::sync::OnceLock<crate::mask_path_stroke_gpu::MaskPathStrokeGpu>,
    mask_path_stroke: std::sync::OnceLock<crate::mask_path_stroke_gpu::MaskPathStrokeGpu>,
    particle_system: std::sync::OnceLock<crate::particle_system_gpu::ParticleGpu>,
    point_trails: std::sync::OnceLock<crate::point_trails_gpu::PointTrailsGpu>,
    data_plane: std::sync::OnceLock<crate::data_plane_gpu::DataPlaneGpu>,
    ambient_occlusion: std::sync::OnceLock<crate::ambient_occlusion_gpu::AmbientOcclusionGpu>,
    field_depth: std::sync::OnceLock<crate::field_depth_gpu::FieldDepthGpu>,
    motion_warp: std::sync::OnceLock<crate::motion_warp_gpu::MotionWarpGpu>,
    detail_preserving_upscale:
        std::sync::OnceLock<crate::detail_preserving_upscale_gpu::DetailPreservingUpscaleGpu>,
    glass: std::sync::OnceLock<crate::glass_gpu::GlassGpu>,
    light_rays: std::sync::OnceLock<crate::light_rays_gpu::LightRaysGpu>,
    camera_lens_blur: std::sync::OnceLock<crate::camera_lens_blur_gpu::CameraLensBlurGpu>,
    surfaces: crate::mapped_surface_gpu::SurfacePipelines,
    equalize: crate::equalize_gpu::EqualizeGpu,
    histogram: crate::histogram_gpu::HistogramGpu,
    auto_correct: crate::auto_correct_gpu::AutoCorrectGpu,
    shadow_highlight: crate::shadow_highlight_gpu::ShadowHighlightGpu,
    sphere_grid: sphere_grid::SphereGridGpu,
    paint_bucket: paint_bucket::PaintBucketGpu,
    three_way_color: three_way_color::ThreeWayColorGpu,
    pub(crate) mosaic: crate::mosaic_gpu::MosaicGpu,
    pub(crate) drop_shadow: crate::drop_shadow_gpu::DropShadowGpu,
    paint: std::sync::OnceLock<crate::paint_gpu::PaintGpu>,
    dead_pixel_fixer: std::sync::OnceLock<crate::dead_pixel_fixer_gpu::DeadPixelFixerGpu>,
    liquify: crate::storage_remap::StorageRemap,
    pixel_burst: crate::storage_remap::StorageRemap,
    motion_tile: crate::storage_remap::StorageRemap,
    kaleidoscope: crate::storage_remap::StorageRemap,
    scatter: crate::storage_remap::StorageRemap,
    brush_strokes: crate::storage_remap::StorageRemap,
    prism: crate::storage_remap::StorageRemap,
    bulge: crate::storage_remap::StorageRemap,
    ripple: crate::storage_remap::StorageRemap,
    spherize: crate::storage_remap::StorageRemap,
    polar_coordinates: crate::storage_remap::StorageRemap,
    twirl: crate::storage_remap::StorageRemap,
    mirror: crate::storage_remap::StorageRemap,
    plasma: crate::storage_remap::StorageRemap,
    wave_warp: crate::storage_remap::StorageRemap,
    directional_blur: crate::storage_remap::StorageRemap,
    radial_blur: crate::storage_remap::StorageRemap,
    lens_distortion: crate::storage_remap::StorageRemap,
    lens_flare: crate::storage_remap::StorageRemap,
    integrated_color: IntegratedColorGpu,
    film_grain: crate::storage_remap::StorageRemap,
    simple_wire_removal: crate::storage_remap::StorageRemap,
    magnify: crate::storage_remap::StorageRemap,
    split: crate::storage_remap::StorageRemap,
    advanced_lightning: std::sync::OnceLock<crate::advanced_lightning_gpu::AdvancedLightningGpu>,
    film_damage: std::sync::OnceLock<crate::film_damage_gpu::FilmDamageGpu>,
    pub(crate) multi_source: crate::multi_source_gpu::MultiSourceGpu,
    pipelines: Pipelines,
}

impl EffectSpatialGpu {
    /// Attach a spatial executor to one compositor device. The first recording
    /// of each kernel initializes just that kernel and its shared dependencies.
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        Self {
            pipelines: Pipelines::new(device),
            wide_box: std::sync::OnceLock::new(),
            sharpen: std::sync::OnceLock::new(),
            qualifier_keyer: qualifier_keyer::KeyerGpu::default(),
            chroma_key: std::sync::OnceLock::new(),
            eyedropper_fill: std::sync::OnceLock::new(),
            luma_key: std::sync::OnceLock::new(),
            bilateral: std::sync::OnceLock::new(),
            mask_deformation: std::sync::OnceLock::new(),
            mask_path_stroke: std::sync::OnceLock::new(),
            dashed_paths: std::sync::OnceLock::new(),
            particle_system: std::sync::OnceLock::new(),
            point_trails: std::sync::OnceLock::new(),
            motion_warp: std::sync::OnceLock::new(),
            detail_preserving_upscale: std::sync::OnceLock::new(),
            glass: std::sync::OnceLock::new(),
            light_rays: std::sync::OnceLock::new(),
            data_plane: std::sync::OnceLock::new(),
            ambient_occlusion: std::sync::OnceLock::new(),
            field_depth: std::sync::OnceLock::new(),
            camera_lens_blur: std::sync::OnceLock::new(),
            surfaces: Default::default(),
            histogram: Default::default(),
            auto_correct: Default::default(),
            shadow_highlight: Default::default(),
            equalize: Default::default(),
            sphere_grid: Default::default(),
            paint_bucket: Default::default(),
            three_way_color: Default::default(),
            mosaic: Default::default(),
            drop_shadow: Default::default(),
            paint: std::sync::OnceLock::new(),
            dead_pixel_fixer: std::sync::OnceLock::new(),
            liquify: crate::storage_remap::StorageRemap::liquify(),
            pixel_burst: crate::storage_remap::StorageRemap::pixel_burst(),
            motion_tile: crate::storage_remap::StorageRemap::motion_tile(),
            kaleidoscope: crate::storage_remap::StorageRemap::kaleidoscope(),
            scatter: crate::storage_remap::StorageRemap::scatter(),
            brush_strokes: crate::storage_remap::StorageRemap::brush_strokes(),
            prism: crate::storage_remap::StorageRemap::prism(),
            bulge: crate::storage_remap::StorageRemap::bulge(),
            ripple: crate::storage_remap::StorageRemap::ripple(),
            spherize: crate::storage_remap::StorageRemap::spherize(),
            polar_coordinates: crate::storage_remap::StorageRemap::polar_coordinates(),
            twirl: crate::storage_remap::StorageRemap::twirl(),
            mirror: crate::storage_remap::StorageRemap::mirror(),
            plasma: crate::storage_remap::StorageRemap::plasma(),
            wave_warp: crate::storage_remap::StorageRemap::wave_warp(),
            directional_blur: crate::storage_remap::StorageRemap::directional_blur(),
            radial_blur: crate::storage_remap::StorageRemap::radial_blur(),
            lens_distortion: crate::storage_remap::StorageRemap::lens_distortion(),
            lens_flare: crate::storage_remap::StorageRemap::lens_flare(),
            integrated_color: Default::default(),
            film_grain: crate::storage_remap::StorageRemap::film_grain(),
            simple_wire_removal: crate::storage_remap::StorageRemap::simple_wire_removal(),
            magnify: crate::storage_remap::StorageRemap::magnify(),
            split: crate::storage_remap::StorageRemap::split(),
            advanced_lightning: std::sync::OnceLock::new(),
            film_damage: std::sync::OnceLock::new(),
            multi_source: Default::default(),
        }
    }

    /// Records the linear colour key stage.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_linear_color_key(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        params: [f32; 4],
        extra: [f32; 4],
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if width == 0 || height == 0 {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        let uniform = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params,
            extra,
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::LinearColorKey,
            &input_view,
            &output_view,
            &uniform,
        );
        Ok(destination.clone())
    }

    /// Records the transform pass.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_transform(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: &mondrian_effects::TransformGrade,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if width == 0 || height == 0 {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        let Some((params, extra)) = grade.gpu_controls(width, height) else {
            // A degenerate transform has no inverse matrix to sample with, so
            // the frame passes through unchanged instead of being resampled.
            return Ok(source.clone());
        };
        let uniforms = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params,
            extra,
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::Transform,
            &input_view,
            &output_view,
            &uniforms,
        );
        Ok(destination.clone())
    }
    /// Records the corner pin pass.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_corner_pin(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: &mondrian_effects::CornerPinGrade,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if width == 0 || height == 0 {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        let Some((params, extra)) = grade.gpu_controls(width, height) else {
            // A degenerate quad has no homography to sample with, so the frame
            // passes through unchanged instead of being resampled.
            return Ok(source.clone());
        };
        let uniforms = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params,
            extra,
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::CornerPin,
            &input_view,
            &output_view,
            &uniforms,
        );
        Ok(destination.clone())
    }
    /// Records the turbulent displace pass.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_turbulent_displace(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        params: [f32; 4],
        extra: [f32; 4],
        aces: [f32; 4],
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if width == 0 || height == 0 {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        let uniforms = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params,
            extra,
            aces,
            extra1: [0.0; 4],
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::TurbulentDisplace,
            &input_view,
            &output_view,
            &uniforms,
        );
        Ok(destination.clone())
    }
    /// Records the fractal noise generator pass.
    ///
    /// The stage reads only the pixel it writes, so the source is sampled
    /// per-pixel and no scratch texture or halo is involved.
    #[allow(clippy::too_many_arguments)]
    fn record_fractal_noise(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        uniform: &FractalNoiseUniform,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if width == 0 || height == 0 {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::FractalNoise,
            &input_view,
            &output_view,
            uniform,
        );
        Ok(destination.clone())
    }
    /// Records the selective colour pass.
    ///
    /// The kernel is a per-pixel point that reads no neighbour, so one
    /// full-screen draw covers the whole frame.
    pub(crate) fn record_selective_color(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::SelectiveColorGrade,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if width == 0 || height == 0 {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        let (deltas, method) = grade.gpu_controls();
        let uniform = SelectiveColorUniform { control: [method, 0, 0, 0], deltas };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::SelectiveColor,
            &input_view,
            &output_view,
            &uniform,
        );
        Ok(destination.clone())
    }
    /// Records the stroke pass.
    ///
    /// Every fragment resolves its own band, so one full-screen draw covers the
    /// whole frame even though the kernel reads a neighbourhood.
    pub(crate) fn record_stroke(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::StrokeGrade,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if width == 0 || height == 0 {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        let (control, color, geometry) = grade.gpu_controls();
        let uniform = StrokeUniform { control, color, geometry };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::Stroke,
            &input_view,
            &output_view,
            &uniform,
        );
        Ok(destination.clone())
    }
    /// Records the bezier warp pass.
    ///
    /// Every fragment inverts the Coons patch for its own target, so one
    /// full-screen draw covers the whole frame.
    pub(crate) fn record_bezier_warp(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::BezierWarpGrade,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if width == 0 || height == 0 {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        let (points, control) = grade.gpu_controls();
        let uniform = BezierWarpUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            points,
            control,
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::BezierWarp,
            &input_view,
            &output_view,
            &uniform,
        );
        Ok(destination.clone())
    }
    fn record_chromatic_aberration_removal(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::ChromaticAberrationRemovalGrade,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
    ) -> wgpu::Texture {
        let (params, extra) = grade.gpu_controls();
        let uniforms = SpatialPassUniform {
            size: [source.width() as f32, source.height() as f32, 0.0, 0.0],
            params,
            extra,
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::ChromaticAberrationRemoval,
            &input_view,
            &output_view,
            &uniforms,
        );
        destination.clone()
    }

    fn record_deinterlace(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::DeinterlaceGrade,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
    ) -> wgpu::Texture {
        let (params, extra) = grade.gpu_controls();
        let uniforms = SpatialPassUniform {
            size: [source.width() as f32, source.height() as f32, 0.0, 0.0],
            params,
            extra,
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::Deinterlace,
            &input_view,
            &output_view,
            &uniforms,
        );
        destination.clone()
    }

    fn record_watercolor(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::WatercolorGrade,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
    ) -> wgpu::Texture {
        let (params, extra) = grade.gpu_controls();
        let uniforms = SpatialPassUniform {
            size: [source.width() as f32, source.height() as f32, 0.0, 0.0],
            params,
            extra,
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::Watercolor,
            &input_view,
            &output_view,
            &uniforms,
        );
        destination.clone()
    }

    fn record_highlight(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::HighlightGrade,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
    ) -> wgpu::Texture {
        let (params, extra, aces, extra1) = grade.gpu_controls(source.width() as usize);
        let uniforms = SpatialPassUniform {
            size: [source.width() as f32, source.height() as f32, 0.0, 0.0],
            params,
            extra,
            aces,
            extra1,
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::Highlight,
            &input_view,
            &output_view,
            &uniforms,
        );
        destination.clone()
    }

    fn record_radial_shadow(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::RadialShadowGrade,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
    ) -> wgpu::Texture {
        let width = source.width() as usize;
        let height = source.height() as usize;
        let (params, color, extra0) = grade.gpu_controls(width, height);
        let uniforms = SpatialPassUniform {
            size: [source.width() as f32, source.height() as f32, 0.0, 0.0],
            params,
            extra: color,
            aces: extra0,
            extra1: [0.0; 4],
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::RadialShadow,
            &input_view,
            &output_view,
            &uniforms,
        );
        destination.clone()
    }

    fn record_zoom_blur(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::ZoomBlurGrade,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        // The sweep, the tap average and the composite all happen in one
        // full-screen draw, so the pool only needs the destination plane.
        if scratch.is_empty() {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "zoom_blur_scratch_geometry",
            ));
        }
        let (params, extra, aces, extra1) = grade.gpu_controls();
        let uniforms = SpatialPassUniform {
            size: [source.width() as f32, source.height() as f32, 0.0, 0.0],
            params,
            extra,
            aces,
            extra1,
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = scratch[0].create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::ZoomBlur,
            &input_view,
            &output_view,
            &uniforms,
        );
        Ok(scratch[0].clone())
    }

    /// One full-screen draw lifts the sheet, rolls it over the fold line and
    /// paints the backed paper, so the pool only needs the destination plane.
    fn record_page_turn(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::PageTurnGrade,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if scratch.is_empty() {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "page_turn_scratch_geometry",
            ));
        }
        let (params, extra, aces, extra1) =
            grade.gpu_controls(source.width() as f32, source.height() as f32);
        let uniforms = SpatialPassUniform {
            size: [source.width() as f32, source.height() as f32, 0.0, 0.0],
            params,
            extra,
            aces,
            extra1,
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = scratch[0].create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::PageTurn,
            &input_view,
            &output_view,
            &uniforms,
        );
        Ok(scratch[0].clone())
    }

    fn record_abstraction(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::AbstractionGrade,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        // Two blur planes plus the finished frame: the vertical pass reads the
        // horizontal plane, and the redraw needs both the vertical plane and its
        // four neighbours, so none of them can be reused in place.
        if scratch.len() < 3 {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "abstraction_scratch_geometry",
            ));
        }
        let size = [width as f32, height as f32, 0.0, 0.0];
        let (params, color, extra) = grade.gpu_controls();
        let source_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let horizontal_view = scratch[0].create_view(&wgpu::TextureViewDescriptor::default());
        let vertical_view = scratch[1].create_view(&wgpu::TextureViewDescriptor::default());
        let destination_view = scratch[2].create_view(&wgpu::TextureViewDescriptor::default());

        let blur_uniform = SpatialPassUniform {
            size,
            params: [params[0], 0.0, 0.0, 0.0],
            extra: [0.0; 4],
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        self.record_pass(
            device,
            encoder,
            Kernel::AbstractionHorizontal,
            &source_view,
            &horizontal_view,
            &blur_uniform,
        );
        self.record_pass(
            device,
            encoder,
            Kernel::AbstractionVertical,
            &horizontal_view,
            &vertical_view,
            &blur_uniform,
        );

        // `SpatialPassUniform` has five cells: the authored params, the colour
        // group in `extra`, the edge group in `aces`.
        let redraw_uniform = SpatialPassUniform {
            size,
            params,
            extra: color,
            aces: extra,
            extra1: [0.0; 4],
        };
        self.record_pass(
            device,
            encoder,
            Kernel::Abstraction,
            &vertical_view,
            &destination_view,
            &redraw_uniform,
        );
        Ok(scratch[2].clone())
    }

    /// Records the cartoon tone separation and edge pass.
    ///
    /// Three passes: one separable tent per axis, then the combine pass. The
    /// combine needs the original frame *and* the vertical blur plane, so it
    /// runs on the composite layout: binding 0 carries the original source and
    /// binding 1 the vertical plane. Both blur passes only read `params.x`.
    fn record_cartoon(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::CartoonGrade,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        // Two blur planes plus the finished frame: the vertical pass reads the
        // horizontal plane, and the combine needs both the original frame and
        // the vertical plane, so none of them can be reused in place.
        if scratch.len() < 3 {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "cartoon_scratch_geometry",
            ));
        }
        let size = [width as f32, height as f32, 0.0, 0.0];
        let (params, extra, aces) = grade.gpu_controls();
        let source_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let horizontal_view = scratch[0].create_view(&wgpu::TextureViewDescriptor::default());
        let vertical_view = scratch[1].create_view(&wgpu::TextureViewDescriptor::default());
        let destination_view = scratch[2].create_view(&wgpu::TextureViewDescriptor::default());

        // The tent passes run over the authored radius alone; the tone and
        // edge cells are only read by the combine pass.
        let blur_uniform = SpatialPassUniform {
            size,
            params: [params[0], 0.0, 0.0, 0.0],
            extra: [0.0; 4],
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        self.record_pass(
            device,
            encoder,
            Kernel::CartoonHorizontal,
            &source_view,
            &horizontal_view,
            &blur_uniform,
        );
        self.record_pass(
            device,
            encoder,
            Kernel::CartoonVertical,
            &horizontal_view,
            &vertical_view,
            &blur_uniform,
        );

        // `SpatialPassUniform` has five cells: the authored params, the edge
        // threshold group in `extra`, the render tag and edge group in `aces`.
        let combine_uniform = SpatialPassUniform { size, params, extra, aces, extra1: [0.0; 4] };
        self.record_composite_pass(
            device,
            encoder,
            Kernel::Cartoon,
            &source_view,
            &vertical_view,
            &destination_view,
            &combine_uniform,
        );
        Ok(scratch[2].clone())
    }

    /// Records the film look's highlight extraction, separable bloom and grade.
    ///
    /// The blur passes carry the authored radius in `extra.z`; the combine pass
    /// carries the seven graded cells plus the exact grain seed. `gpu_controls`
    /// already folds the authored grain into `aces.w`, so the amplitude is
    /// packed verbatim like every other cell.
    fn record_film_look(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::FilmLookGrade,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        // Two bloom planes plus the graded frame: the vertical pass reads the
        // horizontal plane and the combine needs the original frame alongside
        // the vertical plane, so none of the three can be reused in place.
        if scratch.len() < 3 {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "film_look_scratch_geometry",
            ));
        }
        let (params, extra, aces, extra1) = grade.gpu_controls();
        let seed = grade.grain_seed();
        let source_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let horizontal_view = scratch[0].create_view(&wgpu::TextureViewDescriptor::default());
        let vertical_view = scratch[1].create_view(&wgpu::TextureViewDescriptor::default());
        let destination_view = scratch[2].create_view(&wgpu::TextureViewDescriptor::default());

        // Only the bloom radius reaches the two tent passes; the grading cells
        // are read by the combine pass alone.
        let blur_uniform = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params: [0.0; 4],
            extra: [0.0, 0.0, extra[2], 0.0],
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        self.record_pass(
            device,
            encoder,
            Kernel::FilmLookHorizontal,
            &source_view,
            &horizontal_view,
            &blur_uniform,
        );
        self.record_pass(
            device,
            encoder,
            Kernel::FilmLookVertical,
            &horizontal_view,
            &vertical_view,
            &blur_uniform,
        );

        // `extra.w` carries the seed as f32 for the documented contract, but a
        // u32 near 4e9 does not round-trip through f32. The shader therefore
        // rebuilds the exact seed from the two spare `size` words, which hold
        // its low and high 16-bit halves.
        let combine_uniform = SpatialPassUniform {
            size: [
                width as f32,
                height as f32,
                (seed & 0xFFFF) as f32,
                (seed >> 16) as f32,
            ],
            params,
            extra,
            aces,
            extra1,
        };
        self.record_composite_pass(
            device,
            encoder,
            Kernel::FilmLook,
            &source_view,
            &vertical_view,
            &destination_view,
            &combine_uniform,
        );
        Ok(scratch[2].clone())
    }

    /// Record the difference matte chain: one draw without a blur, two with it.
    ///
    /// The horizontal difference stage writes `scratch[1]`; the second draw
    /// reads that plane as its auxiliary input, averages it vertically and
    /// folds the matte into the composite against `destination`. `scratch[0]`
    /// is skipped on purpose: the chained route passes its pool destination as
    /// `scratch[0]`, and a texture cannot be an attachment and a sampled input
    /// in one draw. The caller's `destination` is therefore never also bound as
    /// an input.
    #[allow(clippy::too_many_arguments)]
    fn record_difference_matte(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        primary: &wgpu::Texture,
        auxiliary: &wgpu::Texture,
        destination: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        transform: [f32; 6],
        grade: mondrian_effects::DifferenceMatteGrade,
        sampling: mondrian_effects::AuxiliarySampling,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if primary.width() == 0
            || primary.height() == 0
            || auxiliary.width() == 0
            || auxiliary.height() == 0
        {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        if transform.iter().any(|component| !component.is_finite()) {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "difference_matte_transform",
            ));
        }
        // The matte preserves the raster, so the delivery always keeps the input
        // extent and the reference raster only feeds the sampler.
        if (destination.width(), destination.height()) != (primary.width(), primary.height()) {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "difference_matte_output_extent",
            ));
        }
        let (mut params, extra) = grade.gpu_controls();
        params[3] = f32::from(u8::from(sampling.filter == AuxiliaryFilter::Linear));
        // The kernel applies the affine itself, in the same two steps as
        // the CPU kernel, so the sampler must not repeat it. The host delivery
        // affine only applies when the graph declared a frame transform; a
        // primary-grid auxiliary keeps the identity mapping.
        let [a, b, tx, c, d, ty] = if sampling.mapping == AuxiliaryCoordinateMapping::FrameTransform
        {
            transform
        } else {
            mondrian_effects::IDENTITY_AFFINE
        };
        let mut crop_w = 1.0_f32;
        let mut crop_h = 1.0_f32;
        if grade.size_mode() == mondrian_effects::DifferenceMatteSizeMode::CenterCrop {
            let primary_aspect = primary.width() as f32 / primary.height() as f32;
            let auxiliary_aspect = auxiliary.width() as f32 / auxiliary.height() as f32;
            crop_w = (primary_aspect / auxiliary_aspect).min(1.0);
            crop_h = (auxiliary_aspect / primary_aspect).min(1.0);
            if !crop_w.is_finite() || !crop_h.is_finite() || crop_w <= 0.0 || crop_h <= 0.0 {
                return Err(EffectSpatialGpuError::UnsupportedPass(
                    "difference_matte_geometry",
                ));
            }
        }
        let uniforms = SpatialPassUniform {
            size: [
                primary.width() as f32,
                primary.height() as f32,
                f32::from(u8::from(
                    sampling.out_of_bounds == AuxiliaryOutOfBounds::Transparent,
                )),
                // The kernel applies the affine itself, in the same two steps as
                // the CPU kernel, so the sampler must not repeat it.
                0.0,
            ],
            params,
            // The stage tag is the only field the record path overrides.
            extra: [extra[0], extra[1], 0.0, extra[3]],
            aces: [a, b, tx, crop_w],
            extra1: [c, d, ty, crop_h],
        };
        let primary_view = primary.create_view(&wgpu::TextureViewDescriptor::default());
        let auxiliary_view = auxiliary.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        if extra[0] <= 0.0 {
            // Zero taps: the tabulated difference is the plain `S - A` sample,
            // so one draw covers the whole matte.
            self.record_composite_pass(
                device,
                encoder,
                Kernel::DifferenceMatte,
                &primary_view,
                &auxiliary_view,
                &output_view,
                &uniforms,
            );
            return Ok(destination.clone());
        }
        // The intermediate plane is `scratch[1]`, never `scratch[0]`: callers
        // hand over the whole pool, and the chained route writes this stage's
        // result into `scratch[0]` while the graph-local route copies it out of
        // `scratch[0]`, so index 1 is the first plane that is both in the pool
        // and disjoint from whatever the caller considers its destination.
        let intermediate = scratch.get(1).ok_or(EffectSpatialGpuError::UnsupportedPass(
            "difference_matte_scratch",
        ))?;
        if (intermediate.width(), intermediate.height()) != (primary.width(), primary.height()) {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "difference_matte_scratch",
            ));
        }
        let intermediate_view = intermediate.create_view(&wgpu::TextureViewDescriptor::default());
        let mut horizontal = uniforms;
        horizontal.extra[2] = 1.0;
        self.record_composite_pass(
            device,
            encoder,
            Kernel::DifferenceMatteHorizontal,
            &primary_view,
            &auxiliary_view,
            &intermediate_view,
            &horizontal,
        );
        let mut composite = uniforms;
        composite.extra[2] = 2.0;
        self.record_composite_pass(
            device,
            encoder,
            Kernel::DifferenceMatte,
            &primary_view,
            &intermediate_view,
            &output_view,
            &composite,
        );
        Ok(destination.clone())
    }

    /// Records the CHN-02 blend stage.
    ///
    /// One draw reads the straight primary texel and one straight reference
    /// sample, grades the dual-layer colour mixture and writes the graded texel.
    /// The stage preserves the raster, so the delivery always keeps the input
    /// extent and the reference raster only feeds the sampler.
    #[allow(clippy::too_many_arguments)]
    fn record_blend(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        primary: &wgpu::Texture,
        auxiliary: &wgpu::Texture,
        destination: &wgpu::Texture,
        transform: [f32; 6],
        grade: mondrian_effects::BlendGrade,
        sampling: mondrian_effects::AuxiliarySampling,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if primary.width() == 0
            || primary.height() == 0
            || auxiliary.width() == 0
            || auxiliary.height() == 0
        {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        if transform.iter().any(|component| !component.is_finite()) {
            return Err(EffectSpatialGpuError::UnsupportedPass("blend_transform"));
        }
        if (destination.width(), destination.height()) != (primary.width(), primary.height()) {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "blend_output_extent",
            ));
        }
        let (mut params, extra) = grade.gpu_controls();
        params[3] = f32::from(u8::from(sampling.filter == AuxiliaryFilter::Linear));
        // The kernel applies the affine itself, in the same two steps as the
        // CPU kernel, so the sampler must not repeat it. The host delivery
        // affine only applies when the graph declared a frame transform; a
        // primary-grid auxiliary keeps the identity mapping.
        let [a, b, tx, c, d, ty] = if sampling.mapping == AuxiliaryCoordinateMapping::FrameTransform
        {
            transform
        } else {
            mondrian_effects::IDENTITY_AFFINE
        };
        let mut crop_w = 1.0_f32;
        let mut crop_h = 1.0_f32;
        if grade.size_mode() == mondrian_effects::BlendSizeMode::CenterCrop {
            let primary_aspect = primary.width() as f32 / primary.height() as f32;
            let auxiliary_aspect = auxiliary.width() as f32 / auxiliary.height() as f32;
            crop_w = (primary_aspect / auxiliary_aspect).min(1.0);
            crop_h = (auxiliary_aspect / primary_aspect).min(1.0);
            if !crop_w.is_finite() || !crop_h.is_finite() || crop_w <= 0.0 || crop_h <= 0.0 {
                return Err(EffectSpatialGpuError::UnsupportedPass("blend_geometry"));
            }
        }
        let uniforms = SpatialPassUniform {
            size: [
                primary.width() as f32,
                primary.height() as f32,
                f32::from(u8::from(
                    sampling.out_of_bounds == AuxiliaryOutOfBounds::Transparent,
                )),
                // The kernel applies the affine itself, in the same two steps as
                // the CPU kernel, so the sampler must not repeat it.
                0.0,
            ],
            params,
            // The layer is the only extra control this grade publishes; the
            // kernel reads no stage tag.
            extra: [extra[0], 0.0, 0.0, 0.0],
            aces: [a, b, tx, crop_w],
            extra1: [c, d, ty, crop_h],
        };
        let primary_view = primary.create_view(&wgpu::TextureViewDescriptor::default());
        let auxiliary_view = auxiliary.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_composite_pass(
            device,
            encoder,
            Kernel::Blend,
            &primary_view,
            &auxiliary_view,
            &output_view,
            &uniforms,
        );
        Ok(destination.clone())
    }

    /// Records the CHN-03 compound-arithmetic stage.
    ///
    /// One draw reads the straight primary texel and one straight auxiliary
    /// sample, runs the operator, the overflow rule and the channel mode over
    /// them, mixes the result with the original and writes the premultiplied
    /// texel. The stage preserves the raster, so the delivery always keeps the
    /// input extent and the auxiliary raster only feeds the sampler.
    #[allow(clippy::too_many_arguments)]
    fn record_compound_arithmetic(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        primary: &wgpu::Texture,
        auxiliary: &wgpu::Texture,
        destination: &wgpu::Texture,
        transform: [f32; 6],
        grade: mondrian_effects::CompoundArithmeticGrade,
        sampling: mondrian_effects::AuxiliarySampling,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if primary.width() == 0
            || primary.height() == 0
            || auxiliary.width() == 0
            || auxiliary.height() == 0
        {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        if transform.iter().any(|component| !component.is_finite()) {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "compound_arithmetic_transform",
            ));
        }
        if (destination.width(), destination.height()) != (primary.width(), primary.height()) {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "compound_arithmetic_output_extent",
            ));
        }
        // CHN-03's auxiliary mapping is fixed to the primary grid (design §5):
        // stretch reads the whole auxiliary frame and the original size mode
        // reads the top-left window by the extent ratio. The kernel never
        // applies a delivery affine, so a graph that declares a frame transform
        // must hand the identity; any other affine is a geometry this pass does
        // not implement and is refused instead of silently ignored.
        if sampling.mapping == AuxiliaryCoordinateMapping::FrameTransform
            && transform != mondrian_effects::IDENTITY_AFFINE
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "compound_arithmetic_geometry",
            ));
        }
        let (mut params, extra) = grade.gpu_controls();
        params[3] = f32::from(u8::from(sampling.filter == AuxiliaryFilter::Linear));
        // The published affine stays identity for both supported mappings; it is
        // part of the shared uniform block, and `size.w == 0` also stops
        // `sample_auxiliary` from applying it a second time.
        let [a, b, tx, c, d, ty] = mondrian_effects::IDENTITY_AFFINE;
        let uniforms = SpatialPassUniform {
            size: [
                primary.width() as f32,
                primary.height() as f32,
                f32::from(u8::from(
                    sampling.out_of_bounds == AuxiliaryOutOfBounds::Transparent,
                )),
                0.0,
            ],
            params,
            // `extra` is `[stretch code, blend with original / 100, layer, 0]`
            // (design §6); the kernel reads all three components.
            extra,
            aces: [a, b, tx, 0.0],
            extra1: [c, d, ty, 0.0],
        };
        let primary_view = primary.create_view(&wgpu::TextureViewDescriptor::default());
        let auxiliary_view = auxiliary.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_composite_pass(
            device,
            encoder,
            Kernel::CompoundArithmetic,
            &primary_view,
            &auxiliary_view,
            &output_view,
            &uniforms,
        );
        Ok(destination.clone())
    }

    /// Records the BLR-09 compound-blur stage.
    ///
    /// One draw reads the premultiplied primary texel, turns one straight
    /// blur-map sample into a radius and averages the 25 disc samples spread
    /// over it. The stage preserves the raster, so the delivery keeps the input
    /// extent and the auxiliary map only feeds the sampler.
    #[allow(clippy::too_many_arguments)]
    fn record_compound_blur(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        primary: &wgpu::Texture,
        auxiliary: &wgpu::Texture,
        destination: &wgpu::Texture,
        transform: [f32; 6],
        grade: mondrian_effects::CompoundBlurGrade,
        sampling: mondrian_effects::AuxiliarySampling,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if primary.width() == 0
            || primary.height() == 0
            || auxiliary.width() == 0
            || auxiliary.height() == 0
        {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        if transform.iter().any(|component| !component.is_finite()) {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "compound_blur_transform",
            ));
        }
        if (destination.width(), destination.height()) != (primary.width(), primary.height()) {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "compound_blur_output_extent",
            ));
        }
        // The kernel samples the primary grid (design §4): stretch reads the
        // whole map at the primary uv, and center crop recentres that uv inside
        // the smaller aspect window, exactly as the CPU kernel derives it. The
        // crop factors travel in `extra`, so the shader applies the window and
        // `size.w == 0` keeps `sample_auxiliary` from re-applying the affine.
        let primary_aspect = primary.width() as f32 / primary.height() as f32;
        let auxiliary_aspect = auxiliary.width() as f32 / auxiliary.height() as f32;
        let (crop_w, crop_h, size_mode) = match grade.size_mode() {
            mondrian_effects::CompoundBlurSizeMode::Stretch => (1.0, 1.0, 1.0),
            mondrian_effects::CompoundBlurSizeMode::CenterCrop => (
                (primary_aspect / auxiliary_aspect).min(1.0),
                (auxiliary_aspect / primary_aspect).min(1.0),
                2.0,
            ),
        };
        let mut params = [
            grade.max_blur(),
            f32::from(u8::from(grade.invert_blur())),
            size_mode,
            0.0,
        ];
        params[3] = f32::from(u8::from(sampling.filter == AuxiliaryFilter::Linear));
        // The delivery affine is published for the shared uniform block but the
        // fixed-grid kernel never applies it (`size.w == 0`), which matches the
        // CPU kernel: the mapping is `PrimaryGrid`, so the transform is ignored.
        let [a, b, tx, c, d, ty] = transform;
        let uniforms = SpatialPassUniform {
            size: [
                primary.width() as f32,
                primary.height() as f32,
                f32::from(u8::from(
                    sampling.out_of_bounds == AuxiliaryOutOfBounds::Transparent,
                )),
                0.0,
            ],
            params,
            extra: [crop_w, crop_h, grade.blur_layer() as f32, 0.0],
            aces: [a, b, tx, 0.0],
            extra1: [c, d, ty, 0.0],
        };
        let primary_view = primary.create_view(&wgpu::TextureViewDescriptor::default());
        let auxiliary_view = auxiliary.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_composite_pass(
            device,
            encoder,
            Kernel::CompoundBlur,
            &primary_view,
            &auxiliary_view,
            &output_view,
            &uniforms,
        );
        Ok(destination.clone())
    }

    /// Records the STY-08 texturize stage.
    ///
    /// One draw reads the premultiplied primary texel, takes the central
    /// difference of the height field at the four neighbouring map texels,
    /// projects it onto the authored light direction and multiplies the colour
    /// by the resulting shade. The stage preserves the raster, so the delivery
    /// keeps the input extent and the map only feeds the sampler.
    #[allow(clippy::too_many_arguments)]
    fn record_texturize(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        primary: &wgpu::Texture,
        auxiliary: &wgpu::Texture,
        destination: &wgpu::Texture,
        transform: [f32; 6],
        grade: mondrian_effects::TexturizeGrade,
        sampling: mondrian_effects::AuxiliarySampling,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if primary.width() == 0
            || primary.height() == 0
            || auxiliary.width() == 0
            || auxiliary.height() == 0
        {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        if transform.iter().any(|component| !component.is_finite()) {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "texturize_transform",
            ));
        }
        if (destination.width(), destination.height()) != (primary.width(), primary.height()) {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "texturize_output_extent",
            ));
        }
        // The kernel derives the map uv itself (design §3), so the placement is
        // expressed as the two pixel-scale ratios and `size.w == 0` keeps
        // `sample_auxiliary` from applying any delivery affine a second time.
        let tiles = [
            primary.width() as f32 / auxiliary.width() as f32,
            primary.height() as f32 / auxiliary.height() as f32,
        ];
        if tiles.iter().any(|tile| !tile.is_finite() || *tile <= 0.0) {
            return Err(EffectSpatialGpuError::UnsupportedPass("texturize_geometry"));
        }
        let (controls, _) = grade.gpu_controls();
        // `gpu_controls` publishes `[contrast, cos, sin, placement]`, but the
        // fourth lane is the linear-filter flag that every auxiliary pass
        // overwrites. The placement code therefore travels in the third lane
        // and the sine in `aces.w`, the one lane the delivery affine leaves free
        // (design §5).
        let placement = grade.texture_placement().code() as f32;
        let mut params = [controls[0], controls[1], placement, 0.0];
        params[3] = f32::from(u8::from(sampling.filter == AuxiliaryFilter::Linear));
        // The delivery affine is published for the shared uniform block but the
        // fixed-grid kernel never applies it (`size.w == 0`), which matches the
        // CPU kernel: the mapping is `PrimaryGrid`, so the transform is ignored.
        let [a, b, tx, c, d, ty] = transform;
        let uniforms = SpatialPassUniform {
            size: [
                primary.width() as f32,
                primary.height() as f32,
                f32::from(u8::from(
                    sampling.out_of_bounds == AuxiliaryOutOfBounds::Transparent,
                )),
                0.0,
            ],
            params,
            extra: [tiles[0], tiles[1], 0.0, 0.0],
            aces: [a, b, tx, controls[2]],
            extra1: [c, d, ty, 0.0],
        };
        let primary_view = primary.create_view(&wgpu::TextureViewDescriptor::default());
        let auxiliary_view = auxiliary.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_composite_pass(
            device,
            encoder,
            Kernel::Texturize,
            &primary_view,
            &auxiliary_view,
            &output_view,
            &uniforms,
        );
        Ok(destination.clone())
    }

    /// Records the TRF-04 picture in picture stage.
    ///
    /// One draw writes every pixel: it evaluates the window distance field, the
    /// analytic shadow, resamples the premultiplied source bilinearly and
    /// composites the shadow, the fill, the content and the border in that
    /// order (design §3). The stage preserves the raster, so the delivery keeps
    /// the input extent and the source is only read through the sampler.
    fn record_picture_in_picture(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::PictureInPictureGrade,
        primary: &wgpu::Texture,
        destination: &wgpu::Texture,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if primary.width() == 0 || primary.height() == 0 {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        if (destination.width(), destination.height()) != (primary.width(), primary.height()) {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "picture_in_picture_output_extent",
            ));
        }
        // The CPU kernel owns the window geometry and publishes both uniform
        // blocks: the five shared cells and the five colour/shadow cells
        // (design §5). Sizes here are the delivery raster, so the authored
        // pixel extents already match what the shader evaluates.
        let (mut cells, colours) =
            grade.gpu_controls(primary.width() as usize, primary.height() as usize);
        if cells
            .iter()
            .flatten()
            .chain(colours.iter().flatten())
            .any(|component| !component.is_finite())
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "picture_in_picture_geometry",
            ));
        }
        // The fourth lane of `params` is the linear-filter flag every composite
        // pass publishes; this kernel always resamples bilinearly (design §3.3)
        // so the lane is always on and the shader keeps the tap weights fixed.
        cells[1][3] = 1.0;
        let uniforms = SpatialPassUniform {
            size: cells[0],
            params: cells[1],
            extra: cells[2],
            aces: cells[3],
            extra1: cells[4],
        };
        let picture_in_picture = PictureInPictureUniform {
            shadow: colours[0],
            shadow_geometry: colours[1],
            fill: colours[2],
            flags: colours[3],
            border: colours[4],
        };
        let original_view = primary.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        // The kernel reads the primary frame only, so the auxiliary slot of the
        // bind group repeats the source view instead of opening a second input.
        self.record_picture_in_picture_pass(
            device,
            encoder,
            &original_view,
            &original_view,
            &output_view,
            &uniforms,
            &picture_in_picture,
        );
        Ok(destination.clone())
    }

    /// Sample an independent texture while processing the primary frame.
    ///
    /// `scratch` supplies the intermediate planes that a multi-pass auxiliary
    /// stage needs; single-pass stages ignore it and write `destination`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_auxiliary(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        pass: &EffectGpuSpatialPass,
        primary: &wgpu::Texture,
        auxiliary: &wgpu::Texture,
        destination: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        transform: [f32; 6],
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if let EffectGpuSpatialPass::SimpleWireRemoval { grade } = *pass {
            if !grade.style().uses_frame_offset() || transform != mondrian_effects::IDENTITY_AFFINE
            {
                return Err(EffectSpatialGpuError::UnsupportedPass(
                    "simple_wire_removal_sample",
                ));
            }
            let words = grade.gpu_words(primary.width(), primary.height());
            self.simple_wire_removal.record_inputs(
                device,
                encoder,
                (primary, Some(auxiliary)),
                destination,
                &words,
            )?;
            return Ok(destination.clone());
        }
        if let EffectGpuSpatialPass::DifferenceMatte { grade, sampling, .. } = *pass {
            return self.record_difference_matte(
                device,
                encoder,
                primary,
                auxiliary,
                destination,
                scratch,
                transform,
                grade,
                sampling,
            );
        }
        if let EffectGpuSpatialPass::Blend { grade, sampling, .. } = *pass {
            return self.record_blend(
                device,
                encoder,
                primary,
                auxiliary,
                destination,
                transform,
                grade,
                sampling,
            );
        }
        if let EffectGpuSpatialPass::CompoundArithmetic { grade, sampling, .. } = *pass {
            return self.record_compound_arithmetic(
                device,
                encoder,
                primary,
                auxiliary,
                destination,
                transform,
                grade,
                sampling,
            );
        }
        if matches!(
            pass,
            EffectGpuSpatialPass::SetChannels { require_same_extent: true, .. }
        ) && (auxiliary.width(), auxiliary.height()) != (primary.width(), primary.height())
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "clean_plate_reference_extent",
            ));
        }
        if matches!(pass, EffectGpuSpatialPass::AnaglyphStereo { .. })
            && (auxiliary.width(), auxiliary.height()) != (primary.width(), primary.height())
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "anaglyph_stereo_auxiliary_extent",
            ));
        }
        let channel_pass = match *pass {
            EffectGpuSpatialPass::Calculations { grade, sampling, .. } => Some((
                Kernel::Calculations,
                grade.gpu_controls(),
                sampling,
                "calculations_output_extent",
                "calculations_transform",
            )),
            EffectGpuSpatialPass::SetChannels { grade, sampling, .. } => Some((
                Kernel::SetChannels,
                grade.gpu_controls(),
                sampling,
                "set_channels_output_extent",
                "set_channels_transform",
            )),
            EffectGpuSpatialPass::AnaglyphStereo { grade, sampling, .. } => Some((
                Kernel::AnaglyphStereo,
                grade.gpu_controls(),
                sampling,
                "anaglyph_stereo_output_extent",
                "anaglyph_stereo_transform",
            )),
            _ => None,
        };
        if let Some((pipeline, (mut params, extra), sampling, extent_error, transform_error)) =
            channel_pass
        {
            if primary.width() == 0
                || primary.height() == 0
                || auxiliary.width() == 0
                || auxiliary.height() == 0
            {
                return Err(EffectSpatialGpuError::EmptyFrame);
            }
            if (destination.width(), destination.height()) != (primary.width(), primary.height()) {
                return Err(EffectSpatialGpuError::UnsupportedPass(extent_error));
            }
            if transform.iter().any(|component| !component.is_finite()) {
                return Err(EffectSpatialGpuError::UnsupportedPass(transform_error));
            }
            params[3] = f32::from(u8::from(sampling.filter == AuxiliaryFilter::Linear));
            let [a, b, tx, c, d, ty] = transform;
            let uniforms = SpatialPassUniform {
                size: [
                    primary.width() as f32,
                    primary.height() as f32,
                    f32::from(u8::from(
                        sampling.out_of_bounds == AuxiliaryOutOfBounds::Transparent,
                    )),
                    f32::from(u8::from(
                        sampling.mapping == AuxiliaryCoordinateMapping::FrameTransform,
                    )),
                ],
                params,
                extra,
                aces: [a, b, tx, 0.0],
                extra1: [c, d, ty, 0.0],
            };
            self.record_composite_pass(
                device,
                encoder,
                pipeline,
                &primary.create_view(&wgpu::TextureViewDescriptor::default()),
                &auxiliary.create_view(&wgpu::TextureViewDescriptor::default()),
                &destination.create_view(&wgpu::TextureViewDescriptor::default()),
                &uniforms,
            );
            return Ok(destination.clone());
        }
        if let EffectGpuSpatialPass::CompoundBlur { grade, sampling, .. } = *pass {
            return self.record_compound_blur(
                device,
                encoder,
                primary,
                auxiliary,
                destination,
                transform,
                grade,
                sampling,
            );
        }
        if let EffectGpuSpatialPass::Texturize { grade, sampling, .. } = *pass {
            return self.record_texturize(
                device,
                encoder,
                primary,
                auxiliary,
                destination,
                transform,
                grade,
                sampling,
            );
        }
        let (pipeline, sampling, mut params, extra) = match *pass {
            EffectGpuSpatialPass::FillMatte { grade, sampling, .. } => {
                let [red, green, blue] = grade.color();
                (
                    Kernel::FillMatte,
                    sampling,
                    [
                        grade.feather_x(),
                        grade.feather_y(),
                        f32::from(u8::from(grade.invert())),
                        0.0,
                    ],
                    [red, green, blue, grade.opacity()],
                )
            }
            EffectGpuSpatialPass::ChannelCombinerLayer { grade, sampling, .. } => {
                let ([_, slots, flags, _], controls) = grade.gpu_controls();
                (
                    Kernel::ChannelCombinerLayer,
                    sampling,
                    [slots as f32, flags as f32, 0.0, 0.0],
                    controls,
                )
            }
            EffectGpuSpatialPass::SetMatte { grade, sampling, output_matte, .. } => {
                let (params, mut extra) = grade.gpu_controls();
                extra[2] = f32::from(u8::from(sampling.is_none()));
                extra[3] = f32::from(u8::from(output_matte));
                (
                    Kernel::SetMatte,
                    sampling.unwrap_or_else(|| grade.sampling()),
                    params,
                    extra,
                )
            }
            EffectGpuSpatialPass::DisplacementMap { grade, sampling, .. } => {
                let (controls, mut modes) = grade.gpu_controls();
                modes[2] = f32::from(u8::from(grade.is_identity()));
                (Kernel::DisplacementMap, sampling, modes, controls)
            }
            _ => return Err(EffectSpatialGpuError::UnsupportedPass(pass.name())),
        };
        if primary.width() == 0
            || primary.height() == 0
            || auxiliary.width() == 0
            || auxiliary.height() == 0
        {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        if transform.iter().any(|component| !component.is_finite()) {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "auxiliary_transform",
            ));
        }
        params[3] = f32::from(u8::from(sampling.filter == AuxiliaryFilter::Linear));
        let [a, b, tx, c, d, ty] = transform;
        let input_extent =
            mondrian_effects::EffectFrameExtent::new(primary.width(), primary.height());
        let bounds = mondrian_effects::EffectRasterBounds::from_extent(input_extent)
            .checked_apply(pass.raster_change())
            .ok_or(EffectSpatialGpuError::UnsupportedPass(
                "auxiliary_output_extent",
            ))?;
        if (destination.width(), destination.height())
            != (bounds.extent().width(), bounds.extent().height())
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "auxiliary_output_extent",
            ));
        }
        let [origin_x, origin_y] = bounds.origin();
        let uniforms = SpatialPassUniform {
            size: [
                primary.width() as f32,
                primary.height() as f32,
                f32::from(u8::from(
                    sampling.out_of_bounds == AuxiliaryOutOfBounds::Transparent,
                )),
                f32::from(u8::from(
                    sampling.mapping == AuxiliaryCoordinateMapping::FrameTransform,
                )),
            ],
            params,
            extra,
            aces: [a, b, tx, origin_x as f32],
            extra1: [c, d, ty, origin_y as f32],
        };
        let primary = primary.create_view(&wgpu::TextureViewDescriptor::default());
        let auxiliary = auxiliary.create_view(&wgpu::TextureViewDescriptor::default());
        let output = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_composite_pass(
            device, encoder, pipeline, &primary, &auxiliary, &output, &uniforms,
        );
        Ok(destination.clone())
    }

    /// Records a straight-alpha blend of two same-grid frames from different
    /// instants in time.
    ///
    /// The CPU reference is `mix_straight_rgba`: the weight and both coverages
    /// are clamped, colour moves through premultiplied coverage, and only an
    /// exactly-zero result canonicalizes the hidden RGB. Both frames must
    /// already share the destination grid, because a cross-time sample never
    /// changes the raster extent.
    pub(crate) fn record_temporal_blend(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        left: &wgpu::Texture,
        right: &wgpu::Texture,
        destination: &wgpu::Texture,
        mix: f32,
    ) -> Result<(), EffectSpatialGpuError> {
        let extent = (left.width(), left.height());
        if extent.0 == 0
            || extent.1 == 0
            || (right.width(), right.height()) != extent
            || (destination.width(), destination.height()) != extent
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "temporal_blend_extent",
            ));
        }
        let uniforms = SpatialPassUniform {
            size: [extent.0 as f32, extent.1 as f32, 0.0, 0.0],
            params: [mix, 0.0, 0.0, 0.0],
            extra: [0.0; 4],
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        let left_view = left.create_view(&wgpu::TextureViewDescriptor::default());
        let right_view = right.create_view(&wgpu::TextureViewDescriptor::default());
        let output = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_composite_pass(
            device,
            encoder,
            Kernel::TemporalBlend,
            &left_view,
            &right_view,
            &output,
            &uniforms,
        );
        Ok(())
    }

    pub(crate) fn record_histogram_window(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        window: crate::histogram_gpu::Window<'_>,
        pass: &EffectGpuSpatialPass,
    ) -> Result<(), EffectSpatialGpuError> {
        if !window.valid() {
            return Err(EffectSpatialGpuError::UnsupportedPass("histogram_raster"));
        }
        match pass {
            EffectGpuSpatialPass::AutoCorrect { grade } => {
                self.auto_correct.record(device, encoder, &self.histogram, window, *grade)
            }
            EffectGpuSpatialPass::ShadowHighlight { grade } => {
                self.shadow_highlight.record(device, encoder, &self.histogram, window, grade)
            }
            _ => Err(EffectSpatialGpuError::UnsupportedPass("histogram_kernel")),
        }
    }

    /// Select pool usage for kernels that write the final image from compute.
    pub(crate) fn requires_storage_output(pass: &EffectGpuSpatialPass) -> bool {
        matches!(
            pass,
            EffectGpuSpatialPass::Sharpen { .. }
                | EffectGpuSpatialPass::Equalize { .. }
                | EffectGpuSpatialPass::MultiIdMatte { .. }
                | EffectGpuSpatialPass::DataMatte { .. }
                | EffectGpuSpatialPass::AmbientOcclusion { .. }
                | EffectGpuSpatialPass::ChannelExtract { .. }
                | EffectGpuSpatialPass::FieldDepth { .. }
                | EffectGpuSpatialPass::PointTrails { .. }
                | EffectGpuSpatialPass::MotionWarp { .. }
                | EffectGpuSpatialPass::AutoCorrect { .. }
                | EffectGpuSpatialPass::ShadowHighlight { .. }
                | EffectGpuSpatialPass::SphereGrid { .. }
                | EffectGpuSpatialPass::Caustics { .. }
                | EffectGpuSpatialPass::CardField { .. }
                | EffectGpuSpatialPass::Shatter { .. }
                | EffectGpuSpatialPass::Foam { .. }
                | EffectGpuSpatialPass::TimeDisplacement { .. }
                | EffectGpuSpatialPass::StabilizationReprojection { .. }
                | EffectGpuSpatialPass::WaveWorld { .. }
                | EffectGpuSpatialPass::Fog3D { .. }
                | EffectGpuSpatialPass::PaintBucket { .. }
                | EffectGpuSpatialPass::EyedropperFill { .. }
                | EffectGpuSpatialPass::KeyMatte { feather: None, .. }
        )
    }

    /// Number of output planes required by the low-level recording API.
    /// A chain may reuse a plane across many dispatches.
    pub(crate) fn texture_pass_count(
        pass: &EffectGpuSpatialPass,
    ) -> Result<u32, EffectSpatialGpuError> {
        match pass {
            EffectGpuSpatialPass::ThreeWayColor { .. } | EffectGpuSpatialPass::ChromaticAberration { .. } => Ok(0),
            EffectGpuSpatialPass::PrismBlur { grade } => Ok(PrismPlan::Prism(*grade).scratch_planes()),
            EffectGpuSpatialPass::Sharpen { .. } => Ok(0),
            EffectGpuSpatialPass::EyedropperFill { .. } => Ok(0),
            EffectGpuSpatialPass::PointTrails { .. } => Ok(0),
            EffectGpuSpatialPass::MotionWarp { .. } => Ok(0),
            EffectGpuSpatialPass::KeyMatte { .. } | EffectGpuSpatialPass::AutoCorrect {..}=> Ok(0),
            EffectGpuSpatialPass::ShadowHighlight { .. } => Ok(0),
            EffectGpuSpatialPass::UnsharpMask { gain, .. } => {
                Ok(if *gain == 0.0 { 1 } else { 2 })
            }
            EffectGpuSpatialPass::GaussianBlur { .. } | EffectGpuSpatialPass::BoxBlur { .. } => Ok(BoxBlurPlan::new(pass)?.planes()),
            EffectGpuSpatialPass::DirectionalBlur{..}=>{
                BoxBlurPlan::for_pass(pass)?;
                Ok(0)
            }
            EffectGpuSpatialPass::FindEdges { .. }
            | EffectGpuSpatialPass::Emboss { .. }
            | EffectGpuSpatialPass::ColorEmboss { .. } => Ok(0),
            EffectGpuSpatialPass::VrRotateSphere { .. }
            | EffectGpuSpatialPass::VrSphereToPlane { .. }
            | EffectGpuSpatialPass::VrProject2D { .. }
            | EffectGpuSpatialPass::Dent { .. }
            | EffectGpuSpatialPass::Warp { .. }
            | EffectGpuSpatialPass::GridWarp { .. }
            | EffectGpuSpatialPass::WireRemoval { .. }
            | EffectGpuSpatialPass::RoughenEdges { .. } => Ok(1),
            EffectGpuSpatialPass::PolarCoordinates { .. } => Ok(0),
            EffectGpuSpatialPass::VrConverter { .. } | EffectGpuSpatialPass::Offset { .. } => Ok(0),
            EffectGpuSpatialPass::Convolution { .. } | EffectGpuSpatialPass::Flip { .. } => Ok(0),
            EffectGpuSpatialPass::Ripple { .. } => Ok(0),
            EffectGpuSpatialPass::RadialBlur { .. } | EffectGpuSpatialPass::WaveWarp { .. } => Ok(0),
            EffectGpuSpatialPass::Transform { .. } => Ok(1),
            EffectGpuSpatialPass::StabilizationWarp { .. } | EffectGpuSpatialPass::CornerPin { .. } => Ok(1),
            EffectGpuSpatialPass::TurbulentDisplace { .. } => Ok(1),
            EffectGpuSpatialPass::FractalNoise { .. } => Ok(1),
            // Two blur passes feed one composite pass.
            EffectGpuSpatialPass::Deband { .. } => Ok(3),
            // One extract, one blur pass per axis and iteration, one composite.
            EffectGpuSpatialPass::Glow { grade } => {
                Ok(2 + grade.dimensions().axis_count() * mondrian_effects::GLOW_BLUR_ITERATIONS)
            }
            // One key pass, two passes per enabled morphology stage, one
            // composite. The preblur, the shrink, and the feather are all
            // optional, so the count follows the authored grade.
            EffectGpuSpatialPass::ScreenKeyer { grade } => Ok(1
                + u32::from(grade.preblur() > 0.0) * 2
                + u32::from(grade.edge_shrink() > 0.0) * 2
                + u32::from(grade.edge_feather() > 0.0) * 2
                + 1),
            // Matte refine cleans the source, smooths and shifts the matte,
            // feathers it, and composites. Every stage is optional and the two
            // views fold into the composite, so the count follows the grade.
            EffectGpuSpatialPass::MatteRefine { grade } => Ok(grade.pass_count()),
            // The choker runs one horizontal and one vertical morphology pass;
            // the composite reuses the texture the horizontal pass wrote.
            EffectGpuSpatialPass::Choker { .. } => Ok(2),
            // Two erosion passes, the horizontal half of the softening box, and
            // the composite. The softening pass is optional, but declaring four
            // would cost every frame the third plane even when it is unused, so
            // the count stays at three and `record_key_cleaner` refuses a pool
            // that cannot hold them. That makes a DCI 4K frame
            // (4096x2160x16 bytes x 4 textures = 566,231,040 bytes) exceed the
            // 512 MiB spatial scratch budget; UHD (530,841,600 bytes) still fits.
            EffectGpuSpatialPass::KeyCleaner { .. } => Ok(3),
            // The inner/outer key chain ping-pongs the matte between
            // `scratch[1]` and `scratch[2]` on top of the `scratch[0]`
            // destination, so it never indexes more than three planes whatever
            // the authored grade asks for. The draw count is 2 to 5 and is
            // reported separately by `spatial_effect_passes`, while the pool is
            // sized from this value: UHD (3840x2160x16 bytes x 4 textures =
            // 530,841,600 bytes) fits the 512 MiB spatial scratch budget; DCI 4K
            // (4096x2160x16 bytes x 4 textures = 566,231,040 bytes) exceeds it.
            EffectGpuSpatialPass::InnerOuterKey { .. } => Ok(3),
            // One draw per axis: the horizontal pass writes the first plane and
            // the vertical pass finishes it into the second. Two textures is the
            // smallest pool the record method accepts, so a DCI 4K frame
            // (4096x2160x16 bytes x 3 textures = 424,673,280 bytes) fits the
            // 512 MiB spatial scratch budget while a three-pass declaration
            // would not.
            EffectGpuSpatialPass::SmartBlur { .. } => Ok(2),
            EffectGpuSpatialPass::SpatialGrain { .. } => Ok(1),
            EffectGpuSpatialPass::BilateralBlur { .. } => Ok(1),
            // The chain is one pass per operation step and axis: 1, 2 or 4.
            // `record_minimax` executes exactly the same table.
            EffectGpuSpatialPass::Minimax { grade } => Ok(grade.pass_count()),
            EffectGpuSpatialPass::ChannelBlur { grade } => {
                Ok(u32::from(grade.direction().blurs_horizontal())
                    + u32::from(grade.direction().blurs_vertical()))
            }
            // The median is one gather pass. The radius gate lives here, on the
            // admission path, so a too-wide window is rejected while the chain is
            // still being planned instead of failing mid-recording.
            EffectGpuSpatialPass::Median { grade } => {
                if grade.gpu_supported() {
                    Ok(1)
                } else {
                    Err(EffectSpatialGpuError::UnsupportedPass("median_radius"))
                }
            }
            // The repair is one gather pass as well, and the same admission
            // gate: a window wider than the GPU cap is refused while the chain
            // is still being planned.
            EffectGpuSpatialPass::DustScratches { grade } => {
                if grade.gpu_supported() {
                    Ok(1)
                } else {
                    Err(EffectSpatialGpuError::UnsupportedPass(
                        "dust_scratches_radius",
                    ))
                }
            }
            // The dedicated pass writes the whole frame in one full-screen
            // draw, so the scratch pool needs the source and the destination.
            EffectGpuSpatialPass::GamutLimiter { .. } => Ok(0),
            EffectGpuSpatialPass::SelectiveColor { .. } => Ok(1),
            // One draw resolves the whole band; only the source and the
            // destination are needed.
            EffectGpuSpatialPass::Stroke { .. } => Ok(1),
            // The bezier warp inverts the patch per fragment in a single draw.
            EffectGpuSpatialPass::BezierWarp { .. } => Ok(1),
            EffectGpuSpatialPass::LensDistortion { .. } => Ok(0),
            EffectGpuSpatialPass::Magnify { .. } => Ok(0),
            EffectGpuSpatialPass::ChromaticAberrationRemoval { .. } => Ok(1),
            // The rebuild is one full-screen draw over the same source and
            // destination pair.
            EffectGpuSpatialPass::Deinterlace { .. } => Ok(1),
            // The diffusion is one full-screen draw over the same source
            // and destination pair.
            EffectGpuSpatialPass::Watercolor { .. } => Ok(1),
            // Two separable blur passes plus the redraw. Three planes plus
            // the source is four textures, so UHD (530,841,600 bytes) fits the
            // 512 MiB spatial scratch budget while DCI 4K (566,231,040 bytes)
            // does not; the limit is identical to the key cleaner chain.
            EffectGpuSpatialPass::Abstraction { .. } => Ok(3),
            // The same two separable tent passes plus the grade combine, which reads
            // the original frame and the vertical bloom plane.
            EffectGpuSpatialPass::FilmLook { .. } => Ok(3),
            // The same two separable tent passes plus the combine pass, which
            // needs the original frame alongside the vertical plane. Three
            // scratch textures carry the same UHD-fits / DCI-4K-does-not
            // scratch budget as abstraction.
            EffectGpuSpatialPass::Cartoon { .. } => Ok(3),
            // The ray marches in one full-screen draw over the source.
            EffectGpuSpatialPass::Highlight { .. } => Ok(1),
            // Intermediate grids and coverage planes are budgeted by their plans.
            EffectGpuSpatialPass::Mosaic { .. } => Ok(0),
            EffectGpuSpatialPass::SphereGrid { .. } | EffectGpuSpatialPass::PaintBucket { .. } | EffectGpuSpatialPass::Equalize { .. } => Ok(0),
            EffectGpuSpatialPass::DropShadow { .. } => Ok(0),
            // The projection, the tap average and the composite all happen in
            // one full-screen draw over the source.
            EffectGpuSpatialPass::RadialShadow { .. } => Ok(1),
            // The sweep, the tap average and the composite all happen in one
            // full-screen draw over the source.
            EffectGpuSpatialPass::ZoomBlur { .. } => Ok(1),
            // The fold partition, the roll, the premultiplied tap and the paper
            // lighting all happen in one full-screen draw.
            EffectGpuSpatialPass::PageTurn { .. } => Ok(1),
            EffectGpuSpatialPass::Basic3D { .. } => Ok(1),
            EffectGpuSpatialPass::CameraView { .. } => Ok(1),
            EffectGpuSpatialPass::GrowBounds { .. } => Ok(1),
            EffectGpuSpatialPass::Smear { .. } | EffectGpuSpatialPass::Reshape { .. } => Ok(1),
            EffectGpuSpatialPass::ContourLightsPath { .. } | EffectGpuSpatialPass::MaskPathStroke { .. } | EffectGpuSpatialPass::ParticleSystem { .. } => Ok(0),
            EffectGpuSpatialPass::DetailPreservingUpscale { .. } => Ok(1),
            EffectGpuSpatialPass::Glass { .. } | EffectGpuSpatialPass::VectorBlur { .. } => Ok(1),
            EffectGpuSpatialPass::LightRays { .. } => Ok(0),
            EffectGpuSpatialPass::MultiIdMatte { .. } | EffectGpuSpatialPass::DataMatte { .. } | EffectGpuSpatialPass::AmbientOcclusion { .. } | EffectGpuSpatialPass::ChannelExtract { .. } | EffectGpuSpatialPass::FieldDepth { .. } => Ok(0),
            EffectGpuSpatialPass::CameraLensBlur { .. } => Ok(0),
            EffectGpuSpatialPass::CropZoom { .. } => Ok(0),
            EffectGpuSpatialPass::EnvironmentMap { .. } | EffectGpuSpatialPass::SurfaceMap { .. } | EffectGpuSpatialPass::LightingEffects { .. } => Ok(0),
            EffectGpuSpatialPass::Paint { .. } => Ok(0),
            EffectGpuSpatialPass::PixelBurst { .. } => Ok(0),
            EffectGpuSpatialPass::DeadPixelFixer { .. } => Ok(0),
            EffectGpuSpatialPass::Liquify { .. } | EffectGpuSpatialPass::MotionTile { .. }
            | EffectGpuSpatialPass::Kaleidoscope { .. } | EffectGpuSpatialPass::Bevel { .. }
            | EffectGpuSpatialPass::Scatter { .. } | EffectGpuSpatialPass::BrushStrokes { .. } => Ok(0),
            EffectGpuSpatialPass::OcioColorSpaceTransform { .. } => {
                Err(EffectSpatialGpuError::UnsupportedPass("ocio_color_space_transform_requires_color_runtime"))
            }
            EffectGpuSpatialPass::AdvancedLightning { .. } => Ok(0),
            EffectGpuSpatialPass::FilmDamage { .. } => Ok(0),
            EffectGpuSpatialPass::Caustics { .. } => Ok(0),
            EffectGpuSpatialPass::Shatter { .. } | EffectGpuSpatialPass::Foam { .. } | EffectGpuSpatialPass::StabilizationReprojection { .. } | EffectGpuSpatialPass::WaveWorld { .. } | EffectGpuSpatialPass::CardField { .. } | EffectGpuSpatialPass::TimeDisplacement { .. }
            | EffectGpuSpatialPass::Fog3D { .. } => Ok(0),
            EffectGpuSpatialPass::VideoCollage { .. } => Ok(0),
            EffectGpuSpatialPass::BlankingFill { grade } => {
                Ok(if grade.warps_top_layer() { 1 } else { 2 })
            }
            EffectGpuSpatialPass::LensFlare { .. } => Ok(0),
            EffectGpuSpatialPass::IntegratedColor { .. } => Ok(0),
            EffectGpuSpatialPass::FilmGrain { .. } => Ok(0),
            EffectGpuSpatialPass::SimpleWireRemoval { .. } => Ok(0),
            EffectGpuSpatialPass::Bulge { .. } | EffectGpuSpatialPass::Spherize { .. } => Ok(0),
            EffectGpuSpatialPass::Twirl { .. } => Ok(0),
            EffectGpuSpatialPass::Mirror { .. } => Ok(0),
            EffectGpuSpatialPass::Plasma { .. } => Ok(0),
            EffectGpuSpatialPass::Split { .. } => Ok(0),
            EffectGpuSpatialPass::LinearColorKey { .. } => Ok(1),
            EffectGpuSpatialPass::ColorOffset { .. } => Ok(0),
            // At most two draws: the horizontal difference plane feeds one
            // composite that folds the vertical average into the matte, so the
            // pool is `pass_count + 1` = three textures. At UHD that is
            // 3 x 132,710,400 = 398,131,200 B and at DCI 4K 3 x 141,557,760 =
            // 424,673,280 B, both inside the 512 MiB budget; a four-texture
            // pool would not fit DCI 4K.
            EffectGpuSpatialPass::DifferenceMatte { grade, .. } => {
                Ok(if grade.blur() <= 0.0 { 1 } else { 2 })
            }
            EffectGpuSpatialPass::FillMatte { .. }
            | EffectGpuSpatialPass::ChannelCombinerLayer { .. }
            | EffectGpuSpatialPass::SetMatte { .. }
            | EffectGpuSpatialPass::DisplacementMap { .. }
            // One draw folds the reference sample and the five grade branches
            // into the written texel, so the pool is `pass_count + 1` = two
            // textures. At UHD that is 2 x 132,710,400 = 265,420,800 B and at
            // DCI 4K 2 x 141,557,760 = 283,115,520 B.
            | EffectGpuSpatialPass::Blend { .. }
            | EffectGpuSpatialPass::Calculations { .. }
            | EffectGpuSpatialPass::SetChannels { .. }
            | EffectGpuSpatialPass::AnaglyphStereo { .. } => Ok(1),
            // One draw folds the auxiliary sample, the fifteen operators, the
            // overflow rule and the channel mode into the written texel, so the
            // pool is `pass_count + 1` = two textures (design §6). The `scale`
            // overflow rule is deliberately refused: it needs a whole-frame
            // low/high reduction, so the pass declines the layer and the driver
            // plans the CPU kernel instead of recording a partial GPU chain.
            EffectGpuSpatialPass::CompoundArithmetic { grade, .. } => {
                if grade.gpu_supported() {
                    Ok(1)
                } else {
                    Err(EffectSpatialGpuError::UnsupportedPass(
                        "compound_arithmetic_overflow_scale",
                    ))
                }
            }
            // One draw folds the blur-map sample and the 25 disc samples into
            // the written texel, so the pool is `pass_count + 1` = two textures
            // (design §6). At UHD that is 2 x 132,710,400 = 265,420,800 B and
            // at DCI 4K 2 x 141,557,760 = 283,115,520 B.
            EffectGpuSpatialPass::CompoundBlur { .. } => Ok(1),
            // One draw folds the four height samples, the central difference and
            // the shade into the written texel, so the pool is
            // `pass_count + 1` = two textures (design §5). At UHD that is
            // 2 x 132,710,400 = 265,420,800 B and at DCI 4K
            // 2 x 141,557,760 = 283,115,520 B.
            EffectGpuSpatialPass::Texturize { .. } => Ok(1),
            // One draw folds the source resample, the window shape, the fill,
            // the border ring and the analytic shadow into the written texel,
            // so the pool is `pass_count + 1` = two textures (design §3). At UHD
            // that is 2 x 132,710,400 = 265,420,800 B and at DCI 4K
            // 2 x 141,557,760 = 283,115,520 B.
            EffectGpuSpatialPass::PictureInPicture { .. } => Ok(1),
        }
    }

    /// Record every texture pass of one spatial effect.
    ///
    /// `source` is the straight-alpha working frame entering the effect;
    /// `scratch` must hold at least [`Self::texture_pass_count`] textures of the
    /// same geometry, and the recorded chain ping-pongs between them. The last
    /// written texture is returned.
    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        pass: &EffectGpuSpatialPass,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if width == 0 || height == 0 {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        // Single-pass kernels write one texture and need no scratch pool.
        match pass {
            EffectGpuSpatialPass::ThreeWayColor { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                if source.width() != width || source.height() != height {
                    return Err(EffectSpatialGpuError::UnsupportedPass(
                        "three_way_color_extent",
                    ));
                }
                self.three_way_color.record(device, encoder, grade, source, destination)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::AutoCorrect { .. }
            | EffectGpuSpatialPass::ShadowHighlight { .. } => {
                let output = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                if width != source.width()
                    || height != source.height()
                    || matches!(pass,EffectGpuSpatialPass::AutoCorrect {grade} if grade.execution_admission().is_err())
                {
                    return Err(EffectSpatialGpuError::UnsupportedPass("histogram_static"));
                }
                self.record_histogram_window(
                    device,
                    encoder,
                    crate::histogram_gpu::Window { frames: &[source], current: 0, output },
                    pass,
                )?;
                return Ok(output.clone());
            }
            EffectGpuSpatialPass::SphereGrid { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                if source.width() != width || source.height() != height {
                    return Err(EffectSpatialGpuError::UnsupportedPass("sphere_grid_extent"));
                }
                self.sphere_grid.record(device, encoder, *grade, source, destination)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::PaintBucket { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                if source.width() != width || source.height() != height {
                    return Err(EffectSpatialGpuError::UnsupportedPass(
                        "paint_bucket_extent",
                    ));
                }
                self.paint_bucket.record(device, encoder, *grade, source, destination)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::MotionWarp { grade } => {
                let output = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                if width != source.width() || height != source.height() {
                    return Err(EffectSpatialGpuError::UnsupportedPass("motion_warp_extent"));
                }
                self.motion_warp
                    .get_or_init(|| crate::motion_warp_gpu::MotionWarpGpu::new(device))
                    .record(device, encoder, source, output, grade)?;
                return Ok(output.clone());
            }
            EffectGpuSpatialPass::PointTrails { .. } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                if source == destination || source.width() != width || source.height() != height {
                    return Err(EffectSpatialGpuError::UnsupportedPass(
                        "point_trails_raster",
                    ));
                }
                self.point_trails
                    .get_or_init(|| crate::point_trails_gpu::PointTrailsGpu::new(device))
                    .record(device, encoder, source, destination, pass)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Equalize { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.equalize.record(device, encoder, *grade, source, destination)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::EyedropperFill { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                if destination == source
                    || source.width() != width
                    || source.height() != height
                    || destination.size() != source.size()
                    || destination.format() != wgpu::TextureFormat::Rgba32Float
                    || !destination.usage().contains(wgpu::TextureUsages::STORAGE_BINDING)
                {
                    return Err(EffectSpatialGpuError::UnsupportedPass(
                        "eyedropper_fill_output",
                    ));
                }
                let plan = EyedropperPlan::new(*grade, width, height, &device.limits())?;
                let kernel = self
                    .eyedropper_fill
                    .get_or_init(|| eyedropper_fill::EyedropperGpu::new(device));
                kernel.record(device, encoder, source, destination, plan);
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Sharpen { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                if destination.size() != source.size()
                    || destination.format() != wgpu::TextureFormat::Rgba32Float
                    || !destination.usage().contains(wgpu::TextureUsages::STORAGE_BINDING)
                {
                    return Err(EffectSpatialGpuError::UnsupportedPass("sharpen_output"));
                }
                let kernel = self.sharpen.get_or_init(|| compute::Sharpen::sharpen(device));
                let group = kernel.bind(
                    device,
                    &source.create_view(&Default::default()),
                    &destination.create_view(&Default::default()),
                    &grade.gpu_controls(),
                );
                kernel.dispatch(
                    encoder,
                    &group,
                    source.width().div_ceil(16),
                    source.height().div_ceil(16),
                );
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::UnsharpMask { gain, radius, threshold } => {
                return self.record_unsharp_mask(
                    device,
                    encoder,
                    source,
                    scratch,
                    [*gain, *radius, *threshold],
                );
            }
            EffectGpuSpatialPass::GamutLimiter { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let controls: GamutLimiterUniform = grade.gpu_controls();
                self.record_pass(
                    device,
                    encoder,
                    Kernel::GamutLimiter,
                    &source.create_view(&Default::default()),
                    &destination.create_view(&Default::default()),
                    &controls,
                );
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Bevel { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.record_uniform_pass(
                    device,
                    encoder,
                    Kernel::Bevel,
                    grade.gpu_lighting(),
                    source,
                    destination,
                );
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::SpatialGrain { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let [params, extra, aces] = grade.gpu_controls();
                let uniforms = SpatialPassUniform {
                    size: [width as f32, height as f32, 0.0, 0.0],
                    params,
                    extra,
                    aces,
                    extra1: [0.0; 4],
                };
                self.record_pass(
                    device,
                    encoder,
                    Kernel::SpatialGrain,
                    &source.create_view(&Default::default()),
                    &destination.create_view(&Default::default()),
                    &uniforms,
                );
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Highlight { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                return Ok(self.record_highlight(device, encoder, *grade, source, destination));
            }
            EffectGpuSpatialPass::MotionTile { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let indices: Vec<_> =
                    grade.source_indices(source.width(), source.height()).collect();
                self.motion_tile.record(device, encoder, source, destination, &indices)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Scatter { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.scatter.record(device, encoder, source, destination, &grade.gpu_words())?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::BrushStrokes { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.brush_strokes.record(
                    device,
                    encoder,
                    source,
                    destination,
                    &grade.gpu_words(),
                )?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Kaleidoscope { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let words = grade.gpu_words(source.width(), source.height()).ok_or(
                    EffectSpatialGpuError::UnsupportedPass("kaleidoscope_span_layout"),
                )?;
                self.kaleidoscope.record(device, encoder, source, destination, &words)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Mosaic { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.mosaic.record(device, encoder, *grade, source, destination);
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::DropShadow { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.drop_shadow.record(device, encoder, *grade, source, destination);
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::RadialShadow { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                return Ok(self.record_radial_shadow(device, encoder, *grade, source, destination));
            }
            EffectGpuSpatialPass::PictureInPicture { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                return self.record_picture_in_picture(
                    device,
                    encoder,
                    *grade,
                    source,
                    destination,
                );
            }
            EffectGpuSpatialPass::ZoomBlur { grade } => {
                return self.record_zoom_blur(device, encoder, *grade, source, scratch);
            }
            EffectGpuSpatialPass::PageTurn { grade } => {
                return self.record_page_turn(device, encoder, *grade, source, scratch);
            }
            EffectGpuSpatialPass::Abstraction { grade } => {
                return self
                    .record_abstraction(device, encoder, *grade, source, scratch, width, height);
            }
            EffectGpuSpatialPass::Cartoon { grade } => {
                return self
                    .record_cartoon(device, encoder, *grade, source, scratch, width, height);
            }
            EffectGpuSpatialPass::FilmLook { grade } => {
                return self
                    .record_film_look(device, encoder, *grade, source, scratch, width, height);
            }
            EffectGpuSpatialPass::BilateralBlur { grade } => {
                let output = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.record_bilateral(device, encoder, source, output, *grade)?;
                return Ok(output.clone());
            }
            EffectGpuSpatialPass::Smear { grade, sampling }
            | EffectGpuSpatialPass::Reshape { grade, sampling } => {
                let output = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                return self.record_mask_deformation_pass(
                    device, encoder, source, output, grade, *sampling,
                );
            }
            EffectGpuSpatialPass::DetailPreservingUpscale { grade } => {
                let output = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.record_detail_preserving_upscale(device, encoder, source, output, *grade)?;
                return Ok(output.clone());
            }
            EffectGpuSpatialPass::Glass { auxiliary: None, .. }
            | EffectGpuSpatialPass::VectorBlur { auxiliary: None, .. } => {
                let output = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let primary =
                    mondrian_effects::EffectFrameExtent::new(source.width(), source.height());
                self.record_scalar_map(
                    device,
                    encoder,
                    pass,
                    source,
                    output,
                    None,
                    primary.into(),
                )?;
                return Ok(output.clone());
            }
            EffectGpuSpatialPass::LightRays { .. } => {
                let output = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.record_light_rays(device, encoder, pass, source, output)?;
                return Ok(output.clone());
            }
            EffectGpuSpatialPass::AdvancedLightning { .. } => {
                let output = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let extent =
                    mondrian_effects::EffectFrameExtent::new(source.width(), source.height());
                self.record_advanced_lightning(
                    device,
                    encoder,
                    pass,
                    source,
                    output,
                    extent.into(),
                )?;
                return Ok(output.clone());
            }
            EffectGpuSpatialPass::FilmDamage { .. } => {
                let output = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let extent =
                    mondrian_effects::EffectFrameExtent::new(source.width(), source.height());
                self.record_film_damage(device, encoder, pass, source, output, extent.into())?;
                return Ok(output.clone());
            }
            EffectGpuSpatialPass::CameraLensBlur { auxiliary: None, .. } => {
                let output = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.record_camera_lens_blur(
                    device,
                    encoder,
                    pass,
                    crate::camera_lens_blur_gpu::LensBlurInputs {
                        source,
                        destination: output,
                        raster_stage: mondrian_effects::EffectFrameExtent::new(
                            source.width(),
                            source.height(),
                        )
                        .into(),
                        auxiliary: None,
                    },
                )?;
                return Ok(output.clone());
            }
            EffectGpuSpatialPass::EnvironmentMap { auxiliary: None, .. }
            | EffectGpuSpatialPass::SurfaceMap { auxiliary: None, .. }
            | EffectGpuSpatialPass::LightingEffects { auxiliary: None, .. } => {
                let output = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.record_mapped_surface(
                    device,
                    encoder,
                    pass,
                    crate::mapped_surface_gpu::SurfaceInputs {
                        source,
                        destination: output,
                        raster_stage: mondrian_effects::EffectFrameExtent::new(
                            source.width(),
                            source.height(),
                        )
                        .into(),
                        map: None,
                    },
                )?;
                return Ok(output.clone());
            }
            EffectGpuSpatialPass::Paint { grade, sampling } => {
                let sampling = sampling.ok_or(EffectSpatialGpuError::MissingImageSampling)?;
                let extent =
                    mondrian_effects::EffectFrameExtent::new(source.width(), source.height());
                let packet = grade
                    .gpu_packet(
                        extent,
                        mondrian_effects::EffectRasterBounds::from_extent(extent),
                        sampling,
                    )
                    .map_err(|_| EffectSpatialGpuError::UnsupportedPass("paint_stroke_packet"))?;
                if packet.is_empty() {
                    return Ok(source.clone());
                }
                let output = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.record_paint(device, encoder, source, output, &packet)?;
                return Ok(output.clone());
            }
            EffectGpuSpatialPass::DeadPixelFixer { grade, sampling } => {
                let sampling = sampling.ok_or(EffectSpatialGpuError::MissingImageSampling)?;
                let extent =
                    mondrian_effects::EffectFrameExtent::new(source.width(), source.height());
                let packet = grade.gpu_packet(
                    extent,
                    mondrian_effects::EffectRasterBounds::from_extent(extent),
                    sampling,
                )?;
                let output = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.record_dead_pixel_fixer(device, encoder, source, output, &packet)?;
                return Ok(output.clone());
            }
            EffectGpuSpatialPass::PixelBurst { grade } => {
                let limits = device.limits();
                let extent =
                    mondrian_effects::EffectFrameExtent::new(source.width(), source.height());
                let packet = mondrian_effects::pixel_burst::PixelBurstPacket::prepare(
                    grade,
                    extent,
                    limits.max_storage_buffer_binding_size.min(limits.max_buffer_size),
                )
                .ok_or(EffectSpatialGpuError::UnsupportedPass(
                    "pixel_burst_device_budget",
                ))?;
                let output = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.record_pixel_burst(device, encoder, source, output, &packet)?;
                return Ok(output.clone());
            }
            EffectGpuSpatialPass::Liquify { grade, sampling } => {
                let sampling = sampling.ok_or(EffectSpatialGpuError::MissingImageSampling)?;
                let extent =
                    mondrian_effects::EffectFrameExtent::new(source.width(), source.height());
                let packet = grade.gpu_packet(
                    extent,
                    mondrian_effects::EffectRasterBounds::from_extent(extent),
                    sampling,
                )?;
                let output = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.record_liquify(device, encoder, source, output, &packet)?;
                return Ok(output.clone());
            }
            EffectGpuSpatialPass::ParticleSystem { .. } => {
                return Err(EffectSpatialGpuError::UnsupportedPass(
                    "particle_system_direct_output",
                ));
            }
            EffectGpuSpatialPass::MaskPathStroke { .. }
            | EffectGpuSpatialPass::ContourLightsPath { .. } => {
                // The driver prepares and validates the extent-bound layout before recording.
                return Err(EffectSpatialGpuError::UnsupportedPass(
                    "mask_path_stroke_direct_output",
                ));
            }
            EffectGpuSpatialPass::Caustics { .. }
            | EffectGpuSpatialPass::CardField { .. }
            | EffectGpuSpatialPass::Shatter { .. }
            | EffectGpuSpatialPass::Foam { .. }
            | EffectGpuSpatialPass::TimeDisplacement { .. }
            | EffectGpuSpatialPass::StabilizationReprojection { .. }
            | EffectGpuSpatialPass::WaveWorld { .. }
            | EffectGpuSpatialPass::Fog3D { .. }
            | EffectGpuSpatialPass::VideoCollage { .. } => {
                return Err(EffectSpatialGpuError::UnsupportedPass(
                    "multi_source_direct_output",
                ));
            }
            EffectGpuSpatialPass::SetMatte { sampling: None, .. } => {
                let output = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                return self.record_auxiliary(
                    device,
                    encoder,
                    pass,
                    source,
                    source,
                    output,
                    &[],
                    mondrian_effects::IDENTITY_AFFINE,
                );
            }
            EffectGpuSpatialPass::FillMatte { .. }
            | EffectGpuSpatialPass::ChannelCombinerLayer { .. }
            | EffectGpuSpatialPass::SetMatte { sampling: Some(_), .. }
            | EffectGpuSpatialPass::DisplacementMap { .. }
            | EffectGpuSpatialPass::DifferenceMatte { .. }
            | EffectGpuSpatialPass::Blend { .. }
            | EffectGpuSpatialPass::CompoundArithmetic { .. }
            | EffectGpuSpatialPass::Calculations { .. }
            | EffectGpuSpatialPass::SetChannels { .. }
            | EffectGpuSpatialPass::AnaglyphStereo { .. }
            | EffectGpuSpatialPass::CompoundBlur { .. }
            | EffectGpuSpatialPass::Texturize { .. }
            | EffectGpuSpatialPass::Glass { auxiliary: Some(_), .. }
            | EffectGpuSpatialPass::VectorBlur { auxiliary: Some(_), .. }
            | EffectGpuSpatialPass::MultiIdMatte { .. }
            | EffectGpuSpatialPass::DataMatte { .. }
            | EffectGpuSpatialPass::AmbientOcclusion { .. }
            | EffectGpuSpatialPass::ChannelExtract { .. }
            | EffectGpuSpatialPass::FieldDepth { .. }
            | EffectGpuSpatialPass::CameraLensBlur { auxiliary: Some(_), .. }
            | EffectGpuSpatialPass::EnvironmentMap { auxiliary: Some(_), .. }
            | EffectGpuSpatialPass::SurfaceMap { auxiliary: Some(_), .. }
            | EffectGpuSpatialPass::LightingEffects { auxiliary: Some(_), .. } => {
                return Err(EffectSpatialGpuError::MissingAuxiliaryInput);
            }
            EffectGpuSpatialPass::FindEdges { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.record_uniform_pass(
                    device,
                    encoder,
                    Kernel::FindEdges,
                    grade.gpu_controls(),
                    source,
                    destination,
                );
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Emboss { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.record_uniform_pass(
                    device,
                    encoder,
                    Kernel::Emboss,
                    grade.spatial_uniforms(),
                    source,
                    destination,
                );
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::ColorEmboss { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.record_uniform_pass(
                    device,
                    encoder,
                    Kernel::ColorEmboss,
                    grade.spatial_uniforms(),
                    source,
                    destination,
                );
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::RadialBlur { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let packet = grade
                    .projection_packet(source.width(), source.height())
                    .ok_or(EffectSpatialGpuError::UnsupportedPass("radial_blur_layout"))?;
                self.radial_blur.record(
                    device,
                    encoder,
                    source,
                    destination,
                    bytemuck::cast_slice(&packet),
                )?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Offset { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.record_uniform_pass(
                    device,
                    encoder,
                    Kernel::Offset,
                    grade.gpu_controls_for_grid(source.width(), source.height()),
                    source,
                    destination,
                );
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Twirl { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let words = grade.gpu_words(source.width(), source.height());
                self.twirl.record(device, encoder, source, destination, &words)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Spherize { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let words = grade.gpu_words(source.width(), source.height());
                self.spherize.record(device, encoder, source, destination, &words)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::VrRotateSphere { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let (params, extra, aces, _) = grade.gpu_controls();
                let (eye_width, eye_height) = grade.eye_size(width as usize, height as usize);
                return self.record_vr_rotate_sphere(
                    device,
                    encoder,
                    params,
                    extra,
                    aces,
                    [0.0, 0.0, eye_width as f32, eye_height as f32],
                    source,
                    destination,
                    width,
                    height,
                );
            }
            EffectGpuSpatialPass::VrSphereToPlane { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let (params, extra, aces, _) =
                    grade.gpu_controls_for_frame(width as usize, height as usize);
                return self.record_vr_sphere_to_plane(
                    device,
                    encoder,
                    params,
                    extra,
                    aces,
                    source,
                    destination,
                    width,
                    height,
                );
            }
            EffectGpuSpatialPass::VrProject2D { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let (params, extra, aces, extra1) = grade.gpu_controls();
                return self.record_vr_project_2d(
                    device,
                    encoder,
                    params,
                    extra,
                    aces,
                    extra1,
                    source,
                    destination,
                    width,
                    height,
                );
            }
            EffectGpuSpatialPass::Magnify { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let input =
                    mondrian_effects::EffectFrameExtent::new(source.width(), source.height());
                let expected = mondrian_effects::EffectRasterBounds::from_extent(input)
                    .checked_apply(pass.raster_change())
                    .ok_or(EffectSpatialGpuError::UnsupportedPass("magnify_bounds"))?;
                if source == destination
                    || expected.extent()
                        != mondrian_effects::EffectFrameExtent::new(
                            destination.width(),
                            destination.height(),
                        )
                {
                    return Err(EffectSpatialGpuError::UnsupportedPass("magnify_extent"));
                }
                let packet = grade
                    .projection_packet(source.width(), source.height())
                    .ok_or(EffectSpatialGpuError::UnsupportedPass("magnify_layout"))?;
                self.magnify.record(
                    device,
                    encoder,
                    source,
                    destination,
                    bytemuck::cast_slice(&packet),
                )?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Dent { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let (params, extra) = grade.gpu_controls();
                return self.record_dent(
                    device,
                    encoder,
                    params,
                    extra,
                    source,
                    destination,
                    width,
                    height,
                );
            }
            EffectGpuSpatialPass::Warp { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let (params, extra) = grade.gpu_controls();
                return self.record_warp(
                    device,
                    encoder,
                    params,
                    extra,
                    source,
                    destination,
                    width,
                    height,
                );
            }
            EffectGpuSpatialPass::GridWarp { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::UnsupportedPass(
                    "grid_warp_scratch_geometry",
                ))?;
                let (params, extra) = grade.gpu_controls(width as usize, height as usize);
                return self.record_grid_warp(
                    device,
                    encoder,
                    params,
                    extra,
                    source,
                    destination,
                    width,
                    height,
                );
            }
            EffectGpuSpatialPass::WireRemoval { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let (params, extra) = grade.gpu_controls();
                return self.record_wire_removal(
                    device,
                    encoder,
                    params,
                    extra,
                    source,
                    destination,
                    width,
                    height,
                );
            }
            EffectGpuSpatialPass::RoughenEdges { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let (params, extra, extra1) = grade.gpu_controls();
                return self.record_roughen_edges(
                    device,
                    encoder,
                    params,
                    extra,
                    grade.aces_controls(),
                    extra1,
                    source,
                    destination,
                    width,
                    height,
                );
            }
            EffectGpuSpatialPass::Convolution { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let (params, extra, aces) = grade.gpu_controls();
                self.record_uniform_pass(
                    device,
                    encoder,
                    Kernel::Convolution,
                    [params, extra, aces],
                    source,
                    destination,
                );
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::CropZoom { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.record_uniform_pass(
                    device,
                    encoder,
                    Kernel::CropZoom,
                    grade.gpu_zoom_controls(source.width(), source.height()),
                    source,
                    destination,
                );
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Mirror { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let words = grade.gpu_words(source.width(), source.height());
                self.mirror.record(device, encoder, source, destination, &words)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::PolarCoordinates { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let words = grade.gpu_words(source.width());
                self.polar_coordinates.record(device, encoder, source, destination, &words)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Plasma { controls, sampling } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let sampling = sampling.ok_or(EffectSpatialGpuError::MissingImageSampling)?;
                let words = controls
                    .gpu_words(source.width(), source.height(), sampling)
                    .ok_or(EffectSpatialGpuError::UnsupportedPass("plasma_axis_layout"))?;
                self.plasma.record(device, encoder, source, destination, &words)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::ChromaticAberration { amount } => {
                return self.record_prism(
                    device,
                    encoder,
                    PrismPlan::Legacy(*amount),
                    source,
                    scratch,
                );
            }
            EffectGpuSpatialPass::PrismBlur { grade } => {
                return self.record_prism(
                    device,
                    encoder,
                    PrismPlan::Prism(*grade),
                    source,
                    scratch,
                );
            }
            EffectGpuSpatialPass::Bulge { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let words = grade.gpu_words(source.width(), source.height());
                self.bulge.record(device, encoder, source, destination, &words)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::LinearColorKey { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let (params, extra) = grade.gpu_controls();
                return self.record_linear_color_key(
                    device,
                    encoder,
                    params,
                    extra,
                    source,
                    destination,
                    width,
                    height,
                );
            }
            EffectGpuSpatialPass::ColorOffset { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.record_uniform_pass(
                    device,
                    encoder,
                    Kernel::ColorOffset,
                    grade.gpu_controls_for_width(source.width()),
                    source,
                    destination,
                );
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Split { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let packet = grade
                    .projection_packet(source.width(), source.height())
                    .ok_or(EffectSpatialGpuError::UnsupportedPass("split_layout"))?;
                self.split.record(
                    device,
                    encoder,
                    source,
                    destination,
                    bytemuck::cast_slice(&packet),
                )?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Flip { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.record_uniform_pass(
                    device,
                    encoder,
                    Kernel::Flip,
                    grade.gpu_controls_for_extent(source.width(), source.height()),
                    source,
                    destination,
                );
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Ripple { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let words = grade
                    .gpu_words(source.width(), source.height())
                    .ok_or(EffectSpatialGpuError::UnsupportedPass("ripple_axis_layout"))?;
                self.ripple.record(device, encoder, source, destination, &words)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::WaveWarp { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let words = grade.gpu_words(source.width(), source.height()).ok_or(
                    EffectSpatialGpuError::UnsupportedPass("wave_warp_axis_layout"),
                )?;
                self.wave_warp.record(device, encoder, source, destination, &words)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Transform { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                return self.record_transform(
                    device,
                    encoder,
                    grade,
                    source,
                    destination,
                    width,
                    height,
                );
            }
            EffectGpuSpatialPass::StabilizationWarp { warp } => {
                if warp.is_identity() {
                    return Ok(source.clone());
                }
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let [a, b, x, c, d, y, p, q, w] = warp.gpu_controls();
                let [dx, dy, xx, xy, yx, yy, axis] = warp.scan_controls();
                let uniforms = SpatialPassUniform {
                    size: [width as f32, height as f32, 0.0, 0.0],
                    params: [a, b, x, p],
                    extra: [c, d, y, q],
                    aces: [w, dx, dy, axis],
                    extra1: [xx, xy, yx, yy],
                };
                let input = source.create_view(&wgpu::TextureViewDescriptor::default());
                let output = destination.create_view(&wgpu::TextureViewDescriptor::default());
                self.record_pass(
                    device,
                    encoder,
                    Kernel::StabilizationWarp,
                    &input,
                    &output,
                    &uniforms,
                );
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::CornerPin { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                return self.record_corner_pin(
                    device,
                    encoder,
                    grade,
                    source,
                    destination,
                    width,
                    height,
                );
            }
            EffectGpuSpatialPass::TurbulentDisplace { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let (params, extra, aces) = grade.gpu_controls();
                return self.record_turbulent_displace(
                    device,
                    encoder,
                    params,
                    extra,
                    aces,
                    source,
                    destination,
                    width,
                    height,
                );
            }
            EffectGpuSpatialPass::DirectionalBlur { length, direction_degrees } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let plan = mondrian_effects::DirectionalBlurPlan::new(*length, *direction_degrees)
                    .ok_or(EffectSpatialGpuError::UnsupportedPass("directional_blur"))?;
                if let Some(axis) = BoxBlurPlan::axial(plan) {
                    self.record_box_blur(device, encoder, axis, source, destination, None)?;
                } else {
                    let words = plan
                        .gpu_words()
                        .ok_or(EffectSpatialGpuError::UnsupportedPass("directional_blur"))?;
                    self.directional_blur.record(device, encoder, source, destination, &words)?;
                }
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::LensDistortion { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let words = grade.gpu_words(source.width(), source.height()).ok_or(
                    EffectSpatialGpuError::UnsupportedPass("lens_distortion_layout"),
                )?;
                self.lens_distortion.record(device, encoder, source, destination, &words)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::SimpleWireRemoval { grade } => {
                // Only the temporal recorder can provide a stage sample.
                if !grade.style().is_spatial() {
                    return Err(EffectSpatialGpuError::UnsupportedPass(
                        "simple_wire_removal_missing_sample",
                    ));
                }
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let words = grade.gpu_words(source.width(), source.height());
                // The shared shader never reads binding 2 for a spatial style.
                self.simple_wire_removal.record_inputs(
                    device,
                    encoder,
                    (source, Some(source)),
                    destination,
                    &words,
                )?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::IntegratedColor { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                self.integrated_color.record(device, encoder, grade, source, destination)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::FilmGrain { grade, origin } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let words = grade.gpu_words(source.width(), source.height(), *origin);
                self.film_grain.record(device, encoder, source, destination, &words)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::LensFlare { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let words = grade.gpu_words(source.width(), source.height());
                self.lens_flare.record(device, encoder, source, destination, &words)?;
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::ChromaticAberrationRemoval { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                return Ok(self.record_chromatic_aberration_removal(
                    device,
                    encoder,
                    *grade,
                    source,
                    destination,
                ));
            }
            EffectGpuSpatialPass::Deinterlace { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                return Ok(self.record_deinterlace(device, encoder, *grade, source, destination));
            }
            EffectGpuSpatialPass::Watercolor { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                return Ok(self.record_watercolor(device, encoder, *grade, source, destination));
            }
            EffectGpuSpatialPass::Basic3D { grade } => {
                let Some([params, extra, aces, extra1]) =
                    grade.gpu_controls(source.width(), source.height())
                else {
                    return Ok(source.clone());
                };
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let uniforms = SpatialPassUniform {
                    size: [source.width() as f32, source.height() as f32, 0.0, 0.0],
                    params,
                    extra,
                    aces,
                    extra1,
                };
                let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
                let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
                self.record_pass(
                    device,
                    encoder,
                    Kernel::Basic3D,
                    &input_view,
                    &output_view,
                    &uniforms,
                );
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::CameraView { grade } => {
                let Some([params, extra, aces, extra1]) =
                    grade.gpu_controls(source.width(), source.height())
                else {
                    return Ok(source.clone());
                };
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let uniforms = SpatialPassUniform {
                    size: [source.width() as f32, source.height() as f32, 0.0, 0.0],
                    params,
                    extra,
                    aces,
                    extra1,
                };
                let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
                let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
                self.record_pass(
                    device,
                    encoder,
                    Kernel::CameraView,
                    &input_view,
                    &output_view,
                    &uniforms,
                );
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::BlankingFill { grade } => {
                return self.record_blanking_fill(device, encoder, *grade, source, scratch);
            }
            EffectGpuSpatialPass::VrConverter { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let input =
                    mondrian_effects::EffectFrameExtent::new(source.width(), source.height());
                if !grade.accepts_input(input)
                    || grade.output_extent()
                        != mondrian_effects::EffectFrameExtent::new(width, height)
                    || (destination.width(), destination.height()) != (width, height)
                {
                    return Err(EffectSpatialGpuError::UnsupportedPass("vr_converter_grid"));
                }
                let [params, extra, aces, extra1] = grade.gpu_controls();
                let uniforms = SpatialPassUniform {
                    size: [
                        source.width() as f32,
                        source.height() as f32,
                        width as f32,
                        height as f32,
                    ],
                    params,
                    extra,
                    aces,
                    extra1,
                };
                self.record_pass(
                    device,
                    encoder,
                    Kernel::VrConverter,
                    &source.create_view(&Default::default()),
                    &destination.create_view(&Default::default()),
                    &uniforms,
                );
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::GrowBounds { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let input_extent =
                    mondrian_effects::EffectFrameExtent::new(source.width(), source.height());
                let extent = mondrian_effects::EffectRasterBounds::from_extent(input_extent)
                    .checked_outset(grade.output_outset())
                    .map(mondrian_effects::EffectRasterBounds::extent);
                if extent != Some(mondrian_effects::EffectFrameExtent::new(width, height))
                    || (destination.width(), destination.height()) != (width, height)
                {
                    return Err(EffectSpatialGpuError::UnsupportedPass(
                        "grow_bounds_output_geometry",
                    ));
                }
                let uniforms = SpatialPassUniform {
                    size: [source.width() as f32, source.height() as f32, 0.0, 0.0],
                    params: grade.gpu_controls(),
                    extra: [0.0; 4],
                    aces: [0.0; 4],
                    extra1: [0.0; 4],
                };
                let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
                let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
                self.record_pass(
                    device,
                    encoder,
                    Kernel::GrowBounds,
                    &input_view,
                    &output_view,
                    &uniforms,
                );
                return Ok(destination.clone());
            }
            EffectGpuSpatialPass::Deband { grade } => {
                return self.record_deband(device, encoder, *grade, source, scratch, width, height);
            }
            EffectGpuSpatialPass::Glow { grade } => {
                return self.record_glow(device, encoder, *grade, source, scratch, width, height);
            }
            EffectGpuSpatialPass::FractalNoise { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                let controls = grade.gpu_controls(width, height);
                let uniform = FractalNoiseUniform {
                    size: controls.size,
                    params: controls.params,
                    extra0: controls.extra0,
                    extra1: controls.extra1,
                    extra2: controls.extra2,
                    extra3: controls.extra3,
                    extra4: controls.extra4,
                    extra5: controls.extra5,
                };
                return self.record_fractal_noise(
                    device,
                    encoder,
                    &uniform,
                    source,
                    destination,
                    width,
                    height,
                );
            }
            EffectGpuSpatialPass::SelectiveColor { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                return self.record_selective_color(
                    device,
                    encoder,
                    *grade,
                    source,
                    destination,
                    width,
                    height,
                );
            }
            EffectGpuSpatialPass::Stroke { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                return self.record_stroke(
                    device,
                    encoder,
                    *grade,
                    source,
                    destination,
                    width,
                    height,
                );
            }
            EffectGpuSpatialPass::BezierWarp { grade } => {
                let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
                return self.record_bezier_warp(
                    device,
                    encoder,
                    *grade,
                    source,
                    destination,
                    width,
                    height,
                );
            }
            EffectGpuSpatialPass::ScreenKeyer { grade } => {
                return self
                    .record_screen_keyer(device, encoder, *grade, source, scratch, width, height);
            }
            EffectGpuSpatialPass::MatteRefine { grade } => {
                return self
                    .record_matte_refine(device, encoder, *grade, source, scratch, width, height);
            }
            EffectGpuSpatialPass::Choker { grade } => {
                return self.record_choker(device, encoder, *grade, source, scratch, width, height);
            }
            EffectGpuSpatialPass::Minimax { grade } => {
                return self
                    .record_minimax(device, encoder, *grade, source, scratch, width, height);
            }
            EffectGpuSpatialPass::ChannelBlur { grade } => {
                return self
                    .record_channel_blur(device, encoder, *grade, source, scratch, width, height);
            }
            EffectGpuSpatialPass::Median { grade } => {
                return self.record_median(device, encoder, *grade, source, scratch, width, height);
            }
            EffectGpuSpatialPass::DustScratches { grade } => {
                return self.record_dust_scratches(
                    device, encoder, *grade, source, scratch, width, height,
                );
            }
            EffectGpuSpatialPass::KeyCleaner { grade } => {
                return self
                    .record_key_cleaner(device, encoder, *grade, source, scratch, width, height);
            }
            EffectGpuSpatialPass::InnerOuterKey { grade } => {
                return self.record_inner_outer_key(
                    device, encoder, *grade, source, scratch, width, height,
                );
            }
            EffectGpuSpatialPass::SmartBlur { grade } => {
                return self
                    .record_smart_blur(device, encoder, *grade, source, scratch, width, height);
            }
            EffectGpuSpatialPass::GaussianBlur { .. } | EffectGpuSpatialPass::BoxBlur { .. } => {}
            EffectGpuSpatialPass::KeyMatte { .. }
            | EffectGpuSpatialPass::OcioColorSpaceTransform { .. } => {
                return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
            }
        }
        let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
        self.record_box_blur(
            device,
            encoder,
            BoxBlurPlan::new(pass)?,
            source,
            destination,
            scratch.get(1),
        )?;
        Ok(destination.clone())
    }

    /// Records the virtual-reality sphere rotation.
    ///
    /// `params` carries the horizontal and vertical fields of view in radians
    /// followed by the pitch and yaw, `extra` the roll, the direction switch,
    /// the frame layout code and the wrap flag, and `extra1` the eye sub-frame
    /// size. The eye size is divided with integer arithmetic on the CPU so both
    /// eyes split on exactly the same boundary as the kernel; the shader only
    /// compares against it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_vr_rotate_sphere(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        params: [f32; 4],
        extra: [f32; 4],
        aces: [f32; 4],
        extra1: [f32; 4],
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if width == 0 || height == 0 {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        let uniform = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params,
            extra,
            aces,
            extra1,
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::VrRotateSphere,
            &input_view,
            &output_view,
            &uniform,
        );
        Ok(destination.clone())
    }
    /// Records the equirectangular sphere to perspective plane projection.
    ///
    /// `params` carries the horizontal field of view in radians, its tangent,
    /// and the pitch and yaw in radians; `extra` carries the roll, the frame
    /// aspect ratio and the direction switch. The shader receives the whole
    /// frame: there is always a lens, so the tap is never a straight copy.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_vr_sphere_to_plane(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        params: [f32; 4],
        extra: [f32; 4],
        aces: [f32; 4],
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if width == 0 || height == 0 {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        let uniform = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params,
            extra,
            aces,
            extra1: [0.0; 4],
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::VrSphereToPlane,
            &input_view,
            &output_view,
            &uniform,
        );
        Ok(destination.clone())
    }
    /// Records the perspective card to panorama sphere projection.
    ///
    /// `params` carries `[h_fov_rad, v_fov_rad, tan(scale / 2),
    /// tan(stereo_disparity)]`, `extra` the source card pose and the feather
    /// fraction, `extra1` the projection pose and the frame layout code. The
    /// shader receives the whole frame and derives the eye size with the same
    /// integer division as [`VrFrameLayout::eye_size`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_vr_project_2d(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        params: [f32; 4],
        extra: [f32; 4],
        aces: [f32; 4],
        extra1: [f32; 4],
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if width == 0 || height == 0 {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        let uniform = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params,
            extra,
            aces,
            extra1,
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::VrProject2D,
            &input_view,
            &output_view,
            &uniform,
        );
        Ok(destination.clone())
    }
    /// Records the circular dent distortion.
    ///
    /// `params` carries `[centre_x, centre_y, size_fraction, strength]` and
    /// `extra` carries `[kind, edge, 0, 0]`. The inverse mapping uses the same
    /// `(1 - u^2)^2` falloff as the CPU kernel and returns pixels at or beyond
    /// the rim untouched.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_dent(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        params: [f32; 4],
        extra: [f32; 4],
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if width == 0 || height == 0 {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        let uniform = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params,
            extra,
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::Dent,
            &input_view,
            &output_view,
            &uniform,
        );
        Ok(destination.clone())
    }
    /// Records the arc warp.
    ///
    /// `params` carries `[bend, horizontal_distortion, vertical_distortion,
    /// style]` and `extra` carries `[axis, 0, 0, 0]`. The inverse mapping
    /// mirrors the CPU kernel step for step, so the two produce the same
    /// sample position for the same authored controls.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_warp(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        params: [f32; 4],
        extra: [f32; 4],
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if width == 0 || height == 0 {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        let uniform = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params,
            extra,
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::Warp,
            &input_view,
            &output_view,
            &uniform,
        );
        Ok(destination.clone())
    }
    /// Records the checkerboard grid warp.
    ///
    /// `params` carries `[cell_width, cell_height, blend, amplitude_ratio]`
    /// and `extra` carries `[cells_x, cells_y, 0, 0]`. The shader repeats the
    /// CPU mapping expression for expression, so both produce the same sample
    /// position for the same authored controls.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_grid_warp(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        params: [f32; 4],
        extra: [f32; 4],
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if width == 0 || height == 0 {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        let uniform = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params,
            extra,
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::GridWarp,
            &input_view,
            &output_view,
            &uniform,
        );
        Ok(destination.clone())
    }
    /// Prepare and record the shared field on the current stage's actual grid.
    pub(crate) fn record_detail_preserving_upscale(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        grade: mondrian_effects::DetailPreservingUpscaleGrade,
    ) -> Result<(), EffectSpatialGpuError> {
        let extent = mondrian_effects::EffectFrameExtent::new(source.width(), source.height());
        let plan = crate::detail_preserving_upscale_gpu::UpscaleGpuPlan::new(grade, extent).ok_or(
            EffectSpatialGpuError::UnsupportedPass("detail_preserving_upscale_raster"),
        )?;
        self.detail_preserving_upscale
            .get_or_init(|| {
                crate::detail_preserving_upscale_gpu::DetailPreservingUpscaleGpu::new(device)
            })
            .record(device, encoder, source, destination, &plan)
    }

    pub(crate) fn record_data_plane(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        source: &wgpu::Texture,
        auxiliary: &wgpu::Texture,
        destination: &wgpu::Texture,
        grade: mondrian_effects::data_plane::DataPlaneOperation,
    ) -> Result<(), EffectSpatialGpuError> {
        use mondrian_effects::data_plane::DataPlaneOperation;
        match grade {
            DataPlaneOperation::MultiId(_)
            | DataPlaneOperation::Matte(_)
            | DataPlaneOperation::Extract(_) => self
                .data_plane
                .get_or_init(|| crate::data_plane_gpu::DataPlaneGpu::new(device))
                .record(device, encoder, source, auxiliary, destination, grade),
            DataPlaneOperation::Occlusion(grade) => self
                .ambient_occlusion
                .get_or_init(|| crate::ambient_occlusion_gpu::AmbientOcclusionGpu::new(device))
                .record(device, encoder, source, auxiliary, destination, grade),
            DataPlaneOperation::FieldDepth(grade) => self
                .field_depth
                .get_or_init(|| crate::field_depth_gpu::FieldDepthGpu::new(device))
                .record(device, encoder, source, auxiliary, destination, grade),
        }
    }

    pub(crate) fn record_camera_lens_blur(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        pass: &EffectGpuSpatialPass,
        inputs: crate::camera_lens_blur_gpu::LensBlurInputs<'_>,
    ) -> Result<(), EffectSpatialGpuError> {
        self.camera_lens_blur
            .get_or_init(|| crate::camera_lens_blur_gpu::CameraLensBlurGpu::new(device))
            .record(device, encoder, pass, inputs)
    }

    pub(crate) fn record_paint(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        source: &wgpu::Texture,
        output: &wgpu::Texture,
        packet: &mondrian_effects::paint::PaintGpuPacket,
    ) -> Result<(), EffectSpatialGpuError> {
        self.paint
            .get_or_init(|| crate::paint_gpu::PaintGpu::new(device))
            .record(device, encoder, source, output, packet)
    }

    pub(crate) fn record_dead_pixel_fixer(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        source: &wgpu::Texture,
        output: &wgpu::Texture,
        packet: &mondrian_effects::dead_pixel_fixer::DeadPixelGpuPacket,
    ) -> Result<(), EffectSpatialGpuError> {
        self.dead_pixel_fixer
            .get_or_init(|| crate::dead_pixel_fixer_gpu::DeadPixelFixerGpu::new(device))
            .record(device, encoder, source, output, packet)
    }
    pub(crate) fn record_pixel_burst(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        source: &wgpu::Texture,
        output: &wgpu::Texture,
        packet: &mondrian_effects::pixel_burst::PixelBurstPacket,
    ) -> Result<(), EffectSpatialGpuError> {
        self.pixel_burst.record(device, encoder, source, output, packet.words())
    }

    pub(crate) fn record_liquify(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        source: &wgpu::Texture,
        output: &wgpu::Texture,
        packet: &mondrian_effects::liquify::LiquifyPacket,
    ) -> Result<(), EffectSpatialGpuError> {
        self.liquify.record(device, encoder, source, output, packet.words())
    }

    pub(crate) fn record_mapped_surface(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        pass: &EffectGpuSpatialPass,
        inputs: crate::mapped_surface_gpu::SurfaceInputs<'_>,
    ) -> Result<(), EffectSpatialGpuError> {
        self.surfaces.record(device, encoder, pass, inputs)
    }

    pub(crate) fn record_film_damage(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        pass: &EffectGpuSpatialPass,
        source: &wgpu::Texture,
        output: &wgpu::Texture,
        raster_stage: mondrian_effects::EffectRasterStage,
    ) -> Result<(), EffectSpatialGpuError> {
        self.film_damage
            .get_or_init(|| crate::film_damage_gpu::FilmDamageGpu::new(device))
            .record(device, encoder, pass, source, output, raster_stage)
    }

    pub(crate) fn record_advanced_lightning(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        pass: &EffectGpuSpatialPass,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        raster_stage: mondrian_effects::EffectRasterStage,
    ) -> Result<(), EffectSpatialGpuError> {
        let EffectGpuSpatialPass::AdvancedLightning { grade, sampling } = pass else {
            return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
        };
        let sampling = sampling.ok_or(EffectSpatialGpuError::MissingImageSampling)?;
        let extent = mondrian_effects::EffectFrameExtent::new(source.width(), source.height());
        let (primary, stage) = raster_stage
            .bind(extent)
            .map_err(|_| EffectSpatialGpuError::UnsupportedPass("advanced_lightning_stage"))?;
        let controls = mondrian_effects::advanced_lightning::lightning_gpu_controls(
            **grade, primary, stage, sampling,
        );
        self.advanced_lightning
            .get_or_init(|| crate::advanced_lightning_gpu::AdvancedLightningGpu::new(device))
            .record(device, encoder, source, destination, controls)
    }

    pub(crate) fn record_light_rays(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        pass: &EffectGpuSpatialPass,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
    ) -> Result<(), EffectSpatialGpuError> {
        let extent = mondrian_effects::EffectFrameExtent::new(source.width(), source.height());
        let plan = crate::light_rays_gpu::LightRaysGpuPlan::from_pass(pass, extent)?;
        self.light_rays
            .get_or_init(|| crate::light_rays_gpu::LightRaysGpu::new(device))
            .record(device, encoder, source, destination, &plan)
    }

    pub(crate) fn record_scalar_map(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        pass: &EffectGpuSpatialPass,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        auxiliary: Option<(
            &wgpu::Texture,
            [f32; 6],
            mondrian_effects::AuxiliarySampling,
        )>,
        raster_stage: mondrian_effects::EffectRasterStage,
    ) -> Result<(), EffectSpatialGpuError> {
        let extent = mondrian_effects::EffectFrameExtent::new(source.width(), source.height());
        let (primary, bounds) =
            raster_stage.bind(extent).map_err(|_| mondrian_effects::GlassError::Extent)?;
        let gpu = || self.glass.get_or_init(|| crate::glass_gpu::GlassGpu::new(device));
        match pass {
            EffectGpuSpatialPass::Glass { .. } => {
                let plan = crate::glass_gpu::GlassGpuPlan::new(pass, primary, bounds)?;
                gpu().record(device, encoder, source, destination, auxiliary, &plan)
            }
            EffectGpuSpatialPass::VectorBlur { .. } => {
                let plan = crate::glass_gpu::VectorBlurGpuPlan::new(pass, primary, bounds)?;
                gpu().record_vector_blur(device, encoder, source, destination, auxiliary, &plan)
            }
            _ => Err(EffectSpatialGpuError::UnsupportedPass(pass.name())),
        }
    }

    pub(crate) fn record_particle_system(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        layout: &crate::particle_system_gpu::ParticleGpuLayout,
        texture: Option<crate::multi_source_gpu::SourceRaster<'_>>,
    ) -> Result<(), EffectSpatialGpuError> {
        layout.check_limits(&device.limits())?;
        self.particle_system
            .get_or_init(|| crate::particle_system_gpu::ParticleGpu::new(device))
            .record(device, encoder, source, destination, layout, texture)
    }

    pub(crate) fn record_mask_path_stroke(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        layout: &crate::mask_path_stroke_gpu::StrokeLayout,
        roi: mondrian_effects::EffectPixelRoi,
    ) -> Result<(), EffectSpatialGpuError> {
        crate::mask_path_stroke_gpu::check_limits(layout, &device.limits())?;
        use crate::mask_path_stroke_gpu::StrokeLayout;
        let slot = match layout {
            StrokeLayout::Brush(_) => &self.mask_path_stroke,
            StrokeLayout::Dashes(_) => &self.dashed_paths,
        };
        slot.get_or_init(|| crate::mask_path_stroke_gpu::MaskPathStrokeGpu::new(device, layout))
            .record(device, encoder, source, destination, layout, roi)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_mask_deformation_pass(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        grade: &mondrian_effects::mask_deformation::MaskDeformation,
        sampling: Option<mondrian_core::ImageSampling>,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        let sampling = sampling.ok_or(EffectSpatialGpuError::MissingImageSampling)?;
        let extent = mondrian_effects::EffectFrameExtent::new(source.width(), source.height());
        let field = grade.prepare(
            extent,
            sampling,
            &mut mondrian_effects::EffectProcessorControl::uncancelled(),
        )?;
        self.record_mask_deformation(device, encoder, source, destination, &field)
    }

    /// Record a prepared mask deformation using the shared lattice and spans.
    pub(crate) fn record_mask_deformation(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        field: &mondrian_effects::mask_deformation::MaskDeformationRaster,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        self.mask_deformation
            .get_or_init(|| crate::mask_deformation_gpu::MaskDeformationGpu::new(device))
            .record(device, encoder, source, destination, field)
    }

    /// Records wire removal: clones pixels from a parallel displacement across
    /// the authored line.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_wire_removal(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        params: [f32; 4],
        extra: [f32; 4],
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if width == 0 || height == 0 {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        let uniform = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params,
            extra,
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::WireRemoval,
            &input_view,
            &output_view,
            &uniform,
        );
        Ok(destination.clone())
    }
    /// Records roughen edges: grows the silhouette along its own alpha gradient
    /// and styles the new rim.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_roughen_edges(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        params: [f32; 4],
        extra: [f32; 4],
        aces: [f32; 4],
        extra1: [f32; 4],
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if width == 0 || height == 0 {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        let uniform = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params,
            extra,
            aces,
            extra1,
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = destination.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::RoughenEdges,
            &input_view,
            &output_view,
            &uniform,
        );
        Ok(destination.clone())
    }
    pub(crate) const GAMUT_LIMITER_BYTES: u64 = std::mem::size_of::<GamutLimiterUniform>() as u64;
    pub(crate) const SPATIAL_UNIFORM_BYTES: u64 = std::mem::size_of::<SpatialPassUniform>() as u64;

    fn record_uniform_pass<const N: usize>(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        kernel: Kernel,
        controls: [[f32; 4]; N],
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
    ) {
        const { assert!(N >= 2 && N <= 4) }
        let (width, height) = (source.width(), source.height());
        let uniforms = SpatialPassUniform {
            size: [width as f32, height as f32, 0., 0.],
            params: controls[0],
            extra: controls[1],
            aces: controls.get(2).copied().unwrap_or_default(),
            extra1: controls.get(3).copied().unwrap_or_default(),
        };
        self.record_pass(
            device,
            encoder,
            kernel,
            &source.create_view(&Default::default()),
            &destination.create_view(&Default::default()),
            &uniforms,
        );
    }

    fn record_pass<T: bytemuck::Pod>(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        pipeline: Kernel,
        input: &wgpu::TextureView,
        output: &wgpu::TextureView,
        uniforms: &T,
    ) {
        let uniform_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("mondrian.effect-spatial.uniforms"),
            contents: bytemuck::bytes_of(uniforms),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        self.pipelines.draw(
            encoder,
            pipeline,
            output,
            &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(input),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: uniform_buffer.as_entire_binding(),
                },
            ],
        );
    }

    fn record_unsharp_mask(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        controls: [f32; 3],
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        use mondrian_effects::unsharp_mask::unsharp_mask_blur_controls;
        let [gain, radius, threshold] = controls;
        let size = [source.width() as f32, source.height() as f32, 0.0, 0.0];
        let destination = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
        let source_view = source.create_view(&Default::default());
        let destination_view = destination.create_view(&Default::default());
        let uniforms = SpatialPassUniform {
            size,
            params: [gain, threshold, 0.0, 0.0],
            extra: [0.0; 4],
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        if gain == 0.0 {
            self.record_composite_pass(
                device,
                encoder,
                Kernel::UnsharpMask,
                &source_view,
                &source_view,
                &destination_view,
                &uniforms,
            );
            return Ok(destination.clone());
        }
        let alternate = scratch.get(1).ok_or(EffectSpatialGpuError::UnsupportedPass(
            "unsharp_mask_scratch_geometry",
        ))?;
        let alternate_view = alternate.create_view(&Default::default());
        self.record_fractional_gaussian(
            device,
            encoder,
            size,
            [&source_view, &destination_view, &alternate_view],
            unsharp_mask_blur_controls(radius),
            false,
        );
        self.record_composite_pass(
            device,
            encoder,
            Kernel::UnsharpMask,
            &source_view,
            &alternate_view,
            &destination_view,
            &uniforms,
        );
        Ok(destination.clone())
    }

    /// Soften an AlphaMask with two destinations reused across the six draws.
    pub(crate) fn record_matte_feather(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        source: &wgpu::Texture,
        scratch: &wgpu::Texture,
        destination: &wgpu::Texture,
        kernel: mondrian_effects::box_blur::MatteFeatherKernel,
    ) {
        let kernel = BoxKernel::new(kernel.box_radius());
        self.record_fractional_gaussian(
            device,
            encoder,
            [source.width() as f32, source.height() as f32, 0.0, 0.0],
            [
                &source.create_view(&Default::default()),
                &scratch.create_view(&Default::default()),
                &destination.create_view(&Default::default()),
            ],
            [
                kernel.whole_radius() as f32,
                kernel.fraction(),
                kernel.normalization(),
            ],
            true,
        );
    }

    fn record_fractional_gaussian(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        size: [f32; 4],
        [source, horizontal_target, vertical_target]: [&wgpu::TextureView; 3],
        [whole, edge_weight, normalization]: [f32; 3],
        straight_output: bool,
    ) {
        let iterations = mondrian_effects::box_blur::MatteFeatherKernel::ITERATIONS;
        for iteration in 0..iterations {
            let first = iteration == 0;
            let horizontal = SpatialPassUniform {
                size,
                params: [0.0, 0.0, whole, edge_weight],
                extra: [normalization, 1.0, f32::from(u8::from(first)), 0.0],
                aces: [0.0; 4],
                extra1: [0.0; 4],
            };
            self.record_pass(
                device,
                encoder,
                Kernel::BoxBlur,
                if first { source } else { vertical_target },
                horizontal_target,
                &horizontal,
            );
            let vertical = SpatialPassUniform {
                params: [0.0, 1.0, whole, edge_weight],
                extra: [
                    normalization,
                    1.0,
                    0.0,
                    f32::from(u8::from(straight_output && iteration + 1 == iterations)),
                ],
                ..horizontal
            };
            self.record_pass(
                device,
                encoder,
                Kernel::BoxBlur,
                horizontal_target,
                vertical_target,
                &vertical,
            );
        }
    }

    /// Records the three-pass deband chain.
    ///
    /// The horizontal and vertical box blur passes reuse [`Self::box_blur`] and
    /// the exact uniform packing of the standalone box blur, except that the
    /// last pass deliberately does **not** unpremultiply: the merge needs the
    /// blurred copy in the same premultiplied plane as the original. The
    /// composite pass then writes `scratch[0]`, the texture the framework hands
    /// back, while `scratch[1]` and `scratch[2]` hold the blur intermediates.
    fn record_deband(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::DebandGrade,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if scratch.len() < 3 {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "deband_scratch_geometry",
            ));
        }
        let box_kernel = BoxKernel::new(grade.radius());
        let source_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let horizontal_view = scratch[1].create_view(&wgpu::TextureViewDescriptor::default());
        let vertical_view = scratch[2].create_view(&wgpu::TextureViewDescriptor::default());
        let horizontal = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params: [
                0.0,
                0.0,
                box_kernel.whole_radius() as f32,
                box_kernel.fraction(),
            ],
            extra: [
                box_kernel.normalization(),
                // Repeat the edge pixels, premultiply on the first pass, and never
                // unpremultiply: the auxiliary texture stays premultiplied.
                1.0,
                1.0,
                0.0,
            ],
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        self.record_pass(
            device,
            encoder,
            Kernel::BoxBlur,
            &source_view,
            &horizontal_view,
            &horizontal,
        );
        let vertical = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params: [
                0.0,
                1.0,
                box_kernel.whole_radius() as f32,
                box_kernel.fraction(),
            ],
            extra: [box_kernel.normalization(), 1.0, 0.0, 0.0],
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        self.record_pass(
            device,
            encoder,
            Kernel::BoxBlur,
            &horizontal_view,
            &vertical_view,
            &vertical,
        );
        let (params, extra) = grade.gpu_controls();
        let composite = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params,
            extra,
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        let destination_view = scratch[0].create_view(&wgpu::TextureViewDescriptor::default());
        self.record_composite_pass(
            device,
            encoder,
            Kernel::Deband,
            &source_view,
            &vertical_view,
            &destination_view,
            &composite,
        );
        Ok(scratch[0].clone())
    }

    /// Records the glow extract, blur, and composite stages.
    ///
    /// `scratch[0]` receives the merged frame, `scratch[1]` holds the extracted
    /// glow layer, and the blur passes ping-pong between `scratch[1]` and
    /// `scratch[2]`. The blur passes reuse [`Self::box_blur`] and the exact
    /// uniform packing of the standalone box blur: the first pass premultiplies
    /// the straight-alpha extraction and the last pass unpremultiplies it again,
    /// so the merge reads straight-alpha glow.
    fn record_glow(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::GlowGrade,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if scratch.len() < 3 {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "glow_scratch_geometry",
            ));
        }
        let source_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let (params, extra, aces, extra1) = grade.extract_gpu_controls();
        let extract = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params,
            extra,
            aces,
            extra1,
        };
        let glow_view = scratch[1].create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::GlowExtract,
            &source_view,
            &glow_view,
            &extract,
        );

        let box_kernel = BoxKernel::new(grade.radius());
        let dimensions = grade.dimensions();
        let mut axes = Vec::with_capacity(2);
        if dimensions.blurs_horizontal() {
            axes.push(0_u32);
        }
        if dimensions.blurs_vertical() {
            axes.push(1_u32);
        }
        let iterations = mondrian_effects::GLOW_BLUR_ITERATIONS;
        let total_passes = axes.len() * iterations as usize;
        // The extract wrote `scratch[1]`, and every blur pass writes the buffer
        // the previous pass did not read.
        let mut written = 1_usize;
        let mut pass_index = 0_usize;
        for _ in 0..iterations {
            for axis in &axes {
                let output = if written == 1 { 2 } else { 1 };
                let uniform = SpatialPassUniform {
                    size: [width as f32, height as f32, 0.0, 0.0],
                    params: [
                        0.0,
                        *axis as f32,
                        box_kernel.whole_radius() as f32,
                        box_kernel.fraction(),
                    ],
                    extra: [
                        box_kernel.normalization(),
                        // Repeat the edge pixels; premultiply the straight-alpha
                        // extraction on the first pass and unpremultiply it on the
                        // last, so the merge reads straight-alpha glow.
                        1.0,
                        f32::from(u8::from(pass_index == 0)),
                        f32::from(u8::from(pass_index + 1 == total_passes)),
                    ],
                    aces: [0.0; 4],
                    extra1: [0.0; 4],
                };
                let input_view =
                    scratch[written].create_view(&wgpu::TextureViewDescriptor::default());
                let output_view =
                    scratch[output].create_view(&wgpu::TextureViewDescriptor::default());
                self.record_pass(
                    device,
                    encoder,
                    Kernel::BoxBlur,
                    &input_view,
                    &output_view,
                    &uniform,
                );
                written = output;
                pass_index += 1;
            }
        }

        let (params, extra, aces, extra1) = grade.composite_gpu_controls();
        let composite = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params,
            extra,
            aces,
            extra1,
        };
        let glow_view = scratch[written].create_view(&wgpu::TextureViewDescriptor::default());
        let destination_view = scratch[0].create_view(&wgpu::TextureViewDescriptor::default());
        self.record_composite_pass(
            device,
            encoder,
            Kernel::GlowComposite,
            &source_view,
            &glow_view,
            &destination_view,
            &composite,
        );
        Ok(scratch[0].clone())
    }

    /// Records one fullscreen pass that reads the original and one auxiliary
    /// texture and writes the destination.
    /// Records the screen_keyer stages and returns the merged frame.
    ///
    /// `scratch[0]` receives the merged frame, `scratch[1]` and `scratch[2]`
    /// carry the preblur and the matte ping-pong, and `scratch[3]` holds the
    /// keyed matte. The preblur and the feather reuse [`Self::box_blur`] with the
    /// exact uniform packing of the standalone box blur; the shrink reuses
    /// [`Self::screen_keyer_erode`], which upsamples nothing and only reads `.x`.
    fn record_screen_keyer(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::ScreenKeyerGrade,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if scratch.len() < 4 {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "screen_keyer_scratch_geometry",
            ));
        }
        let size = [width as f32, height as f32, 0.0, 0.0];
        let source_view = source.create_view(&wgpu::TextureViewDescriptor::default());

        // The preblur softens the source before the key reads it, so the matte
        // follows the blurred separation instead of the sharp one.
        let mut key_input = source;
        if grade.preblur() > 0.0 {
            let box_kernel = BoxKernel::new(grade.preblur());
            for pass_index in 0..2_usize {
                let axis = pass_index as f32;
                let uniform = SpatialPassUniform {
                    size,
                    params: [
                        0.0,
                        axis,
                        box_kernel.whole_radius() as f32,
                        box_kernel.fraction(),
                    ],
                    extra: [
                        box_kernel.normalization(),
                        1.0,
                        f32::from(u8::from(pass_index == 0)),
                        f32::from(u8::from(pass_index == 1)),
                    ],
                    aces: [0.0; 4],
                    extra1: [0.0; 4],
                };
                let input_view = if pass_index == 0 {
                    source_view.clone()
                } else {
                    scratch[2].create_view(&wgpu::TextureViewDescriptor::default())
                };
                let output_view = if pass_index == 0 {
                    scratch[2].create_view(&wgpu::TextureViewDescriptor::default())
                } else {
                    scratch[1].create_view(&wgpu::TextureViewDescriptor::default())
                };
                self.record_pass(
                    device,
                    encoder,
                    Kernel::BoxBlur,
                    &input_view,
                    &output_view,
                    &uniform,
                );
            }
            key_input = &scratch[1];
        }

        // The key pass writes the matte into every channel of `scratch[3]`.
        let (params, extra, aces, extra1) = grade.key_gpu_controls();
        let key = SpatialPassUniform { size, params, extra, aces, extra1 };
        let key_input_view = key_input.create_view(&wgpu::TextureViewDescriptor::default());
        let matte_view = scratch[3].create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::ScreenKeyerKey,
            &key_input_view,
            &matte_view,
            &key,
        );

        // The morphology ping-pongs between `scratch[3]` and `scratch[2]` and
        // always ends on `scratch[3]`.
        let written = 3_usize;
        if grade.shrink_radius() > 0 {
            let uniform = SpatialPassUniform {
                size,
                params: [grade.edge_shrink().round(), 0.0, 0.0, 0.0],
                extra: [0.0; 4],
                aces: [0.0; 4],
                extra1: [0.0; 4],
            };
            let destination = 2_usize;
            let input_view = scratch[written].create_view(&wgpu::TextureViewDescriptor::default());
            let output_view =
                scratch[destination].create_view(&wgpu::TextureViewDescriptor::default());
            self.record_pass(
                device,
                encoder,
                Kernel::ScreenKeyerErode,
                &input_view,
                &output_view,
                &uniform,
            );
            let uniform = SpatialPassUniform {
                size,
                params: [grade.edge_shrink().round(), 1.0, 0.0, 0.0],
                extra: [0.0; 4],
                aces: [0.0; 4],
                extra1: [0.0; 4],
            };
            let input_view =
                scratch[destination].create_view(&wgpu::TextureViewDescriptor::default());
            let output_view = scratch[written].create_view(&wgpu::TextureViewDescriptor::default());
            self.record_pass(
                device,
                encoder,
                Kernel::ScreenKeyerErode,
                &input_view,
                &output_view,
                &uniform,
            );
        }
        if grade.edge_feather() > 0.0 {
            let box_kernel = BoxKernel::new(grade.edge_feather());
            let destination = 2_usize;
            for pass_index in 0..2_usize {
                let uniform = SpatialPassUniform {
                    size,
                    params: [
                        0.0,
                        pass_index as f32,
                        box_kernel.whole_radius() as f32,
                        box_kernel.fraction(),
                    ],
                    extra: [
                        box_kernel.normalization(),
                        1.0,
                        f32::from(u8::from(pass_index == 0)),
                        f32::from(u8::from(pass_index == 1)),
                    ],
                    aces: [0.0; 4],
                    extra1: [0.0; 4],
                };
                let input_index = if pass_index == 0 {
                    written
                } else {
                    destination
                };
                let output_index = if pass_index == 0 {
                    destination
                } else {
                    written
                };
                let input_view =
                    scratch[input_index].create_view(&wgpu::TextureViewDescriptor::default());
                let output_view =
                    scratch[output_index].create_view(&wgpu::TextureViewDescriptor::default());
                self.record_pass(
                    device,
                    encoder,
                    Kernel::BoxBlur,
                    &input_view,
                    &output_view,
                    &uniform,
                );
            }
        }

        let (params, extra, aces, extra1) = grade.composite_gpu_controls();
        let composite = SpatialPassUniform { size, params, extra, aces, extra1 };
        let matte_view = scratch[written].create_view(&wgpu::TextureViewDescriptor::default());
        let destination_view = scratch[0].create_view(&wgpu::TextureViewDescriptor::default());
        self.record_composite_pass(
            device,
            encoder,
            Kernel::ScreenKeyerComposite,
            &source_view,
            &matte_view,
            &destination_view,
            &composite,
        );
        Ok(scratch[0].clone())
    }

    /// Records the matte refine stages and returns the merged frame.
    ///
    /// `scratch[0]` receives the merged frame, `scratch[1]` the optionally
    /// cleaned source, and `scratch[2]`/`scratch[3]` ping-pong the matte. Every
    /// matte stage is two passes, so the matte always lands back on
    /// `scratch[2]`; when no stage runs the composite reads the frame alpha.
    fn record_matte_refine(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::MatteRefineGrade,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if scratch.len() < 4 {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "matte_refine_scratch_geometry",
            ));
        }
        let size = [width as f32, height as f32, 0.0, 0.0];
        let source_view = source.create_view(&wgpu::TextureViewDescriptor::default());

        // The cleanup replaces the colour fringe of the soft pixels and keeps
        // the alpha, so every later matte pass can still read the frame alpha.
        if grade.cleans_edge_color() {
            let uniform = SpatialPassUniform {
                size,
                params: grade.cleanup_gpu_controls(),
                extra: [0.0; 4],
                aces: [0.0; 4],
                extra1: [0.0; 4],
            };
            let output_view = scratch[1].create_view(&wgpu::TextureViewDescriptor::default());
            self.record_pass(
                device,
                encoder,
                Kernel::MatteRefineCleanup,
                &source_view,
                &output_view,
                &uniform,
            );
        }
        let colour_view = if grade.cleans_edge_color() {
            scratch[1].create_view(&wgpu::TextureViewDescriptor::default())
        } else {
            source_view.clone()
        };

        let mut matte = None;
        let mut written = 3_usize;
        let iterations = grade.blur_iterations();
        let no_extra = [0.0_f32; 4];
        if grade.smooths() && grade.extend_smooth() {
            for _ in 0..iterations {
                for axis in 0..2_u32 {
                    self.record_matte_pass(
                        device,
                        encoder,
                        Kernel::MatteRefineSmooth,
                        source,
                        scratch,
                        &mut matte,
                        &mut written,
                        size,
                        grade.smooth_gpu_controls(axis as f32, false),
                        no_extra,
                        no_extra,
                        MatteReadFlag::Params,
                    );
                }
            }
        }
        if grade.grows() {
            for axis in 0..2_u32 {
                self.record_matte_pass(
                    device,
                    encoder,
                    Kernel::ScreenKeyerErode,
                    source,
                    scratch,
                    &mut matte,
                    &mut written,
                    size,
                    grade.morphology_gpu_controls(grade.grow_radius(), axis as f32, true, false),
                    no_extra,
                    no_extra,
                    MatteReadFlag::Params,
                );
            }
        }
        if grade.shrinks() {
            for axis in 0..2_u32 {
                self.record_matte_pass(
                    device,
                    encoder,
                    Kernel::ScreenKeyerErode,
                    source,
                    scratch,
                    &mut matte,
                    &mut written,
                    size,
                    grade.morphology_gpu_controls(grade.shrink_radius(), axis as f32, false, false),
                    no_extra,
                    no_extra,
                    MatteReadFlag::Params,
                );
            }
        }
        if grade.smooths() && !grade.extend_smooth() {
            for _ in 0..iterations {
                for axis in 0..2_u32 {
                    self.record_matte_pass(
                        device,
                        encoder,
                        Kernel::MatteRefineSmooth,
                        source,
                        scratch,
                        &mut matte,
                        &mut written,
                        size,
                        grade.smooth_gpu_controls(axis as f32, false),
                        no_extra,
                        no_extra,
                        MatteReadFlag::Params,
                    );
                }
            }
        }
        if grade.feathers() {
            let box_kernel = BoxKernel::new(grade.feather());
            for _ in 0..iterations {
                for axis in 0..2_u32 {
                    let (params, extra, extra1) = grade.feather_gpu_controls(
                        axis as f32,
                        box_kernel.whole_radius(),
                        box_kernel.fraction(),
                        box_kernel.normalization(),
                        false,
                    );
                    self.record_matte_pass(
                        device,
                        encoder,
                        Kernel::MatteRefineFeather,
                        source,
                        scratch,
                        &mut matte,
                        &mut written,
                        size,
                        params,
                        extra,
                        extra1,
                        MatteReadFlag::Extra1,
                    );
                }
            }
        }

        let read_frame = matte.is_none();
        let (params, extra1) = grade.composite_gpu_controls(read_frame);
        let composite = SpatialPassUniform {
            size,
            params,
            extra: no_extra,
            aces: [0.0; 4],
            extra1,
        };
        let auxiliary_view = match matte {
            Some(index) => scratch[index].create_view(&wgpu::TextureViewDescriptor::default()),
            None => source_view.clone(),
        };
        let destination_view = scratch[0].create_view(&wgpu::TextureViewDescriptor::default());
        self.record_composite_pass(
            device,
            encoder,
            Kernel::MatteRefineComposite,
            &colour_view,
            &auxiliary_view,
            &destination_view,
            &composite,
        );
        Ok(scratch[0].clone())
    }

    /// Records the choker morphology chain.
    ///
    /// `scratch[1]` receives the horizontal min/max of the frame alpha,
    /// `scratch[0]` the vertical pass over that intermediate, which is the matte
    /// plane the composite reads. The composite keeps the source colour and only
    /// replaces the alpha, so it writes back into `scratch[1]`.
    fn record_choker(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::ChokerGrade,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if scratch.len() < 2 {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "choker_scratch_geometry",
            ));
        }
        let size = [width as f32, height as f32, 0.0, 0.0];
        // `[radius, dilate, 0, 0]`; the axis and the "read the frame alpha" flag
        // are per pass, because only the horizontal pass starts from the frame.
        let (stage, extra) = grade.gpu_controls();
        let no_extra = [0.0_f32; 4];
        let source_view = source.create_view(&wgpu::TextureViewDescriptor::default());

        let horizontal = SpatialPassUniform {
            size,
            params: [stage[0], 0.0, stage[1], 1.0],
            extra,
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        let horizontal_view = scratch[1].create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::ScreenKeyerErode,
            &source_view,
            &horizontal_view,
            &horizontal,
        );

        let vertical = SpatialPassUniform {
            size,
            params: [stage[0], 1.0, stage[1], 0.0],
            extra,
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        let matte_view = scratch[0].create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::ScreenKeyerErode,
            &horizontal_view,
            &matte_view,
            &vertical,
        );

        let composite = SpatialPassUniform {
            size,
            params: no_extra,
            extra: no_extra,
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        let auxiliary_view = scratch[0].create_view(&wgpu::TextureViewDescriptor::default());
        let destination_view = scratch[1].create_view(&wgpu::TextureViewDescriptor::default());
        self.record_composite_pass(
            device,
            encoder,
            Kernel::ChokerComposite,
            &source_view,
            &auxiliary_view,
            &destination_view,
            &composite,
        );
        Ok(scratch[1].clone())
    }

    /// Records the key cleaner morphology chain.
    ///
    /// `scratch[0]` receives the horizontal minimum, `scratch[1]` the vertical
    /// one. When the chatter softening is on, the horizontal half of the box
    /// average writes `scratch[2]`; the composite then runs the vertical half,
    /// the contrast curve and the strength blend, reading whichever matte plane
    /// the chain produced. It writes into `scratch[0]` and keeps the source
    /// colour, because the effect never reads it.
    ///
    /// Both erosion passes always run, even at radius zero: the one-tap window
    /// is then just the shader's clamp to `<= 1`, which is what keeps an
    /// out-of-range authored alpha identical on the CPU and GPU paths.
    fn record_key_cleaner(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::KeyCleanerGrade,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        // Two matte planes are not enough: the horizontal box would have to
        // overwrite a plane the composite still reads.
        if scratch.len() < 3 {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "key_cleaner_scratch_geometry",
            ));
        }
        let size = [width as f32, height as f32, 0.0, 0.0];
        // `[radius, 0, 0, 0]` and `[chatter_pixels, contrast, strength, 0]`.
        let (stage, control) = grade.gpu_controls();
        let no_extra = [0.0_f32; 4];
        let source_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let horizontal_view = scratch[0].create_view(&wgpu::TextureViewDescriptor::default());
        let vertical_view = scratch[1].create_view(&wgpu::TextureViewDescriptor::default());

        let horizontal = SpatialPassUniform {
            size,
            params: [stage[0], 0.0, 0.0, 1.0],
            extra: no_extra,
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        self.record_pass(
            device,
            encoder,
            Kernel::ScreenKeyerErode,
            &source_view,
            &horizontal_view,
            &horizontal,
        );

        let vertical = SpatialPassUniform {
            size,
            params: [stage[0], 1.0, 0.0, 0.0],
            extra: no_extra,
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        self.record_pass(
            device,
            encoder,
            Kernel::ScreenKeyerErode,
            &horizontal_view,
            &vertical_view,
            &vertical,
        );

        let blur_pixels = control[0];
        let softened_view = if blur_pixels > 0.0 {
            let horizontal_box = SpatialPassUniform {
                size,
                // `[0, axis_horizontal, whole, fraction]`; the divisor is the
                // same `2F+1` the composite divides the vertical sum by.
                params: [0.0, 0.0, blur_pixels, 0.0],
                extra: [2.0 * blur_pixels + 1.0, 1.0, 0.0, 0.0],
                aces: [0.0; 4],
                extra1: [0.0; 4],
            };
            let softened_texture = scratch[2].create_view(&wgpu::TextureViewDescriptor::default());
            self.record_pass(
                device,
                encoder,
                Kernel::BoxBlur,
                &vertical_view,
                &softened_texture,
                &horizontal_box,
            );
            softened_texture
        } else {
            vertical_view
        };

        let composite = SpatialPassUniform {
            size,
            params: [blur_pixels, control[1], control[2], 0.0],
            extra: no_extra,
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        let destination_view = scratch[0].create_view(&wgpu::TextureViewDescriptor::default());
        self.record_composite_pass(
            device,
            encoder,
            Kernel::KeyCleanerComposite,
            &source_view,
            &softened_view,
            &destination_view,
            &composite,
        );
        Ok(scratch[0].clone())
    }

    /// Records the inner/outer key chain: matte, optional choke and feather, and
    /// the composite.
    ///
    /// The chain follows the authored grade (design §6): the matte draw always
    /// runs, the choke adds one draw per axis, the feather adds one horizontal
    /// draw, and the final draw always folds the composite into the destination
    /// `scratch[0]`. The matte plane ping-pongs between `scratch[1]` and
    /// `scratch[2]`, so an intermediate draw never overwrites a plane the next
    /// draw still samples and the destination is only ever written once.
    ///
    /// The count is 2, 3, 4 or 5 while [`EffectSpatialGpu::texture_pass_count`]
    /// stays at three: the pool is sized for the planes, not the draws.
    #[allow(clippy::too_many_arguments)]
    fn record_inner_outer_key(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::InnerOuterKeyGrade,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        // The destination plus the two ping-pong planes. Every draw below binds
        // a plane in both texture slots because the composite layout always
        // carries an auxiliary slot, so a smaller pool would alias an input.
        if scratch.len() < 3 {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "inner_outer_key_scratch_geometry",
            ));
        }
        let size = [width as f32, height as f32, 0.0, 0.0];
        let no_extra = [0.0_f32; 4];
        let source_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let destination_view = scratch[0].create_view(&wgpu::TextureViewDescriptor::default());
        let first_plane = scratch[1].create_view(&wgpu::TextureViewDescriptor::default());
        let second_plane = scratch[2].create_view(&wgpu::TextureViewDescriptor::default());

        // Draw 1: the matte plane. Both estimates are sampled here at draw time,
        // so the authored points can move without rebuilding the pipeline. The
        // auxiliary slot repeats the source; the fragment entry never reads it.
        let matte = grade.matte_gpu_controls();
        self.record_composite_pass(
            device,
            encoder,
            Kernel::InnerOuterKeyMatte,
            &source_view,
            &source_view,
            &first_plane,
            &SpatialPassUniform {
                size,
                params: matte.params,
                extra: matte.extra,
                aces: matte.aces,
                extra1: matte.extra1,
            },
        );

        // Draws 2 and 3: the separable choke over the scalar matte plane. A
        // positive radius dilates, a negative one erodes, and each axis reads
        // only `.r`; the other channels stay zero, so the plane is never
        // premultiplied.
        if grade.chokes() {
            let choke = SpatialPassUniform {
                size,
                params: grade.choke_gpu_controls(),
                extra: no_extra,
                aces: [0.0; 4],
                extra1: [0.0; 4],
            };
            self.record_composite_pass(
                device,
                encoder,
                Kernel::InnerOuterKeyChokeHorizontal,
                &first_plane,
                &first_plane,
                &second_plane,
                &choke,
            );
            self.record_composite_pass(
                device,
                encoder,
                Kernel::InnerOuterKeyChokeVertical,
                &second_plane,
                &second_plane,
                &first_plane,
                &choke,
            );
        }

        // The last draw always runs the composite; `composite_gpu_controls`
        // repeats the estimate cells so the despill target is the sampled
        // colour, exactly like the matte draw.
        let composite = grade.composite_gpu_controls();
        if grade.feathers() {
            // Draw 4: the horizontal box half, into the second plane.
            let feather = SpatialPassUniform {
                size,
                params: grade.feather_gpu_controls(),
                extra: no_extra,
                aces: [0.0; 4],
                extra1: [0.0; 4],
            };
            self.record_composite_pass(
                device,
                encoder,
                Kernel::InnerOuterKeyFeatherHorizontal,
                &first_plane,
                &first_plane,
                &second_plane,
                &feather,
            );
            // Draw 5 (or the final draw of the feather-only chain): the vertical
            // half folds the composite, so the matte never leaves the plane.
            // `params.z` carries the radius because `.x`/`.y` are already the
            // despill tier and the matte-source side.
            self.record_composite_pass(
                device,
                encoder,
                Kernel::InnerOuterKeyFeather,
                &source_view,
                &second_plane,
                &destination_view,
                &SpatialPassUniform {
                    size,
                    params: [
                        composite.params[0],
                        composite.params[1],
                        grade.feather_radius() as f32,
                        0.0,
                    ],
                    extra: composite.extra,
                    aces: composite.aces,
                    extra1: composite.extra1,
                },
            );
        } else {
            // No feather: the composite reads the matte plane directly.
            self.record_composite_pass(
                device,
                encoder,
                Kernel::InnerOuterKeyComposite,
                &source_view,
                &first_plane,
                &destination_view,
                &SpatialPassUniform {
                    size,
                    params: composite.params,
                    extra: composite.extra,
                    aces: composite.aces,
                    extra1: composite.extra1,
                },
            );
        }
        Ok(scratch[0].clone())
    }

    /// Records the smart blur: one separable gated mean per draw.
    ///
    /// The gate always compares against the untouched source, so binding 0 is
    /// the source on both draws while binding 1 is the pass input — the source
    /// again on the horizontal draw, the horizontal plane on the vertical one.
    /// The mode composite folds into the vertical draw, exactly like the CPU
    /// kernel, so the intermediate plane stays a plain premultiplied mean.
    pub(crate) fn record_bilateral(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        source: &wgpu::Texture,
        output: &wgpu::Texture,
        grade: mondrian_effects::BilateralBlurGrade,
    ) -> Result<(), EffectSpatialGpuError> {
        let limits = device.limits();
        let binding_limit = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
        let plan =
            crate::bilateral_gpu::BilateralGpuPlan::new(grade, source.width(), source.height())
                .filter(|plan| {
                    plan.fits(binding_limit)
                        && plan.working_bytes
                            <= crate::spatial_driver::GPU_SPATIAL_SCRATCH_BUDGET_BYTES
                })
                .ok_or(EffectSpatialGpuError::UnsupportedPass(
                    "bilateral_blur_working_set",
                ))?;
        self.bilateral
            .get_or_init(|| crate::bilateral_gpu::BilateralGpu::new(device, output.format()))
            .record(device, encoder, source, output, grade, plan);
        Ok(())
    }

    fn record_smart_blur(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::SmartBlurGrade,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        // One plane for the horizontal mean, one for the finished frame: the
        // source has to survive both draws because the gate reads it.
        if scratch.len() < 2 {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "smart_blur_scratch_geometry",
            ));
        }
        let size = [width as f32, height as f32, 0.0, 0.0];
        let (params, _) = grade.gpu_controls();
        let source_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let horizontal_view = scratch[0].create_view(&wgpu::TextureViewDescriptor::default());
        let destination_view = scratch[1].create_view(&wgpu::TextureViewDescriptor::default());

        // `params.w` is the axis selector: 0 averages along the row, 1 along the
        // column. The horizontal draw carries mode zero, which makes the shader
        // return the plain premultiplied mean instead of a mode composite.
        let horizontal = SpatialPassUniform {
            size,
            params: [params[0], params[1], 0.0, 0.0],
            extra: [0.0; 4],
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        self.record_composite_pass(
            device,
            encoder,
            Kernel::SmartBlur,
            &source_view,
            &source_view,
            &horizontal_view,
            &horizontal,
        );

        let vertical = SpatialPassUniform {
            size,
            params: [params[0], params[1], params[2], 1.0],
            extra: [0.0; 4],
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        self.record_composite_pass(
            device,
            encoder,
            Kernel::SmartBlur,
            &source_view,
            &horizontal_view,
            &destination_view,
            &vertical,
        );
        Ok(scratch[1].clone())
    }

    /// Records the minimax chain: one minimum or maximum step per pass.
    ///
    /// The chain comes straight from the grade's table, so it is 1, 2 or 4
    /// passes and always matches [`EffectSpatialGpu::texture_pass_count`]. Each
    /// pass reads the original texture (first pass) or the previous scratch
    /// frame, and writes into its own scratch frame; the last one is the result.
    fn record_minimax(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::MinimaxGrade,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        let passes = grade.passes();
        if scratch.len() < passes.len() {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "minimax_scratch_geometry",
            ));
        }
        let size = [width as f32, height as f32, 0.0, 0.0];
        // `dont_shrink_edges` travels in `extra`; the shader strips the alpha bit
        // from minimum passes itself, exactly like the CPU kernel does.
        let extra = [
            f32::from(u8::from(grade.dont_shrink_edges())),
            0.0,
            0.0,
            0.0,
        ];
        let mask = grade.channel().mask() as f32;
        for (index, pass) in passes.iter().enumerate() {
            let uniform = SpatialPassUniform {
                size,
                params: [
                    grade.radius() as f32,
                    pass.axis as f32,
                    pass.extreme as f32,
                    mask,
                ],
                extra,
                aces: [0.0; 4],
                extra1: [0.0; 4],
            };
            let input_view = if index == 0 {
                source.create_view(&wgpu::TextureViewDescriptor::default())
            } else {
                scratch[index - 1].create_view(&wgpu::TextureViewDescriptor::default())
            };
            let output_view = scratch[index].create_view(&wgpu::TextureViewDescriptor::default());
            self.record_pass(
                device,
                encoder,
                Kernel::Minimax,
                &input_view,
                &output_view,
                &uniform,
            );
        }
        Ok(scratch[passes.len() - 1].clone())
    }

    /// Records the channel blur chain: one separable box-blur step per axis.
    ///
    /// The pass count is `1` for a single axis and `2` for both, and always
    /// matches [`EffectSpatialGpu::texture_pass_count`]. The horizontal pass
    /// reads the original texture and writes `scratch[0]`; the vertical pass
    /// reads `scratch[0]` and writes `scratch[1]`. Radii are rounded and clamped
    /// to the frame extent here so the shader sees the same integers as
    /// [`mondrian_effects::ChannelBlurGrade::radii`].
    fn record_channel_blur(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::ChannelBlurGrade,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        let direction = grade.direction();
        let axes = [direction.blurs_horizontal(), direction.blurs_vertical()];
        let pass_count = axes.iter().filter(|blurs| **blurs).count();
        if pass_count == 0 {
            return Err(EffectSpatialGpuError::UnsupportedPass("channel_blur_axis"));
        }
        if scratch.len() < pass_count {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "channel_blur_scratch_geometry",
            ));
        }
        let size = [width as f32, height as f32, 0.0, 0.0];
        let radii = grade.radii(width as usize, height as usize);
        let params = [
            radii[0] as f32,
            radii[1] as f32,
            radii[2] as f32,
            radii[3] as f32,
        ];
        let repeat_edge = f32::from(u8::from(grade.repeat_edge_pixels()));
        let mut written = 0;
        for (axis, blurs) in axes.iter().enumerate() {
            if !blurs {
                continue;
            }
            let uniform = SpatialPassUniform {
                size,
                params,
                extra: [repeat_edge, axis as f32, 0.0, 0.0],
                aces: [0.0; 4],
                extra1: [0.0; 4],
            };
            let input_view = if written == 0 {
                source.create_view(&wgpu::TextureViewDescriptor::default())
            } else {
                scratch[written - 1].create_view(&wgpu::TextureViewDescriptor::default())
            };
            let output_view = scratch[written].create_view(&wgpu::TextureViewDescriptor::default());
            self.record_pass(
                device,
                encoder,
                Kernel::ChannelBlur,
                &input_view,
                &output_view,
                &uniform,
            );
            written += 1;
        }
        Ok(scratch[written - 1].clone())
    }

    /// Records the median pass: one gather that selects the window median.
    ///
    /// The radius is rounded and clamped to the frame extent here so the shader
    /// sees the same integer as [`mondrian_effects::MedianGrade::radius_pixels`].
    /// The admission path already rejected radii past
    /// [`mondrian_effects::MEDIAN_GPU_MAX_RADIUS`]; the check below only guards a
    /// direct call.
    fn record_median(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::MedianGrade,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if scratch.is_empty() {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "median_scratch_geometry",
            ));
        }
        let radius = grade.radius_pixels(width, height);
        if radius > mondrian_effects::MEDIAN_GPU_MAX_RADIUS {
            return Err(EffectSpatialGpuError::UnsupportedPass("median_radius"));
        }
        let (params, extra) = grade.gpu_controls();
        let uniform = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params: [radius as f32, params[1], 0.0, 0.0],
            extra,
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = scratch[0].create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::Median,
            &input_view,
            &output_view,
            &uniform,
        );
        Ok(scratch[0].clone())
    }

    /// Records the dust & scratches pass: one gather that gates the window
    /// median against the centre pixel.
    ///
    /// The radius is rounded and clamped to the frame extent here so the shader
    /// sees the same integer as
    /// [`mondrian_effects::DustScratchesGrade::radius_pixels`]. The admission
    /// path already rejected radii past
    /// [`mondrian_effects::DUST_SCRATCHES_GPU_MAX_RADIUS`]; the check below only
    /// guards a direct call.
    fn record_dust_scratches(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::DustScratchesGrade,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if scratch.is_empty() {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "dust_scratches_scratch_geometry",
            ));
        }
        let radius = grade.radius_pixels(width, height);
        if radius > mondrian_effects::DUST_SCRATCHES_GPU_MAX_RADIUS {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "dust_scratches_radius",
            ));
        }
        let uniform = SpatialPassUniform {
            size: [width as f32, height as f32, 0.0, 0.0],
            params: [
                radius as f32,
                grade.threshold(),
                f32::from(u8::from(grade.operates_on_alpha())),
                0.0,
            ],
            extra: [0.0; 4],
            aces: [0.0; 4],
            extra1: [0.0; 4],
        };
        let input_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = scratch[0].create_view(&wgpu::TextureViewDescriptor::default());
        self.record_pass(
            device,
            encoder,
            Kernel::DustScratches,
            &input_view,
            &output_view,
            &uniform,
        );
        Ok(scratch[0].clone())
    }

    /// Records one matte filter pass and advances the matte ping-pong.
    ///
    /// The first matte pass binds the frame and asks the shader for the frame
    /// alpha; every later pass binds `scratch[2]` and reads the matte channel.
    #[allow(clippy::too_many_arguments)]
    fn record_matte_pass(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        pipeline: Kernel,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
        matte: &mut Option<usize>,
        written: &mut usize,
        size: [f32; 4],
        mut params: [f32; 4],
        extra: [f32; 4],
        mut extra1: [f32; 4],
        flag: MatteReadFlag,
    ) {
        let read_frame = f32::from(u8::from(matte.is_none()));
        match flag {
            MatteReadFlag::Params => params[3] = read_frame,
            MatteReadFlag::Extra1 => extra1[0] = read_frame,
        }
        let input_view = match *matte {
            Some(index) => scratch[index].create_view(&wgpu::TextureViewDescriptor::default()),
            None => source.create_view(&wgpu::TextureViewDescriptor::default()),
        };
        let output_view = scratch[*written].create_view(&wgpu::TextureViewDescriptor::default());
        let uniform = SpatialPassUniform { size, params, extra, aces: [0.0; 4], extra1 };
        self.record_pass(
            device,
            encoder,
            pipeline,
            &input_view,
            &output_view,
            &uniform,
        );
        *matte = Some(*written);
        *written = if *written == 3 { 2 } else { 3 };
    }

    fn record_blanking_fill(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        grade: mondrian_effects::BlankingFillGrade,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        if grade.is_identity() {
            return Ok(source.clone());
        }
        let first = scratch.first().ok_or(EffectSpatialGpuError::EmptyFrame)?;
        let uniforms = grade.gpu_controls(source.width(), source.height());
        let original = source.create_view(&wgpu::TextureViewDescriptor::default());
        let first_view = first.create_view(&wgpu::TextureViewDescriptor::default());
        if grade.warps_top_layer() {
            self.record_composite_pass(
                device,
                encoder,
                Kernel::BlankingFillWarp,
                &original,
                &original,
                &first_view,
                &uniforms,
            );
            return Ok(first.clone());
        }
        let output = scratch.get(1).ok_or(EffectSpatialGpuError::EmptyFrame)?;
        let output_view = output.create_view(&wgpu::TextureViewDescriptor::default());
        self.record_composite_pass(
            device,
            encoder,
            Kernel::BlankingFillHorizontal,
            &original,
            &original,
            &first_view,
            &uniforms,
        );
        self.record_composite_pass(
            device,
            encoder,
            Kernel::BlankingFillVertical,
            &original,
            &first_view,
            &output_view,
            &uniforms,
        );
        Ok(output.clone())
    }

    /// Records one composite pass over the original frame and an auxiliary layer.
    #[allow(clippy::too_many_arguments)]
    fn record_composite_pass<T: bytemuck::Pod>(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        pipeline: Kernel,
        original: &wgpu::TextureView,
        auxiliary: &wgpu::TextureView,
        output: &wgpu::TextureView,
        uniforms: &T,
    ) {
        let uniform_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("mondrian.effect-spatial.composite-uniforms"),
            contents: bytemuck::bytes_of(uniforms),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        self.pipelines.draw(
            encoder,
            pipeline,
            output,
            &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(original),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(auxiliary),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniform_buffer.as_entire_binding(),
                },
            ],
        );
    }

    /// Records the picture in picture pass over the original frame.
    ///
    /// The pass reads only the original texture, but it publishes a second
    /// uniform block beside the shared one (design §5), so it carries its own
    /// bind group whose fourth entry is that block; the auxiliary slot stays in
    /// the layout unused so the shape matches the other composite passes.
    #[allow(clippy::too_many_arguments)]
    fn record_picture_in_picture_pass(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        original: &wgpu::TextureView,
        auxiliary: &wgpu::TextureView,
        output: &wgpu::TextureView,
        uniforms: &SpatialPassUniform,
        picture_in_picture: &PictureInPictureUniform,
    ) {
        let uniform_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("mondrian.effect-spatial.picture-in-picture-uniforms"),
            contents: bytemuck::bytes_of(uniforms),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        // The window colour and shadow cells are too many for the five shared
        // lanes (design §5), hence the dedicated block at binding 3.
        let picture_in_picture_buffer =
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("mondrian.effect-spatial.picture-in-picture-grade"),
                contents: bytemuck::bytes_of(picture_in_picture),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        self.pipelines.draw(
            encoder,
            Kernel::PictureInPicture,
            output,
            &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(original),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(auxiliary),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniform_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: picture_in_picture_buffer.as_entire_binding(),
                },
            ],
        );
    }
}

type GamutLimiterUniform = [[f32; 4]; 13];

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct SpatialPassUniform {
    size: [f32; 4],
    params: [f32; 4],
    extra: [f32; 4],
    aces: [f32; 4],
    // The second spare cell, added for effects that need more than twelve
    // scalars (glow's colour pair).
    extra1: [f32; 4],
}

/// The second uniform payload of the picture in picture pass.
///
/// The pass already spends all five cells of [`SpatialPassUniform`] on the
/// window geometry, so the window colours, the border and the shadow travel in
/// their own block at binding 3 (design §5).
///
/// ```text
/// shadow          = [shadow r, g, b, strength]
/// shadow_geometry = [angle, distance px, zoom, blur px]
/// fill            = [fill r, g, b, fill opacity]
/// flags           = [fill flag, fill matches border, shadow flag, border opacity]
/// border          = [border r, g, b, 0]
/// ```
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct PictureInPictureUniform {
    shadow: [f32; 4],
    shadow_geometry: [f32; 4],
    fill: [f32; 4],
    flags: [f32; 4],
    border: [f32; 4],
}

/// The uniform cell that carries a matte pass's "read the frame alpha" flag.
#[derive(Clone, Copy)]
enum MatteReadFlag {
    /// `params.w`, used by the smooth and morphology passes.
    Params,
    /// `extra1.x`, used by the feather pass.
    Extra1,
}

/// The dedicated uniform payload of the fractal noise generator.
///
/// Merged into [`SpatialPassUniform`] this would need eight cells, so the stage
/// carries its own struct and bind group layout instead.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct FractalNoiseUniform {
    size: [f32; 4],
    params: [f32; 4],
    extra0: [f32; 4],
    extra1: [f32; 4],
    extra2: [f32; 4],
    extra3: [f32; 4],
    extra4: [f32; 4],
    extra5: [f32; 4],
}

/// The dedicated uniform payload of the selective colour pass.
///
/// Merged into [`SpatialPassUniform`] this would need ten cells, so the stage
/// carries its own struct and bind group layout instead.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct SelectiveColorUniform {
    /// `x` is the method menu (1 relative, 2 absolute); the rest is reserved.
    control: [u32; 4],
    /// The nine folded CMYK delta rows, in range order.
    deltas: [[f32; 4]; 9],
}
/// The dedicated uniform payload of the stroke pass.
///
/// Forty-eight bytes: one style selector, the straight-alpha ink colour, and the
/// brush geometry. Merged into [`SpatialPassUniform`] this would need three of
/// its five cells, so the stage carries its own struct and bind group layout.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct StrokeUniform {
    /// `x` is the paint style (1 on original, 2 on transparent, 3 reveal); the
    /// rest is reserved.
    control: [u32; 4],
    /// The straight-alpha ink colour; `w` is the opacity.
    color: [f32; 4],
    /// `x` is the brush size and `y` the brush hardness; the rest is reserved.
    geometry: [f32; 4],
}
/// The dedicated uniform payload of the bezier warp pass.
///
/// A hundred and twenty-eight bytes: the frame size, six cells of two control
/// points, and the solver step count in the first lane of a seventh cell. The
/// shared five-cell uniform holds twenty floats, and the twelve control points
/// alone need twenty-four, so the stage carries its own payload.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct BezierWarpUniform {
    /// `xy` is the frame size in pixels; `zw` is reserved.
    size: [f32; 4],
    /// Two control points per cell, in dump order.
    points: [[f32; 4]; 6],
    /// `x` is the solver step count; the rest is reserved.
    control: [f32; 4],
}
const SPATIAL_EFFECT_SHADER: &str = include_str!("spatial_pass_gpu/effect.wgsl");

fn blanking_fill_shader_source() -> String {
    let weights = mondrian_effects::BLANKING_FILL_BLUR_WEIGHTS
        .map(|weight| format!("{weight:?}"))
        .join(", ");
    format!("const BLUR_WEIGHTS = array<f32, 9>({weights});\n{BLANKING_FILL_SHADER}",)
}

const BLANKING_FILL_SHADER: &str = include_str!("spatial_pass_gpu/blanking_fill.wgsl");

fn spatial_composite_shader_source() -> String {
    let taps = mondrian_effects::BILINEAR_TAPS
        .map(|[x, y]| format!("vec2<i32>({x}, {y})"))
        .join(", ");
    format!(
        "const AUX_PIXEL_CENTRE: f32 = {:?};\n\
         const AUX_FINITE_MAX_BITS: u32 = 0x{:08x}u;\n\
         const AUX_BILINEAR_TAPS: array<vec2<i32>, 4> = array<vec2<i32>, 4>({taps});\n\
         {SPATIAL_COMPOSITE_SHADER}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        mondrian_effects::PIXEL_CENTRE,
        f32::MAX.to_bits(),
        include_str!("channel_combiner.wgsl"),
        include_str!("displacement_map.wgsl"),
        include_str!("difference_matte.wgsl"),
        include_str!("blend.wgsl"),
        include_str!("compound_arithmetic.wgsl"),
        include_str!("compound_blur.wgsl"),
        include_str!("texturize.wgsl"),
        include_str!("picture_in_picture.wgsl"),
        include_str!("key_inner_outer.wgsl"),
        include_str!("calculations_channels.wgsl"),
        include_str!("calculations.wgsl"),
        include_str!("set_channels_slots.wgsl"),
        include_str!("set_channels.wgsl"),
        include_str!("anaglyph_stereo.wgsl"),
    )
}

/// Shader for passes that need the original frame and one auxiliary texture.
///
/// The primary spatial shader binds one texture plus the uniforms; this module
/// binds the original, the auxiliary and the uniforms in one group, so the
/// deband merge can compare a blurred copy against the source in a single pass.
/// The blur passes leave the auxiliary texture premultiplied, so `fs_deband`
/// premultiplies the original before the merge and unpremultiplies once at the
/// end.
const SPATIAL_COMPOSITE_SHADER: &str = concat!(
    include_str!("blend_rgb.wgsl"),
    "\n",
    include_str!("spatial_pass_gpu/composite.wgsl")
);

// The fractal noise generator needs twenty-six scalars, more than the shared
// `Uniforms` payload carries, so it gets its own shader module, bind group
// layout, and eight-vec4 uniform block instead of another `extra` cell.
//
// Every helper below is a transcription of
// `crates/mondrian-effects/src/fractal_noise.rs`, the CPU kernel that the parity
// test compares against. `fractal_hash`/`fractal_sample` restate `noise_hash`/
// `noise_sample` from `crates/mondrian-effects/src/noise.rs`.
const SPATIAL_FRACTAL_NOISE_SHADER: &str = concat!(
    include_str!("blend_rgb.wgsl"),
    "\n",
    include_str!("spatial_pass_gpu/fractal_noise.wgsl")
);

/// The selective colour pass.
///
/// The stage needs one hundred and sixty bytes of parameters, more than the
/// shared spatial uniform carries, so it ships its own uniform struct, its own
/// bind group layout, and its own entry point. The arithmetic mirrors
/// `mondrian_effects::selective_color` statement for statement, in the same
/// order, so the CPU and the GPU resolve the same ink shift.
const SPATIAL_SELECTIVE_COLOR_SHADER: &str = include_str!("spatial_pass_gpu/selective_color.wgsl");

/// The stroke pass.
///
/// The band is centred on the source alpha half-coverage contour, so the
/// fragment scans eight rays for the crossing, bisects each bracket six times,
/// and keeps the nearest hit. The arithmetic mirrors `mondrian_effects::stroke`
/// statement for statement, in the same order, so the CPU and the GPU resolve
/// the same band.
const SPATIAL_STROKE_SHADER: &str = include_str!("spatial_pass_gpu/stroke.wgsl");

/// The bezier warp pass.
///
/// Each fragment inverts a Coons patch with a fixed-count Newton iteration and
/// samples the premultiplied source at the solved parameters. The arithmetic
/// mirrors `mondrian_effects::bezier_warp` statement for statement, in the same
/// order (in f32 instead of f64); a fragment whose solve fails or runs away
/// copies its own source pixel, exactly like the kernel.
const SPATIAL_BEZIER_WARP_SHADER: &str = include_str!("spatial_pass_gpu/bezier_warp.wgsl");

#[cfg(test)]
mod tests {
    mod box_blur_tests;
    mod chroma_key;
    mod depth_blur;
    mod directional_blur;
    mod equalize;
    mod eyedropper_fill;
    mod integrated_color;
    mod lens_distortion;
    mod lens_flare;
    mod luma_key;
    mod mirror;
    mod paint_bucket;
    mod pixel_burst;
    mod plasma;
    mod polar_coordinates;
    mod qualifier_keyer_device;
    mod radial_blur;
    mod remap_parity;
    mod shadow_highlight;
    mod sharpen;
    mod simple_wire_removal;
    mod sphere_grid;
    mod spherize;
    mod twirl;
    mod wave_warp;

    use super::*;
    use mondrian_effects::find_edges::{find_edges_frame_f32, FindEdgesGrade};
    use mondrian_effects::{box_blur, BoxBlurDirection};
    use pollster::block_on;

    #[test]
    fn spatial_effect_shader_validates() {
        let module = naga::front::wgsl::parse_str(SPATIAL_EFFECT_SHADER)
            .expect("spatial effect shader parses");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .expect("spatial effect shader validates");
        assert!(
            module.entry_points.iter().any(|entry| entry.name == "fs_median"),
            "the median fragment entry point must survive validation"
        );
        assert!(
            module.entry_points.iter().any(|entry| entry.name == "fs_dust_scratches"),
            "the dust & scratches fragment entry point must survive validation"
        );
    }

    #[test]
    fn spatial_bezier_warp_shader_validates() {
        let module = naga::front::wgsl::parse_str(SPATIAL_BEZIER_WARP_SHADER)
            .expect("spatial bezier warp shader parses");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .expect("spatial bezier warp shader validates");
        assert!(
            module.entry_points.iter().any(|entry| entry.name == "fs_bezier_warp"),
            "the bezier warp fragment entry point must survive validation"
        );
    }

    #[test]
    fn spatial_stroke_shader_validates() {
        let module = naga::front::wgsl::parse_str(SPATIAL_STROKE_SHADER)
            .expect("spatial stroke shader parses");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .expect("spatial stroke shader validates");
        assert!(
            module.entry_points.iter().any(|entry| entry.name == "fs_stroke"),
            "the stroke fragment entry point must survive validation"
        );
    }

    fn upload(
        context: &crate::GpuContext,
        pixels: &[[f32; 4]],
        width: u32,
        height: u32,
    ) -> wgpu::Texture {
        let bytes: Vec<u8> = pixels
            .iter()
            .flat_map(|pixel| pixel.iter().flat_map(|value| value.to_le_bytes()))
            .collect();
        let texture = context.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mondrian.effect-spatial.source"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        context.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 16),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        texture
    }

    fn scratch(
        context: &crate::GpuContext,
        width: u32,
        height: u32,
        count: usize,
    ) -> Vec<wgpu::Texture> {
        (0..count)
            .map(|_| {
                context.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("mondrian.effect-spatial.scratch"),
                    size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba32Float,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::STORAGE_BINDING
                        | wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                })
            })
            .collect()
    }

    fn readback(
        context: &crate::GpuContext,
        texture: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Vec<[f32; 4]> {
        let unpadded = width * 16;
        let padded = unpadded.div_ceil(256) * 256;
        let buffer = context.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mondrian.effect-spatial.readback"),
            size: u64::from(padded) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.readback-encoder"),
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        context.queue.submit(Some(encoder.finish()));
        let slice = buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        let _ = context
            .device
            .poll(wgpu::PollType::Wait { submission_index: None, timeout: None });
        let data = slice.get_mapped_range().expect("mapped readback range");
        let mut pixels = Vec::with_capacity((width * height) as usize);
        for row in 0..height as usize {
            let start = row * padded as usize;
            for column in 0..width as usize {
                let base = start + column * 16;
                let mut pixel = [0.0_f32; 4];
                for (component, value) in pixel.iter_mut().enumerate() {
                    let offset = base + component * 4;
                    *value = f32::from_le_bytes([
                        data[offset],
                        data[offset + 1],
                        data[offset + 2],
                        data[offset + 3],
                    ]);
                }
                pixels.push(pixel);
            }
        }
        drop(data);
        buffer.unmap();
        pixels
    }

    /// Compares one median result against the CPU kernel.
    ///
    /// The selected bin is the kernel contract and must be identical. The decoded
    /// value may sit one ulp away from the CPU quotient because the D3D12 shader
    /// compiler lowers `/ 255.0` into a multiply by a rounded reciprocal, which is
    /// not correctly rounded; the visible difference stays below 1.0e-6 (one
    /// 8-bit step is 1/255).
    fn assert_median_parity(cpu: &[[f32; 4]], gpu: &[[f32; 4]], label: &str) {
        assert_eq!(cpu.len(), gpu.len(), "{label} frame length");
        for (pixel_index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
            for channel in 0..4 {
                let cpu_value = cpu_pixel[channel];
                let gpu_value = gpu_pixel[channel];
                let cpu_bin = (cpu_value * 255.0).round() as i32;
                let gpu_bin = (gpu_value * 255.0).round() as i32;
                assert_eq!(
                    cpu_bin, gpu_bin,
                    "{label} pixel {pixel_index} channel {channel} rank: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                );
                assert!(
                    (cpu_value - gpu_value).abs() <= 1.0e-6,
                    "{label} pixel {pixel_index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                );
            }
        }
    }

    fn run_box_blur_on_gpu(
        context: &crate::GpuContext,
        pixels: &[[f32; 4]],
        width: u32,
        height: u32,
        radius: f32,
        iterations: u32,
        direction: BoxBlurDirection,
        repeat_edge_pixels: bool,
    ) -> Vec<[f32; 4]> {
        let executor = EffectSpatialGpu::new(&context.device);
        let pass =
            EffectGpuSpatialPass::BoxBlur { radius, iterations, direction, repeat_edge_pixels };
        let count =
            EffectSpatialGpu::texture_pass_count(&pass).expect("box blur pass count") as usize;
        let source = upload(context, pixels, width, height);
        let scratch = scratch(context, width, height, count);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.encoder"),
        });
        let output = executor
            .record(
                &context.device,
                &mut encoder,
                &pass,
                &source,
                &scratch,
                width,
                height,
            )
            .expect("recorded box blur");
        context.queue.submit(Some(encoder.finish()));
        readback(context, &output, width, height)
    }

    #[test]
    fn gpu_compute_workgroup_execution_probe() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping workgroup probe: no GPU adapter available");
            return;
        };
        println!(
            "adapter max_compute_workgroup_size_x={} max_invocations_per_workgroup={}",
            context.device.limits().max_compute_workgroup_size_x,
            context.device.limits().max_compute_invocations_per_workgroup
        );
        let shader = context.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("mondrian.probe.shader"),
            source: wgpu::ShaderSource::Wgsl(
                r#"
@group(0) @binding(0) var<storage, read_write> output: atomic<u32>;

@compute @workgroup_size(64)
fn cs_main(@builtin(local_invocation_id) lid: vec3<u32>) {
    atomicOr(&output, 1u << (lid.x % 32u));
}
"#
                .into(),
            ),
        });
        let pipeline = context.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("mondrian.probe.pipeline"),
            layout: None,
            module: &shader,
            entry_point: Some("cs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let buffer = context.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mondrian.probe.buffer"),
            size: 4,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        context.queue.write_buffer(&buffer, 0, bytemuck::bytes_of(&0_u32));
        let readback = context.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mondrian.probe.readback"),
            size: 4,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.probe.encoder"),
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("mondrian.probe.pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(
                0,
                &context.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("mondrian.probe.bind-group"),
                    layout: &pipeline.get_bind_group_layout(0),
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: buffer.as_entire_binding(),
                    }],
                }),
                &[],
            );
            pass.dispatch_workgroups(1, 1, 1);
        }
        encoder.copy_buffer_to_buffer(&buffer, 0, &readback, 0, 4);
        context.queue.submit(Some(encoder.finish()));
        readback.slice(..).map_async(wgpu::MapMode::Read, |result| {
            result.expect("probe readback");
        });
        context
            .device
            .poll(wgpu::PollType::Wait { submission_index: None, timeout: None })
            .expect("poll");
        let value = {
            let range = readback.slice(..).get_mapped_range().expect("mapped probe range");
            u32::from_le_bytes([range[0], range[1], range[2], range[3]])
        };
        assert!(
            value.count_ones() > 1,
            "compute workgroup executed {value:?} (single-lane masks mean the toolchain collapsed the workgroup)"
        );
    }

    fn compare_relief_kernel(
        reference: impl Fn([f32; 4], &mut [[f32; 4]], usize, usize) -> EffectGpuSpatialPass,
    ) {
        let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
            .expect("GPU required for relief");
        let adapter = context.adapter.get_info();
        assert!(
            matches!(
                adapter.device_type,
                wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
            ),
            "Relief requires a physical GPU: {adapter:?}"
        );
        let executor = EffectSpatialGpu::new(&context.device);
        for (width, height, parameters) in [
            (6u32, 4u32, [45., 4., 200., 0.25]),
            (1, 1, [0., 0., 100., 0.]),
            (1, 13, [90., 1., 100., 0.]),
            (13, 1, [180., 2., 100., 0.5]),
            (15, 7, [-73., 5.25, 360., 0.375]),
            (15, 7, [31., 1000., 32767., 0.123]),
            (15, 7, [71., 1000., 32767., 0.]),
            (15, 7, [45., 0., 32767., 0.25]),
            (15, 7, [30., 5., 0., 0.]),
            (15, 7, [28., 1000., 32767., 1. - 5e-7]),
            (4097, 3, [55., 3., 225., 0.1]),
        ] {
            let mut pixels = vec![[0.0_f32; 4]; (width * height) as usize];
            for (i, pixel) in pixels.iter_mut().enumerate() {
                let x = i % width as usize;
                let y = i / width as usize;
                if width == 6 {
                    let value = 0.05 * (x + y) as f32;
                    *pixel = if i == 5 {
                        [0.; 4]
                    } else {
                        [value, value * 0.5, 0.75 - value * 0.1, 1.]
                    };
                } else {
                    let value = (i % 13) as f32 * 0.17;
                    let alpha = [1e-12, 1. / 65535., 0.25, 0., 1.][i % 5];
                    *pixel = [value - 1., 1.75 - value, value * 0.53, alpha];
                }
            }
            let mut cpu = pixels.clone();
            let pass = reference(parameters, &mut cpu, width as usize, height as usize);
            assert_eq!(EffectSpatialGpu::texture_pass_count(&pass).unwrap(), 0);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.relief-encoder"),
                });
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &pass,
                    &source,
                    &destination,
                    width,
                    height,
                )
                .expect("recorded relief");
            assert_eq!(output, destination[0]);
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            assert_eq!(gpu.len(), cpu.len());
            let mut peak = 0f32;
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    peak = peak.max(difference);
                    assert!(
                        difference <= 1.0e-4,
                        "{parameters:?} pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
            eprintln!(
                "{} raw {parameters:?} {width}x{height}: {peak:e}",
                pass.name()
            );
        }
    }

    #[test]
    fn gpu_emboss_matches_the_cpu_kernel() {
        compare_relief_kernel(|[direction, height, contrast, blend], cpu, w, h| {
            let grade = mondrian_effects::EmbossGrade::for_space(
                direction,
                height,
                contrast,
                blend,
                mondrian_core::WorkingColorSpace::LinearRec709,
            )
            .unwrap();
            assert!(mondrian_effects::emboss::emboss_frame_f32(cpu, w, h, grade));
            EffectGpuSpatialPass::Emboss { grade }
        });
    }

    #[test]
    fn gpu_color_emboss_matches_the_cpu_kernel() {
        compare_relief_kernel(|[direction, height, contrast, blend], cpu, w, h| {
            let grade = mondrian_effects::ColorEmbossGrade::new(direction, height, contrast, blend)
                .unwrap();
            assert!(mondrian_effects::color_emboss::color_emboss_frame_f32(
                cpu, w, h, grade
            ));
            EffectGpuSpatialPass::ColorEmboss { grade }
        });
    }

    #[test]
    fn gpu_bevel_preserves_raw_alpha_and_bypasses_hidden_color_at_identity() {
        let context = block_on(crate::GpuContext::new()).expect("GPU required for bevel");
        let executor = EffectSpatialGpu::new(&context.device);
        let pixels = [
            [4., -1., 0.5, 0.],
            [1., 2., 3., -0.5],
            [1., -1., 0.2, 1. / 65535.],
            [0.2, 1.5, -2., 1.25],
            [-0.25, 1., 2., 1.],
            [2., 1., 1., 0.25],
        ];
        let source = upload(&context, &pixels, 3, 2);
        let destination = scratch(&context, 3, 2, 1);
        for (thickness, intensity) in [(0., 1.), (200., 1.0e-6), (2., 0.4)] {
            let grade =
                mondrian_effects::BevelGrade::new(thickness, -60., [1.; 3], intensity).unwrap();
            let mut expected = pixels;
            assert!(mondrian_effects::bevel_frame_f32(
                &mut expected,
                3,
                2,
                &grade
            ));
            let mut encoder = context.device.create_command_encoder(&Default::default());
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &EffectGpuSpatialPass::Bevel { grade },
                    &source,
                    &destination,
                    3,
                    2,
                )
                .unwrap();
            context.queue.submit(Some(encoder.finish()));
            let actual = readback(&context, &output, 3, 2);
            assert_eq!(actual.len(), expected.len());
            if grade.is_identity() {
                assert_eq!(actual, pixels);
            }
            for (pixel, reference) in actual.iter().zip(expected) {
                assert_eq!(pixel[3], reference[3]);
                for c in 0..3 {
                    assert!(
                        (pixel[c] - reference[c]).abs() <= 1.0e-4,
                        "{pixel:?} vs {reference:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn gpu_find_edges_matches_the_cpu_kernel() {
        let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
            .expect("GPU required for Find Edges");
        let adapter = context.adapter.get_info();
        assert!(
            matches!(
                adapter.device_type,
                wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
            ),
            "Find Edges requires a physical GPU: {adapter:?}"
        );
        let executor = EffectSpatialGpu::new(&context.device);
        for (width, height, blend, invert) in [
            (6u32, 5u32, 0.25, true),
            (1, 1, 0., false),
            (1, 9, 0.4, true),
            (9, 2, 0., false),
            (13, 7, 0., true),
            (13, 7, 0.125, false),
            (13, 7, 1., false),
        ] {
            let mut pixels = vec![[0.1_f32, 0.2, 0.3, 1.0]; (width * height) as usize];
            for (i, pixel) in pixels.iter_mut().enumerate() {
                if i % width as usize >= 3 {
                    *pixel = [1.5, 0.5, 0.25, 1.0];
                }
                if width != 6 {
                    pixel[3] = [1e-12, 0.25, 1. / 65535., 0., 1.][i % 5];
                    if i % 7 == 3 {
                        *pixel = [20., -4., 1.5, 0.];
                    }
                }
            }
            if width == 6 {
                pixels[2 * width as usize + 1] = [0.; 4];
            }
            let grade = FindEdgesGrade::new(blend, invert).expect("grade");
            let mut cpu = pixels.clone();
            assert!(find_edges_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade
            ));
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.find-edges-encoder"),
                });
            let pass = EffectGpuSpatialPass::FindEdges { grade };
            assert_eq!(EffectSpatialGpu::texture_pass_count(&pass).unwrap(), 0);
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &pass,
                    &source,
                    &destination,
                    width,
                    height,
                )
                .expect("recorded find edges");
            assert_eq!(output, destination[0]);
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            assert_eq!(gpu.len(), cpu.len());
            let mut peak = 0.0_f32;
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    peak = peak.max(difference);
                    assert!(
                        difference <= 1.0e-4,
                        "pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
            eprintln!("find_edges raw {grade:?} {width}x{height}: {peak:e}");
        }
    }

    #[test]
    fn box_blur_matches_the_cpu_kernel_for_a_single_pass() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU box blur parity test: no GPU adapter available");
            return;
        };
        let width = 4_u32;
        let height = 1_u32;
        let source = vec![
            [0.0_f32, 0.0, 0.0, 1.0],
            [0.0, 2.0, 0.0, 1.0],
            [0.0, 0.0, 0.0, 1.0],
            [0.0, 4.0, 0.0, 1.0],
        ];
        let mut expected = source.clone();
        assert!(box_blur::box_blur_frame_f32(
            &mut expected,
            width as usize,
            height as usize,
            1.0,
            1,
            BoxBlurDirection::Horizontal,
            true,
        ));
        let actual = run_box_blur_on_gpu(
            &context,
            &source,
            width,
            height,
            1.0,
            1,
            BoxBlurDirection::Horizontal,
            true,
        );
        for (index, (expected, actual)) in expected.iter().zip(actual.iter()).enumerate() {
            for component in 0..4 {
                assert!(
                    (expected[component] - actual[component]).abs() <= 1.0e-4,
                    "pixel {index} component {component}: CPU {} vs GPU {}",
                    expected[component],
                    actual[component]
                );
            }
        }
    }

    #[test]
    fn box_blur_keeps_transparent_neighbours_from_tinting_visible_pixels() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU box blur transparency test: no GPU adapter available");
            return;
        };
        let width = 3_u32;
        let height = 1_u32;
        let source = vec![
            [1.0_f32, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 1.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        let mut expected = source.clone();
        assert!(box_blur::box_blur_frame_f32(
            &mut expected,
            width as usize,
            height as usize,
            1.0,
            1,
            BoxBlurDirection::Horizontal,
            false,
        ));
        let actual = run_box_blur_on_gpu(
            &context,
            &source,
            width,
            height,
            1.0,
            1,
            BoxBlurDirection::Horizontal,
            false,
        );
        for (index, (expected, actual)) in expected.iter().zip(actual.iter()).enumerate() {
            for component in 0..4 {
                assert!(
                    (expected[component] - actual[component]).abs() <= 1.0e-4,
                    "pixel {index} component {component}: CPU {} vs GPU {}",
                    expected[component],
                    actual[component]
                );
            }
        }
    }

    #[test]
    fn a_lowered_spatial_chain_executes_every_stage_in_graph_order() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU spatial chain test: no GPU adapter available");
            return;
        };
        let width = 15_u32;
        let height = 13_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.03 * (2 * x + 3 * y) as f32;
                pixels[y * width as usize + x] = [value, 0.4 - value * 0.5, value * 1.4, 1.0];
            }
        }
        pixels[24] = [0.0, 0.0, 0.0, 0.0];
        pixels[97] = [2.0, -0.6, 1.5, 0.5];

        let twirl =
            mondrian_effects::TwirlGrade::new(180.0, 60.0, [7.5, 6.0]).expect("valid twirl grade");
        let spherize =
            mondrian_effects::SpherizeGrade::new(4.0, [6.0, 5.5]).expect("valid spherize grade");
        let magnify = mondrian_effects::MagnifyGrade::new(
            [7.0, 6.0],
            8.0,
            1.5,
            2.0,
            0.8,
            mondrian_effects::MagnifyShape::Circle,
            mondrian_effects::MagnifyScaling::Bilinear,
            mondrian_core::BlendMode::Normal,
        )
        .expect("valid magnify grade");
        let dent = mondrian_effects::DentGrade::new(
            0.6,
            0.5,
            [6.5, 6.0],
            mondrian_effects::DentKind::Dent,
            mondrian_effects::DentEdge::Smooth,
        )
        .expect("valid dent grade");
        let flip =
            mondrian_effects::FlipGrade::new(mondrian_effects::FlipAxis::Both, [7.5, 6.25], 70.0)
                .expect("valid flip grade");
        let ripple = mondrian_effects::RippleGrade::new(
            70.0,
            [7.0, 6.0],
            mondrian_effects::RippleType::Asymmetric,
            5.5,
            2.0,
            0.15,
        )
        .expect("valid ripple grade");
        let wave_warp = mondrian_effects::WaveWarpGrade::new(
            mondrian_effects::WaveType::Triangle,
            4.5,
            26.0,
            30.0,
            0.2,
            mondrian_effects::WavePin::AllEdges,
            mondrian_effects::WaveQuality::Normal,
        )
        .expect("valid wave warp grade");
        let transform = mondrian_effects::TransformGrade::new(
            [0.0, 0.0],
            [0.75, -0.5],
            105.0,
            100.0,
            100.0,
            6.0,
            20.0,
            15.0,
            100.0,
            false,
            180.0,
            mondrian_effects::TransformSampling::Normal,
        )
        .expect("valid transform grade");
        let corner_pin = mondrian_effects::CornerPinGrade::new(
            [0.08, 0.05],
            [0.95, -0.02],
            [0.02, 0.92],
            [0.9, 1.03],
        )
        .expect("valid corner pin grade");
        let turbulent_displace = mondrian_effects::TurbulentDisplaceGrade::new(
            mondrian_effects::DisplacementType::Bulge,
            3.5,
            24.0,
            [4.0, 3.5],
            2,
            0.25,
            true,
            3,
            7,
            mondrian_effects::DisplacePin::HorizontalEdges,
            0.5,
            mondrian_effects::DisplaceAntialias::Low,
        )
        .expect("valid turbulent displace grade");
        let deband =
            mondrian_effects::DebandGrade::new(0.05, 2.0, 0.1).expect("valid deband grade");
        let glow = mondrian_effects::GlowGrade::new(
            mondrian_effects::GlowParameters {
                based_on: mondrian_effects::GlowBasedOn::Color,
                threshold: 120.0,
                radius: 4.0,
                strength: 80.0,
                composite_original: mondrian_effects::GlowComposite::OnTop,
                operation: mondrian_effects::GlowOperation::Screen,
                colors: mondrian_effects::GlowColors::Original,
                color_loops: 1.0,
                color_phase: 0.0,
                midpoint: 0.5,
                color_a: [1.0, 1.0, 1.0],
                color_b: [0.0, 0.0, 0.0],
                dimensions: mondrian_effects::GlowDimensions::Both,
            },
            [0.2126, 0.7152, 0.0722],
        )
        .expect("valid glow grade");
        let fractal_noise =
            mondrian_effects::FractalNoiseGrade::new(mondrian_effects::FractalNoiseParameters {
                fractal_type: mondrian_effects::FractalType::Rock,
                noise_type: mondrian_effects::FractalNoiseType::Linear,
                invert: false,
                contrast: 130.0,
                brightness: 5.0,
                overflow: mondrian_effects::FractalOverflow::SoftClamp,
                rotation: 15.0,
                uniform_scale: true,
                scale: 220.0,
                scale_width: 100.0,
                scale_height: 100.0,
                offset_turbulence: [6.0, -4.0],
                perspective_offset: true,
                complexity: 5,
                sub_influence: 45.0,
                sub_scale: 40.0,
                sub_rotation: 10.0,
                sub_offset: [1.5, -0.5],
                centre_auxiliary: 0.4,
                evolution: 360.0,
                cycle_evolution: false,
                cycle: 1,
                random_seed: 9,
                opacity: 85.0,
                blend_mode: mondrian_core::BlendMode::Overlay,
            })
            .expect("valid fractal noise grade");
        let screen_keyer = mondrian_effects::ScreenKeyerGrade::new(
            [0.0, 1.0, 0.0],
            1.0,
            0.5,
            1.0,
            [0.5, 0.5, 0.5],
            0.0,
            100.0,
            2.0,
            1.0,
            0.0,
            mondrian_effects::ScreenKeyerDisplay::Final,
        )
        .expect("valid screen_keyer grade");
        // Grow, smooth, and composite: five passes, which keeps the stage inside
        // the six scratch textures the chain leaves free beside its source.
        let matte_refine =
            mondrian_effects::MatteRefineGrade::new(mondrian_effects::MatteRefineParameters {
                edge_detail: 1.0,
                other_edge_radius: 10.0,
                view_edge_region: 0.0,
                smooth: 6.0,
                feather: 0.0,
                contrast: 0.0,
                shift_edge: 4.0,
                better_quality: false,
                clean_edge_color: false,
                clean_amount: 100.0,
                extend_smooth: true,
                expand_radius: 0.0,
                view_map: 0.0,
                tremor_reduction: 1.0,
                tremor_amount: 50.0,
                more_motion_blur: 0.0,
                per_frame_samples: 8.0,
                shutter_angle_degrees: 180.0,
            })
            .expect("valid matte refine grade");
        // Erode the chain alpha by 2.5 px: two morphology passes plus the
        // composite, which fits the two scratch textures the stage is sized for.
        let choker = mondrian_effects::ChokerGrade::new(2.5).expect("valid choker grade");
        // Protect the alpha channel, then run a four-pass minimum-then-maximum
        // chain: the two minimum passes leave the matte alone and the two
        // maximum passes dilate the holes, so the stage also checks that the
        // chain table and the scratch geometry agree.
        let minimax = mondrian_effects::MinimaxGrade::new(
            2.0,
            mondrian_effects::MinimaxOperation::MinimumThenMaximum,
            mondrian_effects::MinimaxChannel::Alpha,
            mondrian_effects::MinimaxDirection::Both,
            1.0,
        )
        .expect("valid minimax grade");
        // Blur every channel by a different amount with transparent edges: the
        // stage runs a horizontal and a vertical pass, so the two-pass scratch
        // ping-pong and the per-channel radii are both exercised in the chain.
        let channel_blur = mondrian_effects::ChannelBlurGrade::new(
            1.0,
            2.0,
            0.0,
            3.0,
            0.0,
            mondrian_effects::ChannelBlurDirection::Both,
        )
        .expect("valid channel blur grade");
        // Bend the frame along an arc before the dent pulls it towards its
        // centre, so the chain also covers the warp remap and the scratch reuse
        // between two adjacent full-frame spatial passes.
        let warp = mondrian_effects::WarpGrade::new(
            60.0,
            30.0,
            -25.0,
            mondrian_effects::WarpStyle::Arc,
            mondrian_effects::WarpAxis::Horizontal,
        )
        .expect("valid warp grade");
        let grid_warp =
            mondrian_effects::GridWarpGrade::new(6, 5, 8).expect("valid grid warp grade");
        let wire_removal = mondrian_effects::WireRemovalGrade::new(
            [7.5, 6.5],
            [7.5, 2.5],
            mondrian_effects::RemovalStyle::Both,
            2.0,
            0.5,
            0.25,
            0,
        )
        .expect("valid wire removal grade");
        let roughen_edges = mondrian_effects::RoughenEdgesGrade::new(
            2,
            [0.6, 0.2, 0.0],
            3.0,
            1.5,
            0.5,
            100.0,
            0.0,
            [0.0, 0.0],
            2,
            90.0,
            false,
            1,
            0,
        )
        .expect("valid roughen edges grade");
        // Take the exact window median with the alpha toggle off: the pass runs
        // first so every later stage consumes its quantised output, and radius 2
        // stays inside the GPU cap.
        let median = mondrian_effects::MedianGrade::new(2.0, 0.0).expect("valid median grade");
        // Route a reds tint through the stage's own 160-byte uniform and private
        // shader module, so the chain also proves the dedicated bind group layout
        // records beside the shared one.
        let selective_color = mondrian_effects::SelectiveColorGrade::new(
            1,
            1,
            [0.0, 0.0, 0.0, 25.0],
            [[40.0, 0.0, 0.0, 0.0]; 9],
        )
        .expect("valid selective colour grade");
        // Follow it with a stroke band so the chain also proves the second
        // dedicated uniform payload records beside the selective colour one.
        let stroke = mondrian_effects::StrokeGrade::new(
            mondrian_effects::StrokePaintStyle::OnOriginal,
            [1.0, 0.5, 0.25],
            3.0,
            0.5,
            0.8,
        )
        .expect("valid stroke grade");
        let dust_scratches = mondrian_effects::DustScratchesGrade::new(1.0, 0.1, 0.0)
            .expect("valid dust & scratches grade");
        // Bend the top edge of the patch towards the frame centre: the stage runs
        // the Newton solve of the Coons patch, so the chain also proves the
        // dedicated eight-cell uniform records through the shared pass recorder.
        let third = 256.0_f32 / 3.0;
        let mut bezier_points = [[0.0_f32, 0.0_f32]; 12];
        bezier_points[0] = [0.0, 0.0];
        bezier_points[1] = [third, 24.0];
        bezier_points[2] = [2.0 * third, 24.0];
        bezier_points[3] = [256.0, 0.0];
        bezier_points[4] = [256.0, third];
        bezier_points[5] = [256.0, 2.0 * third];
        bezier_points[6] = [256.0, 256.0];
        bezier_points[7] = [2.0 * third, 256.0];
        bezier_points[8] = [third, 256.0];
        bezier_points[9] = [0.0, 256.0];
        bezier_points[10] = [0.0, 2.0 * third];
        bezier_points[11] = [0.0, third];
        let bezier_warp =
            mondrian_effects::BezierWarpGrade::from_reference_points(bezier_points, 4)
                .expect("valid bezier warp grade");
        // Rotate the panorama sphere: the stage is the one spatial pass whose
        // uniform carries the eye sub-frame size, so the chain also proves the
        // integer-divided eye rectangle records through the shared pass recorder.
        let vr_rotate_sphere = mondrian_effects::VrRotateSphereGrade::new(
            360.0,
            180.0,
            12.0,
            -20.0,
            5.0,
            mondrian_effects::VrFrameLayout::Monoscopic,
            false,
        )
        .expect("valid vr rotate sphere grade");
        // Project the panorama onto a perspective plane: the stage always
        // records a lens, so the chain also covers the pass that has no
        // identity to skip.
        let vr_sphere_to_plane =
            mondrian_effects::VrSphereToPlaneGrade::new(120.0, 8.0, -12.0, 4.0, false)
                .expect("valid vr sphere to plane grade");
        // Project a perspective card onto the panorama sphere: the pass has no
        // identity, and it is the one projection that feathers on the
        // destination patch, so the chain also covers the band composite.
        let vr_project_2d = mondrian_effects::VrProject2DGrade::new(
            240.0,
            120.0,
            50.0,
            4.0,
            20.0,
            6.0,
            -8.0,
            2.0,
            5.0,
            -10.0,
            3.0,
            mondrian_effects::VrFrameLayout::Monoscopic,
        )
        .expect("valid vr project 2d grade");
        let passes = [
            mondrian_effects::EffectGpuSpatialPass::Median { grade: median },
            mondrian_effects::EffectGpuSpatialPass::SelectiveColor { grade: selective_color },
            mondrian_effects::EffectGpuSpatialPass::Stroke { grade: stroke },
            mondrian_effects::EffectGpuSpatialPass::BoxBlur {
                radius: 1.5,
                iterations: 1,
                direction: BoxBlurDirection::HorizontalAndVertical,
                repeat_edge_pixels: true,
            },
            mondrian_effects::EffectGpuSpatialPass::Twirl { grade: twirl },
            mondrian_effects::EffectGpuSpatialPass::Spherize { grade: spherize },
            mondrian_effects::EffectGpuSpatialPass::Magnify { grade: magnify },
            mondrian_effects::EffectGpuSpatialPass::Warp { grade: warp },
            mondrian_effects::EffectGpuSpatialPass::GridWarp { grade: grid_warp },
            mondrian_effects::EffectGpuSpatialPass::WireRemoval { grade: wire_removal },
            mondrian_effects::EffectGpuSpatialPass::RoughenEdges { grade: roughen_edges },
            mondrian_effects::EffectGpuSpatialPass::Dent { grade: dent },
            mondrian_effects::EffectGpuSpatialPass::Flip { grade: flip },
            mondrian_effects::EffectGpuSpatialPass::Ripple { grade: ripple },
            mondrian_effects::EffectGpuSpatialPass::WaveWarp { grade: wave_warp },
            mondrian_effects::EffectGpuSpatialPass::Transform { grade: transform },
            mondrian_effects::EffectGpuSpatialPass::CornerPin { grade: corner_pin },
            mondrian_effects::EffectGpuSpatialPass::TurbulentDisplace { grade: turbulent_displace },
            mondrian_effects::EffectGpuSpatialPass::Deband { grade: deband },
            mondrian_effects::EffectGpuSpatialPass::Glow { grade: glow },
            mondrian_effects::EffectGpuSpatialPass::FractalNoise { grade: fractal_noise },
            mondrian_effects::EffectGpuSpatialPass::ScreenKeyer { grade: screen_keyer },
            mondrian_effects::EffectGpuSpatialPass::MatteRefine { grade: matte_refine },
            mondrian_effects::EffectGpuSpatialPass::Choker { grade: choker },
            mondrian_effects::EffectGpuSpatialPass::Minimax { grade: minimax },
            mondrian_effects::EffectGpuSpatialPass::ChannelBlur { grade: channel_blur },
            mondrian_effects::EffectGpuSpatialPass::DustScratches { grade: dust_scratches },
            mondrian_effects::EffectGpuSpatialPass::BezierWarp { grade: bezier_warp },
            mondrian_effects::EffectGpuSpatialPass::VrRotateSphere { grade: vr_rotate_sphere },
            mondrian_effects::EffectGpuSpatialPass::VrSphereToPlane { grade: vr_sphere_to_plane },
            mondrian_effects::EffectGpuSpatialPass::VrProject2D { grade: vr_project_2d },
        ];
        // One stage per spatial pass the renderer can lower, so a new pass has to
        // extend this chain as well as the dispatch arms.
        assert_eq!(passes.len(), 31, "the spatial chain must cover every pass");

        let mut cpu = pixels.clone();
        assert!(mondrian_effects::median_frame_f32(
            &mut cpu, width, height, &median
        ));
        assert!(mondrian_effects::selective_color_frame_f32(
            &mut cpu,
            &selective_color,
        ));
        assert!(mondrian_effects::stroke_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            &stroke,
        ));
        assert!(mondrian_effects::box_blur_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            1.5,
            1,
            BoxBlurDirection::HorizontalAndVertical,
            true,
        ));
        assert!(mondrian_effects::twirl_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            twirl,
        ));
        assert!(mondrian_effects::spherize_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            spherize,
        ));
        assert!(mondrian_effects::magnify_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            magnify,
        ));
        assert!(mondrian_effects::warp_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            warp,
        ));
        assert!(mondrian_effects::grid_warp_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            grid_warp,
        ));
        assert!(mondrian_effects::wire_removal_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            wire_removal,
        ));
        assert!(mondrian_effects::roughen_edges_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            &roughen_edges,
        ));
        assert!(mondrian_effects::dent_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            dent,
        ));
        assert!(mondrian_effects::flip_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            &flip,
        ));
        assert!(mondrian_effects::ripple_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            ripple,
        ));
        assert!(mondrian_effects::wave_warp_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            wave_warp,
        ));
        assert!(mondrian_effects::transform_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            &transform,
        ));
        assert!(mondrian_effects::corner_pin_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            &corner_pin,
        ));
        assert!(mondrian_effects::turbulent_displace_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            &turbulent_displace,
        ));
        assert!(mondrian_effects::deband_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            &deband,
        ));
        assert!(mondrian_effects::glow_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            &glow,
        ));
        assert!(mondrian_effects::fractal_noise_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            &fractal_noise,
        ));
        assert!(mondrian_effects::screen_keyer_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            &screen_keyer,
        ));
        assert!(mondrian_effects::matte_refine_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            &matte_refine,
        ));
        assert!(mondrian_effects::choker_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            &choker,
        ));
        assert!(mondrian_effects::minimax_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            &minimax,
        ));
        assert!(mondrian_effects::channel_blur_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            &channel_blur,
        ));
        assert!(mondrian_effects::dust_scratches_frame_f32(
            &mut cpu,
            width,
            height,
            &dust_scratches,
        ));
        assert!(mondrian_effects::bezier_warp_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            bezier_warp,
        ));
        assert!(mondrian_effects::vr_rotate_sphere_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            vr_rotate_sphere,
        ));
        assert!(mondrian_effects::vr_sphere_to_plane_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            vr_sphere_to_plane,
        ));
        assert!(mondrian_effects::vr_project_2d_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            vr_project_2d,
        ));

        let executor = EffectSpatialGpu::new(&context.device);
        let original = upload(&context, &pixels, width, height);
        // Seven rotating scratch textures keep every stage's destination out of
        // its own source, which wgpu rejects as conflicting texture usage, and
        // give the three-pass deband chain, the six-pass glow chain, the
        // four-pass minimax chain, and the two-pass channel blur chain their
        // intermediates.
        let pool: Vec<wgpu::Texture> =
            (0..7).map(|_| scratch(&context, width, height, 1).remove(0)).collect();
        let mut current: Option<usize> = None;
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.chain-encoder"),
        });
        for pass in &passes {
            let needed =
                EffectSpatialGpu::texture_pass_count(pass).expect("supported pass") as usize;
            let available: Vec<usize> = (0..pool.len())
                .filter(|index| Some(*index) != current)
                .take(needed.max(1))
                .collect();
            assert_eq!(
                available.len(),
                needed.max(1),
                "spatial chain needs more scratch"
            );
            let write_pool: Vec<wgpu::Texture> =
                available.iter().map(|index| pool[*index].clone()).collect();
            let source = current.map_or_else(|| original.clone(), |index| pool[index].clone());
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    pass,
                    &source,
                    &write_pool,
                    width,
                    height,
                )
                .expect("recorded spatial stage");
            // A multi-pass stage may hand back any texture it wrote, so locate
            // the destination instead of assuming the last candidate.
            let written = available
                .iter()
                .copied()
                .find(|index| pool[*index] == output)
                .expect("the stage must write one of its pool textures");
            current = Some(written);
        }
        context.queue.submit(Some(encoder.finish()));
        let gpu = readback(
            &context,
            &pool[current.expect("a written stage")],
            width,
            height,
        );
        for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
            for channel in 0..4 {
                let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                assert!(
                    difference <= 1.0e-4,
                    "pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                );
            }
        }
    }
    #[test]
    fn gpu_color_offset_matches_the_cpu_kernel() {
        let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
            .expect("GPU required for colour offset");
        let executor = EffectSpatialGpu::new(&context.device);
        let width = 11_u32;
        let height = 5_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.09 * (x as f32) + 0.03 * (y as f32);
                pixels[y * width as usize + x] = [value, 1.0 - value, 0.2 + value * 0.5, 1.0];
            }
        }
        pixels[16] = [0.0, 0.0, 0.0, 0.0];
        pixels[39] = [2.5, -0.75, 1.25, 0.5];
        pixels[43] = [4., -3., 11., 0.];
        pixels[44] = [1.7, -0.5, 0.3, 1e-12];
        let grades = [
            mondrian_effects::ColorOffsetGrade::new(
                [2.0, 0.0, -1.0],
                mondrian_effects::ColorOffsetOverflow::Clamp,
            )
            .expect("clamp grade"),
            mondrian_effects::ColorOffsetGrade::new(
                [0.5, -1.25, 3.0],
                mondrian_effects::ColorOffsetOverflow::Wrap,
            )
            .expect("wrap grade"),
            mondrian_effects::ColorOffsetGrade::new(
                [-2.0, 1.0, 0.5],
                mondrian_effects::ColorOffsetOverflow::Mirror,
            )
            .expect("mirror grade"),
            mondrian_effects::ColorOffsetGrade::new(
                [1_000_000. - 0.0625, -1_000_000. + 0.125, 1e-8],
                mondrian_effects::ColorOffsetOverflow::Mirror,
            )
            .expect("large mirror phases"),
            mondrian_effects::ColorOffsetGrade::new(
                [1_000_000. - 0.0625, -1_000_000. + 0.125, -1e-8],
                mondrian_effects::ColorOffsetOverflow::Wrap,
            )
            .expect("large wrap phases"),
            mondrian_effects::ColorOffsetGrade::new(
                [11.25, -11.25, 1e-8],
                mondrian_effects::ColorOffsetOverflow::Clamp,
            )
            .expect("clamped fractional phases"),
        ];
        for grade in grades {
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::color_offset_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.color-offset-encoder"),
                });
            let pass = EffectGpuSpatialPass::ColorOffset { grade };
            assert_eq!(EffectSpatialGpu::texture_pass_count(&pass), Ok(0));
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &pass,
                    &source,
                    &destination,
                    width,
                    height,
                )
                .expect("colour offset pass should record");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }
    #[test]
    fn gpu_linear_color_key_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU linear colour key parity test: no GPU adapter available");
            return;
        };
        let width = 9_u32;
        let height = 7_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.11 * (x + y) as f32;
                pixels[y * width as usize + x] = [value, 0.9 - value, 0.4 + value * 0.5, 1.0];
            }
        }
        pixels[12] = [0.0, 1.0, 0.0, 1.0];
        pixels[20] = [0.0, 0.0, 0.0, 0.0];
        pixels[33] = [2.5, -0.5, 1.25, 0.5];
        let grades = [
            mondrian_effects::LinearColorKeyGrade::new(
                [0.0, 1.0, 0.0],
                mondrian_effects::MatchColours::Rgb,
                0.1,
                0.2,
                mondrian_effects::KeyOperation::KeyColours,
            )
            .expect("rgb key grade"),
            mondrian_effects::LinearColorKeyGrade::new(
                [0.3, 0.4, 0.6],
                mondrian_effects::MatchColours::Chroma,
                0.05,
                0.1,
                mondrian_effects::KeyOperation::KeepColours,
            )
            .expect("chroma key grade"),
            mondrian_effects::LinearColorKeyGrade::new(
                [0.2, 0.8, 0.2],
                mondrian_effects::MatchColours::Green,
                0.15,
                0.0,
                mondrian_effects::KeyOperation::KeyColours,
            )
            .expect("green key grade"),
        ];
        for grade in grades {
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::linear_color_key_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.linear-color-key-encoder"),
                });
            let (params, extra) = grade.gpu_controls();
            let output = executor
                .record_linear_color_key(
                    &context.device,
                    &mut encoder,
                    params,
                    extra,
                    &source,
                    &destination[0],
                    width,
                    height,
                )
                .expect("recorded linear colour key");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "linear colour key pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn split_shader_validates() {
        let module = naga::front::wgsl::parse_str(crate::storage_remap::SPLIT_SHADER)
            .expect("split shader parses");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .expect("split shader validates");
    }

    #[test]
    fn gpu_split_matches_the_cpu_kernel() {
        let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
            .expect("GPU required for split");
        let executor = EffectSpatialGpu::new(&context.device);
        let width = 14_u32;
        let height = 12_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.03 * (x + 2 * y) as f32;
                pixels[y * width as usize + x] = [value, 0.35 + value * 0.5, 0.7 - value, 1.0];
            }
        }
        pixels[19] = [0.0, 0.0, 0.0, 0.0];
        pixels[92] = [2.5, -0.75, 1.25, 0.5];
        pixels[93] = [2., -4., 9., 0.];
        pixels[94] = [-1., 0.125, 2., 1e-12];
        for (point_a, point_b, split) in [
            ([0.0_f32, 0.0], [13.0_f32, 0.0], 6.0_f32),
            ([0.0, 6.0], [0.0, 11.0], 2.5),
            ([0.3, 0.0], [13.3, 11.0], 3.5),
            ([0., 0.], [11., 11.], 1.25),
            ([1_000_000., 1_000_000.], [-1_000_000., -1_000_000.], 0.625),
            ([0., 5.75], [13., 5.75], 250.),
        ] {
            for grade in [
                mondrian_effects::SplitGrade::new(point_a, point_b, split).unwrap(),
                mondrian_effects::SplitGrade::opening(point_a, point_b, split).unwrap(),
            ] {
                let mut cpu = pixels.clone();
                assert!(mondrian_effects::split_frame_f32(
                    &mut cpu,
                    width as usize,
                    height as usize,
                    grade,
                ));
                let source = upload(&context, &pixels, width, height);
                let destination = scratch(&context, width, height, 1);
                let mut encoder =
                    context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("mondrian.effect-spatial.split-encoder"),
                    });
                let pass = EffectGpuSpatialPass::Split { grade };
                assert_eq!(EffectSpatialGpu::texture_pass_count(&pass), Ok(0));
                let output = executor
                    .record(
                        &context.device,
                        &mut encoder,
                        &pass,
                        &source,
                        &destination,
                        width,
                        height,
                    )
                    .expect("recorded split");
                context.queue.submit(Some(encoder.finish()));
                let gpu = readback(&context, &output, width, height);
                for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                    for channel in 0..4 {
                        let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                        assert!(
                        difference <= 1.0e-4,
                        "split {point_a:?} pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                    }
                }
            }
        }
    }

    #[test]
    fn gpu_temporal_blend_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU temporal blend parity test: no GPU adapter available");
            return;
        };
        let width = 17_u32;
        let height = 11_u32;
        let mut left = Vec::with_capacity((width * height) as usize);
        let mut right = Vec::with_capacity((width * height) as usize);
        for y in 0..height as usize {
            for x in 0..width as usize {
                let step = (x + 3 * y) as f32;
                left.push([
                    0.05 * step,
                    0.9 - 0.03 * step,
                    0.2 + 0.02 * step,
                    1.0 - 0.05 * (x % 5) as f32,
                ]);
                right.push([
                    0.8 - 0.02 * step,
                    0.1 + 0.04 * step,
                    0.45 - 0.01 * step,
                    0.1 + 0.04 * (y % 6) as f32,
                ]);
            }
        }
        // Both sides empty: the result must canonicalise the hidden RGB.
        left[9] = [0.0, 0.0, 0.0, 0.0];
        right[9] = [0.0, 0.0, 0.0, 0.0];
        // Hidden colour behind zero coverage must never leak into the blend.
        left[37] = [2.5, -0.5, 0.75, 0.0];
        right[37] = [0.25, 0.5, 0.125, 0.0];
        // Different coverages: the blend is premultiplied, not a straight average.
        left[60] = [0.3, 0.6, 0.9, 0.25];
        right[60] = [0.9, 0.45, 0.15, 0.75];
        let executor = EffectSpatialGpu::new(&context.device);
        let left_texture = upload(&context, &left, width, height);
        let right_texture = upload(&context, &right, width, height);
        let destination = scratch(&context, width, height, 1);
        for mix in [0.0_f32, 0.25, 1.0, -0.5, 1.5] {
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.temporal-blend-encoder"),
                });
            executor
                .record_temporal_blend(
                    &context.device,
                    &mut encoder,
                    &left_texture,
                    &right_texture,
                    &destination[0],
                    mix,
                )
                .expect("recorded temporal blend");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &destination[0], width, height);
            for (index, ((left_pixel, right_pixel), gpu_pixel)) in
                left.iter().zip(right.iter()).zip(gpu.iter()).enumerate()
            {
                let cpu = mondrian_effects::mix_straight_rgba(*left_pixel, *right_pixel, mix);
                for channel in 0..4 {
                    let difference = (cpu[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-5,
                        "temporal blend {mix} pixel {index} channel {channel}: \
                         cpu {cpu:?} gpu {gpu_pixel:?}"
                    );
                }
            }
            // A non-identity mix has to move a visible pixel, so a pass that
            // ignored the uniform cannot pass this test.
            if mix == 0.25 {
                let sample = mondrian_effects::mix_straight_rgba(left[60], right[60], mix);
                assert!(
                    (sample[0] - left[60][0]).abs() > 0.05,
                    "the temporal blend must not be an identity at mix 0.25"
                );
            }
        }
    }

    #[test]
    fn gpu_ripple_matches_the_cpu_kernel() {
        let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
            .expect("GPU required for ripple");
        let adapter = context.adapter.get_info();
        assert!(
            matches!(
                adapter.device_type,
                wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
            ),
            "physical GPU required for ripple: {adapter:?}"
        );
        let executor = EffectSpatialGpu::new(&context.device);
        let width = 23_u32;
        let height = 19_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.021 * (x + 3 * y) as f32;
                pixels[y * width as usize + x] = [
                    value,
                    0.62 - value * 0.35,
                    0.15 + value * 0.8,
                    1.0 - 0.02 * (x % 4) as f32,
                ];
            }
        }
        // Check zero coverage both within the wave and outside the footprint.
        pixels[16] = [0.0, 0.0, 0.0, 0.0];
        pixels[100] = [3.0, 0.5, -1.0, 0.0];
        pixels[240] = [1.75, -0.4, 0.9, 0.35];
        for (radius, centre, wave_type, wave_width, wave_height, phase) in [
            (
                80.0_f32,
                [11.0_f32, 9.5_f32],
                mondrian_effects::RippleType::Asymmetric,
                7.0_f32,
                3.0_f32,
                0.1_f32,
            ),
            (
                45.0,
                [10.25, 8.75],
                mondrian_effects::RippleType::Symmetric,
                11.0,
                5.5,
                0.35,
            ),
            (
                100.0,
                [0.0, 0.0],
                mondrian_effects::RippleType::Asymmetric,
                5.0,
                2.5,
                0.7,
            ),
        ] {
            let grade = mondrian_effects::RippleGrade::new(
                radius,
                centre,
                wave_type,
                wave_width,
                wave_height,
                phase,
            )
            .expect("ripple grade");
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::ripple_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.ripple-encoder"),
                });
            let pass = EffectGpuSpatialPass::Ripple { grade };
            assert_eq!(EffectSpatialGpu::texture_pass_count(&pass).unwrap(), 0);
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &pass,
                    &source,
                    &destination,
                    width,
                    height,
                )
                .expect("recorded ripple");
            assert_eq!(output, destination[0]);
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            assert_eq!(cpu.len(), gpu.len());
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "ripple {wave_type:?} pixel {index} channel {channel}: \
                         cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn gpu_ripple_extremes_preserve_low_coverage_on_the_project_grid() {
        use mondrian_effects::{RippleGrade, RippleType::*};
        let parity = remap_parity::RemapParity::new();
        for (w, h, centre, kind, wavelength, amplitude, phase, grid) in [
            (1, 1, [0., 0.], Symmetric, 2., 400., 0.25, None),
            (1, 8192, [0., 4089.625], Asymmetric, 2., 400., 0.25, None),
            (8192, 3, [4089.625, 1.], Symmetric, 2., 400., 0.25, None),
            (321, 255, [160.125, 126.75], Symmetric, 2., 400., 0.25, None),
            (
                257,
                233,
                [128., 116.],
                Asymmetric,
                2.001,
                400.,
                -1_000_000. + 0.125,
                None,
            ),
            (
                129,
                115,
                [64.00001, 57.],
                Symmetric,
                2.125,
                270.,
                -0.325,
                None,
            ),
            (147, 133, [-13.25, 64.], Asymmetric, 100., 80., 0.75, None),
            (159, 131, [1e6, -1e6], Symmetric, 10., 0., 0.125, None),
            (
                397,
                239,
                [2047.5, 1079.5],
                Symmetric,
                2.,
                400.,
                0.125,
                Some([4096, 2160]),
            ),
        ] {
            let mut grade =
                RippleGrade::new(100., centre, kind, wavelength, amplitude, phase).unwrap();
            if let Some(grid) = grid {
                grade = grade.with_reference_grid(grid).unwrap();
            }
            parity.compare(
                &EffectGpuSpatialPass::Ripple { grade },
                w,
                h,
                |pixels, w, h| mondrian_effects::ripple_frame_f32(pixels, w, h, grade),
            );
        }
    }

    #[test]
    fn gpu_flip_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU flip parity test: no GPU adapter available");
            return;
        };
        let width = 13_u32;
        let height = 11_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.03 * (x + 2 * y) as f32;
                pixels[y * width as usize + x] = [
                    value,
                    0.55 - value * 0.4,
                    0.2 + value * 0.9,
                    1.0 - 0.01 * (x % 5) as f32,
                ];
            }
        }
        pixels[16] = [8., -1., 0., 0.];
        pixels[15] = [3., -2., 1., 1. / 65535.];
        pixels[81] = [2.5, -0.75, 1.25, 0.5];
        for (axis, centre, blend) in [
            (
                mondrian_effects::FlipAxis::Horizontal,
                [6.0_f32, 5.0_f32],
                100.0_f32,
            ),
            (mondrian_effects::FlipAxis::Vertical, [5.5, 4.5], 60.0),
            (mondrian_effects::FlipAxis::Both, [5.25, 4.75], 35.0),
            (mondrian_effects::FlipAxis::Both, [6., 5.], 100.),
            (mondrian_effects::FlipAxis::Vertical, [-0.2, 5.], 100.),
            (mondrian_effects::FlipAxis::Both, [4.632, 3.179], 77.3),
        ] {
            let grade = mondrian_effects::FlipGrade::new(axis, centre, blend).expect("flip grade");
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::flip_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                &grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.flip-encoder"),
                });
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &EffectGpuSpatialPass::Flip { grade },
                    &source,
                    &destination,
                    width,
                    height,
                )
                .expect("recorded flip");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "flip {} pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}",
                        axis.as_key()
                    );
                }
            }
        }
    }

    #[test]
    fn gpu_wave_warp_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU wave warp parity test: no GPU adapter available");
            return;
        };
        let width = 19_u32;
        let height = 17_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.027 * (x + 2 * y) as f32;
                pixels[y * width as usize + x] = [
                    value,
                    0.5 - value * 0.35,
                    0.15 + value * 0.8,
                    1.0 - 0.015 * (y % 4) as f32,
                ];
            }
        }
        pixels[33] = [0.0, 0.0, 0.0, 0.0];
        pixels[150] = [1.75, -0.4, 0.9, 0.35];
        for (wave_type, crest, wavelength, direction, phase, pin, quality) in [
            (
                mondrian_effects::WaveType::Sine,
                6.0_f32,
                40.0_f32,
                90.0_f32,
                0.125_f32,
                mondrian_effects::WavePin::None,
                mondrian_effects::WaveQuality::Low,
            ),
            (
                mondrian_effects::WaveType::Triangle,
                5.5,
                24.0,
                0.0,
                0.3,
                mondrian_effects::WavePin::AllEdges,
                mondrian_effects::WaveQuality::Normal,
            ),
            (
                mondrian_effects::WaveType::Circle,
                4.5,
                18.0,
                45.0,
                0.6,
                mondrian_effects::WavePin::Center,
                mondrian_effects::WaveQuality::High,
            ),
            (
                mondrian_effects::WaveType::SmoothNoise,
                5.0,
                30.0,
                30.0,
                0.2,
                mondrian_effects::WavePin::VerticalEdges,
                mondrian_effects::WaveQuality::Low,
            ),
        ] {
            let grade = mondrian_effects::WaveWarpGrade::new(
                wave_type, crest, wavelength, direction, phase, pin, quality,
            )
            .expect("wave warp grade");
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::wave_warp_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.wave-warp-encoder"),
                });
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &EffectGpuSpatialPass::WaveWarp { grade },
                    &source,
                    &destination,
                    width,
                    height,
                )
                .expect("recorded wave warp");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "wave warp {} pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}",
                        wave_type.as_key()
                    );
                }
            }
        }
    }

    #[test]
    fn gpu_transform_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU transform parity test: no GPU adapter available");
            return;
        };
        let width = 21_u32;
        let height = 17_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.023 * (x + 3 * y) as f32;
                pixels[y * width as usize + x] = [
                    value,
                    0.5 - 0.37 * value,
                    0.15 + 0.8 * value,
                    1.0 - 0.02 * (y % 5) as f32,
                ];
            }
        }
        pixels[36] = [0.0, 0.0, 0.0, 0.0];
        pixels[301] = [1.75, -0.4, 0.9, 0.35];
        for (index, grade) in [
            mondrian_effects::TransformGrade::new(
                [0.0, 0.0],
                [1.5, -0.5],
                100.0,
                100.0,
                100.0,
                0.0,
                0.0,
                0.0,
                100.0,
                false,
                180.0,
                mondrian_effects::TransformSampling::Low,
            )
            .expect("translation transform grade"),
            mondrian_effects::TransformGrade::new(
                [-3.5, 2.0],
                [2.5, 1.5],
                85.0,
                100.0,
                100.0,
                0.0,
                0.0,
                30.0,
                100.0,
                false,
                180.0,
                mondrian_effects::TransformSampling::Normal,
            )
            .expect("rotation transform grade"),
            mondrian_effects::TransformGrade::new(
                [0.0, 0.0],
                [0.0, 0.0],
                100.0,
                100.0,
                100.0,
                18.0,
                35.0,
                -12.0,
                100.0,
                true,
                240.0,
                mondrian_effects::TransformSampling::Normal,
            )
            .expect("skew transform grade"),
            mondrian_effects::TransformGrade::new(
                [2.0, -1.0],
                [-2.0, 3.0],
                120.0,
                90.0,
                110.0,
                -9.0,
                0.0,
                200.0,
                40.0,
                false,
                180.0,
                mondrian_effects::TransformSampling::High,
            )
            .expect("opacity transform grade"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::transform_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                &grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.transform-encoder"),
                });
            let output = executor
                .record_transform(
                    &context.device,
                    &mut encoder,
                    &grade,
                    &source,
                    &destination[0],
                    width,
                    height,
                )
                .expect("recorded transform");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (pixel_index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "transform grade {index} pixel {pixel_index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn gpu_corner_pin_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU corner pin parity test: no GPU adapter available");
            return;
        };
        let width = 23_u32;
        let height = 19_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.019 * (x + 4 * y) as f32;
                pixels[y * width as usize + x] = [
                    value,
                    0.5 - 0.4 * value,
                    0.12 + 0.85 * value,
                    1.0 - 0.02 * ((x + y) % 5) as f32,
                ];
            }
        }
        pixels[41] = [0.0, 0.0, 0.0, 0.0];
        pixels[383] = [0.0, 0.0, 0.0, 0.0];
        for (index, grade) in [
            mondrian_effects::CornerPinGrade::new([0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0])
                .expect("identity corner pin grade"),
            mondrian_effects::CornerPinGrade::new(
                [0.1, 0.05],
                [1.1, 0.05],
                [0.1, 1.05],
                [1.1, 1.05],
            )
            .expect("translated corner pin grade"),
            mondrian_effects::CornerPinGrade::new([1.0, 0.0], [0.0, 0.0], [1.0, 1.0], [0.0, 1.0])
                .expect("mirrored corner pin grade"),
            mondrian_effects::CornerPinGrade::new(
                [0.15, 0.05],
                [0.85, -0.05],
                [-0.1, 1.02],
                [1.05, 0.98],
            )
            .expect("trapezoid corner pin grade"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::corner_pin_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                &grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.corner-pin-encoder"),
                });
            let output = executor
                .record_corner_pin(
                    &context.device,
                    &mut encoder,
                    &grade,
                    &source,
                    &destination[0],
                    width,
                    height,
                )
                .expect("recorded corner pin");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (pixel_index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "corner pin grade {index} pixel {pixel_index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn gpu_turbulent_displace_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU turbulent displace parity test: no GPU adapter available");
            return;
        };
        let width = 23_u32;
        let height = 19_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.017 * (x + 3 * y) as f32;
                pixels[y * width as usize + x] = [
                    value,
                    0.55 - 0.4 * value,
                    0.15 + 0.8 * value,
                    1.0 - 0.02 * ((x * 3 + y) % 4) as f32,
                ];
            }
        }
        pixels[41] = [0.0, 0.0, 0.0, 0.0];
        pixels[383] = [2.4, -0.7, 1.6, 0.65];
        let cases = [
            (
                "default",
                mondrian_effects::TurbulentDisplaceGrade::new(
                    mondrian_effects::DisplacementType::Turbulent,
                    50.0,
                    100.0,
                    [128.0, 128.0],
                    1,
                    0.0,
                    false,
                    1,
                    0,
                    mondrian_effects::DisplacePin::None,
                    0.0,
                    mondrian_effects::DisplaceAntialias::Low,
                )
                .expect("default turbulent displace grade"),
            ),
            (
                "bulge",
                mondrian_effects::TurbulentDisplaceGrade::new(
                    mondrian_effects::DisplacementType::Bulge,
                    -120.0,
                    64.0,
                    [100.0, 90.0],
                    3,
                    0.5,
                    false,
                    2,
                    11,
                    mondrian_effects::DisplacePin::None,
                    0.0,
                    mondrian_effects::DisplaceAntialias::Low,
                )
                .expect("bulge turbulent displace grade"),
            ),
            (
                "twist cycle",
                mondrian_effects::TurbulentDisplaceGrade::new(
                    mondrian_effects::DisplacementType::Twist,
                    80.0,
                    32.0,
                    [60.0, 70.0],
                    3,
                    0.375,
                    true,
                    5,
                    42,
                    mondrian_effects::DisplacePin::None,
                    0.0,
                    mondrian_effects::DisplaceAntialias::Low,
                )
                .expect("twist turbulent displace grade"),
            ),
            (
                "cross resize",
                mondrian_effects::TurbulentDisplaceGrade::new(
                    mondrian_effects::DisplacementType::Cross,
                    12.0,
                    18.0,
                    [90.0, 80.0],
                    2,
                    0.2,
                    false,
                    1,
                    9,
                    mondrian_effects::DisplacePin::None,
                    1.0,
                    mondrian_effects::DisplaceAntialias::High,
                )
                .expect("cross turbulent displace grade"),
            ),
            (
                "pinned all edges",
                mondrian_effects::TurbulentDisplaceGrade::new(
                    mondrian_effects::DisplacementType::Horizontal,
                    14.0,
                    20.0,
                    [110.0, 60.0],
                    4,
                    0.6,
                    true,
                    2,
                    5,
                    mondrian_effects::DisplacePin::AllEdges,
                    0.25,
                    mondrian_effects::DisplaceAntialias::Low,
                )
                .expect("pinned turbulent displace grade"),
            ),
            (
                "turbulent gradient",
                mondrian_effects::TurbulentDisplaceGrade::new(
                    mondrian_effects::DisplacementType::Turbulent,
                    2.0,
                    8.0,
                    [70.0, 40.0],
                    3,
                    0.15,
                    true,
                    2,
                    3,
                    mondrian_effects::DisplacePin::VerticalEdges,
                    0.3,
                    mondrian_effects::DisplaceAntialias::Low,
                )
                .expect("gradient turbulent displace grade"),
            ),
            (
                "turbulent smoother one octave",
                mondrian_effects::TurbulentDisplaceGrade::new(
                    mondrian_effects::DisplacementType::TurbulentSmoother,
                    0.5,
                    16.0,
                    [80.0, 60.0],
                    1,
                    0.3,
                    false,
                    1,
                    21,
                    mondrian_effects::DisplacePin::None,
                    0.0,
                    mondrian_effects::DisplaceAntialias::Low,
                )
                .expect("diagnostic smoother grade"),
            ),
            (
                // The turbulent gradient divides a finite difference by
                // `2 * 0.001`, so a one-ulp difference between the CPU and the
                // shader field evaluation is amplified five-hundredfold; this
                // case keeps `amount * 0.5 * size` small enough that the
                // residual stays inside the 1e-4 colour tolerance.
                "turbulent smoother",
                mondrian_effects::TurbulentDisplaceGrade::new(
                    mondrian_effects::DisplacementType::TurbulentSmoother,
                    0.125,
                    16.0,
                    [80.0, 60.0],
                    4,
                    0.3,
                    false,
                    1,
                    21,
                    mondrian_effects::DisplacePin::None,
                    0.0,
                    mondrian_effects::DisplaceAntialias::Low,
                )
                .expect("smoother turbulent displace grade"),
            ),
            (
                "vertical centre pin",
                mondrian_effects::TurbulentDisplaceGrade::new(
                    mondrian_effects::DisplacementType::Vertical,
                    5.0,
                    10.0,
                    [50.0, 30.0],
                    2,
                    0.4,
                    true,
                    3,
                    8,
                    mondrian_effects::DisplacePin::Center,
                    0.75,
                    mondrian_effects::DisplaceAntialias::High,
                )
                .expect("vertical turbulent displace grade"),
            ),
        ];
        for (index, (label, grade)) in cases.iter().enumerate() {
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::turbulent_displace_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.turbulent-displace-encoder"),
                });
            let (params, extra, aces) = grade.gpu_controls();
            let output = executor
                .record_turbulent_displace(
                    &context.device,
                    &mut encoder,
                    params,
                    extra,
                    aces,
                    &source,
                    &destination[0],
                    width,
                    height,
                )
                .expect("recorded turbulent displace");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (pixel_index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "turbulent displace case {index} ({label}) pixel {pixel_index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn gpu_deband_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU deband parity test: no GPU adapter available");
            return;
        };
        let width = 21_u32;
        let height = 17_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                // A smooth diagonal ramp is exactly the eight-bit banding the
                // effect exists to flatten.
                let value = 0.01 * (2 * x + 3 * y) as f32;
                pixels[y * width as usize + x] = [value, 0.45 - value * 0.5, value * 1.4, 1.0];
            }
        }
        // Two hard edges whose two sides the merge must leave alone.
        for y in 0..height as usize {
            for x in 11..width as usize {
                pixels[y * width as usize + x] = [0.78, 0.22, 0.12, 1.0];
            }
        }
        for y in 9..height as usize {
            for x in 0..5 {
                pixels[y * width as usize + x] = [0.05, 0.05, 0.09, 1.0];
            }
        }
        // Zero coverage must survive both sides of the seam.
        pixels[37] = [0.0, 0.0, 0.0, 0.0];
        let cases = [
            (
                "default",
                mondrian_effects::DebandGrade::new(0.025, 3.0, 0.05).expect("default deband grade"),
            ),
            (
                "wide",
                mondrian_effects::DebandGrade::new(0.01, 8.0, 0.2).expect("wide deband grade"),
            ),
            (
                "narrow band",
                mondrian_effects::DebandGrade::new(0.2, 1.5, 0.0).expect("narrow deband grade"),
            ),
            (
                "dither only",
                mondrian_effects::DebandGrade::new(0.025, 0.0, 0.5)
                    .expect("dither-only deband grade"),
            ),
        ];
        for (index, (label, grade)) in cases.iter().enumerate() {
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::deband_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let pool = scratch(&context, width, height, 3);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.deband-encoder"),
                });
            let pass = mondrian_effects::EffectGpuSpatialPass::Deband { grade: *grade };
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &pass,
                    &source,
                    &pool,
                    width,
                    height,
                )
                .expect("recorded deband");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (pixel_index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "deband case {index} ({label}) pixel {pixel_index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn gpu_set_matte_preserves_hidden_hdr_rgb_in_the_raw_spatial_stage() {
        use mondrian_effects::{SetMatteChannel, SetMatteGrade, IDENTITY_AFFINE};
        let context = block_on(crate::GpuContext::new()).expect("real GPU adapter for Set Matte");
        let primary_pixels = [[1.25, -0.125, 0.75, 0.0]; 4];
        let matte_pixels = [[0.8, 0.25, 0.1, 0.5]];
        let primary = upload(&context, &primary_pixels, 4, 1);
        let matte = upload(&context, &matte_pixels, 1, 1);
        let pool = scratch(&context, 4, 1, 1);
        let executor = EffectSpatialGpu::new(&context.device);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("set-matte-raw-parity"),
        });
        let grade = SetMatteGrade {
            channel: SetMatteChannel::Red,
            combine: false,
            stretch: false,
            ..Default::default()
        };
        let pass = EffectGpuSpatialPass::SetMatte {
            grade,
            sampling: Some(grade.sampling()),
            external_slot: Some(0),
            output_matte: false,
        };
        let texture = executor
            .record_auxiliary(
                &context.device,
                &mut encoder,
                &pass,
                &primary,
                &matte,
                &pool[0],
                &[],
                IDENTITY_AFFINE,
            )
            .unwrap();
        context.queue.submit(Some(encoder.finish()));
        let actual = readback(&context, &texture, 4, 1);
        assert_eq!(
            actual,
            [
                primary_pixels[0],
                primary_pixels[0],
                [1.25, -0.125, 0.75, 0.4],
                primary_pixels[0]
            ]
        );
        eprintln!("CHN-11 raw centered error=0");
    }

    #[test]
    fn gpu_glow_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU glow parity test: no GPU adapter available");
            return;
        };
        let width = 21_u32;
        let height = 17_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                // A diagonal ramp crosses the threshold at different columns and
                // rows, so the mask is not a single flat value.
                let value = 0.02 * (3 * x + 2 * y) as f32;
                pixels[y * width as usize + x] = [value, 0.55 - value * 0.5, value * 1.2, 1.0];
            }
        }
        // One fully transparent pixel and one half-covered pixel: the first must
        // stay untouched, the second must bloom with its own coverage weight.
        pixels[37] = [0.0, 0.0, 0.0, 0.0];
        pixels[59] = [0.9, 0.2, 0.3, 0.5];
        let cases = [
            (
                "default",
                mondrian_effects::GlowGrade::new(
                    mondrian_effects::GlowParameters {
                        based_on: mondrian_effects::GlowBasedOn::Color,
                        threshold: 153.0,
                        radius: 10.0,
                        strength: 1.0,
                        composite_original: mondrian_effects::GlowComposite::OnTop,
                        operation: mondrian_effects::GlowOperation::Screen,
                        colors: mondrian_effects::GlowColors::Original,
                        color_loops: 1.0,
                        color_phase: 0.0,
                        midpoint: 0.5,
                        color_a: [1.0, 1.0, 1.0],
                        color_b: [0.0, 0.0, 0.0],
                        dimensions: mondrian_effects::GlowDimensions::Both,
                    },
                    [0.2126, 0.7152, 0.0722],
                )
                .expect("default glow grade"),
            ),
            (
                "colour ramp behind",
                mondrian_effects::GlowGrade::new(
                    mondrian_effects::GlowParameters {
                        based_on: mondrian_effects::GlowBasedOn::Color,
                        threshold: 90.0,
                        radius: 12.0,
                        strength: 120.0,
                        composite_original: mondrian_effects::GlowComposite::Behind,
                        operation: mondrian_effects::GlowOperation::Overlay,
                        colors: mondrian_effects::GlowColors::AAndB,
                        color_loops: 2.0,
                        color_phase: 45.0,
                        midpoint: 0.4,
                        color_a: [0.8, 0.3, 0.1],
                        color_b: [0.1, 0.2, 0.9],
                        dimensions: mondrian_effects::GlowDimensions::Both,
                    },
                    [0.2126, 0.7152, 0.0722],
                )
                .expect("authored glow grade"),
            ),
            (
                "cycling single axis",
                mondrian_effects::GlowGrade::new(
                    mondrian_effects::GlowParameters {
                        based_on: mondrian_effects::GlowBasedOn::ColorAndAlpha,
                        threshold: 120.0,
                        radius: 7.0,
                        strength: 200.0,
                        composite_original: mondrian_effects::GlowComposite::None,
                        operation: mondrian_effects::GlowOperation::ColorDodge,
                        colors: mondrian_effects::GlowColors::Cycle,
                        color_loops: 3.0,
                        color_phase: 120.0,
                        midpoint: 0.6,
                        color_a: [0.2, 0.9, 0.4],
                        color_b: [0.9, 0.1, 0.6],
                        dimensions: mondrian_effects::GlowDimensions::Horizontal,
                    },
                    [0.2126, 0.7152, 0.0722],
                )
                .expect("cycling glow grade"),
            ),
        ];
        let alpha_cases = [
            ("alpha on top", mondrian_effects::GlowComposite::OnTop),
            ("alpha behind", mondrian_effects::GlowComposite::Behind),
            ("alpha only", mondrian_effects::GlowComposite::None),
        ]
        .map(|(label, composite)| {
            (
                label,
                mondrian_effects::GlowGrade::new(
                    mondrian_effects::GlowParameters {
                        based_on: mondrian_effects::GlowBasedOn::Alpha,
                        threshold: 32.0,
                        radius: 2.5,
                        strength: 160.0,
                        composite_original: composite,
                        operation: mondrian_effects::GlowOperation::Overlay,
                        colors: mondrian_effects::GlowColors::AAndB,
                        color_loops: 1.0,
                        color_phase: 0.0,
                        midpoint: 0.6,
                        color_a: [0.1, 0.2, 0.9],
                        color_b: [0.9, 0.4, 0.1],
                        dimensions: mondrian_effects::GlowDimensions::Both,
                    },
                    [0.2126, 0.7152, 0.0722],
                )
                .expect("alpha glow grade"),
            )
        });
        for (index, (label, grade)) in cases.iter().chain(&alpha_cases).enumerate() {
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::glow_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let pool = scratch(&context, width, height, 6);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.glow-encoder"),
                });
            let pass = mondrian_effects::EffectGpuSpatialPass::Glow { grade: *grade };
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &pass,
                    &source,
                    &pool,
                    width,
                    height,
                )
                .expect("recorded glow");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            let mut max_error = 0.0_f32;
            for (pixel_index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    max_error = max_error.max(difference);
                    assert!(
                        difference <= 1.0e-4,
                        "glow case {index} ({label}) pixel {pixel_index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
            eprintln!("LGT-01 raw {label} error={max_error:.9e}");
        }
    }

    #[test]
    fn gpu_screen_keyer_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU screen_keyer parity test: no GPU adapter available");
            return;
        };
        let width = 17_u32;
        let height = 13_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let pixel = if x <= 5 {
                    // A pure screen field in the left third.
                    [0.0, 1.0, 0.0, 1.0]
                } else if x <= 10 {
                    // A green-tinted foreground in the middle third.
                    [0.2, 0.9, 0.3, 1.0]
                } else {
                    // A neutral foreground in the right third.
                    [0.5, 0.5, 0.5, 1.0]
                };
                pixels[y * width as usize + x] = pixel;
            }
        }
        // One fully transparent pixel must stay untouched in every display mode.
        pixels[width as usize + 2] = [0.0, 0.0, 0.0, 0.0];
        let cases = [
            (
                "defaults",
                mondrian_effects::ScreenKeyerGrade::documented_defaults()
                    .expect("documented screen_keyer defaults"),
            ),
            (
                "morphology",
                mondrian_effects::ScreenKeyerGrade::new(
                    [0.0, 1.0, 0.0],
                    1.0,
                    0.5,
                    1.0,
                    [0.5, 0.5, 0.5],
                    0.0,
                    100.0,
                    3.0,
                    2.0,
                    2.0,
                    mondrian_effects::ScreenKeyerDisplay::Final,
                )
                .expect("morphology screen_keyer grade"),
            ),
            (
                "matte",
                mondrian_effects::ScreenKeyerGrade::new(
                    [0.0, 1.0, 0.0],
                    1.2,
                    0.4,
                    1.5,
                    [0.45, 0.6, 0.5],
                    5.0,
                    90.0,
                    0.0,
                    0.0,
                    0.0,
                    mondrian_effects::ScreenKeyerDisplay::Matte,
                )
                .expect("matte screen_keyer grade"),
            ),
            (
                "background",
                mondrian_effects::ScreenKeyerGrade::new(
                    [0.0, 1.0, 0.0],
                    0.8,
                    0.65,
                    1.0,
                    [0.5, 0.5, 0.5],
                    0.0,
                    100.0,
                    0.0,
                    0.0,
                    0.0,
                    mondrian_effects::ScreenKeyerDisplay::Background,
                )
                .expect("background screen_keyer grade"),
            ),
        ];
        for (index, (label, grade)) in cases.iter().enumerate() {
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::screen_keyer_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let pool = scratch(&context, width, height, 8);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.screen-keyer-encoder"),
                });
            let pass = mondrian_effects::EffectGpuSpatialPass::ScreenKeyer { grade: *grade };
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &pass,
                    &source,
                    &pool,
                    width,
                    height,
                )
                .expect("recorded screen_keyer");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (pixel_index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "screen_keyer case {index} ({label}) pixel {pixel_index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn matte_refine_test_grade(
        edge_detail: f32,
        other_edge_radius: f32,
        view_edge_region: f32,
        smooth: f32,
        feather: f32,
        contrast: f32,
        shift_edge: f32,
        better_quality: bool,
        clean_edge_color: bool,
        clean_amount: f32,
        extend_smooth: bool,
        expand_radius: f32,
        view_map: f32,
    ) -> mondrian_effects::MatteRefineGrade {
        mondrian_effects::MatteRefineGrade::new(mondrian_effects::MatteRefineParameters {
            edge_detail,
            other_edge_radius,
            view_edge_region,
            smooth,
            feather,
            contrast,
            shift_edge,
            better_quality,
            clean_edge_color,
            clean_amount,
            extend_smooth,
            expand_radius,
            view_map,
            tremor_reduction: 1.0,
            tremor_amount: 50.0,
            more_motion_blur: 0.0,
            per_frame_samples: 8.0,
            shutter_angle_degrees: 180.0,
        })
        .expect("valid matte refine grade")
    }

    #[test]
    fn gpu_matte_refine_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU matte refine parity test: no GPU adapter available");
            return;
        };
        let width = 17_u32;
        let height = 13_u32;
        let centre_x = 8.0_f32;
        let centre_y = 6.0_f32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 0.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let dx = x as f32 - centre_x;
                let dy = y as f32 - centre_y;
                let distance = (dx * dx + dy * dy).sqrt();
                let pixel = if distance <= 4.0 {
                    [0.3, 0.6, 0.9, 1.0]
                } else if distance <= 6.0 {
                    // A dark fringe on the soft edge, which the cleanup pass
                    // replaces with the interior colour.
                    let alpha = (6.0 - distance) / 2.0;
                    [0.05, 0.08, 0.12, alpha]
                } else {
                    [0.0, 0.0, 0.0, 0.0]
                };
                pixels[y * width as usize + x] = pixel;
            }
        }
        // A transparent hole inside the disc, so grow and shrink have a hole to
        // close and reopen.
        pixels[(6 * width + 7) as usize] = [0.0, 0.0, 0.0, 0.0];
        let cases = [
            (
                "defaults",
                matte_refine_test_grade(
                    1.0, 10.0, 0.0, 0.0, 0.0, 0.0, 0.0, false, false, 100.0, false, 0.0, 0.0,
                ),
            ),
            (
                "feather",
                matte_refine_test_grade(
                    1.0, 10.0, 0.0, 0.0, 12.0, 0.0, 0.0, false, false, 100.0, false, 0.0, 0.0,
                ),
            ),
            (
                "shift-smooth",
                matte_refine_test_grade(
                    0.5, 10.0, 0.0, 6.0, 0.0, 0.0, -4.0, false, false, 100.0, false, 0.0, 0.0,
                ),
            ),
            (
                "expand-contrast",
                matte_refine_test_grade(
                    1.0, 10.0, 0.0, 0.0, 0.0, 60.0, 0.0, false, false, 100.0, false, 8.0, 0.0,
                ),
            ),
            (
                "grow-shrink",
                matte_refine_test_grade(
                    1.0, 10.0, 0.0, 0.0, 0.0, 0.0, -4.0, false, false, 100.0, false, 8.0, 0.0,
                ),
            ),
            (
                "cleanup",
                matte_refine_test_grade(
                    1.0, 6.0, 0.0, 0.0, 0.0, 0.0, 0.0, false, true, 100.0, false, 0.0, 0.0,
                ),
            ),
            (
                "view-map",
                matte_refine_test_grade(
                    1.0, 10.0, 0.0, 0.0, 0.0, 0.0, 0.0, false, false, 100.0, false, 0.0, 1.0,
                ),
            ),
        ];
        for (index, (label, grade)) in cases.iter().enumerate() {
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::matte_refine_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let pool = scratch(&context, width, height, 8);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.matte-refine-encoder"),
                });
            let pass = mondrian_effects::EffectGpuSpatialPass::MatteRefine { grade: *grade };
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &pass,
                    &source,
                    &pool,
                    width,
                    height,
                )
                .expect("recorded matte refine");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (pixel_index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "matte refine case {index} ({label}) pixel {pixel_index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn gpu_choker_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU choker parity test: no GPU adapter available");
            return;
        };
        let width = 11_u32;
        let height = 9_u32;
        let centre_x = 5.0_f32;
        let centre_y = 4.0_f32;
        // Three rings: an opaque core, a soft semi-transparent band, and a fully
        // transparent surround. Every zero-coverage pixel is pure black, so the
        // alpha morphology never has to invent a colour for a transparent pixel.
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 0.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let dx = x as f32 - centre_x;
                let dy = y as f32 - centre_y;
                let distance = (dx * dx + dy * dy).sqrt();
                let pixel = if distance <= 2.0 {
                    [0.2, 0.5, 0.8, 1.0]
                } else if distance <= 3.5 {
                    [0.1, 0.35, 0.55, (3.5 - distance) / 1.5]
                } else {
                    [0.0, 0.0, 0.0, 0.0]
                };
                pixels[y * width as usize + x] = pixel;
            }
        }
        let cases = [
            (
                "erode",
                mondrian_effects::ChokerGrade::new(3.0).expect("valid erode grade"),
            ),
            (
                "dilate",
                mondrian_effects::ChokerGrade::new(-4.0).expect("valid dilate grade"),
            ),
        ];
        for (index, (label, grade)) in cases.iter().enumerate() {
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::choker_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let pool = scratch(&context, width, height, 2);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.choker-encoder"),
                });
            let pass = mondrian_effects::EffectGpuSpatialPass::Choker { grade: *grade };
            assert_eq!(
                EffectSpatialGpu::texture_pass_count(&pass).expect("supported pass"),
                2
            );
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &pass,
                    &source,
                    &pool,
                    width,
                    height,
                )
                .expect("recorded choker");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (pixel_index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "choker case {index} ({label}) pixel {pixel_index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }

        // The chain needs two rasters: the matte plane and the composite target.
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(&context, &pixels, width, height);
        let single = scratch(&context, width, height, 1);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.choker-geometry-encoder"),
        });
        let grade = mondrian_effects::ChokerGrade::new(2.0).expect("valid choker grade");
        let error = executor
            .record(
                &context.device,
                &mut encoder,
                &mondrian_effects::EffectGpuSpatialPass::Choker { grade },
                &source,
                &single,
                width,
                height,
            )
            .expect_err("a single scratch texture cannot run the choker chain");
        assert!(
            matches!(
                error,
                EffectSpatialGpuError::UnsupportedPass("choker_scratch_geometry")
            ),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn gpu_minimax_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU minimax parity test: no GPU adapter available");
            return;
        };
        let width = 11_u32;
        let height = 9_u32;
        // A deterministic ramp with transparent corners: every channel varies,
        // so a minimum, a maximum, and the alpha-only chain all differ from the
        // source in observable places.
        let mut pixels = vec![[0.0_f32; 4]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let phase = 3 * x + 11 * y;
                pixels[y * width as usize + x] = [
                    (phase % 11) as f32 / 10.0,
                    (phase % 7) as f32 / 6.0,
                    (phase % 13) as f32 / 12.0,
                    (phase % 5) as f32 / 4.0,
                ];
            }
        }
        let build = |radius, operation, channel, direction, dont_shrink_edges| {
            mondrian_effects::MinimaxGrade::new(
                radius,
                operation,
                channel,
                direction,
                dont_shrink_edges,
            )
            .expect("valid minimax grade")
        };
        let cases = [
            (
                "minimum both",
                build(
                    3.0,
                    mondrian_effects::MinimaxOperation::Minimum,
                    mondrian_effects::MinimaxChannel::All,
                    mondrian_effects::MinimaxDirection::Both,
                    0.0,
                ),
                2_u32,
            ),
            (
                "maximum horizontal red",
                build(
                    2.0,
                    mondrian_effects::MinimaxOperation::Maximum,
                    mondrian_effects::MinimaxChannel::Red,
                    mondrian_effects::MinimaxDirection::Horizontal,
                    0.0,
                ),
                1_u32,
            ),
            (
                "minimum then maximum vertical alpha protected",
                build(
                    2.0,
                    mondrian_effects::MinimaxOperation::MinimumThenMaximum,
                    mondrian_effects::MinimaxChannel::Alpha,
                    mondrian_effects::MinimaxDirection::Vertical,
                    1.0,
                ),
                2_u32,
            ),
            (
                "minimum then maximum both colour",
                build(
                    1.0,
                    mondrian_effects::MinimaxOperation::MinimumThenMaximum,
                    mondrian_effects::MinimaxChannel::Color,
                    mondrian_effects::MinimaxDirection::Both,
                    0.0,
                ),
                4_u32,
            ),
        ];
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(&context, &pixels, width, height);
        let pool = scratch(&context, width, height, 4);
        for (index, (label, grade, expected_passes)) in cases.iter().enumerate() {
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::minimax_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let pass = mondrian_effects::EffectGpuSpatialPass::Minimax { grade: *grade };
            assert_eq!(
                EffectSpatialGpu::texture_pass_count(&pass).expect("supported pass"),
                *expected_passes,
                "case {index} ({label}) pass count"
            );
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.minimax-encoder"),
                });
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &pass,
                    &source,
                    &pool[..*expected_passes as usize],
                    width,
                    height,
                )
                .expect("recorded minimax");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (pixel_index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "minimax case {index} ({label}) pixel {pixel_index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }

        // A chain of four passes needs four rasters, and three must be refused
        // with the documented geometry error instead of silently clamping.
        let grade = build(
            1.0,
            mondrian_effects::MinimaxOperation::MaximumThenMinimum,
            mondrian_effects::MinimaxChannel::All,
            mondrian_effects::MinimaxDirection::Both,
            0.0,
        );
        let short = scratch(&context, width, height, 3);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.minimax-geometry-encoder"),
        });
        let error = executor
            .record(
                &context.device,
                &mut encoder,
                &mondrian_effects::EffectGpuSpatialPass::Minimax { grade },
                &source,
                &short,
                width,
                height,
            )
            .expect_err("three scratch textures cannot run the four-pass chain");
        assert!(
            matches!(
                error,
                EffectSpatialGpuError::UnsupportedPass("minimax_scratch_geometry")
            ),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn gpu_channel_blur_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU channel blur parity test: no GPU adapter available");
            return;
        };
        let width = 11_u32;
        let height = 9_u32;
        // A deterministic ramp with a zero-coverage corner and a semi-transparent
        // band: every channel varies, so per-channel radii and the alpha chain
        // both differ from the source in observable places.
        let mut pixels = vec![[0.0_f32; 4]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let phase = 5 * x + 7 * y;
                pixels[y * width as usize + x] = [
                    (phase % 9) as f32 / 8.0,
                    (phase % 6) as f32 / 5.0,
                    (phase % 12) as f32 / 11.0,
                    (phase % 4) as f32 / 3.0,
                ];
            }
        }
        pixels[0] = [0.0, 0.0, 0.0, 0.0];
        for x in 0..width as usize {
            pixels[3 * width as usize + x][3] = 0.25;
        }
        let build = |red, green, blue, alpha, edge_behavior, direction| {
            mondrian_effects::ChannelBlurGrade::new(
                red,
                green,
                blue,
                alpha,
                edge_behavior,
                direction,
            )
            .expect("valid channel blur grade")
        };
        let cases = [
            (
                "rgb 2/4/6 alpha 8 both repeat edge",
                build(
                    2.0,
                    4.0,
                    6.0,
                    8.0,
                    1.0,
                    mondrian_effects::ChannelBlurDirection::Both,
                ),
                2_u32,
            ),
            (
                "alpha 3 horizontal",
                build(
                    0.0,
                    0.0,
                    0.0,
                    3.0,
                    1.0,
                    mondrian_effects::ChannelBlurDirection::Horizontal,
                ),
                1_u32,
            ),
        ];
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(&context, &pixels, width, height);
        let pool = scratch(&context, width, height, 2);
        for (index, (label, grade, expected_passes)) in cases.iter().enumerate() {
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::channel_blur_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let pass = mondrian_effects::EffectGpuSpatialPass::ChannelBlur { grade: *grade };
            assert_eq!(
                EffectSpatialGpu::texture_pass_count(&pass).expect("supported pass"),
                *expected_passes,
                "case {index} ({label}) pass count"
            );
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.channel-blur-encoder"),
                });
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &pass,
                    &source,
                    &pool[..*expected_passes as usize],
                    width,
                    height,
                )
                .expect("recorded channel blur");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (pixel_index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "channel blur case {index} ({label}) pixel {pixel_index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }

        // An 8x6 frame with radii past the frame extent and transparent edges:
        // the pass rounds each amount, clamps it to `max(width, height)`, and the
        // corner pixels darken because out-of-window taps still divide.
        let small_width = 8_u32;
        let small_height = 6_u32;
        let mut small = vec![[0.0_f32; 4]; (small_width * small_height) as usize];
        for y in 0..small_height as usize {
            for x in 0..small_width as usize {
                let phase = 3 * x + 5 * y;
                small[y * small_width as usize + x] = [
                    (phase % 7) as f32 / 6.0,
                    (phase % 5) as f32 / 4.0,
                    (phase % 3) as f32 / 2.0,
                    (phase % 8) as f32 / 7.0,
                ];
            }
        }
        let clamp_grade = build(
            12.0,
            0.0,
            0.0,
            5.0,
            0.0,
            mondrian_effects::ChannelBlurDirection::Both,
        );
        let mut cpu = small.clone();
        assert!(mondrian_effects::channel_blur_frame_f32(
            &mut cpu,
            small_width as usize,
            small_height as usize,
            &clamp_grade,
        ));
        let source = upload(&context, &small, small_width, small_height);
        let pool = scratch(&context, small_width, small_height, 2);
        let pass = mondrian_effects::EffectGpuSpatialPass::ChannelBlur { grade: clamp_grade };
        assert_eq!(
            EffectSpatialGpu::texture_pass_count(&pass).expect("supported pass"),
            2,
            "clamped case pass count"
        );
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.channel-blur-clamp-encoder"),
        });
        let output = executor
            .record(
                &context.device,
                &mut encoder,
                &pass,
                &source,
                &pool,
                small_width,
                small_height,
            )
            .expect("recorded clamped channel blur");
        context.queue.submit(Some(encoder.finish()));
        let gpu = readback(&context, &output, small_width, small_height);
        for (pixel_index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
            for channel in 0..4 {
                let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                assert!(
                    difference <= 1.0e-4,
                    "channel blur clamp pixel {pixel_index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                );
            }
        }

        // A two-axis blur needs two rasters, and one must be refused with the
        // documented geometry error instead of silently clamping.
        let source = upload(&context, &small, small_width, small_height);
        let short = scratch(&context, small_width, small_height, 1);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.channel-blur-geometry-encoder"),
        });
        let error = executor
            .record(
                &context.device,
                &mut encoder,
                &pass,
                &source,
                &short,
                small_width,
                small_height,
            )
            .expect_err("one scratch texture cannot run the two-axis blur");
        assert!(
            matches!(
                error,
                EffectSpatialGpuError::UnsupportedPass("channel_blur_scratch_geometry")
            ),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn gpu_median_opaque_noise() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU median parity test: no GPU adapter available");
            return;
        };
        let width = 16_u32;
        let height = 16_u32;
        // On-grid data (multiples of 1/255) plus one isolated speck and one empty
        // pixel: the speck is erased by the window median and the empty pixel
        // keeps its colour because the alpha toggle is off.
        let mut pixels = vec![[0.0_f32; 4]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let phase = 17 * x + 29 * y;
                pixels[y * width as usize + x] = [
                    (phase % 256) as f32 / 255.0,
                    ((phase * 3) % 256) as f32 / 255.0,
                    ((phase * 7) % 256) as f32 / 255.0,
                    1.0,
                ];
            }
        }
        pixels[5 * width as usize + 5] = [1.0, 0.0, 1.0, 1.0];
        pixels[9 * width as usize + 3] = [0.0, 0.0, 0.0, 0.0];
        let grade = mondrian_effects::MedianGrade::new(1.0, 0.0).expect("valid median grade");
        let pass = mondrian_effects::EffectGpuSpatialPass::Median { grade };
        assert_eq!(
            EffectSpatialGpu::texture_pass_count(&pass).expect("supported pass"),
            1
        );
        let mut cpu = pixels.clone();
        assert!(mondrian_effects::median_frame_f32(
            &mut cpu, width, height, &grade
        ));
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(&context, &pixels, width, height);
        let pool = scratch(&context, width, height, 1);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.median-encoder"),
        });
        let output = executor
            .record(
                &context.device,
                &mut encoder,
                &pass,
                &source,
                &pool,
                width,
                height,
            )
            .expect("recorded median");
        context.queue.submit(Some(encoder.finish()));
        let gpu = readback(&context, &output, width, height);
        assert_median_parity(&cpu, &gpu, "median");
    }

    #[test]
    fn gpu_median_transparent_neighbour() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU median parity test: no GPU adapter available");
            return;
        };
        // Odd geometry, so the rank is a true middle sample on both axes.
        let width = 9_u32;
        let height = 7_u32;
        let mut pixels = vec![[0.0_f32; 4]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let phase = 11 * x + 23 * y;
                pixels[y * width as usize + x] = [
                    (phase % 256) as f32 / 255.0,
                    ((phase * 5) % 256) as f32 / 255.0,
                    ((phase * 9) % 256) as f32 / 255.0,
                    1.0,
                ];
            }
        }
        // A semi-transparent band whose hidden RGB is black: with alpha in the
        // median the band survives, without it the RGB median still sees the
        // hidden samples.
        for x in 0..width as usize {
            pixels[3 * width as usize + x] = [0.0, 0.0, 0.0, 0.5];
        }
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(&context, &pixels, width, height);
        let pool = scratch(&context, width, height, 1);
        for toggle in [0.0_f32, 1.0] {
            let grade =
                mondrian_effects::MedianGrade::new(2.0, toggle).expect("valid median grade");
            let pass = mondrian_effects::EffectGpuSpatialPass::Median { grade };
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::median_frame_f32(
                &mut cpu, width, height, &grade
            ));
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.median-alpha-encoder"),
                });
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &pass,
                    &source,
                    &pool,
                    width,
                    height,
                )
                .expect("recorded median");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            assert_median_parity(&cpu, &gpu, &format!("median toggle {toggle}"));
        }
    }

    #[test]
    fn gpu_median_hdr_and_non_finite() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU median parity test: no GPU adapter available");
            return;
        };
        let width = 32_u32;
        let height = 24_u32;
        let mut pixels = vec![[0.0_f32; 4]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let phase = 13 * x + 31 * y;
                pixels[y * width as usize + x] = [
                    (phase % 256) as f32 / 255.0,
                    ((phase * 3) % 256) as f32 / 255.0,
                    ((phase * 5) % 256) as f32 / 255.0,
                    1.0,
                ];
            }
        }
        // HDR above one clamps to the top bin, negatives and NaN to the bottom.
        pixels[11] = [2.5, -0.25, f32::NAN, 1.0];
        pixels[12] = [4.0, f32::NEG_INFINITY, 1.0, 1.0];
        let grade = mondrian_effects::MedianGrade::new(3.0, 0.0).expect("valid median grade");
        let pass = mondrian_effects::EffectGpuSpatialPass::Median { grade };
        assert_eq!(
            EffectSpatialGpu::texture_pass_count(&pass).expect("supported pass"),
            1
        );
        let mut cpu = pixels.clone();
        assert!(mondrian_effects::median_frame_f32(
            &mut cpu, width, height, &grade
        ));
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(&context, &pixels, width, height);
        let pool = scratch(&context, width, height, 1);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.median-hdr-encoder"),
        });
        let output = executor
            .record(
                &context.device,
                &mut encoder,
                &pass,
                &source,
                &pool,
                width,
                height,
            )
            .expect("recorded median");
        context.queue.submit(Some(encoder.finish()));
        let gpu = readback(&context, &output, width, height);
        assert_median_parity(&cpu, &gpu, "median hdr");

        // The radius gate belongs to admission, not to recording.
        let too_wide = mondrian_effects::EffectGpuSpatialPass::Median {
            grade: mondrian_effects::MedianGrade::new(4.0, 0.0).expect("valid grade"),
        };
        assert!(matches!(
            EffectSpatialGpu::texture_pass_count(&too_wide),
            Err(EffectSpatialGpuError::UnsupportedPass("median_radius"))
        ));
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.median-geometry-encoder"),
        });
        let error = executor
            .record(
                &context.device,
                &mut encoder,
                &pass,
                &source,
                &[],
                width,
                height,
            )
            .expect_err("the median needs one scratch texture");
        assert!(
            matches!(
                error,
                EffectSpatialGpuError::UnsupportedPass("median_scratch_geometry")
            ),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn gpu_dust_scratches_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU dust & scratches parity test: no GPU adapter available");
            return;
        };
        // Odd geometry on both axes, so the window rank is a true middle sample.
        let width = 9_u32;
        let height = 7_u32;
        let base = [0.25_f32, 0.5, 0.75, 1.0];
        let mut pixels = vec![base; (width * height) as usize];
        // A scratch and a dust speck: both deviate from the window median by far
        // more than the threshold, so both are repaired to the median.
        pixels[3 * width as usize + 4] = [1.0, 1.0, 1.0, 1.0];
        pixels[5 * width as usize + 2] = [0.0, 0.0, 0.0, 1.0];
        // A ten-unit step that stays inside the threshold: the centre must be
        // kept bit for bit, which exercises the pass-through branch.
        pixels[0] = [0.25 + 10.0 / 255.0, 0.5, 0.75, 1.0];
        let grade = mondrian_effects::DustScratchesGrade::new(2.0, 0.1, 0.0).expect("valid grade");
        let pass = mondrian_effects::EffectGpuSpatialPass::DustScratches { grade };
        assert_eq!(
            EffectSpatialGpu::texture_pass_count(&pass).expect("supported pass"),
            1
        );
        let mut cpu = pixels.clone();
        assert!(mondrian_effects::dust_scratches_frame_f32(
            &mut cpu, width, height, &grade
        ));
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(&context, &pixels, width, height);
        let pool = scratch(&context, width, height, 1);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.dust-scratches-encoder"),
        });
        let output = executor
            .record(
                &context.device,
                &mut encoder,
                &pass,
                &source,
                &pool,
                width,
                height,
            )
            .expect("recorded dust & scratches");
        context.queue.submit(Some(encoder.finish()));
        let gpu = readback(&context, &output, width, height);
        assert_median_parity(&cpu, &gpu, "dust & scratches");
    }

    #[test]
    fn gpu_dust_scratches_alpha_participates() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU dust & scratches parity test: no GPU adapter available");
            return;
        };
        let width = 11_u32;
        let height = 6_u32;
        let mut pixels = vec![[0.0_f32; 4]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let phase = 19 * x + 37 * y;
                pixels[y * width as usize + x] = [
                    (phase % 256) as f32 / 255.0,
                    ((phase * 5) % 256) as f32 / 255.0,
                    ((phase * 9) % 256) as f32 / 255.0,
                    1.0,
                ];
            }
        }
        // A semi-transparent band whose hidden RGB is black: with the alpha
        // toggle on the band's alpha takes part in the gate and the repair, with
        // it off every alpha bit stays exactly where the frame put it.
        for x in 0..width as usize {
            pixels[2 * width as usize + x] = [0.0, 0.0, 0.0, 0.5];
        }
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(&context, &pixels, width, height);
        let pool = scratch(&context, width, height, 1);
        for toggle in [0.0_f32, 1.0] {
            let grade = mondrian_effects::DustScratchesGrade::new(1.0, 0.25, toggle)
                .expect("valid dust & scratches grade");
            let pass = mondrian_effects::EffectGpuSpatialPass::DustScratches { grade };
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::dust_scratches_frame_f32(
                &mut cpu, width, height, &grade
            ));
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.dust-scratches-alpha-encoder"),
                });
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &pass,
                    &source,
                    &pool,
                    width,
                    height,
                )
                .expect("recorded dust & scratches");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            assert_median_parity(&cpu, &gpu, &format!("dust & scratches toggle {toggle}"));
        }
    }

    #[test]
    fn gpu_dust_scratches_rejects_a_wide_radius() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU dust & scratches admission test: no GPU adapter available");
            return;
        };
        let too_wide = mondrian_effects::EffectGpuSpatialPass::DustScratches {
            grade: mondrian_effects::DustScratchesGrade::new(4.0, 0.0, 0.0)
                .expect("valid dust & scratches grade"),
        };
        // The radius gate belongs to admission, not to recording.
        assert!(matches!(
            EffectSpatialGpu::texture_pass_count(&too_wide),
            Err(EffectSpatialGpuError::UnsupportedPass(
                "dust_scratches_radius"
            ))
        ));
        let width = 5_u32;
        let height = 5_u32;
        let pixels = vec![[0.5_f32, 0.5, 0.5, 1.0]; (width * height) as usize];
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(&context, &pixels, width, height);
        let pool = scratch(&context, width, height, 1);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.dust-scratches-radius-encoder"),
        });
        let error = executor
            .record(
                &context.device,
                &mut encoder,
                &too_wide,
                &source,
                &pool,
                width,
                height,
            )
            .expect_err("a radius past the GPU cap cannot be recorded");
        assert!(
            matches!(
                error,
                EffectSpatialGpuError::UnsupportedPass("dust_scratches_radius")
            ),
            "unexpected error: {error:?}"
        );
        let supported = mondrian_effects::EffectGpuSpatialPass::DustScratches {
            grade: mondrian_effects::DustScratchesGrade::new(1.0, 0.0, 0.0)
                .expect("valid dust & scratches grade"),
        };
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.dust-scratches-geometry-encoder"),
        });
        let error = executor
            .record(
                &context.device,
                &mut encoder,
                &supported,
                &source,
                &[],
                width,
                height,
            )
            .expect_err("the repair needs one scratch texture");
        assert!(
            matches!(
                error,
                EffectSpatialGpuError::UnsupportedPass("dust_scratches_scratch_geometry")
            ),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn gpu_fractal_noise_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU fractal noise parity test: no GPU adapter available");
            return;
        };
        let width = 21_u32;
        let height = 17_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.02 * (3 * x + 2 * y) as f32;
                pixels[y * width as usize + x] = [value, 0.55 - value * 0.5, value * 1.2, 1.0];
            }
        }
        // One fully transparent pixel and one half-covered pixel: the first must
        // stay untouched, the second must receive the blended field.
        pixels[37] = [0.0, 0.0, 0.0, 0.0];
        pixels[59] = [0.9, 0.2, 0.3, 0.5];
        let cases = [
            (
                "default",
                mondrian_effects::FractalNoiseGrade::new(
                    mondrian_effects::FractalNoiseParameters {
                        fractal_type: mondrian_effects::FractalType::Basic,
                        noise_type: mondrian_effects::FractalNoiseType::SoftLinear,
                        invert: false,
                        contrast: 100.0,
                        brightness: 0.0,
                        overflow: mondrian_effects::FractalOverflow::Clip,
                        rotation: 0.0,
                        uniform_scale: true,
                        scale: 100.0,
                        scale_width: 100.0,
                        scale_height: 100.0,
                        offset_turbulence: [0.0, 0.0],
                        perspective_offset: false,
                        complexity: 6,
                        sub_influence: 50.0,
                        sub_scale: 50.0,
                        sub_rotation: 0.0,
                        sub_offset: [0.0, 0.0],
                        centre_auxiliary: 0.0,
                        evolution: 0.0,
                        cycle_evolution: false,
                        cycle: 1,
                        random_seed: 0,
                        opacity: 100.0,
                        blend_mode: mondrian_core::BlendMode::Normal,
                    },
                )
                .expect("default fractal noise grade"),
            ),
            (
                "turbulent sharp spline soft clamp",
                mondrian_effects::FractalNoiseGrade::new(
                    mondrian_effects::FractalNoiseParameters {
                        fractal_type: mondrian_effects::FractalType::TurbulentSharp,
                        noise_type: mondrian_effects::FractalNoiseType::Spline,
                        invert: false,
                        contrast: 175.0,
                        brightness: 0.0,
                        overflow: mondrian_effects::FractalOverflow::SoftClamp,
                        rotation: 30.0,
                        uniform_scale: true,
                        scale: 100.0,
                        scale_width: 100.0,
                        scale_height: 100.0,
                        offset_turbulence: [95.0, -95.0],
                        perspective_offset: false,
                        complexity: 8,
                        sub_influence: 65.0,
                        sub_scale: 60.0,
                        sub_rotation: 0.0,
                        sub_offset: [0.0, 0.0],
                        centre_auxiliary: 0.0,
                        evolution: 0.0,
                        cycle_evolution: false,
                        cycle: 1,
                        random_seed: 7,
                        opacity: 100.0,
                        blend_mode: mondrian_core::BlendMode::Normal,
                    },
                )
                .expect("authored fractal noise grade"),
            ),
            (
                "swirly wrap invert",
                mondrian_effects::FractalNoiseGrade::new(
                    mondrian_effects::FractalNoiseParameters {
                        fractal_type: mondrian_effects::FractalType::Swirly,
                        noise_type: mondrian_effects::FractalNoiseType::SoftLinear,
                        invert: true,
                        contrast: 100.0,
                        brightness: 10.0,
                        overflow: mondrian_effects::FractalOverflow::Wrap,
                        rotation: 45.0,
                        uniform_scale: true,
                        scale: 100.0,
                        scale_width: 100.0,
                        scale_height: 100.0,
                        offset_turbulence: [50.0, 50.0],
                        perspective_offset: false,
                        complexity: 5,
                        sub_influence: 60.0,
                        sub_scale: 60.0,
                        sub_rotation: 20.0,
                        sub_offset: [0.0, 0.0],
                        centre_auxiliary: 0.0,
                        evolution: 60.0,
                        cycle_evolution: false,
                        cycle: 1,
                        random_seed: 3,
                        opacity: 60.0,
                        blend_mode: mondrian_core::BlendMode::Screen,
                    },
                )
                .expect("swirly fractal noise grade"),
            ),
            (
                "max perspective cycle",
                mondrian_effects::FractalNoiseGrade::new(
                    mondrian_effects::FractalNoiseParameters {
                        fractal_type: mondrian_effects::FractalType::Max,
                        noise_type: mondrian_effects::FractalNoiseType::Linear,
                        invert: false,
                        contrast: 120.0,
                        brightness: -10.0,
                        overflow: mondrian_effects::FractalOverflow::Clip,
                        rotation: 0.0,
                        uniform_scale: false,
                        scale: 300.0,
                        scale_width: 250.0,
                        scale_height: 180.0,
                        offset_turbulence: [98.0, -49.0],
                        perspective_offset: true,
                        complexity: 4,
                        sub_influence: 40.0,
                        sub_scale: 30.0,
                        sub_rotation: 0.0,
                        sub_offset: [3.0, -2.0],
                        centre_auxiliary: 0.6,
                        evolution: 540.0,
                        cycle_evolution: true,
                        cycle: 2,
                        random_seed: 11,
                        opacity: 100.0,
                        blend_mode: mondrian_core::BlendMode::Normal,
                    },
                )
                .expect("projected fractal noise grade"),
            ),
        ];
        for (index, (label, grade)) in cases.iter().enumerate() {
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::fractal_noise_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let pool = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.fractal-noise-encoder"),
                });
            let pass = mondrian_effects::EffectGpuSpatialPass::FractalNoise { grade: *grade };
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &pass,
                    &source,
                    &pool,
                    width,
                    height,
                )
                .expect("recorded fractal noise");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (pixel_index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "fractal noise case {index} ({label}) pixel {pixel_index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn gpu_lens_distortion_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU lens distortion parity test: no GPU adapter available");
            return;
        };
        let width = 13_u32;
        let height = 11_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.04 * (x + y) as f32;
                pixels[y * width as usize + x] = [value, 0.45 - value * 0.5, value * 1.3, 1.0];
            }
        }
        pixels[40] = [0.0, 0.0, 0.0, 0.0];
        pixels[70] = [2.5, -0.75, 1.25, 0.5];
        for (fov, invert, direction, centre, best_pixels, resize) in [
            (
                90.0_f32,
                false,
                mondrian_effects::LensDistortionDirection::Diagonal,
                [6.0_f32, 5.0],
                false,
                mondrian_effects::LensDistortionResize::None,
            ),
            (
                140.0,
                true,
                mondrian_effects::LensDistortionDirection::Horizontal,
                [5.5, 4.5],
                true,
                mondrian_effects::LensDistortionResize::Expand,
            ),
            (
                35.0,
                false,
                mondrian_effects::LensDistortionDirection::Vertical,
                [3.25, 7.5],
                false,
                mondrian_effects::LensDistortionResize::Contract,
            ),
        ] {
            let grade = mondrian_effects::LensDistortionGrade::new(
                fov,
                invert,
                direction,
                centre,
                best_pixels,
                resize,
            )
            .expect("lens distortion grade");
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::lens_distortion_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.lens-distortion-encoder"),
                });
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &EffectGpuSpatialPass::LensDistortion { grade },
                    &source,
                    &destination,
                    width,
                    height,
                )
                .expect("recorded lens distortion");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "lens distortion {fov} pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn gpu_bulge_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU bulge parity test: no GPU adapter available");
            return;
        };
        let width = 13_u32;
        let height = 11_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.05 * (x + y) as f32;
                pixels[y * width as usize + x] = [value, 0.4 - value * 0.3, value * 1.2, 1.0];
            }
        }
        pixels[17] = [0.0, 0.0, 0.0, 0.0];
        pixels[63] = [2.5, -0.75, 1.25, 0.5];
        pixels[65] = [1.25, -0.25, 0.5, 1. / 65535.];
        for (radius, centre, height_value, taper, antialias, pinned) in [
            (
                [3.5_f32, 3.0],
                [6.0_f32, 5.0],
                1.0_f32,
                0.0_f32,
                false,
                false,
            ),
            ([5.0, 2.0], [3.0, 7.0], -1.5, 2.0, true, false),
            ([4.0, 4.0], [10.0, 9.0], 2.0, 0.0, false, true),
            ([8.125, 4.25], [-0.35, 5.125], -1.25, 2.5, true, true),
            ([8., 4.], [f32::MAX, -f32::MAX], -4., 0., true, true),
        ] {
            let grade = mondrian_effects::BulgeGrade::new(
                radius,
                centre,
                height_value,
                taper,
                antialias,
                pinned,
            )
            .expect("bulge grade");
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::bulge_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.bulge-encoder"),
                });
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &EffectGpuSpatialPass::Bulge { grade },
                    &source,
                    &destination,
                    width,
                    height,
                )
                .expect("recorded bulge");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "bulge {radius:?} pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn gpu_lens_flare_matches_the_cpu_kernel() {
        let context = block_on(crate::GpuContext::new()).expect("GPU required for lens flare");
        let width = 17_u32;
        let height = 13_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.04 * (x + y) as f32;
                pixels[y * width as usize + x] = [value, 0.35 - value * 0.2, value * 1.4, 1.0];
            }
        }
        pixels[42] = [0.0, 0.0, 0.0, 0.0];
        pixels[88] = [2.5, -0.75, 1.25, 0.5];
        for (brightness, blend, centre, lens) in [
            (
                180.0_f32,
                0.25_f32,
                [6.5_f32, 5.0],
                mondrian_effects::LensFlareType::Prime35,
            ),
            (
                90.0,
                0.0,
                [12.0, 9.5],
                mondrian_effects::LensFlareType::Zoom50To300,
            ),
            (
                300.0,
                0.6,
                [2.0, 1.0],
                mondrian_effects::LensFlareType::Prime105,
            ),
        ] {
            let grade = mondrian_effects::LensFlareGrade::new(brightness, blend, centre, lens)
                .expect("lens flare grade");
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::lens_flare_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.lens-flare-encoder"),
                });
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &EffectGpuSpatialPass::LensFlare { grade },
                    &source,
                    &destination,
                    width,
                    height,
                )
                .expect("recorded lens flare");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            assert_eq!(cpu.len(), gpu.len());
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "{lens:?} pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn gpu_polar_coordinates_match_the_cpu_kernel() {
        let context =
            block_on(crate::GpuContext::new()).expect("GPU required for polar coordinates");
        let width = 13_u32;
        let height = 11_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.05 * (x + 2 * y) as f32;
                pixels[y * width as usize + x] = [value, 0.45 - value * 0.3, value * 1.6, 1.0];
            }
        }
        pixels[30] = [0.0, 0.0, 0.0, 0.0];
        pixels[61] = [2.5, -0.75, 1.25, 0.5];
        for (conversion, interpolation) in [
            (
                mondrian_effects::PolarConversion::RectToPolar,
                mondrian_effects::PolarInterpolation::Bilinear,
            ),
            (
                mondrian_effects::PolarConversion::RectToPolar,
                mondrian_effects::PolarInterpolation::Nearest,
            ),
            (
                mondrian_effects::PolarConversion::PolarToRect,
                mondrian_effects::PolarInterpolation::Bilinear,
            ),
            (
                mondrian_effects::PolarConversion::PolarToRect,
                mondrian_effects::PolarInterpolation::Nearest,
            ),
        ] {
            let grade = mondrian_effects::PolarCoordinatesGrade::new(conversion, interpolation);
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::polar_coordinates_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.polar-encoder"),
                });
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &EffectGpuSpatialPass::PolarCoordinates { grade },
                    &source,
                    &destination,
                    width,
                    height,
                )
                .expect("recorded polar coordinates");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            assert_eq!(cpu.len(), gpu.len());
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "{conversion:?} {interpolation:?} pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }
    #[test]
    fn gpu_mirror_matches_the_cpu_kernel() {
        let context = block_on(crate::GpuContext::new()).expect("GPU required for mirror");
        let width = 13_u32;
        let height = 11_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.05 * (x + 2 * y) as f32;
                pixels[y * width as usize + x] = [value, 0.45 - value * 0.3, value * 1.6, 1.0];
            }
        }
        pixels[30] = [0.0, 0.0, 0.0, 0.0];
        pixels[61] = [2.5, -0.75, 1.25, 0.5];
        for (angle, centre) in [
            (0.0_f32, [6.0_f32, 5.0_f32]),
            (37.5, [3.5, 7.25]),
            (90.0, [12.0, 0.0]),
            (-125.0, [-2.0, 1.0]),
        ] {
            let grade = mondrian_effects::MirrorGrade::new(angle, centre).expect("mirror grade");
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::mirror_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.mirror-encoder"),
                });
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &EffectGpuSpatialPass::Mirror { grade },
                    &source,
                    &destination,
                    width,
                    height,
                )
                .expect("recorded mirror");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            assert_eq!(cpu.len(), gpu.len());
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "angle {angle} pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }
    #[test]
    fn gpu_spherize_matches_the_cpu_kernel() {
        let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
            .expect("GPU required for spherize");
        let width = 13_u32;
        let height = 11_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.05 * (x + 2 * y) as f32;
                pixels[y * width as usize + x] = [value, 0.45 - value * 0.3, value * 1.6, 1.0];
            }
        }
        pixels[30] = [0.0, 0.0, 0.0, 0.0];
        pixels[61] = [2.5, -0.75, 1.25, 0.5];
        for (radius, centre) in [
            (5.5_f32, [6.0_f32, 5.0_f32]),
            (4.0, [3.5, 7.25]),
            (9.0, [0.0, 0.0]),
        ] {
            let grade =
                mondrian_effects::SpherizeGrade::new(radius, centre).expect("spherize grade");
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::spherize_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.spherize-encoder"),
                });
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &EffectGpuSpatialPass::Spherize { grade },
                    &source,
                    &destination,
                    width,
                    height,
                )
                .expect("recorded spherize");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            assert_eq!(gpu.len(), cpu.len());
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "radius {radius} pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }

    /// GPU coverage for the magnify lens (DST-07).
    mod gpu_magnify {
        use super::*;
        use crate::storage_remap::MAGNIFY_SHADER;
        use pollster::block_on;

        #[test]
        fn spatial_magnify_shader_validates() {
            let module =
                naga::front::wgsl::parse_str(MAGNIFY_SHADER).expect("spatial effect shader parses");
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .expect("spatial effect shader validates");
            assert!(
                module
                    .entry_points
                    .iter()
                    .any(|entry| entry.name == "fs_main"
                        && entry.stage == naga::ShaderStage::Fragment),
                "the magnify fragment entry point must survive validation"
            );
        }

        #[test]
        fn gpu_magnify_matches_the_cpu_kernel() {
            let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
                .expect("GPU required for magnify parity");
            let width = 256_u32;
            let height = 256_u32;
            let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
            for y in 0..height as usize {
                for x in 0..width as usize {
                    let u = x as f32 / (width - 1) as f32;
                    let v = y as f32 / (height - 1) as f32;
                    pixels[y * width as usize + x] =
                        [0.15 + 0.7 * u, 0.1 + 0.65 * v, 0.2 + 0.5 * u * v, 1.0];
                }
            }
            let cases = [
                mondrian_effects::MagnifyGrade::new(
                    [128.0, 128.0],
                    120.0,
                    1.5,
                    0.0,
                    1.0,
                    mondrian_effects::MagnifyShape::Circle,
                    mondrian_effects::MagnifyScaling::Bilinear,
                    mondrian_core::BlendMode::Normal,
                )
                .expect("magnify grade"),
                mondrian_effects::MagnifyGrade::new(
                    [96.5, 140.25],
                    180.0,
                    2.0,
                    24.0,
                    0.75,
                    mondrian_effects::MagnifyShape::Circle,
                    mondrian_effects::MagnifyScaling::Supersample2,
                    mondrian_core::BlendMode::Normal,
                )
                .expect("feathered magnify grade"),
                mondrian_effects::MagnifyGrade::new(
                    [128.0, 128.0],
                    160.0,
                    1.75,
                    32.0,
                    0.5,
                    mondrian_effects::MagnifyShape::Square,
                    mondrian_effects::MagnifyScaling::Supersample2,
                    mondrian_core::BlendMode::Multiply,
                )
                .expect("square magnify grade"),
                mondrian_effects::MagnifyGrade::new(
                    [52.125, 41.0625],
                    199.75,
                    1.015625,
                    0.125,
                    0.8,
                    mondrian_effects::MagnifyShape::Circle,
                    mondrian_effects::MagnifyScaling::Supersample4,
                    mondrian_core::BlendMode::Normal,
                )
                .expect("fractional rim"),
            ];
            for (case, grade) in cases.into_iter().enumerate() {
                if case == 3 {
                    // Compare raw straight output, including uncovered RGB, without
                    // the final compositor masking errors over a black background.
                    for (i, px) in pixels.iter_mut().enumerate() {
                        *px = match i % 5 {
                            0 => [12., -1., 0., 0.],
                            1 => [1.75, 0.4, -0.2, 1. / 65535.],
                            2 => [0., 2., 1., 0.125],
                            _ => *px,
                        };
                    }
                }
                let mut cpu = pixels.clone();
                assert!(mondrian_effects::magnify_frame_f32(
                    &mut cpu,
                    width as usize,
                    height as usize,
                    grade,
                ));
                let executor = EffectSpatialGpu::new(&context.device);
                let source = upload(&context, &pixels, width, height);
                let destination = scratch(&context, width, height, 1);
                let mut encoder =
                    context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("mondrian.effect-spatial.magnify-encoder"),
                    });
                let output = executor
                    .record(
                        &context.device,
                        &mut encoder,
                        &EffectGpuSpatialPass::Magnify { grade },
                        &source,
                        &destination,
                        width,
                        height,
                    )
                    .expect("recorded magnify");
                context.queue.submit(Some(encoder.finish()));
                let gpu = readback(&context, &output, width, height);
                for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                    for channel in 0..4 {
                        let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                        assert!(
                            difference <= 1.0e-4,
                            "pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                        );
                    }
                }
            }
        }

        #[test]
        fn magnify_lowers_to_its_own_spatial_stage() {
            let grade = mondrian_effects::MagnifyGrade::new(
                [128.0, 128.0],
                200.0,
                2.0,
                8.0,
                1.0,
                mondrian_effects::MagnifyShape::Circle,
                mondrian_effects::MagnifyScaling::Bilinear,
                mondrian_core::BlendMode::Normal,
            )
            .expect("magnify grade");
            let op = mondrian_effects::EffectRenderOp::Magnify { grade };
            let pass = mondrian_effects::gpu_pipeline::spatial_pass_for(&op)
                .expect("magnify must lower to a spatial stage");
            assert_eq!(pass.name(), "magnify");
            assert!(matches!(
                pass,
                mondrian_effects::EffectGpuSpatialPass::Magnify { .. }
            ));
            let expected = (grade.radius_pixels().ceil() as u32).saturating_add(2);
            assert_eq!(pass.horizontal_halo(), expected);
            assert_eq!(pass.vertical_halo(), expected);
            assert_ne!(pass.horizontal_halo(), u32::MAX);
            assert_ne!(pass.vertical_halo(), u32::MAX);
        }
    }
    #[test]
    fn gpu_bezier_warp_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU bezier warp parity test: no GPU adapter available");
            return;
        };
        let width = 13_u32;
        let height = 11_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.06 * (x + 3 * y) as f32;
                pixels[y * width as usize + x] = [value, 0.5 - value * 0.4, value * 1.3, 1.0];
            }
        }
        pixels[12] = [0.0, 0.0, 0.0, 0.0];
        pixels[77] = [2.0, -0.5, 1.5, 0.5];
        let identity = [
            [0.0_f32, 0.0],
            [85.333_336, 0.0],
            [170.666_67, 0.0],
            [256.0, 0.0],
            [256.0, 85.333_336],
            [256.0, 170.666_67],
            [256.0, 256.0],
            [170.666_67, 256.0],
            [85.333_336, 256.0],
            [0.0, 256.0],
            [0.0, 170.666_67],
            [0.0, 85.333_336],
        ];
        let mut bent = identity;
        bent[1][1] = 48.0;
        bent[2][1] = 40.0;
        let mut skewed = identity;
        skewed[0] = [24.0, 16.0];
        skewed[6] = [240.0, 248.0];
        skewed[9] = [16.0, 240.0];
        for (points, quality) in [(bent, 3_u32), (skewed, 10_u32)] {
            let grade = mondrian_effects::BezierWarpGrade::from_reference_points(points, quality)
                .expect("bezier warp grade");
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::bezier_warp_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.bezier-warp-encoder"),
                });
            let output = executor
                .record_bezier_warp(
                    &context.device,
                    &mut encoder,
                    grade,
                    &source,
                    &destination[0],
                    width,
                    height,
                )
                .expect("recorded bezier warp");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                // Straight-alpha RGB is ill-conditioned once coverage is
                // negligible: the kernel and the shader solve the patch in f64
                // and f32, so a fragment landing one float step away from a
                // transparent texel edge divides a neighbouring colour by a
                // near-zero alpha. Both sides must agree that the pixel is
                // transparent, and the alpha itself must stay put.
                if cpu_pixel[3] < 1.0e-4 && gpu_pixel[3] < 1.0e-4 {
                    let difference = (cpu_pixel[3] - gpu_pixel[3]).abs();
                    assert!(
                        difference <= 1.0e-6,
                        "quality {quality} pixel {index} alpha: \
                         cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                    continue;
                }
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "quality {quality} pixel {index} channel {channel}: \
                         cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn bezier_warp_lowers_to_its_own_spatial_stage() {
        let points = [
            [0.0_f32, 0.0],
            [85.333_336, 48.0],
            [170.666_67, 40.0],
            [256.0, 0.0],
            [256.0, 85.333_336],
            [256.0, 170.666_67],
            [256.0, 256.0],
            [170.666_67, 256.0],
            [85.333_336, 256.0],
            [0.0, 256.0],
            [0.0, 170.666_67],
            [0.0, 85.333_336],
        ];
        let grade = mondrian_effects::BezierWarpGrade::from_reference_points(points, 5)
            .expect("bezier warp grade");
        let op = mondrian_effects::EffectRenderOp::BezierWarp { grade };
        let pass = mondrian_effects::gpu_pipeline::spatial_pass_for(&op)
            .expect("bezier warp must lower to a spatial stage");
        assert_eq!(pass.name(), "bezier_warp");
        assert!(matches!(
            pass,
            mondrian_effects::EffectGpuSpatialPass::BezierWarp { .. }
        ));
        // The patch can map any target anywhere, so the halo covers the frame.
        assert_eq!(pass.horizontal_halo(), u32::MAX);
        assert_eq!(pass.vertical_halo(), u32::MAX);
    }

    #[test]
    fn vr_rotate_sphere_halo_is_full_frame() {
        let grade = mondrian_effects::VrRotateSphereGrade::new(
            360.0,
            180.0,
            10.0,
            -20.0,
            5.0,
            mondrian_effects::VrFrameLayout::Monoscopic,
            false,
        )
        .expect("valid vr rotate sphere grade");
        let op = mondrian_effects::EffectRenderOp::VrRotateSphere { grade };
        let pass = mondrian_effects::gpu_pipeline::spatial_pass_for(&op)
            .expect("vr rotate sphere must lower to a spatial stage");
        assert_eq!(pass.name(), "vr_rotate_sphere");
        assert!(matches!(
            pass,
            mondrian_effects::EffectGpuSpatialPass::VrRotateSphere { .. }
        ));
        // One row's longitude sweep already covers the full circle, so every
        // destination pixel may read anywhere in its eye sub-frame.
        assert_eq!(pass.horizontal_halo(), u32::MAX);
        assert_eq!(pass.vertical_halo(), u32::MAX);
    }

    #[test]
    fn vr_rotate_sphere_takes_a_single_pass() {
        let grade = mondrian_effects::VrRotateSphereGrade::new(
            360.0,
            180.0,
            10.0,
            -20.0,
            5.0,
            mondrian_effects::VrFrameLayout::OverUnder,
            false,
        )
        .expect("valid vr rotate sphere grade");
        let pass = mondrian_effects::EffectGpuSpatialPass::VrRotateSphere { grade };
        // A single trigonometric remap per pixel: no window, iteration or
        // separable direction to keep in scratch textures.
        assert_eq!(EffectSpatialGpu::texture_pass_count(&pass), Ok(1));
    }

    #[test]
    fn spatial_vr_rotate_sphere_shader_validates() {
        let module = naga::front::wgsl::parse_str(SPATIAL_EFFECT_SHADER)
            .expect("spatial effect shader parses");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .expect("spatial effect shader validates");
        assert!(
            module.entry_points.iter().any(|entry| entry.name == "fs_vr_rotate_sphere"),
            "the vr rotate sphere fragment entry point must survive validation"
        );
    }

    /// Independent f64 evaluation of the inverse equirectangular mapping.
    ///
    /// The rotation matrix is built from the authored angles directly instead of
    /// reusing the kernel's private matrix, so the two implementations can only
    /// agree if the published mapping is right.
    fn reference_vr_position(
        grade: mondrian_effects::VrRotateSphereGrade,
        column: f64,
        row: f64,
        width: usize,
        height: usize,
    ) -> (f64, f64) {
        let (eye_width, eye_height) = grade.eye_size(width, height);
        let (origin_x, origin_y) = grade.eye_origin(column as usize, row as usize, width, height);
        let u = (column - origin_x as f64 + 0.5) / eye_width as f64;
        let v = (row - origin_y as f64 + 0.5) / eye_height as f64;
        let h_fov = grade.horizontal_fov_degrees().to_radians();
        let v_fov = grade.vertical_fov_degrees().to_radians();
        let longitude = (u - 0.5) * h_fov;
        let latitude = (0.5 - v) * v_fov;
        let (sin_lon, cos_lon) = (longitude.sin(), longitude.cos());
        let (sin_lat, cos_lat) = (latitude.sin(), latitude.cos());
        let direction = [cos_lat * sin_lon, sin_lat, cos_lat * cos_lon];
        let pitch = grade.tilt_x_degrees().to_radians();
        let yaw = grade.pan_y_degrees().to_radians();
        let roll = grade.roll_z_degrees().to_radians();
        let (sp, cp) = (pitch.sin(), pitch.cos());
        let (sy, cy) = (yaw.sin(), yaw.cos());
        let (sr, cr) = (roll.sin(), roll.cos());
        let rotation = [
            [cr * cy, cr * sy * sp - sr * cp, cr * sy * cp + sr * sp],
            [sr * cy, sr * sy * sp + cr * cp, sr * sy * cp - cr * sp],
            [-sy, cy * sp, cy * cp],
        ];
        let sample = if grade.invert() {
            [
                rotation[0][0] * direction[0]
                    + rotation[1][0] * direction[1]
                    + rotation[2][0] * direction[2],
                rotation[0][1] * direction[0]
                    + rotation[1][1] * direction[1]
                    + rotation[2][1] * direction[2],
                rotation[0][2] * direction[0]
                    + rotation[1][2] * direction[1]
                    + rotation[2][2] * direction[2],
            ]
        } else {
            [
                rotation[0][0] * direction[0]
                    + rotation[0][1] * direction[1]
                    + rotation[0][2] * direction[2],
                rotation[1][0] * direction[0]
                    + rotation[1][1] * direction[1]
                    + rotation[1][2] * direction[2],
                rotation[2][0] * direction[0]
                    + rotation[2][1] * direction[1]
                    + rotation[2][2] * direction[2],
            ]
        };
        let longitude_src = sample[0].atan2(sample[2]);
        let latitude_src = sample[1].clamp(-1.0, 1.0).asin();
        let mut u_source = longitude_src / h_fov + 0.5;
        if grade.wrap_longitude() {
            u_source -= u_source.floor();
        }
        let v_source = 0.5 - latitude_src / v_fov;
        (
            u_source * eye_width as f64 - 0.5 + origin_x as f64,
            v_source * eye_height as f64 - 0.5 + origin_y as f64,
        )
    }

    #[test]
    fn cpu_and_gpu_agree_to_one_eight_thousandth_on_a_smooth_gradient() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU vr rotate sphere parity test: no GPU adapter available");
            return;
        };
        let width = 128_u32;
        let height = 64_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        // A periodic analytic gradient: the panorama seam does not introduce a
        // colour step, so the only differences left are numeric.
        for y in 0..height as usize {
            for x in 0..width as usize {
                let u = (x as f32 + 0.5) / width as f32;
                let v = (y as f32 + 0.5) / height as f32;
                pixels[y * width as usize + x] = [
                    0.5 + 0.4 * (std::f32::consts::TAU * u).sin(),
                    0.5 + 0.4 * (std::f32::consts::TAU * v).cos(),
                    0.5 + 0.3 * (std::f32::consts::TAU * (u + v)).sin(),
                    1.0,
                ];
            }
        }
        let grade = mondrian_effects::VrRotateSphereGrade::new(
            360.0,
            180.0,
            10.0,
            -20.0,
            5.0,
            mondrian_effects::VrFrameLayout::Monoscopic,
            false,
        )
        .expect("valid vr rotate sphere grade");
        let mut cpu = pixels.clone();
        assert!(mondrian_effects::vr_rotate_sphere_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            grade,
        ));
        // Poles and the seam are excluded on purpose: next to |lat| = 90 the
        // asin derivative diverges, and the two seam columns tap the clamped
        // frame edge from opposite sides.
        for row in 2..height as usize - 2 {
            for column in 2..width as usize - 2 {
                let (sample_x, sample_y) = grade.source_position(
                    column as f64,
                    row as f64,
                    width as usize,
                    height as usize,
                );
                let (reference_x, reference_y) = reference_vr_position(
                    grade,
                    column as f64,
                    row as f64,
                    width as usize,
                    height as usize,
                );
                assert!(
                    (sample_x - reference_x).abs() <= 1.0e-4,
                    "column {column} row {row}: sample x {sample_x} vs reference {reference_x}"
                );
                assert!(
                    (sample_y - reference_y).abs() <= 1.0e-4,
                    "column {column} row {row}: sample y {sample_y} vs reference {reference_y}"
                );
            }
        }
        let (params, extra, aces, _) = grade.gpu_controls();
        let (eye_width, eye_height) = grade.eye_size(width as usize, height as usize);
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(&context, &pixels, width, height);
        let destination = scratch(&context, width, height, 1);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.vr-rotate-sphere-encoder"),
        });
        let output = executor
            .record_vr_rotate_sphere(
                &context.device,
                &mut encoder,
                params,
                extra,
                aces,
                [0.0, 0.0, eye_width as f32, eye_height as f32],
                &source,
                &destination[0],
                width,
                height,
            )
            .expect("recorded vr rotate sphere");
        context.queue.submit(Some(encoder.finish()));
        let gpu = readback(&context, &output, width, height);
        let mut compared = 0_usize;
        for row in 2..height as usize - 2 {
            for column in 2..width as usize - 2 {
                let index = row * width as usize + column;
                for channel in 0..4 {
                    let difference = (cpu[index][channel] - gpu[index][channel]).abs();
                    assert!(
                        difference <= 2.0 / 255.0,
                        "column {column} row {row} channel {channel}: cpu {:?} gpu {:?}",
                        cpu[index],
                        gpu[index]
                    );
                }
                compared += 1;
            }
        }
        assert!(
            compared > (width as usize * height as usize) / 2,
            "the gradient comparison must cover most of the frame"
        );
    }

    #[test]
    fn gpu_output_has_no_nan_or_inf_at_the_poles() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU vr rotate sphere pole test: no GPU adapter available");
            return;
        };
        let width = 64_u32;
        let height = 64_u32;
        let mut pixels = vec![[0.25_f32, 0.5, 0.75, 1.0]; (width * height) as usize];
        pixels[0] = [0.0, 0.0, 0.0, 0.0];
        pixels[63] = [1.0, 1.0, 1.0, 0.5];
        let grade = mondrian_effects::VrRotateSphereGrade::new(
            360.0,
            180.0,
            90.0,
            0.0,
            0.0,
            mondrian_effects::VrFrameLayout::Monoscopic,
            false,
        )
        .expect("valid vr rotate sphere grade");
        let (params, extra, aces, _) = grade.gpu_controls();
        let (eye_width, eye_height) = grade.eye_size(width as usize, height as usize);
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(&context, &pixels, width, height);
        let destination = scratch(&context, width, height, 1);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.vr-rotate-sphere-poles-encoder"),
        });
        let output = executor
            .record_vr_rotate_sphere(
                &context.device,
                &mut encoder,
                params,
                extra,
                aces,
                [0.0, 0.0, eye_width as f32, eye_height as f32],
                &source,
                &destination[0],
                width,
                height,
            )
            .expect("recorded vr rotate sphere");
        context.queue.submit(Some(encoder.finish()));
        let gpu = readback(&context, &output, width, height);
        // A 90 degree pitch puts the whole top and bottom row on the poles, where
        // the longitude is undefined. The value there is allowed to be anything;
        // it must just never be NaN or infinite.
        for (index, pixel) in gpu.iter().enumerate() {
            for (channel, value) in pixel.iter().enumerate() {
                assert!(
                    value.is_finite(),
                    "pole pixel {index} channel {channel} is {value}"
                );
            }
        }
    }

    #[test]
    fn vr_sphere_to_plane_halo_is_full_frame() {
        let grade = mondrian_effects::VrSphereToPlaneGrade::new(120.0, 10.0, -20.0, 5.0, false)
            .expect("valid vr sphere to plane grade");
        let op = mondrian_effects::EffectRenderOp::VrSphereToPlane { grade };
        let pass = mondrian_effects::gpu_pipeline::spatial_pass_for(&op)
            .expect("vr sphere to plane must lower to a spatial stage");
        assert_eq!(pass.name(), "vr_sphere_to_plane");
        assert!(matches!(
            pass,
            mondrian_effects::EffectGpuSpatialPass::VrSphereToPlane { .. }
        ));
        // A perspective view with a 120 degree lens covers two thirds of the
        // sphere, so a destination pixel may read almost anywhere.
        assert_eq!(pass.horizontal_halo(), u32::MAX);
        assert_eq!(pass.vertical_halo(), u32::MAX);
    }

    #[test]
    fn vr_sphere_to_plane_takes_a_single_pass() {
        let grade = mondrian_effects::VrSphereToPlaneGrade::new(90.0, 0.0, 0.0, 0.0, false)
            .expect("valid vr sphere to plane grade");
        let pass = mondrian_effects::EffectGpuSpatialPass::VrSphereToPlane { grade };
        // One trigonometric remap per pixel: no window, iteration or separable
        // direction to keep in scratch textures.
        assert_eq!(EffectSpatialGpu::texture_pass_count(&pass), Ok(1));
    }

    #[test]
    fn spatial_vr_sphere_to_plane_shader_validates() {
        let module = naga::front::wgsl::parse_str(SPATIAL_EFFECT_SHADER)
            .expect("spatial effect shader parses");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .expect("spatial effect shader validates");
        assert!(
            module.entry_points.iter().any(|entry| entry.name == "fs_vr_sphere_to_plane"),
            "the vr sphere to plane fragment entry point must survive validation"
        );
    }

    /// Independent f64 evaluation of the sphere to plane inverse mapping.
    ///
    /// The projection ray and the rotation matrix are rebuilt from the authored
    /// angles instead of reusing the kernel's private matrix, so the two
    /// implementations can only agree if the published mapping is right.
    fn reference_vr_sphere_to_plane_position(
        grade: mondrian_effects::VrSphereToPlaneGrade,
        column: f64,
        row: f64,
        width: usize,
        height: usize,
    ) -> (f64, f64) {
        let h_fov = grade.horizontal_fov_degrees().to_radians();
        let focal = (h_fov * 0.5).tan();
        let u = (column + 0.5) / width as f64;
        let v = (row + 0.5) / height as f64;
        let ax = (2.0 * u - 1.0) * focal;
        let ay = (1.0 - 2.0 * v) * focal * (height as f64 / width as f64);
        let ray_length = (ax * ax + ay * ay + 1.0).sqrt();
        let direction = [ax / ray_length, ay / ray_length, 1.0 / ray_length];
        let pitch = grade.projection_tilt_x_degrees().to_radians();
        let yaw = grade.projection_tilt_y_degrees().to_radians();
        let roll = grade.projection_tilt_z_degrees().to_radians();
        let (sp, cp) = (pitch.sin(), pitch.cos());
        let (sy, cy) = (yaw.sin(), yaw.cos());
        let (sr, cr) = (roll.sin(), roll.cos());
        let rotation = [
            [cr * cy, cr * sy * sp - sr * cp, cr * sy * cp + sr * sp],
            [sr * cy, sr * sy * sp + cr * cp, sr * sy * cp - cr * sp],
            [-sy, cy * sp, cy * cp],
        ];
        let sample = if grade.invert() {
            [
                rotation[0][0] * direction[0]
                    + rotation[1][0] * direction[1]
                    + rotation[2][0] * direction[2],
                rotation[0][1] * direction[0]
                    + rotation[1][1] * direction[1]
                    + rotation[2][1] * direction[2],
                rotation[0][2] * direction[0]
                    + rotation[1][2] * direction[1]
                    + rotation[2][2] * direction[2],
            ]
        } else {
            [
                rotation[0][0] * direction[0]
                    + rotation[0][1] * direction[1]
                    + rotation[0][2] * direction[2],
                rotation[1][0] * direction[0]
                    + rotation[1][1] * direction[1]
                    + rotation[1][2] * direction[2],
                rotation[2][0] * direction[0]
                    + rotation[2][1] * direction[1]
                    + rotation[2][2] * direction[2],
            ]
        };
        let longitude = sample[0].atan2(sample[2]);
        let latitude = sample[1].clamp(-1.0, 1.0).asin();
        (
            (longitude / std::f64::consts::TAU + 0.5) * width as f64 - 0.5,
            (0.5 - latitude / std::f64::consts::PI) * height as f64 - 0.5,
        )
    }

    #[test]
    fn gpu_vr_sphere_to_plane_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU vr sphere to plane parity test: no GPU adapter available");
            return;
        };
        let width = 128_u32;
        let height = 64_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        // A periodic analytic gradient: the source seam does not introduce a
        // colour step, so the only differences left are numeric.
        for y in 0..height as usize {
            for x in 0..width as usize {
                let u = (x as f32 + 0.5) / width as f32;
                let v = (y as f32 + 0.5) / height as f32;
                pixels[y * width as usize + x] = [
                    0.5 + 0.4 * (std::f32::consts::TAU * u).sin(),
                    0.5 + 0.4 * (std::f32::consts::TAU * v).cos(),
                    0.5 + 0.3 * (std::f32::consts::TAU * (u + v)).sin(),
                    1.0,
                ];
            }
        }
        let grade = mondrian_effects::VrSphereToPlaneGrade::new(120.0, 8.0, -12.0, 4.0, false)
            .expect("valid vr sphere to plane grade");
        let mut cpu = pixels.clone();
        assert!(mondrian_effects::vr_sphere_to_plane_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            grade,
        ));
        let (params, extra, aces, _) =
            grade.gpu_controls_for_frame(width as usize, height as usize);
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(&context, &pixels, width, height);
        let destination = scratch(&context, width, height, 1);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.vr-sphere-to-plane-encoder"),
        });
        let output = executor
            .record_vr_sphere_to_plane(
                &context.device,
                &mut encoder,
                params,
                extra,
                aces,
                &source,
                &destination[0],
                width,
                height,
            )
            .expect("recorded vr sphere to plane");
        context.queue.submit(Some(encoder.finish()));
        let gpu = readback(&context, &output, width, height);
        let mut compared = 0_usize;
        for row in 2..height as usize - 2 {
            for column in 2..width as usize - 2 {
                let (sample_x, sample_y) = grade.source_position(
                    column as f64,
                    row as f64,
                    width as usize,
                    height as usize,
                );
                let (reference_x, reference_y) = reference_vr_sphere_to_plane_position(
                    grade,
                    column as f64,
                    row as f64,
                    width as usize,
                    height as usize,
                );
                assert!(
                    (sample_x - reference_x).abs() <= 1.0e-4,
                    "column {column} row {row}: sample x {sample_x} vs reference {reference_x}"
                );
                assert!(
                    (sample_y - reference_y).abs() <= 1.0e-4,
                    "column {column} row {row}: sample y {sample_y} vs reference {reference_y}"
                );
                // The seam clamps to the last source column, where the two
                // implementations can tap opposite sides of the wrap.
                if !(1.0..=width as f64 - 2.0).contains(&sample_x) {
                    continue;
                }
                let index = row * width as usize + column;
                for channel in 0..4 {
                    let difference = (cpu[index][channel] - gpu[index][channel]).abs();
                    assert!(
                        difference <= 2.0 / 255.0,
                        "column {column} row {row} channel {channel}: cpu {:?} gpu {:?}",
                        cpu[index],
                        gpu[index]
                    );
                }
                compared += 1;
            }
        }
        assert!(
            compared > (width as usize * height as usize) / 2,
            "the gradient comparison must cover most of the frame"
        );
    }

    #[test]
    fn gpu_vr_sphere_to_plane_is_finite_at_the_poles() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU vr sphere to plane pole test: no GPU adapter available");
            return;
        };
        let width = 64_u32;
        let height = 64_u32;
        let mut pixels = vec![[0.25_f32, 0.5, 0.75, 1.0]; (width * height) as usize];
        pixels[0] = [0.0, 0.0, 0.0, 0.0];
        pixels[63] = [1.0, 1.0, 1.0, 0.5];
        // A 90 degree pitch points the view straight up: the top and bottom rows
        // land on the poles, where the longitude is undefined.
        let grade = mondrian_effects::VrSphereToPlaneGrade::new(180.0, 90.0, 0.0, 0.0, false)
            .expect("valid vr sphere to plane grade");
        let (params, extra, aces, _) =
            grade.gpu_controls_for_frame(width as usize, height as usize);
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(&context, &pixels, width, height);
        let destination = scratch(&context, width, height, 1);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.vr-sphere-to-plane-poles-encoder"),
        });
        let output = executor
            .record_vr_sphere_to_plane(
                &context.device,
                &mut encoder,
                params,
                extra,
                aces,
                &source,
                &destination[0],
                width,
                height,
            )
            .expect("recorded vr sphere to plane");
        context.queue.submit(Some(encoder.finish()));
        let gpu = readback(&context, &output, width, height);
        for (index, pixel) in gpu.iter().enumerate() {
            for (channel, value) in pixel.iter().enumerate() {
                assert!(
                    value.is_finite(),
                    "pole pixel {index} channel {channel} is {value}"
                );
            }
        }
    }

    #[test]
    fn vr_project_2d_halo_is_full_frame() {
        let grade = mondrian_effects::VrProject2DGrade::new(
            120.0,
            90.0,
            45.0,
            0.0,
            10.0,
            5.0,
            -8.0,
            3.0,
            2.0,
            0.0,
            -4.0,
            mondrian_effects::VrFrameLayout::Monoscopic,
        )
        .expect("valid vr project 2d grade");
        let op = mondrian_effects::EffectRenderOp::VrProject2D { grade };
        let pass = mondrian_effects::gpu_pipeline::spatial_pass_for(&op)
            .expect("vr project 2d must lower to a spatial stage");
        assert_eq!(pass.name(), "vr_project_2d");
        assert!(matches!(
            pass,
            mondrian_effects::EffectGpuSpatialPass::VrProject2D { .. }
        ));
        // The card can sit anywhere on the destination sphere, so a destination
        // pixel may read anywhere in the source frame.
        assert_eq!(pass.horizontal_halo(), u32::MAX);
        assert_eq!(pass.vertical_halo(), u32::MAX);
    }

    #[test]
    fn vr_project_2d_takes_a_single_pass() {
        let grade = mondrian_effects::VrProject2DGrade::new(
            360.0,
            180.0,
            60.0,
            0.0,
            10.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            mondrian_effects::VrFrameLayout::Monoscopic,
        )
        .expect("valid vr project 2d grade");
        let pass = mondrian_effects::EffectGpuSpatialPass::VrProject2D { grade };
        // One trigonometric remap per pixel: no window, iteration or separable
        // direction to keep in scratch textures.
        assert_eq!(EffectSpatialGpu::texture_pass_count(&pass), Ok(1));
    }

    #[test]
    fn spatial_vr_project_2d_shader_validates() {
        let module = naga::front::wgsl::parse_str(SPATIAL_EFFECT_SHADER)
            .expect("spatial effect shader parses");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .expect("spatial effect shader validates");
        assert!(
            module.entry_points.iter().any(|entry| entry.name == "fs_vr_project_2d"),
            "the vr project 2d fragment entry point must survive validation"
        );
    }

    /// Independent f64 evaluation of the plane to sphere inverse mapping.
    ///
    /// The destination ray, both poses and the patch test are rebuilt from the
    /// authored parameters instead of reusing the kernel's private geometry, so
    /// the two implementations can only agree if the published mapping is right.
    fn reference_vr_project_2d_position(
        grade: mondrian_effects::VrProject2DGrade,
        column: f64,
        row: f64,
        width: usize,
        height: usize,
    ) -> Option<(f64, f64)> {
        let u = (column + 0.5) / width as f64;
        let v = (row + 0.5) / height as f64;
        let longitude = (u - 0.5) * grade.horizontal_fov_degrees().to_radians();
        let latitude = (0.5 - v) * grade.vertical_fov_degrees().to_radians();
        let direction = [
            latitude.cos() * longitude.sin(),
            latitude.sin(),
            latitude.cos() * longitude.cos(),
        ];
        let projection = reference_rotation(
            grade.projection_tilt_x_degrees().to_radians(),
            grade.projection_pan_y_degrees().to_radians(),
            grade.projection_roll_z_degrees().to_radians(),
        );
        let q = reference_transpose_transform(projection, direction);
        if q[2] <= 0.0 {
            return None;
        }
        let patch_x = q[0] / q[2];
        let patch_y = q[1] / q[2];
        let half_extent = grade.patch_half_extent();
        if patch_x.abs() > half_extent || patch_y.abs() > half_extent {
            return None;
        }
        let source = reference_rotation(
            grade.source_tilt_x_degrees().to_radians(),
            grade.source_pan_y_degrees().to_radians(),
            grade.source_roll_z_degrees().to_radians(),
        );
        let s = reference_transpose_transform(source, [patch_x, patch_y, 1.0]);
        if s[2] <= 0.0 {
            return None;
        }
        let source_x = s[0] / s[2];
        let source_y = s[1] / s[2];
        let denominator = 2.0 * half_extent;
        let tangent = grade.stereo_disparity_degrees().to_radians().tan();
        let u_source = 0.5 + (source_x - tangent) / denominator;
        let v_source = 0.5 - source_y / denominator;
        Some((
            u_source * width as f64 - 0.5,
            v_source * height as f64 - 0.5,
        ))
    }

    fn reference_rotation(pitch: f64, yaw: f64, roll: f64) -> [[f64; 3]; 3] {
        let (sp, cp) = (pitch.sin(), pitch.cos());
        let (sy, cy) = (yaw.sin(), yaw.cos());
        let (sr, cr) = (roll.sin(), roll.cos());
        [
            [cr * cy, cr * sy * sp - sr * cp, cr * sy * cp + sr * sp],
            [sr * cy, sr * sy * sp + cr * cp, sr * sy * cp - cr * sp],
            [-sy, cy * sp, cy * cp],
        ]
    }

    fn reference_transpose_transform(matrix: [[f64; 3]; 3], vector: [f64; 3]) -> [f64; 3] {
        [
            matrix[0][0] * vector[0] + matrix[1][0] * vector[1] + matrix[2][0] * vector[2],
            matrix[0][1] * vector[0] + matrix[1][1] * vector[1] + matrix[2][1] * vector[2],
            matrix[0][2] * vector[0] + matrix[1][2] * vector[1] + matrix[2][2] * vector[2],
        ]
    }

    #[test]
    fn gpu_vr_project_2d_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU vr project 2d parity test: no GPU adapter available");
            return;
        };
        let width = 128_u32;
        let height = 64_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        // A periodic analytic gradient: the source seam does not introduce a
        // colour step, so the only differences left are numeric.
        for y in 0..height as usize {
            for x in 0..width as usize {
                let u = (x as f32 + 0.5) / width as f32;
                let v = (y as f32 + 0.5) / height as f32;
                pixels[y * width as usize + x] = [
                    0.5 + 0.4 * (std::f32::consts::TAU * u).sin(),
                    0.5 + 0.4 * (std::f32::consts::TAU * v).cos(),
                    0.5 + 0.3 * (std::f32::consts::TAU * (u + v)).sin(),
                    1.0,
                ];
            }
        }
        // A 179 degree card covers almost the whole visible hemisphere, so the
        // comparison exercises the mapping instead of a few centre pixels.
        let grade = mondrian_effects::VrProject2DGrade::new(
            360.0,
            180.0,
            179.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            mondrian_effects::VrFrameLayout::Monoscopic,
        )
        .expect("valid vr project 2d grade");
        let mut cpu = pixels.clone();
        assert!(mondrian_effects::vr_project_2d_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            grade,
        ));
        let (params, extra, aces, extra1) = grade.gpu_controls();
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(&context, &pixels, width, height);
        let destination = scratch(&context, width, height, 1);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.vr-project-2d-encoder"),
        });
        let output = executor
            .record_vr_project_2d(
                &context.device,
                &mut encoder,
                params,
                extra,
                aces,
                extra1,
                &source,
                &destination[0],
                width,
                height,
            )
            .expect("recorded vr project 2d");
        context.queue.submit(Some(encoder.finish()));
        let gpu = readback(&context, &output, width, height);
        let mut compared = 0_usize;
        for row in 0..height as usize {
            for column in 0..width as usize {
                let column_f64 = column as f64;
                let row_f64 = row as f64;
                let Some((sample_x, sample_y)) =
                    grade.source_position(column_f64, row_f64, width as usize, height as usize)
                else {
                    // A skipped pixel must stay bit-identical on both sides.
                    assert_eq!(
                        cpu[row * width as usize + column].map(f32::to_bits),
                        pixels[row * width as usize + column].map(f32::to_bits),
                        "cpu skip at column {column} row {row}"
                    );
                    assert_eq!(
                        gpu[row * width as usize + column].map(f32::to_bits),
                        pixels[row * width as usize + column].map(f32::to_bits),
                        "gpu skip at column {column} row {row}"
                    );
                    continue;
                };
                let (reference_x, reference_y) = reference_vr_project_2d_position(
                    grade,
                    column_f64,
                    row_f64,
                    width as usize,
                    height as usize,
                )
                .expect("reference agrees the pixel hits the patch");
                assert!(
                    (sample_x - reference_x).abs() <= 1.0e-4,
                    "column {column} row {row}: sample x {sample_x} vs reference {reference_x}"
                );
                assert!(
                    (sample_y - reference_y).abs() <= 1.0e-4,
                    "column {column} row {row}: sample y {sample_y} vs reference {reference_y}"
                );
                // The source clamps at the frame border, where the two
                // implementations can tap opposite sides of the border, and the
                // patch edge can flip between f32 and f64.
                if !(2.0..=width as f64 - 3.0).contains(&sample_x)
                    || !(2.0..=height as f64 - 3.0).contains(&sample_y)
                {
                    continue;
                }
                let mut near_boundary = false;
                for dy in -2..=2 {
                    for dx in -2..=2 {
                        if grade
                            .patch_coordinates(
                                column_f64 + f64::from(dx),
                                row_f64 + f64::from(dy),
                                width as usize,
                                height as usize,
                            )
                            .is_none()
                        {
                            near_boundary = true;
                        }
                    }
                }
                if near_boundary {
                    continue;
                }
                let index = row * width as usize + column;
                for channel in 0..4 {
                    let difference = (cpu[index][channel] - gpu[index][channel]).abs();
                    assert!(
                        difference <= 2.0 / 255.0,
                        "column {column} row {row} channel {channel}: cpu {:?} gpu {:?}",
                        cpu[index],
                        gpu[index]
                    );
                }
                compared += 1;
            }
        }
        assert!(
            compared > (width as usize * height as usize) / 3,
            "the gradient comparison must cover most of the visible hemisphere, compared {compared}"
        );
    }

    #[test]
    fn gpu_vr_project_2d_eye_split_matches_the_cpu_integer_division() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU vr project 2d eye test: no GPU adapter available");
            return;
        };
        // An odd frame height is the case where a floating point half would put
        // the second eye one row below the CPU's integer division.
        let width = 64_u32;
        let height = 181_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let u = (x as f32 + 0.5) / width as f32;
                let v = (y as f32 + 0.5) / height as f32;
                pixels[y * width as usize + x] = [
                    0.5 + 0.35 * (std::f32::consts::TAU * u).sin(),
                    0.4 + 0.3 * v,
                    0.5 + 0.3 * (std::f32::consts::TAU * (u + v)).cos(),
                    1.0,
                ];
            }
        }
        let layout = mondrian_effects::VrFrameLayout::OverUnder;
        let grade = mondrian_effects::VrProject2DGrade::new(
            360.0, 180.0, 120.0, 0.0, 10.0, 6.0, -4.0, 3.0, 2.0, -3.0, 1.0, layout,
        )
        .expect("valid vr project 2d grade");
        // The layout does not affect the mapping, so the same geometry without
        // the stereo split gives the eye-local patch coordinates.
        let mono = mondrian_effects::VrProject2DGrade::new(
            360.0,
            180.0,
            120.0,
            0.0,
            10.0,
            6.0,
            -4.0,
            3.0,
            2.0,
            -3.0,
            1.0,
            mondrian_effects::VrFrameLayout::Monoscopic,
        )
        .expect("valid monoscopic vr project 2d grade");
        let mut cpu = pixels.clone();
        assert!(mondrian_effects::vr_project_2d_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            grade,
        ));
        let (params, extra, aces, extra1) = grade.gpu_controls();
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(&context, &pixels, width, height);
        let destination = scratch(&context, width, height, 1);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.vr-project-2d-eyes-encoder"),
        });
        let output = executor
            .record_vr_project_2d(
                &context.device,
                &mut encoder,
                params,
                extra,
                aces,
                extra1,
                &source,
                &destination[0],
                width,
                height,
            )
            .expect("recorded vr project 2d");
        context.queue.submit(Some(encoder.finish()));
        let gpu = readback(&context, &output, width, height);
        let (eye_width, eye_height) = layout.eye_size(width as usize, height as usize);
        assert_eq!((eye_width, eye_height), (64, 90));
        let mut compared = 0_usize;
        for eye in 0..2_usize {
            for local_row in 0..eye_height {
                for local_column in 0..eye_width {
                    let row = eye * eye_height + local_row;
                    let index = row * width as usize + local_column;
                    let Some((patch_x, patch_y)) = mono.patch_coordinates(
                        local_column as f64,
                        local_row as f64,
                        eye_width,
                        eye_height,
                    ) else {
                        // Outside the patch both kernels leave the pixel alone.
                        assert_eq!(
                            gpu[index].map(f32::to_bits),
                            pixels[index].map(f32::to_bits),
                            "gpu skip at eye {eye} column {local_column} row {local_row}"
                        );
                        continue;
                    };
                    if mono.feather_weight(patch_x, patch_y) < 0.05 {
                        continue;
                    }
                    for channel in 0..4 {
                        let difference = (cpu[index][channel] - gpu[index][channel]).abs();
                        assert!(
                            difference <= 2.0 / 255.0,
                            "eye {eye} column {local_column} row {local_row} channel {channel}: \
                             cpu {:?} gpu {:?}",
                            cpu[index],
                            gpu[index]
                        );
                    }
                    compared += 1;
                }
            }
        }
        // The odd trailing row belongs to no eye: neither kernel may touch it.
        for column in 0..width as usize {
            let index = 180 * width as usize + column;
            assert_eq!(
                cpu[index].map(f32::to_bits),
                pixels[index].map(f32::to_bits),
                "cpu touched the odd trailing row"
            );
            assert_eq!(
                gpu[index].map(f32::to_bits),
                pixels[index].map(f32::to_bits),
                "gpu touched the odd trailing row"
            );
        }
        assert!(
            compared > 2_000,
            "the two eyes must both project a real patch, compared {compared}"
        );
    }

    #[test]
    fn gpu_dent_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU dent parity test: no GPU adapter available");
            return;
        };
        let cases = [
            (
                13_u32,
                11_u32,
                0_usize,
                0.4_f32,
                0.5_f32,
                [6.0_f32, 5.0_f32],
                mondrian_effects::DentKind::Dent,
                mondrian_effects::DentEdge::Smooth,
            ),
            (
                13_u32,
                11_u32,
                142_usize,
                1.0_f32,
                1.0_f32,
                [0.0_f32, 0.0_f32],
                mondrian_effects::DentKind::Bulge,
                mondrian_effects::DentEdge::Smooth,
            ),
            (
                16_u32,
                9_u32,
                // Pixel (0, 8): outside the disk and only ever sampled exactly on
                // its texel. Pixel (0, 0) would also be outside, but pixel (2, 2)
                // clamps its sample onto that texel with a fractional y near one
                // epsilon, where the GPU's FMA contraction and the CPU's two-step
                // rounding disagree about zero coverage.
                128_usize,
                0.75_f32,
                0.8_f32,
                [7.5_f32, 4.5_f32],
                mondrian_effects::DentKind::Dent,
                mondrian_effects::DentEdge::Hard,
            ),
        ];
        for (width, height, zero_coverage, size, strength, centre, kind, edge) in cases {
            let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
            for y in 0..height as usize {
                for x in 0..width as usize {
                    let value = 0.05 * (x + 2 * y) as f32;
                    pixels[y * width as usize + x] = [value, 0.45 - value * 0.3, value * 1.6, 1.0];
                }
            }
            pixels[30] = [0.0, 0.0, 0.0, 0.0];
            pixels[61] = [2.5, -0.75, 1.25, 0.5];
            pixels[zero_coverage] = [0.0, 0.0, 0.0, 0.0];
            let grade = mondrian_effects::DentGrade::new(size, strength, centre, kind, edge)
                .expect("dent grade");
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::dent_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            assert_eq!(
                cpu[zero_coverage],
                [0.0, 0.0, 0.0, 0.0],
                "cpu zero-coverage pixel {zero_coverage} must stay transparent",
            );
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.dent-encoder"),
                });
            let (params, extra) = grade.gpu_controls();
            let output = executor
                .record_dent(
                    &context.device,
                    &mut encoder,
                    params,
                    extra,
                    &source,
                    &destination[0],
                    width,
                    height,
                )
                .expect("recorded dent");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            assert_eq!(
                gpu[zero_coverage],
                [0.0, 0.0, 0.0, 0.0],
                "gpu zero-coverage pixel {zero_coverage} must stay transparent",
            );
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "size {size} strength {strength} pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }
    #[test]
    fn gpu_warp_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU warp parity test: no GPU adapter available");
            return;
        };
        let cases = [
            (
                13_u32,
                11_u32,
                0_usize,
                100.0_f32,
                0.0_f32,
                0.0_f32,
                mondrian_effects::WarpStyle::Arc,
                mondrian_effects::WarpAxis::Horizontal,
            ),
            (
                13_u32,
                11_u32,
                65_usize,
                -50.0_f32,
                100.0_f32,
                0.0_f32,
                mondrian_effects::WarpStyle::Flag,
                mondrian_effects::WarpAxis::Vertical,
            ),
            (
                16_u32,
                9_u32,
                0_usize,
                100.0_f32,
                0.0_f32,
                100.0_f32,
                mondrian_effects::WarpStyle::ShellUpper,
                mondrian_effects::WarpAxis::Horizontal,
            ),
        ];
        for (
            width,
            height,
            zero_coverage,
            bend,
            horizontal_distortion,
            vertical_distortion,
            style,
            axis,
        ) in cases
        {
            let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
            for y in 0..height as usize {
                for x in 0..width as usize {
                    let value = 0.05 * (x + 2 * y) as f32;
                    pixels[y * width as usize + x] = [value, 0.45 - value * 0.3, value * 1.6, 1.0];
                }
            }
            // The rim pixel is fixed by the mapping and samples its own texel
            // with a zero fraction, so both sides return the texel unchanged.
            pixels[zero_coverage] = [0.0, 0.0, 0.0, 0.0];
            let grade = mondrian_effects::WarpGrade::new(
                bend,
                horizontal_distortion,
                vertical_distortion,
                style,
                axis,
            )
            .expect("warp grade");
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::warp_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            assert_eq!(
                cpu[zero_coverage],
                [0.0, 0.0, 0.0, 0.0],
                "cpu zero-coverage pixel {zero_coverage} must stay transparent",
            );
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.warp-encoder"),
                });
            let (params, extra) = grade.gpu_controls();
            let output = executor
                .record_warp(
                    &context.device,
                    &mut encoder,
                    params,
                    extra,
                    &source,
                    &destination[0],
                    width,
                    height,
                )
                .expect("recorded warp");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            assert_eq!(
                gpu[zero_coverage],
                [0.0, 0.0, 0.0, 0.0],
                "gpu zero-coverage pixel {zero_coverage} must stay transparent",
            );
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "style {style:?} axis {axis:?} pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }
    #[test]
    fn gpu_mask_deformation_uses_shared_field_and_preserves_concave_exterior() {
        use mondrian_effects::mask_deformation::{MaskDeformation, MaskDeformationControls};
        use mondrian_effects::{BezierPoint, EffectFrameExtent, EffectProcessorControl, MaskShape};
        let context = block_on(crate::GpuContext::new()).expect("GPU adapter for mask deformation");
        let source_shape = MaskShape::Ellipse {
            center: glam::Vec2::new(0.25, 0.25),
            radii: glam::Vec2::new(0.1, 0.09),
        };
        let boundary = MaskShape::Path {
            points: [
                [0.1, 0.1],
                [0.9, 0.1],
                [0.9, 0.45],
                [0.48, 0.45],
                [0.48, 0.9],
                [0.1, 0.9],
            ]
            .into_iter()
            .map(|xy| BezierPoint::new(glam::Vec2::from_array(xy)))
            .collect(),
            closed: true,
        };
        let grade = MaskDeformation::new(
            &source_shape,
            &boundary,
            MaskDeformationControls {
                target: [0.36, 0.3],
                angle_degrees: 55.0,
                scale: 0.85,
                strength: 0.9,
                elasticity: 7,
                density: 3,
            },
        )
        .unwrap();
        let sampling = mondrian_core::ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(4, 3).unwrap(),
            [mondrian_core::Rational::new(1, 1); 2],
        )
        .unwrap();
        let executor = EffectSpatialGpu::new(&context.device);
        for (width, height) in [(101, 73), (2049, 1153)] {
            let extent = EffectFrameExtent::new(width, height);
            let field = grade
                .prepare(extent, sampling, &mut EffectProcessorControl::uncancelled())
                .unwrap();
            let pixels: Vec<[f32; 4]> = (0..height)
                .flat_map(|y| {
                    (0..width).map(move |x| {
                        [
                            2.0 * (x % 17) as f32 / 17.0,
                            -0.3 + y as f32 / height as f32,
                            2.5 + (x & 1) as f32 * 0.75,
                            if (x + y) % 11 == 0 { 0.0 } else { 0.7 },
                        ]
                    })
                })
                .collect();
            let mut cpu = vec![[0.0; 4]; pixels.len()];
            field
                .apply_f32(
                    &pixels,
                    &mut cpu,
                    &mut EffectProcessorControl::uncancelled(),
                )
                .unwrap();
            let source = upload(&context, &pixels, width, height);
            let scratch = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.mask-deformation.parity"),
                });
            let output = executor
                .record_mask_deformation(
                    &context.device,
                    &mut encoder,
                    &source,
                    &scratch[0],
                    &field,
                )
                .unwrap();
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            assert!(gpu.iter().flatten().all(|channel| channel.is_finite()));
            let max = cpu
                .iter()
                .zip(&gpu)
                .flat_map(|(a, b)| a.iter().zip(b).map(|(a, b)| (a - b).abs()))
                .fold(0.0_f32, f32::max);
            eprintln!("mask deformation {width}x{height} Float32 max absolute error = {max:.9e}");
            assert!(max <= 1e-4);
            let notch = ((height * 3 / 4) * width + width * 2 / 3) as usize;
            assert_eq!(gpu[notch], pixels[notch]);
            assert_ne!(cpu, pixels);
        }
    }

    #[test]
    fn gpu_grid_warp_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU grid warp parity test: no GPU adapter available");
            return;
        };
        let cases = [
            (13_u32, 11_u32, 7_u32, 7_u32, 1_u32, "default"),
            (13_u32, 11_u32, 31_u32, 31_u32, 10_u32, "extreme"),
            (16_u32, 9_u32, 3_u32, 9_u32, 5_u32, "asymmetric"),
        ];
        for (width, height, columns, rows, quality, label) in cases {
            let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
            for y in 0..height as usize {
                for x in 0..width as usize {
                    let value = 0.05 * (x + 2 * y) as f32;
                    pixels[y * width as usize + x] = [value, 0.45 - value * 0.3, value * 1.6, 1.0];
                }
            }
            pixels[24] = [0.0, 0.0, 0.0, 0.0];
            let grade = mondrian_effects::GridWarpGrade::new(columns, rows, quality)
                .expect("grid warp grade");
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::grid_warp_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.grid-warp-encoder"),
                });
            let (params, extra) = grade.gpu_controls(width as usize, height as usize);
            let output = executor
                .record_grid_warp(
                    &context.device,
                    &mut encoder,
                    params,
                    extra,
                    &source,
                    &destination[0],
                    width,
                    height,
                )
                .expect("recorded grid warp");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (pixel_index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "grid warp {label} pixel {pixel_index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }

        // One pass needs exactly one scratch raster.
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(&context, &vec![[0.0_f32; 4]; 13 * 11], 13, 11);
        let none = scratch(&context, 13, 11, 0);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.grid-warp-geometry-encoder"),
        });
        let grade = mondrian_effects::GridWarpGrade::new(7, 7, 1).expect("valid grid warp grade");
        let error = executor
            .record(
                &context.device,
                &mut encoder,
                &mondrian_effects::EffectGpuSpatialPass::GridWarp { grade },
                &source,
                &none,
                13,
                11,
            )
            .expect_err("a missing scratch texture cannot run the grid warp");
        assert!(
            matches!(
                error,
                EffectSpatialGpuError::UnsupportedPass("grid_warp_scratch_geometry")
            ),
            "unexpected error: {error:?}"
        );
    }
    #[test]
    fn gpu_wire_removal_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU wire removal parity test: no GPU adapter available");
            return;
        };
        let width = 15_u32;
        let height = 11_u32;
        let cases = [
            (
                "both",
                [7.5_f32, 5.5],
                [7.5, 1.5],
                mondrian_effects::RemovalStyle::Both,
                2.0_f32,
                0.5_f32,
                0.25_f32,
            ),
            (
                "left",
                [4.5, 5.5],
                [10.5, 5.5],
                mondrian_effects::RemovalStyle::Left,
                2.0,
                0.0,
                0.0,
            ),
            (
                "right",
                [4.5, 5.5],
                [10.5, 5.5],
                mondrian_effects::RemovalStyle::Right,
                3.0,
                1.0,
                0.5,
            ),
            (
                "cross",
                [7.5, 2.5],
                [7.5, 8.5],
                mondrian_effects::RemovalStyle::Cross,
                3.0,
                0.3,
                0.75,
            ),
        ];
        for (label, point_a, point_b, style, thickness, slope, mirror_blend) in cases {
            let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
            for y in 0..height as usize {
                for x in 0..width as usize {
                    let value = 0.04 * (x + 2 * y) as f32;
                    pixels[y * width as usize + x] = [value, 0.5 - value * 0.4, value * 1.5, 1.0];
                }
            }
            pixels[24] = [0.0, 0.0, 0.0, 0.0];
            let grade = mondrian_effects::WireRemovalGrade::new(
                point_a,
                point_b,
                style,
                thickness,
                slope,
                mirror_blend,
                0,
            )
            .expect("wire removal grade");
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::wire_removal_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.wire-removal-encoder"),
                });
            let (params, extra) = grade.gpu_controls();
            let output = executor
                .record_wire_removal(
                    &context.device,
                    &mut encoder,
                    params,
                    extra,
                    &source,
                    &destination[0],
                    width,
                    height,
                )
                .expect("recorded wire removal");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (pixel_index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "wire removal {label} pixel {pixel_index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }

        // One pass needs exactly one scratch raster.
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(
            &context,
            &vec![[0.0_f32; 4]; (width * height) as usize],
            width,
            height,
        );
        let none = scratch(&context, width, height, 0);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.wire-removal-geometry-encoder"),
        });
        let grade = mondrian_effects::WireRemovalGrade::new(
            [7.5, 5.5],
            [7.5, 1.5],
            mondrian_effects::RemovalStyle::Both,
            2.0,
            0.5,
            0.25,
            0,
        )
        .expect("valid wire removal grade");
        let error = executor
            .record(
                &context.device,
                &mut encoder,
                &mondrian_effects::EffectGpuSpatialPass::WireRemoval { grade },
                &source,
                &none,
                width,
                height,
            )
            .expect_err("a missing scratch texture cannot run wire removal");
        assert!(
            matches!(error, EffectSpatialGpuError::EmptyFrame),
            "unexpected error: {error:?}"
        );
    }
    #[test]
    fn gpu_selective_color_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU selective colour parity test: no GPU adapter available");
            return;
        };
        // Frame one: one block per colour family plus a transparent pixel, so the
        // hue tents, the chroma gate, and the alpha passthrough all run.
        let blocks = [
            [1.0_f32, 0.0, 0.0, 1.0],
            [1.0, 0.5, 0.0, 1.0],
            [0.5, 0.5, 0.5, 1.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0, 1.0],
            [0.4, 0.2, 0.9, 0.0],
        ];
        let block_frame: Vec<[f32; 4]> = blocks.into_iter().cycle().take(20).collect();
        let block_grade =
            mondrian_effects::SelectiveColorGrade::new(1, 1, [0.0; 4], [[50.0, 0.0, 0.0, 0.0]; 9])
                .expect("valid reds relative selective colour grade");

        // Frame two: a gradient with a fully transparent row and a yellow shift
        // authored in absolute mode, so the additive ink path runs.
        let mut gradient_frame = Vec::new();
        for y in 0..3 {
            for x in 0..7 {
                let coverage = if y == 2 { 0.0 } else { 1.0 };
                gradient_frame.push([
                    x as f32 / 6.0,
                    y as f32 / 2.0,
                    1.0 - x as f32 / 6.0,
                    coverage,
                ]);
            }
        }
        let mut blue_deltas = [[0.0_f32; 4]; 9];
        blue_deltas[4] = [0.0, 0.0, -40.0, 0.0];
        let gradient_grade =
            mondrian_effects::SelectiveColorGrade::new(2, 5, [0.0; 4], blue_deltas)
                .expect("valid blues absolute selective colour grade");

        // Frame three: out-of-range samples plus a near-neutral highlight and a
        // near-neutral clip, so the tone ranges and the unclamped CMYK round trip
        // are both compared. The single output clamp is what keeps them finite.
        let mut hdr_frame = Vec::new();
        for index in 0..16 {
            let x = index % 4;
            let y = index / 4;
            hdr_frame.push([1.5 + 0.1 * x as f32, -0.2 - 0.05 * y as f32, 0.5, 1.0]);
        }
        hdr_frame[14] = [1.55, 1.552, 1.548, 1.0];
        hdr_frame[15] = [-0.20, -0.19, -0.21, 1.0];
        let mut neutral_deltas = [[0.0_f32; 4]; 9];
        neutral_deltas[7] = [0.0, 0.0, 0.0, 100.0];
        let hdr_grade = mondrian_effects::SelectiveColorGrade::new(1, 8, [0.0; 4], neutral_deltas)
            .expect("valid neutrals relative selective colour grade");

        let cases = [
            ("blocks", 5_u32, 4_u32, block_frame, block_grade),
            ("gradient", 7, 3, gradient_frame, gradient_grade),
            ("hdr", 4, 4, hdr_frame, hdr_grade),
        ];
        for (label, width, height, pixels, grade) in cases {
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::selective_color_frame_f32(
                &mut cpu, &grade
            ));

            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.selective-color-encoder"),
                });
            let output = executor
                .record_selective_color(
                    &context.device,
                    &mut encoder,
                    grade,
                    &source,
                    &destination[0],
                    width,
                    height,
                )
                .expect("recorded selective colour");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (pixel_index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    // The shader mirrors the kernel statement for statement; the
                    // only divergence left is fused multiply-add selection inside
                    // the adapter's float units, so 1e-4 absolute covers the ink
                    // round trip without hiding a formula change.
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "selective colour {label} pixel {pixel_index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }

        // One pass needs exactly one scratch raster.
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(&context, &vec![[0.0_f32; 4]; 20], 5, 4);
        let none = scratch(&context, 5, 4, 0);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.selective-color-geometry-encoder"),
        });
        let error = executor
            .record(
                &context.device,
                &mut encoder,
                &mondrian_effects::EffectGpuSpatialPass::SelectiveColor { grade: block_grade },
                &source,
                &none,
                5,
                4,
            )
            .expect_err("a missing scratch texture cannot run selective colour");
        assert!(
            matches!(error, EffectSpatialGpuError::EmptyFrame),
            "unexpected error: {error:?}"
        );
    }
    #[test]
    fn gpu_stroke_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU stroke parity test: no GPU adapter available");
            return;
        };
        // Frame one: a hard-edged rectangle matte, so every ray direction finds a
        // crossing and the band wraps the whole contour.
        let mut rectangle = Vec::new();
        for y in 0..6_u32 {
            for x in 0..8_u32 {
                let inside = (1..=6).contains(&x) && (1..=4).contains(&y);
                rectangle.push([0.3, 0.6, 0.9, if inside { 1.0 } else { 0.0 }]);
            }
        }
        let rectangle_grade = mondrian_effects::StrokeGrade::new(
            mondrian_effects::StrokePaintStyle::OnOriginal,
            [1.0, 0.25, 0.0],
            2.0,
            0.75,
            0.8,
        )
        .expect("valid rectangle stroke grade");

        // Frame two: an analytic half plane with a four pixel linear ramp, the
        // fixture the kernel distance tests use, painted on transparent.
        let mut ramp = Vec::new();
        for _ in 0..13 {
            for x in 0..17_u32 {
                let alpha = (0.5 + (8.0 - x as f32) / 4.0).clamp(0.0, 1.0);
                ramp.push([0.9, 0.2, 0.1, alpha]);
            }
        }
        let ramp_grade = mondrian_effects::StrokeGrade::new(
            mondrian_effects::StrokePaintStyle::OnTransparent,
            [0.2, 0.9, 0.3],
            5.0,
            0.0,
            1.0,
        )
        .expect("valid ramp stroke grade");

        // Frame three: an oblique triangle, so the diagonal rays and the
        // eight-percent direction quantisation both run, revealing the source.
        let mut triangle = Vec::new();
        for y in 0..9_u32 {
            for x in 0..32_u32 {
                let inside = x as i32 >= 2 * y as i32 + 2 && x as i32 <= 22 - y as i32;
                triangle.push([
                    0.1 + 0.02 * x as f32,
                    0.5,
                    0.8 - 0.02 * y as f32,
                    if inside { 1.0 } else { 0.0 },
                ]);
            }
        }
        let triangle_grade = mondrian_effects::StrokeGrade::new(
            mondrian_effects::StrokePaintStyle::RevealOriginal,
            [1.0, 1.0, 1.0],
            3.0,
            0.5,
            0.9,
        )
        .expect("valid triangle stroke grade");

        let cases = [
            ("rectangle", 8_u32, 6_u32, rectangle, rectangle_grade),
            ("ramp", 17, 13, ramp, ramp_grade),
            ("triangle", 32, 9, triangle, triangle_grade),
        ];
        for (label, width, height, pixels, grade) in cases {
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::stroke_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                &grade,
            ));

            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.stroke-encoder"),
                });
            let output = executor
                .record_stroke(
                    &context.device,
                    &mut encoder,
                    grade,
                    &source,
                    &destination[0],
                    width,
                    height,
                )
                .expect("recorded stroke");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (pixel_index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    // The shader mirrors the kernel statement for statement; the
                    // only divergence left is fused multiply-add selection inside
                    // the adapter's float units, so 1e-4 absolute covers the band
                    // composite without hiding a formula change.
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "stroke {label} pixel {pixel_index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }

        // A fully transparent frame has no half-coverage contour, so all three
        // paint styles must return it bit for bit.
        let transparent = vec![[0.0_f32; 4]; 9 * 7];
        for style in mondrian_effects::StrokePaintStyle::ALL {
            let grade = mondrian_effects::StrokeGrade::new(style, [1.0, 0.5, 0.25], 4.0, 0.75, 1.0)
                .expect("valid transparent stroke grade");
            let mut cpu = transparent.clone();
            assert!(mondrian_effects::stroke_frame_f32(&mut cpu, 9, 7, &grade));
            assert_eq!(
                cpu, transparent,
                "the CPU must leave a transparent frame alone"
            );
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &transparent, 9, 7);
            let destination = scratch(&context, 9, 7, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.stroke-transparent-encoder"),
                });
            let output = executor
                .record_stroke(
                    &context.device,
                    &mut encoder,
                    grade,
                    &source,
                    &destination[0],
                    9,
                    7,
                )
                .expect("recorded transparent stroke");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, 9, 7);
            assert_eq!(
                gpu, transparent,
                "the GPU must leave a transparent frame alone"
            );
        }

        // One pass needs exactly one scratch raster.
        let executor = EffectSpatialGpu::new(&context.device);
        let source = upload(&context, &vec![[0.0_f32; 4]; 20], 5, 4);
        let none = scratch(&context, 5, 4, 0);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.stroke-geometry-encoder"),
        });
        let error = executor
            .record(
                &context.device,
                &mut encoder,
                &mondrian_effects::EffectGpuSpatialPass::Stroke { grade: rectangle_grade },
                &source,
                &none,
                5,
                4,
            )
            .expect_err("a missing scratch texture cannot run a stroke");
        assert!(
            matches!(error, EffectSpatialGpuError::EmptyFrame),
            "unexpected error: {error:?}"
        );
    }
    #[test]
    fn gpu_roughen_edges_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU roughen edges parity test: no GPU adapter available");
            return;
        };
        let check = |label: &str,
                     pixels: &[[f32; 4]],
                     width: u32,
                     height: u32,
                     grade: mondrian_effects::RoughenEdgesGrade| {
            let mut cpu = pixels.to_vec();
            assert!(mondrian_effects::roughen_edges_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                &grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.roughen-edges-encoder"),
                });
            let (params, extra, extra1) = grade.gpu_controls();
            let output = executor
                .record_roughen_edges(
                    &context.device,
                    &mut encoder,
                    params,
                    extra,
                    grade.aces_controls(),
                    extra1,
                    &source,
                    &destination[0],
                    width,
                    height,
                )
                .expect("recorded roughen edges");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (pixel_index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "roughen edges {label} pixel {pixel_index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        };

        // A hard edged block grows outward by the authored border.
        let width = 6_u32;
        let height = 5_u32;
        let mut block = vec![[0.0_f32, 0.0, 0.0, 0.0]; (width * height) as usize];
        for y in 1..4 {
            for x in 1..4 {
                block[(y * width + x) as usize] = [0.25, 0.5, 0.75, 1.0];
            }
        }
        check(
            "block",
            &block,
            width,
            height,
            mondrian_effects::RoughenEdgesGrade::new(
                1,
                [0.6, 0.2, 0.0],
                2.0,
                1.0,
                0.0,
                100.0,
                0.0,
                [0.0, 0.0],
                2,
                0.0,
                false,
                1,
                0,
            )
            .expect("block roughen edges grade"),
        );

        // A soft alpha ramp exercises the fractal influence and the rusty tint.
        let width = 7_u32;
        let height = 4_u32;
        let mut ramp = vec![[0.0_f32, 0.0, 0.0, 0.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let alpha = ((x + y) as f32 / 9.0).clamp(0.0, 1.0);
                ramp[y * width as usize + x] = [0.4 * alpha, 0.2 * alpha, 0.1 * alpha, alpha];
            }
        }
        check(
            "ramp",
            &ramp,
            width,
            height,
            mondrian_effects::RoughenEdgesGrade::new(
                4,
                [0.6, 0.2, 0.0],
                3.0,
                1.4,
                0.5,
                100.0,
                20.0,
                [1.5, -2.0],
                3,
                1080.0,
                true,
                2,
                7,
            )
            .expect("ramp roughen edges grade"),
        );

        // A lone opaque pixel exercises the cutout threshold and the evolution.
        let width = 5_u32;
        let height = 5_u32;
        let mut dot = vec![[0.0_f32, 0.0, 0.0, 0.0]; (width * height) as usize];
        dot[(2 * width + 2) as usize] = [0.3, 0.4, 0.5, 1.0];
        check(
            "dot",
            &dot,
            width,
            height,
            mondrian_effects::RoughenEdgesGrade::new(
                7,
                [0.6, 0.2, 0.0],
                2.0,
                1.0,
                1.0,
                100.0,
                0.0,
                [0.0, 0.0],
                4,
                90.0,
                false,
                1,
                0,
            )
            .expect("dot roughen edges grade"),
        );

        // One pass needs exactly one scratch raster.
        let executor = EffectSpatialGpu::new(&context.device);
        let width = 6_u32;
        let height = 5_u32;
        let source = upload(
            &context,
            &vec![[0.0_f32; 4]; (width * height) as usize],
            width,
            height,
        );
        let none = scratch(&context, width, height, 0);
        let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.effect-spatial.roughen-edges-geometry-encoder"),
        });
        let grade = mondrian_effects::RoughenEdgesGrade::new(
            1,
            [0.6, 0.2, 0.0],
            2.0,
            1.0,
            0.0,
            100.0,
            0.0,
            [0.0, 0.0],
            2,
            0.0,
            false,
            1,
            0,
        )
        .expect("valid roughen edges grade");
        let error = executor
            .record(
                &context.device,
                &mut encoder,
                &mondrian_effects::EffectGpuSpatialPass::RoughenEdges { grade },
                &source,
                &none,
                width,
                height,
            )
            .expect_err("a missing scratch texture cannot run roughen edges");
        assert!(
            matches!(error, EffectSpatialGpuError::EmptyFrame),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn gpu_twirl_matches_the_cpu_kernel() {
        let context = block_on(crate::GpuContext::new()).expect("GPU required for twirl");
        let width = 13_u32;
        let height = 11_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.05 * (x + 2 * y) as f32;
                pixels[y * width as usize + x] = [value, 0.45 - value * 0.3, value * 1.6, 1.0];
            }
        }
        pixels[30] = [0.0, 0.0, 0.0, 0.0];
        pixels[61] = [2.5, -0.75, 1.25, 0.5];
        for (angle, radius, centre) in [
            (90.0_f32, 100.0_f32, [6.0_f32, 5.0_f32]),
            (-125.0, 60.0, [3.5, 7.25]),
            (30.0, 20.0, [-2.0, 1.0]),
        ] {
            let grade =
                mondrian_effects::TwirlGrade::new(angle, radius, centre).expect("twirl grade");
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::twirl_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.twirl-encoder"),
                });
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &EffectGpuSpatialPass::Twirl { grade },
                    &source,
                    &destination,
                    width,
                    height,
                )
                .expect("recorded twirl");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            assert_eq!(gpu.len(), cpu.len());
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "angle {angle} radius {radius} pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }
    #[test]
    fn gpu_offset_matches_the_cpu_kernel() {
        let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
            .expect("GPU required for offset");
        let executor = EffectSpatialGpu::new(&context.device);
        let width = 9_u32;
        let height = 7_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.07 * (x * 2 + y) as f32;
                pixels[y * width as usize + x] = [value, 0.35 - value * 0.4, value * 1.4, 1.0];
            }
        }
        pixels[20] = [0.0, 0.0, 0.0, 0.0];
        pixels[41] = [2.5, -0.75, 1.25, 0.5];
        pixels[48] = [8., -2., 0., 0.];
        pixels[49] = [2.5, -0.75, 1.25, 1e-12];
        for (shift, blend) in [
            ([3.0_f32, -2.0_f32], 0.0_f32),
            ([0.5, 1.5], 0.35),
            ([-11.25, 4.75], 0.8),
            ([1_000_000. - 0.0625, -1_000_000. + 0.1875], 0.0625),
            ([0.00000001, -0.00000001], 0.),
            ([-9., 7.], 0.375),
            ([2., -3.], 1.),
        ] {
            let grade = mondrian_effects::OffsetGrade::new(shift, blend).expect("offset grade");
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::offset_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.offset-encoder"),
                });
            let pass = EffectGpuSpatialPass::Offset { grade };
            assert_eq!(EffectSpatialGpu::texture_pass_count(&pass), Ok(0));
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &pass,
                    &source,
                    &destination,
                    width,
                    height,
                )
                .expect("recorded offset");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "shift {shift:?} blend {blend} pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }
    #[test]
    fn gpu_convolution_matches_the_cpu_kernel() {
        let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
            .expect("GPU required for convolution");
        let executor = EffectSpatialGpu::new(&context.device);
        let width = 8_u32;
        let height = 6_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.06 * (x * 2 + y) as f32;
                pixels[y * width as usize + x] = [value, 0.4 - value * 0.5, value * 1.5, 1.0];
            }
        }
        pixels[17] = [0.0, 0.0, 0.0, 0.0];
        pixels[30] = [2.5, -0.75, 1.25, 0.5];
        pixels[19] = [2.5, -4., 9., 0.];
        pixels[20] = [-1., 0.125, 2., 1e-12];
        for (kernel, absolute_values, blend) in [
            (
                [0.0_f32, -1.0, 0.0, -1.0, 5.0, -1.0, 0.0, -1.0, 0.0],
                false,
                0.0_f32,
            ),
            ([1.0_f32 / 9.0; 9], true, 0.35),
            (
                [0.0_f32, 1.0, -1.0, 2.0, -2.0, 1.0, -1.0, 0.5, 0.25],
                true,
                0.75,
            ),
            ([0., 0., 0., 0., 1., 0., 0., 0., 0.], false, 0.),
            ([100.; 9], true, 1.),
            ([0., 0., 0., 100., -100., 0., 0., 0., 0.], false, 0.),
            ([0., 0., 0., 0.64, -0.64, 0., 0., 0., 0.], true, 0.125),
        ] {
            let grade = mondrian_effects::ConvolutionGrade::new(kernel, absolute_values, blend)
                .expect("convolution grade");
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::convolution_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.convolution-encoder"),
                });
            let pass = EffectGpuSpatialPass::Convolution { grade };
            assert_eq!(EffectSpatialGpu::texture_pass_count(&pass).unwrap(), 0);
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &pass,
                    &source,
                    &destination,
                    width,
                    height,
                )
                .expect("recorded convolution");
            assert_eq!(output, destination[0]);
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            assert_eq!(gpu.len(), cpu.len());
            let mut peak = 0.0_f32;
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    peak = peak.max(difference);
                    assert!(
                        difference <= 1.0e-4,
                        "kernel {kernel:?} pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
            eprintln!("convolution raw {grade:?}: {peak:e}");
        }
    }

    #[test]
    fn gpu_radial_blur_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU radial blur parity test: no GPU adapter available");
            return;
        };
        let width = 9_u32;
        let height = 7_u32;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = 0.08 * (x + y) as f32;
                pixels[y * width as usize + x] = [value, value * 0.5 + 0.1, 0.6 - value, 1.0];
            }
        }
        pixels[20] = [0.0, 0.0, 0.0, 0.0];
        for mode in [
            mondrian_effects::RadialBlurMode::Spin,
            mondrian_effects::RadialBlurMode::Zoom,
        ] {
            let grade = mondrian_effects::RadialBlurGrade::new(250.0, [3.5, 3.0], mode, true, 11)
                .expect("radial blur grade");
            let mut cpu = pixels.clone();
            assert!(mondrian_effects::radial_blur_frame_f32(
                &mut cpu,
                width as usize,
                height as usize,
                grade,
            ));
            let executor = EffectSpatialGpu::new(&context.device);
            let source = upload(&context, &pixels, width, height);
            let destination = scratch(&context, width, height, 1);
            let mut encoder =
                context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mondrian.effect-spatial.radial-blur-encoder"),
                });
            let output = executor
                .record(
                    &context.device,
                    &mut encoder,
                    &EffectGpuSpatialPass::RadialBlur { grade },
                    &source,
                    &destination,
                    width,
                    height,
                )
                .expect("recorded radial blur");
            context.queue.submit(Some(encoder.finish()));
            let gpu = readback(&context, &output, width, height);
            for (index, (cpu_pixel, gpu_pixel)) in cpu.iter().zip(gpu.iter()).enumerate() {
                for channel in 0..4 {
                    let difference = (cpu_pixel[channel] - gpu_pixel[channel]).abs();
                    assert!(
                        difference <= 1.0e-4,
                        "mode {mode:?} pixel {index} channel {channel}: cpu {cpu_pixel:?} gpu {gpu_pixel:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn directional_blur_rejects_invalid_parameters_before_allocating() {
        let pass =
            EffectGpuSpatialPass::DirectionalBlur { length: 1001.0, direction_degrees: 30.0 };
        assert_eq!(
            EffectSpatialGpu::texture_pass_count(&pass),
            Err(EffectSpatialGpuError::UnsupportedPass("directional_blur"))
        );
    }

    #[test]
    fn box_kernel_normalization_matches_the_authored_weight_sum() {
        let kernel = BoxKernel::new(4.5);
        assert_eq!(kernel.whole_radius(), 4);
        assert!((kernel.fraction() - 0.5).abs() <= f32::EPSILON);
        assert!((kernel.normalization() - 10.0).abs() <= 1.0e-6);
    }

    /// Compare the recorded GPU box blur against the CPU kernel at the sizes
    /// and radii that decide whether the GPU path is worth routing to.
    ///
    /// Run with `cargo test -p mondrian-renderer --lib report_spatial_gpu_throughput
    /// -- --nocapture`. Numbers are wall-clock including upload and readback for
    /// the GPU case, so they are an upper bound for a production loop that keeps
    /// frames resident.
    #[test]
    fn report_spatial_gpu_throughput() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU spatial throughput report: no GPU adapter available");
            return;
        };
        for (width, height) in [(1280_u32, 720_u32), (1920, 1080), (3840, 2160)] {
            let pixels = vec![[0.2_f32, 0.4, 0.6, 1.0]; (width * height) as usize];
            for radius in [8.0_f32, 50.0, 128.5, 30000.0] {
                let mut cpu_pixels = pixels.clone();
                let cpu_start = std::time::Instant::now();
                assert!(box_blur::box_blur_frame_f32(
                    &mut cpu_pixels,
                    width as usize,
                    height as usize,
                    radius,
                    1,
                    BoxBlurDirection::HorizontalAndVertical,
                    true,
                ));
                let cpu_elapsed = cpu_start.elapsed();
                let gpu_start = std::time::Instant::now();
                let _ = run_box_blur_on_gpu(
                    &context,
                    &pixels,
                    width,
                    height,
                    radius,
                    1,
                    BoxBlurDirection::HorizontalAndVertical,
                    true,
                );
                let gpu_elapsed = gpu_start.elapsed();
                eprintln!(
                    "box blur {width}x{height} r={radius}: cpu {:.1} ms, gpu(incl. upload+readback) {:.1} ms",
                    cpu_elapsed.as_secs_f64() * 1000.0,
                    gpu_elapsed.as_secs_f64() * 1000.0,
                );
            }
        }
    }

    #[test]
    fn box_blur_fractional_radius_matches_the_cpu_kernel() {
        let Ok(context) = block_on(crate::GpuContext::new()) else {
            eprintln!("skipping GPU fractional box blur test: no GPU adapter available");
            return;
        };
        let width = 5_u32;
        let height = 1_u32;
        let source = vec![
            [0.0_f32, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
            [0.0, 0.0, 0.0, 1.0],
            [0.0, 0.5, 0.0, 1.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let mut expected = source.clone();
        assert!(box_blur::box_blur_frame_f32(
            &mut expected,
            width as usize,
            height as usize,
            1.5,
            1,
            BoxBlurDirection::Horizontal,
            true,
        ));
        let actual = run_box_blur_on_gpu(
            &context,
            &source,
            width,
            height,
            1.5,
            1,
            BoxBlurDirection::Horizontal,
            true,
        );
        for (index, (expected, actual)) in expected.iter().zip(actual.iter()).enumerate() {
            for component in 0..4 {
                assert!(
                    (expected[component] - actual[component]).abs() <= 1.0e-4,
                    "pixel {index} component {component}: CPU {} vs GPU {}",
                    expected[component],
                    actual[component]
                );
            }
        }
    }
}
