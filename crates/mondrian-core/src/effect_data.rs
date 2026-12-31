//! Effect data types — pure data, no evaluation logic.
//!
//! These types define the data model for effects. The evaluation logic lives in
//! `mondrian-effects`. This separation allows `mondrian-timeline` to depend on
//! effect data types without depending on the full effect evaluation engine.

use crate::automation::{
    ParameterEnumOption, ParameterResourceReference, PropertyBag, PropertyDescriptor, PropertyValue,
};
use crate::types::{EffectId, MaskId};
use crate::{ParameterId, TimelineTime};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Supported effect types.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EffectType {
    BasicCorrection,
    WhiteBalance,
    Lut3D,
    ColorWheel,
    HdrGrading,
    AscCdl,
    Curves,
    GamutCompression,
    HighlightRecovery,
    Qualifier,
    HueSaturationLightness,
    Crop,
    GaussianBlur,
    Sharpen,
    Vignette,
    ChromaticAberration,
    Grain,
    ChromaKey,
    LumaKey,
    Invert,
    BoxBlur,
    UnsharpMask,
    HueSaturation,
    BlackAndWhite,
    ShiftChannels,
    DirectionalBlur,
    ChannelMixer,
    DropShadow,
    FindEdges,
    ColorEmboss,
    Threshold,
    Mosaic,
    MotionTile,
    Mirror,
    /// Polar coordinates: converts between rectangular and polar coordinates.
    PolarCoordinates,
    LensDistortion,
    Flip,
    /// Ripple: pushes the frame in and out along the radius from a centre.
    Ripple,
    /// Wave warp: bends the frame along one travelling regular wave.
    WaveWarp,
    LensFlare,
    /// Bulge: magnifies an elliptical region of the frame.
    Bulge,
    /// Split: slides the two halves of the frame apart along a line.
    Split,
    /// Linear colour key: removes a colour with a tolerance and softness ramp.
    LinearColorKey,
    Extract,
    ColorOffset,
    Kaleidoscope,
    Bevel,
    Scatter,
    Tint,
    Vibrance,
    Tritone,
    RadialBlur,
    /// Zoom blur: sweeps samples along rays radiating from a centre.
    ZoomBlur,
    Convolution,
    Offset,
    Twirl,
    Spherize,
    Noise,
    BrushStrokes,
    Posterize,
    Emboss,
    /// Brightness and contrast: one gain and one offset in the working domain.
    BrightnessContrast,
    /// Levels: per-channel input and output points around a gamma.
    Levels,
    /// Transform: moves, scales, skews and rotates the frame about its centre.
    Transform,
    /// Corner pin: pins the frame onto an arbitrary quadrilateral.
    CornerPin,
    /// Turbulent displace: warps the frame with a fractal value-noise field.
    TurbulentDisplace,
    /// Deband: smooths the eight-bit colour banding of gradients.
    Deband,
    /// Ramp: a two-colour linear or radial gradient generator.
    Ramp,
    /// Glow: blooms bright colors or coverage edges with a threshold mask.
    Glow,
    /// Fractal noise: fills the frame with a fractal value-noise field.
    FractalNoise,
    /// Keylight: pulls a matte from a screen colour and despills the spill.
    Keylight,
    /// Matte refine: softens, shifts, feathers, and cleans the carried matte.
    MatteRefine,
    /// Echo: composites the frame over its own earlier instants.
    Echo,
    /// Arithmetic: combines the RGB channels with a constant per channel.
    Arithmetic,
    /// Leave color: keeps one authored colour and decolours everything else.
    LeaveColor,
    /// Broadcast safe: pulls the signal back inside the authored IRE amplitude.
    BroadcastSafe,
    /// HDR tone mapping: compresses scene-linear values onto the display range.
    HdrToneMapping,
    /// Choker: erodes or dilates the frame alpha without touching the colour.
    Choker,
    /// Test signals: generates a calibration frame from pixel position alone.
    TestSignals,
    /// Four-color gradient: blends four authored colours by inverse distance.
    FourColorGradient,
    /// Color balance: shifts the shadow, midtone, and highlight colours apart.
    ColorBalance,
    /// Minimax: morphology over each RGB channel and the alpha channel.
    Minimax,
    /// Spill suppressor: neutralises the backdrop colour that bounced onto the subject.
    SpillSuppressor,
    /// Channel blur: blurs the red, green, blue and alpha channels independently.
    ChannelBlur,
    /// Dent: pulls pixels towards (or pushes them away from) a control point.
    Dent,
    /// Change to colour: moves one authored colour family towards another.
    ChangeToColor,
    /// Warp: bends the layer along an arc.
    Warp,
    /// Grid warp: displaces a checkerboard of cell corners along the cell diagonals.
    GridWarp,
    /// Bezier warp: remaps the layer through an authored Coons patch of cubic edges.
    BezierWarp,
    /// Wire removal: clones pixels from a parallel displacement across an authored line.
    WireRemoval,
    /// Median: replaces every pixel with the per-channel median of its window.
    Median,
    /// Selective colour: moves CMYK ink inside nine hue and tone ranges.
    SelectiveColor,
    /// Roughen edges: grows shape edges out along a fractal field.
    RoughenEdges,
    /// Eyedropper fill: floods the layer with a statistic of one sample window.
    EyedropperFill,
    /// Checkerboard: paints a pixel-local checker grid with feathered edges.
    Checkerboard,
    /// Cell pattern: paints a pixel-local field of Worley cells.
    CellPattern,
    /// Fractal: paints an escape-time set with oversampling and a palette.
    Fractal,
    /// Remove color matting: recovers a straight-alpha sample from the matte
    /// background it was composited over.
    RemoveColorMatting,
    /// Photo filter: tints the frame with a photographic gel.
    PhotoFilter,
    /// JPEG damage: block quantisation, seam darkening and mosaic noise.
    JpegDamage,
    /// Colour map: maps a phase derived from the pixel onto a cyclic palette.
    Colorama,
    /// Grid: paints pixel-local grid lines with feathered edges.
    Grid,
    /// Circle and ellipse: paints a pixel-local soft-edged circle. The ellipse
    /// arm is deferred (design D-1), but the name keeps room for it.
    CircleEllipse,
    /// Stroke: paints a closed band along the layer's alpha contour.
    Stroke,
    /// Full: paints the whole layer with one colour behind an inset feather ramp.
    Fill,
    /// Magnify: enlarges a circular or square lens region around a centre.
    Magnify,
    /// Dust and scratches: replaces a pixel with its window median when the
    /// centre deviates from that median by more than the threshold.
    DustScratches,
    /// VR rotate sphere: re-projects the layer through a virtual-reality
    /// equirectangular sphere rotated by the authored tilt, pan and roll.
    VrRotateSphere,
    /// VR sphere to plane: projects an equirectangular frame through a
    /// virtual camera with a horizontal field of view and projection tilt.
    VrSphereToPlane,
    /// VR project 2D: projects a flat card onto an equirectangular frame at an
    /// authored angular scale, with separate source and projection poses.
    VrProject2D,
    /// Key cleaner: erodes, softens and re-steepens the alpha edge of a keyed
    /// matte without touching the colour channels.
    KeyCleaner,
    /// Channel combiner: rewrites the RGBA slots from a template of source
    /// channels, with an optional uniform RGB scale or shift for the derived
    /// luminance and lightness targets.
    ChannelCombiner,
    DisplacementMap,
    /// Expand the layer's raster with transparent padding.
    GrowBounds,
    /// Smart blur: a separable range-domain mean that only averages neighbours
    /// whose luminance stays within the authored threshold.
    SmartBlur,
    /// Coverage-weighted bilateral blur.
    BilateralBlur,
    ChromaticAberrationRemoval,
    Basic3D,
    CameraView,
    BlankingFill,
    /// Deinterlace: rebuilds the odd rows from their retained even-row
    /// neighbours with a symmetric vertical tap window.
    Deinterlace,
    /// Watercolor: a guide-gated diffusion that keeps edges sharp.
    Watercolor,
    /// Scanlines: a coordinate-driven CRT band pattern with per-channel
    /// phase offsets and a selectable composite operator.
    Scanlines,
    /// Abstraction: a quantised redraw of a pre-blurred frame with an
    /// optional edge overlay.
    Abstraction,
    /// Cartoon: a posterised shade pass with an optional ink edge overlay.
    Cartoon,
    /// Light leak: a tinted streak that brightens the frame along an authored
    /// direction, with an optional per-frame flicker.
    LightLeak,
    /// Highlight: streaks the bright pixels of the frame along an authored
    /// direction and either merges the streak back or keeps it isolated.
    Highlight,
    /// Color difference key: builds a matte from the colour distance between
    /// each pixel and an authored key colour, with two partial mattes.
    /// Decodes 10-bit Cineon log code values into an internal linear range and
    /// encodes them back again.
    CineonConverter,
    /// Re-express a frame under a different illuminant white point.
    ChromaticAdaptation,
    /// Places a procedural star field in front of the frame.
    StarBurst,
    /// Converts footage between primaries and transfer functions, with optional
    /// tone and gamut mapping.
    ColorSpaceTransform,
    /// Applies the ACES RRT plus an optional ODT, with exposure adjustment,
    /// gamut compression and an authorable tone curve.
    AcesTransform,
    ColorDifferenceKey,
    /// Externally registered effect definition, including native-format adapters.
    /// This is a domain definition reference, not an Extension package identity.
    /// The serde name preserves the existing project wire representation.
    #[serde(rename = "Plugin")]
    External(String),
    /// Replace or intersect coverage with a channel from a matte layer.
    SetMatte,
    /// Deform a source mask inside an independent boundary mask.
    Smear,
    Reshape,
    /// Enlarge a layer while retaining local edge detail.
    DetailPreservingUpscale,
    /// Refract a layer through a bump map and shade its surface.
    Glass,
    VideoCollage,
    /// Hold each output on a reduced frame rate by sampling an earlier instant.
    PosterizeTime,
    Timewarp,
    /// Integrate a shutter over motion-compensated adjacent frame pairs.
    MotionBlur,
    /// Sweep a beam of light across the frame with an authorable beam and edge.
    LightSweep,
    /// Draw a soft line of light between two points, with a travelling highlight.
    Beam,
    /// Flash the frame to a colour, or drop its alpha, on a periodic schedule.
    Strobe,
    /// Radial shadow: project the layer's alpha away from a point light onto a
    /// plane behind the layer, with optional softness and a glass-edge tint.
    RadialShadow,
    /// Film look: one built-in film stock's cast, contrast, grain, halation,
    /// and fade over three spatial passes.
    FilmLook,
    /// Page turn: fold the frame around an authorable corner and shade the
    /// revealed back page with an optional paper colour and opacity.
    PageTurn,
    /// Difference matte: key a flat plate against a reference frame delivered
    /// on another layer, with tolerance, softness, and an optional blur.
    DifferenceMatte,
    /// Blend: composite the frame with a second layer using one of five
    /// documented modes, a mix with the original image, and a size fit.
    Blend,
    /// Compound arithmetic: run one of the fifteen documented operators on the
    /// frame and a second layer, over one channel set, with an overflow rule.
    CompoundArithmetic,
    /// Compound blur: blur the frame with a second layer as the per-pixel
    /// radius map, optionally inverted, with a documented size fit.
    CompoundBlur,
    /// Texturize: light the frame with a second layer used as a per-pixel
    /// height map, projected along an authored light direction.
    Texturize,
    /// Picture in picture: composite a resampled, framed window of the frame
    /// over itself, with a border, a fill and a drop shadow.
    PictureInPicture,
    /// Inner/outer key: key the frame against a colour sampled at an authored
    /// point, keeping the pixels on one side of that screen colour.
    InnerOuterKey,
    /// Shape: draw a rectangle, circle, ellipse, regular polygon, star or line
    /// into the frame with fill, stroke and a boolean mode against the source.
    Shape,
    /// Paints a brush stroke along one or more authored clip mask paths.
    MaskPathStroke,
    /// GEN-16 Vegas: pixel-square image contour or enabled native mask paths
    /// drawn as phased, dashed light strokes (CPU Float32, full-frame).
    Vegas,
    Scribble,
    WriteOn,
    /// Deterministic native particle emitter and analytic compositor.
    ParticleSystem,
    Stabilizer,
    /// Reduces calibrated image grain and optionally blends the original through a matte.
    Denoise,
    /// Emits expanding analytic wave outlines from an authored point.
    RadioWaves,
    /// Composites the source over an authored solid color.
    SolidComposite,
    /// Extracts channels and mixes an optional second picture.
    Calculations,
    /// Assigns output channels from independent visual sources.
    SetChannels,
    /// Blurs along a direction field sampled from one picture channel.
    VectorBlur,
    /// Project rays from bright regions, edges, or coverage.
    LightRays,
    /// Defocus using a shaped iris and an optional focus map.
    CameraLensBlur,
    /// Generate a branching bolt with optional current-frame Alpha resistance.
    AdvancedLightning,
    /// Relight the layer with five analytic lights and an optional bump map.
    LightingEffects,
    /// Replays timed brush strokes authored on a visual Clip.
    Paint,
    FilmDamage,
    CleanPlate,
    /// Detects isolated defective pixels and applies local repair patches.
    DeadPixelFixer,
    /// Convert between named spaces in the project OCIO configuration.
    OcioColorSpaceTransform,
    /// Convert RGB sample values between two authored ICC profiles.
    ColorProfileConverter,
    /// Deform the image with ordered Clip-local brush strokes.
    Liquify,
    /// Combine a primary view and a right auxiliary view into one anaglyph/stereo image.
    AnaglyphStereo,
    /// Redistribute the tonal range across the active pixels of a full frame.
    Equalize,
    /// Correct color casts, tone range, midtones, and blend against the input.
    AutoCorrect,
    /// Flood-fill a tolerance-matched region and paint it with straight-alpha color.
    PaintBucket,
    /// Deterministic stateless particle splatting of grid-cell tiles.
    PixelPolly,
    /// Rebuild the frame as a grid of shaded disks with per-cell cell-mean sampling.
    BallAction,
    /// Generate a bounded, project-defined partial CPU Float32 Plasma frame.
    Plasma,
    /// Rebuild a manually masked region from clean reference frames.
    ObjectRemoval,
    /// Stabilise sampled colours against the clip's first visible frame.
    Deflicker,
    /// Clean-room Simple Wire Removal: fade, frame offset or displacement.
    SimpleWireRemoval,
    /// Clean-room Color Compressor: HSL coordinates converge toward a target color.
    ColorCompressor,
    /// Clean-room Gamut Mapping: decode, tone map, gamut map, OOTF and encode.
    GamutMapping,
    /// Clean-room Lumetri Color Stage A: Basic Correction + HDR scalar domain.
    LumetriColor,
    /// Project a texture onto a lit sphere or open cylinder.
    SurfaceMap,
    /// Blur by the distance from a focal band on an explicit depth map.
    DepthBlur,
    /// Refract the bottom and reflect the sky through a water height field.
    Caustics,
    /// Project a two-sided card grid driven by two independent gradient maps.
    CardDance,
    /// Measure point trajectories on source media and display their recent motion.
    PointTracker,
    /// Track a surface and apply its measured deformation to another clip.
    PlanarTracker,
    /// Correct motion over one scanning exposure.
    RollingShutterRepair,
    /// Recompose the frame around a measured subject or action.
    AutoReframe,
    /// Stabilize an equirectangular clip using measured camera rotations.
    SphericalStabilizer,
    /// Calibrated multi-view camera measurements on the original clip raster.
    CameraTracker,
    /// Use the clip's original linear depth plane to modulate coverage.
    DepthMatte,
    /// Select a material or object by its original integer identifier.
    IdMatte,
    /// Defocus original media from a camera depth channel.
    FieldDepth,
    /// Render a typed original-media channel as a scene-linear image.
    ChannelExtract,
    /// Composite atmospheric fog using native depth and an optional gradient.
    Fog3D,
    /// Combine weighted object or material ranks from the original media.
    MultiIdMatte,
    /// Reconstruct the camera surface and integrate hemispherical visibility.
    AmbientOcclusion,
    /// Restore local detail from motion-registered neighboring frames.
    MotionDeblur,
    /// Sample the entering clip stage at times selected by a visual map.
    TimeDisplacement,
    /// Transform a title group in author space before the first raster exists.
    VectorMotion,
    /// Spherical projection and packed frame regridding.
    VrConverter,
    /// Infinite environment projected by the active sequence camera.
    EnvironmentMap,
    /// Break a textured sheet into moving three-dimensional fragments.
    Shatter,
    /// Advects shaded bubbles over an optional texture, environment and flow map.
    Foam,
    /// Simulate a damped surface with two animated drivers.
    WaveWorld,
}

