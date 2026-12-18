//! Invocation-owned upstream image service. Graph/decoder work stays on the
//! original owner thread; foreign callbacks exchange bounded requests only.
use super::*;

#[cfg(test)]
#[path = "source_input_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "source_bank_tests.rs"]
mod bank_tests;

pub(super) fn delivery_error(reason: impl Into<String>) -> OpenFxHostError {
    OpenFxHostError::InputFailed(Box::new(
        mondrian_effects::EffectExecutionError::InputUnavailable { reason: reason.into() },
    ))
}

pub(super) fn classify_delivery_error(error: OpenFxHostError) -> OpenFxHostError {
    match error {
        OpenFxHostError::Canceled
        | OpenFxHostError::DeadlineExceeded
        | OpenFxHostError::InputFailed(_) => error,
        OpenFxHostError::Frame(error) => OpenFxHostError::InputFailed(Box::new(
            mondrian_effects::EffectExecutionError::FrameContract(error),
        )),
        other => delivery_error(other.to_string()),
    }
}

pub(crate) fn graph_error(
    error: mondrian_effects::EffectTemporalExecutionError,
) -> OpenFxHostError {
    let error = match error {
        mondrian_effects::EffectTemporalExecutionError::CustomProcessor(error) => error,
        source => {
            mondrian_effects::EffectExecutionError::TemporalInput { source: Box::new(source) }
        }
    };
    OpenFxHostError::InputFailed(Box::new(error))
}

pub(super) fn check_input_owner(
    owner: &mut dyn RenderOwner,
    deadline: Instant,
) -> Result<(), OpenFxHostError> {
    owner.observe(OpenFxRenderObservation::Checkpoint)?;
    if Instant::now() >= deadline {
        return Err(OpenFxHostError::InputFailed(Box::new(
            mondrian_effects::EffectExecutionError::CustomProcessorStopped {
                reason: mondrian_effects::EffectProcessorStopReason::DeadlineExpired,
            },
        )));
    }
    Ok(())
}

/// Complete upstream value with admitted samples. Only shared pixel access
/// escapes, so delivery can retain the graph's validation.
pub(crate) struct ResolvedInput {
    frame: EffectFloatFrame,
    pub x: i32,
    pub y: i32,
    /// Complete native image domain, independent of the packed frame's extent.
    pub rod: InputBounds,
    /// Exact OFX canonical support; the integer RoD is only its enclosure.
    pub canonical_rod: [f64; 4],
}

impl ResolvedInput {
    pub(crate) fn from_graph_tile(
        tile: mondrian_effects::EffectFrameTileF32,
        [x, y]: [i32; 2],
        rod: InputBounds,
        canonical_rod: [f64; 4],
    ) -> Result<Self, OpenFxHostError> {
        let frame = tile.try_into_float_frame().map_err(|_| {
            delivery_error("processor input pixels remain shared; an unadmitted copy is forbidden")
        })?;
        Ok(Self { frame, x, y, rod, canonical_rod })
    }

    pub(crate) fn absent(
        format: mondrian_effects::EffectValueFormat,
        sampling: mondrian_core::ImageSampling,
    ) -> Result<Self, OpenFxHostError> {
        let extent = mondrian_effects::EffectFrameExtent::new(0, 0);
        let frame = EffectFloatFrame::from_pixels(extent, format, sampling, Vec::new())
            .map_err(|error| delivery_error(error.to_string()))?;
        let rod = InputBounds::from_extent(0, 0, extent)?;
        Ok(Self { frame, x: 0, y: 0, rod, canonical_rod: [0.; 4] })
    }

    #[cfg(test)]
    pub(super) fn from_frame(
        frame: EffectFloatFrame,
        [x, y]: [i32; 2],
        rod: InputBounds,
        canonical_rod: [f64; 4],
    ) -> Result<Self, OpenFxHostError> {
        frame.view().validate().map_err(|error| classify_delivery_error(error.into()))?;
        Ok(Self { frame, x, y, rod, canonical_rod })
    }

    pub(super) fn frame(&self) -> &EffectFloatFrame {
        &self.frame
    }
}

