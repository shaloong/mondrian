//! Allocated Float image metadata queried through the original processor bank.

use crate::{EffectFloatFrameError, EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision};
use mondrian_core::ImageSampling;

/// A complete packed Float RGBA allocation, without pixels or execution authority.
///
/// This describes the producer's selected allocation. Continuous support is a
/// separate optional producer fact; neither fact denotes the project canvas. A later render must validate its actual output. Empty
/// output carries its real format/sampling and has no raster or invented origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectFloatImageLayout {
    raster: Option<(EffectFrameExtent, [i32; 2])>,
    format: EffectValueFormat,
    sampling: ImageSampling,
    support: Option<crate::EffectImageSupport>,
}

impl EffectFloatImageLayout {
    /// Validate metadata without allocating, scanning or normalizing pixels.
    pub fn new(
        raster: Option<(EffectFrameExtent, [i32; 2])>,
        format: EffectValueFormat,
        sampling: ImageSampling,
    ) -> Result<Self, EffectFloatFrameError> {
        if format.precision() != EffectWorkingPrecision::Float32 {
            return Err(EffectFloatFrameError::WrongPrecision { precision: format.precision() });
        }
        if let Some((extent, _)) = raster {
            let bytes = (extent.width() as usize)
                .checked_mul(extent.height() as usize)
                .and_then(|count| count.checked_mul(std::mem::size_of::<[f32; 4]>()));
            if extent.width() == 0
                || extent.height() == 0
                || bytes.is_none_or(|bytes| bytes > isize::MAX as usize)
            {
                return Err(EffectFloatFrameError::ExtentOverflow);
            }
        }
        Ok(Self { raster, format, sampling, support: None })
    }

    /// Attach producer-validated support without replacing allocation metadata.
    pub fn with_support(
        mut self,
        support: crate::EffectImageSupport,
    ) -> Result<Self, crate::EffectImageSupportError> {
        match (self.raster, support.raster_bounds()?) {
            (None, None) => {}
            (Some((extent, origin)), Some([x1, y1, x2, y2])) => {
                if x1 < i64::from(origin[0])
                    || y1 < i64::from(origin[1])
                    || x2 > i64::from(origin[0]) + i64::from(extent.width())
                    || y2 > i64::from(origin[1]) + i64::from(extent.height())
                {
                    return Err(crate::EffectImageSupportError::OutsideAllocation);
                }
            }
            _ => return Err(crate::EffectImageSupportError::EmptyMismatch),
        }
        self.support = Some(support);
        Ok(self)
    }
    /// None means allocation-only metadata, never proof of empty support.
    pub const fn support(self) -> Option<crate::EffectImageSupport> {
        self.support
    }

    /// Nonempty extent and top-left origin on the producer's original raster plane.
    pub const fn raster(self) -> Option<(EffectFrameExtent, [i32; 2])> {
        self.raster
    }
    /// Actual negotiated sample representation, including alpha association.
    pub const fn format(self) -> EffectValueFormat {
        self.format
    }
    /// Actual sample aspect and per-axis render scale.
    pub const fn sampling(self) -> ImageSampling {
        self.sampling
    }
    /// Packed pixel storage only; this is not a processing-memory grant.
    pub fn pixel_bytes(self) -> usize {
        self.raster.map_or(0, |(extent, _)| {
            extent.width() as usize * extent.height() as usize * std::mem::size_of::<[f32; 4]>()
        })
    }
}

/// One complete owned producer image on its original signed raster plane.
/// Empty output retains its actual representation without a fabricated frame.
/// This value owns pixels, not a native instance, cache entry or execution lease.
#[derive(Debug)]
pub struct EffectFloatImage(FloatImagePayload);

#[derive(Debug)]
enum FloatImagePayload {
    Image {
        frame: crate::EffectFloatFrame,
        origin: [i32; 2],
        support: Option<crate::EffectImageSupport>,
    },
    Empty {
        format: EffectValueFormat,
        sampling: ImageSampling,
        support: Option<crate::EffectImageSupport>,
    },
}

