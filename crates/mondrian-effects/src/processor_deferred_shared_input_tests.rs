//! Cold regional consumers share one admitted complete value on the original bank.
use super::*;
use crate::*;
use mondrian_core::{ColorFrameAlpha, ImageSampling, TimelineTime, VideoTransitionId};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Mutex,
};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Good,
    DistinctSlots,
    FreezeError,
    FreezePanic,
    PrepareError,
    PreparePanic,
    Unadmitted,
    DifferentImage,
    Recursive,
    Cancel,
}

#[derive(Default, Debug)]
struct Facts {
    freezes: AtomicUsize,
    preparations: AtomicUsize,
    allocations: AtomicUsize,
    dsp: AtomicUsize,
    stopped: AtomicBool,
    foreign_scope: AtomicBool,
    pointers: Mutex<Vec<usize>>,
}

fn image() -> EffectProcessorInputImage {
    let extent = EffectFrameExtent::new(4, 5);
    EffectProcessorInputImage {
        time: TimelineTime::new(-7, 24).unwrap(),
        extent,
        sampling: ImageSampling::UNIT_SQUARE,
        format: EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::PremultipliedFloat,
        ),
        roi: extent.full_frame_roi(),
        origin: [-3, -5],
        support: EffectProcessorInputSupport::Producer(
            EffectImageSupport::new([-1.875, 3.125, -0.125, 5.875], [-2, 3, 0, 6], [0, 2]).unwrap(),
        ),
    }
}

fn regions() -> [EffectProcessorInputRegion; 3] {
    [
        EffectProcessorInputRegion::PixelBounds { min: [-2, -4], max: [0, -1] },
        EffectProcessorInputRegion::FullFrame,
        EffectProcessorInputRegion::PixelBounds { min: [-3, -3], max: [-1, 0] },
    ]
}

fn pixel(index: usize, slot: u16) -> [f32; 4] {
    let v = index as f32;
    [v - 2.5 + f32::from(slot) * 32., -v, v * 2., 1.5]
}

fn error() -> EffectTemporalExecutionError {
    unavailable("calibration shared producer refused preparation")
}

fn input_failure(error: EffectTemporalExecutionError) -> EffectProcessorInvocationError {
    let error = match error {
        EffectTemporalExecutionError::CustomProcessor(error) => error,
        error => EffectExecutionError::InputUnavailable { reason: error.to_string() },
    };
    EffectProcessorInvocationError::InputFailed(Box::new(error))
}

#[derive(Debug)]
struct Consumer {
    facts: Arc<Facts>,
    distinct_slots: bool,
}
impl EffectFloatProcessorFactory for Consumer {
    fn occurrence_kind(&self) -> EffectProcessorOccurrenceKind {
        EffectProcessorOccurrenceKind::VideoTransition
    }
    fn input_role(&self) -> EffectFloatProcessorInputRole {
        let slots = if self.distinct_slots { 2 } else { 1 };
        EffectFloatProcessorInputRole::NamedImages(std::num::NonZeroU16::new(slots).unwrap())
    }
    fn requires_input_service(&self) -> bool {
        true
    }
    fn alpha_contract(&self) -> EffectAlphaContract {
        EffectAlphaContract::NATIVE_FLOAT
    }
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        EffectFloatProcessorStorage::new(std::mem::size_of::<Consumer>(), 0)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        _: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        Ok(Box::new(Consumer {
            facts: self.facts.clone(),
            distinct_slots: self.distinct_slots,
        }))
    }
}

