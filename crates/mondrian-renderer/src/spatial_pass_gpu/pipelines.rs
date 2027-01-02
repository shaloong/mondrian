//! Device-owned spatial pipelines. A compositor which never records spatial
//! work creates no spatial shader modules, layouts or render pipelines.
//! Each entry and its dependencies are initialized once, including concurrent
//! first use. The graph and pass scheduler own semantics and scratch space.

use super::{
    blanking_fill_shader_source, spatial_composite_shader_source, BezierWarpUniform,
    SelectiveColorUniform, StrokeUniform, SPATIAL_BEZIER_WARP_SHADER, SPATIAL_EFFECT_SHADER,
    SPATIAL_FRACTAL_NOISE_SHADER, SPATIAL_SELECTIVE_COLOR_SHADER, SPATIAL_STROKE_SHADER,
};
use std::sync::OnceLock;

#[derive(Clone, Copy)]
struct Recipe {
    shader: Shader,
    layout: Layout,
    label: &'static str,
    fragment: &'static str,
}

// A closed set keeps device residency bounded without hashing labels on every draw.
// Discriminants are local array indices. They never enter cache or project identity.
macro_rules! slots {
    ($name:ident { $($id:ident),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
        pub(super) enum $name { $($id,)+ }
        impl $name {
            const ALL: &'static [Self] = &[$(Self::$id,)+];
        }
    };
}

slots!(Shader {
    Spatial,
    Composite,
    BlankingFill,
    Fractal,
    VrConverter,
    GamutLimiter,
    SelectiveColor,
    Stroke,
    BezierWarp
});
slots!(Layout {
    Primary,
    Composite,
    PictureInPicture,
    GamutLimiter,
    SelectiveColor,
    Stroke,
    BezierWarp
});

macro_rules! kernels {
    ($($kernel:ident => ($shader:ident, $layout:ident, $label:literal, $fragment:literal),)+) => {
        slots!(Kernel { $($kernel,)+ });
        impl Kernel {
            const fn recipe(self) -> Recipe {
                match self {
                    $(Self::$kernel => Recipe {
                        shader: Shader::$shader,
                        layout: Layout::$layout,
                        label: concat!("mondrian.effect-spatial.", $label),
                        fragment: $fragment,
                    },)+
                }
            }
        }
    };
}

// Multiple shaders may use the same entry point name or share a binding
// layout. Picture-in-picture alone uses the composite module's fourth binding.
kernels! {
    BoxBlur => (Spatial, Primary, "box-blur", "fs_box_blur"),
    FindEdges => (Spatial, Primary, "find-edges", "fs_find_edges"),
    Bevel => (Spatial, Primary, "bevel", "fs_bevel"),
    Emboss => (Spatial, Primary, "emboss", "fs_emboss"),
    ColorEmboss => (Spatial, Primary, "color-emboss", "fs_color_emboss"),
    Convolution => (Spatial, Primary, "convolution", "fs_convolution"),
    Offset => (Spatial, Primary, "offset", "fs_offset"),
    VrConverter => (VrConverter, Primary, "vr_converter", "fs_vr_converter"),
    VrRotateSphere => (Spatial, Primary, "vr_rotate_sphere", "fs_vr_rotate_sphere"),
    VrSphereToPlane => (Spatial, Primary, "vr_sphere_to_plane", "fs_vr_sphere_to_plane"),
    VrProject2D => (Spatial, Primary, "vr_project_2d", "fs_vr_project_2d"),
    Dent => (Spatial, Primary, "dent", "fs_dent"),
    Warp => (Spatial, Primary, "warp", "fs_warp"),
    GridWarp => (Spatial, Primary, "grid-warp", "fs_grid_warp"),
    WireRemoval => (Spatial, Primary, "wire-removal", "fs_wire_removal"),
    RoughenEdges => (Spatial, Primary, "roughen-edges", "fs_roughen_edges"),
    CropZoom => (Spatial, Primary, "crop-zoom", "fs_crop_zoom"),
    ChromaticAberrationRemoval => (Spatial, Primary, "chromatic-aberration-removal", "fs_chromatic_aberration_removal"),
    Deinterlace => (Spatial, Primary, "deinterlace", "fs_deinterlace"),
    Watercolor => (Spatial, Primary, "watercolor", "fs_watercolor"),
    Highlight => (Spatial, Primary, "highlight", "fs_highlight"),
    RadialShadow => (Spatial, Primary, "radial-shadow", "fs_radial_shadow"),
    ZoomBlur => (Spatial, Primary, "zoom-blur", "fs_zoom_blur"),
    PageTurn => (Spatial, Primary, "page-turn", "fs_page_turn"),
    AbstractionHorizontal => (Spatial, Primary, "abstraction_horizontal", "fs_abstraction_horizontal"),
    AbstractionVertical => (Spatial, Primary, "abstraction_vertical", "fs_abstraction_vertical"),
    Abstraction => (Spatial, Primary, "abstraction", "fs_abstraction"),
    CartoonHorizontal => (Spatial, Primary, "cartoon_horizontal", "fs_cartoon_horizontal"),
    CartoonVertical => (Spatial, Primary, "cartoon_vertical", "fs_cartoon_vertical"),
    FilmLookHorizontal => (Spatial, Primary, "film-look-horizontal", "fs_film_look_horizontal"),
    FilmLookVertical => (Spatial, Primary, "film-look-vertical", "fs_film_look_vertical"),
    Basic3D => (Spatial, Primary, "basic-3d", "fs_basic_3d"),
    CameraView => (Spatial, Primary, "camera-view", "fs_camera_view"),
    Flip => (Spatial, Primary, "flip", "fs_flip"),
    Transform => (Spatial, Primary, "transform", "fs_transform"),
    TurbulentDisplace => (Spatial, Primary, "turbulent-displace", "fs_turbulent_displace"),
    LinearColorKey => (Spatial, Primary, "linear_color_key", "fs_linear_color_key"),
    ColorOffset => (Spatial, Primary, "color_offset", "fs_color_offset"),
    GrowBounds => (Spatial, Primary, "grow-bounds", "fs_grow_bounds"),
    Cartoon => (Composite, Composite, "cartoon", "fs_cartoon"),
    FilmLook => (Composite, Composite, "film-look", "fs_film_look"),
    PictureInPicture => (Composite, PictureInPicture, "picture-in-picture", "fs_picture_in_picture"),
    Deband => (Composite, Composite, "deband", "fs_deband"),
    UnsharpMask => (Composite, Composite, "unsharp-mask", "fs_unsharp_mask"),
    GlowExtract => (Spatial, Primary, "glow-extract", "fs_glow_extract"),
    GlowComposite => (Composite, Composite, "glow-composite", "fs_glow_composite"),
    ScreenKeyerKey => (Spatial, Primary, "screen-keyer-key", "fs_screen_keyer_key"),
    ScreenKeyerErode => (Spatial, Primary, "screen-keyer-erode", "fs_screen_keyer_erode"),
    ScreenKeyerComposite => (Composite, Composite, "screen-keyer-composite", "fs_screen_keyer_composite"),
    MatteRefineCleanup => (Spatial, Primary, "matte-refine-cleanup", "fs_matte_refine_cleanup"),
    MatteRefineSmooth => (Spatial, Primary, "matte-refine-smooth", "fs_matte_refine_smooth"),
    MatteRefineFeather => (Spatial, Primary, "matte-refine-feather", "fs_matte_refine_feather"),
    MatteRefineComposite => (Composite, Composite, "matte-refine-composite", "fs_matte_refine_composite"),
    ChokerComposite => (Composite, Composite, "choker-composite", "fs_choker_composite"),
    KeyCleanerComposite => (Composite, Composite, "key-cleaner-composite", "fs_key_cleaner_composite"),
    SmartBlur => (Composite, Composite, "smart-blur", "fs_smart_blur"),
    SpatialGrain => (Spatial, Primary, "grain", "fs_spatial_grain"),
    Minimax => (Spatial, Primary, "minimax", "fs_minimax"),
    ChannelBlur => (Spatial, Primary, "channel-blur", "fs_channel_blur"),
    Median => (Spatial, Primary, "median", "fs_median"),
    DustScratches => (Spatial, Primary, "dust-scratches", "fs_dust_scratches"),
    FractalNoise => (Fractal, Primary, "fractal-noise", "fs_fractal_noise"),
    GamutLimiter => (GamutLimiter, GamutLimiter, "gamut-limiter", "fs_gamut_limiter"),
    SelectiveColor => (SelectiveColor, SelectiveColor, "selective-color", "fs_selective_color"),
    Stroke => (Stroke, Stroke, "stroke", "fs_stroke"),
    BezierWarp => (BezierWarp, BezierWarp, "bezier-warp", "fs_bezier_warp"),
    CornerPin => (Spatial, Primary, "corner-pin", "fs_corner_pin"),
    StabilizationWarp => (Spatial, Primary, "stabilization-warp", "fs_stabilization_warp"),
    BlankingFillHorizontal => (BlankingFill, Composite, "blanking-fill-horizontal", "fs_horizontal"),
    BlankingFillVertical => (BlankingFill, Composite, "blanking-fill-vertical", "fs_vertical"),
    BlankingFillWarp => (BlankingFill, Composite, "blanking-fill-warp", "fs_warp"),
    FillMatte => (Composite, Composite, "fill-matte", "fs_fill_matte"),
    ChannelCombinerLayer => (Composite, Composite, "channel-combiner-layer", "fs_channel_combiner_layer"),
    SetMatte => (Composite, Composite, "set-matte", "fs_set_matte"),
    DisplacementMap => (Composite, Composite, "displacement-map", "fs_displacement_map"),
    TemporalBlend => (Composite, Composite, "temporal-blend", "fs_temporal_blend"),
    DifferenceMatteHorizontal => (Composite, Composite, "difference-matte-horizontal", "fs_difference_matte_h"),
    DifferenceMatte => (Composite, Composite, "difference-matte", "fs_difference_matte"),
    Blend => (Composite, Composite, "blend", "fs_blend"),
    CompoundArithmetic => (Composite, Composite, "compound-arithmetic", "fs_compound_arithmetic"),
    CompoundBlur => (Composite, Composite, "compound-blur", "fs_compound_blur"),
    Calculations => (Composite, Composite, "calculations", "fs_calculations"),
    SetChannels => (Composite, Composite, "set-channels", "fs_set_channels"),
    AnaglyphStereo => (Composite, Composite, "anaglyph-stereo", "fs_anaglyph_stereo"),
    Texturize => (Composite, Composite, "texturize", "fs_texturize"),
    InnerOuterKeyMatte => (Composite, Composite, "inner-outer-key-matte", "fs_inner_outer_matte"),
    InnerOuterKeyChokeHorizontal => (Composite, Composite, "inner-outer-key-choke-horizontal", "fs_inner_outer_choke_h"),
    InnerOuterKeyChokeVertical => (Composite, Composite, "inner-outer-key-choke-vertical", "fs_inner_outer_choke_v"),
    InnerOuterKeyFeatherHorizontal => (Composite, Composite, "inner-outer-key-feather-horizontal", "fs_inner_outer_feather_h"),
    InnerOuterKeyFeather => (Composite, Composite, "inner-outer-key-feather", "fs_inner_outer_feather_v"),
    InnerOuterKeyComposite => (Composite, Composite, "inner-outer-key-composite", "fs_inner_outer_composite"),
}

impl Shader {
    fn source(self) -> std::borrow::Cow<'static, str> {
        match self {
            Self::Spatial => SPATIAL_EFFECT_SHADER.into(),
            Self::Composite => spatial_composite_shader_source().into(),
            Self::BlankingFill => blanking_fill_shader_source().into(),
            Self::Fractal => SPATIAL_FRACTAL_NOISE_SHADER.into(),
            Self::VrConverter => concat!(
                include_str!("rounded_f32.wgsl"),
                include_str!("vr_sampling.wgsl"),
                include_str!("vr_converter.wgsl"),
            )
            .into(),
            Self::GamutLimiter => concat!(
                include_str!("../float_pair.wgsl"),
                include_str!("../hdr_transfer.wgsl"),
                include_str!("gamut_limiter.wgsl"),
            )
            .into(),
            Self::SelectiveColor => SPATIAL_SELECTIVE_COLOR_SHADER.into(),
            Self::Stroke => SPATIAL_STROKE_SHADER.into(),
            Self::BezierWarp => SPATIAL_BEZIER_WARP_SHADER.into(),
        }
    }
}

