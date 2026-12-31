//! Built-in property declarations and graph construction.
//!
//! Each registered type has one owner for the schema and its evaluator.
//! Constructors are plain function pointers. Looking up a schema never
//! prepares resources, captures parameter IDs or allocates a graph builder.
//! The core catalog owns stable keys, categories and order. The execution
//! contract in the parent module owns topology and backend requirements.

mod ambient_occlusion;
mod blurs;
mod channel_extract;
mod channels;
mod color_filters;
mod color_management;
mod color_selection;
mod distortions;
mod film;
mod fog3d;
mod generators;
mod grading;
mod keyers;
mod layer_operations;
mod lights;
mod mattes;
mod multi_id_matte;
mod paint_and_stroke;
mod remaps;
mod restoration;
mod simulation;
mod stylization;
mod textures;
mod time;
mod time_displacement;
mod transforms;
mod vr_converter;
mod wave_world;

use super::*;
static ENVIRONMENT_MAP: Builtin = Builtin {
    define: super::environment_map::define_properties,
    factory: Factory::Frame(super::environment_map::graph_builder),
};
static SURFACE_MAP: Builtin = Builtin {
    define: super::surface_map::define_properties,
    factory: Factory::Frame(super::surface_map::graph_builder),
};

static VECTOR_MOTION: Builtin = Builtin {
    define: super::vector_motion::define,
    factory: Factory::VectorGeometry,
};

struct Builtin {
    define: fn(&mut PropertyBag, &EffectType),
    factory: Factory,
}

enum Factory {
    VectorGeometry,
    Frame(fn(&EffectType) -> EffectGraphBuilder),
    Prepared(fn(&EffectType) -> EffectGraphPreparer),
}