mod catalog;

/// A single effect instance on a clip.
///
/// The struct holds identity (id, type), animatable properties, and opaque
/// JSON params. Effect evaluation is performed by `mondrian-effects`, not by
/// methods on this struct.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EffectNode {
    pub id: EffectId,
    pub effect_type: EffectType,
    pub properties: PropertyBag,
    pub params: serde_json::Value,
    pub is_enabled: bool,
}

impl<'de> Deserialize<'de> for EffectNode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename = "EffectNode")]
        struct StoredEffectNode {
            #[serde(default)]
            id: EffectId,
            effect_type: EffectType,
            #[serde(default)]
            properties: PropertyBag,
            #[serde(default)]
            params: serde_json::Value,
            is_enabled: bool,
        }

        let StoredEffectNode { id, effect_type, properties, params, is_enabled } =
            StoredEffectNode::deserialize(deserializer)?;
        let mut effect = Self { id, effect_type, properties, params, is_enabled };
        let added_property = match effect.effect_type {
            EffectType::ChannelCombiner => Some((
                Self::channel_combiner_second_layer_source_descriptor(),
                "source_layer",
            )),
            EffectType::ChannelMixer => {
                Some((Self::channel_mixer_inverse_descriptor(), "monochrome"))
            }
            EffectType::Glow => Some((Self::glow_based_on_descriptor(), "threshold")),
            _ => None,
        };
        if let Some((mut descriptor, anchor)) = added_property {
            let legacy_path = effect.effect_type.property_path(anchor);
            let namespaced_legacy = namespaced_effect_path(id, &legacy_path);
            if effect.properties.property(&namespaced_legacy).is_some() {
                descriptor.path = namespaced_effect_path(id, &descriptor.path);
            }
            if (effect.properties.property(&legacy_path).is_some()
                || effect.properties.property(&namespaced_legacy).is_some())
                && !effect.properties.iter().any(|(_, property)| {
                    property.descriptor.parameter_id() == descriptor.parameter_id()
                })
            {
                effect.define_property(descriptor);
            }
        }
        Ok(effect)
    }
}