/// One initial port observation from the original input owner. Metadata does
/// not borrow pixels; owners that already have a real frame can lend it through
/// the existing admitted delivery path instead. Neither variant executes on a
/// native callback thread or survives this invocation.
pub(crate) enum InputPreparation {
    Metadata {
        geometry: InputGeometry,
        format: mondrian_effects::EffectValueFormat,
        sampling: mondrian_core::ImageSampling,
    },
    Image(ResolvedInput),
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InputBounds {
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
}
impl InputBounds {
    pub(crate) fn from_extent(
        x: i32,
        y: i32,
        extent: mondrian_effects::EffectFrameExtent,
    ) -> Result<Self, OpenFxHostError> {
        let bad = || delivery_error("Source bounds overflow native coordinates");
        Ok(Self {
            x1: x,
            y1: y,
            x2: x
                .checked_add(i32::try_from(extent.width()).map_err(|_| bad())?)
                .ok_or_else(bad)?,
            y2: y
                .checked_add(i32::try_from(extent.height()).map_err(|_| bad())?)
                .ok_or_else(bad)?,
        })
    }
    /// A raster-defined producer has support exactly on its pixel edges.
    /// Use the native grid conversion, never a second rounded inversion.
    pub(crate) fn canonical_region(
        self,
        sampling: mondrian_core::ImageSampling,
    ) -> Result<[f64; 4], OpenFxHostError> {
        let [sx, sy] = sampling.render_scale().map(|v| v.to_f64());
        let mut canonical = [0.; 4];
        // SAFETY: fixed POD/array borrowed only by this pure bounded conversion.
        let valid = unsafe {
            mondrian_openfx_canonical_region_from_pixel_bounds(
                &self,
                sampling.sample_aspect_ratio().to_f64(),
                sx,
                sy,
                canonical.as_mut_ptr(),
            )
        } == 1;
        if valid {
            Ok(canonical)
        } else {
            Err(delivery_error("invalid raster-defined Source support"))
        }
    }
    pub(crate) fn matches_support(
        self,
        canonical: [f64; 4],
        sampling: mondrian_core::ImageSampling,
    ) -> bool {
        let [sx, sy] = sampling.render_scale().map(|v| v.to_f64());
        // SAFETY: fixed local POD/array borrowed by the shared pure source validator.
        unsafe {
            mondrian_openfx_source_support_matches_pixel_bounds(
                &self,
                canonical.as_ptr(),
                sampling.sample_aspect_ratio().to_f64(),
                sx,
                sy,
            ) == 1
        }
    }

    pub(super) fn is_empty(self) -> bool {
        self.x1 == self.x2 || self.y1 == self.y2
    }
    pub(super) fn valid(self) -> bool {
        self.x1 <= self.x2 && self.y1 <= self.y2
    }
    pub(super) fn contains(self, other: Self) -> bool {
        self.x1 <= other.x1 && self.y1 <= other.y1 && self.x2 >= other.x2 && self.y2 >= other.y2
    }
    pub(super) fn overlaps(self, other: Self) -> bool {
        self.x1 < other.x2 && self.y1 < other.y2 && other.x1 < self.x2 && other.y1 < self.y2
    }
}

/// Adapter-bound OFX time plus already-held native backing. The graph owner
/// deducts this backing from its original grant before evaluating upstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum InputClip {
    /// The legacy single Source; it can never address a named layout slot.
    Source,
    /// Slot in this exact prepared context's immutable declared-name layout.
    Named { slot: u16 },
}

impl InputClip {
    pub(crate) fn admitted_by(self, layout: &OpenFxInputLayout) -> bool {
        match self {
            Self::Source => layout.has_source(),
            Self::Named { slot } => (slot as usize) < layout.named_input_count(),
        }
    }

    pub(super) fn admits_request_time(self, timing: &OpenFxRenderTiming, time: f64) -> bool {
        // FrameRange is upstream metadata, not source availability authority.
        // Exact graph/decoder ownership, representation and budgets still admit
        // every reply. Source may obtain its current pixels lazily too; only
        // the initial additional-history manifest excludes the current image.
        time.is_finite()
            && match self {
                Self::Source => valid_native_frame_range(timing.first_frame, timing.last_frame),
                Self::Named { .. } => {
                    valid_native_nominal_frame_range(timing.first_frame, timing.last_frame)
                }
            }
    }

    pub(super) fn frame_domain(
        self,
        timing: &OpenFxRenderTiming,
        sampling: mondrian_core::ImageSampling,
        format: mondrian_effects::EffectValueFormat,
    ) -> Result<source_frames::SourceFrameDomain, OpenFxHostError> {
        if !self.admits_request_time(timing, timing.frame) {
            return Err(invalid("invalid selected input image domain"));
        }
        source_frames::SourceFrameDomain::connected(
            timing.frame,
            timing.first_frame,
            timing.last_frame,
            sampling,
            format,
        )
    }
}

#[derive(Clone, Copy)]
pub(crate) struct InputRequest {
    pub clip: InputClip,
    /// The original named port's negotiated representation, not Output staging.
    /// Bootstrap has not selected it yet. Legacy Source already owns its typed
    /// entering image and does not borrow a named port's representation.
    pub negotiated: Option<(
        mondrian_effects::EffectValueFormat,
        mondrian_core::ImageSampling,
    )>,
    pub time: f64,
    pub held_native_bytes: usize,
    pub deadline: Instant,
    pub region: Option<InputBounds>,
}

