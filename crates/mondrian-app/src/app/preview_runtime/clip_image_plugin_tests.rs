//! Native named image requests against hidden, separately clocked picture Clips.
use super::*;
use mondrian_core::TimeScale;
use mondrian_timeline::{Clip, Track};

#[cfg(target_os = "macos")]
#[path = "clip_image_plugin_tests/gain_export_perf.rs"]
mod gain_export_perf;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[path = "clip_image_plugin_tests/gain_preview_perf.rs"]
mod gain_preview_perf;

const TEST: &str = "general_clip_images_fetch_hidden_retimed_media_in_preview_and_export";

#[test]
#[ignore = "requires released Natron Invert and the normal Product worker"]
fn published_invert_uses_a_hidden_alpha_mask_in_preview_and_export() {
    use crate::app::product_action::{ClipSetSolidColorPayload, VisualEffectSetImageInputsPayload};
    use crate::openfx_host::{describe_openfx_selected, OpenFxClipComponent, OpenFxContext};

    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification("published_invert_uses_a_hidden_alpha_mask_in_preview_and_export");
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_INVERT_BINARY").unwrap());
    assert_eq!(
        crate::app::packaged_worker::discover_openfx_worker().unwrap(),
        helper
    );
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection
        .plugins
        .iter()
        .find(|plugin| plugin.identifier == "net.sf.openfx.Invert")
        .expect("published Natron Invert");
    let description =
        describe_openfx_selected(&helper, &inspection, plugin, OpenFxContext::General)
            .expect("released Invert describes General");
    let mask = description.clips.iter().find(|clip| clip.name == "Mask").unwrap();
    assert!(mask.optional && mask.is_mask);
    assert_eq!(mask.supported_components, [OpenFxClipComponent::Alpha]);
    let kind = crate::openfx_effect::register_selected_openfx_version(
        &helper,
        &inspection,
        plugin,
        OpenFxContext::General,
    )
    .unwrap();

    let definition = mondrian_effects::effect_definition(&kind).unwrap();
    let image_input_declaration = definition.image_input_declaration();
    assert_eq!(image_input_declaration.len(), 2);
    assert!(image_input_declaration
        .iter()
        .any(|clip| clip.name == "Source" && !clip.optional));
    assert!(image_input_declaration.iter().any(|clip| clip.name == "Mask" && clip.optional));

    let directory = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            directory.path().join("invert-mask.mdp"),
            "Invert mask",
            32,
            32,
            RATE,
        )
        .unwrap();
    state
        .dispatch_action(
            ProductAction::Viewer(ViewerProductAction::SetPreviewResolutionScale(
                ViewerSetPreviewResolutionScalePayload { scale: 1. },
            ))
            .into_external_action(),
        )
        .unwrap();

    let solid = state.create_solid_color_asset(Some("Source and mask solids")).unwrap();
    let length = quarter(4 * i64::from(SOURCE_FRAMES));
    let color = Color { r: 0.18, g: 0.64, b: 0.91, a: 1. };
    let mask_color = Color { r: 0.85, g: 0.1, b: 0.65, a: 0.25 };
    let source = Clip::new_solid_color(solid, color, TimelineTime::ZERO, length).unwrap();
    let mask = Clip::new_solid_color(solid, mask_color, TimelineTime::ZERO, length).unwrap();
    let (source_id, mask_id) = (source.id, mask.id);
    let mut hidden = Track::new_video("Hidden Alpha source");
    hidden.add_clip(mask).unwrap();
    let hidden_id = hidden.id;
    state
        .commit_active_sequence_edit("Place Source and Mask", |sequence| {
            sequence.video_tracks[0].add_clip(source)?;
            sequence.video_tracks.push(hidden);
            Ok(())
        })
        .unwrap();
    assert!(state.set_track_visible(hidden_id, false).unwrap());

    let target = state.active_sequence().unwrap().settings.resolution;
    let plain_frame = mondrian_export::queue::export_visual_frame_validation(
        &snapshot(&state),
        FRAMES[0],
        target,
    )
    .unwrap()
    .working_frame;
    let plain = plain_frame.rgba_f32();
    let pixel = plain.data[0];
    assert_eq!(pixel[3], 1.);
    assert!(plain.data.iter().all(|sample| *sample == pixel));
    assert!(pixel[..3].iter().all(|value| (*value - 0.5).abs() > 0.03));

    let id = state.add_effect_to_clip(source_id, kind).unwrap();
    configure_invert_channels(
        &mut state,
        source_id,
        id,
        &description,
        [true, true, true, false],
    );
    state
        .dispatch_action(
            ProductAction::VisualEffect(VisualEffectProductAction::SetImageInputs(
                VisualEffectSetImageInputsPayload {
                    clip_id: source_id,
                    effect_id: id,
                    inputs: Some(vec![
                        EffectImageInput {
                            port: "Source".into(),
                            source: EffectImageInputSource::Upstream,
                        },
                        EffectImageInput {
                            port: "Mask".into(),
                            source: EffectImageInputSource::ClipImage { clip_id: mask_id },
                        },
                    ]),
                },
            ))
            .into_external_action(),
        )
        .unwrap();

    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        for (index, coverage) in [mask_color.a, 0.75, mask_color.a].into_iter().enumerate() {
            if index != 0 {
                state
                    .dispatch_action(
                        ProductAction::Clip(ClipProductAction::SetSolidColor(
                            ClipSetSolidColorPayload {
                                clip_id: mask_id,
                                color: Color { a: coverage, ..mask_color },
                            },
                        ))
                        .into_external_action(),
                    )
                    .unwrap();
            }
            let author = serde_json::to_value(state.active_sequence().unwrap()).unwrap();
            let export = snapshot(&state);
            let mut native_owner = None;
            for frame in [FRAMES[0], FRAMES[1], FRAMES[0]] {
                let (preview, feedback) = acquire_working(runtime, &mut state, frame);
                let actual = preview.rgba_f32();
                assert_eq!([actual.width, actual.height], [plain.width, plain.height]);
                for sample in &actual.data {
                    let sample = associated_sample(*sample, actual.alpha);
                    for lane in 0..3 {
                        let expected = pixel[lane] + coverage * (1. - 2. * pixel[lane]);
                        assert!(
                            (sample[lane] - expected).abs() < 2e-6,
                            "frame {frame}, mask {coverage}, lane {lane}: {} != {expected}",
                            sample[lane]
                        );
                    }
                    assert_eq!(sample[3], 1.);
                }
                assert_eq!(
                    preview,
                    mondrian_export::queue::export_visual_frame_validation(&export, frame, target)
                        .unwrap()
                        .working_frame
                );
                let receipt = feedback
                    .iter()
                    .find(|receipt| receipt.occurrence_id() == id.into())
                    .expect("actual native Preview publication");
                let owner = receipt.feedback.snapshot.native_owner();
                assert_ne!(owner, 0);
                assert_eq!(*native_owner.get_or_insert(owner), owner);
            }
            assert_eq!(
                serde_json::to_value(state.active_sequence().unwrap()).unwrap(),
                author
            );
        }
    });
    state.close_project().unwrap();
}

#[test]
#[ignore = "requires released Natron Transform 1.0 and the matching Product worker"]
fn published_transform_preserves_expanded_rod_in_preview_and_export() {
    qualify_expanded_transform(pin_standard_execution_resources);
}

#[test]
#[ignore = "requires released Natron Transform 1.0 and the matching Product worker"]
fn published_transform_expands_rod_on_minimum_supported_preview_budget() {
    use crate::app::execution_resource_coordination::{
        ExecutionResourceCoordinator, MachineResourceProfile,
    };
    qualify_expanded_transform(|state| {
        state.execution_resources = ExecutionResourceCoordinator::new(
            MachineResourceProfile::from_capacity(Some(8 * 1024 * 1024 * 1024), 8),
        );
    });
}

fn qualify_expanded_transform(configure_resources: impl FnOnce(&mut AppState)) {
    use crate::openfx_effect::openfx_parameter_path;
    use mondrian_core::effect_data::namespaced_effect_path;

    let _guard = crate::app_ui::test_utils::theme_test_guard();
    ensure_test_ocio_loaded();
    let product = crate::app::packaged_worker::discover_openfx_worker().unwrap();
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TRANSFORM_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
    let identifier = "net.sf.openfx.TransformPlugin";
    let plugin = inspection.unique_plugin(identifier).unwrap();
    assert_eq!((plugin.version_major, plugin.version_minor), (1, 0));
    let kind =
        crate::openfx_effect::register_selected_openfx_filter(&product, &inspection, identifier)
            .unwrap();

    let directory = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    configure_resources(&mut state);
    let (width, height) = (1920, 1080);
    state
        .create_new_project_at(
            directory.path().join("transform-viewport.mdp"),
            "Transform viewport",
            width,
            height,
            Rational::FPS_24,
        )
        .unwrap();
    state
        .dispatch_action(
            ProductAction::Viewer(ViewerProductAction::SetPreviewResolutionScale(
                ViewerSetPreviewResolutionScalePayload { scale: 1. },
            ))
            .into_external_action(),
        )
        .unwrap();
    let source = state.create_solid_color_asset(Some("Transform source")).unwrap();
    let clip = Clip::new_solid_color(
        source,
        Color::from_hex(0x439BEB),
        TimelineTime::ZERO,
        TimelineTime::new(1, 1).unwrap(),
    )
    .unwrap();
    let clip_id = clip.id;
    state
        .commit_active_sequence_edit("Place Transform source", |sequence| {
            sequence.video_tracks[0].add_clip(clip)?;
            Ok(())
        })
        .unwrap();
    let id = state.add_effect_to_clip(clip_id, kind).unwrap();
    let write_parameter = |state: &mut AppState, name: &str, value: PropertyValue| {
        let node = effect(state, clip_id, id);
        let path = namespaced_effect_path(id, &openfx_parameter_path(name));
        let property = node.properties.property(&path).unwrap();
        if property.static_value() != &value {
            state
                .dispatch_action(
                    ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(
                        Box::new(VisualEffectSetParameterValuePayload {
                            clip_id,
                            effect_id: id,
                            write: ParameterValueWrite::Value {
                                parameter: property.address(),
                                value,
                            },
                        }),
                    ))
                    .into_external_action(),
                )
                .unwrap();
        }
    };
    let offset = width / 16;
    for (name, value) in [
        (
            "center",
            PropertyValue::DoubleVec2([f64::from(width) / 2., f64::from(height) / 2.]),
        ),
        (
            "translate",
            PropertyValue::DoubleVec2([f64::from(offset), 0.]),
        ),
        ("uniform", PropertyValue::Bool(false)),
        ("filter", PropertyValue::Enum("0".into())),
        ("black_outside", PropertyValue::Bool(true)),
    ] {
        write_parameter(&mut state, name, value);
    }

    let target = state.active_sequence().unwrap().settings.resolution;
    with_preview_runtime(|runtime| {
        let policy = state.execution_resource_decision();
        runtime.apply_resource_decision(&policy.preview);
        let mut expected_center = None;
        for scale in [1., 3.5, 1.] {
            write_parameter(&mut state, "scale", PropertyValue::DoubleVec2([scale, 1.]));
            let (preview, feedback) =
                acquire_working_at(runtime, &mut state, FRAMES[0], Some(target));
            let receipt = feedback
                .iter()
                .find(|receipt| {
                    receipt.occurrence_id() == id.into()
                        && receipt.frame_output.contributes_to_frame()
                })
                .expect("the original Product worker contributed actual Transform pixels");
            assert_ne!(receipt.feedback.snapshot.native_owner(), 0);

            let pixels = preview.rgba_f32();
            assert_eq!([pixels.width, pixels.height], [width, height]);
            let row = &pixels.data[(width * (height / 2)) as usize..][..width as usize];
            let center = associated_sample(row[(width / 2) as usize], pixels.alpha);
            assert!(center[..3].iter().any(|value| *value > 0.1));
            assert_eq!(center, *expected_center.get_or_insert(center));
            let left = associated_sample(row[(offset / 2) as usize], pixels.alpha);
            if scale == 1. {
                assert_eq!(left[..3], [0.; 3], "uncovered by the translated Source");
            } else {
                assert_eq!(left, center, "expanded RoD fills the original viewport");
            }
            let exported = mondrian_export::queue::export_visual_frame_validation_with_policy(
                &snapshot(&state),
                FRAMES[0],
                target,
                policy.export.resource_policy,
            )
            .unwrap()
            .working_frame;
            assert_eq!(preview.descriptor(), exported.descriptor());
            assert!(
                pixels.data == exported.rgba_f32().data,
                "Preview / Export pixels differ"
            );
        }
    });
    state.close_project().unwrap();
}

#[test]
#[ignore = "requires an upstream Shuffle build exposing Output Bit Depth and the normal Product worker"]
fn shuffle_depth_edits_refresh_preview_and_export_graph() {
    use crate::app::exporting::TimelineExportRequest;
    use crate::app::product_action::VisualEffectSetImageInputsPayload;
    use crate::openfx_host::{describe_openfx_selected, OpenFxContext};
    use mondrian_export::preset::{
        ExportAlphaMode, ExportColorTarget, ExportOutputPolicy, ExportParameter, ExportPreset,
        TimelineExportRange,
    };
    use mondrian_export::queue::{ExportPublicationState, JobStatus};

    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification("shuffle_depth_edits_refresh_preview_and_export_graph");
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_SHUFFLE_BINARY")
            .expect("upstream Shuffle with editable bit depth"),
    );
    assert_eq!(
        crate::app::packaged_worker::discover_openfx_worker().unwrap(),
        helper
    );
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection
        .plugins
        .iter()
        .find(|plugin| {
            plugin.identifier == "net.sf.openfx.ShufflePlugin" && plugin.version_major == 2
        })
        .expect("Natron Shuffle");
    let description =
        describe_openfx_selected(&helper, &inspection, plugin, OpenFxContext::General).unwrap();
    let depth = description.parameters.iter().find(|p| p.name == "outputBitDepth").unwrap();
    assert!(
        !depth.secret && depth.enabled,
        "Shuffle must expose its bit-depth control for this test"
    );

    let kind = crate::openfx_effect::register_selected_openfx_version(
        &helper,
        &inspection,
        plugin,
        OpenFxContext::General,
    )
    .unwrap();

    let temp = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            temp.path().join("shuffle-depth.mdp"),
            "Shuffle depth",
            32,
            32,
            RATE,
        )
        .unwrap();
    state
        .dispatch_action(
            ProductAction::Viewer(ViewerProductAction::SetPreviewResolutionScale(
                ViewerSetPreviewResolutionScalePayload { scale: 1. },
            ))
            .into_external_action(),
        )
        .unwrap();
    let asset = state.create_solid_color_asset(Some("Shuffle input")).unwrap();
    let color = Color { r: 0.18, g: 0.64, b: 0.91, a: 1.0 };
    let clip = Clip::new_solid_color(
        asset,
        color,
        TimelineTime::ZERO,
        quarter(4 * i64::from(SOURCE_FRAMES)),
    )
    .unwrap();
    let clip_id = clip.id;
    state
        .commit_active_sequence_edit("Place Shuffle input", |sequence| {
            sequence.video_tracks[0].add_clip(clip)?;
            Ok(())
        })
        .unwrap();

    let target = state.active_sequence().unwrap().settings.resolution;
    let baseline = mondrian_export::queue::export_visual_frame_validation(
        &snapshot(&state),
        FRAMES[0],
        target,
    )
    .unwrap()
    .working_frame;
    let reference = baseline.rgba_f32().data[0];
    let expected =
        |levels: f32| reference.map(|sample| (sample.clamp(0.0, 1.0) * levels).round() / levels);
    let effect_id = state.add_effect_to_clip(clip_id, kind).unwrap();
    state
        .dispatch_action(
            ProductAction::VisualEffect(VisualEffectProductAction::SetImageInputs(
                VisualEffectSetImageInputsPayload {
                    clip_id,
                    effect_id,
                    inputs: Some(vec![EffectImageInput {
                        port: "A".into(),
                        source: EffectImageInputSource::Upstream,
                    }]),
                },
            ))
            .into_external_action(),
        )
        .unwrap();
    let write = |state: &mut AppState, name: &str, value: PropertyValue| {
        let parameter = description.parameters.iter().find(|param| param.name == name).unwrap();
        if parameter.secret || !parameter.enabled {
            use crate::openfx_host::OpenFxParameterValue;
            let default = match &parameter.default_value {
                OpenFxParameterValue::Boolean(value) => PropertyValue::Bool(*value),
                OpenFxParameterValue::Choice(value) => PropertyValue::Enum(value.to_string()),
                OpenFxParameterValue::StrChoice(value) => PropertyValue::Enum(value.clone()),
                _ => panic!("unexpected Shuffle default for {name}"),
            };
            assert_eq!(default, value, "non-editable Shuffle parameter {name}");
            return;
        }
        let label = &parameter.label;
        let authored = effect(state, clip_id, effect_id);
        let property = authored
            .properties
            .iter()
            .find_map(|(_, property)| {
                (property.descriptor.display_name == *label).then_some(property)
            })
            .unwrap_or_else(|| panic!("missing editable Shuffle parameter {name}"));
        if property.static_value() != &value {
            let parameter = property.address();
            state
                .dispatch_action(
                    ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(
                        Box::new(VisualEffectSetParameterValuePayload {
                            clip_id,
                            effect_id,
                            write: ParameterValueWrite::Value { parameter, value },
                        }),
                    ))
                    .into_external_action(),
                )
                .unwrap();
        }
    };
    let choice = |name: &str, label: &str| {
        let parameter = description.parameters.iter().find(|p| p.name == name).unwrap();
        let item = parameter.choices.iter().find(|option| option.label == label).unwrap();
        PropertyValue::Enum(item.key.clone())
    };
    write(&mut state, "setGBAFromR", PropertyValue::Bool(false));
    for (name, label) in [
        ("outputComponents", "RGBA"),
        ("outputPremult", "Unpremultiplied"),
        ("outputR", "A.Color.R"),
        ("outputG", "A.Color.G"),
        ("outputB", "A.Color.B"),
        ("outputA", "A.Color.A"),
    ] {
        write(&mut state, name, choice(name, label));
    }

    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        for (label, levels) in [
            ("Float (32 bits)", None),
            ("Byte (8 bits)", Some(255.0)),
            ("Short (16 bits)", Some(65535.0)),
            ("Float (32 bits)", None),
        ] {
            write(
                &mut state,
                "outputBitDepth",
                choice("outputBitDepth", label),
            );
            let expected = levels.map_or(reference, expected);
            let frame = FRAMES[0];
            let (preview, _) = acquire_working(runtime, &mut state, frame);
            let exported = mondrian_export::queue::export_visual_frame_validation(
                &snapshot(&state),
                frame,
                target,
            )
            .unwrap()
            .working_frame;
            assert_eq!(
                preview, exported,
                "Preview and Export working frame at {label}"
            );
            for sample in preview.rgba_f32().data.iter() {
                for (actual, expected) in sample.iter().zip(expected) {
                    assert!(
                        (actual - expected).abs() < 2e-6,
                        "{label}: {actual} != {expected}"
                    );
                }
            }
        }
    });
    // The final editable setting must survive persistence and reach the real
    // Float32 file publisher when the original project owners are gone.
    write(
        &mut state,
        "outputBitDepth",
        choice("outputBitDepth", "Short (16 bits)"),
    );
    state.save_project_file().unwrap();
    state.close_project().unwrap();
    let mut reopened = AppState::new();
    pin_standard_execution_resources(&mut reopened);
    reopened.open_project_file(temp.path().join("shuffle-depth.mdp")).unwrap();

    let expected = expected(65535.0);
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&reopened.execution_resource_decision().preview);
        let (preview, _) = acquire_working(runtime, &mut reopened, FRAMES[0]);
        for sample in &preview.rgba_f32().data {
            for (actual, expected) in sample.iter().zip(expected) {
                assert!(
                    (actual - expected).abs() < 2e-6,
                    "reopened Preview: {actual} != {expected}"
                );
            }
        }
    });
    let mut preset = ExportPreset::open_exr_float_sequence();
    preset.alpha_mode = ExportAlphaMode::FlattenBlack;
    preset.frame_rate = ExportParameter::Explicit(RATE);
    preset.color_target = ExportColorTarget::Colorimetric(match baseline.rgba_f32().color_space {
        WorkingColorSpace::LinearRec709 => ColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020 => ColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65 => ColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg => ColorSpace::AcesCg,
    });
    let output = temp.path().join("shuffle-short.exrseq");
    let job_id = reopened
        .enqueue_timeline_export(TimelineExportRequest {
            preset,
            sequence_id: None,
            range: TimelineExportRange::WorkArea {
                start_frame: FRAMES[0],
                end_frame_exclusive: FRAMES[0] + 1,
            },
            output_path: output.clone(),
            output_policy: ExportOutputPolicy::CreateNew,
            broadcast_qc: None,
            regulatory_pse: None,
            frozen_ancillary: None,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let job = loop {
        reopened.poll_export_queue();
        let job = reopened
            .export_jobs_snapshot()
            .into_iter()
            .find(|job| job.id == job_id)
            .unwrap();
        if job.status.is_terminal() {
            break job;
        }
        assert!(
            Instant::now() < deadline,
            "Shuffle export did not settle: {job:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(matches!(job.status, JobStatus::Completed), "{job:?}");
    assert_eq!(job.publication, ExportPublicationState::Published);
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(output.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["output_pixel_format"], "gbrpf32le");
    let files = manifest["frames"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    let file = output.join(files[0]["file_name"].as_str().unwrap());
    let decoded = exr::prelude::read_all_flat_layers_from_file(&file).unwrap();
    let [layer] = decoded.layer_data.as_slice() else {
        panic!("expected one Shuffle RGB layer")
    };
    assert_eq!([layer.size.width(), layer.size.height()], [32, 32]);
    assert_eq!(layer.channel_data.list.len(), 3);
    for (lane, name) in ["R", "G", "B"].into_iter().enumerate() {
        let channel = layer.channel_data.list.iter().find(|c| c.name.to_string() == name).unwrap();
        let exr::image::FlatSamples::F32(samples) = &channel.sample_data else {
            panic!("Shuffle export must retain Float32 {name}");
        };
        assert_eq!(samples.len(), 32 * 32);
        for &actual in samples {
            assert!(
                (actual - expected[lane]).abs() < 2e-6,
                "EXR {name}: {actual} != {}",
                expected[lane]
            );
        }
    }
    reopened.close_project().unwrap();
}

fn configure_invert_channels(
    state: &mut AppState,
    clip_id: ClipId,
    id: EffectId,
    description: &crate::openfx_host::OpenFxFilterDescription,
    channels: [bool; 4],
) {
    let authored = effect(state, clip_id, id);
    for (name, value) in [
        ("NatronOfxParamProcessR", PropertyValue::Bool(channels[0])),
        ("NatronOfxParamProcessG", PropertyValue::Bool(channels[1])),
        ("NatronOfxParamProcessB", PropertyValue::Bool(channels[2])),
        ("NatronOfxParamProcessA", PropertyValue::Bool(channels[3])),
        ("premult", PropertyValue::Bool(false)),
        ("maskInvert", PropertyValue::Bool(false)),
        ("mix", PropertyValue::Double(1.)),
    ] {
        let label = &description.parameters.iter().find(|param| param.name == name).unwrap().label;
        let (_, property) = authored
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == *label)
            .unwrap();
        if property.static_value() == &value {
            continue;
        }
        let parameter = property.address();
        state
            .dispatch_action(
                ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(
                    Box::new(VisualEffectSetParameterValuePayload {
                        clip_id,
                        effect_id: id,
                        write: ParameterValueWrite::Value { parameter, value },
                    }),
                ))
                .into_external_action(),
            )
            .unwrap();
    }
}

fn general_half_project(
    directory: &std::path::Path,
) -> (AppState, ClipId, EffectId, AnimationParameterAddress) {
    use crate::openfx_host::{describe_openfx_selected, OpenFxContext};

    ensure_test_ocio_loaded();

    let worker = crate::app::packaged_worker::discover_openfx_worker().unwrap();
    assert_eq!(
        worker,
        PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap())
    );
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERAL_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&worker, &binary).unwrap();
    let plugin = inspection.unique_plugin("org.mondrian.fixture.general").unwrap();
    let description =
        describe_openfx_selected(&worker, &inspection, plugin, OpenFxContext::General).unwrap();
    assert_eq!(description.clips.len(), 1);
    assert_eq!(description.clips[0].name, "Output");
    let kind = crate::openfx_effect::register_selected_openfx_version(
        &worker,
        &inspection,
        plugin,
        OpenFxContext::General,
    )
    .unwrap();

    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(directory.join("half.mdp"), "General Half", 33, 35, RATE)
        .unwrap();
    state
        .dispatch_action(
            ProductAction::Viewer(ViewerProductAction::SetPreviewResolutionScale(
                ViewerSetPreviewResolutionScalePayload { scale: 1. },
            ))
            .into_external_action(),
        )
        .unwrap();
    state
        .commit_active_sequence_edit("Choose the test working space", |sequence| {
            sequence.settings.color.working_color_space = WorkingColorSpace::LinearRec2020;
            Ok(())
        })
        .unwrap();
    let asset = state.create_solid_color_asset(Some("Effect carrier")).unwrap();
    let clip = Clip::new_solid_color(
        asset,
        Color { r: 0.125, g: 0.25, b: 0.75, a: 1. },
        TimelineTime::ZERO,
        quarter(4 * i64::from(SOURCE_FRAMES)),
    )
    .unwrap();
    let clip_id = clip.id;
    state
        .commit_active_sequence_edit("Place effect carrier", |sequence| {
            sequence.video_tracks[0].add_clip(clip)
        })
        .unwrap();
    let effect_id = state.add_effect_to_clip(clip_id, kind).unwrap();
    let transition = &description
        .parameters
        .iter()
        .find(|param| param.name == "Transition")
        .unwrap()
        .label;
    let address = effect(&state, clip_id, effect_id)
        .properties
        .iter()
        .find_map(|(_, property)| {
            (property.descriptor.display_name == *transition).then(|| property.address())
        })
        .unwrap();
    (state, clip_id, effect_id, address)
}

