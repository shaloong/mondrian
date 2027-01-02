//! Ordered GPU execution pipeline for a compiled effect graph.
//!
//! The fused point path ([`crate::gpu_plan::CompiledEffectGpuPlan`]) can only
//! run kernels that read a single pixel. Spatial kernels read a neighbourhood,
//! so they cannot share that fragment pass. This module lowers a graph into an
//! ordered list of stages instead:
//!
//! * adjacent point kernels become one [`EffectGpuStage::PointOps`] stage (the
//!   renderer still executes it as one fused pass, up to
//!   [`MAX_FUSED_GPU_EFFECT_OPS`]),
//! * a spatial kernel becomes an [`EffectGpuStage::Spatial`] stage that the
//!   renderer runs as its own multi-pass compute job, and
//! * kernels after the spatial stage start a fresh point stage.
//!
//! Graph order is therefore preserved exactly, and two spatial kernels with
//! point kernels in between still fuse into the minimum number of passes for
//! the given graph. The plan never reorders stages: correctness first, fusing
//! second.

use std::sync::Arc;

use crate::effect::{EffectColorDomain, EffectRenderOp};
use crate::execution_contract::{EffectProcessingBackend, EffectWorkingPrecision};
use crate::gpu_plan::{
    lower_point_op, merge_processing_domain, node_kind_name, EffectGpuPlanBlocker,
    EffectGpuPointOp, MAX_FUSED_GPU_EFFECT_OPS,
};
use crate::graph::{CompiledEffectGraph, EffectGraphNodeId, EffectGraphNodeKind};
use crate::{BoxBlurDirection, EffectExecutionModes};

/// One spatial kernel the renderer can execute as a multi-pass compute job.
///
/// The variants carry exactly the CPU kernel's authored parameters, so the GPU
/// and CPU paths evaluate the same math for the same graph.
#[derive(Debug, Clone, PartialEq)]
pub enum EffectGpuSpatialPass {
    /// A scene-linear selection, optional AlphaMask feather and same-source Add or preview.
    KeyMatte {
        /// Predicate with the original validated key parameters.
        producer: crate::GpuMatteSelection,
        /// The exact matte blur from the graph, if any.
        feather: Option<crate::box_blur::MatteFeatherKernel>,
        /// Invert the matte immediately before applying it.
        invert: bool,
    },
    /// Fixed radius, three fractional blur iterations per axis.
    Sharpen {
        /// Validated dimensionless gain.
        grade: crate::SharpenGrade,
    },
    /// Gaussian difference sharpening with a per-channel dead zone.
    UnsharpMask {
        /// Dimensionless amplification of the difference.
        gain: f32,
        /// Radius of the blur in source pixels.
        radius: f32,
        /// Absolute per-channel difference dead zone.
        threshold: f32,
    },
    /// Three-way grading with an optional spatially refined secondary mask.
    ThreeWayColor {
        /// Shared, validated wheel controls and working-space luminance.
        grade: Arc<crate::ThreeWayColorGrade>,
    },
    /// Radial dispersion followed by separable Gaussian blur and vignette.
    PrismBlur {
        /// Validated optical controls.
        grade: crate::PrismBlurGrade,
    },
    /// Horizontal legacy channel shift, with coverage from each sampled pair.
    ChromaticAberration {
        /// Maximum shift in units of five pixels.
        amount: f32,
    },
    /// Three separable variance-matched windows per active axis.
    GaussianBlur {
        /// Validated controls for both default and directional graphs.
        grade: crate::GaussianBlurGrade,
    },
    /// Separable box blur; `iterations` passes per blurred axis.
    BoxBlur {
        /// Fractional blur radius in pixels.
        radius: f32,
        /// Passes applied along each blurred axis.
        iterations: u32,
        /// Which axes are blurred.
        direction: BoxBlurDirection,
        /// Whether out-of-frame samples repeat the edge pixel.
        repeat_edge_pixels: bool,
    },
    /// Directional (linear motion) blur.
    DirectionalBlur {
        /// Length of the blur streak in pixels.
        length: f32,
        /// Compass direction of the streak in degrees.
        direction_degrees: f32,
    },
    /// Edge magnitude from a Sobel operator.
    FindEdges {
        /// Authored edge parameters.
        grade: crate::FindEdgesGrade,
    },
    /// Directional luminance relief.
    Emboss {
        /// Authored relief parameters.
        grade: crate::EmbossGrade,
    },
    /// Per-channel directional relief.
    ColorEmboss {
        /// Authored relief parameters.
        grade: crate::ColorEmbossGrade,
    },
    /// Spin or zoom radial blur.
    RadialBlur {
        /// Authored radial blur parameters.
        grade: crate::RadialBlurGrade,
    },
    /// Wrapping translation.
    Offset {
        /// Authored offset parameters.
        grade: crate::OffsetGrade,
    },
    /// Radial twist around a centre.
    Twirl {
        /// Authored twirl parameters.
        grade: crate::TwirlGrade,
    },
    /// Spherical lens remap.
    Spherize {
        /// Authored spherize parameters.
        grade: crate::SpherizeGrade,
    },
    /// Lens-shaped magnification around a centre.
    Magnify {
        /// Authored magnify parameters.
        grade: crate::MagnifyGrade,
    },
    /// Circular dent or bulge remap.
    Dent {
        /// Authored dent parameters.
        grade: crate::DentGrade,
    },
    /// Arc bend with separable along-axis and across-axis distortion.
    Warp {
        /// Authored warp parameters.
        grade: crate::WarpGrade,
    },
    /// Checkerboard cell-corner displacement.
    GridWarp {
        /// Authored grid warp parameters.
        grade: crate::GridWarpGrade,
    },
    /// Coons-patch bezier remap.
    BezierWarp {
        /// Authored bezier warp control points and quality.
        grade: crate::BezierWarpGrade,
    },
    /// Eye-preserving projection onto an independently sized grid.
    VrConverter {
        /// Projection, packing, camera and output controls.
        grade: crate::VrConverterGrade,
    },
    /// Virtual-reality equirectangular sphere rotation.
    VrRotateSphere {
        /// Authored tilt, pan, roll and projection controls.
        grade: crate::VrRotateSphereGrade,
    },
    /// Virtual-reality equirectangular sphere to perspective plane.
    VrSphereToPlane {
        /// Authored field of view, projection tilt and direction switch.
        grade: crate::VrSphereToPlaneGrade,
    },
    /// Virtual-reality flat card projected onto an equirectangular sphere.
    VrProject2D {
        /// Authored card scale, poses, disparity and feather.
        grade: crate::VrProject2DGrade,
    },
    /// Parallel displacement clone across an authored line.
    WireRemoval {
        /// Authored wire removal line and controls.
        grade: crate::WireRemovalGrade,
    },
    /// Oriented repair band. Frame Offset accepts only a frozen stage value.
    SimpleWireRemoval {
        /// Band, sampling, and coverage controls.
        grade: crate::SimpleWireRemovalGrade,
    },
    /// Fractal growth of the opaque silhouette.
    RoughenEdges {
        /// Authored roughen edges parameters.
        grade: crate::RoughenEdgesGrade,
    },
    /// Arbitrary three by three convolution.
    Convolution {
        /// Authored convolution parameters.
        grade: crate::ConvolutionGrade,
    },
    /// Scale the retained rectangle to the stage extent.
    CropZoom { grade: crate::CropGrade },
    /// Angular mirror reflection.
    Mirror {
        /// Authored mirror parameters.
        grade: crate::MirrorGrade,
    },
    /// Cartesian to polar conversion and its inverse.
    PolarCoordinates {
        /// Authored conversion parameters.
        grade: crate::PolarCoordinatesGrade,
    },
    /// Four procedural radial fields evaluated at the actual raster size.
    Plasma {
        /// Validated circle geometry, profiles and phase controls.
        controls: Box<crate::plasma::PlasmaGpuControls>,
        /// Actual image sampling, bound when materializing the pipeline.
        sampling: Option<mondrian_core::ImageSampling>,
    },
    /// Tapered elliptical magnification.
    Bulge {
        /// The authored bulge controls.
        grade: crate::BulgeGrade,
    },
    Split {
        /// The authored split controls.
        grade: crate::SplitGrade,
    },
    /// Reduce the sample window once, then fill the output.
    EyedropperFill {
        /// The authored point, window, statistic and coverage controls.
        grade: crate::EyedropperFillGrade,
    },
    LinearColorKey {
        /// The authored key controls.
        grade: crate::LinearColorKeyGrade,
    },
    LensDistortion {
        /// Resolved authoring state for this stage.
        grade: crate::LensDistortionGrade,
    },
    Flip {
        /// Authored flip axis, mirror centre, and blend weight.
        grade: crate::FlipGrade,
    },
    Ripple {
        /// Authored centre, radius, wave shape, and folded phase.
        grade: crate::RippleGrade,
    },
    WaveWarp {
        /// Authored wave shape, geometry, pin, quality, and folded phase.
        grade: crate::WaveWarpGrade,
    },
    Transform {
        /// Authored anchor, position, scale, skew, rotation, and sampling.
        grade: crate::TransformGrade,
    },
    StabilizationWarp {
        /// Extent-independent inverse map frozen for this author time.
        warp: crate::stabilization::StabilizationSampling,
    },
    CornerPin {
        /// Authored destination quad in normalized frame coordinates.
        grade: crate::CornerPinGrade,
    },
    TurbulentDisplace {
        /// Authored fractal-noise displacement parameters.
        grade: crate::TurbulentDisplaceGrade,
    },
    Deband {
        /// Authored edge threshold, blur radius, and dither amplitude.
        grade: crate::DebandGrade,
    },
    Glow {
        /// Authored threshold, blur radius, blend operation, and colour pair.
        grade: crate::GlowGrade,
    },
    FractalNoise {
        /// Authored fractal shape, noise interpolation, domain, and compositing.
        grade: crate::FractalNoiseGrade,
    },
    ScreenKeyer {
        /// Authored screen colour, matte remap, despill, and matte morphology.
        grade: crate::ScreenKeyerGrade,
    },
    MatteRefine {
        /// Authored matte cleanup, smoothing, morphology, feather, and views.
        grade: crate::MatteRefineGrade,
    },
    Choker {
        /// Authored alpha erosion (positive) or dilation (negative) radius.
        grade: crate::ChokerGrade,
    },
    Minimax {
        /// Authored radius, operation, channel selection, and direction.
        grade: crate::MinimaxGrade,
    },
    LensFlare {
        /// Authored flare parameters.
        grade: crate::LensFlareGrade,
    },
    /// Integrated primary grading, secondary keying and vignette.
    IntegratedColor {
        /// Validated author controls and working-space coefficients.
        grade: Arc<crate::IntegratedColorGrade>,
    },
    /// Complete-frame luma statistics and local shadow/highlight recovery.
    ShadowHighlight {
        /// Working-space controls at the exact output time.
        grade: crate::ShadowHighlightGrade,
    },
    /// Frame-seeded lattice with one or three independent noise fields.
    FilmGrain {
        /// Frozen time, stock and grain controls.
        grade: Arc<crate::FilmGrainGrade>,
        /// Integer origin of the input allocation, resolved by the chain driver.
        origin: [i32; 2],
    },
    ColorOffset {
        /// Authored channel phases and overflow mode.
        grade: crate::ColorOffsetGrade,
    },
    ChannelBlur {
        /// Authored per-channel amounts, edge behaviour, and direction.
        grade: crate::ChannelBlurGrade,
    },
    Median {
        /// Authored window radius and the alpha toggle.
        grade: crate::MedianGrade,
    },
    /// Pixel-local limiter with four ordered primary conversions.
    GamutLimiter {
        /// Frozen transfer function, working space and limiting gamut.
        grade: Arc<crate::GamutLimiterGrade>,
    },
    SelectiveColor {
        /// Authored colour range, method, and the folded CMYK delta table.
        grade: crate::SelectiveColorGrade,
    },
    Stroke {
        /// Authored paint style, ink, brush profile, and opacity.
        grade: crate::StrokeGrade,
    },
    DustScratches {
        /// Authored window radius, repair threshold and the alpha toggle.
        grade: crate::DustScratchesGrade,
    },
    KeyCleaner {
        /// Authored edge radius, chatter fraction, alpha contrast and strength.
        grade: crate::KeyCleanerGrade,
    },
    /// Coverage-weighted bilateral compute grid.
    BilateralBlur {
        /// Validated grid controls.
        grade: crate::BilateralBlurGrade,
    },
    SmartBlur {
        /// Authored radius, threshold and the output mode.
        grade: crate::SmartBlurGrade,
    },
    /// Edge-gated spatial grain attenuation on the actual raster grid.
    SpatialGrain {
        /// Frozen RGB noise and shaping coefficients.
        grade: crate::grain_spatial::GrainSpatialGrade,
    },
    /// Rebuild the odd rows from the retained even-row neighbours.
    Deinterlace {
        /// Authored softness, which selects the vertical tap count.
        grade: crate::DeinterlaceGrade,
    },
    /// Guide-gated diffusion over a square window.
    Watercolor {
        /// Authored guide channel and smoothness.
        grade: crate::WatercolorGrade,
    },
    /// Pre-blur, quantise and optionally draw edges over the frame.
    Abstraction {
        /// Authored blur, quantisation and edge controls.
        grade: crate::AbstractionGrade,
    },
    /// Posterise flat shades and optionally ink the shade boundaries.
    Cartoon {
        /// Authored shade detail, edge ink and render mode controls.
        grade: crate::CartoonGrade,
    },
    /// One film stock's cast, contrast, grain, halation, and fade.
    FilmLook {
        /// Authored stock, component amounts, tint, and frozen grain seed.
        grade: crate::FilmLookGrade,
    },
    /// Radial smear that pulls each pixel towards an authored centre.
    ZoomBlur {
        /// Authored centre, sweep length, tap distribution, and borders.
        grade: crate::ZoomBlurGrade,
    },
    /// Page lifted along a fold line and rolled over the cylinder.
    PageTurn {
        /// Authored fold, cylinder, light, render mode, and paper.
        grade: crate::PageTurnGrade,
    },
    /// Radial correction around the green reference channel.
    ChromaticAberrationRemoval {
        /// Authored amounts, edge scale, and normalized centre.
        grade: crate::ChromaticAberrationRemovalGrade,
        /// Uniform sample density relative to the original correction grid.
        render_scale: f32,
    },
    /// A frame-aligned grid of sharp samples or coverage-weighted block means.
    Mosaic { grade: crate::MosaicGrade },
    /// A repeated or mirrored field with independent row and column maps.
    MotionTile { grade: crate::MotionTileGrade },
    /// Reflect angular sectors around the authored centre.
    Kaleidoscope { grade: crate::KaleidoscopeGrade },
    /// Deterministic source-over copies with independent per-pixel bearings.
    Scatter { grade: crate::ScatterGrade },
    /// Directional coverage samples with deterministic jitter on two axes.
    BrushStrokes { grade: crate::BrushStrokesGrade },
    /// Straight-color relief from a 3x3 coverage gradient.
    Bevel { grade: crate::BevelGrade },
    /// An offset coverage mask softened by three pairs of box filters.
    DropShadow { grade: crate::DropShadowGrade },
    /// Offset shadow cast from the layer along rays from a light source.
    RadialShadow {
        /// Authored light, distance, softness, and render controls.
        grade: crate::RadialShadowGrade,
    },
    /// Ray-marched highlight streak along an authored direction.
    Highlight {
        /// Authored threshold, streak geometry and merge controls.
        grade: crate::HighlightGrade,
    },
    /// One perspective remap with optional specular lighting.
    Basic3D {
        /// Validated camera and lighting controls.
        grade: crate::Basic3DGrade,
    },
    /// One orbital camera projection with a straight-alpha fill outside the source.
    CameraView {
        /// Validated camera and fill controls.
        grade: crate::CameraViewGrade,
    },
    /// Crop and fill inside the input grid, with optional background blur.
    BlankingFill {
        /// Validated geometry and appearance.
        grade: crate::BlankingFillGrade,
    },
    /// Preserve the source texels in a larger transparent raster.
    GrowBounds {
        /// Checked padding on each side.
        grade: crate::GrowBoundsGrade,
    },
    /// Fill composited through an independently sampled alpha matte.
    FillMatte {
        /// Authored feather, inversion, RGB and opacity.
        grade: crate::FillGrade,
        /// Exact reconstruction and boundary behavior of the second edge.
        sampling: crate::AuxiliarySampling,
        /// Host slot for a linear chain. A graph dispatcher supplies its own value.
        external_slot: Option<u32>,
    },
    /// Read selected channels from an independent raster into the primary.
    ChannelCombinerLayer {
        /// Channel transfer and output controls shared with the point pass.
        grade: crate::ChannelCombinerGrade,
        /// Reconstruction and boundary behavior of the second edge.
        sampling: crate::AuxiliarySampling,
        /// Host slot for a linear chain, or a graph-local input if absent.
        external_slot: Option<u32>,
    },
    /// Change primary coverage using a channel from this stage or a second raster.
    SetMatte {
        /// Channel extraction and coverage composition.
        grade: crate::SetMatteGrade,
        /// Sampling for a separate matte, or none for the primary raster.
        sampling: Option<crate::AuxiliarySampling>,
        /// Host slot for a bound matte, or none for a graph-local value.
        external_slot: Option<u32>,
        /// Write a separate AlphaMask on the primary grid.
        output_matte: bool,
    },
    /// Remap the primary raster from a separately sampled picture.
    DisplacementMap {
        /// Validated fixed-grid displacement controls.
        grade: crate::DisplacementMapGrade,
        /// Reconstruction and boundary behavior of the map.
        sampling: crate::AuxiliarySampling,
        /// Host slot for a linear chain, or a graph-local input if absent.
        external_slot: Option<u32>,
    },
    /// Key the frame against a separately sampled reference picture.
    DifferenceMatte {
        /// Authored layer slot, size mode, tolerance, softness and blur.
        grade: crate::DifferenceMatteGrade,
        /// Reconstruction and boundary behavior of the reference picture.
        sampling: crate::AuxiliarySampling,
        /// Presence marker for the bound reference raster.
        auxiliary: Option<crate::AuxiliarySampling>,
        /// Host slot for a linear chain, or a graph-local input if absent.
        external_slot: Option<u32>,
    },
    /// Composite the frame with a separately sampled layer picture.
    Blend {
        /// Authored layer slot, mode, mix with the original and size mode.
        grade: crate::BlendGrade,
        /// Reconstruction and boundary behavior of the layer picture.
        sampling: crate::AuxiliarySampling,
        /// Host slot for a linear chain, or a graph-local input if absent.
        external_slot: Option<u32>,
    },
    /// Run one compound operator on the frame and a separately sampled layer.
    CompoundArithmetic {
        /// Authored layer slot, operator, channels, overflow, fit and mix.
        grade: crate::CompoundArithmeticGrade,
        /// Reconstruction and boundary behavior of the layer picture.
        sampling: crate::AuxiliarySampling,
        /// Presence marker for the bound layer raster.
        auxiliary: Option<crate::AuxiliarySampling>,
        /// Host slot for a linear chain, or a graph-local input if absent.
        external_slot: Option<u32>,
    },
    /// Combine channels with an independently sampled reference layer.
    Calculations {
        grade: crate::CalculationsGrade,
        sampling: crate::AuxiliarySampling,
        external_slot: Option<u32>,
    },
    /// Copy one channel from an independently sampled visual source.
    SetChannels {
        grade: crate::SetChannelsGrade,
        sampling: crate::AuxiliarySampling,
        external_slot: Option<u32>,
        require_same_extent: bool,
    },
    /// Combine a primary view and a right auxiliary view into an anaglyph or stereo layout.
    AnaglyphStereo {
        grade: crate::AnaglyphStereoGrade,
        sampling: crate::AuxiliarySampling,
        external_slot: Option<u32>,
    },
    /// Blur the frame with a separately sampled picture as the per-pixel radius.
    CompoundBlur {
        /// Authored layer slot, maximum radius, size mode and invert flag.
        grade: crate::CompoundBlurGrade,
        /// Reconstruction and boundary behavior of the blur map.
        sampling: crate::AuxiliarySampling,
        /// Presence marker for the bound blur map raster.
        auxiliary: Option<crate::AuxiliarySampling>,
        /// Host slot for a linear chain, or a graph-local input if absent.
        external_slot: Option<u32>,
    },
    /// Light the frame with a separately sampled picture as the height map.
    Texturize {
        /// Authored layer slot, light direction, contrast and placement.
        grade: crate::TexturizeGrade,
        /// Reconstruction and boundary behavior of the height map.
        sampling: crate::AuxiliarySampling,
        /// Presence marker for the bound height map raster.
        auxiliary: Option<crate::AuxiliarySampling>,
        /// Host slot for a linear chain, or a graph-local input if absent.
        external_slot: Option<u32>,
    },
    /// Resample a framed, rotated, filled and shadowed window over the frame.
    PictureInPicture {
        /// Authored window geometry, content fit, border, fill and shadow.
        grade: crate::PictureInPictureGrade,
    },
    /// Key the frame against a colour sampled at an authored point.
    InnerOuterKey {
        /// The nine authored controls.
        grade: crate::InnerOuterKeyGrade,
    },
    /// Resolve row-ordered moving source fragments in the actual pixel grid.
    PixelBurst {
        /// Validated motion, geometry and evaluation time.
        grade: crate::PixelBurstGrade,
    },
    /// Composite the frozen live particle set on the actual source grid.
    ParticleSystem {
        /// Birth-ordered particles in normalized and physical coordinates.
        particles: Arc<[crate::particle_system::Particle]>,
        /// Frozen paths for the CPU and device distance queries.
        paths: Option<Arc<crate::particle_system::WavePaths>>,
        /// Compositing at the requested author time.
        blend: crate::particle_system::ParticleBlend,
        /// A required picture slot for textured ellipses. Absent on procedural kernels.
        texture: Option<u32>,
        /// Proven sampling of the actual input grid.
        sampling: Option<mondrian_core::ImageSampling>,
    },
    /// Rasterize the authored dashed paths in order on the actual input grid.
    ContourLightsPath {
        /// Validated dash and ink settings.
        grade: Arc<crate::ContourLightsGrade>,
        /// Enabled native paths in author order, prior to flattening.
        masks: Arc<[crate::MaskShape]>,
    },
    /// One inverse map applied to an associated working-space snapshot.
    MotionWarp {
        /// Validated source window, rolling motion or surface mesh.
        grade: Arc<crate::MotionWarpGrade>,
    },
    /// Draw the measured points and their continuous histories.
    PointTrails {
        /// Source-normalized marker segments, frozen at this instant.
        grade: Arc<crate::PointTrailsGrade>,
        /// Actual raster sampling supplied by the host.
        sampling: Option<mondrian_core::ImageSampling>,
    },
    /// Draw the sampled native Clip mask paths with a pixel-local analytic brush.
    MaskPathStroke {
        /// Immutable, ordered author-time paths and paint controls.
        geometry: Arc<crate::MaskPathStrokeGeometry>,
        /// Proven sampling of the actual input grid.
        sampling: Option<mondrian_core::ImageSampling>,
    },
    /// Remap a source picture inside an evaluated mask boundary.
    Smear {
        /// Geometry and controls resolved for the current graph evaluation.
        grade: Arc<crate::mask_deformation::MaskDeformation>,
        /// Proven sampling of the source grid selected by the host.
        sampling: Option<mondrian_core::ImageSampling>,
    },
    /// Reshape the evaluated source contour toward the destination contour.
    Reshape {
        /// Geometry and correspondence resolved for this graph evaluation.
        grade: Arc<crate::mask_deformation::MaskDeformation>,
        /// Proven sampling of the source grid selected by the host.
        sampling: Option<mondrian_core::ImageSampling>,
    },
    /// Enlarge a raster using the shared, centered Float32 pyramid.
    DetailPreservingUpscale {
        /// Scale and reconstruction controls.
        grade: crate::DetailPreservingUpscaleGrade,
    },
    /// Source-local blur along a scalar field, with an optional independent map.
    VectorBlur {
        grade: crate::VectorBlurGrade,
        sampling: Option<mondrian_core::ImageSampling>,
        auxiliary: Option<crate::AuxiliarySampling>,
        external_slot: Option<u32>,
    },
    /// Source-local Glass with an optional independently registered height map.
    Glass {
        grade: crate::GlassGrade,
        lighting: Option<Arc<crate::GlassSceneLighting>>,
        projection: Option<crate::GlassProjection>,
        sampling: Option<mondrian_core::ImageSampling>,
        auxiliary: Option<crate::AuxiliarySampling>,
        external_slot: Option<u32>,
    },
    /// Multiple source pictures recorded into disjoint rectangles of one output.
    VideoCollage {
        grade: crate::VideoCollageGrade,
        slots: Arc<[Option<u32>]>,
        sampling: Option<mondrian_core::ImageSampling>,
    },
    /// Scene-linear light integration on an extracted emitter pyramid.
    LightRays {
        grade: Arc<crate::LightRaysGrade>,
        sampling: Option<mondrian_core::ImageSampling>,
    },
    /// Build a bounded bolt from the current Alpha raster and draw its light field.
    AdvancedLightning {
        grade: Arc<crate::advanced_lightning::AdvancedLightningGrade>,
        sampling: Option<mondrian_core::ImageSampling>,
    },
    /// Original camera rays and positive Z, independent of the working RGB.
    AmbientOcclusion {
        grade: crate::ambient_occlusion::AmbientOcclusionGrade,
        external_slot: Option<u32>,
    },
    /// Visualize a typed original-media channel on the primary grid.
    ChannelExtract {
        grade: crate::data_plane::ChannelExtractGrade,
        external_slot: Option<u32>,
    },
    /// Combine and reshape the selected original ID coverage.
    MultiIdMatte {
        grade: crate::data_plane::multi_id::MultiIdMatteGrade,
        external_slot: Option<u32>,
    },
    /// Select coverage from an original-media data plane.
    DataMatte {
        grade: crate::data_plane::DataMatteGrade,
        external_slot: Option<u32>,
    },
    /// Depth-dependent aperture on the original camera grid.
    FieldDepth {
        grade: crate::field_depth::FieldDepthGrade,
        external_slot: Option<u32>,
    },
    /// Shaped lens gather over associated-color mips with an optional focus map.
    CameraLensBlur {
        grade: Arc<crate::CameraLensBlurGrade>,
        sampling: Option<mondrian_core::ImageSampling>,
        auxiliary: Option<crate::AuxiliarySampling>,
        external_slot: Option<u32>,
    },
    /// Transform camera rays into a complete angular environment.
    EnvironmentMap {
        grade: Arc<crate::environment_map::EnvironmentMapGrade>,
        sampling: Option<mondrian_core::ImageSampling>,
        auxiliary: Option<crate::AuxiliarySampling>,
        external_slot: Option<u32>,
    },
    /// Project a curved surface with optional reflections.
    SurfaceMap {
        grade: Arc<crate::surface_map::SurfaceMapGrade>,
        sampling: Option<mondrian_core::ImageSampling>,
        auxiliary: Option<crate::AuxiliarySampling>,
        external_slot: Option<u32>,
    },
    /// Relight with five lights and optional height from a second raster.
    LightingEffects {
        grade: Arc<crate::lighting_effects::LightingGrade>,
        sampling: Option<mondrian_core::ImageSampling>,
        auxiliary: Option<crate::AuxiliarySampling>,
        external_slot: Option<u32>,
    },
    /// Draw the stable author-order sequence of Paint strokes.
    Paint {
        grade: Arc<crate::paint::PaintFrame>,
        sampling: Option<mondrian_core::ImageSampling>,
    },
    /// Resample the actual raster using a sparse inverse displacement field.
    Liquify {
        grade: Arc<crate::liquify::LiquifyFrame>,
        sampling: Option<mondrian_core::ImageSampling>,
    },
    /// Repairs isolated pixels and explicit patches from the original raster.
    DeadPixelFixer {
        grade: Arc<crate::dead_pixel_fixer::DeadPixelGrade>,
        sampling: Option<mondrian_core::ImageSampling>,
    },
    /// Convert authored OCIO values and normalize the named output to working RGB.
    OcioColorSpaceTransform {
        /// Frozen named routes in ordinal pass order.
        route: Arc<crate::PreparedOcioColorSpaceTransform>,
    },
    /// Associated softening followed by optical and emulsion defects.
    FilmDamage {
        grade: Arc<crate::film_damage::FilmDamage>,
        sampling: Option<mondrian_core::ImageSampling>,
    },
    /// Global selection, connected region, mask shaping and straight-alpha fill.
    PaintBucket { grade: crate::PaintBucketGrade },
    /// Ordered textured disks projected from a source grid.
    SphereGrid { grade: crate::SphereGridGrade },
    /// Whole-frame histogram, cumulative distribution and tone mapping.
    Equalize { grade: crate::EqualizeGrade },
    /// Global levels with optional neutral midtones. Nonzero smoothing
    /// requires a frozen window and cannot enter the image-only recorder.
    AutoCorrect { grade: crate::AutoCorrectGrade },
    /// Full-grid water illumination with optional bottom, surface and sky.
    Caustics {
        grade: Arc<crate::CausticsGrade>,
        slots: Arc<[Option<u32>]>,
        sampling: Option<mondrian_core::ImageSampling>,
    },
    /// A complete per-pixel time selection, with map and result provenance.
    TimeDisplacement {
        slots: Arc<[Option<u32>]>,
        sampling: Option<mondrian_core::ImageSampling>,
    },
    /// Confidence-weighted local warp and an optional earlier image.
    StabilizationReprojection {
        grade: Arc<crate::stabilization::StabilizationReprojection>,
        slots: Arc<[Option<u32>]>,
    },
    /// Simulated field with optional live terrain.
    WaveWorld {
        grade: Arc<crate::wave_world::WaveWorldGrade>,
        slots: Arc<[Option<u32>]>,
    },
    /// Native depth and an optional, independently registered gradient.
    Fog3D {
        grade: crate::fog3d::Fog3DGrade,
        slots: Arc<[Option<u32>]>,
    },
    /// Ordered bubbles and three optional live pictures.
    Foam {
        grade: Arc<crate::FoamGrade>,
        slots: Arc<[Option<u32>]>,
        sampling: Option<mondrian_core::ImageSampling>,
    },
    /// Projected cards with optional back and two independent gradient images.
    CardField {
        grade: Arc<crate::CardFieldGrade>,
        slots: Arc<[Option<u32>]>,
        sampling: Option<mondrian_core::ImageSampling>,
    },
    /// Fractured solid with two maps and three face materials.
    Shatter {
        grade: Arc<crate::ShatterGrade>,
        slots: Arc<[Option<u32>]>,
        sampling: Option<mondrian_core::ImageSampling>,
    },
}

