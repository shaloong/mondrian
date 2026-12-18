//! Exercise the source loan and original invocation, rather than a second executor.
use super::*;
use std::result::Result;
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Nested,
    Budget,
    FreezeError,
    FreezePanic,
    PrepareError,
    PreparePanic,
    Unadmitted,
    Cancel,
}

#[derive(Default)]
struct Facts {
    preparations: AtomicUsize,
    allocations: AtomicUsize,
    stopped: AtomicBool,
}

struct SourceScope;

struct DeferredService {
    expected: EffectProcessorNamedInputBinding,
    counts: Arc<Counts>,
    facts: Arc<Facts>,
    scope: Arc<SourceScope>,
    mode: Mode,
}

impl DeferredService {
    fn new(binding: &CustomEffectProcessorBinding, counts: &Arc<Counts>, mode: Mode) -> Self {
        Self {
            expected: binding.named_inputs().unwrap().clone(),
            counts: counts.clone(),
            facts: Arc::new(Facts::default()),
            scope: Arc::new(SourceScope),
            mode,
        }
    }
}

impl EffectProcessorInputService for DeferredService {
    fn prepare_input(
        &mut self,
        _: &CompiledEffectStageBinding,
        _: EffectProcessorInputRequest,
        _: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        panic!("named sources must not select the unary Clip service")
    }

    fn prepare_named_input_plan(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: u16,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
        assert!(binding.shares_origin(&self.expected));
        assert!(
            !control.resolves_named_processor_inputs(),
            "service is exclusively loaned"
        );
        assert!(Arc::ptr_eq(
            &control.input_scope::<SourceScope>().unwrap(),
            &self.scope
        ));
        if slot == 1 {
            let image = EffectProcessorInputImage {
                support: crate::EffectProcessorInputSupport::Raster,
                time: request.time,
                extent: EffectFrameExtent::new(2, 3),
                sampling: ImageSampling::UNIT_SQUARE,
                format: format(ColorFrameAlpha::StraightFloat),
                roi: EffectPixelRoi::new(0, 0, 2, 3),
                origin: [5, -2],
            };
            let pixels = (image.roi.width() * image.roi.height()) as usize;
            admit(pixels * std::mem::size_of::<[f32; 4]>() + std::mem::size_of::<Pixels>())?;
            return PreparedEffectProcessorInput::from_work(
                Pixels {
                    image,
                    pixels: vec![[2., 0., 0., 1.]; pixels],
                    counts: self.counts.clone(),
                },
                admit,
            )
            .map(Into::into);
        }
        assert_eq!(slot, 0);
        match self.mode {
            Mode::FreezeError => return Err(source_error()),
            Mode::FreezePanic => panic!("source recipe failed while loaned"),
            _ => {}
        }
        EffectProcessorInputPreparation::deferred(
            Discover {
                request,
                mode: self.mode,
                counts: self.counts.clone(),
                facts: self.facts.clone(),
                scope: self.scope.clone(),
            },
            admit,
        )
    }
}

fn source_error() -> EffectTemporalExecutionError {
    EffectExecutionError::InputUnavailable { reason: "fixture source discovery failed".into() }
        .into()
}

struct Discover {
    request: EffectProcessorInputRequest,
    mode: Mode,
    counts: Arc<Counts>,
    facts: Arc<Facts>,
    scope: Arc<SourceScope>,
}

impl EffectProcessorInputPreparationWork for Discover {
    fn retained_source_bytes(&self) -> usize {
        0 // The frozen demand is inline; shared immutable scope has its original owner.
    }