#[test]
#[ignore = "requires the normal Product, Half emission GeneralProbe, released Natron Invert and Float32 EXR"]
fn released_invert_reveals_general_half_emission_in_preview_and_export() {
    use crate::openfx_host::{describe_openfx_selected, OpenFxContext};

    let _guard = crate::app_ui::test_utils::theme_test_guard();
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_GENERAL_MODE").unwrap(),
        "source-free-half-emission"
    );
    let directory = tempfile::tempdir().unwrap();
    let (mut state, clip_id, source, transition) = general_half_project(directory.path());
    set_value(&mut state, clip_id, source, &transition, 0.75);
    let frame = 3;
    let emitted = [10., -8., 2_f32.powi(-22), 0.];
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        let (working, _) = acquire_working(runtime, &mut state, frame);
        assert!(working.rgba_f32().data.iter().all(|p| *p == emitted));
    });

    let worker = crate::app::packaged_worker::discover_openfx_worker().unwrap();
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_INVERT_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&worker, &binary).unwrap();
    let plugin = inspection.unique_plugin("net.sf.openfx.Invert").unwrap();
    let description =
        describe_openfx_selected(&worker, &inspection, plugin, OpenFxContext::Filter).unwrap();
    let kind = crate::openfx_effect::register_selected_openfx_version(
        &worker,
        &inspection,
        plugin,
        OpenFxContext::Filter,
    )
    .unwrap();
    let sink = state.add_effect_to_clip(clip_id, kind).unwrap();
    configure_invert_channels(
        &mut state,
        clip_id,
        sink,
        &description,
        [false, false, false, true],
    );
    let visible = [emitted[0], emitted[1], emitted[2], 1.];
    let edited = [8., visible[1], visible[2], visible[3]];
    let assert_pixels = |working: &mondrian_renderer::CpuColorFrame, expected, stage| {
        let pixels = &working.rgba_f32().data;
        assert_eq!(pixels.len(), 33 * 35);
        for (index, pixel) in pixels.iter().enumerate() {
            assert_eq!(*pixel, expected, "{stage} chain pixel {index}");
        }
    };
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        let preview = |state: &mut AppState, expected, stage| {
            let (working, _) = acquire_working(runtime, state, frame);
            assert_pixels(&working, expected, stage);
        };
        preview(&mut state, visible, "initial");
        set_value(&mut state, clip_id, source, &transition, 0.25);
        preview(&mut state, edited, "upstream edit");
        assert!(state.undo_timeline().unwrap());
        preview(&mut state, visible, "upstream undo");
        assert!(state.redo_timeline().unwrap());
        preview(&mut state, edited, "upstream redo");
        assert!(state.undo_timeline().unwrap());
        preview(&mut state, visible, "upstream restored");

        configure_invert_channels(&mut state, clip_id, sink, &description, [false; 4]);
        preview(&mut state, emitted, "downstream edit");
        assert!(state.undo_timeline().unwrap());
        preview(&mut state, visible, "downstream undo");
        assert_published_float_rgba_frame(
            &mut state,
            directory.path().join("emission-invert-undone.exrseq"),
            frame,
            None,
            visible,
        );
        assert!(state.redo_timeline().unwrap());
        preview(&mut state, emitted, "downstream redo");
        assert!(state.undo_timeline().unwrap());
        preview(&mut state, visible, "downstream restored");
    });

    let project = directory.path().join("emission-invert.mdp");
    state.save_project_file_as(project.clone()).unwrap();
    state.close_project().unwrap();

    let mut reopened = AppState::new();
    pin_standard_execution_resources(&mut reopened);
    reopened.open_project_file(project).unwrap();
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&reopened.execution_resource_decision().preview);
        let (working, feedback) = acquire_working(runtime, &mut reopened, frame);
        assert_pixels(&working, visible, "reopened");
        for id in [source, sink] {
            assert!(
                feedback.iter().any(|receipt| receipt.occurrence_id() == id.into()
                    && receipt.feedback.snapshot.native_owner() != 0)
            );
        }
    });
    assert_published_float_rgba_frame(
        &mut reopened,
        directory.path().join("emission-invert.exrseq"),
        frame,
        None,
        visible,
    );
    reopened.close_project().unwrap();
}

#[test]
#[ignore = "requires the normal Product, Half GeneralProbe, OCIO and Float32 EXR"]
fn general_half_output_preserves_preview_and_published_float_exr() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let case = std::env::var("MONDRIAN_OPENFX_QUALIFICATION_CHILD").unwrap();
    assert!(case.ends_with("::general_half_output_preserves_preview_and_published_float_exr"));
    let mode = std::env::var("MONDRIAN_OPENFX_GENERAL_MODE").unwrap();
    let (coverage, rgb_scale) = match mode.as_str() {
        "source-free-half" => (0.5, 0.5),
        "source-free-half-emission" => (0., 1.),
        _ => panic!("unexpected Half fixture mode: {mode}"),
    };
    std::fs::write(
        std::env::var_os("MONDRIAN_OPENFX_QUALIFICATION_ENTRY").unwrap(),
        case,
    )
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let (mut state, clip_id, effect_id, address) = general_half_project(directory.path());
    let set_transition = |state: &mut AppState, value| {
        set_value(state, clip_id, effect_id, &address, value);
    };
    let sample = 1.0 / 4_194_304.0;
    let associated = |r, g| [r * rgb_scale, g * rgb_scale, sample * rgb_scale, coverage];
    let preview = |runtime: &PreviewProductionRuntime<()>,
                   state: &mut AppState,
                   frame,
                   expected: [f32; 4]| {
        let (working, feedback) = acquire_working(runtime, state, frame);
        let rgba = working.rgba_f32();
        assert_eq!(
            rgba.alpha,
            mondrian_core::ColorFrameAlpha::PremultipliedFloat
        );
        assert_eq!(rgba.data.len(), 33 * 35);
        for (index, pixel) in rgba.data.iter().enumerate() {
            assert_eq!(*pixel, expected, "working pixel {index} at frame {frame}");
        }
        let receipt = feedback
            .iter()
            .find(|receipt| receipt.occurrence_id() == effect_id.into())
            .expect("one native render for the requested image");
        let instance = receipt.feedback.snapshot.native_owner();
        assert_ne!(instance, 0);
        (receipt.feedback.owner, instance)
    };

    set_transition(&mut state, 0.25);
    let original = with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        let owner = preview(runtime, &mut state, 0, associated(8., -4.));
        assert_eq!(preview(runtime, &mut state, 3, associated(8., -8.)), owner);
        set_transition(&mut state, 0.75);
        preview(runtime, &mut state, 3, associated(10., -8.));
        assert!(state.undo_timeline().unwrap());
        preview(runtime, &mut state, 3, associated(8., -8.));
        assert!(state.redo_timeline().unwrap());
        preview(runtime, &mut state, 0, associated(10., -4.));
        owner
    });

    let project = directory.path().join("half-reopened.mdp");
    state.save_project_file_as(project.clone()).unwrap();
    state.close_project().unwrap();
    let mut reopened = AppState::new();
    pin_standard_execution_resources(&mut reopened);
    reopened.open_project_file(project).unwrap();
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&reopened.execution_resource_decision().preview);
        assert_ne!(
            preview(runtime, &mut reopened, 3, associated(10., -8.)),
            original
        );
    });
    // OpenEXR stores associated RGB, including emitted light at zero coverage.
    let input = associated(10., -8.);
    assert_published_float_rgba_frame(
        &mut reopened,
        directory.path().join("half.exrseq"),
        3,
        None,
        input,
    );
    // Independently composed from BT.2020 and BT.709 D65 primaries.
    let rec2020_to_rec709 = [
        [1.660491, -0.587641, -0.072850],
        [-0.124550, 1.132_9, -0.008349],
        [-0.018151, -0.100579, 1.118_73],
    ];
    let [r, g, b] = rec2020_to_rec709
        .map(|row| row.into_iter().zip(input).map(|(weight, channel)| weight * channel).sum());
    assert_published_float_rgba_frame(
        &mut reopened,
        directory.path().join("half-rec709.exrseq"),
        3,
        Some(ColorSpace::LinearRec709),
        [r, g, b, coverage],
    );
    reopened.close_project().unwrap();
}

#[test]
#[ignore = "requires the normal Product, a Float OpenEXR decoder and OCIO"]
fn imported_half_exr_emission_survives_preview_and_timeline_export() {
    check_imported_half_exr_preview_and_export(None);
}

#[test]
#[ignore = "requires a renderer-qualified native H.264 decoder, a hardware GPU and normal Product"]
fn imported_half_exr_mixes_with_a_native_decoder_surface() {
    use crate::app::headless_viewer_gpu::HeadlessViewerGpuAdapter;

    let mut gpu = HeadlessViewerGpuAdapter::new().expect("real Viewer GPU adapter");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        check_imported_half_exr_preview_and_export(Some(&gpu));
    }));
    let deadline = Instant::now() + Duration::from_secs(15);
    let barrier = gpu.release_preview_decoder_dependencies_until(deadline);
    let retirement = gpu.shutdown_until(deadline);
    result.unwrap_or_else(|error| std::panic::resume_unwind(error));
    assert!(barrier.is_complete(), "{barrier:?}");
    assert!(retirement.qualifies_normal_runtime(), "{retirement:?}");
}

fn check_imported_half_exr_preview_and_export(
    native_gpu: Option<&crate::app::headless_viewer_gpu::HeadlessViewerGpuAdapter>,
) {
    use exr::prelude::{
        f16, Encoding, Image, Layer, LayerAttributes, SpecificChannels, WritableImage,
    };
    use mondrian_core::timeline_data::{AlphaInterpretation, ClipContent};

    let _guard = crate::app_ui::test_utils::theme_test_guard();
    ensure_test_ocio_loaded();

    let directory = tempfile::tempdir().unwrap();
    let media = directory.path().join("source.exr");
    let raster = if native_gpu.is_some() {
        (32, 32)
    } else {
        (33, 35)
    };
    let rgb = [2.0_f32, -0.25, 0.125];
    let [r, g, b] = rgb.map(f16::from_f32);
    // OpenEXR specifies associated RGB and Rec.709 primaries when omitted.
    Image::from_layer(Layer::new(
        raster,
        LayerAttributes::default(),
        Encoding::SMALL_LOSSLESS,
        SpecificChannels::rgba(move |_| (r, g, b, f16::ZERO)),
    ))
    .write()
    .to_file(&media)
    .unwrap();

    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            directory.path().join("source.mdp"),
            "Half EXR emission",
            u32::try_from(raster.0).unwrap(),
            u32::try_from(raster.1).unwrap(),
            RATE,
        )
        .unwrap();
    state
        .dispatch_action(
            ProductAction::Viewer(ViewerProductAction::SetPreviewResolutionScale(
                ViewerSetPreviewResolutionScalePayload { scale: 1. },
            ))
            .into_external_action(),
        )
        .unwrap();
    let info = mondrian_media::probe_media_info(&media).unwrap();
    assert_eq!(
        info.primary_video().unwrap().executable_color_space(),
        Some(ColorSpace::LinearRec709)
    );
    let asset = commit_preview_test_media(state.asset_library().unwrap(), media, info);
    let clip = Clip::new(
        asset,
        TimelineTime::ZERO,
        quarter(4 * i64::from(SOURCE_FRAMES)),
    )
    .unwrap();
    let clip_id = clip.id;
    state
        .commit_active_sequence_edit("Place EXR in a distinct working gamut", |sequence| {
            sequence.settings.color.working_color_space = WorkingColorSpace::LinearRec2020;
            sequence.video_tracks[0].add_clip(clip)
        })
        .unwrap();

    // Independent D65 BT.709 to BT.2020 primary conversion.
    let to_working = [
        [0.627404, 0.329282, 0.043314],
        [0.069097, 0.919541, 0.011362],
        [0.016391, 0.088013, 0.895595],
    ];
    let working_rgb = to_working
        .map(|row| row.into_iter().zip(rgb).map(|(weight, value)| weight * value).sum::<f32>());
    let verify = |runtime: &PreviewProductionRuntime<()>,
                  state: &mut AppState,
                  expected_associated_rgb: [f32; 3],
                  alpha: f32| {
        let evaluation = resolve_evaluation(runtime, state, 0, None);
        assert_eq!(evaluation.reuse_policy, EvaluationReusePolicy::Reusable);
        let working = crate::app::preview_cpu_execution::composite_resolved_preview_working(
            evaluation.key.width,
            evaluation.key.height,
            &evaluation.elements,
            &evaluation.color_context,
            evaluation.sampling,
            &mut mondrian_renderer::TimelineCompositeScratch::default(),
            &mut mondrian_effects::EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        let frame = working.frame.rgba_f32();
        assert_eq!(frame.data.len(), raster.0 * raster.1);
        for (index, pixel) in frame.data.iter().enumerate() {
            assert_eq!(pixel[3], alpha, "working Alpha at {index}");
            // Reusable single-layer plans may retain independent RGB storage.
            // Compare the visible associated signal without changing the frame.
            let scale = if frame.alpha.is_premultiplied() {
                1.0
            } else {
                pixel[3]
            };
            for (actual, expected) in pixel[..3].iter().zip(expected_associated_rgb) {
                assert!(
                    (actual * scale - expected).abs() <= 2e-5,
                    "working pixel {index}: {pixel:?}, alpha contract {:?}",
                    frame.alpha
                );
            }
        }
    };
    let set_alpha = |state: &mut AppState, alpha| {
        state
            .commit_active_sequence_edit("Set source alpha interpretation", |sequence| {
                let clip = sequence.find_clip_mut(clip_id).unwrap();
                let ClipContent::Media { interpretation, .. } = &mut clip.content else {
                    panic!("expected the imported EXR media placement");
                };
                interpretation.alpha = alpha;
                Ok(())
            })
            .unwrap();
    };
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        verify(runtime, &mut state, working_rgb, 0.0);
        set_alpha(&mut state, AlphaInterpretation::Straight);
        verify(runtime, &mut state, [0.0; 3], 0.0);
        assert_published_float_rgba_frame(
            &mut state,
            directory.path().join("straight-control.exrseq"),
            0,
            Some(ColorSpace::LinearRec709),
            [0.0; 4],
        );
        set_alpha(&mut state, AlphaInterpretation::Ignore);
        verify(runtime, &mut state, working_rgb, 1.0);
        set_alpha(&mut state, AlphaInterpretation::Auto);
        verify(runtime, &mut state, working_rgb, 0.0);
    });

    assert_published_float_rgba_frame(
        &mut state,
        directory.path().join("emission.exrseq"),
        0,
        Some(ColorSpace::LinearRec709),
        [rgb[0], rgb[1], rgb[2], 0.0],
    );
    let opacity = 0.5;
    state
        .commit_active_sequence_edit("Reduce EXR layer opacity", |sequence| {
            use mondrian_core::automation::{PropertyMutation, PropertyValue};
            use mondrian_core::PropertyHost;
            use mondrian_timeline::clip::Transform2D;
            sequence.find_clip_mut(clip_id).unwrap().apply_property_mutation(
                PropertyMutation::SetStaticValue {
                    path: Transform2D::OPACITY_PATH.to_owned(),
                    value: PropertyValue::Float(opacity),
                },
            )
        })
        .unwrap();
    let verify_gpu_handoff = |runtime: &PreviewProductionRuntime<()>,
                              state: &mut AppState,
                              coverage: f32| {
        state.seek(0).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let watch = runtime.work_watch();
        let candidate = loop {
            let observed = watch.revision();
            runtime.poll_playback_work(None, state.preview_transport_intent());
            match runtime.gpu_preview_frame(state.preview_frame_execution_request(Instant::now())) {
                PreviewGpuFrameState::Ready(frame) => break frame,
                PreviewGpuFrameState::Loading => {}
                PreviewGpuFrameState::Unavailable(reason) => {
                    panic!("associated EXR Viewer: {}", reason.detail())
                }
                _ => panic!("expected an unsubmitted EXR Viewer candidate"),
            }
            assert!(
                Instant::now() < deadline,
                "exact working composition did not finish"
            );
            watch.wait_for_change(
                observed,
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(10)),
            );
        };
        let crate::app::preview_execution::PreviewGpuWorkingInput::GpuComposite { layers } =
            &candidate.working_input;
        let [mondrian_renderer::ViewerGpuExecutionLayer::Source(layer)] = layers.as_slice() else {
            panic!("expected the single composed working raster destined for Viewer");
        };
        let mondrian_renderer::ViewerGpuSourceLayer::Media {
            frame: Some(working),
            gpu_source: None,
            opacity: layer_opacity,
            ..
        } = layer.as_ref()
        else {
            panic!("expected a CPU-composed working raster for GPU presentation");
        };
        assert_eq!(*layer_opacity, 1.0);
        let alpha = working.descriptor().alpha;
        assert!(
            alpha.is_premultiplied()
                || (coverage == 1.0 && alpha == mondrian_core::ColorFrameAlpha::Opaque),
            "the carrier must represent the associated light at coverage {coverage}"
        );
        for pixel in &working.rgba_f32().data {
            assert_eq!(pixel[3], coverage);
            for (actual, expected) in pixel[..3].iter().zip(working_rgb) {
                assert!((actual - expected * opacity).abs() <= 2e-5, "{pixel:?}");
            }
        }
    };
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        verify_gpu_handoff(runtime, &mut state, 0.0);
    });

    // Prove the first frame actually uses the requested GPU-only carrier.
    // The associated override must then readmit the same logical video input
    // as CPU-addressable before Timeline composition.
    let native = native_gpu.is_some();
    let background = directory.path().join(if native {
        "native-black.mp4"
    } else {
        "compact-black.mkv"
    });
    let scale = if native { 4 } else { 2 };
    let generator = format!(
        "color=c=black:s={}x{}:r={}/{}",
        raster.0 * scale,
        raster.1 * scale,
        RATE.num,
        RATE.den,
    );
    let mut encoder = mondrian_media::ffmpeg_command().expect("resolve FFmpeg for the black video");
    encoder.args([
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        &generator,
        "-frames:v",
        "3",
    ]);
    if native {
        encoder.args(["-c:v", "libx264", "-profile:v", "main"]);
    } else {
        encoder.args(["-c:v", "ffv1"]);
    }
    let output = encoder
        .args([
            "-pix_fmt",
            "yuv420p",
            "-color_range",
            "tv",
            "-colorspace",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_primaries",
            "bt709",
        ])
        .arg(&background)
        .output()
        .expect("generate black video source");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let info = mondrian_media::probe_media_info(&background).unwrap();
    let background_asset =
        commit_preview_test_media(state.asset_library().unwrap(), background, info);
    let mut background_track = Track::new_video("Black video");
    background_track
        .add_clip(Clip::new(background_asset, TimelineTime::ZERO, quarter(4 * 3)).unwrap())
        .unwrap();
    state
        .commit_active_sequence_edit("Place black background video", |sequence| {
            sequence.video_tracks.insert(0, background_track);
            Ok(())
        })
        .unwrap();
    set_alpha(&mut state, AlphaInterpretation::Straight);
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        if let Some(gpu) = native_gpu {
            let admission =
                crate::app::native_video_import::resolve_playback_hardware_decode_admission(
                    &gpu.native_import_support(),
                );
            assert!(admission.native_import_admission_ready, "{admission:?}");
            runtime
                .set_renderer_hardware_decode_admission(admission, gpu.native_decode_device_root())
                .unwrap();
        }
        let video_carrier = |evaluation: &ResolvedFrameEvaluation| {
            evaluation
                .elements
                .iter()
                .find_map(|element| match element {
                    ResolvedPreviewElement::Media { frame, .. } => {
                        let key =
                            frame.source_key().filter(|key| key.asset_id == background_asset)?;
                        let sample = key.source_sample();
                        let selection = frame
                            .decoded_target_selection(sample)
                            .expect("decoder-proved video sample");
                        Some((
                            frame.requires_gpu_for_working_pixels(),
                            frame.native_source().map(|source| source.native_frame.handle_kind()),
                            sample,
                            selection.selected_pts,
                        ))
                    }
                    _ => None,
                })
                .expect("resolved video background")
        };
        let original = video_carrier(&resolve_evaluation(runtime, &mut state, 0, None));
        assert!(original.0);
        assert_eq!(original.1.is_some(), native);
        set_alpha(&mut state, AlphaInterpretation::Auto);
        let cpu = video_carrier(&resolve_evaluation(runtime, &mut state, 0, None));
        assert_eq!((cpu.0, cpu.1), (false, None));
        assert_eq!((cpu.2, cpu.3), (original.2, original.3));
        if let Some(handle_kind) = original.1 {
            eprintln!("Rebound native {handle_kind:?} video at PTS {}", original.3);
        }
        verify_gpu_handoff(runtime, &mut state, 1.0);
    });

    state.close_project().unwrap();
}