fn lookup(kind: &EffectType) -> Option<&'static Builtin> {
    Some(match kind {
        EffectType::GaussianBlur => &blurs::GAUSSIAN_BLUR,
        EffectType::Sharpen => &blurs::SHARPEN,
        EffectType::BoxBlur => &blurs::BOX_BLUR,
        EffectType::UnsharpMask => &blurs::UNSHARP_MASK,
        EffectType::DirectionalBlur => &blurs::DIRECTIONAL_BLUR,
        EffectType::RadialBlur => &blurs::RADIAL_BLUR,
        EffectType::Convolution => &blurs::CONVOLUTION,
        EffectType::ChannelBlur => &blurs::CHANNEL_BLUR,
        EffectType::Median => &blurs::MEDIAN,
        EffectType::BilateralBlur => &blurs::BILATERAL_BLUR,
        EffectType::SmartBlur => &blurs::SMART_BLUR,
        EffectType::ZoomBlur => &blurs::ZOOM_BLUR,
        EffectType::VectorBlur => &blurs::VECTOR_BLUR,
        EffectType::CameraLensBlur => &blurs::CAMERA_LENS_BLUR,
        EffectType::DepthBlur => &blurs::DEPTH_BLUR,
        EffectType::CompoundBlur => &blurs::COMPOUND_BLUR,

        EffectType::Invert => &channels::INVERT,
        EffectType::ShiftChannels => &channels::SHIFT_CHANNELS,
        EffectType::Arithmetic => &channels::ARITHMETIC,
        EffectType::Minimax => &channels::MINIMAX,
        EffectType::RemoveColorMatting => &channels::REMOVE_COLOR_MATTING,
        EffectType::GrowBounds => &channels::GROW_BOUNDS,

        EffectType::ChannelMixer => &color_filters::CHANNEL_MIXER,
        EffectType::Tint => &color_filters::TINT,
        EffectType::Vibrance => &color_filters::VIBRANCE,
        EffectType::Tritone => &color_filters::TRITONE,
        EffectType::ColorOffset => &color_filters::COLOR_OFFSET,
        EffectType::BrightnessContrast => &color_filters::BRIGHTNESS_CONTRAST,
        EffectType::ColorBalance => &color_filters::COLOR_BALANCE,
        EffectType::PhotoFilter => &color_filters::PHOTO_FILTER,
        EffectType::Colorama => &color_filters::COLORAMA,
        EffectType::Equalize => &color_filters::EQUALIZE,

        EffectType::GamutCompression => &color_management::GAMUT_COMPRESSION,
        EffectType::HighlightRecovery => &color_management::HIGHLIGHT_RECOVERY,
        EffectType::BroadcastSafe => &color_management::BROADCAST_SAFE,
        EffectType::HdrToneMapping => &color_management::HDR_TONE_MAPPING,
        EffectType::CineonConverter => &color_management::CINEON_CONVERTER,
        EffectType::ChromaticAdaptation => &color_management::CHROMATIC_ADAPTATION,
        EffectType::ColorSpaceTransform => &color_management::COLOR_SPACE_TRANSFORM,
        EffectType::AcesTransform => &color_management::ACES_TRANSFORM,
        EffectType::OcioColorSpaceTransform => &color_management::OCIO_COLOR_SPACE_TRANSFORM,
        EffectType::ColorProfileConverter => &color_management::COLOR_PROFILE_CONVERTER,
        EffectType::GamutMapping => &color_management::GAMUT_MAPPING,

        EffectType::HueSaturationLightness => &color_selection::HUE_SATURATION_LIGHTNESS,
        EffectType::HueSaturation => &color_selection::HUE_SATURATION,
        EffectType::BlackAndWhite => &color_selection::BLACK_AND_WHITE,
        EffectType::LeaveColor => &color_selection::LEAVE_COLOR,
        EffectType::ChangeToColor => &color_selection::CHANGE_TO_COLOR,
        EffectType::SelectiveColor => &color_selection::SELECTIVE_COLOR,
        EffectType::ColorCompressor => &color_selection::COLOR_COMPRESSOR,

        EffectType::Twirl => &distortions::TWIRL,
        EffectType::Spherize => &distortions::SPHERIZE,
        EffectType::PolarCoordinates => &distortions::POLAR_COORDINATES,
        EffectType::LensDistortion => &distortions::LENS_DISTORTION,
        EffectType::Ripple => &distortions::RIPPLE,
        EffectType::WaveWarp => &distortions::WAVE_WARP,
        EffectType::Bulge => &distortions::BULGE,
        EffectType::Split => &distortions::SPLIT,
        EffectType::TurbulentDisplace => &distortions::TURBULENT_DISPLACE,
        EffectType::Dent => &distortions::DENT,
        EffectType::Warp => &distortions::WARP,

        EffectType::Vignette => &film::VIGNETTE,
        EffectType::ChromaticAberration => &film::CHROMATIC_ABERRATION,
        EffectType::Grain => &film::GRAIN,
        EffectType::Noise => &film::NOISE,
        EffectType::JpegDamage => &film::JPEG_DAMAGE,
        EffectType::Scanlines => &film::SCANLINES,
        EffectType::LightLeak => &film::LIGHT_LEAK,
        EffectType::FilmDamage => &film::FILM_DAMAGE,

        EffectType::Ramp => &generators::RAMP,
        EffectType::FractalNoise => &generators::FRACTAL_NOISE,
        EffectType::TestSignals => &generators::TEST_SIGNALS,
        EffectType::FourColorGradient => &generators::FOUR_COLOR_GRADIENT,
        EffectType::Checkerboard => &generators::CHECKERBOARD,
        EffectType::Grid => &generators::GRID,
        EffectType::CircleEllipse => &generators::CIRCLE_ELLIPSE,
        EffectType::CellPattern => &generators::CELL_PATTERN,
        EffectType::Fractal => &generators::FRACTAL,
        EffectType::Shape => &generators::SHAPE,

        EffectType::BasicCorrection => &grading::BASIC_CORRECTION,
        EffectType::WhiteBalance => &grading::WHITE_BALANCE,
        EffectType::Lut3D => &grading::LUT_3D,
        EffectType::ColorWheel => &grading::COLOR_WHEEL,
        EffectType::HdrGrading => &grading::HDR_GRADING,
        EffectType::AscCdl => &grading::ASC_CDL,
        EffectType::Curves => &grading::CURVES,
        EffectType::Levels => &grading::LEVELS,
        EffectType::AutoCorrect => &grading::AUTO_CORRECT,
        EffectType::LumetriColor => &grading::LUMETRI_COLOR,

        EffectType::ChromaKey => &keyers::CHROMA_KEY,
        EffectType::LumaKey => &keyers::LUMA_KEY,
        EffectType::LinearColorKey => &keyers::LINEAR_COLOR_KEY,
        EffectType::Extract => &keyers::EXTRACT,
        EffectType::SpillSuppressor => &keyers::SPILL_SUPPRESSOR,
        EffectType::ColorDifferenceKey => &keyers::COLOR_DIFFERENCE_KEY,
        EffectType::DifferenceMatte => &keyers::DIFFERENCE_MATTE,
        EffectType::InnerOuterKey => &keyers::INNER_OUTER_KEY,
        EffectType::SimpleWireRemoval => &keyers::SIMPLE_WIRE_REMOVAL,

        EffectType::ChannelCombiner => &layer_operations::CHANNEL_COMBINER,
        EffectType::Blend => &layer_operations::BLEND,
        EffectType::CompoundArithmetic => &layer_operations::COMPOUND_ARITHMETIC,
        EffectType::Calculations => &layer_operations::CALCULATIONS,
        EffectType::SetChannels => &layer_operations::SET_CHANNELS,
        EffectType::AnaglyphStereo => &layer_operations::ANAGLYPH_STEREO,
        EffectType::SolidComposite => &layer_operations::SOLID_COMPOSITE,

        EffectType::DropShadow => &lights::DROP_SHADOW,
        EffectType::LensFlare => &lights::LENS_FLARE,
        EffectType::Glow => &lights::GLOW,
        EffectType::Highlight => &lights::HIGHLIGHT,
        EffectType::LightSweep => &lights::LIGHT_SWEEP,
        EffectType::RadialShadow => &lights::RADIAL_SHADOW,
        EffectType::LightRays => &lights::LIGHT_RAYS,
        EffectType::LightingEffects => &lights::LIGHTING_EFFECTS,
        EffectType::Beam => &lights::BEAM,

        EffectType::Qualifier => &mattes::QUALIFIER,
        EffectType::Keylight => &mattes::KEYLIGHT,
        EffectType::MatteRefine => &mattes::MATTE_REFINE,
        EffectType::Choker => &mattes::CHOKER,
        EffectType::KeyCleaner => &mattes::KEY_CLEANER,
        EffectType::SetMatte => &mattes::SET_MATTE,
        EffectType::DepthMatte => &mattes::DEPTH_MATTE,
        EffectType::MultiIdMatte => &multi_id_matte::MULTI_ID_MATTE,
        EffectType::IdMatte => &mattes::ID_MATTE,
        EffectType::ChannelExtract => &channel_extract::CHANNEL_EXTRACT,
        EffectType::AmbientOcclusion => &ambient_occlusion::AMBIENT_OCCLUSION,
        EffectType::TimeDisplacement => &time_displacement::TIME_DISPLACEMENT,
        EffectType::WaveWorld => &wave_world::WAVE_WORLD,
        EffectType::Fog3D => &fog3d::FOG_3D,
        EffectType::FieldDepth => &mattes::FIELD_DEPTH,
        EffectType::CleanPlate => &mattes::CLEAN_PLATE,

        EffectType::EyedropperFill => &paint_and_stroke::EYEDROPPER_FILL,
        EffectType::Stroke => &paint_and_stroke::STROKE,
        EffectType::MaskPathStroke => &paint_and_stroke::MASK_PATH_STROKE,
        EffectType::Vegas => &paint_and_stroke::VEGAS,
        EffectType::Scribble => &paint_and_stroke::SCRIBBLE,
        EffectType::WriteOn => &paint_and_stroke::WRITE_ON,
        EffectType::Fill => &paint_and_stroke::FILL,
        EffectType::PaintBucket => &paint_and_stroke::PAINT_BUCKET,
        EffectType::Paint => &paint_and_stroke::PAINT,

        EffectType::GridWarp => &remaps::GRID_WARP,
        EffectType::Magnify => &remaps::MAGNIFY,
        EffectType::BezierWarp => &remaps::BEZIER_WARP,
        EffectType::VrConverter => &vr_converter::VR_CONVERTER,
        EffectType::VrRotateSphere => &remaps::VR_ROTATE_SPHERE,
        EffectType::VrSphereToPlane => &remaps::VR_SPHERE_TO_PLANE,
        EffectType::VrProject2D => &remaps::VR_PROJECT_2D,
        EffectType::EnvironmentMap => &ENVIRONMENT_MAP,
        EffectType::SurfaceMap => &SURFACE_MAP,
        EffectType::DisplacementMap => &remaps::DISPLACEMENT_MAP,
        EffectType::Smear => &remaps::SMEAR,
        EffectType::Reshape => &remaps::RESHAPE,
        EffectType::PageTurn => &remaps::PAGE_TURN,
        EffectType::Liquify => &remaps::LIQUIFY,

        EffectType::Deband => &restoration::DEBAND,
        EffectType::WireRemoval => &restoration::WIRE_REMOVAL,
        EffectType::DustScratches => &restoration::DUST_SCRATCHES,
        EffectType::DetailPreservingUpscale => &restoration::DETAIL_PRESERVING_UPSCALE,
        EffectType::ChromaticAberrationRemoval => &restoration::CHROMATIC_ABERRATION_REMOVAL,
        EffectType::Stabilizer => &restoration::STABILIZER,
        EffectType::PointTracker => &restoration::POINT_TRACKER,
        EffectType::PlanarTracker => &restoration::PLANAR_TRACKER,
        EffectType::AutoReframe => &restoration::AUTO_REFRAME,
        EffectType::RollingShutterRepair => &restoration::ROLLING_SHUTTER_REPAIR,
        EffectType::SphericalStabilizer => &restoration::SPHERICAL_STABILIZER,
        EffectType::CameraTracker => &restoration::CAMERA_TRACKER,
        EffectType::Deinterlace => &restoration::DEINTERLACE,
        EffectType::ObjectRemoval => &restoration::OBJECT_REMOVAL,
        EffectType::DeadPixelFixer => &restoration::DEAD_PIXEL_FIXER,
        EffectType::Denoise => &restoration::DENOISE,

        EffectType::RadioWaves => &simulation::RADIO_WAVES,
        EffectType::ParticleSystem => &simulation::PARTICLE_SYSTEM,
        EffectType::StarBurst => &simulation::STAR_BURST,
        EffectType::PixelPolly => &simulation::PIXEL_POLLY,
        EffectType::Caustics => &simulation::CAUSTICS,
        EffectType::CardDance => &simulation::CARD_DANCE,
        EffectType::Shatter => &simulation::SHATTER,
        EffectType::Foam => &simulation::FOAM,
        EffectType::BallAction => &simulation::BALL_ACTION,
        EffectType::Plasma => &simulation::PLASMA,
        EffectType::AdvancedLightning => &simulation::ADVANCED_LIGHTNING,

        EffectType::FindEdges => &stylization::FIND_EDGES,
        EffectType::Emboss => &stylization::EMBOSS,
        EffectType::ColorEmboss => &stylization::COLOR_EMBOSS,
        EffectType::Threshold => &stylization::THRESHOLD,
        EffectType::Mosaic => &stylization::MOSAIC,
        EffectType::Posterize => &stylization::POSTERIZE,
        EffectType::MotionTile => &stylization::MOTION_TILE,
        EffectType::Kaleidoscope => &stylization::KALEIDOSCOPE,
        EffectType::Bevel => &stylization::BEVEL,
        EffectType::Scatter => &stylization::SCATTER,
        EffectType::Strobe => &stylization::STROBE,

        EffectType::BrushStrokes => &textures::BRUSH_STROKES,
        EffectType::RoughenEdges => &textures::ROUGHEN_EDGES,
        EffectType::Glass => &textures::GLASS,
        EffectType::Watercolor => &textures::WATERCOLOR,
        EffectType::Abstraction => &textures::ABSTRACTION,
        EffectType::Cartoon => &textures::CARTOON,
        EffectType::FilmLook => &textures::FILM_LOOK,
        EffectType::Texturize => &textures::TEXTURIZE,

        EffectType::Echo => &time::ECHO,
        EffectType::PosterizeTime => &time::POSTERIZE_TIME,
        EffectType::Timewarp => &time::TIMEWARP,
        EffectType::MotionBlur => &time::MOTION_BLUR,
        EffectType::MotionDeblur => &time::MOTION_DEBLUR,
        EffectType::Deflicker => &time::DEFLICKER,

        EffectType::Crop => &transforms::CROP,
        EffectType::Offset => &transforms::OFFSET,
        EffectType::Mirror => &transforms::MIRROR,
        EffectType::Flip => &transforms::FLIP,
        EffectType::Transform => &transforms::TRANSFORM,
        EffectType::VectorMotion => &VECTOR_MOTION,
        EffectType::CornerPin => &transforms::CORNER_PIN,
        EffectType::VideoCollage => &transforms::VIDEO_COLLAGE,
        EffectType::Basic3D => &transforms::BASIC_3D,
        EffectType::CameraView => &transforms::CAMERA_VIEW,
        EffectType::BlankingFill => &transforms::BLANKING_FILL,
        EffectType::PictureInPicture => &transforms::PICTURE_IN_PICTURE,
        EffectType::External(_) => return None,
    })
}

