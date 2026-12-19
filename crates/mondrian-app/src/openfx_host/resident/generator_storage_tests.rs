use super::*;
#[test]
fn generator_has_one_output_mapping_no_source_and_exact_per_context_charge() {
    let filter = OpenFxFilterSession::storage_for_context(3, 2, OpenFxContext::Filter).unwrap();
    let generator =
        OpenFxFilterSession::storage_for_context(3, 2, OpenFxContext::Generator).unwrap();
    let frame_bytes = 3 * 2 * 16;
    #[cfg(not(target_os = "macos"))]
    let extra_shared = frame_bytes;
    #[cfg(target_os = "macos")]
    let extra_shared = anonymous_frame::physical_extent(2 * frame_bytes).unwrap()
        - anonymous_frame::physical_extent(frame_bytes).unwrap();
    assert_eq!(
        filter.retained_bytes() - generator.retained_bytes(),
        extra_shared
    );
    assert_eq!(
        filter.active_peak_bytes() - generator.active_peak_bytes(),
        extra_shared
    );
    assert_eq!(
        generator.active_peak_bytes() - generator.retained_bytes(),
        3 * 2 * 16,
        "returned Vec overlaps resident mapping; dynamic native scratch needs a separate bank grant"
    );
    let file = tempfile::NamedTempFile::new().unwrap();
    file.as_file().set_len(3 * 2 * 16).unwrap();
    let mut prepare = Prepare {
        viewer_overlay: OpenFxOverlayMode::Disabled,
        context: OpenFxContext::Generator,
        input_layout: OpenFxInputLayout::for_context(OpenFxContext::Generator).unwrap(),
        render_mode: OpenFxRenderMode::Independent,
        backend: OpenFxRenderBackend::Cpu,
        opencl_device: None,
        callback_workers: 1,
        parameter_bytes_support: OpenFxBytesSupport::Disabled,
        version: VERSION,
        nonce: "nonce".to_owned(),
        binary_path: PathBuf::new(),
        bundle_path: PathBuf::new(),
        binary_content: VerifiedBinaryContent::empty_fixture(),
        plugin: OpenFxPluginDescriptor {
            identifier: "test.generator".to_owned(),
            api_version: 1,
            version_major: 1,
            version_minor: 0,
        },
        width: 3,
        height: 2,
        viewport: Some(ViewportStorage::File { path: file.path().to_path_buf() }),
        input_alpha: mondrian_core::ColorFrameAlpha::StraightFloat,
        owner: mondrian_core::EffectProcessorOwnerId::new(),

        project_geometry: mondrian_effects::EffectProjectGeometry::new(
            3,
            2,
            mondrian_core::SampleAspectRatio::SQUARE,
        )
        .expect("explicit owner project geometry"),
    };
    {
        let (_, viewport) = map_fixture_frames(&prepare).expect("only Output mapping");
        let WorkerViewport { input: source, output, .. } = viewport.unwrap();
        assert!(source.is_none());
        assert_eq!(output.len(), 3 * 2 * 16);
    }
    prepare.context = OpenFxContext::Filter;
    assert!(
        map_fixture_frames(&prepare).is_err(),
        "one mapping cannot impersonate Filter input/output"
    );
    let mut encoded = serde_json::to_value(&prepare).unwrap();
    encoded.as_object_mut().unwrap().remove("context");
    assert!(
        serde_json::from_value::<Prepare>(encoded.clone()).is_err(),
        "no contextless fallback"
    );
    encoded["context"] = serde_json::json!("unrecognized_context");
    assert!(
        serde_json::from_value::<Prepare>(encoded).is_err(),
        "unimplemented context cannot map/load"
    );

    #[cfg(target_os = "macos")]
    {
        let bytes = (prepare.width * prepare.height) as usize * size_of::<[f32; 4]>();
        let (mut sender, receiver) = source_transfer::test_pair();
        let mut backing = ViewportBacking::create(2 * bytes).unwrap();
        backing.mapping[..bytes].fill(0x71);
        backing.mapping[bytes..].fill(0x23);
        prepare.viewport = Some(backing.publish(&mut sender).unwrap());
        assert!(
            map_fixture_frames(&prepare).is_err(),
            "requires its Source channel"
        );
        let (mapped_bytes, viewport) = map_frames(&prepare, Some(&receiver)).unwrap();
        assert_eq!(mapped_bytes, bytes);
        let mut viewport = viewport.unwrap();
        assert!(viewport.input.as_ref().unwrap().iter().all(|byte| *byte == 0x71));
        assert!(viewport.output.iter().all(|byte| *byte == 0x23));
        viewport.output.fill(0x86);
        drop(viewport);
        assert!(backing.mapping[..bytes].iter().all(|byte| *byte == 0x71));
        assert!(backing.mapping[bytes..].iter().all(|byte| *byte == 0x86));

        let oversized =
            ViewportBacking::create(anonymous_frame::physical_extent(2 * bytes).unwrap() + 1)
                .unwrap();
        prepare.viewport = Some(oversized.publish(&mut sender).unwrap());
        assert!(
            matches!(map_frames(&prepare, Some(&receiver)), Err(OpenFxHostError::Invalid(reason)) if reason == "shared frame has an invalid size")
        );
    }
}