fn quarter(tick: i64) -> TimelineTime {
    TimelineTime::new(tick * RATE.den, 4 * RATE.num).unwrap()
}

fn sample_ticks(frame: i64, foreground_start: i64) -> [i64; 3] {
    let foreground = 4 * frame + 2;
    let detail = 4 * frame - 1;
    // Derive physical frame cells directly from the fixture, including its
    // fractional fetches. The renderer's clock mapper is outside the oracle.
    [
        4 * frame,
        4 * (24 + 3 * (foreground - foreground_start)).div_euclid(8),
        4 * (24 + (detail - 4)).div_euclid(8),
    ]
}

fn check_frames(
    state: &mut AppState,
    id: EffectId,
    sources: &BTreeMap<i64, mondrian_renderer::CpuColorFrame>,
    foreground_start: i64,
) {
    let export = snapshot(state);
    let target = state.active_sequence().unwrap().settings.resolution;
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        for frame in FRAMES {
            let (preview, feedback) = acquire_working(runtime, state, frame);
            let samples =
                sample_ticks(frame, foreground_start).map(|tick| sources[&tick].rgba_f32());
            let a_gain = 2_f32.powf((4 * frame + 1) as f32 / (4 * EXPOSURE_END) as f32);
            let b_gain = 2_f32
                .powf((4 * frame + 2 - foreground_start + 8) as f32 / (4 * EXPOSURE_END) as f32);
            let actual = preview.rgba_f32();
            assert_eq!([actual.width, actual.height], CANVAS);
            for (i, pixel) in actual.data.iter().enumerate() {
                let pixel = associated_sample(*pixel, actual.alpha);
                let [a, b, c] =
                    samples.map(|sample| associated_sample(sample.data[i], sample.alpha));
                for lane in 0..3 {
                    let expected =
                        (a[lane] * a_gain + 2. * b[lane] * b_gain + 3. * c[lane]) * 1.5 * 0.6;
                    assert!(
                        (pixel[lane] - expected).abs() < 2e-5,
                        "frame={frame} pixel={i} lane={lane}: {} != {expected}",
                        pixel[lane]
                    );
                }
                assert!((pixel[3] - a[3] * 0.6).abs() < 1e-6);
            }
            assert_eq!(
                preview,
                mondrian_export::queue::export_visual_frame_validation(&export, frame, target)
                    .unwrap()
                    .working_frame,
            );
            assert_eq!(feedback.len(), 1);
            assert_eq!(feedback.iter().next().unwrap().occurrence_id(), id.into());
        }
    });
}

#[test]
#[ignore = "requires GeneralProbe upstream, same-source normal Product, FFmpeg and OCIO"]
fn general_clip_images_fetch_hidden_retimed_media_in_preview_and_export() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification(TEST);
    let Fixture { mut state, clip, id, directory, .. } = prepare_fixture();
    let mut reference = state.active_sequence().unwrap().clone();
    strip_fixture_effects(reference.find_clip_mut(clip).unwrap());
    let media = directory.path().join("hidden-source.mkv");
    std::fs::copy(directory.path().join("media/source.mkv"), &media).unwrap();
    let info = mondrian_media::probe_media_info(&media).unwrap();
    let asset = commit_preview_test_media(state.asset_library().unwrap(), media, info);
    let mut b = Clip::new(asset, quarter(16), quarter(4 * EXPOSURE_END)).unwrap();
    b.transform.set_position(glam::Vec2::new(144., 54.));
    let mut c = Clip::new(asset, quarter(4), quarter(8)).unwrap();
    c.set_constant_source_time_map(quarter(12), TimeScale::new(1, 2).unwrap())
        .unwrap();
    c.is_disabled = true;
    let (b_id, c_id) = (b.id, c.id);
    let mut foreground = Track::new_video("Hidden foreground");
    let mut detail = Track::new_video("Disabled detail");
    foreground.add_clip(b).unwrap();
    detail.add_clip(c).unwrap();
    let foreground_track = foreground.id;
    state
        .commit_active_sequence_edit("Named picture fixture", |sequence| {
            sequence.find_clip_mut(clip).unwrap().clip_time_in = quarter(1);
            sequence.video_tracks.extend([foreground, detail]);
            Ok(())
        })
        .unwrap();
    keyframe_exposure(&mut state, b_id);
    state
        .commit_active_sequence_edit("Trim the animated source", |sequence| {
            let source = sequence.find_clip_mut(b_id).unwrap();
            source.duration = quarter(8);
            source.clip_time_in = quarter(8);
            source.set_constant_source_time_map(quarter(12), TimeScale::new(3, 2).unwrap())
        })
        .unwrap();
    assert!(state.set_track_visible(foreground_track, false).unwrap());
    assert!(state
        .set_clip_effect_image_inputs(
            clip,
            id,
            Some(vec![
                EffectImageInput {
                    port: "Detail".into(),
                    source: EffectImageInputSource::ClipImage { clip_id: c_id }
                },
                EffectImageInput {
                    port: "Backdrop".into(),
                    source: EffectImageInputSource::Upstream
                },
                EffectImageInput {
                    port: "Foreground".into(),
                    source: EffectImageInputSource::ClipImage { clip_id: b_id }
                },
            ])
        )
        .unwrap());
    let sources = reference_ticks(
        &state,
        reference,
        FRAMES.into_iter().flat_map(|frame| {
            [16, 14].into_iter().flat_map(move |start| sample_ticks(frame, start))
        }),
    );
    assert_ne!(sources[&0], sources[&12], "distinct physical pictures");
    check_frames(&mut state, id, &sources, 16);
    state
        .commit_active_sequence_edit("Move hidden source", |sequence| {
            sequence.find_clip_mut(b_id).unwrap().position = quarter(14);
            Ok(())
        })
        .unwrap();
    let saved = directory.path().join("clip-images.mdp");
    state.save_project_file_as(saved.clone()).unwrap();
    state.close_project().unwrap();
    drop(state);
    let mut reopened = AppState::new();
    pin_standard_execution_resources(&mut reopened);
    reopened.open_project_file(saved).unwrap();
    check_frames(&mut reopened, id, &sources, 14);
    reopened.close_project().unwrap();
}

#[test]
#[ignore = "requires GeneralProbe upstream, official Retimer, same-source normal Product, FFmpeg and OCIO"]
fn general_clip_images_fetch_hidden_official_retimer_output() {
    verify_named_retimer(
        "general_clip_images_fetch_hidden_official_retimer_output",
        0.,
        None,
    );
}

#[test]
#[ignore = "requires GeneralProbe upstream, official Retimer, same-source normal Product, FFmpeg and OCIO"]
fn general_clip_images_fetch_hidden_time_expanded_retimer_output() {
    verify_named_retimer(
        "general_clip_images_fetch_hidden_time_expanded_retimer_output",
        0.25,
        None,
    );
}

#[test]
#[ignore = "requires GeneralProbe, official Retimer, normal Product, FFmpeg and OCIO"]
fn general_clip_images_fetch_hidden_temporal_solid() {
    verify_named_retimer(
        "general_clip_images_fetch_hidden_temporal_solid",
        0.25,
        Some(Color { r: 0.24, g: 0.14, b: 0.55, a: 1. }),
    );
}

fn verify_named_retimer(test: &str, past_mix: f32, solid: Option<Color>) {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification(test);
    let Fixture { mut state, mut sources, clip, id, directory, .. } = prepare_fixture();
    let mut reference = state.active_sequence().unwrap().clone();
    let raw = reference.find_clip_mut(clip).unwrap();
    strip_fixture_effects(raw);
    let picture = if let Some(color) = solid {
        let asset = state.create_solid_color_asset(Some("Temporal Solid")).unwrap();
        Clip::new_solid_color(asset, color, TimelineTime::ZERO, raw.duration).unwrap()
    } else {
        Clip::new(
            raw.media_asset_id().unwrap(),
            TimelineTime::ZERO,
            raw.duration,
        )
        .unwrap()
    };
    let picture_id = picture.id;
    let mut hidden = Track::new_video("Hidden Retimer");
    hidden.add_clip(picture).unwrap();
    let hidden_track = hidden.id;
    sources.extend(reference_ticks(
        &state,
        reference,
        FRAMES.map(|frame| 4 * (frame + 1)),
    ));
    state
        .commit_active_sequence_edit("Place hidden Retimer source", |sequence| {
            sequence.video_tracks.push(hidden);
            Ok(())
        })
        .unwrap();
    assert!(state.set_track_visible(hidden_track, false).unwrap());
    keyframe_exposure(&mut state, picture_id);
    if past_mix > 0. {
        add_past_frame_blend(&mut state, picture_id, past_mix);
    }
    let retimer_id = retimer_plugin_tests::add_identity_retimer_fixture(
        &mut state,
        picture_id,
        &directory.path().join("retimer-preferences.json"),
    );
    assert!(state
        .set_clip_effect_image_inputs(
            clip,
            id,
            Some(vec![
                EffectImageInput {
                    port: "Detail".into(),
                    source: EffectImageInputSource::Upstream,
                },
                EffectImageInput {
                    port: "Backdrop".into(),
                    source: EffectImageInputSource::Upstream,
                },
                EffectImageInput {
                    port: "Foreground".into(),
                    source: EffectImageInputSource::ClipImage { clip_id: picture_id },
                },
            ]),
        )
        .unwrap());

    let export = snapshot(&state);
    let target = state.active_sequence().unwrap().settings.resolution;
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        for frame in FRAMES {
            // General requests Foreground at frame + 1/2. The identity Retimer
            // interpolates adjacent source times after exposure and history.
            let ticks = [frame * 4, (frame + 1) * 4, frame * 4 - 1];
            assert_ne!(sources[&ticks[0]], sources[&ticks[1]]);
            let inputs = ticks.map(|tick| sources[&tick].rgba_f32());
            let gain = ticks.map(|tick| 2_f32.powf(tick as f32 / (4 * EXPOSURE_END) as f32));
            let previous_gain = 2_f32.powf((frame - 1) as f32 / EXPOSURE_END as f32);
            let (preview, feedback) = acquire_working(runtime, &mut state, frame);
            let actual = preview.rgba_f32();
            assert_eq!([actual.width, actual.height], CANVAS);
            for (index, value) in actual.data.iter().enumerate() {
                let sample = associated_sample(*value, actual.alpha);
                let [left, right, detail] = inputs
                    .each_ref()
                    .map(|input| associated_sample(input.data[index], input.alpha));
                for lane in 0..3 {
                    let backdrop = left[lane] * gain[0];
                    let previous = detail[lane] * previous_gain;
                    let next = right[lane] * gain[1];
                    let (past, current, future) = if let Some(color) = solid {
                        // GeneralProbe declares the Backdrop RoD for its output.
                        // The larger Solid contributes only inside that coverage.
                        let value = [color.r, color.g, color.b][lane] * left[3];
                        (value * previous_gain, value * gain[0], value * gain[1])
                    } else {
                        (previous, backdrop, next)
                    };
                    let retimer_left = current + past_mix * (past - current);
                    let retimer_right = future + past_mix * (current - future);
                    let foreground = 0.5 * (retimer_left + retimer_right);
                    let expected =
                        (backdrop + 2. * foreground + 3. * detail[lane] * gain[2]) * 1.5 * 0.6;
                    assert!(
                        (sample[lane] - expected).abs() < 2e-5,
                        "frame={frame} pixel={index} lane={lane}: {} != {expected}",
                        sample[lane]
                    );
                }
                assert!((sample[3] - 0.6 * left[3]).abs() < 1e-6);
            }
            assert_eq!(
                preview,
                mondrian_export::queue::export_visual_frame_validation(&export, frame, target)
                    .unwrap()
                    .working_frame
            );
            for occurrence in [id, retimer_id] {
                assert!(feedback.iter().any(|receipt| {
                    receipt.occurrence_id() == occurrence.into()
                        && receipt.feedback.snapshot.native_owner() != 0
                }));
            }
        }
    });
    state.close_project().unwrap();
}

fn add_past_frame_blend(state: &mut AppState, clip: ClipId, mix: f32) {
    use mondrian_effects::{
        register_effect_definition, EffectColorDomainContract, EffectDefinition,
        EffectExecutionContract, EffectExecutionModes, EffectRenderOp, EffectRoiPropagation,
        EffectTemporalInputExtent, EffectTemporalSpan, EffectType,
    };

    let kind = EffectType::External("test.openfx.general.past-frame-blend".into());
    let frame = quarter(4);
    let sample_offset = TimelineTime::ZERO.checked_sub(frame).unwrap();
    register_effect_definition(
        EffectDefinition::new(
            kind.key(),
            "One-frame history blend",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            temporal_input: EffectTemporalInputExtent {
                past: EffectTemporalSpan::Finite(frame),
                future: EffectTemporalSpan::None,
            },
            roi_propagation: EffectRoiPropagation::PixelLocal,
            ..EffectExecutionContract::IDENTITY
        })
        .with_graph_builder(Arc::new(move |_, _, graph| {
            graph.append_unary(EffectRenderOp::TemporalFrameBlend { sample_offset, mix });
            Ok(())
        })),
    )
    .unwrap();
    state.add_effect_to_clip(clip, kind).unwrap();
}

#[test]
#[ignore = "requires GeneralProbe upstream, same-source normal Product, OCIO and a fixture font"]
fn general_clip_images_fetch_hidden_title_and_child_at_viewer_scale() {
    verify_named_title_and_child(
        "general_clip_images_fetch_hidden_title_and_child_at_viewer_scale",
        None,
    );
}

#[test]
#[ignore = "requires GeneralProbe upstream, exact Detail RoD, same-source normal Product, OCIO and a fixture font"]
fn general_clip_images_fetch_hidden_temporal_title_at_viewer_scale() {
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_GENERAL_EXACT_DETAIL_ROD").as_deref(),
        Ok("1")
    );
    verify_named_title_and_child(
        "general_clip_images_fetch_hidden_temporal_title_at_viewer_scale",
        Some(NamedPictureHistory::Title),
    );
}

