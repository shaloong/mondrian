use super::*;
use crate::{
    apply_compiled_effect_graph_rgba_f32, compile_clip_effect_graph, instantiate_effect_node,
    lower_effect_graph_to_gpu_pipeline, motion_warp_frame_f32,
    tracking::{motion::MotionRequest, AnalysisSource, PointTrackingFrame, TrackingError},
    CompiledEffectGraph, EffectColorDomain, EffectFloatFrameView, EffectFrameExtent,
    EffectGpuSpatialPass, EffectGpuStage, EffectValueFormat, EffectWorkingPrecision,
    PreparedEffectProgram,
};
use mondrian_core::{
    automation::{Keyframe, PropertyHost, PropertyMutation},
    AssetId, ColorFrameAlpha, ImageSampling, MediaFileChangeStamp, MediaFileFingerprint,
    MediaFileObjectIdentity, Resolution, SourceSampleTarget, WorkingColorSpace,
};

const SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec709;
const W: u32 = 128;
const H: u32 = 96;

fn time(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 24).unwrap()
}

// A coherent horizontal pan plus a strip with independent motion. The
// strip distinguishes local motion from a finer grid of the camera model.
fn capture(index: usize) -> Result<PointTrackingFrame, TrackingError> {
    let mut pixels = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H {
        let speed = if y >= 72 { 5 } else { 3 };
        for x in 0..W {
            let u = x.wrapping_sub(index as u32 * speed);
            let mut v = u.wrapping_mul(0x6721_aa95) ^ y.wrapping_mul(0x7147_af75);
            v = (v ^ (v >> 16)).wrapping_mul(0x7feb_352d);
            v = (v ^ (v >> 15)).wrapping_mul(0x846c_a68b);
            let l = ((v ^ (v >> 16)) & 255) as f32 / 255.;
            pixels.extend([l, 0.7 * l, -0.3 * l, 1.]);
        }
    }
    PointTrackingFrame::from_rgba_f32(W, H, &pixels)
}

fn authored() -> (EffectNode, MotionRecord) {
    let times = [time(0), time(1), time(2)];
    let tracks = MotionAnalysis::measure::<TrackingError>(
        MotionRequest::Rolling { detailed: false },
        &times,
        capture,
        || false,
        |_, _| {},
    )
    .unwrap();
    let source = AnalysisSource {
        asset: AssetId::new(),
        video_stream: 1,
        media: MediaFileFingerprint {
            len: Some(512),
            modified_secs: Some(12),
            modified_nanos: Some(40),
            object_identity: Some(MediaFileObjectIdentity::Unix { device: 2, inode: 4 }),
            change_stamp: Some(MediaFileChangeStamp::Unix { seconds: 12, nanoseconds: 40 }),
        },
    };
    let record = MotionRecord::new(
        source,
        [21; 32],
        time(3),
        Box::new(times.map(SourceSampleTarget::covering)),
        tracks,
        ResolvedPictureGeometry::resolve(
            Resolution { width: W, height: H },
            Default::default(),
            None,
            None,
        )
        .unwrap(),
    )
    .unwrap();
    let mut effect = instantiate_effect_node(EffectType::RollingShutterRepair).unwrap();
    record.store_in_effect(&mut effect).unwrap();
    (effect, record)
}

fn set(effect: &mut EffectNode, key: &str, value: PropertyValue) {
    effect
        .set_static_value_by_parameter(&effect.effect_type.parameter_id(key).unwrap(), value)
        .unwrap();
}

fn animate(effect: &mut EffectNode, key: &str, a: f32, b: f32) {
    let id = effect.effect_type.parameter_id(key).unwrap();
    let path = effect
        .properties
        .iter()
        .find(|(_, p)| p.descriptor.parameter_id() == &id)
        .unwrap()
        .0
        .to_owned();
    for (frame, value) in [(0, a), (3, b)] {
        effect
            .apply_property_mutation(PropertyMutation::SetKeyframe {
                path: path.clone(),
                keyframe: Keyframe::linear(time(frame), PropertyValue::Float(value)),
            })
            .unwrap();
    }
}

fn compiled(effect: &EffectNode) -> Arc<CompiledEffectGraph> {
    compile_clip_effect_graph(std::slice::from_ref(effect), &[], time(1), SPACE).unwrap()
}

fn render(graph: &CompiledEffectGraph) -> Vec<[f32; 4]> {
    let pixels = gradient();
    apply_compiled_effect_graph_rgba_f32(
        EffectFloatFrameView::new(
            EffectFrameExtent::new(W, H),
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            ImageSampling::UNIT_SQUARE,
            &pixels,
        ),
        graph,
        0,
    )
    .unwrap()
    .pixels()
    .to_vec()
}

fn gradient() -> Vec<[f32; 4]> {
    (0..W * H).map(|i| [(i % W) as f32, -0.5, 2., 0.5]).collect()
}