impl EffectFloatProcessorInstance for Consumer {
    fn process(
        &mut self,
        output: &mut EffectFloatFrame,
        _: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        let mut first_pixels = 0.;
        for (index, region) in regions().into_iter().enumerate() {
            let slot = u16::from(self.distinct_slots && index == 1);
            let metadata = image();
            let request = EffectProcessorInputRequest {
                time: metadata.time,
                frame_extent: output.extent(),
                region,
                format: metadata.format,
                sampling: metadata.sampling,
                deadline: Instant::now() + Duration::from_secs(30),
            };
            let selected = resources
                .resolve_named_input_f32(slot, request, 0, control)
                .map_err(input_failure)?;
            let ResolvedEffectProcessorInput::Image { tile, origin, support } = selected else {
                panic!("real shared source must not become absent")
            };
            assert_eq!(origin, metadata.origin);
            assert_eq!(support, metadata.support);
            let roi = region.pixel_roi(metadata.extent, metadata.origin).unwrap();
            assert_eq!(tile.roi(), roi);
            let expected: Vec<_> = (roi.y()..roi.y() + roi.height())
                .flat_map(|y| {
                    (roi.x()..roi.x() + roi.width())
                        .map(move |x| pixel((y * metadata.extent.width() + x) as usize, slot))
                })
                .collect();
            assert_eq!(tile.pixels(), expected);
            first_pixels += tile.pixels()[0][0];
        }
        self.facts.dsp.fetch_add(1, Ordering::SeqCst);
        output.pixels_mut()[0] = [first_pixels, -1., 2., 1.5];
        Ok(None)
    }
}

struct Service {
    binding: EffectProcessorNamedInputBinding,
    scope: Arc<()>,
    facts: Arc<Facts>,
    mode: Mode,
}

impl EffectProcessorInputService for Service {
    fn prepare_input(
        &mut self,
        _: &CompiledEffectStageBinding,
        _: EffectProcessorInputRequest,
        _: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        panic!("named input must retain its original compiler binding")
    }
    fn prepare_named_input(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: u16,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        assert!(binding.shares_origin(&self.binding));
        let source = if self.mode == Mode::DistinctSlots {
            EffectProcessorSharedInput::Slot(slot)
        } else {
            assert_eq!(slot, 0);
            EffectProcessorSharedInput::Common
        };
        let mut metadata = image();
        assert_eq!(request.time, metadata.time);
        metadata.roi = request.region.pixel_roi(metadata.extent, metadata.origin)?;
        PreparedEffectProcessorInput::from_work(
            Region {
                image: metadata,
                source,
                scope: if self.facts.foreign_scope.load(Ordering::SeqCst) {
                    Arc::new(())
                } else {
                    self.scope.clone()
                },
                facts: self.facts.clone(),
            },
            admit,
        )
    }
    fn prepare_shared_input(
        &mut self,
        _: &EffectProcessorNamedInputBinding,
        _: EffectProcessorSharedInput,
        _: EffectProcessorInputRequest,
        _: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        panic!("deferred shared recipe must survive stack forwarding")
    }
    fn prepare_shared_input_plan(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        source: EffectProcessorSharedInput,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
        assert!(binding.shares_origin(&self.binding));
        assert!(
            !control.resolves_named_processor_inputs(),
            "service loan forbids DSP"
        );
        assert_eq!(request.time, image().time);
        assert_eq!(request.region, EffectProcessorInputRegion::FullFrame);
        self.facts.freezes.fetch_add(1, Ordering::SeqCst);
        match self.mode {
            Mode::FreezeError => return Err(error()),
            Mode::FreezePanic => panic!("shared recipe freeze failed"),
            _ => {}
        }
        EffectProcessorInputPreparation::deferred(
            Discover {
                request,
                source,
                scope: self.scope.clone(),
                facts: self.facts.clone(),
                mode: self.mode,
            },
            admit,
        )
    }
}