/// Absence carries no native backing. A producer may still own reserved Vec
/// capacity: charge its actual overlap on the original owner, rather than
/// rejecting an otherwise valid reusable buffer or hiding its peak storage.
pub(super) fn admit_absent_input(
    value: &ResolvedInput,
    request: InputRequest,
    timing: &OpenFxRenderTiming,
    sampling: mondrian_core::ImageSampling,
    format: mondrian_effects::EffectValueFormat,
    owner: &mut dyn RenderOwner,
) -> Result<InputGeometry, OpenFxHostError> {
    check_input_owner(owner, request.deadline)?;
    if !value.frame.extent().is_empty()
        || value.frame.format() != format
        || value.frame.sampling() != sampling
    {
        return Err(delivery_error(
            "Source absence changes the negotiated image representation",
        ));
    }
    let geometry = InputGeometry::from_resolved(request.time, value)?;
    geometry.validate_absence(request.time, timing, sampling, request.clip)?;
    let bytes = value.frame.retained_bytes();
    if bytes != 0 {
        let required = request
            .held_native_bytes
            .checked_add(bytes)
            .ok_or_else(|| delivery_error("empty Source storage overflows"))?;
        let granted = owner.acquire_memory(required)?;
        check_input_owner(owner, request.deadline)?;
        if !granted {
            return Err(source_frames::refusal(required));
        }
    }
    Ok(geometry)
}

/// Native image-plane bounds, obtained from the original upstream graph even
/// when no pixel coverage was requested. This is transport metadata, not a new
/// geometry authority or an image that can satisfy a pixel request.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InputGeometry {
    pub time: f64,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub pixel_aspect_ratio: f64,
    pub canonical_rod: [f64; 4],
}

impl InputGeometry {
    /// Raster calibration for raw native-owner test fixtures. Production source
    /// geometry is converted once by the original processor input adapter.
    #[cfg(test)]
    pub(crate) fn from_raster(
        time: f64,
        x: i32,
        y: i32,
        extent: mondrian_effects::EffectFrameExtent,
        sampling: mondrian_core::ImageSampling,
    ) -> Result<Self, OpenFxHostError> {
        let bounds = InputBounds::from_extent(x, y, extent)?;
        Ok(Self {
            time,
            x,
            y,
            width: i32::try_from(extent.width())
                .map_err(|_| delivery_error("Source width overflows"))?,
            height: i32::try_from(extent.height())
                .map_err(|_| delivery_error("Source height overflows"))?,
            pixel_aspect_ratio: sampling.sample_aspect_ratio().to_f64(),
            canonical_rod: bounds.canonical_region(sampling)?,
        })
    }
    pub(super) fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    pub(super) fn validate_absence(
        &self,
        time: f64,
        timing: &OpenFxRenderTiming,
        sampling: mondrian_core::ImageSampling,
        clip: InputClip,
    ) -> Result<(), OpenFxHostError> {
        self.validate_for_clip(time, timing, sampling, clip)?;
        if !self.is_empty() {
            return Err(invalid(
                "Source absence cannot discard a nonempty image domain",
            ));
        }
        Ok(())
    }

    pub(super) fn from_resolved(time: f64, value: &ResolvedInput) -> Result<Self, OpenFxHostError> {
        let width = i32::try_from(i64::from(value.rod.x2) - i64::from(value.rod.x1))
            .map_err(|_| delivery_error("Source RoD width overflows"))?;
        let height = i32::try_from(i64::from(value.rod.y2) - i64::from(value.rod.y1))
            .map_err(|_| delivery_error("Source RoD height overflows"))?;
        Ok(Self {
            time,
            x: value.rod.x1,
            y: value.rod.y1,
            width,
            height,
            pixel_aspect_ratio: value.frame.sampling().sample_aspect_ratio().to_f64(),
            canonical_rod: value.canonical_rod,
        })
    }

    pub(super) fn validate_for_clip(
        &self,
        time: f64,
        timing: &OpenFxRenderTiming,
        sampling: mondrian_core::ImageSampling,
        clip: InputClip,
    ) -> Result<(), OpenFxHostError> {
        if !clip.admits_request_time(timing, time) {
            return Err(invalid(
                "Source geometry changed the exact requested image domain",
            ));
        }
        self.validate_domain(time, sampling)
    }

    /// Image metadata alone grants no clip/time access. Current Source is
    /// supplied by its entering value; runtime requests use validate_for_clip.
    pub(super) fn validate_domain(
        &self,
        time: f64,
        sampling: mondrian_core::ImageSampling,
    ) -> Result<(), OpenFxHostError> {
        if !time.is_finite()
            || self.time != time
            || !(0..=MAX_FRAME_AXIS as i32).contains(&self.width)
            || !(0..=MAX_FRAME_AXIS as i32).contains(&self.height)
            || self.x.checked_add(self.width).is_none()
            || self.y.checked_add(self.height).is_none()
            || self.pixel_aspect_ratio != sampling.sample_aspect_ratio().to_f64()
        {
            return Err(invalid(
                "Source geometry changed the exact requested image domain",
            ));
        }
        if !self.bounds().matches_support(self.canonical_rod, sampling) {
            return Err(invalid(
                "Source support does not match its enclosing pixel RoD",
            ));
        }
        Ok(())
    }

