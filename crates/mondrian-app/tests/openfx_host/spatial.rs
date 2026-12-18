//! Project-bound native defaults; contextual author templates remain explicit.
use super::*;
use mondrian_app::openfx_host::{describe_openfx_generator, OpenFxSpatialDefaults};
use mondrian_core::{
    ColorFrameAlpha, ExecutionCancellationToken, InterpolationType, Keyframe, TimeScale,
};
use mondrian_effects::{
    EffectColorDomain, EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision,
};

fn format(alpha: ColorFrameAlpha) -> EffectValueFormat {
    EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        alpha,
    )
}

fn timing(frame: f64) -> OpenFxRenderTiming {
    OpenFxRenderTiming {
        frame,
        frame_rate: 24.0,
        first_frame: 0.0,
        last_frame: 12.0,
    }
}

#[test]
#[ignore = "requires the unmodified OFX_Release_1_0_TAG Rectangle plugin via MONDRIAN_OPENFX_LEGACY_RECTANGLE_BINARY"]
fn official_rectangle_filter_renders_legacy_normalised_corners() {
    let binary =
        PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_LEGACY_RECTANGLE_BINARY").unwrap());
    let executable = product_executable();
    let inspection = inspect_openfx_binary(executable, &binary).unwrap();
    let identifier = "uk.co.thefoundry:GeneratorExample";
    let description = describe_openfx_filter(executable, &inspection, identifier).unwrap();
    for (name, value) in [("corner1", 0.4), ("corner2", 0.6)] {
        let parameter = description.parameters.iter().find(|p| p.name == name).unwrap();
        assert_eq!(
            parameter.double_type,
            Some(OpenFxDoubleType::NormalisedXyAbsolute)
        );
        assert_eq!(
            parameter.default_value,
            OpenFxParameterValue::Double2([value; 2])
        );
    }

    let side = 8;
    let sampling = cpu_contract_sampling(2.0);
    let geometry =
        mondrian_effects::EffectProjectGeometry::new(side, side, sampling.sample_aspect_ratio())
            .unwrap();
    let background = [0.125_f32, 0.25, 0.5, 1.0];
    let fill = [0.75_f32, 0.5, 0.25, 1.0];
    let pixel_format = format(ColorFrameAlpha::PremultipliedFloat);
    let input = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(side, side),
        pixel_format,
        sampling,
        vec![background; (side * side) as usize],
    )
    .unwrap();
    let token = ExecutionCancellationToken::new();
    let mut session = OpenFxFilterSession::prepare(
        executable,
        &inspection,
        identifier,
        side,
        side,
        pixel_format,
        geometry,
        &mut checkpoint(&token),
    )
    .unwrap();
    let mut bindings = constant_parameters([(
        "colour".into(),
        OpenFxParameterValue::Rgba(fill.map(f64::from)),
    )]);
    for (frame, bounds) in [(0.0, 3..4), (1.0, 2..6)] {
        if frame != 0.0 {
            bindings.extend(constant_parameters([
                ("corner1".into(), OpenFxParameterValue::Double2([0.25; 2])),
                ("corner2".into(), OpenFxParameterValue::Double2([0.75; 2])),
            ]));
        }
        let output = session
            .render(&timing(frame), &bindings, &input, &mut checkpoint(&token))
            .unwrap();
        for (y, row) in output.pixels().chunks_exact(side as usize).enumerate() {
            for (x, pixel) in row.iter().enumerate() {
                let ofx_y = side as usize - 1 - y;
                let expected = if bounds.contains(&x) && bounds.contains(&ofx_y) {
                    fill
                } else {
                    background
                };
                assert_eq!(
                    pixel.map(f32::to_bits),
                    expected.map(f32::to_bits),
                    "({x}, {y}) at frame {frame}"
                );
            }
        }
    }
    session.shutdown().unwrap();
}

