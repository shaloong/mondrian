//! End-to-end replay of measurements made from real scene-linear samples.
use crate::{
    apply_compiled_effect_graph_rgba_f32, instantiate_effect_node,
    lower_effect_graph_to_gpu_pipeline,
    tracking::{
        motion::{effect_motion, MotionAnalysis, MotionPayload, MotionRecord, MotionRequest},
        AnalysisSource, PointTrackingFrame, TrackingError,
    },
    CompiledEffectGraph, EffectColorDomain, EffectFloatFrameView, EffectFrameContext,
    EffectFrameExtent, EffectGpuSpatialPass, EffectGpuStage, EffectGraphBuildError, EffectNode,
    EffectProjectGeometry, EffectType, EffectValueFormat, EffectWorkingPrecision,
    LutPreparationCache, PreparedEffectProgram,
};
use mondrian_core::{
    automation::Keyframe, AssetId, ColorFrameAlpha, ImageSampling, MediaFileChangeStamp,
    MediaFileFingerprint, MediaFileObjectIdentity, PictureOrientation, PictureStreamMetadata,
    PropertyValue, Rational, Resolution, ResolvedPictureGeometry, SampleAspectRatio,
    SourceSampleTarget, TimelineTime, TimelineTimeRange, WorkingColorSpace,
};
use std::sync::Arc;

const EXTENT: EffectFrameExtent = EffectFrameExtent::new(160, 80);
const SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec709;

fn time(i: i64) -> TimelineTime {
    TimelineTime::new(i, 10).unwrap()
}

fn set(node: &mut EffectNode, name: &str, value: PropertyValue) {
    let id = EffectType::AutoReframe.parameter_id(name).unwrap();
    node.set_static_value_by_parameter(&id, value).unwrap();
}