fn assert_motion(
    graph: &CompiledEffectGraph,
    record: &MotionRecord,
    sample: TimelineTime,
    settings: RollingSettings,
) -> Vec<[f32; 4]> {
    let MotionAnalysis::Rolling(tracks) = record.tracks() else {
        panic!("rolling observations required")
    };
    let expected = MotionWarpGrade::rolling(tracks.mesh(sample, settings).unwrap().unwrap())
        .unwrap()
        .with_source(record.source());
    let pipeline = lower_effect_graph_to_gpu_pipeline(graph).unwrap();
    let [EffectGpuStage::Spatial {
        pass: EffectGpuSpatialPass::MotionWarp { grade }, ..
    }] = pipeline.stages()
    else {
        panic!("one motion warp stage expected")
    };
    assert_eq!(grade.as_ref(), &expected);
    assert_eq!(grade.source(), Some(record.source()));
    assert!(!grade.is_identity());
    let actual = render(graph);
    let mut reference = gradient();
    assert_ne!(actual, reference);
    motion_warp_frame_f32(&mut reference, EffectFrameExtent::new(W, H), &expected).unwrap();
    assert_eq!(actual, reference);
    actual
}

#[test]
fn rolling_shutter_repair_reopens_and_renders_both_models_in_each_direction() {
    let (mut effect, record) = authored();
    for (key, direction, sign) in [
        ("down", ScanDirection::TopToBottom, -1.),
        ("up", ScanDirection::BottomToTop, 1.),
        ("right", ScanDirection::LeftToRight, 1.),
        ("left", ScanDirection::RightToLeft, -1.),
    ] {
        set(&mut effect, "direction", PropertyValue::Enum(key.into()));
        let mut frames = Vec::new();
        for (value, method) in [
            ("warp", RollingMethod::Warp),
            ("pixel_motion", RollingMethod::PixelMotion),
        ] {
            set(&mut effect, "method", PropertyValue::Enum(value.into()));
            set(&mut effect, "detail", PropertyValue::Float(100.));
            let stored = serde_json::to_vec(&effect).unwrap();
            let reopened: EffectNode = serde_json::from_slice(&stored).unwrap();
            assert_eq!(effect_motion(&reopened).unwrap().as_ref(), Some(&record));
            let graph = compiled(&reopened);
            assert_eq!(
                graph.semantic_fingerprint(),
                compiled(&effect).semantic_fingerprint()
            );
            let pixels = assert_motion(
                &graph,
                &record,
                time(1),
                RollingSettings { method, direction, rate: 50., detail: 100. },
            );
            // At x=95, y=19 the horizontal and vertical scan phases
            // have opposite signs. The pan moves three pixels per frame.
            let offset = pixels[19 * W as usize + 95][0] - 95.;
            assert!(sign * offset > 0.2, "{key} {value} offset {offset}");
            frames.push(pixels);
        }
        assert!(
            (78..90).any(|y| {
                let i = y * W as usize + 100;
                (frames[0][i][0] - frames[1][i][0]).abs() > 0.01
            }),
            "local motion did not affect the moving strip for {key}"
        );
    }
}

#[test]
fn rolling_shutter_repair_prepared_program_animates_rate_and_detail_into_the_last_exposure() {
    let (mut effect, record) = authored();
    set(
        &mut effect,
        "method",
        PropertyValue::Enum("pixel_motion".into()),
    );
    animate(&mut effect, "rate", 0., 96.);
    animate(&mut effect, "detail", 10., 100.);
    let program = PreparedEffectProgram::prepare(&[effect], &[], SPACE).unwrap();
    let start = program.evaluate(time(0)).unwrap();
    assert!(start.graph().is_identity());
    assert_eq!(render(&start), gradient());
    for (when, sample, rate, detail) in [
        (time(1), time(1), 32., 40.),
        (time(2), time(2), 64., 70.),
        // Hold the final measurement. Continue evaluating automation
        // through the remaining half-open clip interval.
        (TimelineTime::new(5, 48).unwrap(), time(2), 80., 85.),
    ] {
        let graph = program.evaluate(when).unwrap();
        assert_motion(
            &graph,
            &record,
            sample,
            RollingSettings {
                method: RollingMethod::PixelMotion,
                rate,
                detail,
                ..Default::default()
            },
        );
    }
    assert!(matches!(
        program.evaluate(time(3)),
        Err(EffectGraphBuildError::InvalidAuthorState { .. })
    ));
}

#[test]
fn rolling_shutter_repair_requires_current_evidence_even_when_the_old_scan_was_zero() {
    let (mut effect, _) = authored();
    set(&mut effect, "rate", PropertyValue::Float(0.));
    assert!(compiled(&effect).graph().is_identity());
    set(&mut effect, "detailed", PropertyValue::Bool(true));
    assert!(effect_motion(&effect).unwrap().is_none());
    let detail = effect.effect_type.parameter_id("detailed").unwrap();
    assert!(matches!(
        compile_clip_effect_graph(std::slice::from_ref(&effect), &[], time(1), SPACE),
        Err(EffectGraphBuildError::ResourceUnavailable {
            effect_id, recovery: EffectResourceRecovery::AuthorEdit, parameter_id, ..
        }) if effect_id == effect.id && parameter_id == detail
    ));
    effect.is_enabled = false;
    assert!(compiled(&effect).graph().is_identity());
}