#[test]
#[ignore = "requires GeneralProbe regional fetch, same-source normal Product, OCIO and a fixture font"]
fn general_clip_images_fetch_hidden_temporal_child_at_viewer_scale() {
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_GENERAL_REGIONAL_FETCH").as_deref(),
        Ok("1")
    );
    verify_named_title_and_child(
        "general_clip_images_fetch_hidden_temporal_child_at_viewer_scale",
        Some(NamedPictureHistory::Child),
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NamedPictureHistory {
    Title,
    Child,
}

fn verify_named_title_and_child(test: &str, history: Option<NamedPictureHistory>) {
    use mondrian_core::{timeline_data::ClipContent, BasicTitle, ColorFrameAlpha};
    use mondrian_effects::convert_alpha_sample;
    use mondrian_renderer::BasicTitleRasterizer;

    const CHILD_RATE: Rational = Rational::FPS_30;
    const CHILD_CANVAS: Resolution = Resolution { width: 144, height: 104 };
    const CUT: i64 = 5;
    const MIX: f32 = 0.25;
    // Explicit canonical rectangle used by the native probe's regional mode.
    // Preview pixels have top-left storage. The OFX canonical Y axis points up.
    const FOREGROUND_REGION: [f64; 4] = [-12.5, 42.5, 44.5, 62.5];
    let regional = std::env::var("MONDRIAN_OPENFX_GENERAL_REGIONAL_FETCH").as_deref() == Ok("1");
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification(test);
    let (binary, kind) = register_general_fixture();
    let directory = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            directory.path().join("named-pictures.mdp"),
            "Named child and title",
            CANVAS[0],
            CANVAS[1],
            RATE,
        )
        .unwrap();
    let root = state.active_sequence_id().unwrap();
    let asset = state.create_solid_color_asset(Some("Named picture colors")).unwrap();
    let child = state.new_sequence("Independent child clock").unwrap();
    let mut settings = state.active_sequence().unwrap().settings.clone();
    settings.frame_rate = CHILD_RATE;
    settings.resolution = CHILD_CANVAS;
    settings.preview.resolution_scale = 1.;
    state
        .update_sequence_identity_and_settings(child, "Independent child clock", settings)
        .unwrap();
    let child_time = |frame| TimelineTime::new(frame * CHILD_RATE.den, CHILD_RATE.num).unwrap();
    state
        .commit_active_sequence_edit("Two source cells", |sequence| {
            let track = &mut sequence.video_tracks[0];
            // Integer placement gives a known transparent border at both grids.
            // The frame-8 request at +1/2 crosses the child cut at frame 5.
            for (start, end, color) in [
                (0, CUT, 0x396FA5),
                (CUT, i64::from(SOURCE_FRAMES), 0xA57139),
            ] {
                let mut source = Clip::new_solid_color(
                    asset,
                    Color::from_hex(color),
                    child_time(start),
                    child_time(end - start),
                )?;
                source.transform.set_position(glam::Vec2::new(14., 10.));
                track.add_clip(source)?;
            }
            Ok(())
        })
        .unwrap();
    let child_export = snapshot(&state);
    state.switch_active_sequence(root).unwrap();
    let font = std::env::var("MONDRIAN_OPENFX_TITLE_FONT_FAMILY").unwrap();
    let duration = quarter(4 * i64::from(SOURCE_FRAMES));
    let solid = Clip::new_solid_color(
        asset,
        Color::from_hex(0x25496D),
        TimelineTime::ZERO,
        duration,
    )
    .unwrap();
    let clip = solid.id;
    let mut nested = Clip::new_nested_sequence(child, TimelineTime::ZERO, duration, None).unwrap();
    nested.transform.set_position(glam::Vec2::new(420., 300.));
    let nested_id = nested.id;
    let mut title = Clip::new_basic_title("MW", font, TimelineTime::ZERO, duration).unwrap();
    title.transform.set_position(glam::Vec2::new(350., 250.));
    let title_id = title.id;
    let mut foreground = Track::new_video("Named child only");
    let mut detail = Track::new_video("Named title only");
    let (foreground_id, detail_id) = (foreground.id, detail.id);
    state
        .commit_active_sequence_edit("Named child and title fixture", |sequence| {
            foreground.add_clip(nested)?;
            detail.add_clip(title)?;
            sequence.video_tracks[0].add_clip(solid)?;
            sequence.video_tracks.extend([foreground, detail]);
            Ok(())
        })
        .unwrap();
    assert!(state.set_track_visible(foreground_id, false).unwrap());
    assert!(state.set_track_visible(detail_id, false).unwrap());
    super::title::write_title(
        &mut state,
        title_id,
        &[
            (BasicTitle::FONT_SIZE_PATH, PropertyValue::Float(36.)),
            (
                BasicTitle::FILL_PATH,
                PropertyValue::Color(Color { r: 0.75, g: 0.25, b: 1.25, a: 0.7 }),
            ),
        ],
    );
    if history == Some(NamedPictureHistory::Title) {
        super::title::write_title(
            &mut state,
            title_id,
            &[
                (
                    BasicTitle::HORIZONTAL_ALIGN_PATH,
                    PropertyValue::Enum("center".into()),
                ),
                (
                    BasicTitle::VERTICAL_ALIGN_PATH,
                    PropertyValue::Enum("center".into()),
                ),
            ],
        );
        let font_size = state
            .active_sequence()
            .unwrap()
            .find_clip(title_id)
            .unwrap()
            .intrinsic_parameter_bag()
            .address_for_path(BasicTitle::FONT_SIZE_PATH)
            .unwrap();
        super::title::animate_title_input(
            &mut state,
            title_id,
            None,
            font_size,
            quarter(4 * EXPOSURE_END),
            [18., 42.],
        );
        keyframe_exposure(&mut state, title_id);
        add_past_frame_blend(&mut state, title_id, MIX);
    } else if history == Some(NamedPictureHistory::Child) {
        add_past_frame_blend(&mut state, nested_id, MIX);
    }
    let plain = snapshot(&state);
    install_temporal_plugin_catalog(
        &mut state,
        &binary,
        &kind,
        &directory.path().join("preferences.json"),
        crate::openfx_host::OpenFxContext::General,
    );
    let (id, _) = connect_general_fixture(&mut state, clip, kind);
    assert!(state
        .set_clip_effect_image_inputs(
            clip,
            id,
            Some(vec![
                EffectImageInput {
                    port: "Backdrop".into(),
                    source: EffectImageInputSource::Upstream
                },
                EffectImageInput {
                    port: "Foreground".into(),
                    source: EffectImageInputSource::ClipImage { clip_id: nested_id },
                },
                EffectImageInput {
                    port: "Detail".into(),
                    source: EffectImageInputSource::ClipImage { clip_id: title_id },
                },
            ]),
        )
        .unwrap());
    let sequence = state.active_sequence().unwrap();
    let contract = PreparedVisualProgram::prepare(sequence).unwrap().materialization_contract();
    let color = sequence
        .settings
        .root_program_color_context(state.project_color_environment())
        .unwrap()
        .working_color_space();
    let ClipContent::BasicTitle { title } = &sequence.find_clip(title_id).unwrap().content else {
        panic!("actual named title");
    };
    let title = title.clone();
    let export = snapshot(&state);
    let mut rasterizer = BasicTitleRasterizer::new();
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        for (scale, child_scale, divisor) in [(1., 1., 1), (0.5, 0.5, 2), (0.5, 1., 2)] {
            state
                .dispatch_action(
                    ProductAction::Viewer(ViewerProductAction::SetPreviewResolutionScale(
                        ViewerSetPreviewResolutionScalePayload { scale },
                    ))
                    .into_external_action(),
                )
                .unwrap();
            let sequence = state.sequence_by_id(child).unwrap();
            let mut settings = sequence.settings.clone();
            settings.preview.resolution_scale = child_scale;
            state
                .update_sequence_identity_and_settings(child, sequence.name.clone(), settings)
                .unwrap();
            let sequence = state.active_sequence().unwrap();
            let (width, height) = preview_dimensions_for_snapshot(
                &state.preview_execution_snapshot(Instant::now()),
                sequence,
                PreviewRasterRequirement::Viewer,
            );
            assert_eq!([width, height], CANVAS.map(|side| side / divisor));
            let target = Resolution { width, height };
            let child_target = Resolution {
                width: CHILD_CANVAS.width / divisor,
                height: CHILD_CANVAS.height / divisor,
            };
            let child_frames = [CUT - 1, CUT].map(|frame| {
                mondrian_export::queue::export_visual_frame_validation(
                    &child_export,
                    frame,
                    child_target,
                )
                .unwrap()
                .working_frame
            });
            assert_ne!(child_frames[0], child_frames[1]);
            let mut raster_at = |tick| {
                rasterizer
                    .rasterize(
                        &title.evaluate(quarter(tick)).unwrap(),
                        contract.author_resolution(),
                        contract.title_safe_margin(),
                        target,
                        color,
                        contract.sample_aspect_ratio(),
                    )
                    .unwrap()
            };
            let raster = raster_at(0);
            let glyphs = raster.frame().rgba_f32();
            assert!(glyphs.width < width && glyphs.height < height);
            assert!(glyphs.data.iter().any(|p| p[3] > 0. && p[3] < 0.7));
            let backdrop =
                mondrian_export::queue::export_visual_frame_validation(&plain, FRAMES[0], target)
                    .unwrap()
                    .working_frame;
            let backdrop = backdrop.rgba_f32();
            let mut crossed_cut = false;
            for frame in FRAMES {
                let title_history = (history == Some(NamedPictureHistory::Title)).then(|| {
                    // Detail requests frame - 1/4; the history effect reads
                    // one more frame back on that same authored clock.
                    let ticks = [4 * frame - 1, 4 * frame - 5];
                    let rasters = ticks.map(&mut raster_at);
                    let [current, past] = rasters.each_ref().map(|raster| raster.metadata());
                    assert_ne!(
                        (current.sampled_origin(), current.extent()),
                        (past.sampled_origin(), past.extent())
                    );
                    let gains =
                        ticks.map(|tick| 2_f32.powf(tick as f32 / (4 * EXPOSURE_END) as f32));
                    (rasters, gains)
                });
                let (preview, feedback) =
                    acquire_working_at(runtime, &mut state, frame, Some(target));
                let actual = preview.rgba_f32();
                assert_eq!([actual.width, actual.height], [width, height]);
                // Foreground requests frame + 1/2. Project that instant and
                // its one-frame history directly onto the independent child clock.
                let cells = [4 * frame + 2, 4 * frame - 2].map(|tick| {
                    let child_frame = (tick * CHILD_RATE.num * RATE.den)
                        .div_euclid(4 * RATE.num * CHILD_RATE.den);
                    usize::from(child_frame >= CUT)
                });
                crossed_cut |= cells[0] != cells[1];
                let [foreground, past] = cells.map(|cell| child_frames[cell].rgba_f32());
                for (index, value) in actual.data.iter().enumerate() {
                    let (x, y) = (index % width as usize, index / width as usize);
                    let [a, mut b, prior, c] = [backdrop, foreground, past, glyphs].map(|source| {
                        if x >= source.width as usize || y >= source.height as usize {
                            return [0.; 4];
                        }
                        convert_alpha_sample(
                            source.data[y * source.width as usize + x],
                            source.alpha,
                            ColorFrameAlpha::StraightFloat,
                        )
                        .unwrap()
                    });
                    if history == Some(NamedPictureHistory::Child) {
                        b = picture_history_sample(b, prior, [1.; 2], MIX);
                    }
                    let c = title_history.as_ref().map_or(c, |(rasters, gains)| {
                        title_history_sample(rasters, *gains, MIX, [x, y])
                    });
                    if regional {
                        let [left, bottom, right, top] = FOREGROUND_REGION;
                        let canonical_x = (x as f64 + 0.5) * f64::from(divisor);
                        let canonical_y =
                            ((height as usize - 1 - y) as f64 + 0.5) * f64::from(divisor);
                        if !(left..right).contains(&canonical_x)
                            || !(bottom..top).contains(&canonical_y)
                        {
                            b = [0.; 4];
                        }
                    }
                    let value = associated_sample(*value, actual.alpha);
                    for lane in 0..3 {
                        let expected = (a[lane] + 2. * b[lane] + 3. * c[lane]) * 1.5 * 0.6;
                        assert!((value[lane] - expected).abs() < 2e-5,
                            "scale={scale}, child scale={child_scale}, frame={frame}, pixel=({x},{y}), lane={lane}: {} != {expected}", value[lane]);
                    }
                    assert!((value[3] - 0.6).abs() < 1e-6);
                }
                if divisor == 1 {
                    assert_eq!(
                        preview,
                        mondrian_export::queue::export_visual_frame_validation(
                            &export, frame, target
                        )
                        .unwrap()
                        .working_frame
                    );
                }
                assert_eq!(feedback.len(), 1);
                let receipt = feedback.iter().next().unwrap();
                assert_eq!(receipt.occurrence_id(), id.into());
                assert_eq!(
                    [receipt.preparation.width, receipt.preparation.height],
                    [width, height]
                );
            }
            assert!(crossed_cut, "the fractional history straddles a child cut");
        }
    });
    state.close_project().unwrap();
    drop(state);
    drop(directory);
}

fn title_history_sample(
    rasters: &[mondrian_renderer::BasicTitleRasterFrame; 2],
    gains: [f32; 2],
    mix: f32,
    [x, y]: [usize; 2],
) -> [f32; 4] {
    let [current, past] = rasters.each_ref().map(|raster| raster.sampled_origin());
    // Sample both original crops in author-raster coordinates. The completed
    // named picture starts at the top-left of their union before placement.
    let author_x = x as i64 + i64::from(current[0].min(past[0]));
    let author_y = y as i64 + i64::from(current[1].min(past[1]));
    let [current, past] = rasters.each_ref().map(|raster| {
        let [left, top] = raster.sampled_origin();
        let pixels = raster.frame().rgba_f32();
        let x = author_x - i64::from(left);
        let y = author_y - i64::from(top);
        if (0..i64::from(pixels.width)).contains(&x) && (0..i64::from(pixels.height)).contains(&y) {
            pixels.data[y as usize * pixels.width as usize + x as usize]
        } else {
            [0.; 4]
        }
    });
    picture_history_sample(current, past, gains, mix)
}

fn picture_history_sample(
    current: [f32; 4],
    past: [f32; 4],
    gains: [f32; 2],
    mix: f32,
) -> [f32; 4] {
    let weights = [(1. - mix) * current[3], mix * past[3]];
    let alpha = weights[0] + weights[1];
    if alpha == 0. {
        return [0.; 4];
    }
    let mut output = [0., 0., 0., alpha];
    for lane in 0..3 {
        output[lane] =
            (current[lane] * gains[0] * weights[0] + past[lane] * gains[1] * weights[1]) / alpha;
    }
    output
}

#[test]
#[ignore = "requires GeneralProbe upstream, same-source normal Product and OCIO"]
fn general_adjustment_upstream_borrows_the_ordered_current_canvas() {
    use mondrian_timeline::clip::Transform2D;

    const TEST: &str = "general_adjustment_upstream_borrows_the_ordered_current_canvas";
    const MIX: f32 = 0.25;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification(TEST);
    let (binary, kind) = register_general_fixture();
    let directory = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            directory.path().join("ordered-adjustment.mdp"),
            "Adjustment original canvas",
            CANVAS[0],
            CANVAS[1],
            RATE,
        )
        .unwrap();
    state
        .dispatch_action(
            ProductAction::Viewer(ViewerProductAction::SetPreviewResolutionScale(
                ViewerSetPreviewResolutionScalePayload { scale: 1. },
            ))
            .into_external_action(),
        )
        .unwrap();
    let solid = state.create_solid_color_asset(Some("Ordered source colors")).unwrap();
    let adjust = state.create_adjustment_layer_asset(Some("Named Adjustment")).unwrap();
    let length = quarter(4 * i64::from(SOURCE_FRAMES));
    let make_solid = |color, xy| {
        let mut clip = Clip::new_solid_color(solid, color, TimelineTime::ZERO, length).unwrap();
        clip.transform.set_position(glam::Vec2::from_array(xy));
        clip
    };
    let base = make_solid(Color::from_hex(0x204A75), [0., 0.]);
    let lower = make_solid(Color::from_hex(0x37754D), [36., 16.]);
    let adjustment = Clip::new_adjustment_layer(adjust, quarter(4), length).unwrap();
    let id = adjustment.id;
    let upper = make_solid(Color { r: 0.6, g: 0.25, b: 0.15, a: 0.4 }, [92., 0.]);
    let plate = make_solid(Color::from_hex(0x793462), [0., 0.]);
    let plate_id = plate.id;
    let mut tracks =
        ["Lower shape", "Adjustment", "Upper overlay", "Named plate"].map(Track::new_video);
    for (track, clip) in tracks.iter_mut().zip([lower, adjustment, upper, plate]) {
        track.add_clip(clip).unwrap();
    }
    let [lower, _, upper, plate] = tracks.each_ref().map(|track| track.id);
    let bottom = state.active_sequence().unwrap().video_tracks[0].id;
    state
        .commit_active_sequence_edit("Ordered input fixture", |sequence| {
            sequence.video_tracks[0].add_clip(base)?;
            sequence.video_tracks.extend(tracks);
            Ok(())
        })
        .unwrap();
    assert!(state.set_track_visible(plate, false).unwrap());
    let bag = state
        .active_sequence()
        .unwrap()
        .find_clip(id)
        .unwrap()
        .intrinsic_parameter_bag();
    state
        .dispatch_action(
            ProductAction::Clip(ClipProductAction::WriteParameterValues(Box::new(
                ClipWriteParameterValuesPayload {
                    clip_id: id,
                    writes: vec![ParameterValueWrite::Value {
                        parameter: bag.address_for_path(Transform2D::OPACITY_PATH).unwrap(),
                        value: PropertyValue::Float(MIX),
                    }],
                },
            )))
            .into_external_action(),
        )
        .unwrap();
    let reference = |tracks: &[mondrian_core::TrackId]| {
        let mut plain = state.active_sequence().unwrap().clone();
        plain.video_tracks.retain(|track| tracks.contains(&track.id));
        for track in &mut plain.video_tracks {
            track.is_visible = true;
        }
        crate::app::exporting::capture_timeline_export_snapshot(
            &state,
            plain,
            vec![],
            mondrian_export::preset::TimelineExportRange::WorkArea {
                start_frame: 0,
                end_frame_exclusive: i64::from(SOURCE_FRAMES),
            },
            false,
        )
        .unwrap()
    };
    let [lower_reference, upper_reference, plate_reference] = [
        reference(&[bottom, lower]),
        reference(&[upper]),
        reference(&[plate]),
    ];
    install_temporal_plugin_catalog(
        &mut state,
        &binary,
        &kind,
        &directory.path().join("preferences.json"),
        crate::openfx_host::OpenFxContext::General,
    );
    keyframe_exposure(&mut state, id);
    let trim = TimelineTime::new(RATE.den, 3 * RATE.num).unwrap();
    state
        .commit_active_sequence_edit("Trim the authored Adjustment", |sequence| {
            sequence.find_clip_mut(id).unwrap().clip_time_in = trim;
            Ok(())
        })
        .unwrap();
    let (effect, _) = connect_general_fixture(&mut state, id, kind);
    let inputs = [
        EffectImageInput {
            port: "Backdrop".into(),
            source: EffectImageInputSource::Upstream,
        },
        EffectImageInput {
            port: "Foreground".into(),
            source: EffectImageInputSource::ClipImage { clip_id: plate_id },
        },
        EffectImageInput {
            port: "Detail".into(),
            source: EffectImageInputSource::ClipImage { clip_id: plate_id },
        },
    ];
    assert!(state.set_clip_effect_image_inputs(id, effect, Some(inputs.into())).unwrap());
    let export = snapshot(&state);
    let target = state.active_sequence().unwrap().settings.resolution;
    let render = |snapshot, frame| {
        mondrian_export::queue::export_visual_frame_validation(snapshot, frame, target)
            .unwrap()
            .working_frame
    };
    let lower = render(&lower_reference, FRAMES[0]);
    let upper = render(&upper_reference, FRAMES[0]);
    let plate = render(&plate_reference, FRAMES[0]);
    let bases = [&lower, &upper, &plate].map(|frame| frame.rgba_f32());
    assert!(bases[0].data.windows(2).any(|pair| pair[0] != pair[1]));
    assert!(bases[1].data.iter().any(|pixel| pixel[3] > 0. && pixel[3] < 1.));
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        for frame in FRAMES {
            let (preview, feedback) = acquire_working(runtime, &mut state, frame);
            let gain = 2_f32.powf((frame as f32 - 1. + 1. / 3.) / EXPOSURE_END as f32);
            let actual = preview.rgba_f32();
            assert_eq!([actual.width, actual.height], CANVAS);
            for (index, pixel) in actual.data.iter().enumerate() {
                let [base, upper, plate] =
                    bases.map(|source| associated_sample(source.data[index], source.alpha));
                let expected: [f32; 4] = std::array::from_fn(|lane| {
                    let processed = if lane == 3 {
                        0.6
                    } else {
                        (base[lane] * gain + 5. * plate[lane]) * 1.5 * 0.6
                    };
                    upper[lane] + (1. - upper[3]) * (base[lane] * (1. - MIX) + processed * MIX)
                });
                let actual = associated_sample(*pixel, actual.alpha);
                for (lane, expected) in expected.into_iter().enumerate() {
                    assert!(
                        (actual[lane] - expected).abs() < 2e-5,
                        "frame={frame} pixel={index} lane={lane}: {} != {expected}",
                        actual[lane]
                    );
                }
            }
            assert_eq!(preview, render(&export, frame));
            assert_eq!(feedback.len(), 1);
            assert_eq!(
                feedback.iter().next().unwrap().occurrence_id(),
                effect.into()
            );
        }
    });
    state.close_project().unwrap();
}