fn measure(
    count: usize,
    orientation: PictureOrientation,
    sar: u32,
    pixel: impl Fn(usize, i32, i32) -> [f32; 4],
) -> (EffectNode, MotionRecord) {
    let mut node = instantiate_effect_node(EffectType::AutoReframe).unwrap();
    set(
        &mut node,
        "reference_frame",
        PropertyValue::Int((count / 2) as i64),
    );
    set(&mut node, "max_zoom", PropertyValue::Float(100.));
    let times: Vec<_> = (0..count as i64).map(time).collect();
    let tracks = MotionAnalysis::measure::<TrackingError>(
        MotionRequest::from_effect(&node).unwrap(),
        &times,
        |i| {
            let pixels: Vec<_> = (0..160 * 80).map(|p| pixel(i, p % 160, p / 160)).collect();
            PointTrackingFrame::from_rgba_f32(160, 80, pixels.as_flattened())
        },
        || false,
        |_, _| {},
    )
    .unwrap();
    let source = AnalysisSource {
        asset: AssetId::new(),
        video_stream: 0,
        media: MediaFileFingerprint {
            len: Some(180),
            modified_secs: Some(1),
            modified_nanos: Some(2),
            object_identity: Some(MediaFileObjectIdentity::Unix { device: 1, inode: 2 }),
            change_stamp: Some(MediaFileChangeStamp::Unix { seconds: 4, nanoseconds: 0 }),
        },
    };
    // The analysis proxy is smaller than the authoritative picture.
    let picture = ResolvedPictureGeometry::resolve(
        Resolution { width: 1600, height: 800 },
        PictureStreamMetadata {
            orientation,
            sample_aspect_ratio: SampleAspectRatio::new(sar, 1),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    let record = MotionRecord::new(
        source,
        [7; 32],
        time(count as i64),
        times.into_iter().map(SourceSampleTarget::covering).collect(),
        tracks,
        picture,
    )
    .unwrap();
    record.store_in_effect(&mut node).unwrap();
    let reopened = serde_json::from_slice(&serde_json::to_vec(&node).unwrap()).unwrap();
    assert_eq!(effect_motion(&reopened).unwrap().as_ref(), Some(&record));
    (reopened, record)
}

fn prepare(node: &EffectNode, record: &MotionRecord) -> PreparedEffectProgram {
    // The sequence's physical aspect is 3:2, even though its grid is square.
    let project =
        EffectProjectGeometry::new(120, 120, SampleAspectRatio::new(3, 2).unwrap()).unwrap();
    let context = EffectFrameContext::new(
        Rational::new(10, 1),
        project,
        TimelineTimeRange::new(TimelineTime::ZERO, record.end()).unwrap(),
    )
    .unwrap();
    PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        std::slice::from_ref(node),
        &[],
        &[],
        &[],
        SPACE,
        context,
        &LutPreparationCache::uncached(),
    )
    .unwrap()
}

fn graph(
    program: &PreparedEffectProgram,
    record: &MotionRecord,
    at: TimelineTime,
) -> Arc<CompiledEffectGraph> {
    let graph = program.evaluate(at).unwrap();
    assert_eq!(
        graph.analysis_sources().collect::<Vec<_>>(),
        [record.source()]
    );
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [EffectGpuStage::Spatial {
        pass: EffectGpuSpatialPass::MotionWarp { grade }, ..
    }] = pipeline.stages()
    else {
        panic!("expected one dedicated motion pass");
    };
    // The source geometry was applied when the crop was evaluated. Binding
    // a proxy with non-square samples must not apply that transform again.
    let proxy = ImageSampling::new(
        SampleAspectRatio::new(3, 2).unwrap(),
        [Rational::new(1, 2), Rational::new(2, 3)],
    )
    .unwrap();
    assert!(!pipeline.requires_image_sampling());
    assert_eq!(
        pipeline.with_image_sampling(proxy).stages(),
        pipeline.stages()
    );
    assert_eq!(grade.source(), Some(record.source()));
    assert_eq!(grade.gpu_controls(EXTENT)[0], [2., 0., 0., 0.]);
    graph
}

fn render(graph: &CompiledEffectGraph, pixel: impl Fn(i32, i32) -> [f32; 4]) -> Vec<[f32; 4]> {
    let input: Vec<_> = (0..160 * 80).map(|p| pixel(p % 160, p / 160)).collect();
    let frame = EffectFloatFrameView::new(
        EXTENT,
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        &input,
    );
    apply_compiled_effect_graph_rgba_f32(frame, graph, 0).unwrap().pixels().to_vec()
}

// In a source-coordinate ramp, both sample origin and scale can be measured
// independently of the grade's internal mapping and uniform layout.
fn center_and_step(graph: &CompiledEffectGraph) -> [f32; 3] {
    let out = render(graph, |x, y| [x as f32 + 0.5, y as f32 + 0.5, 1., 1.]);
    let a = out[39 * 160 + 79];
    let b = out[40 * 160 + 80];
    assert_eq!([a[3], b[3]], [1.; 2]);
    [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5, b[0] - a[0]]
}

#[test]
fn auto_reframe_replays_a_rotated_anamorphic_picture_at_each_physical_aspect() {
    let (mut node, record) = measure(1, PictureOrientation::RotateClockwise90, 2, |_, x, y| {
        if (x - 25).abs() < 5 && (y - 50).abs() < 6 {
            [2., 0.1, 0., 1.]
        } else {
            [0., 0., 0., 1.]
        }
    });
    set(&mut node, "custom_ratio", PropertyValue::Float(2.4));
    for (aspect, ratio) in [
        ("sequence", 1.5),
        ("square", 1.),
        ("portrait_4_5", 0.8),
        ("portrait_9_16", 9. / 16.),
        ("landscape_16_9", 16. / 9.),
        ("custom", 2.4),
    ] {
        set(&mut node, "aspect", PropertyValue::Enum(aspect.into()));
        let compiled = graph(&prepare(&node, &record), &record, time(0));
        // A 90-degree turn maps the 80 rows to physical width. Each encoded
        // column contributes two units of height. The window stays centered.
        let width = 80. / (2. * ratio);
        let [x, y, step] = center_and_step(&compiled);
        assert!(
            (x - 25.5_f32.max(width * 0.5)).abs() < 1e-4,
            "{aspect} at {x}"
        );
        assert!((y - 40.).abs() < 1e-4 && (step - 1.).abs() < 1e-4);
        let visible = [2., -0.125, 0.5, 0.25];
        let out = render(&compiled, |_, _| visible);
        for (i, row) in out.chunks_exact(160).enumerate() {
            for (j, pixel) in row.iter().enumerate() {
                let offset = j as f32 + 0.5 - 80.;
                let inside = (-0.5 * width..0.5 * width).contains(&offset);
                assert_eq!(
                    *pixel,
                    if inside { visible } else { [0.; 4] },
                    "{aspect} ({j},{i})"
                );
            }
        }
    }
}

#[test]
fn auto_reframe_applies_the_cut_on_its_exact_sample_even_when_fully_smoothed() {
    let (mut node, record) = measure(8, PictureOrientation::Identity, 1, |i, x, y| {
        let center = if i < 4 { 20 } else { 140 };
        if (x - center).abs() < 10 && (y - 40).abs() < 20 {
            [0.5; 4]
        } else if i < 4 {
            [0., 0., 0., 1.]
        } else {
            [1.; 4]
        }
    });
    set(
        &mut node,
        "aspect",
        PropertyValue::Enum("portrait_9_16".into()),
    );
    set(&mut node, "smoothing", PropertyValue::Float(100.));
    let program = prepare(&node, &record);
    let at = |t| center_and_step(&graph(&program, &record, t));
    let left = at(time(3));
    assert_eq!(left, at(TimelineTime::new(399, 1000).unwrap()));
    assert!(left[0] < 32. && at(time(4))[0] > 128.);
    assert!(program.evaluate(record.end()).is_err());
}

#[test]
fn auto_reframe_reuses_dark_subject_evidence_and_animates_through_the_last_frame() {
    let (mut node, record) = measure(4, PictureOrientation::Identity, 1, |i, x, y| {
        let center = [58, 69, 60, 65][i];
        if (x - center).abs() < 5 && (y - 50).abs() < 6 {
            [0., 0., 0., 1.]
        } else {
            [1.; 4]
        }
    });
    set(&mut node, "aspect", PropertyValue::Enum("square".into()));
    set(&mut node, "smoothing", PropertyValue::Float(0.));
    let unfiltered = graph(&prepare(&node, &record), &record, time(1));
    assert!((center_and_step(&unfiltered)[0] - 69.5).abs() < 0.01);

    set(&mut node, "smoothing", PropertyValue::Float(100.));
    let tail = TimelineTime::new(7, 20).unwrap();
    for (at, zoom) in [(time(0), 100.), (time(3), 100.), (tail, 125.)] {
        node.properties
            .set_keyframe(
                &EffectType::AutoReframe.property_path("max_zoom"),
                Keyframe::linear(at, PropertyValue::Float(zoom)),
            )
            .unwrap();
    }
    assert_eq!(effect_motion(&node).unwrap().as_ref(), Some(&record));
    let program = prepare(&node, &record);
    let at = |t| center_and_step(&graph(&program, &record, t));
    let smoothed = at(time(1))[0];
    assert!((60.0..66.0).contains(&smoothed), "{smoothed}");
    let [last_x, _, last_step] = at(time(3));
    let [tail_x, _, tail_step] = at(tail);
    assert!((last_x - tail_x).abs() < 1e-4);
    assert!((last_step - 1.).abs() < 1e-4 && (tail_step - 0.8).abs() < 1e-4);

    set(&mut node, "sensitivity", PropertyValue::Float(55.));
    assert!(effect_motion(&node).unwrap().is_none());
    assert!(matches!(
        PreparedEffectProgram::prepare(&[node], &[], SPACE),
        Err(EffectGraphBuildError::ResourceUnavailable { .. })
    ));
}

#[test]
fn auto_reframe_hidden_brightness_is_inert_and_sampling_preserves_straight_coverage() {
    let (mut node, record) = measure(2, PictureOrientation::Identity, 1, |_, x, y| {
        [x as f32 * 1e8, y as f32 * 1e8, 1e9, 0.]
    });
    set(&mut node, "aspect", PropertyValue::Enum("square".into()));
    set(&mut node, "max_zoom", PropertyValue::Float(300.));
    let center = graph(&prepare(&node, &record), &record, time(1));
    assert_eq!(center_and_step(&center), [80., 40., 1.]);
    let transparent = render(&center, |_, _| [1e7, 0., -1., 0.]);
    assert!(transparent.iter().all(|&p| p == [0.; 4]));

    // An offset subject moves the crop half a pixel, placing a bright hidden
    // sample and a low-coverage visible sample under the same output tap.
    let (mut node, record) = measure(1, PictureOrientation::Identity, 1, |_, x, y| {
        if (x - 58).abs() < 5 && (y - 50).abs() < 6 {
            [0., 0., 0., 1.]
        } else {
            [1.; 4]
        }
    });
    set(&mut node, "aspect", PropertyValue::Enum("square".into()));
    let shifted = graph(&prepare(&node, &record), &record, time(0));
    let out = render(&shifted, |x, _| {
        if x == 58 {
            [4., -0.25, 1.5, 0.125]
        } else {
            [1e7, 0., 1e7, 0.]
        }
    });
    for x in [79, 80] {
        let [r, g, b, a] = out[40 * 160 + x];
        assert_eq!([r, g, b], [4., -0.25, 1.5]);
        assert!((a - 0.0625).abs() < 1e-5);
    }
    assert_eq!(out[40 * 160 + 81], [0.; 4]);
}
