use super::*;
use crate::{
    instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    tracking::{motion::MotionRequest, AnalysisSource, PointTrackingFrame, TrackingError},
    CompiledEffectGraph, EffectColorDomain, EffectExecutionModes, EffectExecutionSession,
    EffectExecutionSessionConfig, EffectFloatFrameView, EffectFrameExtent, EffectGpuSpatialPass,
    EffectGpuStage, EffectProcessorControl, EffectValueFormat, EffectWorkingPrecision,
    PreparedEffectProgram,
};
use mondrian_core::{
    AssetId, ColorFrameAlpha, ImageSampling, MediaFileChangeStamp, MediaFileFingerprint,
    MediaFileObjectIdentity, Resolution, SourceSampleTarget, WorkingColorSpace,
};
use serde_json::json;

fn prepare_node(node: &EffectNode) -> Result<PreparedEffectProgram, EffectGraphBuildError> {
    PreparedEffectProgram::prepare(
        std::slice::from_ref(node),
        &[],
        WorkingColorSpace::LinearRec709,
    )
}

fn render(graph: &CompiledEffectGraph, pixels: &[[f32; 4]]) -> Vec<[f32; 4]> {
    let input = EffectFloatFrameView::new(
        EffectFrameExtent::new(17, 17),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        pixels,
    );
    let mut session =
        EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(1024 * 1024));
    let output = session
        .execute_compiled_image_from_frame_f32(
            input,
            graph,
            0,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
    output.image().unwrap().0.pixels().to_vec()
}

fn translated_image(i: usize) -> Result<PointTrackingFrame, TrackingError> {
    let pixels: Vec<_> = (0..160 * 96)
        .map(|n: u32| {
            let x = (n % 160).wrapping_sub(3 * i as u32);
            let y = n / 160;
            let z = x.wrapping_mul(0x9e37_79b9) ^ y.wrapping_mul(0x85eb_ca6b);
            let h = (z ^ (z >> 16)).wrapping_mul(0x7feb_352d) as u8;
            [h, h, h, 255]
        })
        .collect();
    PointTrackingFrame::from_rgba8(160, 96, pixels.as_flattened())
}

#[test]
fn planar_tracker_measured_source_stays_unchanged_and_checks_its_evidence() {
    let mut node = instantiate_effect_node(EffectType::PlanarTracker).unwrap();
    let request = MotionRequest::from_effect(&node).unwrap();
    let times = [TimelineTime::ZERO, TimelineTime::ONE_THIRD];
    let measured = MotionAnalysis::measure::<TrackingError>(
        request,
        &times,
        translated_image,
        || false,
        |_, _| {},
    )
    .unwrap();
    let MotionAnalysis::Planar(tracks) = &measured else {
        panic!("expected surface motion")
    };
    let pose = tracks.pose(1, 0.).unwrap();
    assert!((pose.nodes()[0][0] * 160. - 3.).abs() < 0.02);
    let source = AnalysisSource {
        asset: AssetId::new(),
        video_stream: 3,
        media: MediaFileFingerprint {
            len: Some(250),
            modified_secs: Some(1),
            modified_nanos: Some(2),
            object_identity: Some(MediaFileObjectIdentity::Unix { device: 1, inode: 2 }),
            change_stamp: Some(MediaFileChangeStamp::Unix { seconds: 4, nanoseconds: 0 }),
        },
    };
    let record = MotionRecord::new(
        source,
        [3; 32],
        TimelineTime::ONE,
        Box::new(times.map(SourceSampleTarget::covering)),
        measured,
        ResolvedPictureGeometry::square(Resolution { width: 160, height: 96 }).unwrap(),
    )
    .unwrap();
    record.store_in_effect(&mut node).unwrap();
    assert_eq!(effect_motion(&node).unwrap(), Some(record));
    let graph = prepare_node(&node).unwrap().evaluate(times[1]).unwrap();
    assert!(graph.graph().is_identity());
    assert!(graph.analysis_sources().next().is_none());
    let mut pixels = vec![[2., -1., 3., 0.]; 17 * 17];
    pixels[8 * 17 + 8] = [0., 1., 3., 0.25];
    assert_eq!(render(&graph, &pixels), pixels);

    node.params[MotionAnalysis::KEY]["targets"] = json!([]);
    assert_invalid(&node);
}