impl EffectGpuSpatialPass {
    /// Native non-color inputs cannot be sampled by ordinary image-map paths.
    pub fn data_plane(&self) -> Option<(crate::data_plane::DataPlaneOperation, Option<u32>)> {
        use crate::data_plane::DataPlaneOperation;
        match self {
            Self::MultiIdMatte { grade, external_slot } => {
                Some((DataPlaneOperation::MultiId(*grade), *external_slot))
            }
            Self::DataMatte { grade, external_slot } => {
                Some((DataPlaneOperation::Matte(*grade), *external_slot))
            }
            Self::ChannelExtract { grade, external_slot } => {
                Some((DataPlaneOperation::Extract(*grade), *external_slot))
            }
            Self::AmbientOcclusion { grade, external_slot } => {
                Some((DataPlaneOperation::Occlusion(*grade), *external_slot))
            }
            Self::FieldDepth { grade, external_slot } => {
                Some((DataPlaneOperation::FieldDepth(*grade), *external_slot))
            }
            _ => None,
        }
    }

    /// Checked raster geometry operation applied before this pass is recorded.
    pub fn raster_change(&self) -> crate::EffectRasterChange {
        use crate::EffectRasterChange::{Outset, Preserve};
        match *self {
            Self::DisplacementMap { grade, .. } => Outset(grade.output_outset()),
            Self::VrConverter { grade } => crate::EffectRasterChange::Regrid(grade.output_extent()),
            Self::GrowBounds { grade } => Outset(grade.output_outset()),
            Self::Magnify { grade } => grade.raster_change(),
            Self::DetailPreservingUpscale { grade } => {
                crate::EffectRasterChange::Upscale(grade.scale())
            }
            _ => Preserve,
        }
    }

    /// Static symmetric border, or zero for grid-dependent changes.
    pub fn output_outset(&self) -> [u32; 2] {
        match self.raster_change() {
            crate::EffectRasterChange::Outset(outset) => outset,
            crate::EffectRasterChange::Preserve
            | crate::EffectRasterChange::Magnify(_)
            | crate::EffectRasterChange::Upscale(_)
            | crate::EffectRasterChange::Regrid(_) => [0, 0],
        }
    }

    /// Auxiliary pass and its optional host slot, or no second texture.
    pub const fn auxiliary_slot(&self) -> Option<Option<u32>> {
        match *self {
            Self::SimpleWireRemoval { grade } if grade.style().uses_frame_offset() => Some(None),
            Self::FillMatte { external_slot, .. }
            | Self::ChannelCombinerLayer { external_slot, .. }
            | Self::SetMatte { sampling: Some(_), external_slot, .. }
            | Self::DisplacementMap { external_slot, .. }
            | Self::DifferenceMatte { external_slot, .. }
            | Self::Blend { external_slot, .. }
            | Self::CompoundArithmetic { external_slot, .. }
            | Self::Calculations { external_slot, .. }
            | Self::SetChannels { external_slot, .. }
            | Self::MultiIdMatte { external_slot, .. }
            | Self::DataMatte { external_slot, .. }
            | Self::ChannelExtract { external_slot, .. }
            | Self::AmbientOcclusion { external_slot, .. }
            | Self::FieldDepth { external_slot, .. }
            | Self::AnaglyphStereo { external_slot, .. }
            | Self::CompoundBlur { external_slot, .. }
            | Self::Texturize { external_slot, .. }
            | Self::Glass { auxiliary: Some(_), external_slot, .. }
            | Self::VectorBlur { auxiliary: Some(_), external_slot, .. }
            | Self::CameraLensBlur { auxiliary: Some(_), external_slot, .. }
            | Self::EnvironmentMap { auxiliary: Some(_), external_slot, .. }
            | Self::SurfaceMap { auxiliary: Some(_), external_slot, .. }
            | Self::LightingEffects { auxiliary: Some(_), external_slot, .. } => {
                Some(external_slot)
            }
            _ => None,
        }
    }