impl EffectNode {
    /// Glow input channel shared by the definition and legacy project loading.
    pub fn glow_based_on_descriptor() -> PropertyDescriptor {
        let effect_type = EffectType::Glow;
        let parameter = "based_on";
        let mut descriptor = PropertyDescriptor::new(
            effect_type.property_path(parameter),
            "发光基于",
            PropertyValue::Enum("color".to_owned()),
        )
        .with_parameter_id(effect_type.parameter_id(parameter).expect("built-in parameter id"))
        .with_enum_options(vec![
            ParameterEnumOption::new("color", "颜色通道", "mondrian.effect.glow.based_on.color"),
            ParameterEnumOption::new("alpha", "Alpha 通道", "mondrian.effect.glow.based_on.alpha"),
        ])
        .with_animatable(false);
        descriptor.ui_metadata.group_name = Some("发光".to_owned());
        descriptor.ui_metadata.display_order = Some(12);
        descriptor
    }

    /// Inverse affine transform control shared by the definition and project loading.
    pub fn channel_mixer_inverse_descriptor() -> PropertyDescriptor {
        let effect_type = EffectType::ChannelMixer;
        let mut descriptor = PropertyDescriptor::new(
            effect_type.property_path("inverse"),
            "反向",
            PropertyValue::Bool(false),
        )
        .with_parameter_id(effect_type.parameter_id("inverse").expect("built-in parameter id"));
        descriptor.ui_metadata.group_name = Some("通道混合器".to_owned());
        descriptor.ui_metadata.display_order = Some(13);
        descriptor
    }