fn grid(dx: f32) -> [[f32; 2]; 9] {
    let mut points = std::array::from_fn(|i| [(i % 3) as f32 * 0.5, (i / 3) as f32 * 0.5]);
    points[4][0] += dx / 17.;
    points
}

fn baked_node() -> EffectNode {
    let mut node = instantiate_effect_node(EffectType::PlanarTracker).unwrap();
    node.set_static_value_by_parameter(
        &EffectType::PlanarTracker.parameter_id("mode").unwrap(),
        PropertyValue::Enum("mesh".into()),
    )
    .unwrap();
    let mesh = BakedMesh::new(vec![
        (TimelineTime::ONE_THIRD, grid(1.)),
        (TimelineTime::ONE, grid(3.)),
    ])
    .unwrap();
    mesh.store_in_effect(&mut node).unwrap();
    node
}

#[test]
fn planar_tracker_baked_center_moves_the_actual_image_and_holds_both_endpoints() {
    let node = baked_node();
    let reopened: EffectNode = serde_json::from_slice(&serde_json::to_vec(&node).unwrap()).unwrap();
    assert!(BakedMesh::is_baked(&reopened));
    assert!(MotionRequest::from_effect(&reopened).is_err());
    let program = prepare_node(&reopened).unwrap();
    // Only the interior vertex moves. Keeping just the four corners would bypass.
    let mut pixels = vec![[0.; 4]; 17 * 17];
    let center = 8 * 17 + 8;
    pixels[center] = [2., -0.25, 0.75, 0.5];
    for (tick, shift) in [(0, 1), (1, 1), (2, 2), (3, 3), (4, 3)] {
        let graph = program.evaluate(TimelineTime::new(tick, 3).unwrap()).unwrap();
        assert!(graph.analysis_sources().next().is_none());
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::MotionWarp { grade },
            node_id,
        }] = pipeline.stages()
        else {
            panic!("expected one surface pass at tick {tick}");
        };
        assert_eq!(
            graph.node_execution_modes(*node_id),
            Some(EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32))
        );
        assert_eq!(grade.gpu_points().len(), 9);
        for (&actual, expected) in grade.gpu_points().iter().zip(grid(shift as f32)) {
            for (a, b) in actual.into_iter().zip(expected) {
                assert!((a - b).abs() <= 1e-6, "tick {tick}: {a} vs {b}");
            }
        }
        let out = render(&graph, &pixels);
        // The left half-row stretches from 8.5 to 8.5 + shift pixels.
        // Invert that affine row independently to check the old center too.
        let displacement = 8.5 * shift as f32 / (8.5 + shift as f32);
        let expected_alpha = 0.5 * (1.0 - displacement).max(0.);
        assert!(
            (out[center][3] - expected_alpha).abs() <= 1e-4,
            "tick {tick}: {:?}",
            out[center]
        );
        for (a, b) in out[center + shift].into_iter().zip(pixels[center]) {
            assert!((a - b).abs() <= 1e-4, "tick {tick}: {a} vs {b}");
        }
    }
}

fn assert_invalid(node: &EffectNode) {
    assert!(matches!(prepare_node(node),
        Err(EffectGraphBuildError::InvalidAuthorState { effect_id, .. }) if effect_id == node.id
    ));
}

#[test]
fn planar_tracker_rejects_mixed_records_corruption_and_folds_between_valid_keys() {
    let mut node = baked_node();
    node.params[MotionAnalysis::KEY] = json!({});
    assert_invalid(&node);
    let mut node = baked_node();
    node.params[BakedMesh::KEY]["samples"][0][1] = json!([[0., 0.]]);
    assert_invalid(&node);
    let mut node = baked_node();
    node.params[BakedMesh::KEY]["samples"][1][1] = json!(grid(10.));
    assert_invalid(&node);
    let mut node = baked_node();
    // Both endpoint surfaces are valid, but every vertex hits the same point halfway.
    let reversed = grid(0.).map(|[x, y]| [1. - x, 1. - y]);
    assert!(MotionWarpGrade::surface(reversed.map(|p| p.map(f64::from))).is_ok());
    node.params[BakedMesh::KEY]["samples"][0][1] = json!(grid(0.));
    node.params[BakedMesh::KEY]["samples"][1][1] = json!(reversed);
    assert_invalid(&node);
}