    /// All logical ports of a multi-source stage, including unbound ports.
    /// `Some` identifies the kernel even when no external images are bound.
    pub fn multi_source_slots(&self) -> Option<&[Option<u32>]> {
        match self {
            Self::ParticleSystem { texture: slot @ Some(_), .. } => {
                Some(std::slice::from_ref(slot))
            }
            Self::VideoCollage { slots, .. }
            | Self::Caustics { slots, .. }
            | Self::CardField { slots, .. }
            | Self::Shatter { slots, .. }
            | Self::Foam { slots, .. }
            | Self::TimeDisplacement { slots, .. }
            | Self::WaveWorld { slots, .. }
            | Self::StabilizationReprojection { slots, .. }
            | Self::Fog3D { slots, .. } => Some(slots),
            _ => None,
        }
    }

    /// Direct host slots in sampling order, including repeated references.
    pub fn external_slots(&self) -> impl Iterator<Item = u32> + '_ {
        let many = self.multi_source_slots().unwrap_or_default();
        self.auxiliary_slot()
            .flatten()
            .into_iter()
            .chain(many.iter().flatten().copied())
    }

    /// Stable name used by diagnostics and renderer dispatch.
    pub const fn name(&self) -> &'static str {
        match self {
            Self::KeyMatte { .. } => "key_matte",
            Self::Sharpen { .. } => "sharpen",
            Self::UnsharpMask { .. } => "unsharp_mask",
            Self::ThreeWayColor { .. } => "three_way_color",
            Self::PrismBlur { .. } => "prism_blur",
            Self::ChromaticAberration { .. } => "chromatic_aberration",
            Self::GaussianBlur { .. } => "gaussian_blur",
            Self::BoxBlur { .. } => "box_blur",
            Self::DirectionalBlur { .. } => "directional_blur",
            Self::FindEdges { .. } => "find_edges",
            Self::Emboss { .. } => "emboss",
            Self::ColorEmboss { .. } => "color_emboss",
            Self::RadialBlur { .. } => "radial_blur",
            Self::Offset { .. } => "offset",
            Self::Twirl { .. } => "twirl",
            Self::Spherize { .. } => "spherize",
            Self::Magnify { .. } => "magnify",
            Self::Dent { .. } => "dent",
            Self::Warp { .. } => "warp",
            Self::GridWarp { .. } => "grid_warp",
            Self::BezierWarp { .. } => "bezier_warp",
            Self::VrConverter { .. } => "vr_converter",
            Self::VrRotateSphere { .. } => "vr_rotate_sphere",
            Self::VrSphereToPlane { .. } => "vr_sphere_to_plane",
            Self::VrProject2D { .. } => "vr_project_2d",
            Self::WireRemoval { .. } => "wire_removal",
            Self::SimpleWireRemoval { .. } => "simple_wire_removal",
            Self::RoughenEdges { .. } => "roughen_edges",
            Self::Convolution { .. } => "convolution",
            Self::CropZoom { .. } => "crop_zoom",
            Self::Mirror { .. } => "mirror",
            Self::PolarCoordinates { .. } => "polar_coordinates",
            Self::LensDistortion { .. } => "lens_distortion",
            Self::Flip { .. } => "flip",
            Self::Ripple { .. } => "ripple",
            Self::WaveWarp { .. } => "wave_warp",
            Self::Transform { .. } => "transform",
            Self::StabilizationWarp { .. } => "stabilization_warp",
            Self::CornerPin { .. } => "corner_pin",
            Self::TurbulentDisplace { .. } => "turbulent_displace",
            Self::Deband { .. } => "deband",
            Self::Glow { .. } => "glow",
            Self::FractalNoise { .. } => "fractal_noise",
            Self::ScreenKeyer { .. } => "screen_keyer",
            Self::MatteRefine { .. } => "matte_refine",
            Self::Choker { .. } => "choker",
            Self::Minimax { .. } => "minimax",
            Self::LensFlare { .. } => "lens_flare",
            Self::IntegratedColor { .. } => "integrated_color",
            Self::ShadowHighlight { .. } => "shadow_highlight",
            Self::FilmGrain { .. } => "film_grain",
            Self::Bulge { .. } => "bulge",
            Self::Plasma { .. } => "plasma",
            Self::Split { .. } => "split",
            Self::EyedropperFill { .. } => "eyedropper_fill",
            Self::LinearColorKey { .. } => "linear_color_key",
            Self::ColorOffset { .. } => "color_offset",
            Self::ChannelBlur { .. } => "channel_blur",
            Self::Median { .. } => "median",
            Self::GamutLimiter { .. } => "gamut_limiter",
            Self::SelectiveColor { .. } => "selective_color",
            Self::Stroke { .. } => "stroke",
            Self::DustScratches { .. } => "dust_scratches",
            Self::KeyCleaner { .. } => "key_cleaner",
            Self::SmartBlur { .. } => "smart_blur",
            Self::SpatialGrain { .. } => "spatial_grain",
            Self::Deinterlace { .. } => "deinterlace",
            Self::Watercolor { .. } => "watercolor",
            Self::Abstraction { .. } => "abstraction",
            Self::Cartoon { .. } => "cartoon",
            Self::Mosaic { .. } => "mosaic",
            Self::PaintBucket { .. } => "paint_bucket",
            Self::SphereGrid { .. } => "sphere_grid",
            Self::Equalize { .. } => "equalize",
            Self::AutoCorrect { .. } => "auto_correct",
            Self::MotionTile { .. } => "motion_tile",
            Self::Kaleidoscope { .. } => "kaleidoscope",
            Self::Scatter { .. } => "scatter",
            Self::BrushStrokes { .. } => "brush_strokes",
            Self::Bevel { .. } => "bevel",
            Self::DropShadow { .. } => "drop_shadow",
            Self::RadialShadow { .. } => "radial_shadow",
            Self::FilmLook { .. } => "film_look",
            Self::ZoomBlur { .. } => "zoom_blur",
            Self::PageTurn { .. } => "page_turn",
            Self::Highlight { .. } => "highlight",
            Self::BilateralBlur { .. } => "bilateral_blur",
            Self::ChromaticAberrationRemoval { .. } => "chromatic_aberration_removal",
            Self::Basic3D { .. } => "basic_3d",
            Self::CameraView { .. } => "camera_view",
            Self::BlankingFill { .. } => "blanking_fill",
            Self::FillMatte { .. } => "fill_matte",
            Self::ChannelCombinerLayer { .. } => "channel_combiner_layer",
            Self::SetMatte { .. } => "set_matte",
            Self::DisplacementMap { .. } => "displacement_map",
            Self::DifferenceMatte { .. } => "difference_matte",
            Self::Blend { .. } => "blend",
            Self::CompoundArithmetic { .. } => "compound_arithmetic",
            Self::Calculations { .. } => "calculations",
            Self::SetChannels { .. } => "set_channels",
            Self::AnaglyphStereo { .. } => "anaglyph_stereo",
            Self::CompoundBlur { .. } => "compound_blur",
            Self::Texturize { .. } => "texturize",
            Self::PictureInPicture { .. } => "picture_in_picture",
            Self::InnerOuterKey { .. } => "inner_outer_key",
            Self::GrowBounds { .. } => "grow_bounds",
            Self::PixelBurst { .. } => "pixel_burst",
            Self::ParticleSystem { .. } => "particle_system",
            Self::MotionWarp { .. } => "motion_warp",
            Self::PointTrails { .. } => "point_trails",
            Self::MaskPathStroke { .. } => "mask_path_stroke",
            Self::ContourLightsPath { .. } => "contour_lights_path",
            Self::Smear { .. } => "smear",
            Self::Reshape { .. } => "reshape",
            Self::DetailPreservingUpscale { .. } => "detail_preserving_upscale",
            Self::Glass { .. } => "glass",
            Self::VectorBlur { .. } => "vector_blur",
            Self::LightRays { .. } => "light_rays",
            Self::MultiIdMatte { .. } => "multi_id_matte",
            Self::DataMatte { .. } => "data_matte",
            Self::ChannelExtract { .. } => "channel_extract",
            Self::AmbientOcclusion { .. } => "ambient_occlusion",
            Self::FieldDepth { .. } => "field_depth",
            Self::CameraLensBlur { .. } => "camera_lens_blur",
            Self::AdvancedLightning { .. } => "advanced_lightning",
            Self::Paint { .. } => "paint",
            Self::Liquify { .. } => "liquify",
            Self::DeadPixelFixer { .. } => "dead_pixel_fixer",
            Self::OcioColorSpaceTransform { .. } => "ocio_color_space_transform",
            Self::FilmDamage { .. } => "film_damage",
            Self::EnvironmentMap { .. } => "environment_map",
            Self::SurfaceMap { .. } => "surface_map",
            Self::LightingEffects { .. } => "lighting_effects",
            Self::VideoCollage { .. } => "video_collage",
            Self::Caustics { .. } => "caustics",
            Self::CardField { .. } => "card_field",
            Self::Shatter { .. } => "shatter",
            Self::Foam { .. } => "foam",
            Self::TimeDisplacement { .. } => "time_displacement",
            Self::WaveWorld { .. } => "wave_world",
            Self::StabilizationReprojection { .. } => "stabilization_reprojection",
            Self::Fog3D { .. } => "fog_3d",
        }
    }

    /// Horizontal reach of the kernel in source pixels.
    ///
    /// The renderer sizes its intermediate rasters from this: a spatial stage
    /// reads nothing beyond the halo, so a full-frame layer raster is always
    /// sufficient.
    pub fn horizontal_halo(&self) -> u32 {
        match *self {
            Self::KeyMatte { ref producer, feather, .. } => {
                let selection = producer.required_input_halo_pixels();
                selection
                    + feather.map_or(0, |kernel| {
                        kernel.box_radius().ceil() as u32
                            * crate::box_blur::MatteFeatherKernel::ITERATIONS
                    })
            }
            Self::SimpleWireRemoval { grade } => grade.axis_halo()[0],
            Self::Sharpen { .. } => crate::sharpen::SHARPEN_HALO,
            Self::UnsharpMask { radius, .. } => {
                crate::adjustment::gaussian_blur_input_halo(radius).unwrap_or(u32::MAX)
            }
            Self::ThreeWayColor { ref grade } => grade.required_input_halo_pixels(),
            Self::ChromaticAberration { .. } | Self::PrismBlur { .. } => u32::MAX,
            Self::GaussianBlur { grade } => grade.axis_halo().0,
            Self::BoxBlur { radius, iterations, direction, .. } => {
                crate::box_blur::box_blur_axis_halo(radius, iterations, direction)
                    .map(|(horizontal, _)| horizontal)
                    .unwrap_or(u32::MAX)
            }
            Self::DirectionalBlur { length, .. } => {
                crate::directional_blur::directional_blur_axis_halo(length)
                    .map(|(horizontal, _)| horizontal)
                    .unwrap_or(u32::MAX)
            }
            Self::FindEdges { .. } => crate::find_edges::FIND_EDGES_HALO_PIXELS,
            Self::Emboss { .. } => crate::emboss::EMBOSS_HALO_PIXELS,
            Self::ColorEmboss { .. } => crate::color_emboss::COLOR_EMBOSS_HALO_PIXELS,
            Self::Convolution { .. } => crate::convolution::CONVOLUTION_HALO_PIXELS,
            // Remapping kernels may read any pixel of the frame, so no local
            // halo can bound them; a full-frame raster is always required.
            Self::RadialBlur { .. }
            | Self::Offset { .. }
            | Self::Twirl { .. }
            | Self::Spherize { .. }
            | Self::Dent { .. }
            | Self::Warp { .. }
            | Self::GridWarp { .. }
            | Self::BezierWarp { .. }
            | Self::VrConverter { .. }
            | Self::VrRotateSphere { .. }
            | Self::VrSphereToPlane { .. }
            | Self::VrProject2D { .. }
            | Self::WireRemoval { .. }
            | Self::CropZoom { .. }
            | Self::Mirror { .. }
            | Self::PolarCoordinates { .. } => u32::MAX,
            // The lens contracts the inverse map, so unlike the group above its
            // reach is the authored radius plus the bilinear tap.
            Self::Magnify { grade } => magnify_halo(grade),
            // A flare reads only the pixel it writes, so it needs no neighbour.
            Self::LensDistortion { .. } => u32::MAX,
            Self::Flip { .. } => u32::MAX,
            Self::Ripple { .. } => u32::MAX,
            Self::WaveWarp { .. } => u32::MAX,
            Self::Transform { .. } => u32::MAX,
            Self::MotionWarp { .. } | Self::StabilizationWarp { .. } | Self::CornerPin { .. } => {
                u32::MAX
            }
            Self::TurbulentDisplace { .. } => u32::MAX,
            Self::Deband { .. } => u32::MAX,
            Self::Glow { .. } => u32::MAX,
            Self::FractalNoise { .. } => u32::MAX,
            Self::ScreenKeyer { .. } => u32::MAX,
            Self::MatteRefine { .. } => u32::MAX,
            Self::Choker { .. } => u32::MAX,
            Self::Minimax { .. } => u32::MAX,
            Self::LensFlare { .. } => 0,
            Self::IntegratedColor { ref grade } => grade.device_plan().halo(),
            Self::ShadowHighlight { .. } => u32::MAX,
            Self::FilmGrain { .. } => 0,
            Self::Bulge { .. } => u32::MAX,
            Self::Plasma { .. } => 0,
            Self::Split { .. } => u32::MAX,
            Self::EyedropperFill { .. } => u32::MAX,
            Self::LinearColorKey { .. } => 0,
            Self::ColorOffset { grade } => grade.halo_pixels(),
            // The sample can move at most the border away from the pixel.
            Self::RoughenEdges { grade } => grade.halo_pixels(),
            // The blur window can be as wide as the frame.
            Self::ChannelBlur { .. } => u32::MAX,
            // The window reaches at most the largest authored radius, which the
            // GPU gate already caps at three pixels.
            Self::Median { .. } => crate::median::MEDIAN_MAX_RADIUS,
            // The kernel is a per-pixel point that reads no neighbour.
            Self::GamutLimiter { .. } | Self::SelectiveColor { .. } => 0,
            // The band reaches at most half the brush plus the two-pixel
            // sampling overshoot; the GPU gate caps the brush at 200.
            Self::Stroke { grade } => stroke_halo(grade),
            // The window reaches at most the largest authored radius. This is
            // the "may influence" reach, not the GPU admission cap: a radius
            // past three still widens the halo before the pass is refused.
            Self::DustScratches { .. } => crate::dust_scratches::DUST_SCRATCHES_MAX_RADIUS,
            // The erosion window can reach the frame boundary in either axis,
            // and the kernel is clipped rather than tiled, so the reach is
            // unbounded in both directions.
            Self::KeyCleaner { .. } => u32::MAX,
            // The blur window is the authored radius plus the one fractional
            // tap, so it is bounded by the authoring ceiling of 100.
            Self::SmartBlur { grade } => smart_blur_halo(grade),
            Self::SpatialGrain { grade } => grade.halo(),
            // The rebuild reads only the same column, so it never leaves it.
            Self::Deinterlace { .. } => 0,
            // The square window reaches the same distance on both axes.
            Self::Watercolor { grade } => grade.radius(),
            // The blur window and the edge gradient need one more pixel.
            Self::Abstraction { grade } => grade.input_halo().0,
            // The shade pre-blur and the ink edge pass need one more pixel.
            Self::Cartoon { grade } => grade.input_halo().0,
            // Every block is anchored to the full input's top-left corner.
            Self::PaintBucket { .. }
            | Self::SphereGrid { .. }
            | Self::Equalize { .. }
            | Self::AutoCorrect { .. }
            | Self::Mosaic { .. }
            | Self::MotionTile { .. }
            | Self::Kaleidoscope { .. } => u32::MAX,
            Self::Scatter { grade } => grade.input_halo().map_or(u32::MAX, |halo| halo.0),
            Self::BrushStrokes { grade } => grade.input_halo().map_or(u32::MAX, |halo| halo.0),
            Self::Bevel { grade } => grade.input_halo().0,
            Self::DropShadow { grade } => grade.input_halo().map_or(u32::MAX, |halo| halo.0),
            // The softness radius is a fraction of the frame, so the ring taps
            // can reach any distance and the plane is never tiled.
            Self::RadialShadow { .. } => u32::MAX,
            Self::FilmLook { .. } => crate::FILM_LOOK_HALO,
            // The sweep can reach the frame diagonal, so the plane is never tiled.
            Self::ZoomBlur { .. } => u32::MAX,
            // The sheet samples across half the frame, so the plane is never
            // tiled either.
            Self::PageTurn { .. } => u32::MAX,
            // The authored length is a fraction of the frame width, so the ray
            // can reach any distance and the plane is never tiled.
            Self::Highlight { .. } => u32::MAX,
            Self::BilateralBlur { grade } => grade.halo(),
            Self::ChromaticAberrationRemoval { grade, .. } => {
                chromatic_aberration_removal_halo(grade)
            }
            Self::Basic3D { .. } | Self::CameraView { .. } | Self::BlankingFill { .. } => u32::MAX,
            Self::FillMatte { .. }
            | Self::ChannelCombinerLayer { .. }
            | Self::SetMatte { .. }
            | Self::Blend { .. }
            | Self::CompoundArithmetic { .. } => 0,
            Self::Calculations { .. } => 0,
            Self::SetChannels { .. } | Self::OcioColorSpaceTransform { .. } => 0,
            Self::AnaglyphStereo { .. } => u32::MAX,
            Self::MultiIdMatte { grade, .. } => grade.required_input_halo_pixels(),
            Self::DataMatte { grade, .. } => grade.required_input_halo_pixels(),
            Self::ChannelExtract { grade, .. } => grade.required_input_halo_pixels(),
            Self::AmbientOcclusion { .. } => 0,
            Self::FieldDepth { .. } => u32::MAX,
            // The box average reads at most the rounded radius; the ceiling plus
            // one covers a fractional radius. Unlike the resampling passes this
            // reach is finite, so the plane can still be tiled.
            Self::DifferenceMatte { grade, .. } => (grade.blur().ceil() as u32).saturating_add(1),
            Self::DisplacementMap { .. }
            | Self::CompoundBlur { .. }
            | Self::Glass { .. }
            | Self::VectorBlur { .. }
            | Self::LightRays { .. }
            | Self::CameraLensBlur { .. }
            | Self::AdvancedLightning { .. }
            | Self::Paint { .. }
            | Self::Liquify { .. }
            | Self::DeadPixelFixer { .. }
            | Self::FilmDamage { .. }
            | Self::EnvironmentMap { .. }
            | Self::SurfaceMap { .. }
            | Self::LightingEffects { .. }
            | Self::VideoCollage { .. }
            | Self::Caustics { .. }
            | Self::CardField { .. }
            | Self::Shatter { .. }
            | Self::Foam { .. }
            | Self::TimeDisplacement { .. }
            | Self::WaveWorld { .. }
            | Self::StabilizationReprojection { .. }
            | Self::Fog3D { .. } => u32::MAX,
            // The differencing reads one map texel either side of the sample, so
            // the reach is bounded even though the tiled map wraps freely.
            Self::Texturize { .. } => crate::texturize::TEXTURIZE_HALO_PIXELS,
            // The window resamples the source at an arbitrary scale, rotation
            // and pan, so the stage always needs the complete frame raster.
            Self::PictureInPicture { .. } => u32::MAX,
            // The two separable morphologies and the two separable feathers each
            // read a bounded window, so the halo is the sum of their reaches plus
            // the sample tap of the estimate.
            Self::InnerOuterKey { grade } => grade.halo(),
            Self::PixelBurst { .. } => u32::MAX,
            Self::PointTrails { .. }
            | Self::MaskPathStroke { .. }
            | Self::ParticleSystem { .. }
            | Self::ContourLightsPath { .. } => 0,
            Self::GrowBounds { grade } => grade.output_outset()[0],
            Self::Smear { .. } | Self::Reshape { .. } | Self::DetailPreservingUpscale { .. } => {
                u32::MAX
            }
        }
    }

    /// Vertical reach of the kernel in source pixels.
    pub fn vertical_halo(&self) -> u32 {
        match *self {
            Self::ThreeWayColor { .. }
            | Self::KeyMatte { .. }
            | Self::Sharpen { .. }
            | Self::UnsharpMask { .. } => self.horizontal_halo(),
            Self::SimpleWireRemoval { grade } => grade.axis_halo()[1],
            Self::ChromaticAberration { .. } | Self::PrismBlur { .. } => u32::MAX,
            Self::GaussianBlur { grade } => grade.axis_halo().1,
            Self::BoxBlur { radius, iterations, direction, .. } => {
                crate::box_blur::box_blur_axis_halo(radius, iterations, direction)
                    .map(|(_, vertical)| vertical)
                    .unwrap_or(u32::MAX)
            }
            Self::DirectionalBlur { length, .. } => {
                crate::directional_blur::directional_blur_axis_halo(length)
                    .map(|(_, vertical)| vertical)
                    .unwrap_or(u32::MAX)
            }
            Self::FindEdges { .. } => crate::find_edges::FIND_EDGES_HALO_PIXELS,
            Self::Emboss { .. } => crate::emboss::EMBOSS_HALO_PIXELS,
            Self::ColorEmboss { .. } => crate::color_emboss::COLOR_EMBOSS_HALO_PIXELS,
            Self::Convolution { .. } => crate::convolution::CONVOLUTION_HALO_PIXELS,
            Self::RadialBlur { .. }
            | Self::Offset { .. }
            | Self::Twirl { .. }
            | Self::Spherize { .. }
            | Self::Dent { .. }
            | Self::Warp { .. }
            | Self::GridWarp { .. }
            | Self::BezierWarp { .. }
            | Self::VrConverter { .. }
            | Self::VrRotateSphere { .. }
            | Self::VrSphereToPlane { .. }
            | Self::VrProject2D { .. }
            | Self::WireRemoval { .. }
            | Self::CropZoom { .. }
            | Self::Mirror { .. }
            | Self::PolarCoordinates { .. } => u32::MAX,
            // Same reach as the horizontal halo.
            Self::Magnify { grade } => magnify_halo(grade),
            Self::LensDistortion { .. } => u32::MAX,
            Self::Flip { .. } => u32::MAX,
            Self::Ripple { .. } => u32::MAX,
            Self::WaveWarp { .. } => u32::MAX,
            Self::Transform { .. } => u32::MAX,
            Self::MotionWarp { .. } | Self::StabilizationWarp { .. } | Self::CornerPin { .. } => {
                u32::MAX
            }
            Self::TurbulentDisplace { .. } => u32::MAX,
            Self::Deband { .. } => u32::MAX,
            Self::Glow { .. } => u32::MAX,
            Self::FractalNoise { .. } => u32::MAX,
            Self::ScreenKeyer { .. } => u32::MAX,
            Self::MatteRefine { .. } => u32::MAX,
            Self::Choker { .. } => u32::MAX,
            Self::Minimax { .. } => u32::MAX,
            Self::LensFlare { .. } => 0,
            Self::IntegratedColor { ref grade } => grade.device_plan().halo(),
            Self::ShadowHighlight { .. } => u32::MAX,
            Self::FilmGrain { .. } => 0,
            Self::Bulge { .. } => u32::MAX,
            Self::Plasma { .. } => 0,
            Self::Split { .. } => u32::MAX,
            Self::EyedropperFill { .. } => u32::MAX,
            Self::LinearColorKey { .. } => 0,
            Self::ColorOffset { .. } => 0,
            // Same reach as the horizontal halo.
            Self::RoughenEdges { grade } => grade.halo_pixels(),
            // The blur window can be as wide as the frame.
            Self::ChannelBlur { .. } => u32::MAX,
            // Same reach as the horizontal halo.
            Self::Median { .. } => crate::median::MEDIAN_MAX_RADIUS,
            // The kernel is a per-pixel point that reads no neighbour.
            Self::GamutLimiter { .. } | Self::SelectiveColor { .. } => 0,
            // Same reach as the horizontal halo.
            Self::Stroke { grade } => stroke_halo(grade),
            // Same reach as the horizontal halo: the authored radius, not the
            // GPU admission cap.
            Self::DustScratches { .. } => crate::dust_scratches::DUST_SCRATCHES_MAX_RADIUS,
            // Same reach as the horizontal halo.
            Self::KeyCleaner { .. } => u32::MAX,
            // Same reach as the horizontal halo.
            Self::SmartBlur { grade } => smart_blur_halo(grade),
            Self::SpatialGrain { grade } => grade.halo(),
            // The rebuild reads only the same column, so it never leaves it.
            Self::Deinterlace { grade } => grade.halo(),
            // The square window reaches the same distance on both axes.
            Self::Watercolor { grade } => grade.radius(),
            // The blur window and the edge gradient need one more pixel.
            Self::Abstraction { grade } => grade.input_halo().1,
            // Same reach as the horizontal halo.
            Self::Cartoon { grade } => grade.input_halo().1,
            // Same unbounded reach as the horizontal halo.
            Self::PaintBucket { .. }
            | Self::SphereGrid { .. }
            | Self::Equalize { .. }
            | Self::AutoCorrect { .. }
            | Self::Mosaic { .. }
            | Self::MotionTile { .. }
            | Self::Kaleidoscope { .. } => u32::MAX,
            Self::Scatter { grade } => grade.input_halo().map_or(u32::MAX, |halo| halo.1),
            Self::BrushStrokes { grade } => grade.input_halo().map_or(u32::MAX, |halo| halo.1),
            Self::Bevel { grade } => grade.input_halo().1,
            Self::DropShadow { grade } => grade.input_halo().map_or(u32::MAX, |halo| halo.1),
            Self::RadialShadow { .. } => u32::MAX,
            Self::FilmLook { .. } => crate::FILM_LOOK_HALO,
            // The sweep can reach the frame diagonal, so the plane is never tiled.
            Self::ZoomBlur { .. } => u32::MAX,
            Self::PageTurn { .. } => u32::MAX,
            Self::Highlight { .. } => u32::MAX,
            Self::BilateralBlur { grade } => grade.halo(),
            Self::ChromaticAberrationRemoval { grade, .. } => {
                chromatic_aberration_removal_halo(grade)
            }
            Self::Basic3D { .. } | Self::CameraView { .. } | Self::BlankingFill { .. } => u32::MAX,
            Self::FillMatte { .. }
            | Self::ChannelCombinerLayer { .. }
            | Self::SetMatte { .. }
            | Self::Blend { .. }
            | Self::CompoundArithmetic { .. } => 0,
            Self::Calculations { .. } => 0,
            Self::SetChannels { .. } => 0,
            Self::AnaglyphStereo { .. } => u32::MAX,
            Self::MultiIdMatte { grade, .. } => grade.required_input_halo_pixels(),
            Self::DataMatte { grade, .. } => grade.required_input_halo_pixels(),
            Self::ChannelExtract { grade, .. } => grade.required_input_halo_pixels(),
            Self::AmbientOcclusion { .. } => 0,
            Self::FieldDepth { .. } => u32::MAX,
            // The box average reads at most the rounded radius; the ceiling plus
            // one covers a fractional radius. Unlike the resampling passes this
            // reach is finite, so the plane can still be tiled.
            Self::DifferenceMatte { grade, .. } => (grade.blur().ceil() as u32).saturating_add(1),
            Self::DisplacementMap { .. }
            | Self::CompoundBlur { .. }
            | Self::Glass { .. }
            | Self::VectorBlur { .. }
            | Self::LightRays { .. }
            | Self::CameraLensBlur { .. }
            | Self::AdvancedLightning { .. }
            | Self::Paint { .. }
            | Self::Liquify { .. }
            | Self::DeadPixelFixer { .. }
            | Self::FilmDamage { .. }
            | Self::EnvironmentMap { .. }
            | Self::SurfaceMap { .. }
            | Self::LightingEffects { .. }
            | Self::VideoCollage { .. }
            | Self::Caustics { .. }
            | Self::CardField { .. }
            | Self::Shatter { .. }
            | Self::Foam { .. }
            | Self::TimeDisplacement { .. }
            | Self::WaveWorld { .. }
            | Self::StabilizationReprojection { .. }
            | Self::Fog3D { .. } => u32::MAX,
            Self::Texturize { .. } => crate::texturize::TEXTURIZE_HALO_PIXELS,
            // The window resamples on both axes, so the stage always needs the
            // complete frame raster vertically as well.
            Self::PictureInPicture { .. } => u32::MAX,
            Self::OcioColorSpaceTransform { .. } => 0,
            Self::InnerOuterKey { grade } => grade.halo(),
            Self::PixelBurst { .. } => u32::MAX,
            Self::PointTrails { .. }
            | Self::MaskPathStroke { .. }
            | Self::ParticleSystem { .. }
            | Self::ContourLightsPath { .. } => 0,
            Self::GrowBounds { grade } => grade.output_outset()[1],
            Self::Smear { .. } | Self::Reshape { .. } | Self::DetailPreservingUpscale { .. } => {
                u32::MAX
            }
        }
    }
}