pub(super) fn properties(kind: &EffectType) -> PropertyBag {
    let mut properties = PropertyBag::default();
    if let Some(builtin) = lookup(kind) {
        (builtin.define)(&mut properties, kind);
    }
    properties
}

const FLIP_GRID: &str = "flip_reference_grid_v1";
const LENS_GRID: &str = "lens_reference_grid_v1";
const FLARE_GRID: &str = "lens_flare_reference_grid_v1";
const RADIAL_GRID: &str = "radial_reference_grid_v1";
const RIPPLE_GRID: &str = "ripple_reference_grid_v1";
const SPHERIZE_GRID: &str = "spherize_reference_grid_v1";
const TWIRL_GRID: &str = "twirl_reference_grid_v1";
const MAGNIFY_GRID: &str = "magnify_reference_grid_v1";
const SIMPLE_WIRE_GRID: &str = "simple_wire_removal_reference_grid_v1";
const EYEDROPPER_GRID: &str = "eyedropper_reference_grid_v1";
const OFFSET_GRID: &str = "offset_reference_grid_v1";
const MIRROR_GRID: &str = "mirror_reference_grid_v1";
const COLOR_OFFSET_SAMPLING: &str = "color_offset_sampling_v1";
const COLOR_OFFSET_ACTUAL: &str = "actual";