    /// Static source field shared by the definition and legacy Channel Combiner loading.
    pub fn channel_combiner_second_layer_source_descriptor() -> PropertyDescriptor {
        let effect_type = EffectType::ChannelCombiner;
        let parameter = "second_layer_source";
        let mut descriptor = PropertyDescriptor::new(
            effect_type.property_path(parameter),
            "源图层",
            PropertyValue::VisualSource(crate::VisualSourceReference::Unbound),
        )
        .with_parameter_id(effect_type.parameter_id(parameter).expect("built-in parameter id"));
        descriptor.ui_metadata.group_name = Some("第二图层".to_owned());
        descriptor.ui_metadata.display_order = Some(6);
        descriptor
    }

    /// Create a new effect node with an empty property bag.
    ///
    /// Product authoring must use the fallible `instantiate_effect_node()`
    /// boundary from `mondrian-effects`; this empty constructor is for
    /// definition/runtime assembly where registry availability is handled by
    /// the caller.
    pub fn new(effect_type: EffectType) -> Self {
        Self {
            id: EffectId::new(),
            properties: PropertyBag::default(),
            effect_type,
            params: serde_json::json!({}),
            is_enabled: true,
        }
    }

    /// Fork a placed effect's ownership and automation identities. Parameter
    /// definitions keep their stable IDs and move to the new instance address.
    pub fn fork_author_identities(&mut self) {
        let old_id = self.id;
        self.id = EffectId::new();
        self.properties.fork_author_identities_in_namespace(
            &format!("effect.{old_id}."),
            &format!("effect.{}.", self.id),
        );
    }