pub(crate) fn lower_auxiliary_spatial_pass(
    op: &EffectRenderOp,
    role: crate::AuxiliaryRole,
    sampling: crate::AuxiliarySampling,
    external_slot: Option<u32>,
    output_matte: bool,
) -> Option<EffectGpuSpatialPass> {
    match (op, role) {
        (EffectRenderOp::Fill { grade }, crate::AuxiliaryRole::Matte) => {
            Some(EffectGpuSpatialPass::FillMatte { grade: *grade, sampling, external_slot })
        }
        (EffectRenderOp::ChannelCombiner { grade }, crate::AuxiliaryRole::Layer) => {
            Some(EffectGpuSpatialPass::ChannelCombinerLayer {
                grade: *grade,
                sampling,
                external_slot,
            })
        }
        (EffectRenderOp::SetMatte { grade }, crate::AuxiliaryRole::Layer) => {
            Some(EffectGpuSpatialPass::SetMatte {
                grade: *grade,
                sampling: Some(sampling),
                external_slot,
                output_matte,
            })
        }
        (EffectRenderOp::DisplacementMap { grade }, crate::AuxiliaryRole::Map) => {
            Some(EffectGpuSpatialPass::DisplacementMap { grade: *grade, sampling, external_slot })
        }
        (EffectRenderOp::DifferenceMatte { grade }, crate::AuxiliaryRole::Layer) => {
            Some(EffectGpuSpatialPass::DifferenceMatte {
                grade: *grade,
                sampling,
                auxiliary: Some(sampling),
                external_slot,
            })
        }
        (EffectRenderOp::Blend { grade }, crate::AuxiliaryRole::Layer) => {
            Some(EffectGpuSpatialPass::Blend { grade: *grade, sampling, external_slot })
        }
        (EffectRenderOp::CompoundArithmetic { grade }, crate::AuxiliaryRole::Layer) => {
            Some(EffectGpuSpatialPass::CompoundArithmetic {
                grade: *grade,
                sampling,
                auxiliary: Some(sampling),
                external_slot,
            })
        }
        (EffectRenderOp::SetChannels { grade }, crate::AuxiliaryRole::Layer) => {
            Some(EffectGpuSpatialPass::SetChannels {
                grade: *grade,
                sampling,
                external_slot,
                require_same_extent: false,
            })
        }
        (EffectRenderOp::AnaglyphStereo { grade }, crate::AuxiliaryRole::Layer) => {
            Some(EffectGpuSpatialPass::AnaglyphStereo { grade: *grade, sampling, external_slot })
        }
        (EffectRenderOp::ChannelExtract { grade }, crate::AuxiliaryRole::Map)
            if sampling == grade.sampling() =>
        {
            Some(EffectGpuSpatialPass::ChannelExtract { grade: *grade, external_slot })
        }
        (EffectRenderOp::AmbientOcclusion { grade }, crate::AuxiliaryRole::Map)
            if sampling == grade.sampling() =>
        {
            Some(EffectGpuSpatialPass::AmbientOcclusion { grade: *grade, external_slot })
        }
        (EffectRenderOp::MultiIdMatte { grade, selection }, crate::AuxiliaryRole::Map)
            if sampling == grade.sampling() && grade.matches(selection) =>
        {
            Some(EffectGpuSpatialPass::MultiIdMatte { grade: *grade, external_slot })
        }
        (EffectRenderOp::DataMatte { grade }, crate::AuxiliaryRole::Map)
            if sampling == grade.sampling() =>
        {
            Some(EffectGpuSpatialPass::DataMatte { grade: *grade, external_slot })
        }
        (EffectRenderOp::FieldDepth { grade }, crate::AuxiliaryRole::Map)
            if sampling == grade.sampling() =>
        {
            Some(EffectGpuSpatialPass::FieldDepth { grade: *grade, external_slot })
        }
        (EffectRenderOp::CleanPlate { .. }, crate::AuxiliaryRole::Layer) => {
            Some(EffectGpuSpatialPass::SetChannels {
                grade: crate::clean_plate::plate_copy_grade(),
                sampling,
                external_slot,
                require_same_extent: true,
            })
        }
        (EffectRenderOp::Calculations { grade }, crate::AuxiliaryRole::Layer) => {
            Some(EffectGpuSpatialPass::Calculations { grade: *grade, sampling, external_slot })
        }
        (EffectRenderOp::CompoundBlur { grade }, crate::AuxiliaryRole::Map) => {
            Some(EffectGpuSpatialPass::CompoundBlur {
                grade: *grade,
                sampling,
                auxiliary: Some(sampling),
                external_slot,
            })
        }
        (EffectRenderOp::Texturize { grade }, crate::AuxiliaryRole::Map) => {
            Some(EffectGpuSpatialPass::Texturize {
                grade: *grade,
                sampling,
                auxiliary: Some(sampling),
                external_slot,
            })
        }
        (EffectRenderOp::VectorBlur { grade }, crate::AuxiliaryRole::Map) => {
            Some(EffectGpuSpatialPass::VectorBlur {
                grade: *grade,
                sampling: None,
                auxiliary: Some(sampling),
                external_slot,
            })
        }
        (
            EffectRenderOp::CameraLensBlur { grade }
            | crate::EffectRenderOp::DepthBlur { grade: crate::DepthBlurGrade { kernel: grade, .. } },
            crate::AuxiliaryRole::Map,
        ) => Some(EffectGpuSpatialPass::CameraLensBlur {
            grade: Arc::clone(grade),
            sampling: None,
            auxiliary: Some(sampling),
            external_slot,
        }),
        (EffectRenderOp::EnvironmentMap { grade }, crate::AuxiliaryRole::Map) => {
            Some(EffectGpuSpatialPass::EnvironmentMap {
                grade: Arc::clone(grade),
                sampling: None,
                auxiliary: Some(sampling),
                external_slot,
            })
        }
        (EffectRenderOp::SurfaceMap { grade }, crate::AuxiliaryRole::Map) => {
            Some(EffectGpuSpatialPass::SurfaceMap {
                grade: Arc::clone(grade),
                sampling: None,
                auxiliary: Some(sampling),
                external_slot,
            })
        }
        (EffectRenderOp::LightingEffects { grade }, crate::AuxiliaryRole::Map) => {
            Some(EffectGpuSpatialPass::LightingEffects {
                grade: Arc::clone(grade),
                sampling: None,
                auxiliary: Some(sampling),
                external_slot,
            })
        }
        (EffectRenderOp::Glass { grade, lighting, projection }, crate::AuxiliaryRole::Map) => {
            Some(EffectGpuSpatialPass::Glass {
                grade: *grade,
                lighting: lighting.clone(),
                projection: *projection,
                sampling: None,
                auxiliary: Some(sampling),
                external_slot,
            })
        }
        _ => None,
    }
}