/// The first Twirl descriptor represented degrees as an unbounded unitless
/// float. This is a read-only admission rule, not a schema rewrite. Validate
/// the complete stored curve (including inactive keys) under today's limits.
pub(crate) fn accept_legacy_twirl_angle(
    effect: &EffectNode,
    current: &mondrian_core::automation::ParameterSchema,
    stored: &mondrian_core::automation::ParameterSchema,
) -> Result<bool, EffectGraphBuildError> {
    if effect.effect_type != EffectType::Twirl || effect.params.get(TWIRL_GRID).is_some() {
        return Ok(false);
    }
    let id = builtin_parameter_id(&EffectType::Twirl, "angle");
    if current.parameter_id != id
        || *stored != mondrian_core::automation::ParameterSchema::v1(id, PropertyValue::Float(0.))
    {
        return Ok(false);
    }
    let Some((_, angle)) = effect
        .properties
        .iter()
        .find(|(_, property)| property.descriptor.parameter_id() == &current.parameter_id)
    else {
        return Ok(false);
    };
    let mut bounded = angle.clone();
    bounded.descriptor.schema = current.clone();
    bounded.validate().map_err(|error| EffectGraphBuildError::InvalidAuthorState {
        effect_key: effect.effect_type.key(),
        effect_id: effect.id,
        reason: error.to_string(),
    })?;
    Ok(true)
}