#[test]
#[ignore = "requires GeneralProbe upstream, same-source normal Product, FFmpeg and OCIO"]
fn general_nested_adjustment_upstream_stays_in_the_child_canvas() {
    use mondrian_export::preset::TimelineExportRange;
    use mondrian_timeline::clip::Transform2D;

    const CHILD_RATE: Rational = Rational::FPS_30;
    const MIX: f32 = 0.375;
    // The first 50 fps placement starts at root frame 1 from child frame 1.
    // The second starts at root frame 7 from child frame 5. The 30 fps child
    // uses the covering frame. A backward request returns to the first path.
    const SAMPLES: [(i64, i64); 4] = [(2, 1), (5, 3), (8, 5), (5, 3)];
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification("general_nested_adjustment_upstream_stays_in_the_child_canvas");
    let (binary, kind) = register_general_fixture();
    let directory = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            directory.path().join("nested-adjustment.mdp"),
            "Nested Adjustment",
            CANVAS[0],
            CANVAS[1],
            RATE,
        )
        .unwrap();
    state
        .dispatch_action(
            ProductAction::Viewer(ViewerProductAction::SetPreviewResolutionScale(
                ViewerSetPreviewResolutionScalePayload { scale: 1. },
            ))
            .into_external_action(),
        )
        .unwrap();
    let root = state.active_sequence_id().unwrap();
    let target = state.active_sequence().unwrap().settings.resolution;
    let solid = state.create_solid_color_asset(Some("Distinct canvas colors")).unwrap();
    let adjust = state.create_adjustment_layer_asset(Some("Child Adjustment")).unwrap();
    state
        .commit_active_sequence_edit("Place the parent background", |sequence| {
            sequence.video_tracks[0].add_clip(Clip::new_solid_color(
                solid,
                Color::from_hex(0x843461),
                TimelineTime::ZERO,
                quarter(4 * i64::from(SOURCE_FRAMES)),
            )?)
        })
        .unwrap();
    let parent_reference = snapshot(&state);
    let parent = mondrian_export::queue::export_visual_frame_validation(
        &parent_reference,
        SAMPLES[0].0,
        target,
    )
    .unwrap()
    .working_frame;
    let parent = parent.rgba_f32();
    assert!(parent.data.iter().all(|pixel| pixel[3] == 1.));

    let child = state.new_sequence("Child clock and canvas").unwrap();
    let mut settings = state.active_sequence().unwrap().settings.clone();
    settings.frame_rate = CHILD_RATE;
    settings.resolution = target;
    settings.preview.resolution_scale = 1.;
    state
        .update_sequence_identity_and_settings(child, "Child clock and canvas", settings)
        .unwrap();
    let tick = |tick| TimelineTime::new(tick * CHILD_RATE.den, 4 * CHILD_RATE.num).unwrap();
    let media = encode_media(directory.path());
    let info = mondrian_media::probe_media_info(&media).unwrap();
    let asset = commit_preview_test_media(state.asset_library().unwrap(), media, info);
    state
        .commit_active_sequence_edit("Place child backdrop sources", |sequence| {
            let track = &mut sequence.video_tracks[0];
            // The FFV1 Clip is present only for the first backward fetch.
            track.add_clip(Clip::new(asset, TimelineTime::ZERO, tick(4))?)?;
            let end = 4 * i64::from(SOURCE_FRAMES);
            for (start, stop, color) in [
                (4, 13, Color { r: 0.2, g: 0.48, b: 0.64, a: 0.4 }),
                (13, end, Color { r: 0.52, g: 0.67, b: 0.15, a: 0.55 }),
            ] {
                track.add_clip(Clip::new_solid_color(
                    solid,
                    color,
                    tick(start),
                    tick(stop - start),
                )?)?;
            }
            Ok(())
        })
        .unwrap();
    let requests = |frame| [4 * frame, 4 * frame + 2, 4 * frame - 1];
    let sources = reference_ticks(
        &state,
        state.active_sequence().unwrap().clone(),
        SAMPLES.into_iter().flat_map(|(_, child)| requests(child)),
    );
    assert_ne!(
        sources[&3], sources[&4],
        "the backward fetch crosses the media cut"
    );
    assert_ne!(
        sources[&12], sources[&14],
        "the forward fetch crosses a fractional cut"
    );
    assert!(sources[&4].rgba_f32().data.iter().all(|pixel| pixel[3] < 1.));

    let mut adjustment =
        Clip::new_adjustment_layer(adjust, tick(4), tick(4 * (i64::from(SOURCE_FRAMES) - 1)))
            .unwrap();
    let clip = adjustment.id;
    adjustment.clip_time_in = TimelineTime::new(CHILD_RATE.den, 3 * CHILD_RATE.num).unwrap();
    adjustment
        .transform
        .apply_property_mutation(mondrian_core::PropertyMutation::SetStaticValue {
            path: Transform2D::OPACITY_PATH.into(),
            value: PropertyValue::Float(MIX),
        })
        .unwrap();
    state
        .commit_active_sequence_edit("Place the child Adjustment", |sequence| {
            let mut track = Track::new_video("Child Adjustment");
            track.add_clip(adjustment)?;
            sequence.video_tracks.push(track);
            Ok(())
        })
        .unwrap();
    install_temporal_plugin_catalog(
        &mut state,
        &binary,
        &kind,
        &directory.path().join("preferences.json"),
        crate::openfx_host::OpenFxContext::General,
    );
    let (id, _) = connect_general_fixture(&mut state, clip, kind);
    state.switch_active_sequence(root).unwrap();
    state
        .commit_active_sequence_edit(
            "Place two independently clocked child occurrences",
            |sequence| {
                let mut track = Track::new_video("Child occurrences");
                for (start, end, origin) in [(1, 6, 1), (7, i64::from(SOURCE_FRAMES), 5)] {
                    let mut placement = Clip::new_nested_sequence(
                        child,
                        quarter(4 * start),
                        quarter(4 * (end - start)),
                        None,
                    )?;
                    placement.set_source_origin(tick(4 * origin))?;
                    track.add_clip(placement)?;
                }
                sequence.video_tracks.push(track);
                Ok(())
            },
        )
        .unwrap();
    let export = crate::app::exporting::capture_timeline_export_snapshot(
        &state,
        state.active_sequence().unwrap().clone(),
        state.export_sequences_snapshot(),
        TimelineExportRange::WorkArea {
            start_frame: SAMPLES[0].0,
            end_frame_exclusive: SAMPLES[2].0 + 1,
        },
        false,
    )
    .unwrap();

    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        for (frame, child_frame) in SAMPLES {
            let (preview, root_feedback, prepared) =
                acquire_working_with_preparation_feedback(runtime, &mut state, frame, None);
            let actual = preview.rgba_f32();
            assert_eq!([actual.width, actual.height], CANVAS);
            let input = requests(child_frame).map(|sample| sources[&sample].rgba_f32());
            for (index, &pixel) in actual.data.iter().enumerate() {
                let [current, next, prior] =
                    input.map(|src| associated_sample(src.data[index], src.alpha));
                let background = associated_sample(parent.data[index], parent.alpha);
                let actual = associated_sample(pixel, actual.alpha);
                let coverage = current[3] * (1. - MIX) + 0.6 * MIX;
                for lane in 0..3 {
                    let read = |p: [f32; 4]| if p[3] == 0. { 0. } else { p[lane] / p[3] };
                    let processed =
                        (read(current) + 2. * read(next) + 3. * read(prior)) * 1.5 * 0.6;
                    let expected = current[lane] * (1. - MIX)
                        + processed * MIX
                        + background[lane] * (1. - coverage);
                    assert!(
                        (actual[lane] - expected).abs() < 2e-5,
                        "parent={frame} child={child_frame} pixel={index} lane={lane}: {} != {expected}",
                        actual[lane]
                    );
                }
                assert_eq!(actual[3], 1.);
            }
            assert_eq!(
                preview,
                mondrian_export::queue::export_visual_frame_validation(&export, frame, target)
                    .unwrap()
                    .working_frame,
            );
            assert!(
                root_feedback.is_empty(),
                "the parent pass has no native processor"
            );
            let prepared = prepared.unwrap_or_else(|| {
                panic!("parent frame {frame}, child {child_frame}: no accepted child feedback")
            });
            assert!(matches!(
                prepared.scope.key,
                Some(crate::app::preview_processor_feedback::PreviewProcessorWorkKey::Visual(_))
            ));
            assert_eq!(prepared.feedback.len(), 1);
            assert_eq!(
                prepared.feedback.iter().next().unwrap().occurrence_id(),
                id.into()
            );
        }
    });
    state.close_project().unwrap();
}