/// Reach of the stroke kernel in source pixels.
///
/// The band is centred on the contour and is at most `brush_size` wide, plus
/// the two pixels the doubling search can overshoot the profile by.
fn stroke_halo(grade: crate::StrokeGrade) -> u32 {
    ((grade.brush_size() * 0.5).ceil() as u32 + 2).min(102)
}

/// Reach of the magnify kernel in source pixels.
///
/// The inverse map is a contraction by `magnification >= 1`, so the sample of
/// any pixel inside the lens stays within the authored radius. Reserve
/// one pixel for the supersample offset and another for the bilinear tap.
/// A project-bound lens has a varying pixel scale until the actual
/// raster is known, so retain its full-frame ROI.
fn magnify_halo(grade: crate::MagnifyGrade) -> u32 {
    if grade.reference_grid().is_some() {
        u32::MAX
    } else {
        (grade.radius_pixels().ceil() as u32).saturating_add(2)
    }
}

/// Reach of the smart blur window in source pixels.
///
/// The kernel averages every tap inside `radius`, plus the one fractional tap at
/// `ceil(radius)`, so the authored ceiling of 100 bounds the halo at 101.
fn chromatic_aberration_removal_halo(grade: crate::ChromaticAberrationRemovalGrade) -> u32 {
    let axis_amount = grade.lateral().abs().max(grade.longitudinal().abs());
    let edge_weight =
        1.0 + grade.edge_scale().abs() / crate::CHROMATIC_ABERRATION_REMOVAL_MAX_EDGE_SCALE;
    (std::f32::consts::SQRT_2 * edge_weight * axis_amount).ceil() as u32 + 1
}

fn smart_blur_halo(grade: crate::SmartBlurGrade) -> u32 {
    (grade.radius().ceil() as u32).saturating_add(1).min(101)
}

/// One stage of the GPU pipeline, in graph order.
#[derive(Debug, Clone, PartialEq)]
pub enum EffectGpuStage {
    /// Point kernels fused into one fragment pass.
    PointOps {
        /// Operations applied in order to each source pixel.
        operations: Vec<EffectGpuPointOp>,
        /// Graph nodes represented by this stage, in execution order.
        node_ids: Arc<[EffectGraphNodeId]>,
    },
    /// One spatial kernel executed as its own multi-pass compute job.
    Spatial {
        /// Kernel and its authored parameters.
        pass: EffectGpuSpatialPass,
        /// Graph node that produced this pass.
        node_id: EffectGraphNodeId,
    },
}

impl EffectGpuStage {
    /// Number of point operations fused into this stage (zero for spatial).
    pub fn point_operation_count(&self) -> usize {
        match self {
            Self::PointOps { operations, .. } => operations.len(),
            Self::Spatial { .. } => 0,
        }
    }

    /// Whether the stage is a spatial kernel.
    pub const fn is_spatial(&self) -> bool {
        matches!(self, Self::Spatial { .. })
    }
}

/// Immutable renderer-facing stages for one compiled effect graph.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledEffectGpuPipeline {
    stages: Vec<EffectGpuStage>,
    graph_signature: u64,
    graph_fingerprint: [u8; 32],
    source_value: EffectGraphNodeId,
    output_value: EffectGraphNodeId,
    processing_domain: EffectColorDomain,
}

impl CompiledEffectGpuPipeline {
    pub(crate) fn temporal_spatial_stage(
        compiled: &CompiledEffectGraph,
        input: EffectGraphNodeId,
        output: EffectGraphNodeId,
        pass: EffectGpuSpatialPass,
    ) -> Self {
        Self {
            stages: vec![EffectGpuStage::Spatial { pass, node_id: output }],
            graph_signature: compiled.signature_hash(),
            graph_fingerprint: compiled.semantic_fingerprint(),
            source_value: input,
            output_value: output,
            processing_domain: EffectColorDomain::SceneLinearRgb,
        }
    }

    /// Whether recording requires the selected source's image sampling.
    pub fn requires_image_sampling(&self) -> bool {
        self.stages.iter().any(|stage| {
            matches!(
                stage,
                EffectGpuStage::Spatial {
                    pass: EffectGpuSpatialPass::Smear { .. }
                        | EffectGpuSpatialPass::Reshape { .. }
                        | EffectGpuSpatialPass::Glass { .. }
                        | EffectGpuSpatialPass::VectorBlur { .. }
                        | EffectGpuSpatialPass::LightRays { .. }
                        | EffectGpuSpatialPass::CameraLensBlur { .. }
                        | EffectGpuSpatialPass::AdvancedLightning { .. }
                        | EffectGpuSpatialPass::Paint { .. }
                        | EffectGpuSpatialPass::Plasma { .. }
                        | EffectGpuSpatialPass::Liquify { .. }
                        | EffectGpuSpatialPass::DeadPixelFixer { .. }
                        | EffectGpuSpatialPass::FilmDamage { .. }
                        | EffectGpuSpatialPass::EnvironmentMap { .. }
                        | EffectGpuSpatialPass::SurfaceMap { .. }
                        | EffectGpuSpatialPass::LightingEffects { .. }
                        | EffectGpuSpatialPass::VideoCollage { .. }
                        | EffectGpuSpatialPass::Caustics { .. }
                        | EffectGpuSpatialPass::TimeDisplacement { .. }
                        | EffectGpuSpatialPass::CardField { .. }
                        | EffectGpuSpatialPass::Shatter { .. }
                        | EffectGpuSpatialPass::Foam { .. }
                        | EffectGpuSpatialPass::PointTrails { .. }
                        | EffectGpuSpatialPass::MaskPathStroke { .. }
                        | EffectGpuSpatialPass::ParticleSystem { .. },
                    ..
                }
            )
        })
    }

    /// Bind a complete spatial chain for a reduced-density playback raster.
    ///
    /// Only affine RGB operations and kernels with explicit scale compensation
    /// are eligible. A positional, nonlinear or unknown stage keeps the entire
    /// chain on the source grid. Never mutate the cached full-resolution plan.
    pub fn for_reduced_playback(&self, divisor: u32) -> Option<Self> {
        if !matches!(divisor, 2 | 4)
            || !self.stages.iter().all(|stage| match stage {
                EffectGpuStage::PointOps { operations, .. } => {
                    operations.iter().all(|op| match op {
                        EffectGpuPointOp::BrightnessContrast { grade } => !grade.legacy(),
                        EffectGpuPointOp::Invert { flags, .. } => *flags == 0,
                        _ => false,
                    })
                }
                EffectGpuStage::Spatial { pass, .. } => matches!(
                    pass,
                    EffectGpuSpatialPass::ChromaticAberrationRemoval { render_scale: 1.0, .. }
                ),
            })
        {
            return None;
        }
        let mut pipeline = self.clone();
        for stage in &mut pipeline.stages {
            if let EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::ChromaticAberrationRemoval { render_scale, .. },
                ..
            } = stage
            {
                *render_scale = 1.0 / divisor as f32;
            }
        }
        Some(pipeline)
    }

    /// Bind sampling to source-dependent kernels for this one materialization.
    /// The cached lowering remains reusable across source grids.
    pub fn with_image_sampling(&self, sampling: mondrian_core::ImageSampling) -> Self {
        let mut pipeline = self.clone();
        for stage in &mut pipeline.stages {
            if let EffectGpuStage::Spatial {
                pass:
                    EffectGpuSpatialPass::Smear { sampling: value, .. }
                    | EffectGpuSpatialPass::Reshape { sampling: value, .. }
                    | EffectGpuSpatialPass::Glass { sampling: value, .. }
                    | EffectGpuSpatialPass::VectorBlur { sampling: value, .. }
                    | EffectGpuSpatialPass::LightRays { sampling: value, .. }
                    | EffectGpuSpatialPass::CameraLensBlur { sampling: value, .. }
                    | EffectGpuSpatialPass::AdvancedLightning { sampling: value, .. }
                    | EffectGpuSpatialPass::Paint { sampling: value, .. }
                    | EffectGpuSpatialPass::Plasma { sampling: value, .. }
                    | EffectGpuSpatialPass::Liquify { sampling: value, .. }
                    | EffectGpuSpatialPass::DeadPixelFixer { sampling: value, .. }
                    | EffectGpuSpatialPass::FilmDamage { sampling: value, .. }
                    | EffectGpuSpatialPass::EnvironmentMap { sampling: value, .. }
                    | EffectGpuSpatialPass::SurfaceMap { sampling: value, .. }
                    | EffectGpuSpatialPass::LightingEffects { sampling: value, .. }
                    | EffectGpuSpatialPass::VideoCollage { sampling: value, .. }
                    | EffectGpuSpatialPass::Caustics { sampling: value, .. }
                    | EffectGpuSpatialPass::TimeDisplacement { sampling: value, .. }
                    | EffectGpuSpatialPass::CardField { sampling: value, .. }
                    | EffectGpuSpatialPass::Shatter { sampling: value, .. }
                    | EffectGpuSpatialPass::Foam { sampling: value, .. }
                    | EffectGpuSpatialPass::PointTrails { sampling: value, .. }
                    | EffectGpuSpatialPass::MaskPathStroke { sampling: value, .. }
                    | EffectGpuSpatialPass::ParticleSystem { sampling: value, .. },
                ..
            } = stage
            {
                *value = Some(sampling);
            }
        }
        pipeline
    }

    /// Whether any stage uses the materialized layer's composition geometry.
    pub fn requires_scene_projection(&self) -> bool {
        self.stages.iter().any(|stage| match stage {
            EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::Glass { grade, .. }, ..
            } => grade.uses_composition_lights(),
            EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::Caustics { grade, .. }, ..
            } => grade.requires_projection(),
            _ => false,
        })
    }

    /// Compatibility entry point for existing Glass pipelines.
    pub fn with_glass_projection(&self, projection: Option<crate::GlassProjection>) -> Self {
        self.with_scene_projection(projection)
    }

    /// Bind the same physical layer projection used by the CPU compositor.
    /// Each spatial stage rebases the transform after any preceding grid changes.
    pub fn with_scene_projection(&self, projection: Option<crate::SceneProjection>) -> Self {
        let mut pipeline = self.clone();
        for stage in &mut pipeline.stages {
            let EffectGpuStage::Spatial { pass, .. } = stage else {
                continue;
            };
            match pass {
                EffectGpuSpatialPass::Glass { grade, projection: value, .. }
                    if grade.uses_composition_lights() =>
                {
                    *value = projection
                }
                EffectGpuSpatialPass::Caustics { grade, .. } if grade.requires_projection() => {
                    *grade = Arc::new(grade.with_projection(projection));
                }
                _ => {}
            }
        }
        pipeline
    }

    /// Stages in execution order.
    pub fn stages(&self) -> &[EffectGpuStage] {
        &self.stages
    }

    /// Signature of the compiled source graph represented by this pipeline.
    pub const fn graph_signature(&self) -> u64 {
        self.graph_signature
    }

    /// Complete pixel-semantic graph fingerprint represented by this pipeline.
    pub const fn graph_fingerprint(&self) -> [u8; 32] {
        self.graph_fingerprint
    }

    /// Existing graph value consumed by the first stage.
    pub const fn source_value(&self) -> EffectGraphNodeId {
        self.source_value
    }

    /// Graph value produced by the final stage.
    pub const fn output_value(&self) -> EffectGraphNodeId {
        self.output_value
    }

    /// Exact color domain every stage executes in.
    pub fn processing_domain(&self) -> EffectColorDomain {
        self.processing_domain
    }

    /// Whether the pipeline performs no pixel changes.
    pub fn is_identity(&self) -> bool {
        self.stages.is_empty()
    }

    /// Number of spatial compute jobs the renderer must run.
    pub fn spatial_stage_count(&self) -> usize {
        self.stages.iter().filter(|stage| stage.is_spatial()).count()
    }

    /// Total point operations across every fused stage.
    pub fn point_operation_count(&self) -> usize {
        self.stages.iter().map(EffectGpuStage::point_operation_count).sum()
    }
}

/// The image chain may consume a short, closed branch whose only observable
/// value is a Mask Add on the same input or an opaque matte preview. All other DAGs keep the ordinary
/// topology checks, including any later consumer of an intermediate matte.
struct InlineKeyMatte {
    output: EffectGraphNodeId,
    consumed: usize,
    pass: EffectGpuSpatialPass,
}

fn inline_key_matte(
    compiled: &CompiledEffectGraph,
    nodes: &[EffectGraphNodeId],
    source: EffectGraphNodeId,
    producer: crate::GpuMatteSelection,
) -> Result<InlineKeyMatte, EffectGpuPlanBlocker> {
    let selection = nodes[0];
    let unsupported = || EffectGpuPlanBlocker::UnsupportedTopology {
        node_id: selection,
        kind: "key_matte_branch",
    };
    let kind = |index: usize| {
        let id = *nodes.get(index)?;
        compiled.graph().node(id).map(|node| &node.kind)
    };
    let feather = match kind(1) {
        Some(EffectGraphNodeKind::DomainEffect { input, op, domain_contract })
            if *input == selection =>
        {
            crate::box_blur::MatteFeatherKernel::for_graph_op(op, *domain_contract)
        }
        _ => None,
    };
    let mask_index = 1 + usize::from(feather.is_some());
    let invert = match kind(mask_index) {
        Some(EffectGraphNodeKind::Mask { input, mask, invert, mask_op: crate::MaskOp::Add })
            if !producer.previews_matte() && *input == source && *mask == nodes[mask_index - 1] =>
        {
            *invert
        }
        Some(EffectGraphNodeKind::DomainEffect {
            input,
            op: EffectRenderOp::MattePreview { invert },
            domain_contract,
        }) if producer.previews_matte()
            && *input == selection
            && feather.is_none()
            && domain_contract.input == EffectColorDomain::AlphaMask
            && domain_contract.output == EffectColorDomain::SceneLinearRgb =>
        {
            *invert
        }
        _ => return Err(unsupported()),
    };
    for &node_id in &nodes[..=mask_index] {
        require_gpu_f32(compiled, node_id)?;
    }
    Ok(InlineKeyMatte {
        output: nodes[mask_index],
        consumed: mask_index + 1,
        pass: EffectGpuSpatialPass::KeyMatte { producer, feather, invert },
    })
}

// A kernel can exist even when the compiled owner or its processing domain
// only admits scalar execution. Honor that specialization for every stage.
fn require_gpu_f32(
    compiled: &CompiledEffectGraph,
    node_id: EffectGraphNodeId,
) -> Result<(), EffectGpuPlanBlocker> {
    let admitted = compiled.node_execution_modes(node_id).unwrap_or(EffectExecutionModes::NONE);
    if admitted.contains(
        EffectProcessingBackend::Gpu,
        EffectWorkingPrecision::Float32,
    ) {
        Ok(())
    } else {
        Err(EffectGpuPlanBlocker::NodeExecutionModeNotAdmitted { node_id, admitted })
    }
}

