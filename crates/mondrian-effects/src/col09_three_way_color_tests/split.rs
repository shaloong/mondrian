use super::*;

fn preview(node: &EffectNode) -> crate::PreparedEffectProgram {
    crate::PreparedEffectProgram::prepare_for_auxiliary_preview(std::slice::from_ref(node), &[], WS)
        .expect("prepare viewer graph")
}

#[test]
fn split_view_requires_all_controls_and_retains_exact_grading_when_disabled() {
    let settings = [
        ("master_saturation", PropertyValue::Float(13.)),
        ("soften", PropertyValue::Float(2.)),
        ("hue_end_threshold", PropertyValue::Float(70.)),
    ];
    let saved = stage_b_50_bag(&settings);
    let mut complete = fresh(&settings);
    let pixels = stage_b_probe_frame();
    assert_build_invalid(&saved, "split_view");
    let expected = run_frame(&complete, &pixels, 8, 5);
    assert_ne!(pixels, expected);
    let node = &complete;
    let reopened: EffectNode = serde_json::from_slice(&serde_json::to_vec(node).unwrap()).unwrap();
    assert_eq!(&reopened, node);
    let graph = preview(&reopened).evaluate(tt(0)).unwrap();
    assert_eq!(graph.signature_hash(), signature(&complete));
    assert_eq!(run_compiled(&graph, &pixels, 8, 5), expected);

    for key in THREE_WAY_COLOR_PARAMETER_IDS
        .into_iter()
        .chain(THREE_WAY_COLOR_PREVIEW_PARAMETER_IDS)
    {
        assert_build_invalid(&remove_parameter(&complete, key), key);
    }
    for (key, value) in [
        ("split_percent", serde_json::json!({"Float": -0.01})),
        ("split_percent", serde_json::json!({"Float": 100.01})),
        ("split_layout", serde_json::json!({"Enum":"other"})),
        ("split_view", serde_json::json!({"Float":1.0})),
    ] {
        let bad = replace_static(&complete, key, value);
        assert_build_invalid(&bad, key);
        assert!(three_way_color_parameters(&bad, tt(0), WS).is_err());
        assert!(
            crate::PreparedEffectProgram::prepare_for_auxiliary_preview(&[bad], &[], WS).is_err()
        );
    }
    let mut stale = complete.properties.property(&parameter_path("split_percent")).unwrap().clone();
    stale.descriptor.schema.default_value = PropertyValue::Float(30.);
    complete.properties.upsert(stale);
    assert_build_invalid(&complete, "split_percent");
}

#[test]
fn animated_split_rebinds_exact_endpoints_without_changing_the_strict_graph() {
    let mut node = fresh(&[
        ("output_black_level", PropertyValue::Float(64.)),
        ("split_view", PropertyValue::Bool(true)),
    ]);
    for (frame, value) in [(0, 0.), (10, 100.)] {
        node.properties
            .set_keyframe(
                &parameter_path("split_percent"),
                Keyframe::linear(tt(frame), PropertyValue::Float(value)),
            )
            .unwrap();
    }
    let reopened: EffectNode = serde_json::from_slice(&serde_json::to_vec(&node).unwrap()).unwrap();
    assert_eq!(reopened, node);
    let viewer = preview(&reopened);
    let original = [[0.2, 0.3, 0.4, 0.4]; 5];
    let graded = run_frame(&node, &original, 5, 1);
    assert_ne!(graded, original);
    let strict = signature(&node);
    for frame in [0, 2, 5, 10, 0] {
        let time = tt(frame);
        let graph = viewer.evaluate(time).unwrap();
        assert_eq!(graph.graph().is_identity(), frame == 0);
        assert_eq!(signature_at(&node, time), strict);
        assert_eq!(run_frame_at(&node, &original, 5, 1, time), graded);
        assert_eq!(graph.signature_hash() == strict, frame == 10);
        let output = run_compiled(&graph, &original, 5, 1);
        for (i, pixel) in output.iter().enumerate() {
            let fraction = (frame as f32 * 0.5 - i as f32).clamp(0., 1.);
            for c in 0..3 {
                let expected = original[i][c] + fraction * (graded[i][c] - original[i][c]);
                assert!((pixel[c] - expected).abs() < 1e-6);
            }
            assert_eq!(pixel[3], original[i][3]);
        }
    }
    assert_ne!(
        viewer.evaluate(tt(2)).unwrap().signature_hash(),
        viewer.evaluate(tt(5)).unwrap().signature_hash()
    );
}

#[test]
fn split_view_uses_raster_coverage_after_the_complete_neighbourhood_mask() {
    let mut identities = Vec::new();
    for layout in ["vertical", "horizontal"] {
        let node = fresh(&[
            ("output_black_level", PropertyValue::Float(41.)),
            ("hue_end_threshold", PropertyValue::Float(65.)),
            ("soften", PropertyValue::Float(2.)),
            ("edge_thinning", PropertyValue::Float(-30.)),
            ("split_view", PropertyValue::Bool(true)),
            ("split_layout", enum_value(layout)),
        ]);
        let graph = preview(&node).evaluate(tt(0)).unwrap();
        assert_ne!(graph.signature_hash(), signature(&node));
        identities.push(graph.signature_hash());
        let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [crate::EffectGpuStage::Spatial {
            pass: crate::EffectGpuSpatialPass::ThreeWayColor { grade },
            ..
        }] = pipeline.stages()
        else {
            panic!("viewer should require only the original grading pass")
        };
        assert_eq!(grade.required_input_halo_pixels(), 3);
        assert_ne!(
            grade.semantic_fingerprint(),
            node_grade(&node, tt(0)).semantic_fingerprint()
        );
        for (width, height) in [(1, 1), (5, 7), (8, 5)] {
            let mut pixels = stage_b_probe_frame();
            pixels.truncate((width * height) as usize);
            for (index, pixel) in pixels.iter_mut().enumerate().skip(1) {
                pixel[3] = [0., 1e-6, 0.5, 1.][index % 4];
                if index % 7 == 0 {
                    pixel[2] = -0.2;
                    pixel[1] = 2.;
                }
            }
            let graded = run_frame(&node, &pixels, width, height);
            let output = run_compiled(&graph, &pixels, width, height);
            if width == 1 {
                assert_eq!(grade.apply_pixel(pixels[0]), output[0]);
            }
            if width > 1 {
                assert_ne!(output, pixels);
                assert_ne!(output, graded);
            }
            for (i, pixel) in output.into_iter().enumerate() {
                let (coordinate, size) = if layout == "vertical" {
                    (i as u32 % width, width)
                } else {
                    (i as u32 / width, height)
                };
                let expected = match (2 * coordinate + 1).cmp(&size) {
                    std::cmp::Ordering::Less => graded[i],
                    std::cmp::Ordering::Greater => pixels[i],
                    std::cmp::Ordering::Equal => {
                        let mut result = pixels[i];
                        for (c, channel) in result[..3].iter_mut().enumerate() {
                            *channel += 0.5 * (graded[i][c] - *channel);
                        }
                        result
                    }
                };
                assert_eq!(pixel, expected, "{layout} at {width}x{height} sample {i}");
                assert_eq!(pixel[3].to_bits(), pixels[i][3].to_bits());
            }
        }
    }
    assert_ne!(identities[0], identities[1]);
}