    /// The initial port metadata owns the current domain, even if its pixels
    /// arrive lazily. Other exact times retain their own upstream domains.
    pub(super) fn validate_against_current(&self, current: Self) -> Result<(), OpenFxHostError> {
        if self.time == current.time && *self != current {
            return Err(invalid(
                "Source pixels changed the original current port geometry",
            ));
        }
        Ok(())
    }

    pub(super) fn native(self) -> NativeSourceGeometry {
        NativeSourceGeometry {
            time: self.time,
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
            pixel_aspect_ratio: self.pixel_aspect_ratio,
            canonical_rod: self.canonical_rod,
        }
    }

    fn from_frame(value: NativeSourceFrame) -> Self {
        Self {
            time: value.time,
            x: value.rod.x1,
            y: value.rod.y1,
            // MappedInput publishes only validated, bounded native rectangles.
            width: value.rod.x2 - value.rod.x1,
            height: value.rod.y2 - value.rod.y1,
            pixel_aspect_ratio: value.pixel_aspect_ratio,
            canonical_rod: value.canonical_rod,
        }
    }
    fn bounds(self) -> InputBounds {
        InputBounds {
            x1: self.x,
            y1: self.y,
            x2: self.x + self.width,
            y2: self.y + self.height,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum InputPurpose {
    Pixels,
    Geometry,
    Region { bounds: InputBounds },
}

/// Each of the bounded image slots can first request geometry and then pixels.
pub(super) const MAX_INPUT_SERVICES: u64 = 2 * 256;

#[derive(Debug, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(super) enum InputValue {
    Pixels(source_frames::Manifest),
    Geometry(InputGeometry),
    /// A successful pixel query of an empty domain has no backing or lease.
    Absent(InputGeometry),
    Region {
        bounds: InputBounds,
        source: source_frames::Manifest,
    },
}

impl InputValue {
    pub(super) fn purpose(&self) -> InputPurpose {
        match self {
            Self::Pixels(_) | Self::Absent(_) => InputPurpose::Pixels,
            Self::Geometry(_) => InputPurpose::Geometry,
            Self::Region { bounds, .. } => InputPurpose::Region { bounds: *bounds },
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageBackingAdmission {
    Refused,
    Transient,
    Retained,
}

/// One mutable owner for cancellation, resource grants and upstream evaluation.
/// Sharing this borrow prevents separate callbacks from aliasing the same bank.
pub(crate) trait RenderOwner {
    fn observe(
        &mut self,
        event: OpenFxRenderObservation<'_>,
    ) -> Result<mondrian_effects::EffectProcessorQuestionState, OpenFxHostError>;
    fn acquire_memory(&mut self, bytes: usize) -> Result<bool, OpenFxHostError>;
    /// The scheduler's recorded stop, when this invocation has one.
    fn stop_reason(&self) -> Option<mondrian_effects::EffectProcessorStopReason> {
        None
    }
    fn meters_suite_memory(&self) -> bool {
        false
    }
    fn acquire_suite_growth(
        &mut self,
        _growth: usize,
        _required_bytes: usize,
    ) -> Result<bool, OpenFxHostError> {
        Err(delivery_error("invocation has no suite memory grant"))
    }
    /// Admit replacement and transport together with the other invocation
    /// metadata. The old curve arena is already in the borrowed owner grant.
    fn acquire_parameter_curves(
        &mut self,
        _settled_bytes: usize,
        required_bytes: usize,
    ) -> Result<bool, OpenFxHostError> {
        self.acquire_memory(required_bytes)
    }
    fn reusable_backing_limit(&self) -> usize {
        0
    }
    fn release_device_backing(&mut self, _bytes: usize) -> Result<(), OpenFxHostError> {
        Err(delivery_error("invocation has no retained device backing"))
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    fn opencl_output(&self) -> Option<super::output_image::OpenClOutputOffer> {
        None
    }

    fn image_scratch(&self) -> Option<super::image_scratch::OpenFxImageScratch> {
        None
    }
    fn binary_reference(&self) -> Option<std::sync::Arc<crate::openfx_adapter::BinaryReference>> {
        None
    }
    fn acquire_reusable_source(
        &mut self,
        _capacity: usize,
        required_bytes: usize,
    ) -> Result<bool, OpenFxHostError> {
        self.acquire_memory(required_bytes)
    }
    /// The same complete simultaneous grant, identifying the pixel capacity
    /// that will be transferred to the caller after temporary backing is gone.
    fn acquire_image_output(
        &mut self,
        output_bytes: usize,
        required_bytes: usize,
    ) -> Result<bool, OpenFxHostError> {
        self.acquire_memory(required_bytes.max(output_bytes))
    }
    /// Admit the output alongside new raster backing and the total device
    /// backing expected to survive the action, including any reused buffers.
    fn acquire_reusable_image_output(
        &mut self,
        output_bytes: usize,
        required_bytes: usize,
        _new_raster_bytes: usize,
        _retained_device_bytes: usize,
    ) -> Result<ImageBackingAdmission, OpenFxHostError> {
        self.acquire_image_output(output_bytes, required_bytes).map(|admitted| {
            if admitted {
                ImageBackingAdmission::Transient
            } else {
                ImageBackingAdmission::Refused
            }
        })
    }

    fn callback_workers(&self) -> Option<u32> {
        None
    }
    fn resolves_input(&self) -> bool {
        false
    }
    /// This owner can transfer the stopped processor into its resource bank.
    fn allows_expired_retirement(&self) -> bool {
        false
    }
    fn resolve_input(&mut self, _request: InputRequest) -> Result<ResolvedInput, OpenFxHostError> {
        Err(unavailable(
            "no upstream image resolver is bound to this invocation",
        ))
    }
    fn prepare_input(
        &mut self,
        request: InputRequest,
    ) -> Result<InputPreparation, OpenFxHostError> {
        self.resolve_input(request).map(InputPreparation::Image)
    }
    fn resolve_geometry(
        &mut self,
        _request: InputRequest,
    ) -> Result<InputGeometry, OpenFxHostError> {
        Err(unavailable(
            "no upstream geometry resolver is bound to this invocation",
        ))
    }
}

pub(super) struct ClosureOwner<'a> {
    pub observe: &'a mut dyn FnMut(
        OpenFxRenderObservation<'_>,
    ) -> Result<
        mondrian_effects::EffectProcessorQuestionState,
        OpenFxHostError,
    >,
    pub memory: &'a mut dyn FnMut(usize) -> Result<bool, OpenFxHostError>,
}
impl RenderOwner for ClosureOwner<'_> {
    fn observe(
        &mut self,
        event: OpenFxRenderObservation<'_>,
    ) -> Result<mondrian_effects::EffectProcessorQuestionState, OpenFxHostError> {
        (self.observe)(event)
    }
    fn acquire_memory(&mut self, bytes: usize) -> Result<bool, OpenFxHostError> {
        (self.memory)(bytes)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InputIdentity {
    pub clip: InputClip,
    pub service: u64,
    pub time: f64,
    pub purpose: InputPurpose,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub layout: Option<source_frames::SourceLayout>,
}

enum CachedInput {
    Geometry {
        clip: InputClip,
        value: InputGeometry,
    },
    Pixels {
        clip: InputClip,
        layout: source_frames::SourceLayout,
        value: source_frames::MappedInput,
    },
}

impl CachedInput {
    fn clip(&self) -> InputClip {
        match self {
            Self::Geometry { clip, .. } | Self::Pixels { clip, .. } => *clip,
        }
    }
    fn geometry(&self) -> InputGeometry {
        match self {
            Self::Geometry { value, .. } => *value,
            Self::Pixels { value, .. } => InputGeometry::from_frame(value.view()),
        }
    }
    fn bytes(&self) -> usize {
        match self {
            Self::Geometry { .. } => 0,
            Self::Pixels { value, .. } => value.bytes(),
        }
    }
}

/// The cache stores owned maps and scalar metadata, never borrowed pointers.
/// All callbacks join before the enclosing native call and error teardown end.
pub(super) struct SourceArena<'a> {
    shared: &'a pump::Shared,
    bindings: Vec<SourceBinding>,
    images: std::sync::Mutex<SourceImages>,
    images_per_clip: usize,
}

struct SourceImages {
    entries: Vec<CachedInput>,
    views: super::source_views::LiveViews,
}

#[derive(Clone)]
struct SourceBinding {
    clip: InputClip,
    timing: OpenFxRenderTiming,
    sampling: mondrian_core::ImageSampling,
    format: mondrian_effects::EffectValueFormat,
    initial_count: usize,
    initial_bytes: usize,
    current: InputGeometry,
}

/// One stack-borrowed callback address into the same invocation arena. Build
/// the contexts before forming native pointers, then keep them stationary until
/// the native action and all joined callbacks return. They own no maps or DSP.
pub(super) struct SourceProvider<'a, 'owner> {
    arena: &'a SourceArena<'owner>,
    clip: InputClip,
}

impl SourceProvider<'_, '_> {
    pub fn native(&self, repack_only: bool) -> NativeSourceProvider {
        fn require_sync<T: Sync>() {}
        require_sync::<Self>();
        NativeSourceProvider {
            context: std::ptr::from_ref(self).cast(),
            fetch: Some(fetch),
            geometry: (self.arena.images_per_clip != 1).then_some(geometry),
            fetch_region: (self.arena.images_per_clip != 1).then_some(fetch_region),
            repack_only: c_int::from(repack_only),
        }
    }
}

pub(super) fn images_per_clip(backend: OpenFxRenderBackend) -> usize {
    // A device Filter can borrow only its full current Source in the one
    // negotiated layout. Repeated image handles share that storage.
    if backend == OpenFxRenderBackend::Cpu {
        256
    } else {
        1
    }
}

pub(crate) fn storage_bytes_for_inputs(count: usize, images_per_clip: usize) -> usize {
    count
        * (images_per_clip
            * (std::mem::size_of::<CachedInput>()
                + source_frames::VIEW_BYTES
                + std::mem::size_of::<source_frames::DeliveryBacking>()
                + 4096)
            + 2 * source_frames::storage_bytes()
            + std::mem::size_of::<SourceBinding>()
            + std::mem::size_of::<SourceProvider<'static, 'static>>()
            // Variable named layouts keep these containers simultaneously live
            // around the same borrowed call. Initial/serialized parent records
            // may overlap during conversion; account both conservatively.
            + std::mem::size_of::<super::named_inputs::InitialDelivery>()
            + std::mem::size_of::<super::named_inputs::InputRange>()
            + std::mem::size_of::<super::named_inputs::DeliveredInput>()
            + std::mem::size_of::<source_frames::MappedSources>()
            + std::mem::size_of::<NativeSourceProvider>()
            + std::mem::size_of::<NativeNamedInput>())
        + std::mem::size_of::<SourceArena<'static>>()
}

impl<'a> SourceArena<'a> {
    pub fn new(
        shared: &'a pump::Shared,
        prepare: &'a Prepare,
        timing: &OpenFxRenderTiming,
        sampling: mondrian_core::ImageSampling,
        current: InputGeometry,
        initial: Option<&source_frames::Manifest>,
        views: super::source_views::LiveViews,
    ) -> Result<Self, OpenFxHostError> {
        if !prepare.context.has_source() {
            return Err(invalid(
                "only a connected Source can resolve upstream images",
            ));
        }
        current.validate_for_clip(timing.frame, timing, sampling, InputClip::Source)?;
        Self::with_bindings(
            shared,
            images_per_clip(prepare.backend),
            views,
            std::iter::once(Ok(SourceBinding {
                clip: InputClip::Source,
                timing: timing.clone(),
                sampling,
                format: mondrian_effects::EffectValueFormat::new(
                    mondrian_effects::EffectWorkingPrecision::Float32,
                    mondrian_effects::EffectColorDomain::SceneLinearRgb,
                    prepare.input_alpha,
                ),
                initial_count: initial.map_or(0, source_frames::Manifest::count),
                initial_bytes: initial.map_or(0, source_frames::Manifest::bytes),
                current,
            })),
        )
    }

    pub fn new_named(
        shared: &'a pump::Shared,
        inputs: &[super::named_inputs::DeliveredInput],
        layout: &OpenFxInputLayout,
        timing: &OpenFxRenderTiming,
        output_sampling: mondrian_core::ImageSampling,
    ) -> Result<Self, OpenFxHostError> {
        super::named_inputs::validate_set(
            inputs,
            layout.named_input_count(),
            timing,
            output_sampling,
        )?;
        let binding = |input: &super::named_inputs::DeliveredInput| -> Result<_, OpenFxHostError> {
            Ok(SourceBinding {
                clip: input.clip,
                timing: OpenFxRenderTiming {
                    first_frame: input.range.first,
                    last_frame: input.range.last,
                    ..timing.clone()
                },
                sampling: input.sampling,
                format: input.format(),
                initial_count: input
                    .images
                    .as_ref()
                    .map_or(0, |images| images.additional_count(timing.frame)),
                initial_bytes: input.images.as_ref().map_or(0, source_frames::Manifest::bytes),
                current: input.current,
            })
        };
        Self::with_bindings(
            shared,
            images_per_clip(OpenFxRenderBackend::Cpu),
            super::source_views::LiveViews::default(),
            inputs.iter().map(binding),
        )
    }

    fn with_bindings(
        shared: &'a pump::Shared,
        images_per_clip: usize,
        views: super::source_views::LiveViews,
        source: impl ExactSizeIterator<Item = Result<SourceBinding, OpenFxHostError>>,
    ) -> Result<Self, OpenFxHostError> {
        let mut bindings = Vec::new();
        bindings
            .try_reserve_exact(source.len())
            .map_err(|e| unavailable(e.to_string()))?;
        if bindings.capacity() > source.len() {
            return Err(unavailable("input binding capacity exceeds policy"));
        }
        for binding in source {
            bindings.push(binding?);
        }
        let capacity = images_per_clip * bindings.len();
        let mut images = Vec::new();
        images.try_reserve_exact(capacity).map_err(|e| unavailable(e.to_string()))?;
        if images.capacity() > capacity {
            return Err(unavailable("source map capacity exceeds policy"));
        }
        Ok(Self {
            shared,
            bindings,
            images: std::sync::Mutex::new(SourceImages { entries: images, views }),
            images_per_clip,
        })
    }

    pub fn provider(&self, clip: InputClip) -> SourceProvider<'_, 'a> {
        SourceProvider { arena: self, clip }
    }

    fn resolve(
        &self,
        clip: InputClip,
        time: f64,
        purpose: InputPurpose,
        layout: Option<source_frames::SourceLayout>,
    ) -> Result<(usize, usize), OpenFxHostError> {
        if self.shared.is_canceled() {
            return Err(OpenFxHostError::Canceled);
        }
        let binding = self
            .bindings
            .iter()
            .find(|binding| binding.clip == clip)
            .ok_or_else(|| invalid("source clip is outside the prepared input layout"))?;
        let mut cache =
            self.images.lock().map_err(|_| unavailable("source cache gate poisoned"))?;
        let SourceImages { entries: images, views } = &mut *cache;
        // Geometry is shared across mappings. A pixel ordinal identifies the
        // selected native layout as well as the time, for full and regional views.
        let mut first_pixels = None;
        let existing = images
            .iter()
            .position(|image| image.clip() == clip && image.geometry().time == time);
        if let Some(first) = existing {
            let geometry = images[first].geometry();
            if purpose == InputPurpose::Geometry || geometry.is_empty() {
                return Ok((first, first));
            }
            let wanted = match purpose {
                InputPurpose::Region { bounds } => bounds,
                _ => geometry.bounds(),
            };
            if !wanted.valid() || wanted.is_empty() || !geometry.bounds().contains(wanted) {
                return Err(invalid("Source region escapes the published image domain"));
            }
            for (index, image) in images.iter().enumerate() {
                if let CachedInput::Pixels { clip: selected, layout: packed, value } = image
                    && *selected == clip
                    && value.time == time
                    && Some(*packed) == layout
                {
                    let first = *first_pixels.get_or_insert(index);
                    if value.bounds().contains(wanted) {
                        return Ok((index, first));
                    }
                }
            }
        }
        let upgrade = existing.is_some_and(|i| matches!(images[i], CachedInput::Geometry { .. }));
        if !upgrade
            && images.iter().filter(|v| v.clip() == clip).count()
                >= self.images_per_clip.saturating_sub(binding.initial_count)
        {
            return Err(invalid("resolved source exceeds the admitted image set"));
        }
        let value = self.shared.request_input(clip, time, purpose, layout)?;
        if value.purpose() != purpose {
            return Err(invalid("Source reply changed requested purpose"));
        }
        let image = match value {
            InputValue::Geometry(value) => {
                value.validate_for_clip(time, &binding.timing, binding.sampling, clip)?;
                CachedInput::Geometry { clip, value }
            }
            InputValue::Pixels(manifest) | InputValue::Region { source: manifest, .. } => {
                if manifest.count() != 1
                    || images
                        .iter()
                        .try_fold(
                            self.bindings
                                .iter()
                                .try_fold(0usize, |n, input| n.checked_add(input.initial_bytes))
                                .ok_or_else(|| invalid("initial input backing overflows"))?,
                            |n, image| n.checked_add(image.bytes()),
                        )
                        .and_then(|n| n.checked_add(manifest.bytes()))
                        .is_none()
                {
                    return Err(invalid("resolved source exceeds the admitted image set"));
                }
                let layout =
                    layout.ok_or_else(|| invalid("Source pixels have no selected layout"))?;
                let mapped = source_frames::MappedSources::open_with_views(
                    Some(&manifest),
                    #[cfg(target_os = "macos")]
                    self.shared.source_transfer.as_ref(),
                    clip.frame_domain(&binding.timing, binding.sampling, binding.format)?
                        .with_layout(layout),
                    Some(views),
                    &mut || {
                        if self.shared.is_canceled() {
                            Err(OpenFxHostError::Canceled)
                        } else {
                            Ok(())
                        }
                    },
                )?
                .into_single()?;
                let geometry = InputGeometry::from_frame(mapped.view());
                geometry.validate_for_clip(time, &binding.timing, binding.sampling, clip)?;
                let wanted = match purpose {
                    InputPurpose::Region { bounds } => bounds,
                    _ => geometry.bounds(),
                };
                if !wanted.valid()
                    || wanted.is_empty()
                    || !geometry.bounds().contains(wanted)
                    || !mapped.bounds().contains(wanted)
                {
                    return Err(invalid(
                        "Source reply does not cover the exact requested region",
                    ));
                }
                CachedInput::Pixels { clip, layout, value: mapped }
            }
            InputValue::Absent(value) => {
                value.validate_absence(time, &binding.timing, binding.sampling, clip)?;
                CachedInput::Geometry { clip, value }
            }
        };
        image.geometry().validate_against_current(binding.current)?;
        if let Some(first) = existing {
            if images[first].geometry() != image.geometry() {
                return Err(invalid(
                    "Source pixels changed the already published geometry",
                ));
            }
            if upgrade {
                images[first] = image;
                return Ok((first, first));
            }
        }
        images.push(image);
        let index = images.len() - 1;
        Ok((index, first_pixels.unwrap_or(index)))
    }

    fn fetch(
        &self,
        clip: InputClip,
        time: f64,
        purpose: InputPurpose,
        layout: source_frames::SourceLayout,
    ) -> Result<Option<(NativeSourceFrame, usize)>, OpenFxHostError> {
        let (index, first) = self.resolve(clip, time, purpose, Some(layout))?;
        let images = self.images.lock().map_err(|_| unavailable("source cache gate poisoned"))?;
        let images = &images.entries;
        match &images[index] {
            CachedInput::Pixels { value: image, .. } => {
                let binding = self
                    .bindings
                    .iter()
                    .find(|v| v.clip == clip)
                    .ok_or_else(|| invalid("source publication lost its clip binding"))?;
                let ordinal = binding.initial_count
                    + images[..first].iter().filter(|v| v.clip() == clip).count()
                    + 1;
                Ok(Some((image.view(), ordinal)))
            }
            CachedInput::Geometry { value, .. } if value.is_empty() => Ok(None),
            CachedInput::Geometry { .. } => Err(invalid("Source pixel slot has no mapped image")),
        }
    }
    fn geometry(
        &self,
        clip: InputClip,
        time: f64,
    ) -> Result<NativeSourceGeometry, OpenFxHostError> {
        let (index, _) = self.resolve(clip, time, InputPurpose::Geometry, None)?;
        let images = self.images.lock().map_err(|_| unavailable("source cache gate poisoned"))?;
        Ok(images.entries[index].geometry().native())
    }
}

unsafe extern "C" fn geometry(
    context: *const c_void,
    time: f64,
    result: *mut NativeSourceGeometry,
) -> c_int {
    if context.is_null() || result.is_null() || !time.is_finite() {
        return 1;
    }
    // SAFETY: the same invocation borrow and Sync cache as `fetch`; only a POD
    // value is returned, with no pixel address or graph callback on this thread.
    let provider = unsafe { &*context.cast::<SourceProvider<'_, '_>>() };
    let arena = provider.arena;
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        arena.geometry(provider.clip, time)
    })) {
        Ok(Ok(value)) => {
            // SAFETY: C++ lends one aligned writable POD slot for this call.
            unsafe { result.write(value) };
            0
        }
        Ok(Err(error)) => {
            if !arena.shared.is_canceled() {
                arena.shared.fail(&error);
            }
            1
        }
        Err(payload) => {
            if payload.is::<String>() || payload.is::<&'static str>() {
                drop(payload);
            } else {
                std::mem::forget(payload);
            }
            arena.shared.fail(&unavailable("host source geometry callback panicked"));
            1
        }
    }
}