#[test]
#[ignore = "requires rebuilt Product/GeneratorProbe and MONDRIAN_OPENFX_GENERATOR_MODE=scalar_spatial_defaults"]
fn legacy_normalised_parameters_keep_plugin_coordinates_across_project_sizes() {
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_BINARY").unwrap());
    let executable = product_executable();
    let inspection = inspect_openfx_binary(executable, &binary).unwrap();
    let identifier = "org.mondrian.fixture.ofx-generator";
    let description = describe_openfx_generator(executable, &inspection, identifier).unwrap();
    let parameters = [
        (
            "legacy_x_size",
            OpenFxDoubleType::NormalisedX,
            OpenFxParameterValue::Double(0.125),
        ),
        (
            "legacy_x_position",
            OpenFxDoubleType::NormalisedXAbsolute,
            OpenFxParameterValue::Double(0.25),
        ),
        (
            "legacy_y_size",
            OpenFxDoubleType::NormalisedY,
            OpenFxParameterValue::Double(0.375),
        ),
        (
            "legacy_y_position",
            OpenFxDoubleType::NormalisedYAbsolute,
            OpenFxParameterValue::Double(0.5),
        ),
        (
            "legacy_size",
            OpenFxDoubleType::NormalisedXy,
            OpenFxParameterValue::Double2([0.625, 0.75]),
        ),
        (
            "legacy_position",
            OpenFxDoubleType::NormalisedXyAbsolute,
            OpenFxParameterValue::Double2([0.875, 1.0]),
        ),
    ];
    for (name, interpretation, default) in &parameters {
        let parameter = description
            .parameters
            .iter()
            .find(|parameter| parameter.name.as_str() == *name)
            .unwrap();
        assert_eq!(parameter.double_type, Some(*interpretation));
        assert_eq!(parameter.spatial_defaults, None);
        assert_eq!(&parameter.default_value, default);
    }
    let kind = mondrian_app::openfx_effect::register_selected_openfx_generator(
        executable,
        &inspection,
        identifier,
    )
    .unwrap();
    let token = ExecutionCancellationToken::new();
    let par = SampleAspectRatio::new(2, 1).unwrap();
    let omitted = BTreeMap::new();
    let edited = constant_parameters([(
        "legacy_position".into(),
        OpenFxParameterValue::Double2([0.5, 0.625]),
    )]);
    let defaults = [[0.125_f32, 0.25, 0.375, 0.5], [0.625, 0.75, 0.875, 1.0]];
    let edited_pixels = [[0.3125_f32, 0.25, 0.375, 0.5], [0.625, 0.75, 0.5, 0.625]];
    for (width, height) in [(3, 2), (5, 4)] {
        let geometry = mondrian_effects::EffectProjectGeometry::new(width, height, par).unwrap();
        let effect =
            mondrian_effects::instantiate_effect_node_with_project_geometry(kind.clone(), geometry)
                .unwrap();
        let authored = effect
            .properties
            .iter()
            .map(|(_, property)| property)
            .find(|property| property.descriptor.display_name == "legacy_x_size")
            .unwrap();
        assert_eq!(authored.static_value(), &PropertyValue::Double(0.125));
        let mut curve = authored.clone();
        for (time, value) in [(TimelineTime::ZERO, 0.125), (TimelineTime::ONE, 0.625)] {
            curve
                .set_exact_keyframe(Keyframe::from_preset(
                    time,
                    PropertyValue::Double(value),
                    InterpolationType::Linear,
                ))
                .unwrap();
        }
        let mut animated = edited.clone();
        animated.insert(
            "legacy_x_size".into(),
            OpenFxParameterBinding::curve(
                OpenFxParameterValue::Double(0.3125),
                curve,
                TimeScale::new(24, 1).unwrap(),
            ),
        );
        let mut session = OpenFxFilterSession::prepare_generator(
            executable,
            &inspection,
            identifier,
            3,
            2,
            format(ColorFrameAlpha::StraightFloat),
            geometry,
            &mut checkpoint(&token),
        )
        .unwrap();
        for (frame, bindings, expected) in [
            (8.0, &omitted, defaults),
            (9.0, &animated, edited_pixels),
            (10.0, &omitted, defaults),
        ] {
            let frame = session
                .generate(
                    &timing(frame),
                    cpu_contract_sampling(2.0),
                    bindings,
                    &mut checkpoint(&token),
                )
                .unwrap();
            assert_eq!(frame.pixels().len(), 6);
            for row in frame.pixels().chunks_exact(3) {
                for (column, pixel) in row.iter().enumerate() {
                    assert_eq!(
                        pixel.map(f32::to_bits),
                        expected[column % 2].map(f32::to_bits)
                    );
                }
            }
        }
        session.shutdown().unwrap();
    }
}