struct Bindings {
    group: wgpu::BindGroupLayout,
    pipeline: wgpu::PipelineLayout,
}

fn texture(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn uniform(binding: u32, minimum: usize) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: wgpu::BufferSize::new(minimum as u64),
        },
        count: None,
    }
}

impl Layout {
    fn create(self, device: &wgpu::Device) -> Bindings {
        let label = format!("mondrian.effect-spatial.{self:?}");
        let create = |entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(&label),
                entries,
            })
        };
        let group = match self {
            Self::Composite => create(&[texture(0), texture(1), uniform(2, 0)]),
            Self::PictureInPicture => {
                create(&[texture(0), texture(1), uniform(2, 0), uniform(3, 0)])
            }
            Self::Primary => create(&[texture(0), uniform(1, 0)]),
            Self::GamutLimiter => create(&[
                texture(0),
                uniform(1, size_of::<super::GamutLimiterUniform>()),
            ]),
            Self::SelectiveColor => {
                create(&[texture(0), uniform(1, size_of::<SelectiveColorUniform>())])
            }
            Self::Stroke => create(&[texture(0), uniform(1, size_of::<StrokeUniform>())]),
            Self::BezierWarp => create(&[texture(0), uniform(1, size_of::<BezierWarpUniform>())]),
        };
        let pipeline = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(&label),
            bind_group_layouts: &[Some(&group)],
            immediate_size: 0,
        });
        Bindings { group, pipeline }
    }
}

