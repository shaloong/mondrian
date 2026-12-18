//! NoImage values remain leaves of the existing time-expanded execution graph.
use super::*;
use crate::*;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};

#[derive(Debug, Default)]
struct Calls {
    prepares: AtomicUsize,
    values: Mutex<Vec<(f64, i64)>>,
}

#[derive(Debug, Clone)]
struct Source(Arc<Calls>);

struct UnreachableSource;

impl EffectTemporalFrameProvider for UnreachableSource {
    fn source_identity(
        &self,
    ) -> Result<EffectTemporalSourceIdentity, EffectTemporalFrameProviderError> {
        Ok(EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([7; 32]))
    }
    fn retained_coverage_bytes(&self) -> usize {
        0
    }
    fn copy_frame(
        &mut self,
        _: EffectTemporalFrameRequest,
        _: &ExecutionCancellationToken,
        _: &mut Vec<[f32; 4]>,
    ) -> Result<(), EffectTemporalFrameProviderError> {
        panic!("NoImage program must never acquire a raw source")
    }
}

impl EffectFloatProcessorFactory for Source {
    fn input_role(&self) -> EffectFloatProcessorInputRole {
        EffectFloatProcessorInputRole::NoImage
    }
    fn alpha_contract(&self) -> EffectAlphaContract {
        EffectAlphaContract::SOURCE_FLOAT
    }
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        EffectFloatProcessorStorage::new(64, 16)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        control.check()?;
        self.0.prepares.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(self.clone()))
    }
}

impl EffectFloatProcessorInstance for Source {
    fn process(
        &mut self,
        frame: &mut EffectFloatFrame,
        params: &serde_json::Value,
        seed: i64,
        _: &mut EffectProcessorControl<'_>,
        _: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        assert_eq!(
            frame.format().alpha(),
            mondrian_core::ColorFrameAlpha::StraightFloat
        );
        let time = params["time"].as_f64().unwrap();
        self.0.values.lock().unwrap().push((time, seed));
        frame.pixels_mut().fill([
            time as f32,
            -0.5,
            2.0,
            params["alpha"].as_f64().unwrap() as f32,
        ]);
        Ok(None)
    }
}

fn program(
    alpha: f32,
    temporal: bool,
    domain: EffectColorDomain,
) -> (PreparedEffectProgram, Arc<Calls>) {
    let calls = Arc::new(Calls::default());
    let key = format!("test.temporal.noimage.{}", mondrian_core::EffectId::new());
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "Temporal NoImage",
            Default::default(),
            EffectColorDomainContract::preserving(domain),
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Nondeterministic,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_custom_float_processor_factory(
            Arc::new(move |_, context| {
                Ok(Some(
                    serde_json::json!({"time":context.time.to_f64(),"alpha":alpha}),
                ))
            }),
            None,
            EffectCachePolicy::Uncacheable,
            Arc::new(Source(calls.clone())),
        ),
    )
    .unwrap();
    let mut nodes =
        vec![
            instantiate_effect_node(mondrian_core::effect_data::EffectType::External(key)).unwrap(),
        ];
    if temporal {
        let key = format!(
            "test.temporal.noimage.blend.{}",
            mondrian_core::EffectId::new()
        );
        let offset = TimelineTime::new(-1, 8).unwrap();
        register_effect_definition(
            EffectDefinition::new(
                &key,
                "Temporal blend",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                temporal_input: EffectTemporalInputExtent {
                    past: EffectTemporalSpan::Finite(TimelineTime::new(1, 8).unwrap()),
                    future: EffectTemporalSpan::None,
                },
                roi_propagation: EffectRoiPropagation::PixelLocal,
                ..EffectExecutionContract::IDENTITY
            })
            .with_graph_builder(Arc::new(move |_, _, graph| {
                graph.append_unary(EffectRenderOp::TemporalFrameBlend {
                    sample_offset: offset,
                    mix: 0.25,
                });
                Ok(())
            })),
        )
        .unwrap();
        nodes.push(
            instantiate_effect_node(mondrian_core::effect_data::EffectType::External(key)).unwrap(),
        );
    }
    (
        PreparedEffectProgram::prepare(&nodes, &[], mondrian_core::WorkingColorSpace::LinearRec709)
            .unwrap(),
        calls,
    )
}