impl EffectFloatImage {
    /// Move the actual allocation without copying. Metadata is checked here;
    /// the consuming bank validates samples with the original scheduler.
    pub fn from_frame(
        frame: crate::EffectFloatFrame,
        origin: [i32; 2],
    ) -> Result<Self, EffectFloatFrameError> {
        EffectFloatImageLayout::new(
            Some((frame.extent(), origin)),
            frame.format(),
            frame.sampling(),
        )?;
        Ok(Self(FloatImagePayload::Image {
            frame,
            origin,
            support: None,
        }))
    }
    /// Represent empty support without allocating pixels or inventing an origin.
    pub fn empty(
        format: EffectValueFormat,
        sampling: ImageSampling,
    ) -> Result<Self, EffectFloatFrameError> {
        EffectFloatImageLayout::new(None, format, sampling)?;
        Ok(Self(FloatImagePayload::Empty {
            format,
            sampling,
            support: None,
        }))
    }
    /// Retain exact producer support alongside the sole owned pixel payload.
    pub fn with_support(
        mut self,
        support: crate::EffectImageSupport,
    ) -> Result<Self, crate::EffectImageSupportError> {
        self.layout().with_support(support)?;
        match &mut self.0 {
            FloatImagePayload::Image { support: stored, .. }
            | FloatImagePayload::Empty { support: stored, .. } => *stored = Some(support),
        }
        Ok(self)
    }
    /// Metadata derived from the sole owned payload, never a second state source.
    pub fn layout(&self) -> EffectFloatImageLayout {
        match &self.0 {
            FloatImagePayload::Image { frame, origin, support } => EffectFloatImageLayout {
                raster: Some((frame.extent(), *origin)),
                format: frame.format(),
                sampling: frame.sampling(),
                support: *support,
            },
            FloatImagePayload::Empty { format, sampling, support } => EffectFloatImageLayout {
                raster: None,
                format: *format,
                sampling: *sampling,
                support: *support,
            },
        }
    }
    /// Borrow immutable pixels and their top-left origin, when nonempty.
    pub fn image(&self) -> Option<(&crate::EffectFloatFrame, [i32; 2])> {
        match &self.0 {
            FloatImagePayload::Image { frame, origin, .. } => Some((frame, *origin)),
            FloatImagePayload::Empty { .. } => None,
        }
    }
    /// Transfer the actual allocation; read layout first if empty metadata is needed.
    pub fn into_image(self) -> Option<(crate::EffectFloatFrame, [i32; 2])> {
        match self.0 {
            FloatImagePayload::Image { frame, origin, .. } => Some((frame, origin)),
            FloatImagePayload::Empty { .. } => None,
        }
    }
    /// Actual logical Vec capacity, not just the addressed pixel byte count.
    pub fn retained_bytes(&self) -> usize {
        self.image().map_or(0, |(frame, _)| frame.retained_bytes())
    }
}

/// An image action may return complete pixels or owned coverage for a request.
#[derive(Debug)]
pub enum EffectFloatImageOutput {
    Complete(EffectFloatImage),
    Region(EffectFloatImageRegion),
}

/// Full producer geometry with only the requested samples. Regional values
/// cannot become a complete graph image or populate complete output history.
#[derive(Debug)]
pub struct EffectFloatImageRegion {
    layout: EffectFloatImageLayout,
    roi: crate::EffectPixelRoi,
    frame: Option<crate::EffectFloatFrame>,
}

impl EffectFloatImageRegion {
    /// Validate coverage against the original raster origin and complete layout.
    pub fn new(
        layout: EffectFloatImageLayout,
        request: crate::EffectProcessorInputRegion,
        image: Option<(crate::EffectFloatFrame, [i32; 2])>,
    ) -> Result<Self, crate::EffectTemporalExecutionError> {
        use crate::EffectExecutionError;
        let (extent, origin) = layout.raster().unwrap_or((EffectFrameExtent::new(0, 0), [0, 0]));
        let roi = request.pixel_roi(extent, origin)?;
        if layout.support().is_none()
            || (roi.is_empty() != image.is_none())
            || image.as_ref().is_some_and(|(frame, actual_origin)| {
                frame.extent() != EffectFrameExtent::new(roi.width(), roi.height())
                    || frame.format() != layout.format()
                    || frame.sampling() != layout.sampling()
                    || actual_origin.map(i64::from)
                        != [
                            i64::from(origin[0]) + i64::from(roi.x()),
                            i64::from(origin[1]) + i64::from(roi.y()),
                        ]
            })
        {
            return Err(EffectExecutionError::InputUnavailable {
                reason: "regional pixels do not match their complete layout and request".into(),
            }
            .into());
        }
        Ok(Self { layout, roi, frame: image.map(|(frame, _)| frame) })
    }

    pub(crate) fn matches(&self, request: crate::EffectProcessorInputRegion) -> bool {
        let (extent, origin) =
            self.layout.raster().unwrap_or((EffectFrameExtent::new(0, 0), [0, 0]));
        request.pixel_roi(extent, origin).is_ok_and(|roi| roi == self.roi)
    }

    pub fn layout(&self) -> EffectFloatImageLayout {
        self.layout
    }