pub(super) struct Pipelines {
    device: wgpu::Device,
    modules: [OnceLock<wgpu::ShaderModule>; Shader::ALL.len()],
    layouts: [OnceLock<Bindings>; Layout::ALL.len()],
    kernels: [OnceLock<wgpu::RenderPipeline>; Kernel::ALL.len()],
}

impl Pipelines {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        Self {
            device: device.clone(),
            modules: [const { OnceLock::new() }; Shader::ALL.len()],
            layouts: [const { OnceLock::new() }; Layout::ALL.len()],
            kernels: [const { OnceLock::new() }; Kernel::ALL.len()],
        }
    }

    fn resolve(&self, kernel: Kernel) -> (&wgpu::RenderPipeline, &wgpu::BindGroupLayout) {
        let recipe = kernel.recipe();
        let layout =
            self.layouts[recipe.layout as usize].get_or_init(|| recipe.layout.create(&self.device));
        let pipeline = self.kernels[kernel as usize].get_or_init(|| {
            let module = self.modules[recipe.shader as usize].get_or_init(|| {
                self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some(&format!("mondrian.effect-spatial.{:?}", recipe.shader)),
                    source: wgpu::ShaderSource::Wgsl(recipe.shader.source()),
                })
            });
            self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(recipe.label),
                layout: Some(&layout.pipeline),
                vertex: wgpu::VertexState {
                    module,
                    entry_point: Some("vs_main"),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module,
                    entry_point: Some(recipe.fragment),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba32Float,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        });
        (pipeline, &layout.group)
    }

    pub(super) fn draw(
        &self,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        kernel: Kernel,
        output: &wgpu::TextureView,
        entries: &[wgpu::BindGroupEntry<'_>],
    ) {
        let group = self.bind(kernel, entries);
        self.draw_bound(encoder, kernel, output, &group);
    }

    pub(super) fn bind(
        &self,
        kernel: Kernel,
        entries: &[wgpu::BindGroupEntry<'_>],
    ) -> wgpu::BindGroup {
        let (_, layout) = self.resolve(kernel);
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(kernel.recipe().label),
            layout,
            entries,
        })
    }

    pub(super) fn draw_bound(
        &self,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        kernel: Kernel,
        output: &wgpu::TextureView,
        group: &wgpu::BindGroup,
    ) {
        let (pipeline, _) = self.resolve(kernel);
        let label = Some(kernel.recipe().label);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: output,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, group, &[]);
        pass.draw(0..4, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_spatial_recipe_selects_a_unique_valid_fragment() {
        let mut labels = HashSet::new();
        let mut entries = HashSet::new();
        for &shader in Shader::ALL {
            let source = shader.source();
            let module = naga::front::wgsl::parse_str(&source).expect("parse spatial shader");
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .expect("validate spatial shader");
            let has = |name: &str, stage| {
                module.entry_points.iter().any(|e| e.name == name && e.stage == stage)
            };
            assert!(has("vs_main", naga::ShaderStage::Vertex));
            for recipe in Kernel::ALL.iter().map(|k| k.recipe()).filter(|r| r.shader == shader) {
                assert!(labels.insert(recipe.label), "duplicate {}", recipe.label);
                assert!(
                    entries.insert((shader, recipe.fragment)),
                    "duplicate {}",
                    recipe.fragment
                );
                assert!(
                    has(recipe.fragment, naga::ShaderStage::Fragment),
                    "{}",
                    recipe.label
                );
            }
        }
        assert_eq!(entries.len(), Kernel::ALL.len());
    }

    #[test]
    fn spatial_pipelines_are_lazy_shared_and_validate_on_the_device() {
        let context = pollster::block_on(crate::GpuContext::new()).expect("spatial GPU adapter");
        let bank = Pipelines::new(&context.device);
        assert!(bank.modules.iter().all(|v| v.get().is_none()));
        assert!(bank.layouts.iter().all(|v| v.get().is_none()));
        assert!(bank.kernels.iter().all(|v| v.get().is_none()));
        let (blur, group) = bank.resolve(Kernel::BoxBlur);
        assert!(std::ptr::eq(blur, bank.resolve(Kernel::BoxBlur).0));
        assert!(std::ptr::eq(group, bank.resolve(Kernel::FindEdges).1));
        assert_eq!(bank.kernels.iter().filter(|v| v.get().is_some()).count(), 2);
        assert_eq!(bank.modules.iter().filter(|v| v.get().is_some()).count(), 1);
        assert_eq!(bank.layouts.iter().filter(|v| v.get().is_some()).count(), 1);
        for &kernel in Kernel::ALL {
            bank.resolve(kernel);
        }
        assert!(bank.modules.iter().all(|v| v.get().is_some()));
        assert!(bank.layouts.iter().all(|v| v.get().is_some()));
        assert!(bank.kernels.iter().all(|v| v.get().is_some()));
    }
}
