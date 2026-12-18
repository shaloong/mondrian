//! Declaration, connection and delivered image identities stay independent.
use super::*;

fn description() -> OpenFxFilterDescription {
    OpenFxFilterDescription {
        backend: crate::openfx_host::OpenFxRenderBackend::Cpu,
        frame_order: crate::openfx_host::OpenFxFrameOrder::Independent,
        instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
        identifier: "test.general".into(),
        label: "General layout".into(),
        parameters: Vec::new(),
        buttons: Vec::new(),
        group_layout: Vec::new(),
        clips: ["Backdrop", "Foreground", "Detail", "Mask", "Output"]
            .map(|name| OpenFxClipDescription {
                name: name.into(),
                optional: name == "Mask",
                temporal_access: name != "Output",
                is_mask: name == "Mask",
                supported_components: vec![if name == "Mask" {
                    OpenFxClipComponent::Alpha
                } else {
                    OpenFxClipComponent::Rgba
                }],
            })
            .into(),
    }
}

fn names() -> Vec<String> {
    // Compiler slot order deliberately differs from declaration order.
    ["Detail", "Backdrop", "Foreground"].map(String::from).into()
}

#[test]
fn general_connections_keep_exact_names_and_required_optional_component_facts() {
    let description = description();
    let layout = OpenFxInputLayout::named(&description, names()).unwrap();
    assert_eq!(layout, OpenFxInputLayout::named_rgba(names()));
    let masked = OpenFxInputLayout::named(
        &description,
        ["Detail", "Mask", "Backdrop", "Foreground"].map(String::from).into(),
    )
    .unwrap();
    let slot = source_input::InputClip::Named { slot: 1 };
    assert_eq!(masked.port(slot).unwrap().name, "Mask");
    assert_eq!(masked.components(slot).unwrap(), OpenFxClipComponent::Alpha);
    let wire = serde_json::to_vec(&masked).unwrap();
    assert_eq!(
        serde_json::from_slice::<OpenFxInputLayout>(&wire).unwrap(),
        masked
    );
    assert_eq!(layout.input_count(), 3);
    assert!(!layout.has_source());
    for invalid in [
        vec!["Backdrop", "Foreground"],
        vec!["Backdrop", "Foreground", "Detail", "Unknown"],
        vec!["Backdrop", "Foreground", "Detail", "Output"],
        vec!["Backdrop", "Foreground", "Detail", "Detail"],
    ] {
        assert!(OpenFxInputLayout::named(
            &description,
            invalid.into_iter().map(String::from).collect()
        )
        .is_err());
    }
    let mut alpha_output = description.clone();
    alpha_output.clips.last_mut().unwrap().supported_components = vec![OpenFxClipComponent::Alpha];
    assert_eq!(
        OpenFxInputLayout::named(&alpha_output, names()).unwrap(),
        layout
    );
    alpha_output.clips.last_mut().unwrap().supported_components.clear();
    assert!(OpenFxInputLayout::named(&alpha_output, names()).is_err());
    let mut optional_source = description;
    optional_source
        .clips
        .retain(|clip| clip.name == "Backdrop" || clip.name == "Output");
    optional_source.clips[0].optional = true;
    assert!(OpenFxInputLayout::named(&optional_source, Vec::new()).is_ok());
}

#[test]
fn component_admission_is_per_clip_and_keeps_fixed_contexts_rgba() {
    use OpenFxClipComponent::{Alpha, Rgb, Rgba};

    let mut description = description();
    description.clips[0].supported_components = vec![Alpha, Rgba];
    let layout = OpenFxInputLayout::named(&description, names()).unwrap();
    let backdrop = source_input::InputClip::Named { slot: 1 };
    let detail = source_input::InputClip::Named { slot: 0 };
    assert_eq!(layout.components(backdrop).unwrap(), Rgba);
    assert!(layout.allows_components(backdrop, Alpha));
    assert!(!layout.allows_components(backdrop, Rgb));
    assert!(!layout.allows_components(detail, Alpha));
    assert!(!OpenFxInputLayout::Source.allows_components(source_input::InputClip::Source, Alpha));

    let mut wire = serde_json::to_value(&layout).unwrap();
    wire["clips"][1]["allowed_components"] = serde_json::json!(0);
    let malformed: OpenFxInputLayout = serde_json::from_value(wire).unwrap();
    assert!(malformed.validate(OpenFxContext::General).is_err());
}

