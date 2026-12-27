//! Invocation metadata and existing mapped-file payloads for declared inputs.
//! There is no decoder, author state, cache or native instance in this packet.
use super::*;

#[cfg(test)]
#[path = "input_layout_tests.rs"]
mod layout_tests;

use crate::openfx_host::OpenFxClipComponent;

/// A connected native Clip slot, its default layout, and its declared component families.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenFxInputPort {
    pub(super) name: String,
    pub(super) components: OpenFxClipComponent,
    allowed_components: u8,
}

/// Immutable native connection layout. Declaration capabilities and per-time
/// image availability are separate; a named layout can have no connections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "clips",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum OpenFxInputLayout {
    /// A single RGBA Source and its provider.
    Source,
    /// A Generator without Source.
    OutputOnly,
    /// Exact Clip identities in the compiler's slot order.
    Named(Box<[OpenFxInputPort]>),
}

impl OpenFxInputLayout {
    pub(crate) const MAX_NAMED_INPUTS: usize = 64;

    pub(crate) fn for_context(context: OpenFxContext) -> Result<Self, OpenFxHostError> {
        match context {
            OpenFxContext::Filter | OpenFxContext::Retimer => Ok(Self::Source),
            OpenFxContext::Generator => Ok(Self::OutputOnly),
            OpenFxContext::Transition => {
                Ok(Self::named_rgba(["SourceFrom".into(), "SourceTo".into()]))
            }
            OpenFxContext::General => Err(invalid(
                "General requires an explicit declared input layout",
            )),
        }
    }

    pub(crate) fn named_rgba(names: impl IntoIterator<Item = String>) -> Self {
        Self::Named(
            names
                .into_iter()
                .map(|name| OpenFxInputPort {
                    name,
                    components: OpenFxClipComponent::Rgba,
                    allowed_components: component_bit(OpenFxClipComponent::Rgba),
                })
                .collect(),
        )
    }

    /// Whether this declaration can be offered as a connected General input.
    pub(crate) fn supports_general_input(clip: &OpenFxClipDescription) -> bool {
        clip.name != "Output" && general_components(clip).is_some()
    }

    /// Select the exact native backing independently of the graph frame format.
    /// General can project RGB or Alpha from the original RGBA graph source.
    /// Optionality controls input connection admission.
    pub fn named(
        description: &OpenFxFilterDescription,
        connected: Vec<String>,
    ) -> Result<Self, OpenFxHostError> {
        super::super::description::clips::validate(&description.clips)?;
        if connected.len() > Self::MAX_NAMED_INPUTS {
            return Err(invalid("native connected layout exceeds its bound"));
        }
        for clip in &description.clips {
            if clip.name != "Output" && !clip.optional && !connected.contains(&clip.name) {
                return Err(invalid("connected layout omits a required Clip"));
            }
        }
        let mut ports = prepared_vec(connected.len())?;
        for name in connected {
            let clip = description
                .clips
                .iter()
                .find(|clip| clip.name == name)
                .ok_or_else(|| invalid("connected layout names an undeclared Clip"))?;
            let components = general_components(clip)
                .ok_or_else(|| invalid("connected Clip requires unsupported components"))?;
            let allowed_components = clip
                .supported_components
                .iter()
                .fold(0, |mask, &component| mask | component_bit(component));
            ports.push(OpenFxInputPort { name, components, allowed_components });
        }
        let value = Self::Named(ports.into_boxed_slice());
        value.validate(OpenFxContext::General)?;
        Ok(value)
    }

    pub(crate) fn validate(&self, context: OpenFxContext) -> Result<(), OpenFxHostError> {
        if let Self::Named(ports) = self {
            let mut seen = std::collections::BTreeSet::new();
            if ports.len() > Self::MAX_NAMED_INPUTS
                || ports.iter().any(|port| {
                    let name = &port.name;
                    name.is_empty()
                        || name.len() > 256
                        || name.contains('\0')
                        || name == "Output"
                        || !seen.insert(name)
                        || port.allowed_components & !ALL_COMPONENTS != 0
                        || default_components(port.allowed_components) != Some(port.components)
                })
            {
                return Err(invalid(
                    "native connected layout has invalid names or exceeds its bound",
                ));
            }
        }
        let admitted = match (context, self) {
            (OpenFxContext::Filter | OpenFxContext::Retimer, Self::Source)
            | (OpenFxContext::Generator, Self::OutputOnly)
            | (OpenFxContext::General, Self::Named(_)) => true,
            (OpenFxContext::Transition, Self::Named(ports)) => {
                ports
                    .iter()
                    .all(|port| port.allowed_components == component_bit(OpenFxClipComponent::Rgba))
                    && ports.iter().map(|port| port.name.as_str()).eq(["SourceFrom", "SourceTo"])
            }
            _ => false,
        };
        if !admitted {
            return Err(invalid(
                "native connection layout differs from the selected context",
            ));
        }
        Ok(())
    }