/// The original flare used the same pixel and percentage values, but
/// declared all five fields unitless. Select one whole schema, so a mix
/// of old and new descriptors cannot bypass the regular binding check.
pub(crate) fn legacy_lens_flare_properties(effect: &EffectNode) -> Option<PropertyBag> {
    if effect.effect_type != EffectType::LensFlare
        || effect.params.get(FLARE_GRID).is_some()
        || !effect
            .properties
            .iter()
            .all(|(_, p)| p.descriptor.schema.unit == ParameterUnit::Unitless)
    {
        return None;
    }
    let mut legacy = PropertyBag::default();
    for (_, p) in properties(&EffectType::LensFlare).iter() {
        let mut descriptor = p.descriptor.clone();
        descriptor.schema.unit = ParameterUnit::Unitless;
        legacy.define(descriptor);
    }
    Some(legacy)
}

/// Bind the sampling convention at authoring time. Unversioned projects
/// keep their literal coordinates and interpolation rules.
pub(super) fn initialize_instance(
    effect: &mut EffectNode,
    geometry: Option<EffectProjectGeometry>,
) -> Result<(), EffectDefinitionError> {
    // Legacy colour offsets have no version field. New literal instances
    // must opt into coverage-aware sampling even without a project grid.
    if effect.effect_type == EffectType::ColorOffset {
        effect.params[COLOR_OFFSET_SAMPLING] = match geometry {
            Some(grid) => serde_json::json!([grid.width(), grid.height()]),
            None => serde_json::json!(COLOR_OFFSET_ACTUAL),
        };
        return Ok(());
    }
    if effect.effect_type == EffectType::Split {
        return distortions::initialize_split(effect, geometry);
    }
    let Some(geometry) = geometry else {
        return Ok(());
    };
    if effect.effect_type == EffectType::SimpleWireRemoval {
        // Map the template's (128,192) / (128,64) controls to project pixels.
        // Keep thickness in project pixels, independent of template size.
        let grid = [geometry.width(), geometry.height()];
        let [w, h] = grid.map(|n| n as f32);
        for (key, value) in [
            ("point_a_x", w * 0.5),
            ("point_a_y", h * 0.75),
            ("point_b_x", w * 0.5),
            ("point_b_y", h * 0.25),
        ] {
            if value > crate::SIMPLE_WIRE_REMOVAL_MAX_COORDINATE {
                return Err(EffectDefinitionError::InvalidProjectProperties {
                    effect_key: effect.effect_type.key(),
                    reason: "wire endpoint exceeds the authoring range".into(),
                });
            }
            effect
                .properties
                .set_static_value(
                    &effect.effect_type.property_path(key),
                    PropertyValue::Float(value),
                )
                .map_err(|error| EffectDefinitionError::InvalidProjectProperties {
                    effect_key: effect.effect_type.key(),
                    reason: error.to_string(),
                })?;
        }
        effect.params[SIMPLE_WIRE_GRID] = serde_json::json!(grid);
        return Ok(());
    }
    if effect.effect_type == EffectType::LensFlare {
        // Edge coordinates: the 102.4-pixel light on the 256-square
        // template stays at 40% on both axes, without a half-pixel shift.
        let grid = [geometry.width(), geometry.height()];
        for (key, n) in ["centre_x", "centre_y"].into_iter().zip(grid) {
            effect
                .properties
                .set_static_value(
                    &effect.effect_type.property_path(key),
                    PropertyValue::Float(n as f32 * 0.4),
                )
                .map_err(|error| EffectDefinitionError::InvalidProjectProperties {
                    effect_key: effect.effect_type.key(),
                    reason: error.to_string(),
                })?;
        }
        effect.params[FLARE_GRID] = serde_json::json!(grid);
        return Ok(());
    }
    // A relative centre displacement scales with the project grid but
    // does not require the half-pixel bias of an absolute point.
    if effect.effect_type == EffectType::Offset {
        effect.params[OFFSET_GRID] = serde_json::json!([geometry.width(), geometry.height()]);
        return Ok(());
    }
    let (key, limit) = match effect.effect_type {
        EffectType::Flip => (FLIP_GRID, crate::flip::FLIP_MAX_CENTRE_PIXELS),
        EffectType::RadialBlur => (RADIAL_GRID, f32::MAX),
        EffectType::Ripple => (RIPPLE_GRID, crate::ripple::RIPPLE_MAX_CENTRE_PIXELS),
        EffectType::Spherize => (SPHERIZE_GRID, f32::MAX),
        EffectType::Mirror => (MIRROR_GRID, crate::MIRROR_MAX_CENTRE_PIXELS),
        EffectType::Twirl => (TWIRL_GRID, f32::MAX),
        EffectType::Magnify => (MAGNIFY_GRID, f32::MAX),
        EffectType::EyedropperFill => (EYEDROPPER_GRID, crate::EYEDROPPER_MAX_COORDINATE),
        EffectType::LensDistortion => (
            LENS_GRID,
            crate::lens_distortion::LENS_DISTORTION_MAX_CENTRE_PIXELS,
        ),
        _ => return Ok(()),
    };
    let grid = [geometry.width(), geometry.height()];
    let invalid = |reason| EffectDefinitionError::InvalidProjectProperties {
        effect_key: effect.effect_type.key(),
        reason,
    };
    let midpoint = crate::resample::reference_midpoint(grid, limit)
        .ok_or_else(|| invalid("invalid reference grid for view centre".to_owned()))?;
    let keys = if effect.effect_type == EffectType::EyedropperFill {
        ["sample_x", "sample_y"]
    } else {
        ["centre_x", "centre_y"]
    };
    for (key, centre) in keys.into_iter().zip(midpoint) {
        effect
            .properties
            .set_static_value(
                &effect.effect_type.property_path(key),
                PropertyValue::Float(centre),
            )
            .map_err(|error| invalid(error.to_string()))?;
    }
    effect.params[key] = serde_json::json!(grid);
    Ok(())
}