    /// Validate one effect instance's parameter schemas and stable identities.
    pub fn validate_author_state(&self) -> crate::Result<()> {
        self.properties.validate()?;
        let mut parameter_ids = HashSet::new();
        for (_, property) in self.properties.iter() {
            let parameter_id = property.descriptor.parameter_id();
            if !parameter_ids.insert(parameter_id.clone()) {
                return Err(crate::MondrianError::WorkflowStepFailed {
                    step_id: "effect_parameter_identity_validation".to_owned(),
                    reason: format!(
                        "Effect {} contains duplicate parameter identity {}",
                        self.id, parameter_id
                    ),
                });
            }
        }
        Ok(())
    }

    pub fn evaluate_property(&self, path: &str, time: TimelineTime) -> Option<PropertyValue> {
        self.properties.evaluate(path, time)
    }

    /// Evaluate one definition-stable parameter independent of instance address.
    pub fn evaluate_parameter(
        &self,
        parameter_id: &ParameterId,
        time: TimelineTime,
    ) -> Option<PropertyValue> {
        self.unique_parameter_property(parameter_id)
            .map(|(_, property)| property.evaluate(time))
    }

    pub fn define_property(&mut self, descriptor: PropertyDescriptor) {
        self.properties.define(descriptor);
    }

    /// Evaluate one floating parameter by stable schema identity.
    pub fn evaluate_f32_parameter(
        &self,
        parameter_id: &ParameterId,
        time: TimelineTime,
        fallback: f32,
    ) -> f32 {
        self.evaluate_parameter(parameter_id, time)
            .and_then(|value| value.as_f32())
            .unwrap_or(fallback)
    }