/// Lower one compiled graph into ordered GPU stages.
///
/// A linear primary chain may include direct auxiliary bindings or a local
/// key branch reduced to a single stage. Arbitrary masks need the DAG driver.
pub fn lower_effect_graph_to_gpu_pipeline(
    compiled: &CompiledEffectGraph,
) -> Result<CompiledEffectGpuPipeline, EffectGpuPlanBlocker> {
    let output = compiled.graph().output.ok_or(EffectGpuPlanBlocker::MissingOutput)?;
    if !compiled.domain_plan().blockers.is_empty() {
        return Err(EffectGpuPlanBlocker::ColorDomainBlocked {
            blockers: compiled.domain_plan().blockers.len(),
        });
    }
    if !compiled.domain_plan().transitions.is_empty() {
        return Err(EffectGpuPlanBlocker::UnsupportedColorDomainPlan {
            transitions: compiled.domain_plan().transitions.len(),
        });
    }

    let scheduled = compiled
        .schedule()
        .ordered_nodes
        .iter()
        .copied()
        .filter(|node_id| {
            let kind = compiled.graph().node(*node_id).map(|node| &node.kind);
            !matches!(kind, Some(EffectGraphNodeKind::Source))
                && !(matches!(kind, Some(EffectGraphNodeKind::ExternalInput { .. }))
                    && compiled.external_auxiliary_is_read_only(*node_id))
        })
        .collect::<Vec<_>>();

    let mut stages = Vec::new();
    let mut pending_operations = Vec::new();
    let mut pending_ids = Vec::new();
    let mut source_value = output;
    let mut previous = None;
    let mut processing_domain = None;

    let mut next = 0;
    while let Some(&head) = scheduled.get(next) {
        let index = next;
        let mut node_id = head;
        next += 1;
        let Some(node) = compiled.graph().node(node_id) else {
            return Err(EffectGpuPlanBlocker::DisconnectedChain { node_id });
        };
        let (input, op, domain, spatial_pass) = match &node.kind {
            EffectGraphNodeKind::UnaryEffect { input, op } => {
                require_gpu_f32(compiled, node_id)?;
                (
                    *input,
                    Some(op),
                    EffectColorDomain::SceneLinearRgb,
                    spatial_pass_for(op),
                )
            }
            EffectGraphNodeKind::DomainEffect { input, op, domain_contract } => {
                if let Some(producer) = crate::GpuMatteSelection::for_graph_op(op, *domain_contract)
                {
                    let branch = inline_key_matte(compiled, &scheduled[index..], *input, producer)?;
                    node_id = branch.output;
                    next = index + branch.consumed;
                    (
                        *input,
                        None,
                        EffectColorDomain::SceneLinearRgb,
                        Some(branch.pass),
                    )
                } else if domain_contract.input == domain_contract.output {
                    require_gpu_f32(compiled, node_id)?;
                    (
                        *input,
                        Some(op),
                        domain_contract.input,
                        spatial_pass_for(op),
                    )
                } else {
                    return Err(EffectGpuPlanBlocker::NonPreservingColorDomain {
                        node_id,
                        input: domain_contract.input,
                        output: domain_contract.output,
                    });
                }
            }
            EffectGraphNodeKind::AuxiliaryEffect {
                input,
                auxiliary,
                op,
                role,
                sampling,
                output_matte,
            } => {
                if *output_matte {
                    return Err(EffectGpuPlanBlocker::NonPreservingColorDomain {
                        node_id,
                        input: EffectColorDomain::SceneLinearRgb,
                        output: EffectColorDomain::AlphaMask,
                    });
                }
                let Some(EffectGraphNodeKind::ExternalInput { slot, .. }) =
                    compiled.graph().node(*auxiliary).map(|node| &node.kind)
                else {
                    return Err(EffectGpuPlanBlocker::UnsupportedTopology {
                        node_id,
                        kind: "graph_local_auxiliary",
                    });
                };
                require_gpu_f32(compiled, node_id)?;
                let pass = lower_auxiliary_spatial_pass(op, *role, *sampling, Some(*slot), false)
                    .ok_or(EffectGpuPlanBlocker::UnsupportedTopology {
                    node_id,
                    kind: "auxiliary_kernel",
                })?;
                (
                    *input,
                    Some(op),
                    EffectColorDomain::SceneLinearRgb,
                    Some(pass),
                )
            }
            EffectGraphNodeKind::MultiSource { input, sources, effect } => {
                require_gpu_f32(compiled, node_id)?;
                let pass = effect.gpu_pass(
                    sources,
                    |source| match compiled.graph().node(source).map(|node| &node.kind) {
                        Some(EffectGraphNodeKind::ExternalInput { slot, .. }) => Ok(*slot),
                        _ => Err(EffectGpuPlanBlocker::UnsupportedTopology {
                            node_id,
                            kind: "multi_source_input",
                        }),
                    },
                    || EffectGpuPlanBlocker::UnsupportedTopology {
                        node_id,
                        kind: "temporal_motion_window",
                    },
                )?;
                (*input, None, EffectColorDomain::SceneLinearRgb, Some(pass))
            }
            kind => {
                return Err(EffectGpuPlanBlocker::UnsupportedTopology {
                    node_id,
                    kind: node_kind_name(kind),
                });
            }
        };
        if index == 0 {
            source_value = input;
            previous = Some(input);
        }
        if Some(input) != previous {
            return Err(EffectGpuPlanBlocker::DisconnectedChain { node_id });
        }
        merge_processing_domain(&mut processing_domain, domain)?;

        match spatial_pass {
            Some(pass) => {
                flush_point_stage(&mut stages, &mut pending_operations, &mut pending_ids);
                stages.push(EffectGpuStage::Spatial { pass, node_id });
            }
            None => {
                let op = op.ok_or(EffectGpuPlanBlocker::UnsupportedTopology {
                    node_id,
                    kind: "missing_operation",
                })?;
                pending_operations.push(lower_point_op(node_id, op)?);
                pending_ids.push(node_id);
                if pending_operations.len() >= MAX_FUSED_GPU_EFFECT_OPS {
                    flush_point_stage(&mut stages, &mut pending_operations, &mut pending_ids);
                }
            }
        }
        previous = Some(node_id);
    }
    flush_point_stage(&mut stages, &mut pending_operations, &mut pending_ids);

    Ok(CompiledEffectGpuPipeline {
        stages,
        graph_signature: compiled.signature_hash(),
        graph_fingerprint: compiled.semantic_fingerprint(),
        source_value,
        output_value: output,
        processing_domain: processing_domain.unwrap_or(EffectColorDomain::SceneLinearRgb),
    })
}

fn flush_point_stage(
    stages: &mut Vec<EffectGpuStage>,
    operations: &mut Vec<EffectGpuPointOp>,
    node_ids: &mut Vec<EffectGraphNodeId>,
) {
    if operations.is_empty() {
        return;
    }
    stages.push(EffectGpuStage::PointOps {
        operations: std::mem::take(operations),
        node_ids: Arc::from(std::mem::take(node_ids)),
    });
}