struct Discover {
    request: EffectProcessorInputRequest,
    source: EffectProcessorSharedInput,
    scope: Arc<()>,
    facts: Arc<Facts>,
    mode: Mode,
}
impl EffectProcessorInputPreparationWork for Discover {
    fn retained_source_bytes(&self) -> usize {
        0
    }
    fn prepare(
        self: Box<Self>,
        context: &mut EffectProcessorInputPreparationContext<'_, '_>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        self.facts.preparations.fetch_add(1, Ordering::SeqCst);
        assert!(
            control.resolves_named_processor_inputs(),
            "service loan restored"
        );
        assert!(Arc::ptr_eq(
            &control.input_scope::<()>().unwrap(),
            &self.scope
        ));
        assert!(control.deadline().unwrap() <= self.request.deadline);
        match self.mode {
            Mode::PrepareError => return Err(error()),
            Mode::PreparePanic => panic!("shared producer discovery failed"),
            Mode::Recursive => {
                let held = context.held_bytes();
                return context.resources().with_shared_input_f32(
                    &self.scope,
                    self.source,
                    image(),
                    held,
                    control,
                    |_, _, _| panic!("recursive dependency must refuse"),
                );
            }
            Mode::Cancel => {
                self.facts.stopped.store(true, Ordering::SeqCst);
                return Err(error());
            }
            _ => {}
        }
        // Actual retained capacity exceeds the complete image's pixel length.
        let capacity = 27;
        if self.mode != Mode::Unadmitted {
            context.admit(capacity * std::mem::size_of::<[f32; 4]>())?;
        }
        self.facts.allocations.fetch_add(1, Ordering::SeqCst);
        let mut pixels = Vec::with_capacity(capacity);
        let slot = match (self.mode, self.source) {
            (Mode::DistinctSlots, EffectProcessorSharedInput::Slot(slot)) => slot,
            (_, EffectProcessorSharedInput::Common) if self.mode != Mode::DistinctSlots => 0,
            _ => panic!("complete image preparation lost its producer selection"),
        };
        pixels.extend((0..20).map(|index| pixel(index, slot)));
        let metadata = image();
        let EffectProcessorInputSupport::Producer(support) = metadata.support else {
            unreachable!()
        };
        let value = EffectFloatImage::from_frame(
            EffectFloatFrame::from_pixels(
                metadata.extent,
                metadata.format,
                metadata.sampling,
                pixels,
            )
            .unwrap(),
            metadata.origin,
        )
        .unwrap()
        .with_support(support)
        .unwrap();
        let mut demand = self.request;
        if self.mode == Mode::DifferentImage {
            demand.time = TimelineTime::ZERO;
        }
        if self.mode == Mode::Unadmitted {
            PreparedEffectProcessorInput::from_producer_image(value, demand, 0, &mut |_| Ok(()))
        } else {
            PreparedEffectProcessorInput::from_producer_image(value, demand, 0, &mut |n| {
                context.admit(n)
            })
        }
    }
}

struct Region {
    image: EffectProcessorInputImage,
    source: EffectProcessorSharedInput,
    scope: Arc<()>,
    facts: Arc<Facts>,
}
impl EffectProcessorInputWork for Region {
    fn image(&self) -> EffectProcessorInputImage {
        self.image
    }
    fn retained_source_bytes(&self) -> usize {
        0
    }
    fn execute(
        self: Box<Self>,
        resources: &mut EffectProcessorResources<'_>,
        held: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFrameTileF32, EffectTemporalExecutionError> {
        resources.with_shared_input_f32(
            &self.scope,
            self.source,
            image(),
            held,
            control,
            |full, resources, _| {
                self.facts.pointers.lock().unwrap().push(full.as_ptr() as usize);
                assert_eq!(full.extent(), self.image.extent);
                let roi = self.image.roi;
                let pixels = (roi.width() * roi.height()) as usize;
                let bytes = held
                    .checked_add(pixels * std::mem::size_of::<[f32; 4]>())
                    .and_then(|n| n.checked_add(EffectFrameTileF32::backing_owner_bytes()))
                    .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
                resources.acquire_transient(bytes).map_err(|refusal| {
                    EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                        required_bytes: refusal.required_bytes,
                        budget_bytes: refusal.available_bytes,
                    }
                })?;
                let mut selected = Vec::with_capacity(pixels);
                for y in roi.y()..roi.y() + roi.height() {
                    let start = (y * self.image.extent.width() + roi.x()) as usize;
                    selected.extend_from_slice(&full[start..start + roi.width() as usize]);
                }
                EffectFrameTileF32::new_with_format(
                    self.image.time,
                    self.image.extent,
                    self.image.sampling,
                    roi,
                    0,
                    self.image.format,
                    selected,
                )
                .map_err(Into::into)
            },
        )
    }
}