    /// Evaluate one three-component parameter by stable schema identity.
    pub fn evaluate_vec3_parameter(
        &self,
        parameter_id: &ParameterId,
        time: TimelineTime,
        fallback: glam::Vec3,
    ) -> glam::Vec3 {
        self.evaluate_parameter(parameter_id, time)
            .and_then(|value| value.as_vec3())
            .unwrap_or(fallback)
    }

    /// Evaluate one structured normalized curve by stable schema identity.
    pub fn evaluate_curve_parameter(
        &self,
        parameter_id: &ParameterId,
        time: TimelineTime,
    ) -> Option<crate::automation::NormalizedCurve> {
        self.evaluate_parameter(parameter_id, time).and_then(|value| match value {
            PropertyValue::Curve(curve) => Some(curve),
            _ => None,
        })
    }

    /// Evaluate a structured three-dimensional qualifier sample set by stable schema identity.
    pub fn evaluate_qualifier_samples_parameter(
        &self,
        parameter_id: &ParameterId,
        time: TimelineTime,
    ) -> Option<crate::automation::QualifierSampleSet> {
        self.evaluate_parameter(parameter_id, time).and_then(|value| match value {
            PropertyValue::QualifierSamples(samples) => Some(samples),
            _ => None,
        })
    }

    /// Namespace all property paths with an effect instance prefix.
    ///
    /// Definition-owned Inspector groups are preserved. `fallback_group_name`
    /// is assigned only to older properties that do not define a group.
    /// Called when an effect is placed on a clip to avoid path collisions.
    ///
    /// Not idempotent: calling twice double-prefixes property paths.
    /// Callers must ensure this is called exactly once per clip placement.
    pub fn instantiate_for_clip(&mut self, fallback_group_name: String) {
        let mut namespaced = PropertyBag::default();
        for (_, property) in self.properties.iter() {
            let mut property = property.clone();
            property.descriptor.path = namespaced_effect_path(self.id, &property.descriptor.path);
            property
                .descriptor
                .ui_metadata
                .group_name
                .get_or_insert_with(|| fallback_group_name.clone());
            namespaced.upsert(property);
        }
        self.properties = namespaced;
    }

