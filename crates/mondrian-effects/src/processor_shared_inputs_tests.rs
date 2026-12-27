use super::*;

#[path = "processor_deferred_shared_input_tests.rs"]
mod deferred;

#[derive(Debug)]
struct UnpreparedNamed;
impl crate::EffectFloatProcessorFactory for UnpreparedNamed {
    fn occurrence_kind(&self) -> crate::EffectProcessorOccurrenceKind {
        crate::EffectProcessorOccurrenceKind::VideoTransition
    }
    fn input_role(&self) -> EffectFloatProcessorInputRole {
        EffectFloatProcessorInputRole::NamedImages(std::num::NonZeroU16::new(2).unwrap())
    }
    fn requires_input_service(&self) -> bool {
        true
    }
    fn alpha_contract(&self) -> crate::EffectAlphaContract {
        crate::EffectAlphaContract::NATIVE_FLOAT
    }
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn storage(
        &self,
        _: crate::EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<crate::EffectFloatProcessorStorage> {
        crate::EffectFloatProcessorStorage::new(std::mem::size_of::<crate::EffectFloatFrame>(), 0)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        _: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn crate::EffectFloatProcessorInstance>> {
        panic!("shared dependency bytes must refuse before allocating a nested named owner")
    }
}

struct UnreadSource;
impl EffectProcessorInputService for UnreadSource {
    fn prepare_input(
        &mut self,
        _: &crate::CompiledEffectStageBinding,
        _: EffectProcessorInputRequest,
        _: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        panic!("nested resource refusal precedes source preparation")
    }
}

#[test]
fn retained_shared_values_reduce_both_admission_and_nested_execution_grants() {
    let extent = crate::EffectFrameExtent::new(4096, 1);
    let format = crate::temporal_execution::temporal_coverage_format();
    let image = EffectProcessorInputImage {
        support: crate::EffectProcessorInputSupport::Raster,
        time: mondrian_core::TimelineTime::ZERO,
        extent,
        sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
        format,
        roi: extent.full_frame_roi(),
        origin: [0, 0],
    };
    let tile = EffectFrameTileF32::new_with_format(
        image.time,
        extent,
        image.sampling,
        image.roi,
        0,
        format,
        vec![[0.0, 0.0, 0.0, 1.0]; extent.width() as usize],
    )
    .unwrap();
    let mut values = SharedInputs::new(&EffectProcessorControl::uncancelled());
    values.pixel_bytes = tile.retained_bytes() + EffectFrameTileF32::backing_owner_bytes();
    values.entries.push(Entry {
        source: EffectProcessorSharedInput::Common,
        image,
        value: Some(tile),
    });
    let cached = values.retained_bytes();
    let source = [[0.25, -2.0, 4.0, 1.0]];
    let active = std::mem::size_of_val(&source);
    let total = active + cached;
    let mut bank = FloatProcessorResidency { shared_inputs: Some(values), ..Default::default() };
    let graph = crate::PreparedEffectProgram::prepare(
        &[],
        &[],
        mondrian_core::WorkingColorSpace::LinearRec709,
    )
    .unwrap()
    .evaluate(mondrian_core::TimelineTime::ZERO)
    .unwrap();
    fn resource(
        bank: &mut FloatProcessorResidency,
        active: usize,
        total: usize,
    ) -> EffectProcessorResources<'_> {
        EffectProcessorResources {
            bank,
            binary_parameters: None,
            gpu_frontier_storage: None,
            retention_limits: (0, 0),
            active_bytes: active,
            available_bytes: total,
            peak_bytes: 0,
            refused: None,
            returned_image_bytes: None,
            active_reusable_backing: 0,
            reusable_backing_grant: 0,
            reclaim_active_backing: None,
            parallelism: std::num::NonZeroUsize::MIN,
            // This parent loan began before the dependency was published.
            shared_input_base_bytes: 0,
        }
    }
    {
        let mut resources = resource(&mut bank, active, total);
        let refusal = resources.acquire_transient(1).unwrap_err();
        assert_eq!((refusal.required_bytes, refusal.available_bytes), (1, 0));
        let result = resources.execute_compiled_input_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(1, 1),
                format,
                image.sampling,
                &source,
            ),
            &graph,
            0,
            0,
            &mut EffectProcessorControl::uncancelled(),
        );
        assert!(
            matches!(
                result,
                Err(crate::EffectFloatExecutionError::WorkingSetBudgetExceeded { .. })
            ),
            "nested execution must not borrow pixels already owned by a shared value: {result:?}"
        );
    }
    {
        let mut resources = resource(&mut bank, active, total);
        let binding = crate::CustomEffectProcessorBinding::bind_named_float_factory(
            Arc::new(UnpreparedNamed),
            mondrian_core::VideoTransitionId::new().into(),
            EffectProcessorInputClock::Sequence,
            None,
        )
        .unwrap();
        let output = crate::EffectFloatFrame::from_pixels(
            crate::EffectFrameExtent::new(1, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightFloat,
            ),
            image.sampling,
            vec![[0.0; 4]],
        )
        .unwrap();
        let result = EffectProcessorControl::uncancelled().with_borrowed_input_service(
            &mut UnreadSource,
            |control| {
                resources.execute_named_processor_f32_owned(
                    output,
                    &binding,
                    "nested shared budget",
                    &serde_json::json!({}),
                    0,
                    0,
                    control,
                )
            },
        );
        assert!(
            matches!(
                result,
                Err(crate::EffectFloatExecutionError::CustomProcessor(
                    crate::EffectExecutionError::CustomProcessorBudgetExceeded {
                        required_bytes,
                        budget_bytes: 0,
                        ..
                    }
                )) if required_bytes > 0
            ),
            "named execution must preserve the enclosing dependency grant: {result:?}"
        );
    }
    bank.shared_inputs = None;
    assert!(
        resource(&mut bank, active, total).acquire_transient(cached).is_ok(),
        "retiring the owning call restores the complete actual allocation grant"
    );
}