    /// Acquired pixels and their origin on the complete producer grid.
    pub fn image(&self) -> Option<(&crate::EffectFloatFrame, [i64; 2])> {
        let frame = self.frame.as_ref()?;
        let (_, origin) = self.layout.raster()?;
        Some((
            frame,
            [
                i64::from(origin[0]) + i64::from(self.roi.x()),
                i64::from(origin[1]) + i64::from(self.roi.y()),
            ],
        ))
    }

    pub(crate) fn frame(&self) -> Option<&crate::EffectFloatFrame> {
        self.frame.as_ref()
    }

    pub fn prepare_input(
        self,
        request: crate::EffectProcessorInputRequest,
        seed: i64,
        admit: &mut dyn FnMut(usize) -> Result<(), crate::EffectTemporalExecutionError>,
    ) -> Result<crate::PreparedEffectProcessorInput, crate::EffectTemporalExecutionError> {
        if !self.matches(request.region) {
            return Err(crate::EffectExecutionError::InputUnavailable {
                reason: "regional output does not match the consumer's coverage".into(),
            }
            .into());
        }
        match self.frame {
            Some(frame) => crate::PreparedEffectProcessorInput::from_producer_region(
                self.layout,
                frame,
                request,
                seed,
                admit,
            ),
            None => crate::PreparedEffectProcessorInput::from_producer_layout(
                self.layout,
                request,
                seed,
                admit,
            ),
        }
    }
}

impl EffectFloatImageOutput {
    pub(crate) fn layout(&self) -> EffectFloatImageLayout {
        match self {
            Self::Complete(image) => image.layout(),
            Self::Region(image) => image.layout(),
        }
    }

    pub(crate) fn frame(&self) -> Option<&crate::EffectFloatFrame> {
        match self {
            Self::Complete(image) => image.image().map(|(image, _)| image),
            Self::Region(image) => image.frame(),
        }
    }

    pub fn retained_bytes(&self) -> usize {
        self.frame().map_or(0, crate::EffectFloatFrame::retained_bytes)
    }

    pub(crate) fn into_complete(self) -> EffectFloatImage {
        match self {
            Self::Complete(image) => image,
            Self::Region(_) => unreachable!("complete output action cannot return a region"),
        }
    }
}

/// An immutable complete image on its producer's raster plane.
#[derive(Debug, Clone, Copy)]
pub struct EffectFloatImageView<'a> {
    layout: EffectFloatImageLayout,
    frame: Option<crate::EffectFloatFrameView<'a>>,
    retained_bytes: usize,
}

impl<'a> EffectFloatImageView<'a> {
    pub(crate) fn borrowed(
        layout: EffectFloatImageLayout,
        frame: Option<crate::EffectFloatFrameView<'a>>,
    ) -> Result<Self, crate::EffectFloatFrameError> {
        match frame {
            Some(view) => {
                let expected = layout.raster().map(|(extent, _)| extent);
                if expected != Some(view.extent()) {
                    return Err(crate::EffectFloatFrameError::RasterLayoutMismatch {
                        expected,
                        actual: view.extent(),
                    });
                }
                if view.format() != layout.format() {
                    return Err(crate::EffectFloatFrameError::FormatMismatch {
                        expected: layout.format(),
                        actual: view.format(),
                    });
                }
                if view.sampling() != layout.sampling() {
                    return Err(crate::EffectFloatFrameError::SamplingMismatch {
                        expected: layout.sampling(),
                        actual: view.sampling(),
                    });
                }
            }
            None if layout.raster().is_some() => {
                return Err(crate::EffectFloatFrameError::RasterLayoutMismatch {
                    expected: layout.raster().map(|(extent, _)| extent),
                    actual: crate::EffectFrameExtent::new(0, 0),
                });
            }
            None => {}
        }
        Ok(Self {
            layout,
            frame,
            retained_bytes: frame.map_or(0, |view| std::mem::size_of_val(view.pixels())),
        })
    }

    /// Producer geometry and representation, including exact support when known.
    pub fn layout(self) -> EffectFloatImageLayout {
        self.layout
    }

    /// Read the original raster without allocating or converting pixels.
    pub fn frame(self) -> Option<crate::EffectFloatFrameView<'a>> {
        self.frame
    }
}

impl EffectFloatImage {
    /// Borrow the complete image without transferring its owned storage.
    pub fn view(&self) -> EffectFloatImageView<'_> {
        EffectFloatImageView {
            layout: self.layout(),
            frame: self.image().map(|(frame, _)| frame.view()),
            retained_bytes: self.retained_bytes(),
        }
    }
}