    pub(crate) fn has_source(&self) -> bool {
        matches!(self, Self::Source)
    }
    pub(crate) fn ports(&self) -> Option<&[OpenFxInputPort]> {
        match self {
            Self::Named(ports) => Some(ports),
            _ => None,
        }
    }
    pub(super) fn port(
        &self,
        clip: source_input::InputClip,
    ) -> Result<&OpenFxInputPort, OpenFxHostError> {
        match clip {
            source_input::InputClip::Named { slot } => {
                self.ports().and_then(|ports| ports.get(slot as usize))
            }
            source_input::InputClip::Source => None,
        }
        .ok_or_else(|| invalid("input Clip is outside the frozen native layout"))
    }
    pub(super) fn components(
        &self,
        clip: source_input::InputClip,
    ) -> Result<OpenFxClipComponent, OpenFxHostError> {
        if clip == source_input::InputClip::Source && self.has_source() {
            Ok(OpenFxClipComponent::Rgba)
        } else {
            self.port(clip).map(|port| port.components)
        }
    }
    pub(super) fn allows_components(
        &self,
        clip: source_input::InputClip,
        selected: OpenFxClipComponent,
    ) -> bool {
        match clip {
            source_input::InputClip::Source => {
                self.has_source() && selected == OpenFxClipComponent::Rgba
            }
            source_input::InputClip::Named { .. } => self
                .port(clip)
                .is_ok_and(|port| port.allowed_components & component_bit(selected) != 0),
        }
    }
    pub(crate) fn input_count(&self) -> usize {
        match self {
            Self::Source => 1,
            Self::OutputOnly => 0,
            Self::Named(ports) => ports.len(),
        }
    }
    pub(crate) fn named_input_count(&self) -> usize {
        self.ports().map_or(0, <[OpenFxInputPort]>::len)
    }
    pub(crate) fn retained_bytes(&self) -> usize {
        self.ports().map_or(0, |ports| {
            ports
                .iter()
                .try_fold(std::mem::size_of_val(ports), |bytes, port| {
                    bytes.checked_add(port.name.capacity())
                })
                .unwrap_or(usize::MAX)
        })
    }
}

const COMPONENT_PRIORITY: [OpenFxClipComponent; 3] = [
    OpenFxClipComponent::Rgba,
    OpenFxClipComponent::Rgb,
    OpenFxClipComponent::Alpha,
];
const fn component_bit(component: OpenFxClipComponent) -> u8 {
    1 << component as u8
}
const ALL_COMPONENTS: u8 = component_bit(OpenFxClipComponent::Rgba)
    | component_bit(OpenFxClipComponent::Rgb)
    | component_bit(OpenFxClipComponent::Alpha);

fn default_components(mask: u8) -> Option<OpenFxClipComponent> {
    COMPONENT_PRIORITY
        .into_iter()
        .find(|&components| mask & component_bit(components) != 0)
}
fn general_components(clip: &OpenFxClipDescription) -> Option<OpenFxClipComponent> {
    COMPONENT_PRIORITY
        .into_iter()
        .find(|components| clip.supported_components.contains(components))
}

/// One exactly admitted per-port container. The existing metadata grant charges
/// its cells; allocation failure must not abort the parent application.
pub(super) fn prepared_vec<T>(count: usize) -> Result<Vec<T>, OpenFxHostError> {
    if count > OpenFxInputLayout::MAX_NAMED_INPUTS {
        return Err(invalid("named metadata count exceeds its layout bound"));
    }
    let bytes = count
        .checked_mul(std::mem::size_of::<T>())
        .ok_or_else(|| invalid("named metadata storage overflows"))?;
    let mut values = Vec::new();
    values.try_reserve_exact(count).map_err(|_| source_frames::refusal(bytes))?;
    if values.capacity() > count {
        return Err(source_frames::refusal(
            values.capacity().saturating_mul(std::mem::size_of::<T>()),
        ));
    }
    Ok(values)
}

