//! Actual normal-Product General -> original public Renderer image publication.
//! This exercises Clip-layer execution, not authored nonempty NLE connections.
use super::{app_host, fixture, producer_source};
use mondrian_core::WorkingRgbaF32Frame;
use mondrian_core::{
    automation::PropertyValue, ColorEngine, ColorFrameAlpha, ImageSampling, WorkingColorSpace,
};
use mondrian_effects::*;
use mondrian_renderer::{
    composite_timeline_elements_color_frame_with_diagnostics, CpuColorFrame,
    TimelineCompositeElement, TimelineCompositeOptions, TimelineCompositeScratch,
    TimelineEffectColorRuntime, TimelineMediaLayer,
};

pub(super) fn run() {
    let (helper, inspection, plugin, _) = fixture::selected(super::describe_public);
    let kind = app_host::openfx_effect::register_selected_openfx_version(
        &helper,
        &inspection,
        &plugin,
        app_host::openfx_host::OpenFxContext::General,
    )
    .unwrap();
    let sampling = ImageSampling::UNIT_SQUARE;
    let extent = EffectFrameExtent::new(4, 3);
    // The direct NoImage reference requires a declared SourceFloat output,
    // independently of the Renderer viewport's StraightCoverage input.
    let format = producer_source::format();
    let engine = ColorEngine::mondrian_standard();
    for value in [0.25, -0.25] {
        let mut author = instantiate_effect_node(kind.clone()).unwrap();
        let parameter = author
            .properties
            .iter()
            .find(|(_, property)| matches!(property.static_value(), PropertyValue::Double(_)))
            .unwrap()
            .1
            .descriptor
            .parameter_id()
            .clone();
        author
            .set_static_value_by_parameter(&parameter, PropertyValue::Double(value))
            .unwrap();
        let saved = serde_json::to_value(&author).unwrap();
        let graph = producer_source::prepare(&author, sampling)
            .evaluate(producer_source::at(2.25))
            .unwrap();
        assert!(!graph.requires_source_image());
        assert!(graph.has_image_output_processors());
        let producer = graph
            .graph()
            .nodes
            .iter()
            .find(|node| matches!(node.kind, EffectGraphNodeKind::CustomSource { .. }))
            .unwrap()
            .id;
        // Existing per-processor complete action is an independent reference
        // before the compositor boundary. Both actual native owners are cold;
        // the calibration Render counter must therefore be one in each route.
        let mut reference =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(64 * 1024 * 1024));
        let image = reference
            .produce_processor_image_f32(
                &graph,
                producer,
                None,
                extent,
                format,
                sampling,
                37,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        reference.retire_processor_resources();
        if let Some((pixels, _)) = image.image() {
            assert_eq!(pixels.pixels()[0][0], 1., "one reference native Render");
        }
        let input = CpuColorFrame::working(WorkingRgbaF32Frame {
            width: extent.width(),
            height: extent.height(),
            sampling,
            alpha: ColorFrameAlpha::StraightCoverage,
            color_space: WorkingColorSpace::LinearRec709,
            data: vec![[0.; 4]; (extent.width() * extent.height()) as usize],
        });
        let input_saved = input.rgba_f32().data.clone();
        let layer = TimelineCompositeElement::Media(TimelineMediaLayer {
            frame: &input,
            opacity: 1.,
            blend_mode: mondrian_core::types::BlendMode::Normal,
            transform: [1., 0., 1., 0., 1., 0.],
            effect_graph: graph,
            frame_seed: 37,
            processor_input_plan: None,
        });
        let output = composite_timeline_elements_color_frame_with_diagnostics(
            extent.width(),
            extent.height(),
            &[layer],
            TimelineCompositeOptions::default(),
            TimelineEffectColorRuntime::new(&engine, WorkingColorSpace::LinearRec709, sampling),
            &mut TimelineCompositeScratch::default(),
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        let actual = output.frame.rgba_f32();
        assert_eq!(
            actual.alpha,
            if image.image().is_some() {
                image.layout().format().alpha()
            } else {
                ColorFrameAlpha::StraightCoverage
            }
        );
        let bounds = image.layout().support().unwrap().raster_bounds().unwrap();
        for (i, actual) in actual.data.iter().enumerate() {
            let [x, y] = [
                (i % extent.width() as usize) as i64 - 1,
                (i / extent.width() as usize) as i64,
            ];
            let expected = if let (Some([left, top, right, bottom]), Some((frame, origin))) =
                (bounds, image.image())
            {
                if x >= left && y >= top && x < right && y < bottom {
                    frame.pixels()[(y - i64::from(origin[1])) as usize * frame.width() as usize
                        + (x - i64::from(origin[0])) as usize]
                } else {
                    [0.; 4]
                }
            } else {
                [0.; 4]
            };
            assert_eq!(
                *actual, expected,
                "actual native publication at source ({x},{y})"
            );
        }
        if value > 0. {
            assert_eq!(
                actual.data[0][0], 1.,
                "expanded negative Source x is visible after placement"
            );
            assert_eq!(
                actual.data[0][3], 1.5,
                "Float alpha is not clamped during integer placement"
            );
        } else {
            assert!(actual.data.iter().all(|pixel| *pixel == [0.; 4]));
        }
        assert_eq!(input.rgba_f32().data, input_saved);
        assert_eq!(serde_json::to_value(&author).unwrap(), saved);
        assert!(!effect_extension_runtime_status(&kind.key()).unwrap().disabled);
    }
}