    fn prepare(
        self: Box<Self>,
        context: &mut EffectProcessorInputPreparationContext<'_, '_>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        self.facts.preparations.fetch_add(1, Ordering::SeqCst);
        assert!(
            control.resolves_named_processor_inputs(),
            "loan must be restored before discovery"
        );
        assert!(Arc::ptr_eq(
            &control.input_scope::<SourceScope>().unwrap(),
            &self.scope
        ));
        assert!(control.deadline().unwrap() <= self.request.deadline);
        match self.mode {
            Mode::PrepareError => return Err(source_error()),
            Mode::PreparePanic => panic!("source discovery failed after loan restoration"),
            Mode::Cancel => {
                self.facts.stopped.store(true, Ordering::SeqCst);
                return Err(source_error()); // Original cancellation takes precedence.
            }
            _ => {}
        }
        // A producer's metadata preparation may legitimately demand another
        // image. Keep the returned value live until its derived work is built.
        let nested = if self.mode == Mode::Nested {
            let held = context.held_bytes();
            Some(
                context
                    .resources()
                    .resolve_named_input_f32(1, request(1), held, control)?
                    .into_image()
                    .expect("independent source image")
                    .0,
            )
        } else {
            None
        };
        let image = EffectProcessorInputImage {
            support: crate::EffectProcessorInputSupport::Raster,
            time: self.request.time,
            extent: EffectFrameExtent::new(3, 2),
            sampling: ImageSampling::UNIT_SQUARE,
            format: format(ColorFrameAlpha::StraightCoverage),
            roi: self.request.region.pixel_roi(EffectFrameExtent::new(3, 2), [-4, 2])?,
            origin: [-4, 2],
        };
        let pixels = (image.roi.width() * image.roi.height()) as usize;
        let bytes = pixels * std::mem::size_of::<[f32; 4]>() + std::mem::size_of::<Pixels>();
        if self.mode != Mode::Unadmitted {
            context.admit(bytes + nested.as_ref().map_or(0, EffectFrameTileF32::retained_bytes))?;
        }
        self.facts.allocations.fetch_add(1, Ordering::SeqCst);
        let value = nested.as_ref().map_or(1.25, |tile| tile.pixels()[0][0] * 0.625);
        let work = Pixels {
            image,
            pixels: vec![[value, 0., 0., 1.]; pixels],
            counts: self.counts.clone(),
        };
        drop(nested);
        if self.mode == Mode::Unadmitted {
            // Deliberately violate the host contract: publication must refuse
            // this backing before executing it, without blaming the provider.
            PreparedEffectProcessorInput::from_work(work, &mut |_| Ok(()))
        } else {
            PreparedEffectProcessorInput::from_work(work, &mut |bytes| context.admit(bytes))
        }
    }
}

fn run(
    session: &mut EffectExecutionSession,
    binding: &CustomEffectProcessorBinding,
    service: &mut DeferredService,
    control: &mut EffectProcessorControl<'_>,
) -> Result<EffectFloatFrame, EffectFloatExecutionError> {
    let scope = service.scope.clone();
    control.with_borrowed_input_service(service, |control| {
        control.with_input_scope(scope, |control| {
            // The shorter Control must forward the new capability too.
            control.with_borrowed_capabilities(None, None, None, None, |control| {
                session.execute_named_processor_f32_owned(
                    staging(),
                    binding,
                    "owned.deferred",
                    &serde_json::json!({}),
                    17,
                    0,
                    control,
                )
            })
        })
    })
}

#[test]
fn deferred_preparation_reenters_original_service_and_restores_scope_and_deadline() {
    let counts = Arc::new(Counts::default());
    let binding = binding_for(
        &counts,
        mondrian_core::EffectId::new().into(),
        EffectProcessorInputClock::Clip,
    );
    let mut service = DeferredService::new(&binding, &counts, Mode::Nested);
    let mut session = EffectExecutionSession::default();
    let mut control = EffectProcessorControl::uncancelled();
    let frames = [3, 8, 3];
    for _ in frames {
        let output = run(&mut session, &binding, &mut service, &mut control).unwrap();
        // Parent fixture also checks signed origin, independent geometry, exact
        // rational times and actual Coverage/Float alpha for the two images.
        assert_eq!(output.pixels(), &[[3.25, -0.5, 2., 1.]]);
        assert!(!control.has_input_scope());
        assert!(!control.resolves_named_processor_inputs());
        assert!(control.input_binding.is_none() && control.current_occurrence.is_none());
        assert_eq!(control.deadline(), None);
    }
    assert_eq!(
        service.facts.preparations.load(Ordering::SeqCst),
        frames.len()
    );
    assert_eq!(
        counts.prepares.load(Ordering::SeqCst),
        1,
        "same original resident provider"
    );
    assert_eq!(
        counts.input_executions.load(Ordering::SeqCst),
        frames.len() * 3
    );
    assert_eq!(session.diagnostics().cache_entries, 0);
}

