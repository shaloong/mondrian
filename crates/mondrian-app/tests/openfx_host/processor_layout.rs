//! Actual allocated-image queries through the compiler and original Core bank.
use super::{app_host, fixture, output_domain};
use app_host::openfx_host::OpenFxContext;
use mondrian_core::{
    ColorFrameAlpha, ImageSampling, SampleAspectRatio, TimelineTime, TimelineTimeRange,
    WorkingColorSpace,
};
use mondrian_effects::*;

fn selected() -> (EffectNode, EffectExecutionSession) {
    let (helper, inspection, plugin, _) = fixture::selected(super::describe_public);
    let kind = app_host::openfx_effect::register_selected_openfx_version(
        &helper,
        &inspection,
        &plugin,
        OpenFxContext::General,
    )
    .unwrap();
    let author = instantiate_effect_node(kind).unwrap();
    let bank = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 1,
        max_processor_bytes: 64 * 1024 * 1024,
        ..EffectExecutionSessionConfig::uncached(512 * 1024 * 1024)
    });
    (author, bank)
}

fn prepare(author: &mut EffectNode, value: f64) -> PreparedEffectProgram {
    let parameter = author.properties.iter().next().unwrap().1.descriptor.parameter_id().clone();
    author
        .set_static_value_by_parameter(
            &parameter,
            mondrian_core::automation::PropertyValue::Double(value),
        )
        .unwrap();
    let context = EffectFrameContext::new(
        fixture::RATE,
        EffectProjectGeometry::new(4, 3, SampleAspectRatio::SQUARE).unwrap(),
        TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::new(9, 24).unwrap()).unwrap(),
    )
    .unwrap();
    PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        std::slice::from_ref(author),
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        context,
        &LutPreparationCache::uncached(),
    )
    .unwrap()
}

fn source(compiled: &CompiledEffectGraph) -> EffectGraphNodeId {
    compiled
        .graph()
        .nodes
        .iter()
        .find(|node| matches!(node.kind, EffectGraphNodeKind::CustomSource { .. }))
        .unwrap()
        .id
}
fn format() -> EffectValueFormat {
    EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightFloat,
    )
}