#[test]
#[ignore = "requires rebuilt Product/GeneratorProbe and MONDRIAN_OPENFX_GENERATOR_MODE=spatial_defaults"]
fn spatial_defaults_resolve_once_before_create_and_range_admission() {
    let actions = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_GENERATOR_ACTION_LOG").expect("fresh action log"),
    );
    assert!(!actions.exists());
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").unwrap(),
        "spatial_defaults"
    );
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_BINARY").unwrap());
    let inspection = inspect_openfx_binary(product_executable(), &binary).expect("discovery");
    let identifier = "org.mondrian.fixture.ofx-generator";
    let description = describe_openfx_generator(product_executable(), &inspection, identifier)
        .expect("spatial descriptor");
    let position = description.parameters.iter().find(|p| p.name == "position").unwrap();
    assert_eq!(position.double_type, Some(OpenFxDoubleType::XyAbsolute));
    assert_eq!(
        position.spatial_defaults,
        Some(OpenFxSpatialDefaults::Normalised)
    );
    assert_eq!(
        position.default_value,
        OpenFxParameterValue::Double2([0.5, 0.25])
    );
    assert_eq!(
        position.numeric_channels[0].minimum, 1.0,
        "raw seed is outside the canonical bound"
    );
    let canonical = description.parameters.iter().find(|p| p.name == "canonical").unwrap();
    assert_eq!(canonical.double_type, Some(OpenFxDoubleType::Xy));
    assert_eq!(
        canonical.spatial_defaults,
        Some(OpenFxSpatialDefaults::Canonical)
    );
    let kind = mondrian_app::openfx_effect::register_selected_openfx_generator(
        product_executable(),
        &inspection,
        identifier,
    )
    .expect("immutable project-dependent definition");
    let error = mondrian_effects::instantiate_effect_node(kind)
        .expect_err("no unresolved defaults without an owner");
    assert!(error.to_string().contains("owner project geometry"));
    let token = ExecutionCancellationToken::new();
    for (width, height) in [(3, 2), (5, 4)] {
        let geometry = mondrian_effects::EffectProjectGeometry::new(
            width,
            height,
            SampleAspectRatio::new(2, 1).unwrap(),
        )
        .unwrap();
        let project = geometry.canonical_size();
        let mut session = OpenFxFilterSession::prepare_generator(
            product_executable(),
            &inspection,
            identifier,
            3,
            2,
            format(ColorFrameAlpha::StraightFloat),
            geometry,
            &mut checkpoint(&token),
        )
        .expect("transport owner");
        let pid = session.worker_process_id();
        let owner = session.processor_owner();
        let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for (frame, explicit_seed) in [(0.0, false), (6.0, true), (3.0, false)] {
                let parameters = if explicit_seed {
                    constant_parameters([(
                        "size".into(),
                        OpenFxParameterValue::Double2([1.0, 1.0]),
                    )])
                } else {
                    BTreeMap::new()
                };
                let output = session
                    .generate(
                        &timing(frame),
                        cpu_contract_sampling(2.0),
                        &parameters,
                        &mut checkpoint(&token),
                    )
                    .expect("actual spatial Generate");
                let size = if explicit_seed { [1.0, 1.0] } else { project };
                let canonical = if frame == 3.0 { [8.0, 9.0] } else { [4.0, 5.0] };
                let expected = [
                    size[0] as f32,
                    size[1] as f32,
                    (project[0] * 0.5
                        + project[1] * 0.25 / 16.0
                        + canonical[0] / 128.0
                        + canonical[1] / 1024.0) as f32,
                    0.75,
                ];
                assert_eq!(output.format(), format(ColorFrameAlpha::StraightFloat));
                assert_eq!(output.pixels().len(), 6);
                for actual in output.pixels() {
                    assert_eq!(actual.map(f32::to_bits), expected.map(f32::to_bits));
                }
                assert_eq!(session.worker_process_id(), pid);
                assert_eq!(session.processor_owner(), owner);
            }
        }));
        let shutdown = session.shutdown();
        drop(session);
        if let Err(panic) = target {
            std::panic::resume_unwind(panic);
        }
        shutdown.expect("original bounded spatial owner shutdown");
    }
    // Resolving 0.5 against a one-pixel project stays below hard minimum1.
    // It must fail native construction rather than clamp or substitute a seed.
    let before = std::fs::read_to_string(&actions).expect("actual successful actions").len();
    let geometry =
        mondrian_effects::EffectProjectGeometry::new(1, 1, SampleAspectRatio::new(1, 1).unwrap())
            .unwrap();
    let mut rejected = OpenFxFilterSession::prepare_generator(
        product_executable(),
        &inspection,
        identifier,
        3,
        2,
        format(ColorFrameAlpha::StraightFloat),
        geometry,
        &mut checkpoint(&token),
    )
    .expect("lazy transport owner");
    let result = rejected.generate(
        &timing(0.0),
        cpu_contract_sampling(2.0),
        &BTreeMap::new(),
        &mut checkpoint(&token),
    );
    let shutdown = rejected.shutdown();
    drop(rejected);
    assert!(
        matches!(result, Err(OpenFxHostError::WorkerFailed(_))),
        "invalid resolved default must not publish: {result:?}"
    );
    shutdown.expect("original bounded rejected-default shutdown");
    let actions = std::fs::read_to_string(actions).expect("actual rejected-instance actions");
    let rejected = &actions[before..];
    assert!(rejected.lines().any(|line| line == "OfxImageEffectActionDescribeInContext"));
    assert!(rejected.lines().any(|line| line == "OfxActionUnload"));
    assert!(
        !rejected.lines().any(|line| matches!(
            line,
            "OfxActionCreateInstance" | "OfxImageEffectActionRender"
        )),
        "resolved bounds must be admitted before plugin callbacks: {rejected}"
    );
}