/// Borrowed entering value for one processor image action, without execution
/// authority or additional pixel ownership. `None` at the action means no input;
/// `Some(Complete(empty))` means a connected input with no raster.
#[derive(Debug, Clone, Copy)]
pub enum EffectFloatImageInput<'a> {
    /// Existing eager input, whose extent must match the invocation's viewport.
    Viewport(&'a crate::EffectFloatFrame),
    /// The producer's complete value on its own signed raster plane. Its
    /// allocation may differ from the viewport; unknown support stays unknown.
    Complete(EffectFloatImageView<'a>),
    /// Producer metadata for a layout query, with no pixel backing. A nonempty
    /// raster remains connected and nonempty. Image actions reject this variant;
    /// query callbacks needing pixels must use the original input service.
    Layout(EffectFloatImageLayout),
}

impl<'a> EffectFloatImageInput<'a> {
    /// Return producer metadata. Pixel-bearing variants derive it from their
    /// sole borrowed value rather than storing a parallel layout.
    pub fn layout(self) -> EffectFloatImageLayout {
        match self {
            Self::Viewport(frame) => EffectFloatImageLayout {
                raster: Some((frame.extent(), [0, 0])),
                format: frame.format(),
                sampling: frame.sampling(),
                support: None,
            },
            Self::Complete(image) => image.layout(),
            Self::Layout(layout) => layout,
        }
    }

    /// Borrow actual pixels when present. Absence also covers metadata-only
    /// queries; only `layout().raster()` determines whether the image is empty.
    pub fn frame(self) -> Option<crate::EffectFloatFrameView<'a>> {
        match self {
            Self::Viewport(frame) => Some(frame.view()),
            Self::Complete(image) => image.frame(),
            Self::Layout(_) => None,
        }
    }

    /// Live backing charged to the caller of the image action.
    pub fn retained_bytes(self) -> usize {
        match self {
            Self::Viewport(frame) => frame.retained_bytes(),
            Self::Complete(image) => image.retained_bytes,
            Self::Layout(_) => 0,
        }
    }

    pub(crate) fn matches_request(
        self,
        extent: EffectFrameExtent,
        format: EffectValueFormat,
        sampling: ImageSampling,
    ) -> bool {
        let layout = self.layout();
        !matches!(self, Self::Viewport(frame) if frame.extent() != extent)
            && layout.format() == format
            && layout.sampling() == sampling
    }
}