    /// Evaluate one non-empty text parameter by stable schema identity.
    pub fn evaluate_text_parameter(
        &self,
        parameter_id: &ParameterId,
        time: TimelineTime,
    ) -> Option<String> {
        self.evaluate_parameter(parameter_id, time).and_then(|value| match value {
            PropertyValue::Text(text) if !text.trim().is_empty() => Some(text),
            _ => None,
        })
    }

    /// Evaluate one stable enum key by definition-stable parameter identity.
    pub fn evaluate_enum_parameter(
        &self,
        parameter_id: &ParameterId,
        time: TimelineTime,
    ) -> Option<String> {
        self.evaluate_parameter(parameter_id, time).and_then(|value| match value {
            PropertyValue::Enum(key) => Some(key),
            _ => None,
        })
    }

    /// Evaluate a typed resource reference by stable schema identity.
    pub fn evaluate_resource_parameter(
        &self,
        parameter_id: &ParameterId,
        time: TimelineTime,
    ) -> Option<ParameterResourceReference> {
        self.evaluate_parameter(parameter_id, time).and_then(|value| match value {
            PropertyValue::Resource(reference) => Some(reference),
            _ => None,
        })
    }

    /// Read a static visual source by stable parameter identity.
    ///
    /// Source selection and its offset cannot be animated. Validate the property
    /// before reading so corrupt persisted channels cannot masquerade as Unbound.
    pub fn evaluate_visual_source_parameter(
        &self,
        parameter_id: &ParameterId,
    ) -> Option<crate::VisualSourceReference> {
        let (_, property) = self.unique_parameter_property(parameter_id)?;
        property.validate().ok()?;
        match property.static_value() {
            PropertyValue::VisualSource(reference) => Some(*reference),
            _ => None,
        }
    }

    /// Read a static clip-local mask reference by stable parameter identity.
    /// `Some(None)` denotes an explicitly unbound property.
    pub fn evaluate_mask_reference_parameter(
        &self,
        parameter_id: &ParameterId,
    ) -> Option<Option<MaskId>> {
        let (_, property) = self.unique_parameter_property(parameter_id)?;
        property.validate().ok()?;
        match property.static_value() {
            PropertyValue::MaskReference(reference) => Some(*reference),
            _ => None,
        }
    }

    /// Mutate one property selected by definition-stable parameter identity.
    pub fn set_static_value_by_parameter(
        &mut self,
        parameter_id: &ParameterId,
        value: PropertyValue,
    ) -> crate::Result<()> {
        let path = self
            .unique_parameter_property(parameter_id)
            .map(|(path, _)| path.to_string())
            .ok_or_else(|| crate::MondrianError::WorkflowStepFailed {
            step_id: "effect_set_static_value".to_string(),
            reason: format!("effect parameter does not exist: {parameter_id}"),
        })?;
        self.properties.set_static_value(&path, value)
    }

    fn unique_parameter_property(
        &self,
        parameter_id: &ParameterId,
    ) -> Option<(&str, &crate::automation::AnimatedProperty)> {
        let mut matches = self
            .properties
            .iter()
            .filter(|(_, property)| property.descriptor.parameter_id() == parameter_id);
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    }
}

impl crate::automation::PropertyHost for EffectNode {
    fn property_bag(&self) -> crate::Result<PropertyBag> {
        Ok(self.properties.clone())
    }

    fn apply_property_mutation(
        &mut self,
        mutation: crate::automation::PropertyMutation,
    ) -> crate::Result<()> {
        self.properties.apply_mutation(mutation)
    }
}

/// Build a namespaced property path scoped to a single effect instance.
pub fn namespaced_effect_path(effect_id: EffectId, path: &str) -> String {
    if let Some(rest) = path.strip_prefix("effect.") {
        format!("effect.{effect_id}.{rest}")
    } else {
        format!("effect.{effect_id}.{path}")
    }
}