unsafe extern "C" fn fetch(
    context: *const c_void,
    time: f64,
    components: c_int,
    depth: c_int,
    frame: *mut NativeSourceFrame,
    index: *mut usize,
) -> c_int {
    // SAFETY: forwarded from the same synchronous C ABI borrow.
    unsafe {
        fetch_selected(
            context,
            time,
            components,
            depth,
            frame,
            index,
            InputPurpose::Pixels,
        )
    }
}

unsafe extern "C" fn fetch_region(
    context: *const c_void,
    time: f64,
    components: c_int,
    depth: c_int,
    region: *const InputBounds,
    frame: *mut NativeSourceFrame,
    index: *mut usize,
) -> c_int {
    if region.is_null() {
        return 1;
    }
    // SAFETY: C++ lends one aligned immutable region for this call only.
    let bounds = unsafe { *region };
    if !bounds.valid() || bounds.is_empty() {
        return 1;
    }
    // SAFETY: same output/context borrow as full-image fetch.
    unsafe {
        fetch_selected(
            context,
            time,
            components,
            depth,
            frame,
            index,
            InputPurpose::Region { bounds },
        )
    }
}

unsafe fn fetch_selected(
    context: *const c_void,
    time: f64,
    components: c_int,
    depth: c_int,
    frame: *mut NativeSourceFrame,
    index: *mut usize,
    purpose: InputPurpose,
) -> c_int {
    if context.is_null() || frame.is_null() || index.is_null() || !time.is_finite() {
        return 1;
    }
    // SAFETY: the host lends this immutable, Sync arena until the native action,
    // all legal callbacks and native error destruction return. Returned pixels
    // remain owned by its maps; no graph/user closure runs on this thread.
    let provider = unsafe { &*context.cast::<SourceProvider<'_, '_>>() };
    let arena = provider.arena;
    let Some(components) = crate::openfx_host::OpenFxClipComponent::from_native(components) else {
        return 1;
    };
    let Some(depth) = NativePixelDepth::from_native(depth) else {
        return 1;
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        arena.fetch(
            provider.clip,
            time,
            purpose,
            source_frames::SourceLayout { components, depth },
        )
    })) {
        Ok(Ok(Some((view, ordinal)))) => {
            // SAFETY: C++ lends aligned writable POD slots for this callback.
            unsafe {
                frame.write(view);
                index.write(ordinal);
            }
            0
        }
        // Normal OFX missing-image status, with no fault/cancellation or image
        // owner. Current/Output leases and subsequent Source requests stay live.
        Ok(Ok(None)) => 1,
        Ok(Err(error)) => {
            if !arena.shared.is_canceled() {
                arena.shared.fail(&error);
            }
            1
        }
        Err(payload) => {
            if payload.is::<String>() || payload.is::<&'static str>() {
                drop(payload);
            } else {
                std::mem::forget(payload);
            }
            arena.shared.fail(&unavailable("host source callback panicked"));
            1
        }
    }
}
