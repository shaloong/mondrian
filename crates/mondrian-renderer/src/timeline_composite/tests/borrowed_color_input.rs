use super::*;
use mondrian_effects::{
    EffectAlphaContract, EffectFloatFrame, EffectFloatFrameView, EffectFloatProcessorFactory,
    EffectFloatProcessorInstance, EffectFloatProcessorPreparation, EffectFloatProcessorSizing,
    EffectFloatProcessorStorage, EffectFrameExtent, EffectProcessorControl,
    EffectProcessorFeedback, EffectProcessorInvocationError, EffectProcessorResources,
    EffectValueFormat,
};
use std::sync::atomic::AtomicUsize;

#[derive(Debug)]
struct InputProcessor {
    upstream: Arc<CompiledEffectGraph>,
    calls: Arc<AtomicUsize>,
}

impl EffectFloatProcessorFactory for InputProcessor {
    fn alpha_contract(&self) -> EffectAlphaContract {
        EffectAlphaContract::COVERAGE_OPERATION
    }

    fn feedback_budget_bytes(&self) -> usize {
        0
    }

    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        EffectFloatProcessorStorage::new(128, 128)
    }

    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        control.check()?;
        Ok(Box::new(Self {
            upstream: self.upstream.clone(),
            calls: self.calls.clone(),
        }))
    }
}

impl EffectFloatProcessorInstance for InputProcessor {
    fn process(
        &mut self,
        frame: &mut EffectFloatFrame,
        _: &serde_json::Value,
        seed: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        // Current frame backing is already charged by this invocation. Use
        // only the original bank and inherited converter, with no extra Session.
        *frame = resources
            .execute_compiled_input_f32(frame.view(), &self.upstream, seed, 0, control)
            .map_err(|error| {
                EffectProcessorInvocationError::InputFailed(Box::new(
                    EffectExecutionError::FloatInput { error: Box::new(error) },
                ))
            })?;
        Ok(None)
    }
}

#[test]
fn scene_linear_parent_can_fetch_display_domain_input_through_the_owner_ocio_session() {
    for space in [
        WorkingColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020,
    ] {
        let upstream = Arc::new(
            mondrian_effects::compile_reference_effect_graph_in_domain(
                &EffectRenderPlan {
                    ops: vec![mondrian_effects::EffectRenderOp::ColorAdjust {
                        exposure: 0.5,
                        contrast: 1.0,
                        saturation: 1.0,
                        working_color_space: space,
                    }],
                },
                EffectColorDomainContract::preserving(EffectColorDomain::DisplayEncodedRgb {
                    color_space: mondrian_core::ColorSpace::Rec709,
                }),
            )
            .unwrap(),
        );
        assert!(upstream.domain_plan().requires_conversion());
        let calls = Arc::new(AtomicUsize::new(0));
        let key = format!(
            "test.renderer.borrowed-rgb.{}",
            mondrian_core::EffectId::new()
        );
        register_effect_definition(
            EffectDefinition::new(
                &key,
                "Borrowed RGB input",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                determinism: EffectDeterminism::Nondeterministic,
                roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
                ..EffectExecutionContract::IDENTITY
            })
            .with_custom_float_processor_factory(
                Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                None,
                EffectCachePolicy::Uncacheable,
                Arc::new(InputProcessor { upstream: upstream.clone(), calls: calls.clone() }),
            ),
        )
        .unwrap();
        let graph = PreparedEffectProgram::prepare(
            &[mondrian_effects::instantiate_effect_node(EffectType::External(key)).unwrap()],
            &[],
            space,
        )
        .unwrap()
        .evaluate(mondrian_core::TimelineTime::ZERO)
        .unwrap();
        assert!(
            !graph.domain_plan().requires_conversion(),
            "root-only admission misses this case"
        );
        let pixels = [[0.25, 0.5, 1.5, 1.0], [-0.1, 0.2, 0.75, 0.5]];
        let input = EffectFloatFrameView::new(
            EffectFrameExtent::new(2, 1),
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &pixels,
        );
        let runtime = test_color_runtime(space);
        let mut reference = EffectExecutionSession::default();
        let mut reference_color = crate::RenderCpuColorExecutionSession::default();
        let expected = reference
            .apply_compiled_rgba_f32_with_domain_processor(
                input,
                &upstream,
                0,
                runtime.cache_key(),
                |pixels, transition| {
                    runtime.process_transition(pixels, transition, &mut reference_color)
                },
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert_ne!(
            expected.pixels(),
            input.pixels(),
            "the color/effect work must have an observable result"
        );
        let mut owner = EffectExecutionSession::default();
        let mut color = crate::RenderCpuColorExecutionSession::default();
        let mut control = EffectProcessorControl::uncancelled();
        for adjustment in [false, true] {
            let actual = if adjustment {
                apply_effect_graph_pass_f32(
                    &mut owner,
                    &mut color,
                    input.to_owned().unwrap(),
                    &graph,
                    1.0,
                    mondrian_core::EffectPassBlendPolicy::Mix,
                    0,
                    runtime,
                    &mut control,
                )
            } else {
                apply_effect_graph_f32(
                    &mut owner,
                    &mut color,
                    input,
                    &graph,
                    0,
                    mondrian_effects::IDENTITY_AFFINE,
                    runtime,
                    &mut control,
                )
            }
            .unwrap();
            assert_eq!(actual.pixels(), expected.pixels());
            assert_eq!(actual.format(), expected.format());
            assert_eq!(actual.sampling(), input.sampling());
            assert_eq!(owner.diagnostics().cache_entries, 0);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(input.pixels(), &pixels);
    }
}