#[test]
#[ignore = "requires rebuilt Product/GeneratorProbe and MONDRIAN_OPENFX_GENERATOR_MODE=scalar_spatial_defaults"]
fn single_axis_spatial_parameters_use_project_geometry_and_preserve_explicit_values() {
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").unwrap(),
        "scalar_spatial_defaults",
    );
    let actions = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_ACTION_LOG").unwrap());
    assert!(!actions.exists());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_BINARY").unwrap());
    let inspection = inspect_openfx_binary(product_executable(), &binary).unwrap();
    let identifier = "org.mondrian.fixture.ofx-generator";
    let description =
        describe_openfx_generator(product_executable(), &inspection, identifier).unwrap();
    let parameters = [
        (
            "x_size",
            OpenFxDoubleType::X,
            OpenFxSpatialDefaults::Normalised,
            0.5,
        ),
        (
            "x_position",
            OpenFxDoubleType::XAbsolute,
            OpenFxSpatialDefaults::Normalised,
            0.25,
        ),
        (
            "y_size",
            OpenFxDoubleType::Y,
            OpenFxSpatialDefaults::Normalised,
            0.5,
        ),
        (
            "y_position",
            OpenFxDoubleType::YAbsolute,
            OpenFxSpatialDefaults::Normalised,
            0.25,
        ),
        (
            "canonical_x",
            OpenFxDoubleType::X,
            OpenFxSpatialDefaults::Canonical,
            3.0,
        ),
    ];
    for (name, interpretation, coordinates, seed) in parameters {
        let parameter = description.parameters.iter().find(|p| p.name == name).unwrap();
        assert_eq!(parameter.double_type, Some(interpretation));
        assert_eq!(parameter.spatial_defaults, Some(coordinates));
        assert_eq!(parameter.default_value, OpenFxParameterValue::Double(seed));
    }
    let kind = mondrian_app::openfx_effect::register_selected_openfx_generator(
        product_executable(),
        &inspection,
        identifier,
    )
    .unwrap();
    let par = SampleAspectRatio::new(2, 1).unwrap();
    let token = ExecutionCancellationToken::new();
    let pixel_format = format(ColorFrameAlpha::StraightFloat);
    let explicit = constant_parameters([
        ("x_size".into(), OpenFxParameterValue::Double(2.0)),
        ("x_position".into(), OpenFxParameterValue::Double(1.0)),
        ("y_size".into(), OpenFxParameterValue::Double(3.0)),
        ("y_position".into(), OpenFxParameterValue::Double(4.0)),
    ]);
    let omitted = BTreeMap::new();
    for (width, height) in [(3, 2), (5, 4)] {
        let geometry = mondrian_effects::EffectProjectGeometry::new(width, height, par).unwrap();
        let [x, y] = geometry.canonical_size();
        let effect =
            mondrian_effects::instantiate_effect_node_with_project_geometry(kind.clone(), geometry)
                .unwrap();
        for (name, expected) in [
            ("x_size", x * 0.5),
            ("x_position", x * 0.25),
            ("y_size", y * 0.5),
            ("y_position", y * 0.25),
            ("canonical_x", 3.0),
        ] {
            let property = effect
                .properties
                .iter()
                .map(|(_, property)| property)
                .find(|property| property.descriptor.display_name == name)
                .unwrap();
            assert_eq!(property.static_value(), &PropertyValue::Double(expected));
        }
        let mut session = OpenFxFilterSession::prepare_generator(
            product_executable(),
            &inspection,
            identifier,
            3,
            2,
            pixel_format,
            geometry,
            &mut checkpoint(&token),
        )
        .unwrap();
        let [x, y] = [x as f32, y as f32];
        let blue = x * 0.25 + y * 0.25 / 16.0;
        let pid = session.worker_process_id();
        let owner = session.processor_owner();
        for (frame, bindings, expected) in [
            (0.0, &omitted, [x * 0.5, y * 0.5, blue + 3.0 / 256.0, 0.75]),
            (
                3.0,
                &explicit,
                [2.0, 3.0, 1.0 + 4.0 / 16.0 + 3.0 / 256.0, 0.75],
            ),
            (6.0, &omitted, [x * 0.5, y * 0.5, blue + 3.0 / 256.0, 0.75]),
            (7.0, &omitted, [x * 0.5, y * 0.5, blue + 7.0 / 256.0, 0.75]),
        ] {
            let output = session
                .generate(
                    &timing(frame),
                    cpu_contract_sampling(2.0),
                    bindings,
                    &mut checkpoint(&token),
                )
                .unwrap();
            assert_eq!(output.format(), pixel_format);
            assert_eq!(output.pixels().len(), 6);
            for pixel in output.pixels() {
                assert_eq!(pixel.map(f32::to_bits), expected.map(f32::to_bits));
            }
            assert_eq!(session.worker_process_id(), pid);
            assert_eq!(session.processor_owner(), owner);
        }
        session.shutdown().unwrap();
    }
    // This window admits the original XY fixture defaults. Only the 0.5
    // vertical scalar falls outside its canonical lower bound (0.75).
    let invalid = mondrian_effects::EffectProjectGeometry::new(1, 1, par).unwrap();
    assert!(
        mondrian_effects::instantiate_effect_node_with_project_geometry(kind, invalid).is_err()
    );
    let before = std::fs::read_to_string(&actions).unwrap().len();
    let mut rejected = OpenFxFilterSession::prepare_generator(
        product_executable(),
        &inspection,
        identifier,
        3,
        2,
        pixel_format,
        invalid,
        &mut checkpoint(&token),
    )
    .unwrap();
    let result = rejected.generate(
        &timing(0.0),
        cpu_contract_sampling(2.0),
        &omitted,
        &mut checkpoint(&token),
    );
    let shutdown = rejected.shutdown();
    assert!(
        matches!(result, Err(OpenFxHostError::WorkerFailed(_))),
        "{result:?}"
    );
    shutdown.unwrap();
    let actions = std::fs::read_to_string(actions).unwrap();
    assert!(actions[before..]
        .lines()
        .any(|line| line == "OfxImageEffectActionDescribeInContext"));
    assert!(!actions[before..].lines().any(|line| matches!(
        line,
        "OfxActionCreateInstance" | "OfxImageEffectActionRender",
    )));
}