impl crate::processor_residency::FloatProcessorExecution<'_> {
    fn ordered_image(
        &mut self,
        frame: crate::sequential_render::SequentialFrame<'_>,
        key: &crate::sequential_render::OrderedImageKey,
        produce: bool,
        available: usize,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<
        (crate::processor_residency::FloatProcessorImageResult, usize),
        crate::EffectExecutionError,
    > {
        use crate::EffectSequentialRenderError;

        let plan = self
            .bank
            .sequential
            .as_ref()
            .ok_or(EffectSequentialRenderError::Action { occurrence_id: frame.occurrence_id })
            .map_err(ordered_error)?;
        let index = plan.image_index(frame, key).map_err(ordered_error)?;
        self.read_ordered_image(
            index,
            produce.then_some(crate::EffectProcessorInputRegion::FullFrame),
            available,
            control,
        )
    }

    pub(crate) fn read_ordered_image(
        &mut self,
        mut index: usize,
        coverage: Option<crate::EffectProcessorInputRegion>,
        available: usize,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<
        (crate::processor_residency::FloatProcessorImageResult, usize),
        crate::EffectExecutionError,
    > {
        use crate::processor_residency::FloatProcessorImageResult as ImageResult;
        let plan = self.bank.sequential.as_ref().expect("ordered read has a plan");
        let image = &plan.images[index].image;
        let layout = image.layout();
        let Some(coverage) = coverage else {
            let peak = self
                .bank
                .admit_working_with_history(available, 0, Some(&mut index))
                .map_err(history_budget)?;
            return Ok((ImageResult::Layout(layout), peak));
        };
        let region = if matches!(
            coverage,
            crate::EffectProcessorInputRegion::PixelBounds { .. }
        ) && layout.support().is_some()
        {
            let (extent, origin) =
                layout.raster().unwrap_or((EffectFrameExtent::new(0, 0), [0, 0]));
            let roi = coverage.pixel_roi(extent, origin).map_err(|error| {
                crate::EffectExecutionError::InputUnavailable { reason: error.to_string() }
            })?;
            (roi.is_empty() || roi != extent.full_frame_roi()).then_some(roi)
        } else {
            None
        };
        let required_bytes = match region {
            Some(roi) => (roi.width() as usize)
                .checked_mul(roi.height() as usize)
                .and_then(|count| count.checked_mul(std::mem::size_of::<[f32; 4]>()))
                .ok_or(EffectFloatFrameError::ExtentOverflow)?,
            None => image.retained_bytes(),
        };
        // A bounded copy is admitted while its exact historical source is pinned.
        // Earlier, unrelated images may be evicted and can change this index.
        self.bank
            .admit_working_with_history(available, required_bytes, Some(&mut index))
            .map_err(history_budget)?;
        let image =
            &self.bank.sequential.as_ref().expect("ordered read has a plan").images[index].image;
        let output = if let Some(roi) = region {
            let frame = if roi.is_empty() {
                None
            } else {
                let (frame, _) = image.image().expect("nonempty region has backing");
                Some(copy_ordered_region(frame, roi, required_bytes, control)?)
            };
            EffectFloatImageOutput::Region(EffectFloatImageRegion { layout, roi, frame })
        } else {
            EffectFloatImageOutput::Complete(copy_ordered_image(image, control)?)
        };
        let peak = self
            .bank
            .admit_working_with_history(available, output.retained_bytes(), Some(&mut index))
            .map_err(history_budget)?;
        Ok((ImageResult::Output(output), peak))
    }

    fn record_ordered_image(
        &mut self,
        frame: crate::sequential_render::SequentialFrame<'_>,
        key: crate::sequential_render::OrderedImageKey,
        image: &EffectFloatImage,
        available: usize,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<usize, crate::EffectExecutionError> {
        use crate::sequential_render::OrderedImage;
        let plan = self.bank.sequential.as_ref().expect("ordered output has a plan");
        if !plan.retains_output(frame, &key.scope) {
            return Ok(0);
        }
        // The live graph still owns today's value. Account for both allocations
        // while making the owned value that may be read by a later Source call.
        let metadata = plan
            .images
            .capacity()
            .max(4)
            .saturating_mul(std::mem::size_of::<OrderedImage>());
        let metadata = if plan.images.len() == plan.images.capacity() {
            metadata
        } else {
            0
        };
        self.bank
            .admit_working(
                available,
                image.retained_bytes().saturating_mul(2).saturating_add(metadata),
            )
            .map_err(history_budget)?;
        let retained = copy_ordered_image(image, control)?;
        let plan = self.bank.sequential.as_mut().expect("ordered output has a plan");
        plan.reserve_image_slot()?;
        let mut recent = plan.images.len();
        plan.push_image(OrderedImage { key, image: retained });
        self.bank
            .admit_working_with_history(available, image.retained_bytes(), Some(&mut recent))
            .map_err(history_budget)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn invoke_image(
        &mut self,
        compiled: &crate::CompiledEffectGraph,
        node_id: crate::EffectGraphNodeId,
        input: Option<EffectFloatImageInput<'_>>,
        extent: EffectFrameExtent,
        format: EffectValueFormat,
        sampling: ImageSampling,
        frame_seed: i64,
        coverage: Option<crate::EffectProcessorInputRegion>,
        frontier: Option<crate::EffectGpuFrontierRequest>,
        caller_owned_bytes: usize,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<
        (crate::processor_residency::FloatProcessorImageResult, usize),
        crate::EffectExecutionError,
    > {
        use crate::{
            processor_residency::FloatProcessorRenderMode, EffectExecutionError as Error,
            EffectFloatProcessorInputRole as Role,
        };
        let produce = coverage.is_some();
        if let Some(frontier) = frontier
            && (coverage != Some(crate::EffectProcessorInputRegion::FullFrame)
                || !frontier.matches(compiled, node_id, extent))
        {
            return Err(Error::InvalidGraph);
        }
        control.check().map_err(|_| Error::CustomProcessorStopped {
            reason: control.stop_reason().unwrap_or(crate::EffectProcessorStopReason::Canceled),
        })?;
        let node = compiled
            .graph()
            .node(node_id)
            .filter(|_| compiled.schedule().ordered_nodes.contains(&node_id))
            .ok_or(Error::InvalidGraph)?;
        let (op, source) = match &node.kind {
            crate::EffectGraphNodeKind::CustomSource { op, .. } => (op, true),
            crate::EffectGraphNodeKind::UnaryEffect { op, .. }
            | crate::EffectGraphNodeKind::DomainEffect { op, .. } => (op, false),
            _ => return Err(Error::InvalidGraph),
        };
        let crate::EffectRenderOp::Custom { key, params, processor: Some(binding), .. } = op else {
            return Err(Error::InvalidGraph);
        };
        let factory = binding
            .float32_factory()
            .filter(|_| binding.factory_contract_matches())
            .ok_or_else(|| Error::CustomProcessorUnavailable { key: key.clone() })?;
        let occurrence = binding
            .author_occurrence_id()
            .ok_or_else(|| Error::CustomProcessorUnavailable { key: key.clone() })?;
        let role = binding.input_role();
        let preparation = crate::EffectFloatProcessorPreparation {
            project_geometry: binding.project_geometry(),
            input_role: role,
            format,
            occurrence_id: occurrence,
            width: extent.width(),
            height: extent.height(),
        };
        let image_key = |frame, scope| crate::sequential_render::OrderedImageKey {
            preparation,
            scope,
            frame,
            seed: frame_seed,
            sampling,
        };
        let occupied = caller_owned_bytes.saturating_add(self.feedback_bytes(control));
        let available = self.working_bytes.checked_sub(occupied).ok_or_else(|| {
            Error::CustomProcessorBudgetExceeded {
                key: key.clone(),
                required_bytes: occupied,
                budget_bytes: self.working_bytes,
            }
        })?;
        let render_mode = if produce
            && control.allows_interactive_preview()
            && !control.is_processor_input_call()
        {
            if let Some(stage) = compiled.stateful_stage_for_node(node_id) {
                if compiled.interactive_preview_processor(stage) != Some(node_id) {
                    return Err(
                        crate::EffectExecutionAdmissionError::InteractivePreviewUnsupported {
                            stage_index: stage.stage_index(),
                        }
                        .into(),
                    );
                }
                FloatProcessorRenderMode::InteractivePreview
            } else {
                FloatProcessorRenderMode::Independent
            }
        } else if let Some(frame) = compiled
            .sequential_frame_for_node(node_id)
            .map_err(crate::EffectExecutionAdmissionError::from)?
        {
            if control.is_processor_input_call() {
                return self.ordered_image(
                    frame,
                    &image_key(frame.frame, control.sequential_scope().clone()),
                    produce,
                    available,
                    control,
                );
            }
            if !produce {
                return Err(crate::EffectExecutionAdmissionError::from(
                    crate::EffectSequentialRenderError::Action { occurrence_id: occurrence },
                )
                .into());
            }
            FloatProcessorRenderMode::Ordered(frame)
        } else {
            FloatProcessorRenderMode::Independent
        };
        if produce && !binding.supports_image_output() {
            return Err(Error::ProcessorImageOutputUnavailable { key: key.clone() });
        }
        if !produce && !binding.supports_image_layout() {
            return Err(Error::ProcessorImageLayoutUnavailable { key: key.clone() });
        }
        if source == (role == Role::SingleImage)
            || input.is_some() != (role == Role::SingleImage)
            || extent.width() == 0
            || extent.height() == 0
            || format.precision() != EffectWorkingPrecision::Float32
            || !compiled.node_execution_modes(node_id).is_some_and(|modes| {
                modes.contains(
                    crate::EffectProcessingBackend::Cpu,
                    EffectWorkingPrecision::Float32,
                )
            })
        {
            return Err(Error::InputUnavailable {
                reason: "layout query does not match its compiled image role or representation"
                    .into(),
            });
        }
        crate::execution::admit_image_scale(binding.image_scale_requirement(), sampling)?;
        if let Some(input) = input {
            if produce && matches!(input, EffectFloatImageInput::Layout(_)) {
                return Err(Error::InputUnavailable {
                    reason: "layout-only input cannot supply image pixels".into(),
                });
            }
            if !input.matches_request(extent, format, sampling)
                || !binding.alpha_contract().inputs().contains(input.layout().format().alpha())
            {
                return Err(Error::InputUnavailable {
                    reason: "layout query requires the actual admitted entering image".into(),
                });
            }
            if let Some(frame) = input.frame() {
                frame
                    .validate_controlled(&mut || {
                        control.check().map_err(|_| crate::EffectFloatExecutionError::Stopped {
                            reason: control
                                .stop_reason()
                                .unwrap_or(crate::EffectProcessorStopReason::Canceled),
                        })
                    })
                    .map_err(|error| Error::FloatInput { error: Box::new(error) })?;
            }
        }
        let named = if matches!(role, Role::NamedImages(_)) {
            if !control.uses_input_service() {
                return Err(Error::InputUnavailable {
                    reason: "no invocation named input service is installed".into(),
                });
            }
            Some(
                binding
                    .checked_named_inputs()
                    .ok_or_else(|| Error::InputUnavailable {
                        reason: "layout query has no matching compiled named layout".into(),
                    })?
                    .clone(),
            )
        } else {
            None
        };
        let input_stage = if source {
            None
        } else {
            control.input_stage_for(compiled, node_id)
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            control.with_input_stage(input_stage, |control| {
                let mut invoke = |control: &mut crate::EffectProcessorControl<'_>| {
                    let params = crate::processor_residency::FloatProcessorParameters {
                        json: params,
                        binary: binding.binary_parameters(),
                    };
                    if let Some(region) = coverage {
                        let region = if matches!(render_mode, FloatProcessorRenderMode::Independent)
                        {
                            region
                        } else {
                            crate::EffectProcessorInputRegion::FullFrame
                        };
                        self.bank.produce_image(
                            factory,
                            preparation,
                            binding.revision(),
                            self.retention_limits.0,
                            self.retention_limits.1,
                            available,
                            input,
                            sampling,
                            region,
                            if matches!(render_mode, FloatProcessorRenderMode::Independent) {
                                frontier
                            } else {
                                None
                            },
                            render_mode,
                            params,
                            frame_seed,
                            control,
                        )
                    } else {
                        self.bank
                            .query_image_layout(
                                factory,
                                preparation,
                                binding.revision(),
                                self.retention_limits.0,
                                self.retention_limits.1,
                                available,
                                input,
                                sampling,
                                params,
                                frame_seed,
                                control,
                            )
                            .map(|(layout, peak)| {
                                (
                                    crate::processor_residency::FloatProcessorImageResult::Layout(
                                        layout,
                                    ),
                                    peak,
                                )
                            })
                    }
                };
                if let Some(named) = named {
                    control.with_named_input_binding(named, invoke)
                } else {
                    invoke(control)
                }
            })
        }))
        .map_err(crate::processor_residency::release_known_processor_panic);
        let (value, mut peak) = crate::adjustment::finish_bound_float_processor_attempt(
            binding,
            key,
            Some(self),
            control,
            result,
        )?;
        if let (
            FloatProcessorRenderMode::Ordered(frame),
            crate::processor_residency::FloatProcessorImageResult::Output(
                crate::EffectFloatImageOutput::Complete(image),
            ),
        ) = (render_mode, &value)
        {
            let feedback = self.feedback_bytes(control);
            let remaining =
                self.working_bytes.saturating_sub(caller_owned_bytes.saturating_add(feedback));
            peak = peak.max(self.record_ordered_image(
                frame,
                image_key(frame.frame, control.sequential_scope().clone()),
                image,
                remaining,
                control,
            )?);
        }
        Ok((value, peak))
    }
}

fn ordered_error(error: crate::EffectSequentialRenderError) -> crate::EffectExecutionError {
    crate::EffectExecutionAdmissionError::from(error).into()
}

fn history_budget(
    error: crate::EffectProcessorTransientMemoryRefusal,
) -> crate::EffectExecutionError {
    crate::EffectExecutionError::FloatInput {
        error: Box::new(crate::EffectFloatExecutionError::WorkingSetBudgetExceeded {
            required_bytes: error.required_bytes,
            budget_bytes: error.available_bytes,
        }),
    }
}

fn copy_ordered_region(
    frame: &crate::EffectFloatFrame,
    roi: crate::EffectPixelRoi,
    required_bytes: usize,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<crate::EffectFloatFrame, crate::EffectExecutionError> {
    use crate::EffectExecutionError;
    let columns = roi.width() as usize;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(columns * roi.height() as usize)
        .map_err(|_| EffectFloatFrameError::AllocationUnavailable { required_bytes })?;
    let column_start = roi.x() as usize;
    for row in frame
        .pixels()
        .chunks_exact(frame.width() as usize)
        .skip(roi.y() as usize)
        .take(roi.height() as usize)
    {
        for block in row[column_start..column_start + columns].chunks(4096) {
            control.check().map_err(|_| EffectExecutionError::CustomProcessorStopped {
                reason: control.stop_reason().unwrap_or(crate::EffectProcessorStopReason::Canceled),
            })?;
            pixels.extend_from_slice(block);
        }
    }
    Ok(crate::EffectFloatFrame::from_validated_parts(
        EffectFrameExtent::new(roi.width(), roi.height()),
        frame.format(),
        frame.sampling(),
        pixels,
    ))
}

fn copy_ordered_image(
    image: &EffectFloatImage,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<EffectFloatImage, crate::EffectExecutionError> {
    use crate::EffectExecutionError;
    let layout = image.layout();
    let mut copy = if let Some((frame, origin)) = image.image() {
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(frame.pixels().len()).map_err(|_| {
            EffectFloatFrameError::AllocationUnavailable { required_bytes: frame.retained_bytes() }
        })?;
        for block in frame.pixels().chunks(4096) {
            control.check().map_err(|_| EffectExecutionError::CustomProcessorStopped {
                reason: control.stop_reason().unwrap_or(crate::EffectProcessorStopReason::Canceled),
            })?;
            pixels.extend_from_slice(block);
        }
        let frame = crate::EffectFloatFrame::from_validated_parts(
            frame.extent(),
            frame.format(),
            frame.sampling(),
            pixels,
        );
        EffectFloatImage::from_frame(frame, origin)?
    } else {
        EffectFloatImage::empty(layout.format(), layout.sampling())?
    };
    if let Some(support) = layout.support() {
        copy =
            copy.with_support(support)
                .map_err(|error| EffectExecutionError::InputUnavailable {
                    reason: error.to_string(),
                })?;
    }
    Ok(copy)
}

impl crate::EffectExecutionSession {
    /// Query one reachable compiler-bound processor on this Session's original
    /// bank. SingleImage supplies a Viewport, complete value or producer layout; other
    /// roles supply none. `extent` is the nominal invocation viewport, independent
    /// of a complete input's allocation. This does not execute a whole graph, read/publish pixel caches,
    /// allocate an output frame or replace the scheduler's Control.
    #[allow(clippy::too_many_arguments)]
    pub fn query_processor_image_layout_f32(
        &mut self,
        compiled: &crate::CompiledEffectGraph,
        node_id: crate::EffectGraphNodeId,
        input: Option<EffectFloatImageInput<'_>>,
        extent: EffectFrameExtent,
        format: EffectValueFormat,
        sampling: ImageSampling,
        frame_seed: i64,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<EffectFloatImageLayout, crate::EffectFloatExecutionError> {
        let held = input.map_or(0, EffectFloatImageInput::retained_bytes);
        let result = self
            .processor_execution()
            .invoke_image(
                compiled, node_id, input, extent, format, sampling, frame_seed, None, None, held,
                control,
            )
            .map(|(value, _)| value.into_layout())
            .map_err(crate::EffectFloatExecutionError::CustomProcessor);
        crate::execution::finish_scalar_attempt(self, control, result)
    }
    /// Produce the complete actual image for one reachable compiler-bound processor on this Session's original
    /// bank. SingleImage supplies a Viewport or complete entering value; other
    /// roles supply none. `extent` is the nominal invocation viewport, independent
    /// of a complete input's allocation. This does not execute a whole graph, read/publish pixel caches,
    /// or replace the scheduler's Control. Returned pixels move to the caller.
    #[allow(clippy::too_many_arguments)]
    pub fn produce_processor_image_f32(
        &mut self,
        compiled: &crate::CompiledEffectGraph,
        node_id: crate::EffectGraphNodeId,
        input: Option<EffectFloatImageInput<'_>>,
        extent: EffectFrameExtent,
        format: EffectValueFormat,
        sampling: ImageSampling,
        frame_seed: i64,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<EffectFloatImage, crate::EffectFloatExecutionError> {
        let held = input.map_or(0, EffectFloatImageInput::retained_bytes);
        let result = self
            .processor_execution()
            .invoke_image(
                compiled,
                node_id,
                input,
                extent,
                format,
                sampling,
                frame_seed,
                Some(crate::EffectProcessorInputRegion::FullFrame),
                None,
                held,
                control,
            )
            .map(|(value, _)| value.into_image())
            .map_err(crate::EffectFloatExecutionError::CustomProcessor);
        crate::execution::finish_scalar_attempt(self, control, result)
    }

    /// Invoke the compiler-selected producer through the ordinary Session bank.
    /// Ownership of a successful image leaves the bank with the return value.
    #[allow(clippy::too_many_arguments)]
    pub fn produce_processor_gpu_frontier_f32(
        &mut self,
        compiled: &crate::CompiledEffectGraph,
        target: crate::EffectGpuFrontierRequest,
        input: EffectFloatImageInput<'_>,
        format: EffectValueFormat,
        sampling: ImageSampling,
        frame_seed: i64,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<crate::EffectGpuFrontierOutput, crate::EffectFloatExecutionError> {
        let held = input.retained_bytes();
        let result = self
            .processor_execution()
            .invoke_image(
                compiled,
                target.producer(),
                Some(input),
                target.extent(),
                format,
                sampling,
                frame_seed,
                Some(crate::EffectProcessorInputRegion::FullFrame),
                Some(target),
                held,
                control,
            )
            .map(|(value, _)| value.into_frontier())
            .map_err(crate::EffectFloatExecutionError::CustomProcessor);
        crate::execution::finish_scalar_attempt(self, control, result)
    }
}

#[cfg(test)]
#[path = "processor_image_layout_tests.rs"]
mod tests;