fn staging() -> EffectFloatFrame {
    EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(1, 1),
        image().format,
        image().sampling,
        vec![[0.; 4]],
    )
    .unwrap()
}
fn fixture(mode: Mode) -> (CustomEffectProcessorBinding, Service) {
    let facts = Arc::new(Facts::default());
    let binding = CustomEffectProcessorBinding::bind_named_float_factory(
        Arc::new(Consumer {
            facts: facts.clone(),
            distinct_slots: mode == Mode::DistinctSlots,
        }),
        VideoTransitionId::new().into(),
        EffectProcessorInputClock::Sequence,
        None,
    )
    .unwrap();
    let service = Service {
        binding: binding.named_inputs().unwrap().clone(),
        scope: Arc::new(()),
        facts,
        mode,
    };
    (binding, service)
}
fn run(
    session: &mut EffectExecutionSession,
    binding: &CustomEffectProcessorBinding,
    service: &mut Service,
    control: &mut EffectProcessorControl<'_>,
) -> Result<EffectFloatFrame, EffectFloatExecutionError> {
    let scope = service.scope.clone();
    control.with_borrowed_input_service(service, |control| {
        control.with_input_scope(scope, |control| {
            control.with_borrowed_capabilities(None, None, None, None, |control| {
                session.execute_named_processor_f32_owned(
                    staging(),
                    binding,
                    "owned.deferred-shared",
                    &serde_json::json!({}),
                    0,
                    0,
                    control,
                )
            })
        })
    })
}
fn restored(control: &EffectProcessorControl<'_>) {
    assert!(!control.has_input_scope());
    assert!(!control.resolves_named_processor_inputs());
    assert!(control.input_binding.is_none() && control.current_occurrence.is_none());
    assert_eq!(control.deadline(), None);
}

#[test]
fn cold_region_then_full_and_overlap_share_one_complete_value_per_invocation() {
    let (binding, mut service) = fixture(Mode::Good);
    let mut session = EffectExecutionSession::default();
    let mut control = EffectProcessorControl::uncancelled();
    for attempt in 1..=2 {
        let output = run(&mut session, &binding, &mut service, &mut control).unwrap();
        assert_eq!(output.pixels(), &[[5.5, -1., 2., 1.5]]);
        assert_eq!(service.facts.freezes.load(Ordering::SeqCst), attempt);
        assert_eq!(service.facts.preparations.load(Ordering::SeqCst), attempt);
        assert_eq!(service.facts.allocations.load(Ordering::SeqCst), attempt);
        let pointers = service.facts.pointers.lock().unwrap();
        assert_eq!(pointers.len(), attempt * regions().len());
        assert!(pointers[pointers.len() - regions().len()..]
            .iter()
            .all(|p| *p == *pointers.last().unwrap()));
        restored(&control);
        assert_eq!(
            session.diagnostics().cache_entries,
            0,
            "shared pixels never become Session output retention"
        );
    }
}

#[test]
fn named_producers_with_identical_image_metadata_keep_distinct_complete_values() {
    let (binding, mut service) = fixture(Mode::DistinctSlots);
    let mut session = EffectExecutionSession::default();
    let mut control = EffectProcessorControl::uncancelled();
    let output = run(&mut session, &binding, &mut service, &mut control).unwrap();
    assert_eq!(output.pixels(), &[[37.5, -1., 2., 1.5]]);
    assert_eq!(service.facts.freezes.load(Ordering::SeqCst), 2);
    assert_eq!(service.facts.preparations.load(Ordering::SeqCst), 2);
    assert_eq!(service.facts.allocations.load(Ordering::SeqCst), 2);
    let pointers = service.facts.pointers.lock().unwrap();
    assert_eq!(pointers.len(), 3);
    assert_ne!(pointers[0], pointers[1]);
    assert_eq!(pointers[0], pointers[2]);
    restored(&control);
}