#[cfg(test)]
thread_local! {
    static REFUSE_PACKET_ALLOCATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// One deterministic parent allocation failure; no Product worker/test plugin change.
#[cfg(test)]
pub(crate) fn refuse_next_packet_allocation() {
    REFUSE_PACKET_ALLOCATION.with(|flag| assert!(!flag.replace(true)));
}

/// Packet cells must be reserved during admission, before the session serial or
/// any native loan changes. Conversion later only fills this exact capacity.
pub(super) fn reserve_packet(count: usize) -> Result<Vec<DeliveredInput>, OpenFxHostError> {
    #[cfg(test)]
    if REFUSE_PACKET_ALLOCATION.with(|flag| flag.replace(false)) {
        let bytes = count
            .checked_mul(std::mem::size_of::<DeliveredInput>())
            .ok_or_else(|| invalid("named packet storage overflows"))?;
        return Err(source_frames::refusal(bytes));
    }
    prepared_vec(count)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputRange {
    /// Nominal image labels published as OFX FrameRange, not a fetch boundary.
    /// Negative infinity denotes an unbounded lower endpoint.
    #[serde(with = "range_endpoint")]
    pub first: f64,
    /// Last nominal image label; it does not clamp actual producer requests.
    /// Positive infinity denotes an unbounded upper endpoint.
    #[serde(with = "range_endpoint")]
    pub last: f64,
}

impl InputRange {
    /// Exact unbounded metadata, without an invented finite availability range.
    pub const UNBOUNDED: Self = Self { first: f64::NEG_INFINITY, last: f64::INFINITY };
}

// JSON numbers cannot carry infinity. Keep finite packets numeric and encode
// only the two signed unbounded endpoints explicitly, never as JSON null. This
// codec is restricted to Clip range metadata; render/query times stay finite.
mod range_endpoint {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
        if value.is_finite() {
            serializer.serialize_f64(*value)
        } else if *value == f64::NEG_INFINITY {
            serializer.serialize_str("-infinity")
        } else if *value == f64::INFINITY {
            serializer.serialize_str("+infinity")
        } else {
            Err(serde::ser::Error::custom(
                "NaN is not a nominal range endpoint",
            ))
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Endpoint {
            Finite(f64),
            Unbounded(String),
        }
        match Endpoint::deserialize(deserializer)? {
            Endpoint::Finite(value) if value.is_finite() => Ok(value),
            Endpoint::Unbounded(value) if value == "-infinity" => Ok(f64::NEG_INFINITY),
            Endpoint::Unbounded(value) if value == "+infinity" => Ok(f64::INFINITY),
            _ => Err(serde::de::Error::custom("invalid nominal range endpoint")),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TransitionInputRanges {
    pub source_from: InputRange,
    pub source_to: InputRange,
}

impl TransitionInputRanges {
    pub(crate) fn into_ranges(self) -> Box<[InputRange]> {
        Box::new([self.source_from, self.source_to])
    }
    /// Lower the original inclusive endpoint frame coordinates, already derived
    /// from each half-open author range on the common Sequence grid.
    pub fn from_frame_ranges(ranges: [(i64, i64); 2]) -> Self {
        Self {
            source_from: InputRange {
                first: ranges[0].0 as f64,
                last: ranges[0].1 as f64,
            },
            source_to: InputRange {
                first: ranges[1].0 as f64,
                last: ranges[1].1 as f64,
            },
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeliveredInput {
    pub clip: source_input::InputClip,
    pub range: InputRange,
    pub alpha: mondrian_core::ColorFrameAlpha,
    pub sampling: mondrian_core::ImageSampling,
    pub current: source_input::InputGeometry,
    #[serde(deserialize_with = "source_frames::required_optional")]
    pub images: Option<source_frames::Manifest>,
}

/// Take the read-only images before publishing the Render to the dispatch thread.
///
/// # Safety
/// Each handle must be a fresh transfer from the authenticated parent for
/// this worker and serial. Reject aliases before taking ownership.
#[cfg(target_os = "windows")]
pub(super) unsafe fn admit_read_handles(
    inputs: &mut [DeliveredInput],
) -> Result<(), OpenFxHostError> {
    if inputs.len() > OpenFxInputLayout::MAX_NAMED_INPUTS {
        return Err(invalid("too many native input handles"));
    }
    let handle =
        |input: &DeliveredInput| input.images.as_ref().and_then(|image| image.read_handle());
    for (i, input) in inputs.iter().enumerate() {
        if let Some(value) = handle(input)
            && inputs[..i].iter().any(|other| handle(other) == Some(value))
        {
            return Err(invalid("native inputs share a transferred handle"));
        }
    }
    for image in inputs.iter_mut().filter_map(|input| input.images.as_mut()) {
        // SAFETY: the caller supplies the transfer and the handles are distinct.
        unsafe { image.admit_read_handle() }?;
    }
    Ok(())
}

impl DeliveredInput {
    pub fn format(&self) -> mondrian_effects::EffectValueFormat {
        // This versioned native profile is scene-linear RGBA Float, not a
        // serialization of the internal graph's open-ended value-format model.
        mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            mondrian_effects::EffectColorDomain::SceneLinearRgb,
            self.alpha,
        )
    }
    pub fn domain(
        &self,
        current: f64,
    ) -> Result<source_frames::SourceFrameDomain, OpenFxHostError> {
        source_frames::SourceFrameDomain::connected(
            current,
            self.range.first,
            self.range.last,
            self.sampling,
            self.format(),
        )
    }
}

pub(super) fn required_optional<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Box<[DeliveredInput]>>, D::Error> {
    Deserialize::deserialize(d)
}

pub(super) fn validate_set(
    inputs: &[DeliveredInput],
    expected: usize,
    timing: &OpenFxRenderTiming,
    output_sampling: mondrian_core::ImageSampling,
) -> Result<(), OpenFxHostError> {
    if expected > OpenFxInputLayout::MAX_NAMED_INPUTS || inputs.len() != expected {
        return Err(invalid(
            "named input count differs from the prepared layout",
        ));
    }
    // Immutable slots select values independently of packet order.
    for slot in 0..expected as u16 {
        if inputs
            .iter()
            .filter(|v| v.clip == source_input::InputClip::Named { slot })
            .count()
            != 1
        {
            return Err(invalid("named input set repeats or omits a declared clip"));
        }
    }
    for input in inputs {
        input.domain(timing.frame)?;
        input.current.validate_for_clip(
            timing.frame,
            &OpenFxRenderTiming {
                first_frame: input.range.first,
                last_frame: input.range.last,
                ..timing.clone()
            },
            input.sampling,
            input.clip,
        )?;
        if !matches!(
            input.alpha,
            mondrian_core::ColorFrameAlpha::StraightFloat
                | mondrian_core::ColorFrameAlpha::PremultipliedFloat
                | mondrian_core::ColorFrameAlpha::Opaque
        ) {
            return Err(invalid(
                "named input does not declare native Float alpha association",
            ));
        }
        if input.sampling.render_scale() != output_sampling.render_scale() {
            return Err(invalid(
                "named input render scale differs from the invocation",
            ));
        }
    }
    Ok(())
}

pub(super) struct InitialDelivery {
    pub clip: source_input::InputClip,
    pub range: InputRange,
    pub format: mondrian_effects::EffectValueFormat,
    pub sampling: mondrian_core::ImageSampling,
    pub current: source_input::InputGeometry,
    pub delivery: Option<source_frames::Delivery>,
}

/// Observe each original port before native creation/actions. Metadata-only
/// owners defer pixel work until a native fetch; already-owned real frames keep
/// their existing delivery and simultaneous-backing admission.
pub(super) fn validate_ranges(ranges: &[InputRange], current: f64) -> Result<(), OpenFxHostError> {
    if !current.is_finite()
        || ranges.len() > OpenFxInputLayout::MAX_NAMED_INPUTS
        || ranges
            .iter()
            .any(|range| !valid_native_nominal_frame_range(range.first, range.last))
    {
        return Err(invalid("named current time, ranges or count are invalid"));
    }
    Ok(())
}

pub(super) fn prepare_current(
    (ranges, ports): (&[InputRange], &[OpenFxInputPort]),
    timing: &OpenFxRenderTiming,
    output_sampling: mondrian_core::ImageSampling,
    output_format: mondrian_effects::EffectValueFormat,
    held_bytes: usize,
    owner: &mut dyn source_input::RenderOwner,
    deadline: Instant,
    #[cfg(target_os = "macos")] mut transfer: Option<&mut source_transfer::Sender>,
) -> Result<Vec<InitialDelivery>, OpenFxHostError> {
    validate_ranges(ranges, timing.frame)?;
    if ranges.len() != ports.len() {
        return Err(invalid("named ranges and prepared ports differ"));
    }
    let mut one = |clip, range: InputRange, components, held: usize| {
        source_input::check_input_owner(owner, deadline)?;
        let request = source_input::InputRequest {
            clip,
            negotiated: None,
            time: timing.frame,
            held_native_bytes: held,
            deadline,
            region: None,
        };
        let prepared = owner.prepare_input(request)?;
        source_input::check_input_owner(owner, deadline)?;
        let (actual_format, sampling, current, resolved) = match prepared {
            source_input::InputPreparation::Metadata { geometry, format, sampling } => {
                (format, sampling, geometry, None)
            }
            source_input::InputPreparation::Image(resolved) => (
                resolved.frame().format(),
                resolved.frame().sampling(),
                source_input::InputGeometry::from_resolved(timing.frame, &resolved)?,
                Some(resolved),
            ),
        };
        let format = actual_format.with_alpha(match actual_format.alpha() {
            mondrian_core::ColorFrameAlpha::StraightCoverage => {
                mondrian_core::ColorFrameAlpha::StraightFloat
            }
            mondrian_core::ColorFrameAlpha::PremultipliedCoverage => {
                mondrian_core::ColorFrameAlpha::PremultipliedFloat
            }
            alpha => alpha,
        });
        if format.domain() != output_format.domain()
            || format.precision() != output_format.precision()
            || sampling.render_scale() != output_sampling.render_scale()
        {
            return Err(source_input::delivery_error(
                "named current image changed the requested RGB domain or render scale",
            ));
        }
        let domain = source_frames::SourceFrameDomain::connected(
            timing.frame,
            range.first,
            range.last,
            sampling,
            format,
        )?
        .with_components(components);
        let selected_timing = OpenFxRenderTiming {
            first_frame: range.first,
            last_frame: range.last,
            ..timing.clone()
        };
        current.validate_for_clip(timing.frame, &selected_timing, sampling, clip)?;
        let delivery = match resolved {
            Some(resolved) if resolved.frame().extent().is_empty() => {
                source_input::admit_absent_input(
                    &resolved,
                    request,
                    &selected_timing,
                    sampling,
                    actual_format,
                    owner,
                )?;
                None
            }
            Some(resolved) => {
                let held =
                    held.checked_add(resolved.frame().retained_bytes()).ok_or_else(|| {
                        source_input::delivery_error("named current input backing overflows")
                    })?;
                source_frames::Delivery::acquire_in_domain(
                    &[source_frames::SourceFrame {
                        time: timing.frame,
                        x: resolved.x,
                        y: resolved.y,
                        frame: resolved.frame().view(),
                        rod: resolved.rod,
                        canonical_rod: resolved.canonical_rod,
                    }],
                    domain,
                    #[cfg(target_os = "macos")]
                    transfer.as_deref_mut(),
                    &mut |request| match request {
                        source_frames::DeliveryService::Checkpoint => {
                            source_input::check_input_owner(owner, deadline).map(|()| true)
                        }
                        source_frames::DeliveryService::Memory(bytes)
                        | source_frames::DeliveryService::ReusableMemory(bytes) => owner
                            .acquire_memory(held.checked_add(bytes).ok_or_else(|| {
                                source_input::delivery_error("named current image grant overflows")
                            })?),
                    },
                )
                .map_err(|error| match error {
                    OpenFxHostError::Frame(_) => source_input::classify_delivery_error(error),
                    _ => error,
                })?
            }
            None => None,
        };
        Ok(InitialDelivery { clip, range, format, sampling, current, delivery })
    };
    let mut result = prepared_vec(ranges.len())?;
    let mut held = held_bytes;
    for (slot, (range, port)) in ranges.iter().zip(ports).enumerate() {
        let input = one(
            source_input::InputClip::Named { slot: slot as u16 },
            *range,
            port.components,
            held,
        )?;
        held = held
            .checked_add(
                input
                    .delivery
                    .as_ref()
                    .map_or(0, source_frames::Delivery::transient_backing_bytes),
            )
            .ok_or_else(|| {
                source_input::delivery_error("simultaneous named input files overflow")
            })?;
        result.push(input);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{ColorFrameAlpha, ImageSampling};
    use mondrian_effects::{
        EffectColorDomain, EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision,
    };

    struct Owner {
        requests: Vec<(source_input::InputClip, usize)>,
        grants: Vec<usize>,
        limit: usize,
    }

    impl source_input::RenderOwner for Owner {
        fn observe(
            &mut self,
            _: OpenFxRenderObservation<'_>,
        ) -> Result<mondrian_effects::EffectProcessorQuestionState, OpenFxHostError> {
            Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
        }
        fn acquire_memory(&mut self, bytes: usize) -> Result<bool, OpenFxHostError> {
            self.grants.push(bytes);
            Ok(bytes <= self.limit)
        }
        fn resolve_input(
            &mut self,
            request: source_input::InputRequest,
        ) -> Result<source_input::ResolvedInput, OpenFxHostError> {
            self.requests.push((request.clip, request.held_native_bytes));
            let alpha = match request.clip {
                source_input::InputClip::Named { slot: 0 } => ColorFrameAlpha::StraightCoverage,
                source_input::InputClip::Named { slot: 1 } => ColorFrameAlpha::Opaque,
                _ => panic!("not in this exact declared layout"),
            };
            let frame = EffectFloatFrame::from_pixels(
                EffectFrameExtent::new(1, 1),
                format(alpha),
                ImageSampling::UNIT_SQUARE,
                vec![[-2., 4., 0.5, 1.]],
            )?;
            source_input::ResolvedInput::from_frame(
                frame,
                [0, 0],
                source_input::InputBounds { x1: 0, y1: 0, x2: 1, y2: 1 },
                [0., 0., 1., 1.],
            )
        }
    }

    fn format(alpha: ColorFrameAlpha) -> EffectValueFormat {
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            alpha,
        )
    }

    #[test]
    fn original_port_metadata_and_eager_absence_need_no_mapped_file() {
        struct MetadataOwner(Owner, bool);
        impl source_input::RenderOwner for MetadataOwner {
            fn observe(
                &mut self,
                event: OpenFxRenderObservation<'_>,
            ) -> Result<mondrian_effects::EffectProcessorQuestionState, OpenFxHostError>
            {
                source_input::RenderOwner::observe(&mut self.0, event)
            }
            fn acquire_memory(&mut self, bytes: usize) -> Result<bool, OpenFxHostError> {
                source_input::RenderOwner::acquire_memory(&mut self.0, bytes)
            }
            fn prepare_input(
                &mut self,
                request: source_input::InputRequest,
            ) -> Result<source_input::InputPreparation, OpenFxHostError> {
                self.0.requests.push((request.clip, request.held_native_bytes));
                let (par, alpha, width, height) = match request.clip {
                    source_input::InputClip::Named { slot: 0 } => (
                        mondrian_core::SampleAspectRatio::new(3, 2).unwrap(),
                        ColorFrameAlpha::StraightCoverage,
                        3,
                        2,
                    ),
                    source_input::InputClip::Named { slot: 1 } => (
                        mondrian_core::SampleAspectRatio::SQUARE,
                        ColorFrameAlpha::Opaque,
                        0,
                        0,
                    ),
                    _ => panic!("foreign port"),
                };
                let sampling =
                    ImageSampling::new(par, [mondrian_core::Rational::new(1, 1); 2]).unwrap();
                let extent = EffectFrameExtent::new(width as u32, height as u32);
                let rod = source_input::InputBounds::from_extent(-1, 2, extent)?;
                let canonical_rod = rod.canonical_region(sampling)?;
                if self.1 && extent.is_empty() {
                    let frame =
                        EffectFloatFrame::from_pixels(extent, format(alpha), sampling, Vec::new())?;
                    let resolved = source_input::ResolvedInput::from_frame(
                        frame,
                        [rod.x1, rod.y1],
                        rod,
                        canonical_rod,
                    )?;
                    return Ok(source_input::InputPreparation::Image(resolved));
                }
                Ok(source_input::InputPreparation::Metadata {
                    geometry: source_input::InputGeometry {
                        time: request.time,
                        x: -1,
                        y: 2,
                        width,
                        height,
                        pixel_aspect_ratio: par.to_f64(),
                        canonical_rod,
                    },
                    format: format(alpha),
                    sampling,
                })
            }
            fn resolve_input(
                &mut self,
                _: source_input::InputRequest,
            ) -> Result<source_input::ResolvedInput, OpenFxHostError> {
                panic!("initial port metadata must not request pixels")
            }
        }
        let timing = OpenFxRenderTiming {
            frame: 0.25,
            frame_rate: 16.,
            first_frame: -1.,
            last_frame: 1.,
        };
        let ranges = TransitionInputRanges::from_frame_ranges([(-2, 2), (-3, 3)]);
        let layout = OpenFxInputLayout::for_context(OpenFxContext::Transition).unwrap();
        for eager_absence in [false, true] {
            let mut owner = MetadataOwner(
                Owner { requests: Vec::new(), grants: Vec::new(), limit: 0 },
                eager_absence,
            );
            let held = MAX_FRAME_BYTES;
            let inputs = prepare_current(
                (&ranges.into_ranges(), layout.ports().unwrap()),
                &timing,
                ImageSampling::UNIT_SQUARE,
                format(ColorFrameAlpha::StraightFloat),
                held,
                &mut owner,
                Instant::now() + Duration::from_secs(10),
                #[cfg(target_os = "macos")]
                None,
            )
            .unwrap();
            assert_eq!(
                owner.0.requests,
                [
                    (source_input::InputClip::Named { slot: 0 }, held),
                    (source_input::InputClip::Named { slot: 1 }, held)
                ]
            );
            assert!(
                owner.0.grants.is_empty(),
                "no fabricated image backing is admitted"
            );
            assert!(inputs.iter().all(|input| input.delivery.is_none()));
            assert_eq!(inputs[0].format.alpha(), ColorFrameAlpha::StraightFloat);
            assert_eq!(
                inputs[0].sampling.sample_aspect_ratio(),
                mondrian_core::SampleAspectRatio::new(3, 2).unwrap()
            );
            assert_eq!((inputs[0].current.width, inputs[0].current.height), (3, 2));
            assert!(inputs[1].current.is_empty());
            assert_eq!(inputs[1].format.alpha(), ColorFrameAlpha::Opaque);
        }
    }

    #[test]
    fn named_ranges_do_not_require_current_images_but_reject_invalid_domains() {
        let ranges = TransitionInputRanges::from_frame_ranges([(2, 48), (-16, -1)]);
        assert!(validate_ranges(&ranges.into_ranges(), 1.25).is_ok());
        for current in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(validate_ranges(&ranges.into_ranges(), current).is_err());
        }
        for invalid in [
            InputRange { first: f64::NAN, last: 48. },
            InputRange { first: f64::INFINITY, last: f64::INFINITY },
            InputRange { first: f64::NEG_INFINITY, last: f64::NEG_INFINITY },
            InputRange { first: 2., last: -1. },
        ] {
            assert!(validate_ranges(
                &TransitionInputRanges { source_from: invalid, ..ranges }.into_ranges(),
                1.25,
            )
            .is_err());
            assert!(source_frames::SourceFrameDomain::connected(
                1.25,
                invalid.first,
                invalid.last,
                ImageSampling::UNIT_SQUARE,
                format(ColorFrameAlpha::StraightFloat),
            )
            .is_err());
        }
    }

    #[test]
    fn nominal_unbounded_endpoints_round_trip_without_json_null_or_time_authority() {
        for range in [
            InputRange::UNBOUNDED,
            InputRange { first: f64::NEG_INFINITY, last: -2. },
            InputRange { first: 3., last: f64::INFINITY },
            InputRange { first: -7.5, last: 0.25 },
        ] {
            let json = serde_json::to_value(range).unwrap();
            assert!(!json["first"].is_null() && !json["last"].is_null());
            let decoded: InputRange = serde_json::from_value(json).unwrap();
            assert_eq!((decoded.first, decoded.last), (range.first, range.last));
            assert!(validate_ranges(&[decoded], 1.25).is_ok());
            let timing = OpenFxRenderTiming {
                frame: 1.25,
                frame_rate: 24.,
                first_frame: decoded.first,
                last_frame: decoded.last,
            };
            for time in [-4_294_967_296.25, 4_294_967_296.25] {
                assert!(
                    source_input::InputClip::Named { slot: 0 }.admits_request_time(&timing, time)
                );
            }
            for time in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                assert!(
                    !source_input::InputClip::Named { slot: 0 }.admits_request_time(&timing, time)
                );
            }
            if !decoded.first.is_finite() || !decoded.last.is_finite() {
                assert!(
                    validate_timing(&timing).is_err(),
                    "render timing remains finite"
                );
                assert!(!source_input::InputClip::Source.admits_request_time(&timing, 0.));
            }
        }
        assert_eq!(
            serde_json::to_value(InputRange::UNBOUNDED).unwrap(),
            serde_json::json!({"first": "-infinity", "last": "+infinity"})
        );
        for bad in [
            serde_json::Value::Null,
            serde_json::json!("Infinity"),
            serde_json::json!("NaN"),
            serde_json::json!("7.5"),
            serde_json::json!({}),
        ] {
            assert!(serde_json::from_value::<InputRange>(serde_json::json!({
                "first": bad, "last": 3.
            }))
            .is_err());
        }
        assert!(serde_json::to_value(InputRange { first: f64::NAN, last: 3. }).is_err());
    }

    #[test]
    fn native_frame_domains_admit_the_final_image_period_without_including_the_next_frame() {
        use mondrian_core::{Rational, SampleAspectRatio, TimelineTime, TimelineTimeRange};
        for rate in [
            Rational::new(16, 1),
            Rational::new(60, 1),
            Rational::new(24000, 1001),
            Rational::new(30000, 1001),
            Rational::new(60000, 1001),
        ] {
            let geometry =
                mondrian_effects::EffectProjectGeometry::new(1, 1, SampleAspectRatio::SQUARE)
                    .unwrap();
            for (start, count) in [(0, 1), (-4, 4), (3, 2), (15, 1), (123, 2)] {
                let owner = TimelineTimeRange::new(
                    TimelineTime::new(start * rate.den, rate.num).unwrap(),
                    TimelineTime::new(count * rate.den, rate.num).unwrap(),
                )
                .unwrap();
                let context =
                    mondrian_effects::EffectFrameContext::new(rate, geometry, owner).unwrap();
                let frames = context.available_frames().unwrap();
                let inputs = TransitionInputRanges::from_frame_ranges([frames; 2]);
                for half_frame in (2 * start - 1)..=(2 * (start + count)) {
                    let time = TimelineTime::new(half_frame * rate.den, 2 * rate.num).unwrap();
                    let current = context.frame_coordinate(time);
                    let expected = owner.contains(time).unwrap();
                    let timing = OpenFxRenderTiming {
                        frame: current,
                        frame_rate: rate.to_f64(),
                        first_frame: frames.0 as f64,
                        last_frame: frames.1 as f64,
                    };
                    // Use the original exact half-open owner as the oracle, rather
                    // than repeating the native adapter's floating-point predicate.
                    assert_eq!(
                        validate_timing(&timing).is_ok(),
                        expected,
                        "timing {timing:?}"
                    );
                    assert!(
                        validate_ranges(&inputs.into_ranges(), current).is_ok(),
                        "inputs at {current}"
                    );
                    assert_eq!(
                        admits_native_frame_sample(timing.first_frame, timing.last_frame, current),
                        expected,
                        "real image admission at {current}"
                    );
                    assert!(
                        source_frames::SourceFrameDomain::connected(
                            current,
                            timing.first_frame,
                            timing.last_frame,
                            ImageSampling::UNIT_SQUARE,
                            format(ColorFrameAlpha::StraightFloat),
                        )
                        .is_ok(),
                        "delivered domain at {current}"
                    );
                }
            }
        }
    }

    #[test]
    fn simultaneous_named_files_use_original_total_grant_without_a_second_frame_size_ceiling() {
        let timing = OpenFxRenderTiming {
            frame: 0.25,
            frame_rate: 16.,
            first_frame: 0.,
            last_frame: 1.,
        };
        let ranges = TransitionInputRanges {
            source_from: InputRange { first: -2., last: 2. },
            source_to: InputRange { first: -3., last: 3. },
        };
        let pixel_bytes = std::mem::size_of::<[f32; 4]>();
        // Simulate other already-admitted live backing without allocating it.
        // A per-image payload ceiling is not an aggregate bank memory policy.
        let held = MAX_FRAME_BYTES + pixel_bytes;
        let mut owner = Owner {
            requests: Vec::new(),
            grants: Vec::new(),
            limit: usize::MAX,
        };
        let layout = OpenFxInputLayout::for_context(OpenFxContext::Transition).unwrap();
        let delivered = prepare_current(
            (&ranges.into_ranges(), layout.ports().unwrap()),
            &timing,
            ImageSampling::UNIT_SQUARE,
            format(ColorFrameAlpha::StraightFloat),
            held,
            &mut owner,
            Instant::now() + Duration::from_secs(10),
            #[cfg(target_os = "macos")]
            None,
        )
        .unwrap();
        let file_bytes = delivered[0].delivery.as_ref().unwrap().manifest.bytes();
        assert_eq!(file_bytes, pixel_bytes);
        assert_eq!(
            owner.requests,
            [
                (source_input::InputClip::Named { slot: 0 }, held),
                (
                    source_input::InputClip::Named { slot: 1 },
                    held + file_bytes
                )
            ]
        );
        assert_eq!(
            owner.grants,
            [held + 2 * pixel_bytes, held + file_bytes + 2 * pixel_bytes]
        );
        let mut pairs = delivered.into_iter().map(|input| {
            let delivery = input.delivery.unwrap();
            (
                DeliveredInput {
                    clip: input.clip,
                    range: input.range,
                    alpha: input.format.alpha(),
                    sampling: input.sampling,
                    current: input.current,
                    images: Some(delivery.manifest),
                },
                delivery._file,
            )
        });
        let (from, from_file) = pairs.next().unwrap();
        let (to, to_file) = pairs.next().unwrap();
        assert!(pairs.next().is_none());
        let _files = (from_file, to_file);
        assert_eq!(
            from.alpha,
            ColorFrameAlpha::StraightFloat,
            "native lossless numeric widening only"
        );
        assert_eq!(to.alpha, ColorFrameAlpha::Opaque);
        let mut packet = [to, from];
        assert!(
            validate_set(&packet, 2, &timing, ImageSampling::UNIT_SQUARE).is_ok(),
            "clip identities are independent of wire order"
        );
        packet[1].clip = packet[0].clip;
        assert!(
            validate_set(&packet, 2, &timing, ImageSampling::UNIT_SQUARE).is_err(),
            "duplicate clip must not alias the other input"
        );
        packet[1].clip = source_input::InputClip::Named { slot: 0 };
        packet[1].alpha = ColorFrameAlpha::StraightCoverage;
        assert!(
            validate_set(&packet, 2, &timing, ImageSampling::UNIT_SQUARE).is_err(),
            "wire profile must explicitly declare native Float"
        );
        drop(packet);
        let refused_bytes = owner.grants[1];
        let mut denied = Owner {
            requests: Vec::new(),
            grants: Vec::new(),
            limit: refused_bytes - 1,
        };
        let result = prepare_current(
            (&ranges.into_ranges(), layout.ports().unwrap()),
            &timing,
            ImageSampling::UNIT_SQUARE,
            format(ColorFrameAlpha::StraightFloat),
            held,
            &mut denied,
            Instant::now() + Duration::from_secs(10),
            #[cfg(target_os = "macos")]
            None,
        );
        assert!(matches!(
            result,
            Err(OpenFxHostError::HostResourceRefused(
                mondrian_effects::EffectProcessorHostResourceRefusal::InputDelivery { .. }
            ))
        ));
        assert_eq!(
            denied.grants, owner.grants,
            "second image must include its source Vec and first file on the original ledger"
        );
    }
}