#[test]
fn zero_named_wire_identity_is_neither_legacy_source_nor_generator() {
    let zero = OpenFxInputLayout::Named(Box::new([]));
    for layout in [
        zero.clone(),
        OpenFxInputLayout::Source,
        OpenFxInputLayout::OutputOnly,
    ] {
        let wire = serde_json::to_value(&layout).unwrap();
        assert_eq!(
            serde_json::from_value::<OpenFxInputLayout>(wire).unwrap(),
            layout
        );
    }
    assert_eq!(zero.input_count(), 0);
    assert!(zero.ports().unwrap().is_empty());
    assert_ne!(
        serde_json::to_value(&zero).unwrap(),
        serde_json::to_value(OpenFxInputLayout::OutputOnly).unwrap()
    );
    assert!(zero.validate(OpenFxContext::General).is_ok());
    assert!(zero.validate(OpenFxContext::Generator).is_err());
    assert!(OpenFxInputLayout::OutputOnly.validate(OpenFxContext::General).is_err());
    assert!(OpenFxInputLayout::for_context(OpenFxContext::General).is_err());
    for wire in [
        serde_json::json!({"kind":"named"}),
        serde_json::json!({"kind":"named","clips":null}),
        serde_json::json!({"kind":"named","clips":[],"fallback":true}),
        serde_json::json!({"kind":"output_only","clips":[]}),
    ] {
        assert!(serde_json::from_value::<OpenFxInputLayout>(wire).is_err());
    }
}

#[test]
fn connection_bounds_and_transition_order_are_enforced_before_native_creation() {
    let bound = OpenFxInputLayout::MAX_NAMED_INPUTS;
    let layout = |n| OpenFxInputLayout::named_rgba((0..n).map(|i| format!("Port{i}")));
    assert!(layout(bound).validate(OpenFxContext::General).is_ok());
    assert!(layout(bound + 1).validate(OpenFxContext::General).is_err());
    for bad in ["", "Output", "nul\0name", &"x".repeat(257)] {
        assert!(OpenFxInputLayout::named_rgba([bad.into()])
            .validate(OpenFxContext::General)
            .is_err());
    }
    assert!(OpenFxInputLayout::named_rgba(["β".into()])
        .validate(OpenFxContext::General)
        .is_ok());
    let transition = OpenFxInputLayout::for_context(OpenFxContext::Transition).unwrap();
    assert!(transition.validate(OpenFxContext::Transition).is_ok());
    let reversed = OpenFxInputLayout::named_rgba(["SourceTo".into(), "SourceFrom".into()]);
    assert!(reversed.validate(OpenFxContext::Transition).is_err());
    assert!(reversed.validate(OpenFxContext::General).is_ok());
}

#[test]
fn delivered_three_port_set_is_identity_order_independent_and_zero_stays_explicit() {
    let timing = OpenFxRenderTiming {
        frame: 0.25,
        frame_rate: 16.,
        first_frame: 0.,
        last_frame: 2.,
    };
    let input = |slot| DeliveredInput {
        clip: source_input::InputClip::Named { slot },
        range: InputRange { first: -1., last: 3. },
        alpha: mondrian_core::ColorFrameAlpha::StraightFloat,
        sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
        current: source_input::InputGeometry {
            time: timing.frame,
            x: 0,
            y: 0,
            width: 4,
            height: 3,
            pixel_aspect_ratio: 1.,
            canonical_rod: [0., 0., 4., 3.],
        },
        images: None,
    };
    let mut values = [input(2), input(0), input(1)];
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    assert!(validate_set(&values, 3, &timing, sampling).is_ok());
    assert!(validate_set(&values, 2, &timing, sampling).is_err());
    values[0].clip = values[1].clip;
    assert!(validate_set(&values, 3, &timing, sampling).is_err());
    assert!(validate_set(&[], 0, &timing, sampling).is_ok());
    assert!(validate_set(&[], 1, &timing, sampling).is_err());
    assert!(validate_ranges(&[], timing.frame).is_ok());
    assert!(validate_ranges(&[InputRange { first: f64::NAN, last: 3. }], timing.frame).is_err());
}