#[test]
#[ignore = "requires GeneralProbe upstream, normal Product, FFV1, OCIO and Float32 EXR publication"]
fn general_adjustment_upstream_fetches_the_historical_ordered_canvas() {
    use crate::app::exporting::TimelineExportRequest;
    use mondrian_export::preset::{
        ExportAlphaMode, ExportColorTarget, ExportOutputPolicy, ExportParameter, ExportPreset,
        TimelineExportRange,
    };
    use mondrian_export::queue::{ExportPublicationState, JobStatus};
    use mondrian_timeline::clip::Transform2D;

    const MIX: f32 = 0.25;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification("general_adjustment_upstream_fetches_the_historical_ordered_canvas");
    let (binary, kind) = register_general_fixture();
    let directory = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            directory.path().join("historical-adjustment.mdp"),
            "Adjustment historical canvas",
            CANVAS[0],
            CANVAS[1],
            RATE,
        )
        .unwrap();
    state
        .dispatch_action(
            ProductAction::Viewer(ViewerProductAction::SetPreviewResolutionScale(
                ViewerSetPreviewResolutionScalePayload { scale: 1. },
            ))
            .into_external_action(),
        )
        .unwrap();
    let solid = state.create_solid_color_asset(Some("Ordered source colors")).unwrap();
    let adjust = state.create_adjustment_layer_asset(Some("Historical Adjustment")).unwrap();
    let length = 4 * i64::from(SOURCE_FRAMES);
    let start_frame = FRAMES[0];
    let first_cut = 4 * start_frame;
    let second_cut = 4 * FRAMES[1] + 1;
    let make_solid = |color, start, end, xy| {
        let mut clip =
            Clip::new_solid_color(solid, color, quarter(start), quarter(end - start)).unwrap();
        clip.transform.set_position(glam::Vec2::from_array(xy));
        clip
    };
    let base = make_solid(
        Color { r: 0.2, g: 0.38, b: 0.62, a: 0.5 },
        0,
        length,
        [0., 0.],
    );
    // This media Clip ends exactly where the Adjustment begins. It can be
    // read by the past request, including in a one-frame export at the cut.
    let media = encode_media(directory.path());
    let info = mondrian_media::probe_media_info(&media).unwrap();
    let asset = commit_preview_test_media(state.asset_library().unwrap(), media, info);
    let mut past = Clip::new(asset, TimelineTime::ZERO, quarter(first_cut)).unwrap();
    past.transform.set_position(glam::Vec2::new(48., 24.));
    past.transform
        .apply_property_mutation(mondrian_core::PropertyMutation::SetStaticValue {
            path: Transform2D::OPACITY_PATH.into(),
            value: PropertyValue::Float(0.5),
        })
        .unwrap();
    let present = make_solid(
        Color { r: 0.18, g: 0.68, b: 0.31, a: 0.35 },
        1,
        second_cut,
        [24., 12.],
    );
    let adjustment =
        Clip::new_adjustment_layer(adjust, quarter(first_cut), quarter(length - first_cut))
            .unwrap();
    let clip = adjustment.id;
    // Equal starts put this ordinary Clip after the Adjustment in the same
    // Track. It belongs to the final frame and is absent from all its inputs.
    let overlay = make_solid(
        Color { r: 0.52, g: 0.29, b: 0.12, a: 0.4 },
        first_cut,
        length,
        [90., 0.],
    );
    let overlay_id = overlay.id;
    let mut ordered = Track::new_video("Overlapping layers on one Track");
    for layer in [past, present, adjustment, overlay] {
        ordered.add_clip(layer).unwrap();
    }
    state
        .commit_active_sequence_edit("Place the historical Adjustment fixture", |sequence| {
            sequence.video_tracks[0].add_clip(base)?;
            sequence.video_tracks.push(ordered);
            Ok(())
        })
        .unwrap();
    let opacity = state
        .active_sequence()
        .unwrap()
        .find_clip(clip)
        .unwrap()
        .intrinsic_parameter_bag()
        .address_for_path(Transform2D::OPACITY_PATH)
        .unwrap();
    state
        .dispatch_action(
            ProductAction::Clip(ClipProductAction::WriteParameterValues(Box::new(
                ClipWriteParameterValuesPayload {
                    clip_id: clip,
                    writes: vec![ParameterValueWrite::Value {
                        parameter: opacity,
                        value: PropertyValue::Float(MIX),
                    }],
                },
            )))
            .into_external_action(),
        )
        .unwrap();
    // Independent effect-free references. Their quarter-frame grid selects
    // exact author time without using the native adapter's clock inversion.
    let reference = |overlay_only| {
        let mut plain = state.active_sequence().unwrap().clone();
        plain.settings.frame_rate = Rational::new(4 * RATE.num, RATE.den);
        for track in &mut plain.video_tracks {
            track.clips.retain(|c| c.id != clip && (c.id == overlay_id) == overlay_only);
        }
        crate::app::exporting::capture_timeline_export_snapshot(
            &state,
            plain,
            vec![],
            TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: length },
            false,
        )
        .unwrap()
    };
    let backdrop = reference(false);
    let overlay = reference(true);
    install_temporal_plugin_catalog(
        &mut state,
        &binary,
        &kind,
        &directory.path().join("preferences.json"),
        crate::openfx_host::OpenFxContext::General,
    );
    keyframe_exposure(&mut state, clip);
    let trim = TimelineTime::new(RATE.den, 3 * RATE.num).unwrap();
    state
        .commit_active_sequence_edit("Trim the authored Adjustment", |sequence| {
            sequence.find_clip_mut(clip).unwrap().clip_time_in = trim;
            Ok(())
        })
        .unwrap();
    let (id, _) = connect_general_fixture(&mut state, clip, kind);
    let target = state.active_sequence().unwrap().settings.resolution;
    let render = |snapshot, frame| {
        mondrian_export::queue::export_visual_frame_validation(snapshot, frame, target)
            .unwrap()
            .working_frame
    };
    let overlay = render(&overlay, 4 * start_frame);
    let expected = |frame, flatten_black| {
        let canvas = [0, 2, -1].map(|offset| render(&backdrop, 4 * frame + offset));
        let [current, next, prior] = canvas.each_ref().map(|frame| frame.rgba_f32());
        if frame == start_frame {
            assert_ne!(
                current.data, prior.data,
                "the past sample crosses the first cut"
            );
        } else if frame == FRAMES[1] {
            assert_ne!(
                current.data, next.data,
                "the future sample crosses the second cut"
            );
        }
        let gains = [0., 0.5, -0.25].map(|offset| {
            let time = (frame - start_frame) as f32 + 1. / 3. + offset;
            2_f32.powf(time / EXPOSURE_END as f32)
        });
        let overlay = overlay.rgba_f32();
        (0..current.data.len())
            .map(|index| {
                let mut base = associated_sample(current.data[index], current.alpha);
                if flatten_black {
                    base[3] = 1.;
                }
                let over = associated_sample(overlay.data[index], overlay.alpha);
                let sample = |source: &mondrian_core::WorkingRgbaF32Frame, lane| {
                    let associated = associated_sample(source.data[index], source.alpha);
                    if flatten_black {
                        associated[lane]
                    } else {
                        associated[lane] / associated[3]
                    }
                };
                std::array::from_fn(|lane| {
                    let processed = if lane == 3 {
                        0.6
                    } else {
                        (sample(current, lane) * gains[0]
                            + 2. * sample(next, lane) * gains[1]
                            + 3. * sample(prior, lane) * gains[2])
                            * 1.5
                            * 0.6
                    };
                    over[lane] + (1. - over[3]) * (base[lane] * (1. - MIX) + processed * MIX)
                })
            })
            .collect::<Vec<[f32; 4]>>()
    };
    let export = snapshot(&state);
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        for frame in FRAMES {
            let (preview, feedback) = acquire_working(runtime, &mut state, frame);
            let actual = preview.rgba_f32();
            let reference = expected(frame, false);
            assert_eq!([actual.width, actual.height], CANVAS);
            assert_eq!(actual.data.len(), reference.len());
            for (index, (&pixel, expected)) in actual.data.iter().zip(reference).enumerate() {
                let pixel = associated_sample(pixel, actual.alpha);
                for lane in 0..4 {
                    assert!(
                        (pixel[lane] - expected[lane]).abs() < 2e-5,
                        "frame={frame} pixel={index} lane={lane}: {} != {}",
                        pixel[lane],
                        expected[lane]
                    );
                }
            }
            assert_eq!(preview, render(&export, frame));
            assert_eq!(feedback.len(), 1);
            assert_eq!(feedback.iter().next().unwrap().occurrence_id(), id.into());
        }
    });

    // Exercise the actual opaque delivery compositor, encoding, and publication.
    let mut preset = ExportPreset::open_exr_float_sequence();
    preset.alpha_mode = ExportAlphaMode::FlattenBlack;
    preset.frame_rate = ExportParameter::Explicit(RATE);
    preset.color_target = ExportColorTarget::Colorimetric(match overlay.rgba_f32().color_space {
        WorkingColorSpace::LinearRec709 => ColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020 => ColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65 => ColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg => ColorSpace::AcesCg,
    });
    let output = directory.path().join("historical-adjustment.exrseq");
    let job_id = state
        .enqueue_timeline_export(TimelineExportRequest {
            preset,
            sequence_id: None,
            range: TimelineExportRange::WorkArea {
                start_frame,
                end_frame_exclusive: start_frame + 1,
            },
            output_path: output.clone(),
            output_policy: ExportOutputPolicy::CreateNew,
            broadcast_qc: None,
            regulatory_pse: None,
            frozen_ancillary: None,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let job = loop {
        state.poll_export_queue();
        let job = state.export_jobs_snapshot().into_iter().find(|job| job.id == job_id).unwrap();
        if job.status.is_terminal() {
            break job;
        }
        assert!(
            Instant::now() < deadline,
            "opaque Adjustment export did not settle: {job:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(matches!(job.status, JobStatus::Completed), "{job:?}");
    assert_eq!(job.publication, ExportPublicationState::Published);
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(output.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["output_pixel_format"], "gbrpf32le");
    assert_eq!(
        manifest["frame_contract"],
        serde_json::to_value(mondrian_export::ExportFrameContract::FloatMasterRgb32).unwrap()
    );
    let files = manifest["frames"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    let file = output.join(files[0]["file_name"].as_str().unwrap());
    let decoded = exr::prelude::read_all_flat_layers_from_file(&file).unwrap();
    assert_eq!(decoded.layer_data.len(), 1);
    let layer = &decoded.layer_data[0];
    assert_eq!(
        [layer.size.width(), layer.size.height()],
        CANVAS.map(|side| side as usize)
    );
    assert_eq!(layer.channel_data.list.len(), 3);
    let expected = expected(start_frame, true);
    for (lane, name) in ["R", "G", "B"].into_iter().enumerate() {
        let channel = layer.channel_data.list.iter().find(|c| c.name.to_string() == name).unwrap();
        let exr::image::FlatSamples::F32(samples) = &channel.sample_data else {
            panic!("opaque delivery must keep Float32 {name} storage");
        };
        assert_eq!(samples.len(), expected.len());
        for (index, (&sample, expected)) in samples.iter().zip(&expected).enumerate() {
            let rgb = expected[lane];
            assert!(
                (sample - rgb).abs() < 2e-5,
                "file pixel={index} {name}: {sample} != {rgb}"
            );
        }
    }
    state.close_project().unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
enum GainTransferComparison {
    Preview,
    #[cfg(target_os = "windows")]
    Dx12Preview,
    #[cfg(target_os = "macos")]
    Export,
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[derive(Clone, Copy)]
enum GainFrontierTransfer {
    Native,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Raster,
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
impl GainFrontierTransfer {
    fn upload_bytes(
        self,
        #[cfg_attr(target_os = "windows", allow(unused_variables))] extent: Resolution,
    ) -> u64 {
        match self {
            Self::Native => 0,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::Raster => {
                u64::from(extent.width)
                    * u64::from(extent.height)
                    * std::mem::size_of::<[f32; 4]>() as u64
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy)]
enum ExpectedOverlay {
    Commands,
    Unsupported,
}

struct DeviceGainPicture {
    project: Resolution,
    preview: Option<Resolution>,
    export: bool,
    patterned_media: bool,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    mixed_export: Option<GainFrontierTransfer>,
    #[cfg(target_os = "macos")]
    mixed_export: Option<(GainFrontierTransfer, ExpectedOverlay)>,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    comparison: Option<GainTransferComparison>,
}

const DEVICE_GAIN_SMOKE: DeviceGainPicture = DeviceGainPicture {
    project: Resolution { width: 32, height: 32 },
    preview: Some(Resolution { width: 32, height: 32 }),
    export: true,
    patterned_media: false,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    mixed_export: None,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    comparison: None,
};

const DEVICE_GAIN_MEDIA: DeviceGainPicture = DeviceGainPicture {
    project: Resolution { width: MEDIA[0], height: MEDIA[1] },
    preview: Some(Resolution { width: MEDIA[0], height: MEDIA[1] }),
    export: true,
    patterned_media: true,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    mixed_export: None,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    comparison: None,
};

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires the normal Product, Blackmagic Gain and explicit local Metal preference"]
fn blackmagic_metal_filter_runs_in_preview_and_publishes_float_exr() {
    qualify_blackmagic_metal(device_gain_picture());
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires the normal Product, Blackmagic Gain, FFmpeg and Metal"]
fn blackmagic_metal_preserves_media_rows_across_queued_export() {
    qualify_blackmagic_metal(DEVICE_GAIN_MEDIA);
}

#[cfg(target_os = "macos")]
fn qualify_blackmagic_metal(picture: DeviceGainPicture) {
    qualify_device_gain(
        crate::openfx_host::OpenFxRenderBackend::MetalBuffers,
        "metal",
        "MONDRIAN_OPENFX_METAL_GAIN_BINARY",
        "com.OpenFXSample.Gain",
        Some(0.5),
        DeviceGainPicture {
            mixed_export: Some((GainFrontierTransfer::Native, ExpectedOverlay::Commands)),
            ..picture
        },
    );
}

#[test]
#[ignore = "requires the normal Product, Blackmagic Gain and explicit local OpenCL preference"]
fn blackmagic_opencl_filter_runs_in_preview_and_publishes_float_exr() {
    qualify_device_gain(
        crate::openfx_host::OpenFxRenderBackend::OpenClBuffers,
        "opencl",
        "MONDRIAN_OPENFX_OPENCL_GAIN_BINARY",
        "com.OpenFXSample.Gain",
        Some(0.5),
        device_gain_picture(),
    );
}

#[test]
#[ignore = "requires the normal Product, OpenFX Support GPUGain and an OpenCL device"]
fn support_opencl_gpu_gain_runs_in_preview_and_publishes_float_exr() {
    qualify_support_gpu_gain(device_gain_picture());
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
#[test]
#[ignore = "requires official GPUGain, normal Product and physical Vulkan/OpenGL/OpenCL sharing"]
fn support_gpu_gain_uses_vulkan_frontier_in_preview_and_queued_float_exr() {
    qualify_support_gpu_gain(DeviceGainPicture {
        preview: None,
        mixed_export: Some(GainFrontierTransfer::Native),
        ..DEVICE_GAIN_MEDIA
    });
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires official GPUGain, physical Vulkan and OpenCL, and no DISPLAY"]
fn support_gpu_gain_raster_frontier_preserves_preview_and_queued_float_exr_without_glx() {
    assert!(
        std::env::var_os("DISPLAY").is_none(),
        "GLX must be unavailable for this gate"
    );
    qualify_support_gpu_gain(DeviceGainPicture {
        preview: None,
        mixed_export: Some(GainFrontierTransfer::Raster),
        ..DEVICE_GAIN_MEDIA
    });
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires official GPUGain, normal Product and physical DX12/OpenCL sharing"]
fn support_gpu_gain_uses_dx12_frontier_in_preview_and_queued_float_exr() {
    assert_eq!(std::env::var("WGPU_BACKEND").as_deref(), Ok("dx12"));
    qualify_support_gpu_gain(DeviceGainPicture {
        preview: None,
        mixed_export: Some(GainFrontierTransfer::Native),
        ..DEVICE_GAIN_MEDIA
    });
}

fn device_gain_picture() -> DeviceGainPicture {
    let (project, preview, export) =
        match std::env::var("MONDRIAN_OPENFX_GPU_GAIN_EXTENT").as_deref() {
            Err(std::env::VarError::NotPresent) => (
                DEVICE_GAIN_SMOKE.project,
                DEVICE_GAIN_SMOKE.preview,
                DEVICE_GAIN_SMOKE.export,
            ),
            Ok("1080p") => (Resolution::FHD, Some(Resolution::FHD), true),
            Ok("uhd") => (Resolution::UHD4K, Some(Resolution::UHD4K), true),
            Ok("dci4k") => (Resolution::DCI4K, Some(Resolution::DCI4K), true),
            Ok("uhd-preview") => (Resolution::UHD4K, Some(Resolution::UHD4K), false),
            Ok("uhd-half-preview") => (Resolution::UHD4K, Some(Resolution::FHD), false),
            Ok("uhd-export") => (Resolution::UHD4K, None, true),
            value => panic!("unknown MONDRIAN_OPENFX_GPU_GAIN_EXTENT {value:?}"),
        };
    DeviceGainPicture { project, preview, export, ..DEVICE_GAIN_SMOKE }
}

#[test]
#[ignore = "requires the normal Product, OpenFX Support GPUGain, FFmpeg and an OpenCL device"]
fn support_opencl_gain_preserves_media_rows_and_seek_frames() {
    qualify_support_gpu_gain(DEVICE_GAIN_MEDIA);
}

fn qualify_support_gpu_gain(picture: DeviceGainPicture) {
    qualify_device_gain(
        crate::openfx_host::OpenFxRenderBackend::OpenClBuffers,
        "opencl",
        "MONDRIAN_OPENFX_SUPPORT_GPU_GAIN_BINARY",
        "com.OpenFXSample.GPUGain",
        Some(0.5),
        picture,
    );
}

#[test]
#[ignore = "requires the normal Product, DeviceDepthProbe and a native GPU"]
fn device_half_filter_runs_in_preview_and_publishes_float_exr() {
    use crate::openfx_host::OpenFxRenderBackend;
    let preference = std::env::var("MONDRIAN_OPENFX_BACKEND").unwrap();
    let backend = match preference.as_str() {
        "metal" => OpenFxRenderBackend::MetalBuffers,
        "opencl" => OpenFxRenderBackend::OpenClBuffers,
        value => panic!("unknown device depth backend {value}"),
    };
    let picture = device_gain_picture();
    #[cfg(target_os = "macos")]
    let picture = if backend == OpenFxRenderBackend::MetalBuffers {
        // Only Float output can use the RGBA32Float IOSurface. Source depth
        // does not determine the transfer, and this probe has no Interact.
        let transfer = match std::env::var("MONDRIAN_OPENFX_DEVICE_HALF_CASE").unwrap().as_str() {
            "half-float" => GainFrontierTransfer::Native,
            "float-half" | "half-half" => GainFrontierTransfer::Raster,
            value => panic!("unknown device depth case {value}"),
        };
        DeviceGainPicture {
            mixed_export: Some((transfer, ExpectedOverlay::Unsupported)),
            ..picture
        }
    } else {
        picture
    };
    qualify_device_gain(
        backend,
        &preference,
        "MONDRIAN_OPENFX_DEVICE_HALF_BINARY",
        "org.mondrian.fixture.device-depth",
        None,
        picture,
    );
}

#[test]
#[ignore = "requires current normal Product and the owned OpenFX Custom state fixture"]
fn openfx_custom_state_round_trips_through_project_and_render() {
    const STATE: &str = "opaque-自定义\nline 2\t✓";
    use crate::openfx_host::{describe_openfx_selected, OpenFxContext, OpenFxParameterValue};

    let _guard = crate::app_ui::test_utils::theme_test_guard();
    ensure_test_ocio_loaded();
    let worker = crate::app::packaged_worker::discover_openfx_worker().unwrap();
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&worker, &binary).unwrap();
    let plugin = inspection.unique_plugin("uk.co.thefoundry.BasicGainPlugin").unwrap();
    let description =
        describe_openfx_selected(&worker, &inspection, plugin, OpenFxContext::Filter).unwrap();
    let custom = description.parameters.iter().find(|p| p.name == "state").unwrap();
    assert_eq!(
        custom.default_value,
        OpenFxParameterValue::Custom("opaque-default".into())
    );
    assert!(custom.secret && !custom.can_animate && custom.string_mode.is_none());
    assert!(!description.parameters.iter().any(|p| p.name == "transient"));
    let register = || {
        crate::openfx_effect::register_selected_openfx_version(
            &worker,
            &inspection,
            plugin,
            OpenFxContext::Filter,
        )
        .unwrap()
    };
    let kind = register();
    let directory = tempfile::tempdir().unwrap();
    let archive = directory.path().join("custom-reopen.mdp");
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            directory.path().join("custom.mdp"),
            "Custom State",
            16,
            16,
            RATE,
        )
        .unwrap();
    state
        .dispatch_action(
            ProductAction::Viewer(ViewerProductAction::SetPreviewResolutionScale(
                ViewerSetPreviewResolutionScalePayload { scale: 1.0 },
            ))
            .into_external_action(),
        )
        .unwrap();
    let asset = state.create_solid_color_asset(Some("Custom source")).unwrap();
    let clip = Clip::new_solid_color(
        asset,
        Color { r: 0.25, g: 0.5, b: 0.75, a: 1.0 },
        TimelineTime::ZERO,
        quarter(4 * i64::from(SOURCE_FRAMES)),
    )
    .unwrap();
    let clip_id = clip.id;
    state
        .commit_active_sequence_edit("Place Custom Source", |sequence| {
            sequence.video_tracks[0].add_clip(clip)?;
            Ok(())
        })
        .unwrap();
    let effect_id = state.add_effect_to_clip(clip_id, kind.clone()).unwrap();
    let property = |state: &AppState| {
        let node = effect(state, clip_id, effect_id);
        let state_path = mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path("state"),
        );
        let property = node.properties.property(&state_path).unwrap();
        assert!(property.descriptor.ui_metadata.hidden_in_inspector);
        assert!(!property.is_animated());
        (property.address(), property.evaluate(TimelineTime::ZERO))
    };
    let assert_frame = |runtime: &PreviewProductionRuntime<()>, state: &mut AppState, red| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        let (working, feedback) = acquire_working(runtime, state, FRAMES[0]);
        assert_eq!(feedback.len(), 1);
        let receipt = feedback.iter().next().unwrap();
        assert_eq!(receipt.occurrence_id(), effect_id.into());
        assert!(matches!(
            receipt.feedback.origin,
            mondrian_effects::EffectProcessorExecutionOrigin::SupervisedChild { .. }
        ));
        let pixels = working.rgba_f32();
        assert!(pixels.data.iter().all(|&pixel| pixel == [red, 0.25, 0.5, 1.0]));
        let target = state.active_sequence().unwrap().settings.resolution;
        let exported = mondrian_export::queue::export_visual_frame_validation(
            &snapshot(state),
            FRAMES[0],
            target,
        )
        .unwrap();
        assert_eq!(working, exported.working_frame);
        receipt.feedback.owner
    };

    let (parameter, default) = property(&state);
    assert_eq!(default, PropertyValue::Text("opaque-default".into()));
    let owner = with_preview_runtime(|runtime| {
        assert_frame(runtime, &mut state, 0.125);
        state
            .dispatch_action(
                ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(
                    Box::new(VisualEffectSetParameterValuePayload {
                        clip_id,
                        effect_id,
                        write: ParameterValueWrite::Value {
                            parameter,
                            value: PropertyValue::Text(STATE.into()),
                        },
                    }),
                ))
                .into_external_action(),
            )
            .unwrap();
        assert_frame(runtime, &mut state, 0.75)
    });
    assert_eq!(property(&state).1, PropertyValue::Text(STATE.into()));
    state.save_project_file_as(archive.clone()).unwrap();
    state.close_project().unwrap();
    drop(state);

    assert_eq!(register(), kind);
    let mut reopened = AppState::new();
    pin_standard_execution_resources(&mut reopened);
    reopened.open_project_file(archive).unwrap();
    assert_eq!(property(&reopened).1, PropertyValue::Text(STATE.into()));
    let restored = with_preview_runtime(|runtime| assert_frame(runtime, &mut reopened, 0.75));
    assert_ne!(restored, owner);
    reopened.close_project().unwrap();
}

fn qualify_device_gain(
    backend: crate::openfx_host::OpenFxRenderBackend,
    preference: &str,
    binary_env: &str,
    identifier: &str,
    authored_gain: Option<f64>,
    picture: DeviceGainPicture,
) {
    use crate::openfx_host::{describe_openfx_selected, OpenFxContext};

    let _guard = crate::app_ui::test_utils::theme_test_guard();
    ensure_test_ocio_loaded();
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_BACKEND").unwrap(),
        preference
    );
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os(binary_env).unwrap());
    assert_eq!(
        crate::app::packaged_worker::discover_openfx_worker().unwrap(),
        helper
    );
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection
        .plugins
        .iter()
        .find(|plugin| plugin.identifier == identifier)
        .unwrap_or_else(|| panic!("{identifier} is absent from {}", binary.display()));
    let description =
        describe_openfx_selected(&helper, &inspection, plugin, OpenFxContext::Filter).unwrap();
    assert_eq!(description.backend, backend);
    let kind = crate::openfx_effect::register_selected_openfx_version(
        &helper,
        &inspection,
        plugin,
        OpenFxContext::Filter,
    )
    .unwrap();
    let definition = mondrian_effects::effect_definition(&kind).unwrap();
    assert!(definition
        .extension_contract()
        .unwrap()
        .extension_version
        .ends_with(&format!(":{preference}")));

    let directory = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    match std::env::var("MONDRIAN_OPENFX_GPU_GAIN_PROFILE").as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("standard") => {
            pin_standard_execution_resources(&mut state);
        }
        Ok("professional") => {
            use crate::app::execution_resource_coordination::{
                ExecutionResourceCoordinator, MachineResourceProfile,
            };
            state.execution_resources = ExecutionResourceCoordinator::new(
                MachineResourceProfile::from_capacity(Some(32 * 1024 * 1024 * 1024), 8),
            );
        }
        value => panic!("unknown MONDRIAN_OPENFX_GPU_GAIN_PROFILE {value:?}"),
    }
    state
        .create_new_project_at(
            directory.path().join("gain.mdp"),
            "Device Gain",
            picture.project.width,
            picture.project.height,
            RATE,
        )
        .unwrap();
    if let Some(preview) = picture.preview {
        let scale = preview.width as f32 / picture.project.width as f32;
        state
            .dispatch_action(
                ProductAction::Viewer(ViewerProductAction::SetPreviewResolutionScale(
                    ViewerSetPreviewResolutionScalePayload { scale },
                ))
                .into_external_action(),
            )
            .unwrap();
    }
    let duration = quarter(4 * i64::from(SOURCE_FRAMES));
    let clip = if picture.patterned_media {
        let path = encode_media(directory.path());
        let info = mondrian_media::probe_media_info(&path).unwrap();
        let asset = commit_preview_test_media(state.asset_library().unwrap(), path, info);
        Clip::new(asset, TimelineTime::ZERO, duration)
    } else {
        let asset = state.create_solid_color_asset(Some("Gain source")).unwrap();
        let color = Color { r: 0.25, g: 0.5, b: 0.75, a: 1. };
        Clip::new_solid_color(asset, color, TimelineTime::ZERO, duration)
    }
    .unwrap();
    let clip_id = clip.id;
    state
        .commit_active_sequence_edit("Place Gain Source", |sequence| {
            sequence.video_tracks[0].add_clip(clip)?;
            Ok(())
        })
        .unwrap();
    let source = snapshot(&state);
    let id = state.add_effect_to_clip(clip_id, kind).unwrap();
    let gain = authored_gain.unwrap_or(1.0);
    if authored_gain.is_some() {
        let scale_label = &description.parameters.iter().find(|p| p.name == "scale").unwrap().label;
        let authored = effect(&state, clip_id, id);
        let (_, scale) = authored
            .properties
            .iter()
            .find(|(_, p)| p.descriptor.display_name == *scale_label)
            .unwrap();
        state
            .dispatch_action(
                ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(
                    Box::new(VisualEffectSetParameterValuePayload {
                        clip_id,
                        effect_id: id,
                        write: ParameterValueWrite::Value {
                            parameter: scale.address(),
                            value: PropertyValue::Double(gain),
                        },
                    }),
                ))
                .into_external_action(),
            )
            .unwrap();
    }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    if let Some(comparison) = picture.comparison {
        add_gain_gpu_tail(&mut state, clip_id);
        match comparison {
            GainTransferComparison::Preview => {
                gain_preview_perf::compare_transfers(&mut state, false)
            }
            #[cfg(target_os = "windows")]
            GainTransferComparison::Dx12Preview => {
                gain_preview_perf::compare_transfers(&mut state, true)
            }
            #[cfg(target_os = "macos")]
            GainTransferComparison::Export => {
                gain_export_perf::compare_transfers(&state, &source, gain)
            }
        }
        state.close_project().unwrap();
        return;
    }

    let measure = picture.project != DEVICE_GAIN_SMOKE.project;
    let export_during_preview = (picture.patterned_media
        || matches!(picture.project, Resolution::UHD4K | Resolution::DCI4K))
        && picture.preview.is_some()
        && picture.export;
    if let Some(preview_extent) = picture.preview {
        let render_source = |time| {
            mondrian_export::queue::export_visual_frame_validation(&source, time, preview_extent)
                .unwrap()
                .working_frame
        };
        let first = render_source(FRAMES[0]);
        let second = picture.patterned_media.then(|| render_source(FRAMES[1]));
        if let Some(second) = &second {
            let pixels = first.rgba_f32();
            let width = pixels.width as usize;
            assert_ne!(
                pixels.data,
                second.rgba_f32().data,
                "fixture must distinguish seek frames"
            );
            assert_ne!(
                &pixels.data[..width],
                &pixels.data[pixels.data.len() - width..],
                "fixture must distinguish vertical row order"
            );
        }
        with_preview_runtime(|runtime| {
            runtime.apply_resource_decision(&state.execution_resource_decision().preview);
            let export = snapshot(&state);
            let mut before_export = None;
            for (frame, input) in [
                (FRAMES[0], &first),
                (FRAMES[1], second.as_ref().unwrap_or(&first)),
                (FRAMES[0], &first),
            ] {
                let golden = input.rgba_f32();
                let started = Instant::now();
                let (preview, feedback) =
                    acquire_working_at(runtime, &mut state, frame, Some(preview_extent));
                let elapsed = started.elapsed();
                let actual = preview.rgba_f32();
                assert_eq!([actual.width, actual.height], [golden.width, golden.height]);
                assert_eq!(actual.color_space, golden.color_space);
                for (got, source) in actual.data.iter().zip(&golden.data) {
                    let got = associated_sample(*got, actual.alpha);
                    let source = associated_sample(*source, golden.alpha);
                    for lane in 0..3 {
                        assert!((got[lane] - source[lane] * gain as f32).abs() < 2e-6);
                    }
                    assert_eq!(got[3], source[3]);
                }
                let exported = mondrian_export::queue::export_visual_frame_validation_with_policy(
                    &export,
                    frame,
                    preview_extent,
                    state.execution_resource_decision().export.resource_policy,
                )
                .unwrap();
                assert_eq!(preview.descriptor(), exported.working_frame.descriptor());
                let exported = exported.working_frame.rgba_f32();
                assert_eq!(actual.sampling, exported.sampling);
                assert_eq!(actual.data.len(), exported.data.len());
                for (index, (preview, export)) in actual.data.iter().zip(&exported.data).enumerate()
                {
                    assert_eq!(preview, export, "Preview / Export differ at pixel {index}");
                }
                let receipt = feedback
                    .iter()
                    .filter(|receipt| {
                        receipt.occurrence_id() == id.into()
                            && receipt.feedback.snapshot.native_owner() != 0
                    })
                    .max_by_key(|receipt| {
                        (
                            receipt.frame_output.contributes_to_frame(),
                            receipt.feedback.snapshot.invocation(),
                        )
                    })
                    .expect("actual native processor contributed to the Preview image");
                if export_during_preview {
                    let feedback = &receipt.feedback;
                    let owner = (
                        feedback.owner,
                        feedback.origin,
                        feedback.snapshot.native_owner(),
                    );
                    if let Some((previous_owner, invocation)) = before_export.take() {
                        assert_eq!(
                            owner, previous_owner,
                            "queue export replaced the Preview owner"
                        );
                        assert!(feedback.snapshot.invocation() > invocation);
                    }
                    if frame == FRAMES[1] {
                        before_export = Some((owner, feedback.snapshot.invocation()));
                        verify_device_gain_export(
                            &mut state,
                            &source,
                            FRAMES[2],
                            gain,
                            directory.path(),
                        );
                    }
                }
                if measure {
                    println!(
                        "GPUGain Preview {preview_extent} of {} frame={frame} wall={:.2} ms origin={:?} invocation={} owner_retention={:?}",
                        picture.project, elapsed.as_secs_f64() * 1000.0, receipt.feedback.origin,
                        receipt.feedback.snapshot.invocation(), receipt.retention,
                    );
                }
            }
        });
    }

    if picture.export && !export_during_preview {
        verify_device_gain_export(&mut state, &source, FRAMES[0], gain, directory.path());
    }
    #[cfg(target_os = "macos")]
    if let Some((transfer, overlay)) = picture.mixed_export
        && picture.project == DEVICE_GAIN_SMOKE.project
        && !picture.patterned_media
        && picture.export
    {
        verify_gain_in_mixed_export(
            &mut state,
            clip_id,
            id.into(),
            &source,
            gain,
            transfer,
            overlay,
        );
    }
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    if let Some(transfer) = picture.mixed_export {
        verify_gain_in_mixed_export(&mut state, clip_id, id.into(), &source, gain, transfer);
    }
    state.close_project().unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
const GAIN_GPU_EXPOSURE: f32 = -1.0;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn add_gain_gpu_tail(state: &mut AppState, clip_id: ClipId) {
    use mondrian_effects::{
        EffectColorDomainContract, EffectDefinition, EffectExecutionContract, EffectExecutionModes,
        EffectRenderOp, EffectType,
    };

    let gpu_tail = EffectType::External("test.openfx.gain-export.gpu-tail".to_owned());
    let working_color_space = state.active_sequence().unwrap().settings.color.working_color_space;
    mondrian_effects::register_effect_definition(
        EffectDefinition::new(
            gpu_tail.key(),
            "Gain Export GPU tail",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::GPU_F32,
            ..EffectExecutionContract::IDENTITY
        })
        .with_graph_builder(std::sync::Arc::new(move |_, _, graph| {
            graph.append_unary(EffectRenderOp::ColorAdjust {
                exposure: GAIN_GPU_EXPOSURE,
                contrast: 1.0,
                saturation: 1.0,
                working_color_space,
            });
            Ok(())
        })),
    )
    .unwrap();
    state.add_effect_to_clip(clip_id, gpu_tail).unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn verify_gain_in_mixed_export(
    state: &mut AppState,
    clip_id: ClipId,
    occurrence: mondrian_effects::EffectProcessorOccurrenceId,
    source: &mondrian_export::preset::TimelineExportSnapshot,
    gain: f64,
    transfer: GainFrontierTransfer,
    #[cfg(target_os = "macos")] overlay: ExpectedOverlay,
) {
    add_gain_gpu_tail(state, clip_id);

    let target = state.active_sequence().unwrap().settings.resolution;
    let expected_upload_bytes = transfer.upload_bytes(target);
    let policy = state.execution_resource_decision().export.resource_policy;
    let exported = mondrian_export::queue::export_visual_frame_validation_with_policy(
        &snapshot(state),
        FRAMES[0],
        target,
        policy,
    )
    .unwrap();
    let diagnostics = exported.visual_diagnostics;
    let completion = diagnostics
        .last_heterogeneous_completion
        .expect("mixed Gain export must complete the GPU continuation");
    assert_eq!(completion.completed_upload_count, 1);
    assert_eq!(
        completion.upload_bytes, expected_upload_bytes,
        "mixed Gain working-frame export transfer"
    );
    assert!(completion.readback_bytes > 0);

    verify_gain_in_mixed_preview(
        state,
        occurrence,
        expected_upload_bytes,
        #[cfg(target_os = "macos")]
        overlay,
    );

    // Both authored operations must contribute to the ordinary queue's file.
    let output = tempfile::tempdir().unwrap();
    let diagnostics = verify_device_gain_export(
        state,
        source,
        FRAMES[0],
        gain * 2.0_f64.powf(f64::from(GAIN_GPU_EXPOSURE)),
        output.path(),
    );
    let completion = diagnostics
        .last_heterogeneous_completion
        .expect("ordinary queued export reached the GPU continuation");
    assert_eq!(completion.completed_upload_count, 1);
    assert_eq!(
        completion.upload_bytes, expected_upload_bytes,
        "mixed Gain queued EXR transfer"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn verify_gain_in_mixed_preview(
    state: &mut AppState,
    occurrence: mondrian_effects::EffectProcessorOccurrenceId,
    expected_upload_bytes: u64,
    #[cfg(target_os = "macos")] overlay: ExpectedOverlay,
) {
    use crate::app::headless_preview_presentation::HeadlessPreviewRuntime;
    use crate::app::headless_viewer_gpu::{
        HeadlessGpuCompletionDeadline, HeadlessViewerGpuAdapter,
    };
    use crate::app::playback::FramePresentationPreflight;
    use crate::app::preview_runtime::PreviewVisualGpuCompletionDisposition;
    #[cfg(target_os = "macos")]
    use crate::app::preview_viewer_overlay::ViewerOverlayBinding;
    #[cfg(target_os = "macos")]
    use mondrian_ui_core::types::Rect;
    #[cfg(target_os = "macos")]
    use mondrian_ui_widgets::{ViewerExternalTexturePresentation, ViewerPresentationGeometry};

    let deadline = Instant::now() + Duration::from_secs(20);
    let preview = HeadlessPreviewRuntime::try_new_boxed().unwrap();
    let mut gpu = HeadlessViewerGpuAdapter::new().unwrap();
    let device = gpu.effect_frontier_device();
    assert!(
        device.is_some(),
        "the Preview renderer must own its native output authority"
    );
    preview.set_effect_frontier_device(device);
    let policy = state.execution_resource_decision().preview;
    preview.apply_resource_decision(&policy);
    gpu.apply_resource_decision(&policy.viewer_gpu).unwrap();

    for (frame_number, superseded) in [(FRAMES[0], true), (FRAMES[1], false)] {
        state.seek(frame_number).unwrap();
        let frame = wait_for_gain_gpu_candidate(&preview, state, deadline);
        assert_eq!(frame.frame, frame_number);
        assert!(matches!(
            state.preflight_frame_presentation(frame.presentation_ticket(), Instant::now()),
            FramePresentationPreflight::MaySubmit
        ));
        let submitted = gpu.submit(*frame, HeadlessGpuCompletionDeadline::at(deadline)).unwrap();
        assert!(submitted.heterogeneous);
        assert!(preview.registered_gpu_output_artifact().is_none());
        assert!(preview
            .presented_native_frame(
                &state.preview_execution_snapshot(Instant::now()),
                occurrence,
                |_| true
            )
            .is_none());

        if superseded {
            state.seek(FRAMES[1]).unwrap();
            // The ordinary scheduler adopts the new authored transport intent.
            let _ =
                preview.gpu_preview_frame(state.preview_frame_execution_request(Instant::now()));
        }
        let mut completed = wait_for_gain_gpu_completion(&mut gpu, deadline);
        let batch = completed.heterogeneous_completion.as_ref().expect("GPU completion evidence");
        assert!(batch.failure().is_none(), "{:?}", batch.failure());
        assert_eq!(batch.len(), 1);
        let evidence = batch.continuations()[0].evidence();
        assert_eq!(evidence.completed_uploads().len(), 1);
        assert_eq!(
            evidence.recorded().upload_bytes(),
            expected_upload_bytes,
            "mixed Gain Preview transfer"
        );
        assert_eq!(
            evidence.readback_bytes(),
            None,
            "Preview must not read back working pixels"
        );
        let terminal = completed.frame.take_heterogeneous_gpu_execution().unwrap();
        let outcome =
            preview.finalize_heterogeneous_gpu_completion(terminal, batch, false).unwrap();
        if superseded {
            assert!(matches!(
                outcome,
                PreviewVisualGpuCompletionDisposition::Release
            ));
            assert!(preview.registered_gpu_output_artifact().is_none());
        } else {
            assert!(matches!(
                outcome,
                PreviewVisualGpuCompletionDisposition::PublishCurrent
            ));
            publish_gain_preview(&preview, state, &mut gpu, &mut completed);
            let (key, output) = preview.registered_gpu_output_artifact().expect("visible output");
            assert!(gpu.has_current_physical_output_artifact(&key, &output));
            let placement = state.preview_execution_snapshot(Instant::now());
            assert!(preview.presented_native_frame(&placement, occurrence, |_| false).is_none());
            let presented = preview
                .presented_native_frame(&placement, occurrence, |artifact| {
                    gpu.has_current_physical_output_artifact(&key, artifact)
                })
                .expect("the accepted GPU image must retain Gain's native provenance");
            #[cfg(not(target_os = "macos"))]
            let _ = presented;
            #[cfg(target_os = "macos")]
            {
                let [width, height] = presented.projection().unwrap().source_extent;
                let viewport = Rect::new(0.0, 0.0, width as f32, height as f32);
                let binding = ViewerOverlayBinding {
                    occurrence,
                    frame: presented,
                    texture_key: "native Gain validation".into(),
                    presentation: ViewerPresentationGeometry {
                        canvas_rect: viewport,
                        visible_rect: viewport,
                        presentation: ViewerExternalTexturePresentation::full_frame(width, height)
                            .unwrap(),
                    },
                    pixels_per_point: 1.0,
                    palette: [[0.5; 4]; 7],
                };
                assert!(preview.submit_viewer_overlay_draw(binding.clone()));
                let draw = loop {
                    if let Some(draw) = preview.take_viewer_overlay_draw(&binding) {
                        break draw;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "native Gain Overlay did not finish"
                    );
                    std::thread::sleep(Duration::from_millis(1));
                };
                use crate::openfx_host::OverlayResult;
                match overlay {
                    ExpectedOverlay::Commands => {
                        let OverlayResult::Drawn { commands, .. } = draw.completion.result else {
                            panic!("the native Gain Overlay must draw on the retained instance");
                        };
                        assert!(!commands.is_empty());
                    }
                    ExpectedOverlay::Unsupported => {
                        // kOfxStatErrUnsupported from the command overlay entry point.
                        assert_eq!(draw.completion.result, OverlayResult::Refused { status: 5 });
                    }
                }
                let state_sync =
                    preview.submit_private_state(occurrence, presented, deadline, None).unwrap();
                let _ = state_sync
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap()
                    .unwrap();
            }
        }
    }
    verify_gain_preview_device_retirement(preview, state, gpu);
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn wait_for_gain_gpu_candidate(
    preview: &crate::app::headless_preview_presentation::HeadlessPreviewRuntime,
    state: &mut AppState,
    deadline: Instant,
) -> Box<crate::app::preview_execution::PreviewGpuFrame> {
    loop {
        crate::app::playback_preview::pump_playback_preview(state, preview);
        let request = state.preview_frame_execution_request(Instant::now());
        if Instant::now() >= deadline {
            let summary = preview.diagnostics();
            panic!(
                "mixed Gain frame {} never reached GPU admission: stage={:?}, decode successes={}, failures={}, last admission={:?}, visual worker failed={}",
                request.snapshot().transport().current_frame(),
                summary.last_gpu_loading_reason,
                summary.decode_successes,
                summary.decode_failures,
                summary.last_current_media_admission,
                summary.visual_execution_health_failed,
            );
        }
        match preview.gpu_preview_frame(request) {
            PreviewGpuFrameState::Ready(frame) => {
                assert!(frame.has_heterogeneous_gpu_execution());
                return frame;
            }
            PreviewGpuFrameState::Loading => std::thread::sleep(Duration::from_millis(1)),
            PreviewGpuFrameState::Unavailable(reason) => {
                panic!("mixed Gain unavailable: {reason:?}")
            }
            _ => panic!("mixed Gain must produce a renderable GPU candidate"),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn wait_for_gain_gpu_completion(
    gpu: &mut crate::app::headless_viewer_gpu::HeadlessViewerGpuAdapter,
    deadline: Instant,
) -> Box<crate::app::headless_viewer_gpu::HeadlessViewerGpuCompletedCandidate> {
    use crate::app::headless_viewer_gpu::HeadlessViewerGpuCompletionPoll;

    loop {
        assert!(
            Instant::now() < deadline,
            "mixed Gain submission did not retire"
        );
        match gpu.poll_completion(Instant::now()) {
            HeadlessViewerGpuCompletionPoll::Completed(completed) => return completed,
            HeadlessViewerGpuCompletionPoll::Pending { .. } => {
                std::thread::sleep(Duration::from_millis(1));
            }
            _ => panic!("mixed Gain lost its exact GPU submission"),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn publish_gain_preview(
    preview: &crate::app::headless_preview_presentation::HeadlessPreviewRuntime,
    state: &mut AppState,
    gpu: &mut crate::app::headless_viewer_gpu::HeadlessViewerGpuAdapter,
    completed: &mut crate::app::headless_viewer_gpu::HeadlessViewerGpuCompletedCandidate,
) {
    use crate::app::playback::{FramePresentationDisposition, FramePresentationPublication};

    let disposition = gpu
        .publish_completed_heterogeneous(completed, |frame, output| {
            let output = output.clone();
            state.finalize_frame_presentation(
                frame.presentation_ticket(),
                FramePresentationPublication::prepared(|| {
                    preview.register_viewer_gpu_frame(frame, output)
                }),
            )
        })
        .unwrap();
    assert!(matches!(
        disposition,
        FramePresentationDisposition::NoDemand | FramePresentationDisposition::Presented(_)
    ));
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn verify_gain_preview_device_retirement(
    preview: Box<crate::app::headless_preview_presentation::HeadlessPreviewRuntime>,
    state: &mut AppState,
    mut gpu: crate::app::headless_viewer_gpu::HeadlessViewerGpuAdapter,
) {
    use crate::app::headless_preview_presentation::{
        drive_headless_gpu_submission, present_headless_preview_candidate, HeadlessPresentedOutput,
        HeadlessPreviewCandidate,
    };
    use crate::app::headless_viewer_gpu::{
        HeadlessGpuCompletionDeadline, HeadlessViewerGpuAdapter, HeadlessViewerGpuError,
    };
    use crate::app::viewer_gpu_device_progress::ViewerGpuDeviceGenerationTerminalKind;

    let deadline = Instant::now() + Duration::from_secs(20);
    let (old_key, old_output) =
        preview.registered_gpu_output_artifact().expect("prior visible frame");
    state.seek(FRAMES[0]).unwrap();
    let frame = wait_for_gain_gpu_candidate(&preview, state, deadline);
    assert_eq!(frame.frame, FRAMES[0]);
    let submitted = gpu.submit(*frame, HeadlessGpuCompletionDeadline::at(deadline)).unwrap();
    assert!(submitted.heterogeneous);
    assert!(gpu.has_current_physical_output_artifact(&old_key, &old_output));
    gpu.destroy_device_for_test();
    while gpu.device_generation_terminal().is_none() {
        assert!(
            Instant::now() < deadline,
            "wgpu did not report the destroyed device"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let failure = drive_headless_gpu_submission(&preview, state, &mut gpu).unwrap_err();
    let Some(HeadlessViewerGpuError::DeviceGenerationTerminal(terminal)) =
        failure.downcast_ref::<HeadlessViewerGpuError>()
    else {
        panic!("expected a Viewer device generation failure: {failure:#}");
    };
    // Device::destroy may make the active wait fail before wgpu dispatches
    // its destruction callback. The first cause is preserved through retirement.
    assert!(matches!(
        terminal.kind,
        ViewerGpuDeviceGenerationTerminalKind::DeviceDestroyed
            | ViewerGpuDeviceGenerationTerminalKind::ProgressFailure
    ));
    assert!(!gpu.has_current_physical_output_artifact(&old_key, &old_output));
    assert!(preview.registered_gpu_output_artifact().is_none());
    drop(old_output);

    let retirement = gpu.shutdown_until(deadline);
    assert!(
        retirement.retirement_completed && retirement.worker_terminated,
        "{retirement:?}"
    );
    assert_eq!(retirement.generation_terminal_kind, Some(terminal.kind));

    // Revoke the old device offer so the replacement generation starts with
    // its own physical output and native storage authority.
    preview.set_effect_frontier_device(None);
    state.renew_still_frame_demand_after_output_retirement().unwrap();
    let mut recovered = HeadlessViewerGpuAdapter::new().unwrap();
    assert!(recovered.effect_frontier_device().is_some());
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        crate::app::playback_preview::pump_playback_preview(state, &*preview);
        let outcome = present_headless_preview_candidate(
            &preview,
            state,
            &mut recovered,
            HeadlessGpuCompletionDeadline::at(deadline),
        )
        .unwrap();
        match outcome {
            HeadlessPreviewCandidate::Presented {
                output: HeadlessPresentedOutput::Gpu { execution },
                ..
            } => {
                let (key, output) =
                    preview.registered_gpu_output_artifact().expect("recovered frame");
                assert!(execution.gpu_completion_observed);
                assert_eq!(execution.output.resource_key, output.resource_key);
                assert!(recovered.has_current_physical_output_artifact(&key, &output));
                break;
            }
            HeadlessPreviewCandidate::Loading | HeadlessPreviewCandidate::Backpressured => {}
            other => panic!("replacement device did not present mixed Gain: {other:?}"),
        }
        assert!(
            Instant::now() < deadline,
            "replacement Viewer device made no progress"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(recovered.release_preview_decoder_dependencies_until(deadline).is_complete());
    assert!(preview.shutdown_until(deadline).all_workers_terminated());
    assert!(recovered.shutdown_until(deadline).qualifies_normal_runtime());
}

fn verify_device_gain_export(
    state: &mut AppState,
    source: &mondrian_export::preset::TimelineExportSnapshot,
    frame: i64,
    gain: f64,
    directory: &std::path::Path,
) -> mondrian_export::queue::ExportJobVisualDiagnostics {
    use crate::app::exporting::TimelineExportRequest;
    use mondrian_export::preset::{ExportOutputPolicy, TimelineExportRange};
    use mondrian_export::queue::{ExportPublicationState, JobStatus};

    let target = state.active_sequence().unwrap().settings.resolution;
    let measure = target != DEVICE_GAIN_SMOKE.project;
    let input = mondrian_export::queue::export_visual_frame_validation(source, frame, target)
        .unwrap()
        .working_frame;
    let golden = input.rgba_f32();
    let preset = gain_exr_preset(golden.color_space);
    let output = directory.join("gain.exrseq");
    let decision = state.execution_resource_decision();
    if measure {
        println!(
            "GPUGain Export policy host_working_bytes={}",
            decision.export.resource_policy.effect_working_bytes
        );
    }
    let export_started = Instant::now();
    let job_id = state
        .enqueue_timeline_export(TimelineExportRequest {
            preset,
            sequence_id: None,
            range: TimelineExportRange::WorkArea {
                start_frame: frame,
                end_frame_exclusive: frame + 1,
            },
            output_path: output.clone(),
            output_policy: ExportOutputPolicy::CreateNew,
            broadcast_qc: None,
            regulatory_pse: None,
            frozen_ancillary: None,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let job = loop {
        state.poll_export_queue();
        let job = state.export_jobs_snapshot().into_iter().find(|job| job.id == job_id).unwrap();
        if job.status.is_terminal() {
            break job;
        }
        assert!(
            Instant::now() < deadline,
            "Device export did not settle: {job:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    let export_elapsed = export_started.elapsed();
    assert!(
        matches!(job.status, JobStatus::Completed),
        "Device Export {target} ended as {:?} with publication {:?}",
        job.status,
        job.publication
    );
    assert_eq!(job.publication, ExportPublicationState::Published);
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(output.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["output_pixel_format"], "gbrpf32le");
    let files = manifest["frames"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    let file = output.join(files[0]["file_name"].as_str().unwrap());
    if measure {
        println!(
            "GPUGain Export {target} wall={:.2} ms",
            export_elapsed.as_secs_f64() * 1000.0
        );
    }
    assert_gain_exr_pixels(&file, golden, gain);
    job.diagnostics.visual
}

fn gain_exr_preset(color_space: WorkingColorSpace) -> mondrian_export::preset::ExportPreset {
    use mondrian_export::preset::{
        ExportAlphaMode, ExportColorTarget, ExportParameter, ExportPreset,
    };

    let mut preset = ExportPreset::open_exr_float_sequence();
    preset.alpha_mode = ExportAlphaMode::FlattenBlack;
    preset.frame_rate = ExportParameter::Explicit(RATE);
    preset.color_target = ExportColorTarget::Colorimetric(match color_space {
        WorkingColorSpace::LinearRec709 => ColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020 => ColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65 => ColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg => ColorSpace::AcesCg,
    });
    preset
}

fn assert_gain_exr_pixels(
    file: &std::path::Path,
    golden: &mondrian_core::WorkingRgbaF32Frame,
    gain: f64,
) {
    let decoded = exr::prelude::read_all_flat_layers_from_file(file).unwrap();
    assert_eq!(decoded.layer_data.len(), 1);
    let layer = &decoded.layer_data[0];
    assert_eq!(
        [layer.size.width(), layer.size.height()],
        [golden.width as usize, golden.height as usize]
    );
    for (lane, name) in ["R", "G", "B"].into_iter().enumerate() {
        let channel = layer.channel_data.list.iter().find(|c| c.name.to_string() == name).unwrap();
        let exr::image::FlatSamples::F32(samples) = &channel.sample_data else {
            panic!("Device export must retain Float32 {name}");
        };
        assert_eq!(samples.len(), golden.data.len());
        for (&sample, &source) in samples.iter().zip(&golden.data) {
            let expected = associated_sample(source, golden.alpha)[lane] * gain as f32;
            assert!((sample - expected).abs() < 2e-5);
        }
    }
}

#[test]
#[ignore = "requires current normal Product and published Natron Misc OpenFX bundle"]
fn published_merge_reads_named_images_in_preview_and_export() {
    use crate::app::product_action::VisualEffectSetImageInputsPayload;
    use crate::openfx_host::{describe_openfx_selected, OpenFxContext};

    let _guard = crate::app_ui::test_utils::theme_test_guard();
    ensure_test_ocio_loaded();
    let worker = crate::app::packaged_worker::discover_openfx_worker().unwrap();
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_MERGE_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&worker, &binary).unwrap();
    // Released bundles expose different major versions on different platforms.
    // Use the latest exact class carried by this binary.
    let plugin = inspection
        .plugins
        .iter()
        .filter(|candidate| candidate.identifier == "net.sf.openfx.MergePlugin")
        .max_by_key(|candidate| (candidate.version_major, candidate.version_minor))
        .expect("published Natron Merge");
    let description =
        describe_openfx_selected(&worker, &inspection, plugin, OpenFxContext::General)
            .expect("published Natron Merge describes General");
    let operation = description
        .parameters
        .iter()
        .find(|parameter| parameter.name == "operation")
        .expect("published Merge operation");
    assert!(
        operation.hint.len() > 1024,
        "fixture must exercise the long help text"
    );
    let kind = crate::openfx_effect::register_selected_openfx_version(
        &worker,
        &inspection,
        plugin,
        OpenFxContext::General,
    )
    .unwrap();
    let definition = mondrian_effects::effect_definition(&kind).unwrap();
    for name in ["A", "B"] {
        assert!(definition.image_input_declaration().iter().any(|port| port.name == name));
    }

    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            dir.path().join("merge.mdp"),
            "Published Merge",
            32,
            32,
            RATE,
        )
        .unwrap();
    state
        .dispatch_action(
            ProductAction::Viewer(ViewerProductAction::SetPreviewResolutionScale(
                ViewerSetPreviewResolutionScalePayload { scale: 1. },
            ))
            .into_external_action(),
        )
        .unwrap();
    let asset = state.create_solid_color_asset(Some("Merge inputs")).unwrap();
    let length = quarter(4 * i64::from(SOURCE_FRAMES));
    let red = Color { r: 0.75, g: 0., b: 0., a: 0.5 };
    let blue = Color { r: 0., g: 0., b: 0.5, a: 1. };
    let plate = Clip::new_solid_color(asset, blue, TimelineTime::ZERO, length).unwrap();
    let foreground = Clip::new_solid_color(asset, red, TimelineTime::ZERO, length).unwrap();
    let (plate_id, foreground_id) = (plate.id, foreground.id);
    let mut hidden = Track::new_video("Merge input A");
    hidden.add_clip(foreground).unwrap();
    let hidden_id = hidden.id;
    state
        .commit_active_sequence_edit("Place Merge inputs", |sequence| {
            sequence.video_tracks[0].add_clip(plate)?;
            sequence.video_tracks.push(hidden);
            Ok(())
        })
        .unwrap();
    assert!(state.set_track_visible(hidden_id, false).unwrap());
    let effect_id = state.add_effect_to_clip(plate_id, kind.clone()).unwrap();
    let authored = effect(&state, plate_id, effect_id);
    // The generated foreground is straight RGBA. Natron's Matte operation
    // multiplies A by its coverage in the over formula.
    let matte = operation
        .choices
        .iter()
        .find(|option| option.label.eq_ignore_ascii_case("matte"))
        .expect("Natron Merge has a straight-foreground Matte operation");
    let (_, property) = authored
        .properties
        .iter()
        .find(|(_, property)| property.descriptor.display_name == operation.label)
        .unwrap();
    state
        .dispatch_action(
            ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(Box::new(
                VisualEffectSetParameterValuePayload {
                    clip_id: plate_id,
                    effect_id,
                    write: ParameterValueWrite::Value {
                        parameter: property.address(),
                        value: PropertyValue::Enum(matte.key.clone()),
                    },
                },
            )))
            .into_external_action(),
        )
        .unwrap();
    let labels: Vec<_> = description
        .parameters
        .iter()
        .filter(|param| param.string_mode == Some(crate::openfx_host::OpenFxStringMode::Label))
        .collect();
    assert!(
        !labels.is_empty(),
        "published Merge must exercise native-owned labels"
    );
    for label in labels {
        assert!(authored
            .properties
            .iter()
            .all(|(_, property)| { property.descriptor.display_name != label.label }));
    }
    let target = state.active_sequence().unwrap().settings.resolution;
    const WIRED_PIXEL: [f32; 4] = [0.375, 0., 0.25, 1.];
    let check_frame = |runtime: &PreviewProductionRuntime<()>, state: &mut AppState, expected| {
        let (preview, feedback) = acquire_working(runtime, state, FRAMES[0]);
        assert_eq!(feedback.len(), 1);
        let receipt = feedback.iter().next().unwrap();
        assert_eq!(receipt.occurrence_id(), effect_id.into());
        assert!(matches!(
            receipt.feedback.origin,
            mondrian_effects::EffectProcessorExecutionOrigin::SupervisedChild { .. }
        ));
        let pixels = &preview.rgba_f32().data;
        assert_eq!(pixels.len(), target.width as usize * target.height as usize);
        assert!(
            pixels.iter().all(|&pixel| pixel == expected),
            "first pixel {:?}",
            pixels[0]
        );
        let exported = mondrian_export::queue::export_visual_frame_validation(
            &snapshot(state),
            FRAMES[0],
            target,
        )
        .unwrap();
        assert_eq!(preview, exported.working_frame);
        receipt.feedback.owner
    };
    let original_owner = with_preview_runtime(|runtime| {
        let mut owner = None;
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        // The opaque plate covers the foreground when used as A. Restoring A
        // to the independent red Clip must restore the first set of pixels.
        for (hidden_port, upstream_port, expected) in [
            ("A", "B", WIRED_PIXEL),
            ("B", "A", [0., 0., 0.5, 1.]),
            ("A", "B", WIRED_PIXEL),
        ] {
            state
                .dispatch_action(
                    ProductAction::VisualEffect(VisualEffectProductAction::SetImageInputs(
                        VisualEffectSetImageInputsPayload {
                            clip_id: plate_id,
                            effect_id,
                            inputs: Some(vec![
                                EffectImageInput {
                                    port: hidden_port.into(),
                                    source: EffectImageInputSource::ClipImage {
                                        clip_id: foreground_id,
                                    },
                                },
                                EffectImageInput {
                                    port: upstream_port.into(),
                                    source: EffectImageInputSource::Upstream,
                                },
                            ]),
                        },
                    ))
                    .into_external_action(),
                )
                .unwrap();
            owner = Some(check_frame(runtime, &mut state, expected));
        }
        owner.unwrap()
    });
    let saved_effect = serde_json::to_value(effect(&state, plate_id, effect_id)).unwrap();
    let archive = dir.path().join("merge-reopen.mdp");
    state.save_project_file_as(archive.clone()).unwrap();
    state.close_project().unwrap();
    drop(state);

    let restored_kind = crate::openfx_effect::register_selected_openfx_version(
        &worker,
        &inspection,
        plugin,
        OpenFxContext::General,
    )
    .unwrap();
    assert_eq!(restored_kind, kind);
    assert!(!Arc::ptr_eq(
        &definition,
        &mondrian_effects::effect_definition(&restored_kind).unwrap()
    ));
    let mut reopened = AppState::new();
    pin_standard_execution_resources(&mut reopened);
    reopened.open_project_file(archive).unwrap();
    assert_eq!(
        serde_json::to_value(effect(&reopened, plate_id, effect_id)).unwrap(),
        saved_effect
    );
    let reopened_owner = with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&reopened.execution_resource_decision().preview);
        check_frame(runtime, &mut reopened, WIRED_PIXEL)
    });
    assert_ne!(reopened_owner, original_owner);
    assert_published_float_rgba_frame(
        &mut reopened,
        dir.path().join("merge.exrseq"),
        FRAMES[0],
        None,
        WIRED_PIXEL,
    );
    reopened.close_project().unwrap();
}

#[test]
#[ignore = "requires current normal Product and published Natron Dissolve"]
fn published_dissolve_catalog_project_reopen_and_timeline_pixels() {
    use crate::app::openfx_catalog::OpenFxBundleSelection;
    use crate::app::product_action::{
        ProductAction, VideoTransitionCreateRegisteredPayload, VideoTransitionHandlePolicy,
        VideoTransitionProductAction, ViewerProductAction, ViewerSetPreviewResolutionScalePayload,
        VisualEffectInstallOpenFxBundlePayload, VisualEffectProductAction,
    };
    use crate::app_ui::preferences_store::{
        load_app_ui_preferences_from, persist_app_ui_preferences_to, AppUiPreferences,
    };
    use crate::openfx_host::OpenFxContext;
    use mondrian_core::{Color, TimelineTimeRange};

    let _theme = crate::app_ui::test_utils::theme_test_guard();
    ensure_test_ocio_loaded();
    let helper = crate::app::packaged_worker::discover_openfx_worker().unwrap();
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_DISSOLVE_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection.unique_plugin("net.sf.openfx.DissolvePlugin").unwrap();
    assert_eq!((plugin.version_major, plugin.version_minor), (1, 0));
    let key = crate::openfx_effect::definition_key_for_plugin(
        &inspection,
        plugin,
        OpenFxContext::Transition,
    )
    .unwrap();
    assert!(mondrian_effects::effect_definition_by_key(&key).is_none());
    let selection = OpenFxBundleSelection {
        path: binary.ancestors().nth(3).unwrap().to_path_buf(),
        context: OpenFxContext::Transition,
    };
    let settle_catalog = |state: &mut AppState| {
        let deadline = Instant::now() + Duration::from_secs(120);
        while !state.poll_openfx_catalog() {
            assert!(Instant::now() < deadline, "Dissolve Catalog did not settle");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .dispatch_action(
            ProductAction::VisualEffect(VisualEffectProductAction::InstallOpenFxBundle(
                VisualEffectInstallOpenFxBundlePayload {
                    path: selection.path.clone(),
                    context: selection.context,
                },
            ))
            .into_external_action(),
        )
        .unwrap();
    settle_catalog(&mut state);
    // Other effects in this bundle need different contexts and may be rejected.
    let installs = state.take_completed_openfx_installs();
    assert_eq!(
        installs.as_slice(),
        std::slice::from_ref(&selection),
        "{:?}",
        state.status_hint
    );
    let installed = mondrian_effects::effect_definition_by_key(&key).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let prefs_path = dir.path().join("preferences.json");
    let mut preferences = AppUiPreferences::default();
    for install in installs {
        preferences.record_openfx_bundle(install);
    }
    persist_app_ui_preferences_to(&prefs_path, &preferences).unwrap();
    state
        .create_new_project_at(
            dir.path().join("dissolve.mdp"),
            "Published Dissolve",
            32,
            32,
            Rational::FPS_24,
        )
        .unwrap();
    let asset = state.create_solid_color_asset(Some("Dissolve endpoints")).unwrap();
    let seconds = |value| TimelineTime::new(value, 1).unwrap();
    let from = Clip::new_solid_color(asset, Color::BLACK, seconds(0), seconds(2)).unwrap();
    let to = Clip::new_solid_color(asset, Color::WHITE, seconds(2), seconds(3)).unwrap();
    let transition_range = TimelineTimeRange::new(seconds(1), seconds(1)).unwrap();
    let payload = VideoTransitionCreateRegisteredPayload {
        definition_key: key.clone(),
        left_clip_id: from.id,
        right_clip_id: to.id,
        requested_range: transition_range,
        handle_policy: VideoTransitionHandlePolicy::Reject,
    };
    state
        .commit_active_sequence_edit("Place Dissolve endpoints", |sequence| {
            sequence.video_tracks[0].add_clip(from)?;
            sequence.video_tracks[0].add_clip(to)?;
            Ok(())
        })
        .unwrap();
    state
        .dispatch_action(
            ProductAction::VideoTransition(VideoTransitionProductAction::CreateRegistered(payload))
                .into_external_action(),
        )
        .unwrap();
    let [transition] = state.active_sequence().unwrap().video_transitions.as_slice() else {
        panic!("expected one authored Dissolve");
    };
    assert_eq!(
        transition.transition_type,
        mondrian_timeline::VideoTransitionType::External { definition_id: key.clone() }
    );
    assert_eq!(transition.sequence_range, transition_range);
    let transition = serde_json::to_value(transition).unwrap();
    let first = qualify_published_dissolve_timeline(&mut state);
    let path = dir.path().join("reopen.mdp");
    state.save_project_file_as(path.clone()).unwrap();
    state.close_project().unwrap();
    drop(state);

    let mut reopened = AppState::new();
    pin_standard_execution_resources(&mut reopened);
    let restored = load_app_ui_preferences_from(&prefs_path).installed_openfx_bundles;
    assert_eq!(restored, [selection]);
    reopened.schedule_openfx_catalog_restore(restored);
    settle_catalog(&mut reopened);
    assert!(!Arc::ptr_eq(
        &installed,
        &mondrian_effects::effect_definition_by_key(&key).unwrap()
    ));
    reopened.open_project_file(path).unwrap();
    let [restored] = reopened.active_sequence().unwrap().video_transitions.as_slice() else {
        panic!("expected one restored Dissolve");
    };
    assert_eq!(serde_json::to_value(restored).unwrap(), transition);
    assert_ne!(qualify_published_dissolve_timeline(&mut reopened), first);
    assert_published_float_rgba_frame(
        &mut reopened,
        dir.path().join("dissolve.exrseq"),
        36,
        None,
        [0.5, 0.5, 0.5, 1.],
    );
    reopened.close_project().unwrap();

    fn qualify_published_dissolve_timeline(
        state: &mut AppState,
    ) -> (
        mondrian_core::EffectProcessorOwnerId,
        mondrian_effects::EffectProcessorExecutionOrigin,
        u64,
    ) {
        use mondrian_effects::EffectProcessorExecutionOrigin;
        use mondrian_export::preset::TimelineExportRange;

        state
            .dispatch_action(
                ProductAction::Viewer(ViewerProductAction::SetPreviewResolutionScale(
                    ViewerSetPreviewResolutionScalePayload { scale: 1. },
                ))
                .into_external_action(),
            )
            .unwrap();
        let sequence = state.active_sequence().unwrap();
        let target = sequence.settings.resolution;
        let snapshot = crate::app::exporting::capture_timeline_export_snapshot(
            state,
            sequence.clone(),
            state.export_sequences_snapshot(),
            TimelineExportRange::WorkArea { start_frame: 24, end_frame_exclusive: 48 },
            false,
        )
        .unwrap();
        with_preview_runtime(|runtime| {
            runtime.apply_resource_decision(&state.execution_resource_decision().preview);
            let mut owner = None;
            let mut invocation = 0;
            for (frame, level) in [(24, 0.), (36, 0.5), (30, 0.25), (42, 0.75)] {
                let (preview, feedback) = acquire_working(runtime, state, frame);
                assert_eq!(feedback.len(), 1, "actual native Transition invocation");
                let receipt = feedback.iter().next().unwrap();
                let feedback = &receipt.feedback;
                assert!(matches!(
                    feedback.origin,
                    EffectProcessorExecutionOrigin::SupervisedChild { .. }
                ));
                let current = (
                    feedback.owner,
                    feedback.origin,
                    feedback.snapshot.native_owner(),
                );
                if let Some(owner) = owner {
                    assert_eq!(
                        owner, current,
                        "reuse the native owner across Preview frame changes"
                    );
                }
                owner = Some(current);
                assert!(feedback.snapshot.invocation() > invocation);
                invocation = feedback.snapshot.invocation();

                let pixels = &preview.rgba_f32().data;
                assert_eq!(pixels.len(), target.width as usize * target.height as usize);
                for &pixel in pixels {
                    assert_eq!(pixel, [level, level, level, 1.], "frame {frame}");
                }
                let exported = mondrian_export::queue::export_visual_frame_validation(
                    &snapshot, frame, target,
                )
                .unwrap();
                assert_eq!(preview, exported.working_frame);
            }
            owner.unwrap()
        })
    }
}

fn assert_published_float_rgba_frame(
    state: &mut AppState,
    output: PathBuf,
    timeline_frame: i64,
    delivery_space: Option<ColorSpace>,
    expected_rgba: [f32; 4],
) {
    use crate::app::exporting::TimelineExportRequest;
    use mondrian_export::preset::{
        ExportAlphaMode, ExportColorTarget, ExportOutputPolicy, ExportParameter, ExportPreset,
        TimelineExportRange,
    };
    use mondrian_export::queue::{ExportPublicationState, JobStatus};

    let settings = &state.active_sequence().unwrap().settings;
    let target = settings.resolution;
    let mut preset = ExportPreset::open_exr_float_sequence();
    preset.alpha_mode = ExportAlphaMode::Preserve;
    preset.frame_rate = ExportParameter::Explicit(settings.frame_rate);
    let working_delivery = match settings.color.working_color_space {
        WorkingColorSpace::LinearRec709 => ColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020 => ColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65 => ColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg => ColorSpace::AcesCg,
    };
    preset.color_target =
        ExportColorTarget::Colorimetric(delivery_space.unwrap_or(working_delivery));
    let job_id = state
        .enqueue_timeline_export(TimelineExportRequest {
            preset,
            sequence_id: None,
            range: TimelineExportRange::WorkArea {
                start_frame: timeline_frame,
                end_frame_exclusive: timeline_frame + 1,
            },
            output_path: output.clone(),
            output_policy: ExportOutputPolicy::CreateNew,
            broadcast_qc: None,
            regulatory_pse: None,
            frozen_ancillary: None,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let job = loop {
        state.poll_export_queue();
        let job = state.export_jobs_snapshot().into_iter().find(|job| job.id == job_id).unwrap();
        if job.status.is_terminal() {
            break job;
        }
        assert!(
            Instant::now() < deadline,
            "OpenEXR export did not settle: {job:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(matches!(job.status, JobStatus::Completed), "{job:?}");
    assert_eq!(job.publication, ExportPublicationState::Published);
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(output.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["output_pixel_format"], "gbrapf32le");
    assert_eq!(manifest["alpha_association"], "premultiplied");
    let [frame] = manifest["frames"].as_array().unwrap().as_slice() else {
        panic!("expected one published OpenEXR frame");
    };
    let file = output.join(frame["file_name"].as_str().unwrap());
    let decoded = exr::prelude::read_all_flat_layers_from_file(&file).unwrap();
    assert!(
        decoded.attributes.chromaticities.is_some(),
        "published OpenEXR must describe its RGB primaries and white point"
    );
    let [layer] = decoded.layer_data.as_slice() else {
        panic!("expected one OpenEXR RGBA layer");
    };
    assert_eq!(
        [layer.size.width(), layer.size.height()],
        [target.width as usize, target.height as usize],
    );
    assert_eq!(layer.channel_data.list.len(), 4);
    for (name, expected) in ["R", "G", "B", "A"].into_iter().zip(expected_rgba) {
        let channel = layer.channel_data.list.iter().find(|c| c.name.to_string() == name).unwrap();
        let exr::image::FlatSamples::F32(samples) = &channel.sample_data else {
            panic!("OpenEXR export must preserve Float32 {name}");
        };
        assert_eq!(
            samples.len(),
            target.width as usize * target.height as usize
        );
        for (index, &sample) in samples.iter().enumerate() {
            if delivery_space.is_some() && name != "A" {
                assert!(
                    (sample - expected).abs() <= 2e-5,
                    "published OpenEXR {name} pixel {index}: {sample} != {expected}"
                );
            } else {
                assert_eq!(sample, expected, "published OpenEXR {name} pixel {index}");
            }
        }
    }
}