/// The spatial pass for one render operation, if the renderer can execute it.
///
/// Deliberately conservative: a kernel is only listed here once the GPU math is
/// defined for it. Everything else keeps travelling through the CPU path.
pub fn spatial_pass_for(op: &EffectRenderOp) -> Option<EffectGpuSpatialPass> {
    match op {
        EffectRenderOp::Sharpen { amount } => {
            Some(EffectGpuSpatialPass::Sharpen { grade: crate::SharpenGrade::new(*amount)? })
        }
        EffectRenderOp::UnsharpMask { gain, radius, threshold } => {
            let radius = crate::unsharp_mask::unsharp_mask_kernel_radius(*radius)?;
            Some(EffectGpuSpatialPass::UnsharpMask {
                gain: if *gain <= crate::unsharp_mask::MIN_EFFECTIVE_GAIN {
                    0.0
                } else {
                    *gain
                },
                radius,
                threshold: threshold.max(0.0),
            })
        }
        EffectRenderOp::ThreeWayColor { grade } => {
            Some(EffectGpuSpatialPass::ThreeWayColor { grade: Arc::new(*grade) })
        }
        EffectRenderOp::PrismBlur { grade } => {
            Some(EffectGpuSpatialPass::PrismBlur { grade: *grade })
        }
        EffectRenderOp::ChromaticAberration { amount } => {
            Some(EffectGpuSpatialPass::ChromaticAberration { amount: *amount })
        }
        EffectRenderOp::GaussianBlur { radius } => Some(EffectGpuSpatialPass::GaussianBlur {
            grade: crate::GaussianBlurGrade::new(
                *radius,
                BoxBlurDirection::HorizontalAndVertical,
                1.,
            )
            .ok()?,
        }),
        EffectRenderOp::GaussianBlurControlled { grade } => {
            Some(EffectGpuSpatialPass::GaussianBlur { grade: *grade })
        }
        EffectRenderOp::BoxBlur { radius, iterations, direction, repeat_edge_pixels } => {
            Some(EffectGpuSpatialPass::BoxBlur {
                radius: *radius,
                iterations: *iterations,
                direction: *direction,
                repeat_edge_pixels: *repeat_edge_pixels,
            })
        }
        EffectRenderOp::DirectionalBlur { length, direction_degrees } => {
            Some(EffectGpuSpatialPass::DirectionalBlur {
                length: *length,
                direction_degrees: *direction_degrees,
            })
        }
        EffectRenderOp::FindEdges { grade } => {
            Some(EffectGpuSpatialPass::FindEdges { grade: *grade })
        }
        EffectRenderOp::Emboss { grade } => Some(EffectGpuSpatialPass::Emboss { grade: *grade }),
        EffectRenderOp::ColorEmboss { grade } => {
            Some(EffectGpuSpatialPass::ColorEmboss { grade: *grade })
        }
        EffectRenderOp::RadialBlur { grade } => {
            Some(EffectGpuSpatialPass::RadialBlur { grade: *grade })
        }
        EffectRenderOp::Offset { grade } => Some(EffectGpuSpatialPass::Offset { grade: *grade }),
        EffectRenderOp::Bulge { grade } => Some(EffectGpuSpatialPass::Bulge { grade: *grade }),
        EffectRenderOp::Plasma { grade } => Some(EffectGpuSpatialPass::Plasma {
            controls: Box::new(grade.gpu_controls()),
            sampling: None,
        }),
        EffectRenderOp::Twirl { grade } => Some(EffectGpuSpatialPass::Twirl { grade: *grade }),
        EffectRenderOp::Spherize { grade } => {
            Some(EffectGpuSpatialPass::Spherize { grade: *grade })
        }
        EffectRenderOp::Magnify { grade } => Some(EffectGpuSpatialPass::Magnify { grade: *grade }),
        EffectRenderOp::Dent { grade } => Some(EffectGpuSpatialPass::Dent { grade: *grade }),
        EffectRenderOp::Warp { grade } => Some(EffectGpuSpatialPass::Warp { grade: *grade }),
        EffectRenderOp::GridWarp { grade } => {
            Some(EffectGpuSpatialPass::GridWarp { grade: *grade })
        }
        EffectRenderOp::BezierWarp { grade } => {
            Some(EffectGpuSpatialPass::BezierWarp { grade: *grade })
        }
        EffectRenderOp::VrConverter { grade } => {
            Some(EffectGpuSpatialPass::VrConverter { grade: *grade })
        }
        EffectRenderOp::VrRotateSphere { grade } => {
            Some(EffectGpuSpatialPass::VrRotateSphere { grade: *grade })
        }
        EffectRenderOp::VrSphereToPlane { grade } => {
            Some(EffectGpuSpatialPass::VrSphereToPlane { grade: *grade })
        }
        EffectRenderOp::VrProject2D { grade } => {
            Some(EffectGpuSpatialPass::VrProject2D { grade: *grade })
        }
        EffectRenderOp::WireRemoval { grade } => {
            Some(EffectGpuSpatialPass::WireRemoval { grade: *grade })
        }
        EffectRenderOp::SimpleWireRemoval { grade, frame_shift: None }
            if grade.style().is_spatial() =>
        {
            Some(EffectGpuSpatialPass::SimpleWireRemoval { grade: *grade })
        }
        EffectRenderOp::RoughenEdges { grade } => {
            Some(EffectGpuSpatialPass::RoughenEdges { grade: *grade })
        }
        EffectRenderOp::Convolution { grade } => {
            Some(EffectGpuSpatialPass::Convolution { grade: *grade })
        }
        EffectRenderOp::CropControlled { grade } if grade.zoom() => {
            Some(EffectGpuSpatialPass::CropZoom { grade: *grade })
        }
        EffectRenderOp::Mirror { grade } => Some(EffectGpuSpatialPass::Mirror { grade: *grade }),
        EffectRenderOp::PolarCoordinates { grade } => {
            Some(EffectGpuSpatialPass::PolarCoordinates { grade: *grade })
        }
        EffectRenderOp::LensDistortion { grade } => {
            Some(EffectGpuSpatialPass::LensDistortion { grade: *grade })
        }
        EffectRenderOp::Flip { grade } => Some(EffectGpuSpatialPass::Flip { grade: *grade }),
        EffectRenderOp::Ripple { grade } => Some(EffectGpuSpatialPass::Ripple { grade: *grade }),
        EffectRenderOp::WaveWarp { grade } => {
            Some(EffectGpuSpatialPass::WaveWarp { grade: *grade })
        }
        EffectRenderOp::Transform { grade } => {
            Some(EffectGpuSpatialPass::Transform { grade: *grade })
        }
        EffectRenderOp::StabilizationWarp { warp } => {
            Some(EffectGpuSpatialPass::StabilizationWarp { warp: warp.sampling() })
        }
        EffectRenderOp::CornerPin { grade } => {
            Some(EffectGpuSpatialPass::CornerPin { grade: *grade })
        }
        EffectRenderOp::TurbulentDisplace { grade } => {
            Some(EffectGpuSpatialPass::TurbulentDisplace { grade: *grade })
        }
        EffectRenderOp::Deband { grade } => Some(EffectGpuSpatialPass::Deband { grade: *grade }),
        EffectRenderOp::Glow { grade } => Some(EffectGpuSpatialPass::Glow { grade: *grade }),
        EffectRenderOp::FractalNoise { grade } => {
            Some(EffectGpuSpatialPass::FractalNoise { grade: *grade })
        }
        EffectRenderOp::ScreenKeyer { grade } => {
            Some(EffectGpuSpatialPass::ScreenKeyer { grade: *grade })
        }
        EffectRenderOp::MatteRefine { grade } => {
            Some(EffectGpuSpatialPass::MatteRefine { grade: *grade })
        }
        EffectRenderOp::Choker { grade } => Some(EffectGpuSpatialPass::Choker { grade: *grade }),
        EffectRenderOp::Minimax { grade } => Some(EffectGpuSpatialPass::Minimax { grade: *grade }),
        EffectRenderOp::LensFlare { grade } => {
            Some(EffectGpuSpatialPass::LensFlare { grade: *grade })
        }
        EffectRenderOp::IntegratedColor { grade } => {
            Some(EffectGpuSpatialPass::IntegratedColor { grade: Arc::new(*grade) })
        }
        EffectRenderOp::ShadowHighlight { grade } => {
            Some(EffectGpuSpatialPass::ShadowHighlight { grade: *grade })
        }
        EffectRenderOp::FilmGrain { grade } => grade
            .calibration()
            .is_none()
            .then(|| EffectGpuSpatialPass::FilmGrain { grade: Arc::new(*grade), origin: [0, 0] }),
        EffectRenderOp::Split { grade } => Some(EffectGpuSpatialPass::Split { grade: *grade }),
        EffectRenderOp::EyedropperFill { grade } => {
            Some(EffectGpuSpatialPass::EyedropperFill { grade: *grade })
        }
        EffectRenderOp::LinearColorKey { grade } => {
            Some(EffectGpuSpatialPass::LinearColorKey { grade: *grade })
        }
        EffectRenderOp::ColorOffset { grade } => {
            Some(EffectGpuSpatialPass::ColorOffset { grade: *grade })
        }
        EffectRenderOp::ChannelBlur { grade } => {
            Some(EffectGpuSpatialPass::ChannelBlur { grade: *grade })
        }
        // Admission is deliberately radius-agnostic: the renderer rejects radii
        // above the GPU cap while the chain is still being planned.
        EffectRenderOp::Median { grade } => Some(EffectGpuSpatialPass::Median { grade: *grade }),
        EffectRenderOp::GamutLimiter { grade } => {
            Some(EffectGpuSpatialPass::GamutLimiter { grade: Arc::new(*grade) })
        }
        EffectRenderOp::SelectiveColor { grade } => {
            Some(EffectGpuSpatialPass::SelectiveColor { grade: *grade })
        }
        EffectRenderOp::PixelBurst { grade } => {
            Some(EffectGpuSpatialPass::PixelBurst { grade: *grade })
        }
        EffectRenderOp::ParticleSystem { particles, blend, paths } => {
            Some(EffectGpuSpatialPass::ParticleSystem {
                texture: None,
                particles: Arc::clone(particles),
                paths: paths.clone(),
                blend: *blend,
                sampling: None,
            })
        }
        EffectRenderOp::ContourLights { grade, masks }
            if grade.stroke() == crate::ContourLightsStrokeSource::MaskPaths =>
        {
            Some(EffectGpuSpatialPass::ContourLightsPath {
                grade: Arc::new(*grade),
                masks: masks.clone(),
            })
        }
        EffectRenderOp::MotionWarp { grade } => {
            Some(EffectGpuSpatialPass::MotionWarp { grade: Arc::clone(grade) })
        }
        EffectRenderOp::PointTrails { grade } => {
            Some(EffectGpuSpatialPass::PointTrails { grade: Arc::clone(grade), sampling: None })
        }
        EffectRenderOp::MaskPathStroke { geometry } => Some(EffectGpuSpatialPass::MaskPathStroke {
            geometry: Arc::clone(geometry),
            sampling: None,
        }),
        EffectRenderOp::Stroke { grade } => Some(EffectGpuSpatialPass::Stroke { grade: *grade }),
        // Admission is deliberately radius-agnostic: the renderer rejects radii
        // above the GPU cap while the chain is still being planned.
        EffectRenderOp::DustScratches { grade } => {
            Some(EffectGpuSpatialPass::DustScratches { grade: *grade })
        }
        // Admission is deliberately radius-agnostic: the renderer validates the
        // three-scratch geometry while the chain is still being planned.
        EffectRenderOp::KeyCleaner { grade } => {
            Some(EffectGpuSpatialPass::KeyCleaner { grade: *grade })
        }
        EffectRenderOp::BilateralBlur { grade } => {
            Some(EffectGpuSpatialPass::BilateralBlur { grade: *grade })
        }
        EffectRenderOp::SmartBlur { grade } => {
            Some(EffectGpuSpatialPass::SmartBlur { grade: *grade })
        }
        EffectRenderOp::SpatialGrain { grade } => grade
            .calibration()
            .is_none()
            .then_some(EffectGpuSpatialPass::SpatialGrain { grade: *grade }),
        EffectRenderOp::Deinterlace { grade } => {
            Some(EffectGpuSpatialPass::Deinterlace { grade: *grade })
        }
        EffectRenderOp::Watercolor { grade } => {
            Some(EffectGpuSpatialPass::Watercolor { grade: *grade })
        }
        EffectRenderOp::Abstraction { grade } => {
            Some(EffectGpuSpatialPass::Abstraction { grade: *grade })
        }
        EffectRenderOp::Cartoon { grade } => Some(EffectGpuSpatialPass::Cartoon { grade: *grade }),
        EffectRenderOp::FilmLook { grade } => {
            Some(EffectGpuSpatialPass::FilmLook { grade: *grade })
        }
        EffectRenderOp::Mosaic { grade } => Some(EffectGpuSpatialPass::Mosaic { grade: *grade }),
        EffectRenderOp::AutoCorrect { grade } if grade.execution_admission().is_ok() => {
            Some(EffectGpuSpatialPass::AutoCorrect { grade: *grade })
        }
        EffectRenderOp::PaintBucket { grade } => {
            Some(EffectGpuSpatialPass::PaintBucket { grade: *grade })
        }
        EffectRenderOp::SphereGrid { grade } => {
            Some(EffectGpuSpatialPass::SphereGrid { grade: *grade })
        }
        EffectRenderOp::Equalize { grade } => {
            Some(EffectGpuSpatialPass::Equalize { grade: *grade })
        }
        EffectRenderOp::Scatter { grade } => Some(EffectGpuSpatialPass::Scatter { grade: *grade }),
        EffectRenderOp::BrushStrokes { grade } => {
            Some(EffectGpuSpatialPass::BrushStrokes { grade: *grade })
        }
        EffectRenderOp::Bevel { grade } => Some(EffectGpuSpatialPass::Bevel { grade: *grade }),
        EffectRenderOp::Kaleidoscope { grade } => {
            Some(EffectGpuSpatialPass::Kaleidoscope { grade: *grade })
        }
        EffectRenderOp::MotionTile { grade } => {
            Some(EffectGpuSpatialPass::MotionTile { grade: *grade })
        }
        EffectRenderOp::DropShadow { grade } => {
            Some(EffectGpuSpatialPass::DropShadow { grade: *grade })
        }
        EffectRenderOp::RadialShadow { grade } => {
            Some(EffectGpuSpatialPass::RadialShadow { grade: *grade })
        }
        EffectRenderOp::PictureInPicture { grade } => {
            Some(EffectGpuSpatialPass::PictureInPicture { grade: *grade })
        }
        EffectRenderOp::InnerOuterKey { grade } => {
            Some(EffectGpuSpatialPass::InnerOuterKey { grade: *grade })
        }
        EffectRenderOp::ZoomBlur { grade } => {
            Some(EffectGpuSpatialPass::ZoomBlur { grade: *grade })
        }
        EffectRenderOp::PageTurn { grade } => {
            Some(EffectGpuSpatialPass::PageTurn { grade: *grade })
        }
        EffectRenderOp::Highlight { grade } => {
            Some(EffectGpuSpatialPass::Highlight { grade: *grade })
        }
        EffectRenderOp::ChromaticAberrationRemoval { grade } => {
            Some(EffectGpuSpatialPass::ChromaticAberrationRemoval {
                grade: *grade,
                render_scale: 1.0,
            })
        }
        EffectRenderOp::Basic3D { grade } => Some(EffectGpuSpatialPass::Basic3D { grade: *grade }),
        EffectRenderOp::CameraView { grade } => {
            Some(EffectGpuSpatialPass::CameraView { grade: *grade })
        }
        EffectRenderOp::BlankingFill { grade } => {
            Some(EffectGpuSpatialPass::BlankingFill { grade: *grade })
        }
        EffectRenderOp::GrowBounds { grade } => {
            Some(EffectGpuSpatialPass::GrowBounds { grade: *grade })
        }
        EffectRenderOp::Smear { grade } => {
            Some(EffectGpuSpatialPass::Smear { grade: Arc::clone(grade), sampling: None })
        }
        EffectRenderOp::Reshape { grade } => {
            Some(EffectGpuSpatialPass::Reshape { grade: Arc::clone(grade), sampling: None })
        }
        EffectRenderOp::DetailPreservingUpscale { grade } => {
            Some(EffectGpuSpatialPass::DetailPreservingUpscale { grade: *grade })
        }
        EffectRenderOp::VectorBlur { grade } => Some(EffectGpuSpatialPass::VectorBlur {
            grade: *grade,
            sampling: None,
            auxiliary: None,
            external_slot: None,
        }),
        EffectRenderOp::LightRays { grade } => {
            Some(EffectGpuSpatialPass::LightRays { grade: Arc::clone(grade), sampling: None })
        }
        EffectRenderOp::AdvancedLightning { grade } => {
            Some(EffectGpuSpatialPass::AdvancedLightning {
                grade: Arc::clone(grade),
                sampling: None,
            })
        }
        EffectRenderOp::Paint { grade } => {
            Some(EffectGpuSpatialPass::Paint { grade: Arc::clone(grade), sampling: None })
        }
        EffectRenderOp::Liquify { grade } => {
            Some(EffectGpuSpatialPass::Liquify { grade: Arc::clone(grade), sampling: None })
        }
        EffectRenderOp::DeadPixelFixer { grade } => {
            Some(EffectGpuSpatialPass::DeadPixelFixer { grade: Arc::clone(grade), sampling: None })
        }
        EffectRenderOp::OcioColorSpaceTransform { route } => {
            Some(EffectGpuSpatialPass::OcioColorSpaceTransform { route: Arc::clone(route) })
        }
        EffectRenderOp::FilmDamage { grade } => {
            Some(EffectGpuSpatialPass::FilmDamage { grade: Arc::clone(grade), sampling: None })
        }
        EffectRenderOp::CameraLensBlur { grade } => Some(EffectGpuSpatialPass::CameraLensBlur {
            grade: Arc::clone(grade),
            sampling: None,
            auxiliary: None,
            external_slot: None,
        }),
        EffectRenderOp::EnvironmentMap { grade } => Some(EffectGpuSpatialPass::EnvironmentMap {
            grade: Arc::clone(grade),
            sampling: None,
            auxiliary: None,
            external_slot: None,
        }),
        EffectRenderOp::SurfaceMap { grade } => Some(EffectGpuSpatialPass::SurfaceMap {
            grade: Arc::clone(grade),
            sampling: None,
            auxiliary: None,
            external_slot: None,
        }),
        EffectRenderOp::LightingEffects { grade } => Some(EffectGpuSpatialPass::LightingEffects {
            grade: Arc::clone(grade),
            sampling: None,
            auxiliary: None,
            external_slot: None,
        }),
        EffectRenderOp::Glass { grade, lighting, projection } => {
            Some(EffectGpuSpatialPass::Glass {
                grade: *grade,
                lighting: lighting.clone(),
                projection: *projection,
                sampling: None,
                auxiliary: None,
                external_slot: None,
            })
        }
        EffectRenderOp::SetMatte { grade } => Some(EffectGpuSpatialPass::SetMatte {
            grade: *grade,
            sampling: None,
            external_slot: None,
            output_matte: false,
        }),
        EffectRenderOp::DisplacementMap { .. } => None,
        EffectRenderOp::AmbientOcclusion { .. }
        | EffectRenderOp::ChannelExtract { .. }
        | EffectRenderOp::MultiIdMatte { .. }
        | EffectRenderOp::DataMatte { .. }
        | EffectRenderOp::FieldDepth { .. } => None,
        EffectRenderOp::DepthBlur { .. } => None,
        // A difference matte always reads a second raster, so a unary node has
        // no slot to lower; the auxiliary path supplies one.
        EffectRenderOp::DifferenceMatte { .. } => None,
        // A blend always reads a second raster, so a unary node has no slot to
        // lower; the auxiliary path supplies one.
        EffectRenderOp::Blend { .. } => None,
        // Compound arithmetic also reads a second raster, so a unary node has no
        // slot to lower; the auxiliary path supplies one.
        EffectRenderOp::CompoundArithmetic { .. } => None,
        EffectRenderOp::Calculations { .. } => None,
        EffectRenderOp::SetChannels { .. } => None,
        EffectRenderOp::AnaglyphStereo { .. } => None,
        EffectRenderOp::CleanPlate { .. } => None,
        // Compound blur also reads a second raster, so a unary node has no slot
        // to lower; the auxiliary path supplies one.
        EffectRenderOp::CompoundBlur { .. } => None,
        EffectRenderOp::Texturize { .. } => None,
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{compile_reference_render_graph, EffectGraphBuilderState};
    use crate::InvertChannels;

    fn invert() -> EffectRenderOp {
        EffectRenderOp::Invert {
            channels: InvertChannels::Rgb,
            blend_with_original: 0.0,
        }
    }

    fn compile(builder: EffectGraphBuilderState) -> CompiledEffectGraph {
        let compiled =
            compile_reference_render_graph(builder.finish()).expect("valid reference graph");
        Arc::unwrap_or_clone(compiled)
    }

    #[test]
    fn point_only_graph_lowers_to_one_fused_stage() {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::Vignette { intensity: 0.5, feather: 0.4 });
        builder.append_unary(invert());
        let pipeline =
            lower_effect_graph_to_gpu_pipeline(&compile(builder)).expect("point-only pipeline");

        assert_eq!(pipeline.stages().len(), 1);
        assert_eq!(pipeline.point_operation_count(), 2);
        assert_eq!(pipeline.spatial_stage_count(), 0);
        assert_eq!(
            pipeline.processing_domain(),
            EffectColorDomain::SceneLinearRgb
        );
    }

    #[test]
    fn unsharp_mask_lowers_with_the_cpu_gaussian_halo() {
        let mut builder = EffectGraphBuilderState::new();
        let radius = 23.75;
        builder.append_unary(EffectRenderOp::UnsharpMask { gain: 1.2, radius, threshold: 0.03 });
        let pipeline = lower_effect_graph_to_gpu_pipeline(&compile(builder)).unwrap();
        let [EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
            panic!("expected a dedicated unsharp mask pass");
        };
        assert!(matches!(pass, EffectGpuSpatialPass::UnsharpMask { .. }));
        let halo = crate::adjustment::gaussian_blur_input_halo(radius).unwrap();
        assert!(halo > 0);
        assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (halo, halo));
    }

    #[test]
    fn spatial_pass_splits_the_pipeline_and_keeps_graph_order() {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(invert());
        builder.append_unary(EffectRenderOp::BoxBlur {
            radius: 4.0,
            iterations: 2,
            direction: BoxBlurDirection::Horizontal,
            repeat_edge_pixels: false,
        });
        builder.append_unary(invert());
        let graph = compile(builder);
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).expect("spatial pipeline");

        let stages = pipeline.stages();
        assert_eq!(stages.len(), 3);
        assert!(matches!(stages[0], EffectGpuStage::PointOps { .. }));
        assert_eq!(
            stages[1],
            EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::BoxBlur {
                    radius: 4.0,
                    iterations: 2,
                    direction: BoxBlurDirection::Horizontal,
                    repeat_edge_pixels: false,
                },
                node_id: graph.schedule().ordered_nodes[2],
            }
        );
        assert!(matches!(stages[2], EffectGpuStage::PointOps { .. }));
        assert_eq!(pipeline.spatial_stage_count(), 1);
        assert_eq!(pipeline.point_operation_count(), 2);
    }

    #[test]
    fn directional_blur_lowers_to_one_spatial_stage() {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::DirectionalBlur {
            length: 12.5,
            direction_degrees: 135.0,
        });
        let pipeline =
            lower_effect_graph_to_gpu_pipeline(&compile(builder)).expect("directional pipeline");

        assert_eq!(pipeline.stages().len(), 1);
        assert_eq!(
            pipeline.stages()[0],
            EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::DirectionalBlur {
                    length: 12.5,
                    direction_degrees: 135.0,
                },
                node_id: pipeline.output_value(),
            }
        );
    }

    #[test]
    fn dust_scratches_maps_to_the_dedicated_spatial_pass() {
        let grade = crate::DustScratchesGrade::new(2.0, 0.1, 0.0).expect("valid grade");
        let op = EffectRenderOp::DustScratches { grade };
        let pass = spatial_pass_for(&op).expect("dust & scratches runs as a spatial pass");
        assert_eq!(pass, EffectGpuSpatialPass::DustScratches { grade });
        assert_eq!(pass.name(), "dust_scratches");
        // The halo is the authored reach, not the GPU admission cap: a radius
        // of four still widens the tile before the renderer refuses the pass.
        assert_eq!(pass.horizontal_halo(), crate::DUST_SCRATCHES_MAX_RADIUS);
        assert_eq!(pass.vertical_halo(), crate::DUST_SCRATCHES_MAX_RADIUS);

        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(op);
        let pipeline =
            lower_effect_graph_to_gpu_pipeline(&compile(builder)).expect("repair pipeline");
        assert_eq!(
            pipeline.stages(),
            &[EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::DustScratches { grade },
                node_id: pipeline.output_value(),
            }]
        );
    }

    #[test]
    fn dust_scratches_wide_radius_stays_in_the_gpu_plan_until_admission() {
        // The effects plan is radius-agnostic: every authored radius lowers to the
        // same single spatial stage, and `gpu_supported` is the flag the
        // renderer's admission gate reads. Dropping the node here would hide the
        // refusal from `texture_pass_count` and turn it into a missing pass.
        for (radius, supported) in [(1.0_f32, true), (3.0, true), (4.0, false), (255.0, false)] {
            let grade = crate::DustScratchesGrade::new(radius, 0.0, 0.0).expect("valid grade");
            assert_eq!(grade.gpu_supported(), supported, "radius {radius}");
            let mut builder = EffectGraphBuilderState::new();
            builder.append_unary(EffectRenderOp::DustScratches { grade });
            let pipeline =
                lower_effect_graph_to_gpu_pipeline(&compile(builder)).expect("repair pipeline");
            assert_eq!(
                pipeline.stages(),
                &[EffectGpuStage::Spatial {
                    pass: EffectGpuSpatialPass::DustScratches { grade },
                    node_id: pipeline.output_value(),
                }],
                "radius {radius}"
            );
        }
    }

    #[test]
    fn key_cleaner_maps_to_the_dedicated_spatial_pass() {
        let grade = crate::KeyCleanerGrade::new(3.0, 0.5, 40.0, 100.0).expect("valid grade");
        let op = EffectRenderOp::KeyCleaner { grade };
        let pass = spatial_pass_for(&op).expect("the key cleaner runs as a spatial pass");
        assert_eq!(pass, EffectGpuSpatialPass::KeyCleaner { grade });
        assert_eq!(pass.name(), "key_cleaner");
        // The erosion window is clipped, not tiled, so the reach is unbounded in
        // both directions and the renderer has to keep the whole frame.
        assert_eq!(pass.horizontal_halo(), u32::MAX);
        assert_eq!(pass.vertical_halo(), u32::MAX);

        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(op);
        let pipeline =
            lower_effect_graph_to_gpu_pipeline(&compile(builder)).expect("key cleaner pipeline");
        assert_eq!(
            pipeline.stages(),
            &[EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::KeyCleaner { grade },
                node_id: pipeline.output_value(),
            }]
        );
    }

    #[test]
    fn key_cleaner_between_point_ops_is_three_stages() {
        let grade = crate::KeyCleanerGrade::new(3.0, 0.0, 0.0, 100.0).expect("valid grade");
        let palette_map = || {
            crate::PaletteMapGrade::new(crate::PaletteMapSettings::default())
                .expect("the documented palette_map settings are valid")
        };
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::PaletteMap { grade: palette_map() });
        builder.append_unary(EffectRenderOp::KeyCleaner { grade });
        builder.append_unary(EffectRenderOp::PaletteMap { grade: palette_map() });
        let graph = compile(builder);
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).expect("mixed pipeline");

        let stages = pipeline.stages();
        assert_eq!(stages.len(), 3);
        assert!(matches!(stages[0], EffectGpuStage::PointOps { .. }));
        assert_eq!(
            stages[1],
            EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::KeyCleaner { grade },
                node_id: graph.schedule().ordered_nodes[2],
            }
        );
        assert!(matches!(stages[2], EffectGpuStage::PointOps { .. }));
        assert_eq!(pipeline.spatial_stage_count(), 1);
    }

    #[test]
    fn smart_blur_maps_to_the_dedicated_spatial_pass() {
        let grade = crate::SmartBlurGrade::new(3.0, 25.0, crate::SmartBlurMode::Normal)
            .expect("valid grade");
        let op = EffectRenderOp::SmartBlur { grade };
        let pass = spatial_pass_for(&op).expect("smart blur runs as a spatial pass");
        assert_eq!(pass, EffectGpuSpatialPass::SmartBlur { grade });
        assert_eq!(pass.name(), "smart_blur");
        // The window is the authored radius plus the fractional tap, and the
        // authoring ceiling of 100 bounds it at 101.
        assert_eq!(pass.horizontal_halo(), 4);
        assert_eq!(pass.vertical_halo(), 4);
        let wide = crate::SmartBlurGrade::new(100.0, 25.0, crate::SmartBlurMode::Normal)
            .expect("valid grade");
        assert_eq!(
            EffectGpuSpatialPass::SmartBlur { grade: wide }.horizontal_halo(),
            101
        );

        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(op);
        let pipeline =
            lower_effect_graph_to_gpu_pipeline(&compile(builder)).expect("smart blur pipeline");
        assert_eq!(
            pipeline.stages(),
            &[EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::SmartBlur { grade },
                node_id: pipeline.output_value(),
            }]
        );
    }

    #[test]
    fn deinterlace_maps_to_the_dedicated_spatial_pass() {
        let grade = crate::DeinterlaceGrade::new(250.0).expect("valid grade");
        let op = EffectRenderOp::Deinterlace { grade };
        let pass = spatial_pass_for(&op).expect("deinterlace runs as a spatial pass");
        assert_eq!(pass, EffectGpuSpatialPass::Deinterlace { grade });
        assert_eq!(pass.name(), "deinterlace");
        // The rebuild reads two retained rows per tap and never leaves the
        // column, so the reach is purely vertical.
        assert_eq!(pass.horizontal_halo(), 0);
        assert_eq!(pass.vertical_halo(), 3);
        let wide = crate::DeinterlaceGrade::new(1000.0).expect("valid grade");
        assert_eq!(wide.taps(), 4);
        assert_eq!(
            EffectGpuSpatialPass::Deinterlace { grade: wide }.vertical_halo(),
            7
        );

        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(op);
        let pipeline =
            lower_effect_graph_to_gpu_pipeline(&compile(builder)).expect("deinterlace pipeline");
        assert_eq!(
            pipeline.stages(),
            &[EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::Deinterlace { grade },
                node_id: pipeline.output_value(),
            }]
        );
    }

    #[test]
    fn watercolor_maps_to_the_dedicated_spatial_pass() {
        let grade =
            crate::WatercolorGrade::new(crate::WatercolorChannel::Red, 0.5).expect("valid grade");
        let op = EffectRenderOp::Watercolor { grade };
        let pass = spatial_pass_for(&op).expect("watercolor runs as a spatial pass");
        assert_eq!(pass, EffectGpuSpatialPass::Watercolor { grade });
        assert_eq!(pass.name(), "watercolor");
        // The square window reaches the authored radius on both axes.
        assert_eq!(pass.horizontal_halo(), 3);
        assert_eq!(pass.vertical_halo(), 3);

        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(op);
        let pipeline =
            lower_effect_graph_to_gpu_pipeline(&compile(builder)).expect("watercolor pipeline");
        assert_eq!(
            pipeline.stages(),
            &[EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::Watercolor { grade },
                node_id: pipeline.output_value(),
            }]
        );
    }

    #[test]
    fn abstraction_maps_to_the_dedicated_spatial_pass() {
        let parameters = crate::AbstractionParameters {
            blur: 0.5,
            bins: 4.0,
            ..crate::AbstractionParameters::default()
        };
        let grade = crate::AbstractionGrade::new(parameters).expect("valid grade");
        let op = EffectRenderOp::Abstraction { grade };
        let pass = spatial_pass_for(&op).expect("abstraction runs as a spatial pass");
        assert_eq!(pass, EffectGpuSpatialPass::Abstraction { grade });
        assert_eq!(pass.name(), "abstraction");
        // The blur radius plus the one-pixel edge gradient reach both axes.
        assert_eq!(pass.horizontal_halo(), 5);
        assert_eq!(pass.vertical_halo(), 5);

        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(op);
        let pipeline =
            lower_effect_graph_to_gpu_pipeline(&compile(builder)).expect("abstraction pipeline");
        assert_eq!(
            pipeline.stages(),
            &[EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::Abstraction { grade },
                node_id: pipeline.output_value(),
            }]
        );
    }

    #[test]
    fn cartoon_maps_to_the_dedicated_spatial_pass() {
        let parameters = crate::CartoonParameters {
            detail_radius: 0.5,
            width: 2.0,
            ..crate::CartoonParameters::default()
        };
        let grade = crate::CartoonGrade::new(parameters).expect("valid grade");
        let op = EffectRenderOp::Cartoon { grade };
        let pass = spatial_pass_for(&op).expect("cartoon runs as a spatial pass");
        assert_eq!(pass, EffectGpuSpatialPass::Cartoon { grade });
        assert_eq!(pass.name(), "cartoon");
        // One pixel of radius, two of edge width and the one-pixel reach both
        // axes share.
        assert_eq!(pass.horizontal_halo(), 4);
        assert_eq!(pass.vertical_halo(), 4);

        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(op);
        let pipeline =
            lower_effect_graph_to_gpu_pipeline(&compile(builder)).expect("cartoon pipeline");
        assert_eq!(
            pipeline.stages(),
            &[EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::Cartoon { grade },
                node_id: pipeline.output_value(),
            }]
        );
    }

    #[test]
    fn long_point_runs_open_additional_fused_stages() {
        let mut builder = EffectGraphBuilderState::new();
        for _ in 0..(MAX_FUSED_GPU_EFFECT_OPS + 1) {
            builder.append_unary(invert());
        }
        let pipeline =
            lower_effect_graph_to_gpu_pipeline(&compile(builder)).expect("long point pipeline");

        assert_eq!(pipeline.stages().len(), 2);
        assert_eq!(
            pipeline.stages()[0].point_operation_count(),
            MAX_FUSED_GPU_EFFECT_OPS
        );
        assert_eq!(pipeline.stages()[1].point_operation_count(), 1);
    }

    #[test]
    fn gaussian_blur_has_a_spatial_kernel_but_cannot_be_fused_as_a_point_op() {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::GaussianBlur { radius: 4.0 });
        let graph = compile(builder);
        assert!(matches!(
            crate::lower_effect_graph_to_gpu_plan(&graph),
            Err(EffectGpuPlanBlocker::UnsupportedOperation { op: "gaussian_blur", .. })
        ));
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        assert!(
            matches!(pipeline.stages(), [EffectGpuStage::Spatial {pass:EffectGpuSpatialPass::GaussianBlur{grade},..}]
            if grade.radius()==4. && grade.is_legacy_default())
        );
    }

    #[test]
    fn kernels_without_gpu_math_still_fail_closed() {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(crate::graph::cpu_only_test_processor());
        let error =
            lower_effect_graph_to_gpu_pipeline(&compile(builder)).expect_err("CPU-only kernel");
        assert!(matches!(
            error,
            EffectGpuPlanBlocker::NodeExecutionModeNotAdmitted { .. }
        ));
    }

    #[test]
    fn equalize_lowers_to_a_whole_frame_histogram_for_each_mode() {
        for mode in crate::EqualizeMode::ALL {
            let grade = crate::EqualizeGrade::new(mode, 63.5).unwrap();
            let op = EffectRenderOp::Equalize { grade };
            assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
            let mut builder = EffectGraphBuilderState::new();
            builder.append_unary(op);
            let graph = compile(builder);
            let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
            let [EffectGpuStage::Spatial { pass, node_id }] = pipeline.stages() else {
                panic!("expected a single global histogram stage")
            };
            assert!(
                matches!(pass,EffectGpuSpatialPass::Equalize { grade: actual } if *actual==grade)
            );
            assert_eq!(pass.name(), "equalize");
            assert_eq!(
                (pass.horizontal_halo(), pass.vertical_halo()),
                (u32::MAX, u32::MAX)
            );
            assert_eq!(
                graph.node_execution_modes(*node_id),
                Some(
                    crate::EffectExecutionModes::CPU_F32
                        .union(crate::EffectExecutionModes::GPU_F32)
                )
            );
            assert_eq!(
                graph.execution_envelope().aggregate().roi_propagation,
                crate::EffectRoiPropagation::FullFrame
            );
        }
    }

    #[test]
    fn eyedropper_fill_reduces_each_window_between_point_stages() {
        for mode in crate::AverageMode::ALL {
            let grade = crate::EyedropperFillGrade::new([128.; 2], 10., mode, false, 0.5).unwrap();
            let mut builder = EffectGraphBuilderState::new();
            builder.append_unary(invert());
            builder.append_unary(EffectRenderOp::EyedropperFill { grade });
            builder.append_unary(invert());
            let plan = lower_effect_graph_to_gpu_pipeline(&compile(builder)).unwrap();
            let [EffectGpuStage::PointOps { .. }, EffectGpuStage::Spatial { pass, .. }, EffectGpuStage::PointOps { .. }] =
                plan.stages()
            else {
                panic!("expected one reduction between point stages");
            };
            assert!(matches!(
                pass,
                EffectGpuSpatialPass::EyedropperFill { grade: actual } if *actual == grade
            ));
            assert_eq!(pass.name(), "eyedropper_fill");
            assert_eq!(pass.horizontal_halo(), u32::MAX);
            assert_eq!(pass.vertical_halo(), u32::MAX);
        }
    }

    #[test]
    fn remapping_kernels_lower_to_their_own_spatial_stages() {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(invert());
        builder.append_unary(EffectRenderOp::Twirl {
            grade: crate::TwirlGrade::new(180.0, 50.0, [8.0, 6.0]).expect("valid twirl"),
        });
        builder.append_unary(EffectRenderOp::PolarCoordinates {
            grade: crate::PolarCoordinatesGrade::new(
                crate::PolarConversion::RectToPolar,
                crate::PolarInterpolation::Bilinear,
            ),
        });
        let pipeline =
            lower_effect_graph_to_gpu_pipeline(&compile(builder)).expect("remap pipeline");

        assert_eq!(pipeline.stages().len(), 3);
        assert_eq!(pipeline.spatial_stage_count(), 2);
        let names: Vec<&'static str> = pipeline
            .stages()
            .iter()
            .filter_map(|stage| match stage {
                EffectGpuStage::Spatial { pass, .. } => Some(pass.name()),
                EffectGpuStage::PointOps { .. } => None,
            })
            .collect();
        assert_eq!(names, ["twirl", "polar_coordinates"]);
        for stage in pipeline.stages().iter().filter(|stage| stage.is_spatial()) {
            let EffectGpuStage::Spatial { pass, .. } = stage else {
                unreachable!("filtered to spatial stages");
            };
            // Remapping kernels read anywhere in the frame, so no local halo
            // can describe them.
            assert_eq!(pass.horizontal_halo(), u32::MAX);
            assert_eq!(pass.vertical_halo(), u32::MAX);
        }
    }
    #[test]
    fn choker_lowers_to_a_full_frame_spatial_stage() {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(invert());
        builder.append_unary(EffectRenderOp::Choker {
            grade: crate::ChokerGrade::new(2.5).expect("valid choker"),
        });
        let pipeline =
            lower_effect_graph_to_gpu_pipeline(&compile(builder)).expect("choker pipeline");

        assert_eq!(pipeline.spatial_stage_count(), 1);
        let pass = pipeline
            .stages()
            .iter()
            .find_map(|stage| match stage {
                EffectGpuStage::Spatial { pass, .. } => Some(pass.clone()),
                EffectGpuStage::PointOps { .. } => None,
            })
            .expect("choker emits a spatial stage");
        assert_eq!(pass.name(), "choker");
        // Alpha morphology reads the whole frame, so no local halo bounds it.
        assert_eq!(pass.horizontal_halo(), u32::MAX);
        assert_eq!(pass.vertical_halo(), u32::MAX);
    }

    #[test]
    fn minimax_lowers_to_a_full_frame_spatial_stage() {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(invert());
        builder.append_unary(EffectRenderOp::Minimax {
            grade: crate::MinimaxGrade::new(
                3.0,
                crate::MinimaxOperation::MinimumThenMaximum,
                crate::MinimaxChannel::Alpha,
                crate::MinimaxDirection::Both,
                1.0,
            )
            .expect("valid minimax"),
        });
        let pipeline =
            lower_effect_graph_to_gpu_pipeline(&compile(builder)).expect("minimax pipeline");

        assert_eq!(pipeline.spatial_stage_count(), 1);
        let pass = pipeline
            .stages()
            .iter()
            .find_map(|stage| match stage {
                EffectGpuStage::Spatial { pass, .. } => Some(pass.clone()),
                EffectGpuStage::PointOps { .. } => None,
            })
            .expect("minimax emits a spatial stage");
        assert_eq!(pass.name(), "minimax");
        // The window is bounded only by the frame, so no local halo applies.
        assert_eq!(pass.horizontal_halo(), u32::MAX);
        assert_eq!(pass.vertical_halo(), u32::MAX);
    }

    #[test]
    fn channel_blur_lowers_to_a_full_frame_spatial_stage() {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(invert());
        builder.append_unary(EffectRenderOp::ChannelBlur {
            grade: crate::ChannelBlurGrade::new(
                2.0,
                4.0,
                6.0,
                8.0,
                1.0,
                crate::ChannelBlurDirection::Both,
            )
            .expect("valid channel blur"),
        });
        let pipeline =
            lower_effect_graph_to_gpu_pipeline(&compile(builder)).expect("channel blur pipeline");

        assert_eq!(pipeline.spatial_stage_count(), 1);
        let pass = pipeline
            .stages()
            .iter()
            .find_map(|stage| match stage {
                EffectGpuStage::Spatial { pass, .. } => Some(pass.clone()),
                EffectGpuStage::PointOps { .. } => None,
            })
            .expect("channel blur emits a spatial stage");
        assert_eq!(pass.name(), "channel_blur");
        // The blur window can be as wide as the frame, so no local halo applies.
        assert_eq!(pass.horizontal_halo(), u32::MAX);
        assert_eq!(pass.vertical_halo(), u32::MAX);
    }

    #[test]
    fn dent_lowers_to_a_full_frame_spatial_stage() {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(invert());
        builder.append_unary(EffectRenderOp::Dent {
            grade: crate::DentGrade::new(
                0.4,
                0.5,
                [8.0, 6.0],
                crate::DentKind::Dent,
                crate::DentEdge::Smooth,
            )
            .expect("valid dent"),
        });
        let pipeline =
            lower_effect_graph_to_gpu_pipeline(&compile(builder)).expect("dent pipeline");

        assert_eq!(pipeline.spatial_stage_count(), 1);
        let pass = pipeline
            .stages()
            .iter()
            .find_map(|stage| match stage {
                EffectGpuStage::Spatial { pass, .. } => Some(pass.clone()),
                EffectGpuStage::PointOps { .. } => None,
            })
            .expect("dent emits a spatial stage");
        assert_eq!(pass.name(), "dent");
        // The remap kernel reads anywhere in the frame, so no local halo bounds it.
        assert_eq!(pass.horizontal_halo(), u32::MAX);
        assert_eq!(pass.vertical_halo(), u32::MAX);
    }

    #[test]
    fn warp_lowers_to_a_full_frame_spatial_stage() {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(invert());
        builder.append_unary(EffectRenderOp::Warp {
            grade: crate::WarpGrade::new(
                50.0,
                0.0,
                0.0,
                crate::WarpStyle::Arc,
                crate::WarpAxis::Horizontal,
            )
            .expect("valid warp"),
        });
        let pipeline =
            lower_effect_graph_to_gpu_pipeline(&compile(builder)).expect("warp pipeline");

        assert_eq!(pipeline.spatial_stage_count(), 1);
        let pass = pipeline
            .stages()
            .iter()
            .find_map(|stage| match stage {
                EffectGpuStage::Spatial { pass, .. } => Some(pass.clone()),
                EffectGpuStage::PointOps { .. } => None,
            })
            .expect("warp emits a spatial stage");
        assert_eq!(pass.name(), "warp");
        // The arc displacement can reach six half-frames, so no local halo bounds it.
        assert_eq!(pass.horizontal_halo(), u32::MAX);
        assert_eq!(pass.vertical_halo(), u32::MAX);
    }

    #[test]
    fn spatial_halo_reports_the_kernel_reach() {
        let pass = EffectGpuSpatialPass::BoxBlur {
            radius: 4.0,
            iterations: 2,
            direction: BoxBlurDirection::Horizontal,
            repeat_edge_pixels: true,
        };
        assert_eq!(pass.horizontal_halo(), 8);
        assert_eq!(pass.vertical_halo(), 0);

        let pass = EffectGpuSpatialPass::DirectionalBlur { length: 10.0, direction_degrees: 90.0 };
        assert_eq!(pass.name(), "directional_blur");
        assert!(pass.vertical_halo() >= 5);

        let pass = EffectGpuSpatialPass::RoughenEdges {
            grade: crate::RoughenEdgesGrade::new(
                1,
                [0.6, 0.2, 0.0],
                8.0,
                1.0,
                1.0,
                100.0,
                0.0,
                [0.0, 0.0],
                2,
                0.0,
                false,
                1,
                0,
            )
            .expect("valid roughen edges grade"),
        };
        assert_eq!(pass.name(), "roughen_edges");
        assert_eq!(pass.horizontal_halo(), 9);
        assert_eq!(pass.vertical_halo(), 9);
    }
}