fn reference_grid(
    effect: &EffectNode,
    key: &str,
) -> Result<Option<[u32; 2]>, EffectGraphBuildError> {
    effect
        .params
        .get(key)
        .map(|value| {
            <[u32; 2] as serde::Deserialize>::deserialize(value).map_err(|error| {
                EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key().to_string(),
                    effect_id: effect.id,
                    reason: format!("invalid reference grid: {error}"),
                }
            })
        })
        .transpose()
}

pub(super) fn definition(kind: EffectType) -> EffectDefinition {
    let category = kind.category_path().into_iter().map(str::to_owned).collect();
    let mut definition = EffectDefinition::new(
        kind.key(),
        builtin_display_name(&kind),
        PropertyBag::default(),
        EffectColorDomainContract::SCENE_LINEAR,
    )
    .with_category(category);
    if let Some(builtin) = lookup(&kind) {
        (builtin.define)(&mut definition.default_properties, &kind);
        definition = match builtin.factory {
            Factory::VectorGeometry => {
                definition.evaluator_factory = Some(EffectEvaluatorFactory::VectorGeometry);
                definition
            }
            Factory::Frame(build) => definition.with_graph_builder(build(&kind)),
            Factory::Prepared(prepare) => definition.with_prepared_graph_builder(prepare(&kind)),
        };
    }
    // Installing a frame builder sets the extension default topology. The
    // authored contract is authoritative for all built-ins, including DAGs.
    definition.with_execution_contract(builtin_effect_execution_contract(&kind))
}