pub(super) fn repeated() {
    let (mut author, mut bank) = selected();
    let mut native_owner = None;
    let mut serial = 0;
    let mut renders = 0.;
    let mut changes = None;
    let mut retained = None;
    for (value, sampling, raster, alpha) in [
        (
            0.25,
            ImageSampling::UNIT_SQUARE,
            Some((EffectFrameExtent::new(12, 6), [-2, -1])),
            ColorFrameAlpha::PremultipliedFloat,
        ),
        (
            0.25,
            output_domain::sampling(false),
            Some((EffectFrameExtent::new(6, 6), [-1, -1])),
            ColorFrameAlpha::PremultipliedFloat,
        ),
        (
            0.25,
            output_domain::sampling(true),
            Some((EffectFrameExtent::new(4, 3), [-1, 1])),
            ColorFrameAlpha::PremultipliedFloat,
        ),
        (
            0.75,
            ImageSampling::UNIT_SQUARE,
            Some((EffectFrameExtent::new(16, 6), [-4, -2])),
            ColorFrameAlpha::Opaque,
        ),
        (
            0.125,
            ImageSampling::UNIT_SQUARE,
            Some((EffectFrameExtent::new(2, 1), [0, 2])),
            ColorFrameAlpha::PremultipliedFloat,
        ),
        (
            0.125,
            output_domain::sampling(true),
            Some((EffectFrameExtent::new(1, 1), [0, 2])),
            ColorFrameAlpha::PremultipliedFloat,
        ),
        (
            -0.25,
            ImageSampling::UNIT_SQUARE,
            None,
            ColorFrameAlpha::PremultipliedFloat,
        ),
        (
            0.25,
            ImageSampling::UNIT_SQUARE,
            Some((EffectFrameExtent::new(12, 6), [-2, -1])),
            ColorFrameAlpha::PremultipliedFloat,
        ),
    ] {
        let program = prepare(&mut author, value);
        let saved_author = serde_json::to_value(&author).unwrap();
        let graph = program
            .evaluate_with_session(TimelineTime::new(3, 32).unwrap(), &mut bank)
            .unwrap();
        let mut control = EffectProcessorControl::uncancelled();
        let mut queried = None;
        for _ in 0..2 {
            let layout = bank
                .query_processor_image_layout_f32(
                    &graph,
                    source(&graph),
                    None,
                    EffectFrameExtent::new(4, 3),
                    format(),
                    sampling,
                    0,
                    &mut control,
                )
                .unwrap();
            assert_eq!(layout.raster(), raster);
            assert_eq!(layout.format(), format().with_alpha(alpha));
            assert_eq!(layout.sampling(), sampling);
            let support = layout.support().expect("native support is an actual producer fact");
            let continuous = match value {
                0.125 => [0.125, 1e-300, 1.875, 1e-200],
                0.25 => [-2., -2., 10., 4.],
                0.75 => [-4., -1., 12., 5.],
                _ if value < 0. => [0.5, 0.5, 0.5, 1.5],
                _ => panic!("no independent support oracle for fixture value"),
            };
            assert_eq!(
                support.continuous_region().map(f64::to_bits),
                continuous.map(f64::to_bits)
            );
            assert_eq!(
                support.raster_reference(),
                [0, 3],
                "entering viewport basis, not returned allocation height"
            );
            let pixels = raster.map_or([0; 4], |(extent, [x, y])| {
                [
                    i64::from(x),
                    3 - i64::from(y) - i64::from(extent.height()),
                    i64::from(x) + i64::from(extent.width()),
                    3 - i64::from(y),
                ]
            });
            assert_eq!(support.pixel_region(), pixels);
            assert_eq!(support.is_empty(), raster.is_none());
            if value == 0.125 {
                assert_eq!(
                    3. - continuous[1],
                    3. - continuous[3],
                    "normalizing to raster doubles would erase support"
                );
                assert!(!support.is_empty());
            }

            assert_eq!(
                layout.pixel_bytes(),
                raster.map_or(0, |(extent, _)| extent.width() as usize
                    * extent.height() as usize
                    * std::mem::size_of::<[f32; 4]>())
            );
            let feedback = control.take_feedback().unwrap();
            assert_eq!(feedback.iter().count(), 1);
            let receipt = feedback.iter().next().unwrap();
            assert_eq!(receipt.occurrence_id(), author.id.into());
            let owner = (
                receipt.feedback.owner,
                receipt.feedback.snapshot.native_owner(),
            );
            assert_eq!(*native_owner.get_or_insert(owner), owner);
            assert_eq!(receipt.feedback.snapshot.invocation(), serial + 1);
            serial += 1;
            assert_eq!(bank.diagnostics().processor_instances, 1);
            queried = Some(layout);
        }
        let complete = bank
            .produce_processor_image_f32(
                &graph,
                source(&graph),
                None,
                EffectFrameExtent::new(4, 3),
                format(),
                sampling,
                0,
                &mut control,
            )
            .unwrap();
        assert_eq!(complete.layout(), queried.unwrap());
        let full_changes = if let Some((frame, origin)) = complete.image() {
            renders += 1.;
            assert_eq!(Some((frame.extent(), origin)), raster);
            let notifications = frame.pixels()[0][1];
            let expected_alpha = if alpha == ColorFrameAlpha::Opaque {
                1.
            } else {
                1.5
            };
            for pixel in frame.pixels() {
                assert_eq!(
                    pixel.map(f32::to_bits),
                    [renders, notifications, -2., expected_alpha].map(f32::to_bits)
                );
            }
            Some(notifications)
        } else {
            assert!(raster.is_none());
            assert_eq!(complete.retained_bytes(), 0);
            None
        };
        let feedback = control.take_feedback().unwrap();
        assert_eq!(feedback.iter().count(), 1);
        let receipt = feedback.iter().next().unwrap();
        assert_eq!(
            (
                receipt.feedback.owner,
                receipt.feedback.snapshot.native_owner()
            ),
            native_owner.unwrap()
        );
        assert_eq!(receipt.feedback.snapshot.invocation(), serial + 1);
        serial += 1;
        if retained.is_none() && complete.image().is_some() {
            retained = Some(complete);
        }
        if let Some((allocation, origin)) = raster {
            let output = bank
                .generate_compiled_rgba_f32(
                    EffectFrameExtent::new(4, 3),
                    format(),
                    sampling,
                    &graph,
                    0,
                    &mut control,
                )
                .unwrap();
            renders += 1.;
            let expected_alpha = if alpha == ColorFrameAlpha::Opaque {
                1.
            } else {
                1.5
            };
            // The legacy action renders a fixed viewport. The independent
            // allocation table above can cover only part of that viewport at
            // reduced scale; transparent exterior is not another Render.
            let covered = |index: usize| {
                let x = (index % output.width() as usize) as i64;
                let y = (index / output.width() as usize) as i64;
                x >= i64::from(origin[0])
                    && x < i64::from(origin[0]) + i64::from(allocation.width())
                    && y >= i64::from(origin[1])
                    && y < i64::from(origin[1]) + i64::from(allocation.height())
            };
            let actual_changes = output
                .pixels()
                .iter()
                .enumerate()
                .find(|(index, _)| covered(*index))
                .expect("fixture support intersects viewport")
                .1[1];
            assert_eq!(
                Some(actual_changes),
                full_changes,
                "full output and viewport do not replay parameter changes"
            );
            for (index, pixel) in output.pixels().iter().enumerate() {
                let expected = if covered(index) {
                    [renders, actual_changes, -2., expected_alpha]
                } else {
                    [0.; 4]
                };
                assert_eq!(
                    pixel.map(f32::to_bits),
                    expected.map(f32::to_bits),
                    "query/viewport pixels: value={value}, sampling={sampling:?}, index={index}"
                );
            }
            if let Some((last_value, last_changes)) = changes
                && value == last_value
            {
                assert_eq!(
                    actual_changes, last_changes,
                    "metadata query must not replay authored parameter changes"
                );
            }
            changes = Some((value, actual_changes));
            assert_eq!(output.extent(), EffectFrameExtent::new(4, 3));
            let feedback = control.take_feedback().unwrap();
            let receipt = feedback.iter().next().unwrap();
            assert_eq!(
                (
                    receipt.feedback.owner,
                    receipt.feedback.snapshot.native_owner()
                ),
                native_owner.unwrap()
            );
            assert_eq!(receipt.feedback.snapshot.invocation(), serial + 1);
            serial += 1;
        }
        assert_eq!(serde_json::to_value(&author).unwrap(), saved_author);
    }
    bank.retire_processor_resources();
    assert_eq!(bank.diagnostics().processor_instances, 0);
    let retained = retained.unwrap();
    let (frame, origin) = retained.image().unwrap();
    assert_eq!(
        (frame.extent(), origin),
        (EffectFrameExtent::new(12, 6), [-2, -1])
    );
    assert!(
        frame.pixels().iter().all(|pixel| pixel[0] == 1. && pixel[2..] == [-2., 1.5]),
        "returned pixels outlive later calls and native retirement"
    );
}