fn request() -> EffectTemporalExecutionRequest {
    let extent = EffectFrameExtent::new(3, 2);
    EffectTemporalExecutionRequest::new(
        7,
        crate::EffectExecutionContinuity::Discontinuous,
        TimelineTime::new(1, 4).unwrap(),
        extent,
        mondrian_core::ImageSampling::UNIT_SQUARE,
        extent.full_frame_roi(),
        ExecutionCancellationToken::new(),
    )
    .with_output_frame_seed(2)
}

#[test]
fn noimage_temporal_values_keep_exact_contexts_and_never_fetch_a_raw_source() {
    let (program, calls) = program(0.5, true, EffectColorDomain::SceneLinearRgb);
    let request = request();
    let mut session = EffectExecutionSession::default();
    let frozen = session
        .prepare_temporal_frame_program(&program, &request, |t| Ok((t.to_f64() * 8.) as i64))
        .unwrap();
    assert!(frozen.source_times().is_empty());
    let execution = frozen.bind_image_domain(&request).unwrap();
    let mut provider = UnreachableSource;
    let output = session.execute_prepared_temporal_f32(&execution, &mut provider).unwrap();
    assert_eq!(output.tile().pixels(), &[[7. / 32., -0.5, 2., 0.5]; 6]);
    let mut seen = calls.values.lock().unwrap().clone();
    seen.sort_by(|a, b| a.0.total_cmp(&b.0));
    assert_eq!(
        seen,
        [(0.125, 1), (0.25, 2)],
        "exact contexts, independent of scheduling order"
    );
    assert_eq!(
        calls.prepares.load(Ordering::SeqCst),
        1,
        "one original bank instance"
    );
    assert_eq!(output.provider_requests(), 0);
}

#[test]
fn noimage_temporal_admission_preserves_budget_cancellation_and_unclipped_alpha() {
    let (program, calls) = program(1.25, true, EffectColorDomain::SceneLinearRgb);
    let request = request();
    let mut session = EffectExecutionSession::default();
    let execution =
        session.prepare_temporal_frame_execution(&program, &request, |_| Ok(2)).unwrap();
    let mut provider = UnreachableSource;
    let mut limited = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_working_bytes: std::mem::size_of::<[f32; 4]>(),
        ..EffectExecutionSessionConfig::default()
    });
    assert!(matches!(
        limited.execute_prepared_temporal_f32(&execution, &mut provider),
        Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded { .. })
    ));
    assert_eq!(calls.prepares.load(Ordering::SeqCst), 0);
    assert!(calls.values.lock().unwrap().is_empty());
    assert!(
        matches!(
            session.execute_prepared_temporal_f32(&execution, &mut provider),
            Err(EffectTemporalExecutionError::FrameContract(_))
        ),
        "Float alpha above one cannot be clipped into Coverage"
    );
    assert_eq!(
        calls.values.lock().unwrap().len(),
        1,
        "no fallback replay after alpha refusal"
    );
    request.cancellation().cancel();
    assert_eq!(
        session.execute_prepared_temporal_f32(&execution, &mut provider).unwrap_err(),
        EffectTemporalExecutionError::Canceled
    );
    assert_eq!(calls.values.lock().unwrap().len(), 1);
}

#[test]
fn noimage_temporal_rejects_non_working_output_before_source_invocation() {
    let (program, calls) = program(0.5, false, EffectColorDomain::Data);
    let mut session = EffectExecutionSession::default();
    assert_eq!(
        session
            .prepare_temporal_frame_execution(&program, &request(), |_| Ok(2))
            .unwrap_err(),
        EffectTemporalExecutionError::ColorDomainUnsupported,
    );
    assert_eq!(calls.prepares.load(Ordering::SeqCst), 0);
    assert!(calls.values.lock().unwrap().is_empty());
}