#[cfg(test)]
pub(super) fn frame_builder(kind: &EffectType) -> Option<EffectGraphBuilder> {
    match lookup(kind)?.factory {
        Factory::Frame(build) => Some(build(kind)),
        Factory::Prepared(_) | Factory::VectorGeometry => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_installs_its_factory_without_overwriting_the_authored_contract() {
        let mut owners = std::collections::HashSet::new();
        for kind in EffectType::BUILTINS {
            let owner = lookup(kind).expect("every built-in needs an authoring declaration");
            assert!(
                owners.insert(std::ptr::from_ref(owner)),
                "duplicate owner for {kind:?}"
            );
            let definition = definition(kind.clone());
            assert_eq!(
                definition.execution_contract,
                builtin_effect_execution_contract(kind)
            );
            assert!(
                matches!(
                    (&owner.factory, &definition.evaluator_factory),
                    (
                        Factory::VectorGeometry,
                        Some(EffectEvaluatorFactory::VectorGeometry)
                    ) | (
                        Factory::Frame(_),
                        Some(EffectEvaluatorFactory::Frame { .. })
                    ) | (
                        Factory::Prepared(_),
                        Some(EffectEvaluatorFactory::Prepared(_))
                    )
                ),
                "{kind:?}"
            );
        }
        assert!(lookup(&EffectType::External("vendor.effect".to_owned())).is_none());
    }
}