pub(super) fn cancel(produce: bool) {
    let signal =
        std::path::PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_QUERY_SIGNAL").unwrap());
    assert!(!signal.exists());
    let (mut author, mut bank) = selected();
    let program = prepare(&mut author, 3.);
    let graph = program
        .evaluate_with_session(TimelineTime::new(3, 32).unwrap(), &mut bank)
        .unwrap();
    let mut checkpoint = || signal.is_file().then_some(EffectProcessorStopReason::Canceled);
    let mut control = EffectProcessorControl::new(&mut checkpoint);
    let result = if produce {
        bank.produce_processor_image_f32(
            &graph,
            source(&graph),
            None,
            EffectFrameExtent::new(4, 3),
            format(),
            ImageSampling::UNIT_SQUARE,
            0,
            &mut control,
        )
        .map(|image| image.layout())
    } else {
        bank.query_processor_image_layout_f32(
            &graph,
            source(&graph),
            None,
            EffectFrameExtent::new(4, 3),
            format(),
            ImageSampling::UNIT_SQUARE,
            0,
            &mut control,
        )
    };
    assert!(
        signal.is_file(),
        "actual plugin metadata action must enter before cancellation"
    );
    assert!(
        matches!(
            result,
            Err(EffectFloatExecutionError::Stopped { reason: EffectProcessorStopReason::Canceled })
        ),
        "original bank stop: {result:?}"
    );
    assert_eq!(
        control.stop_reason(),
        Some(EffectProcessorStopReason::Canceled)
    );
    assert_eq!(bank.diagnostics().processor_instances, 0);
    assert!(control.take_feedback().unwrap().is_empty());
    assert!(!effect_extension_runtime_status(&author.effect_type.key()).unwrap().disabled);
}