#[test]
fn shared_discovery_failure_panic_unadmitted_and_changed_image_restore_and_recover() {
    for mode in [
        Mode::FreezeError,
        Mode::FreezePanic,
        Mode::PrepareError,
        Mode::PreparePanic,
        Mode::Unadmitted,
        Mode::DifferentImage,
        Mode::Recursive,
    ] {
        let (binding, mut service) = fixture(mode);
        let mut session = EffectExecutionSession::default();
        let mut control = EffectProcessorControl::uncancelled();
        let failure = run(&mut session, &binding, &mut service, &mut control).unwrap_err();
        assert!(
            matches!(
                failure,
                EffectFloatExecutionError::CustomProcessor(
                    EffectExecutionError::InputUnavailable { .. }
                )
            ),
            "{mode:?}: {failure:?}"
        );
        assert_eq!(service.facts.dsp.load(Ordering::SeqCst), 0);
        restored(&control);
        service.mode = Mode::Good;
        assert!(
            run(&mut session, &binding, &mut service, &mut control).is_ok(),
            "recover {mode:?}"
        );
        restored(&control);
    }
}

#[test]
fn deferred_shared_cancellation_preserves_original_stop_and_releases_dependency() {
    let (binding, mut service) = fixture(Mode::Cancel);
    let facts = service.facts.clone();
    let mut check = || {
        facts
            .stopped
            .load(Ordering::SeqCst)
            .then_some(EffectProcessorStopReason::Canceled)
    };
    let mut control = EffectProcessorControl::new(&mut check);
    let mut session = EffectExecutionSession::default();
    assert!(matches!(
        run(&mut session, &binding, &mut service, &mut control),
        Err(EffectFloatExecutionError::Stopped { reason: EffectProcessorStopReason::Canceled })
    ));
    assert_eq!(facts.allocations.load(Ordering::SeqCst), 0);
    restored(&control);
    service.mode = Mode::Good;
    assert!(run(
        &mut session,
        &binding,
        &mut service,
        &mut EffectProcessorControl::uncancelled()
    )
    .is_ok());
}

#[test]
fn foreign_scope_is_rejected_before_shared_recipe_preparation() {
    let (binding, mut service) = fixture(Mode::Good);
    service.facts.foreign_scope.store(true, Ordering::SeqCst);
    let mut session = EffectExecutionSession::default();
    assert!(run(
        &mut session,
        &binding,
        &mut service,
        &mut EffectProcessorControl::uncancelled()
    )
    .is_err());
    assert_eq!(service.facts.freezes.load(Ordering::SeqCst), 0);
    service.facts.foreign_scope.store(false, Ordering::SeqCst);
    assert!(run(
        &mut session,
        &binding,
        &mut service,
        &mut EffectProcessorControl::uncancelled()
    )
    .is_ok());
}

#[test]
fn shared_deferred_grants_include_frozen_recipe_and_new_complete_capacity() {
    for refuse_recipe in [true, false] {
        let (binding, mut service) = fixture(Mode::Good);
        let storage = binding
            .float32_factory()
            .unwrap()
            .storage(EffectFloatProcessorSizing {
                occurrence_id: binding.author_occurrence_id().unwrap(),
                parallelism: std::num::NonZeroUsize::MIN,
                width: 1,
                height: 1,
                alpha_formats: binding.alpha_contract().source_outputs(),
            })
            .unwrap();
        let base = staging().retained_bytes()
            + storage.active_peak_bytes()
            + std::mem::size_of::<Region>()
            + std::mem::size_of::<Entry>()
            + EffectFrameTileF32::backing_owner_bytes()
            + std::mem::size_of::<Discover>();
        let extra = if refuse_recipe {
            0
        } else {
            27 * std::mem::size_of::<[f32; 4]>()
        };
        let mut session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(base + extra - 1));
        assert!(run(
            &mut session,
            &binding,
            &mut service,
            &mut EffectProcessorControl::uncancelled()
        )
        .is_err());
        assert_eq!(
            service.facts.preparations.load(Ordering::SeqCst),
            usize::from(!refuse_recipe)
        );
        assert_eq!(
            service.facts.allocations.load(Ordering::SeqCst),
            0,
            "refuse before allocating source pixels"
        );
        assert_eq!(service.facts.dsp.load(Ordering::SeqCst), 0);
    }
}