/// Parse an [`EffectId`] from a namespaced property path.
///
/// Effect property paths have the form `effect.<UUID>.<rest>`. This function
/// extracts the UUID segment and parses it into an `EffectId`.
///
/// Returns `None` if the path does not start with `effect.` or the second
/// segment is not a valid UUID.
pub fn parse_effect_id_from_property_path(path: &str) -> Option<EffectId> {
    let mut segments = path.split('.');
    if segments.next()? != "effect" {
        return None;
    }
    let id_raw = segments.next()?;
    uuid::Uuid::parse_str(id_raw).ok().map(EffectId)
}

impl crate::AuthoringFootprint for EffectNode {
    fn collect_authoring_footprint(
        &self,
        collector: &mut crate::AuthoringFootprintCollector,
    ) -> std::result::Result<(), crate::AuthoringFootprintError> {
        let Self {
            id: _,
            effect_type,
            properties,
            params,
            is_enabled: _,
        } = self;
        collector.collect(effect_type)?;
        collector.collect(properties)?;
        collector.collect(params)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_effect_preserves_project_wire_and_definition_identity() {
        let wire = serde_json::json!({ "Plugin": "plugin.saved.effect" });
        let effect_type: EffectType = serde_json::from_value(wire.clone()).expect("read effect");
        assert_eq!(
            effect_type,
            EffectType::External("plugin.saved.effect".to_owned())
        );
        assert_eq!(effect_type.key(), "plugin.saved.effect");
        assert_eq!(
            serde_json::to_value(&effect_type).expect("write effect"),
            wire
        );
    }

    #[test]
    fn parse_effect_id_from_property_path_extracts_valid_uuid() {
        let id = EffectId::new();
        let path = format!("effect.{}.some.parameter", id);
        let parsed = parse_effect_id_from_property_path(&path);
        assert_eq!(parsed, Some(id));
    }

    #[test]
    fn parse_effect_id_from_property_path_rejects_non_effect_prefix() {
        assert_eq!(
            parse_effect_id_from_property_path("transform.position"),
            None
        );
    }

    #[test]
    fn parse_effect_id_from_property_path_rejects_invalid_uuid() {
        assert_eq!(
            parse_effect_id_from_property_path("effect.not-a-uuid.param"),
            None
        );
    }

    #[test]
    fn parse_effect_id_from_property_path_rejects_too_few_segments() {
        assert_eq!(parse_effect_id_from_property_path("effect"), None);
        assert_eq!(
            parse_effect_id_from_property_path("effect.a1b2c3d4e5f6"),
            None
        );
    }

    #[test]
    fn crop_effect_author_state_round_trips_without_legacy_translation() {
        let mut effect = EffectNode::new(EffectType::Crop);
        effect.define_property(
            PropertyDescriptor::new(
                EffectType::Crop.property_path("left"),
                "左侧",
                PropertyValue::Float(12.5),
            )
            .with_parameter_id(
                EffectType::Crop.parameter_id("left").expect("Crop parameter identity"),
            ),
        );

        let json = serde_json::to_string(&effect).expect("serialize Crop author state");
        let reopened: EffectNode =
            serde_json::from_str(&json).expect("deserialize Crop author state");

        assert_eq!(reopened, effect);
        assert_eq!(reopened.effect_type.key(), "builtin.crop");
    }

    #[test]
    fn clip_instantiation_preserves_definition_owned_property_groups() {
        let mut effect = EffectNode::new(EffectType::HdrGrading);
        let mut grouped = PropertyDescriptor::new(
            EffectType::HdrGrading.property_path("global_exposure"),
            "Exposure",
            PropertyValue::Float(0.0),
        );
        grouped.ui_metadata.group_name = Some("HDR · Global".to_owned());
        effect.define_property(grouped);
        effect.define_property(PropertyDescriptor::new(
            EffectType::HdrGrading.property_path("legacy"),
            "Legacy",
            PropertyValue::Float(0.0),
        ));

        effect.instantiate_for_clip("HDR Grading".to_owned());

        let groups = effect
            .properties
            .iter()
            .map(|(_, property)| property.descriptor.ui_metadata.group_name.as_deref())
            .collect::<Vec<_>>();
        assert!(groups.contains(&Some("HDR · Global")));
        assert!(groups.contains(&Some("HDR Grading")));
    }
}