#[test]
fn deferred_source_failures_restore_context_and_do_not_quarantine_waiting_provider() {
    for mode in [
        Mode::FreezeError,
        Mode::FreezePanic,
        Mode::PrepareError,
        Mode::PreparePanic,
        Mode::Unadmitted,
    ] {
        let counts = Arc::new(Counts::default());
        let binding = binding(&counts);
        let mut service = DeferredService::new(&binding, &counts, mode);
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
        assert_eq!(counts.dsp.load(Ordering::SeqCst), 0);
        assert_eq!(counts.input_executions.load(Ordering::SeqCst), 0);
        assert!(!control.has_input_scope());
        assert!(control.input_binding.is_none() && control.current_occurrence.is_none());
        assert_eq!(control.deadline(), None);
        service.mode = Mode::Nested;
        assert_eq!(
            run(&mut session, &binding, &mut service, &mut control).unwrap().pixels(),
            &[[3.25, -0.5, 2., 1.]]
        );
        assert_eq!(
            counts.prepares.load(Ordering::SeqCst),
            2,
            "interrupted instance retires normally"
        );
        assert_eq!(counts.drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn deferred_discovery_cancellation_keeps_original_stop_authority_and_recovers() {
    let counts = Arc::new(Counts::default());
    let binding = binding(&counts);
    let mut service = DeferredService::new(&binding, &counts, Mode::Cancel);
    let facts = service.facts.clone();
    let mut check = || {
        facts
            .stopped
            .load(Ordering::SeqCst)
            .then_some(EffectProcessorStopReason::Canceled)
    };
    let mut session = EffectExecutionSession::default();
    let mut control = EffectProcessorControl::new(&mut check);
    assert!(matches!(
        run(&mut session, &binding, &mut service, &mut control),
        Err(EffectFloatExecutionError::Stopped { reason: EffectProcessorStopReason::Canceled })
    ));
    assert_eq!(counts.input_executions.load(Ordering::SeqCst), 0);
    assert!(!control.has_input_scope());
    assert_eq!(control.deadline(), None);
    service.mode = Mode::Nested;
    assert_eq!(
        run(
            &mut session,
            &binding,
            &mut service,
            &mut EffectProcessorControl::uncancelled()
        )
        .unwrap()
        .pixels(),
        &[[3.25, -0.5, 2., 1.]]
    );
    assert_eq!(counts.prepares.load(Ordering::SeqCst), 2);
}

#[test]
fn deferred_budget_charges_frozen_recipe_and_new_backing_before_allocation() {
    for refuse_recipe in [true, false] {
        let counts = Arc::new(Counts::default());
        let binding = binding(&counts);
        let mut service = DeferredService::new(&binding, &counts, Mode::Budget);
        let active = binding
            .float32_factory()
            .unwrap()
            .storage(EffectFloatProcessorSizing {
                occurrence_id: binding.author_occurrence_id().unwrap(),
                parallelism: std::num::NonZeroUsize::MIN,
                width: 1,
                height: 1,
                alpha_formats: binding.alpha_contract().source_outputs(),
            })
            .unwrap()
            .active_peak_bytes();
        let base = staging().retained_bytes() + active;
        let recipe = std::mem::size_of::<Discover>();
        let roi = request(0).region.pixel_roi(EffectFrameExtent::new(3, 2), [-4, 2]).unwrap();
        let source = (roi.width() * roi.height()) as usize * std::mem::size_of::<[f32; 4]>()
            + std::mem::size_of::<Pixels>();
        let extra = recipe + if refuse_recipe { 0 } else { source };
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
        assert_eq!(service.facts.allocations.load(Ordering::SeqCst), 0);
        assert_eq!(counts.input_executions.load(Ordering::SeqCst), 0);
        assert_eq!(counts.dsp.load(Ordering::SeqCst), 0);
    }
}