#[test]
#[ignore = "requires rebuilt Product and published Natron-2.3.16-beta3 Misc.ofx via MONDRIAN_OPENFX_INVERT_BINARY"]
fn published_constant_generator_preserves_float_pixels_and_resident_owner() {
    assert!(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_MODE").is_none());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_INVERT_BINARY").unwrap());
    let inspection =
        inspect_openfx_binary(product_executable(), &binary).expect("published discovery");
    let identifier = "net.sf.openfx.ConstantPlugin";
    let description = describe_openfx_generator(product_executable(), &inspection, identifier)
        .expect("published Generator descriptor");
    for name in ["bottomLeft", "size"] {
        assert_eq!(
            description.parameters.iter().find(|p| p.name == name).unwrap().spatial_defaults,
            Some(OpenFxSpatialDefaults::Normalised)
        );
    }
    let checker = describe_openfx_generator(
        product_executable(),
        &inspection,
        "net.sf.openfx.CheckerBoardPlugin",
    )
    .expect("CheckerBoard metadata only");
    assert_eq!(
        checker
            .parameters
            .iter()
            .find(|p| p.name == "boxSize")
            .unwrap()
            .spatial_defaults,
        Some(OpenFxSpatialDefaults::Canonical)
    );
    let geometry =
        mondrian_effects::EffectProjectGeometry::new(3, 2, SampleAspectRatio::new(2, 1).unwrap())
            .unwrap();
    let token = ExecutionCancellationToken::new();
    let mut session = OpenFxFilterSession::prepare_generator(
        product_executable(),
        &inspection,
        identifier,
        3,
        2,
        format(ColorFrameAlpha::PremultipliedFloat),
        geometry,
        &mut checkpoint(&token),
    )
    .expect("actual published Generator owner");
    let pid = session.worker_process_id();
    let owner = session.processor_owner();
    let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for (frame, color) in [
            (0.0, [0.25, 0.5, 0.75, 1.0]),
            (6.0, [-0.125, 1.5, 0.25, 1.0]),
            (3.0, [0.5, 0.25, 0.125, 1.0]),
            (6.0, [-0.125, 1.5, 0.25, 1.0]),
        ] {
            let parameters =
                constant_parameters([("color".into(), OpenFxParameterValue::Rgba(color))]);
            let output = session
                .generate(
                    &timing(frame),
                    cpu_contract_sampling(2.0),
                    &parameters,
                    &mut checkpoint(&token),
                )
                .expect("published actual CPU Render");
            assert_eq!(output.format(), format(ColorFrameAlpha::PremultipliedFloat));
            assert_eq!(output.pixels().len(), 6);
            for actual in output.pixels() {
                assert_eq!(
                    actual.map(f32::to_bits),
                    color.map(|x| (x as f32).to_bits())
                );
            }
            assert_eq!(session.worker_process_id(), pid);
            assert_eq!(session.processor_owner(), owner);
        }
    }));
    let shutdown = session.shutdown();
    drop(session);
    if let Err(panic) = target {
        std::panic::resume_unwind(panic);
    }
    shutdown.expect("original bounded published Generator shutdown");
}
