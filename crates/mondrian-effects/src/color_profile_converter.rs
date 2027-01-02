use crate::{
    EffectGraphBuildError, EffectNode, EffectPreparationContext, EffectRenderOp,
    EffectResourceDependency, EffectResourceRecovery, Lut3D, PreparedEffectEvaluator,
    PreparedLut3D,
};
use mondrian_core::{
    display_calibration::IccProfileFingerprint,
    icc_rgb_transform::{
        read_rgb_profile_file, IccRgbTransformError, IccRgbTransformLut, IccRgbTransformOptions,
        IccSceneCompensation,
    },
    IccRenderingIntent, ParameterId, ParameterResourceReference, PropertyValue, TimelineTime,
    WorkingColorSpace,
};
use std::sync::Arc;

pub(crate) fn prepare(
    effect: &EffectNode,
    _working_space: WorkingColorSpace,
    _resources: EffectPreparationContext<'_>,
) -> Result<PreparedEffectEvaluator, EffectGraphBuildError> {
    let kind = &effect.effect_type;
    let id = |parameter| kind.parameter_id(parameter).expect("built-in ICC parameter ID");
    let input_id = id("input_profile");
    let output_id = id("output_profile");
    let time = TimelineTime::ZERO;
    let input = effect.evaluate_resource_parameter(&input_id, time);
    let output = effect.evaluate_resource_parameter(&output_id, time);
    if matches!(input, None | Some(ParameterResourceReference::Unbound))
        && matches!(output, None | Some(ParameterResourceReference::Unbound))
    {
        return Ok(PreparedEffectEvaluator::new(Arc::new(|_, _, _| Ok(()))));
    }
    let failure = |parameter_id, recovery, reason| EffectGraphBuildError::ResourceUnavailable {
        effect_key: kind.key(),
        effect_id: effect.id,
        parameter_id,
        recovery,
        reason,
    };
    let load = |value, parameter_id: &ParameterId| {
        let repair = |reason| {
            failure(
                parameter_id.clone(),
                EffectResourceRecovery::AuthorEdit,
                reason,
            )
        };
        let Some(ParameterResourceReference::ExternalFile { path }) = value else {
            return Err(repair("select an external ICC profile".to_owned()));
        };
        let path = path.into_native_path().map_err(|error| repair(error.to_string()))?;
        if !path.is_absolute() {
            return Err(repair(
                "ICC resource has no absolute Project directory owner".to_owned(),
            ));
        }
        let bytes = read_rgb_profile_file(&path).map_err(|error| {
            failure(
                parameter_id.clone(),
                EffectResourceRecovery::ExternalChange,
                format!("{}: {error}", path.display()),
            )
        })?;
        let fingerprint = IccProfileFingerprint::from_bytes(&bytes);
        Ok((
            bytes,
            EffectResourceDependency::IccProfile { path, fingerprint },
        ))
    };
    let (input, input_dependency) = load(input, &input_id)?;
    let (output, output_dependency) = load(output, &output_id)?;
    let intent = match effect.evaluate_enum_parameter(&id("intent"), time).as_deref() {
        Some("perceptual") => IccRenderingIntent::Perceptual,
        Some("saturation") => IccRenderingIntent::Saturation,
        Some("absolute_colorimetric") => IccRenderingIntent::AbsoluteColorimetric,
        _ => IccRenderingIntent::RelativeColorimetric,
    };
    let enabled = |name| {
        matches!(
            effect.evaluate_parameter(&id(name), time),
            Some(PropertyValue::Bool(true))
        )
    };
    let options = IccRgbTransformOptions {
        linearize_input: enabled("linearize_input"),
        linearize_output: enabled("linearize_output"),
        intent,
        black_point_compensation: enabled("black_point_compensation"),
        scene_compensation: match effect
            .evaluate_enum_parameter(&id("scene_compensation"), time)
            .as_deref()
        {
            Some("enabled") => IccSceneCompensation::Enabled,
            Some("disabled") => IccSceneCompensation::Disabled,
            _ => IccSceneCompensation::Automatic,
        },
    };
    let baked = IccRgbTransformLut::from_profiles(&input, &output, options).map_err(|error| {
        let parameter_id = if matches!(error, IccRgbTransformError::Profile { side: "input", .. }) {
            input_id
        } else {
            output_id
        };
        failure(
            parameter_id,
            EffectResourceRecovery::ExternalChange,
            error.to_string(),
        )
    })?;
    let sqrt_input = baked.sqrt_input;
    let lut = Arc::new(PreparedLut3D::new(Lut3D {
        name: "ICC Profile Conversion".to_owned(),
        size: baked.edge,
        domain_min: [0.0; 3],
        domain_max: [1.0; 3],
        data: baked.samples,
    }));
    let retained = lut.retained_bytes_estimate();
    Ok(PreparedEffectEvaluator::new(Arc::new(move |_, _, graph| {
        graph.append_unary(EffectRenderOp::ColorProfileConverter {
            lut: Arc::clone(&lut),
            sqrt_input,
        });
        Ok(())
    }))
    .with_retained_resource_bytes(retained)
    .with_dependency(input_dependency)
    .with_dependency(output_dependency))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        apply_compiled_effect_graph_rgba_f32, instantiate_effect_node, EffectColorDomain,
        EffectFloatFrameView, EffectFrameExtent, EffectType, EffectValueFormat,
        EffectWorkingPrecision, PreparedEffectProgram,
    };
    use mondrian_core::{ColorFrameAlpha, ImageSampling};
    include!("../../mondrian-core/test-support/icc_rgb_fixture.rs");

    #[test]
    fn linear_input_profile_matches_analytic_srgb_in_the_shadows() {
        let dir = std::env::temp_dir().join(format!(
            "mondrian-icc-dark-{}",
            mondrian_core::EffectId::new()
        ));
        std::fs::create_dir(&dir).unwrap();
        let input = dir.join("linear.icc");
        let output = dir.join("display.icc");
        std::fs::write(&input, matrix_profile(256, [0.9642, 1.0, 0.8249], None)).unwrap();
        std::fs::write(&output, srgb_profile()).unwrap();
        let kind = EffectType::ColorProfileConverter;
        let mut node = instantiate_effect_node(kind.clone()).unwrap();
        for (field, path) in [("input_profile", input), ("output_profile", output)] {
            node.set_static_value_by_parameter(
                &kind.parameter_id(field).unwrap(),
                PropertyValue::Resource(ParameterResourceReference::ExternalFile {
                    path: path.into(),
                }),
            )
            .unwrap();
        }
        let graph = crate::compile_clip_effect_graph(
            &[node],
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        let source = (0..1024)
            .map(|index| {
                let x = index as f32 / 1023.0;
                [x, x * 0.04, x * 0.01, 0.375]
            })
            .collect::<Vec<_>>();
        let result = apply_compiled_effect_graph_rgba_f32(
            EffectFloatFrameView::new(
                EffectFrameExtent::new(1024, 1),
                EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    ColorFrameAlpha::StraightCoverage,
                ),
                ImageSampling::UNIT_SQUARE,
                &source,
            ),
            &graph,
            0,
        )
        .unwrap();
        let srgb = |x: f32| {
            if x <= 0.003_130_8 {
                x * 12.92
            } else {
                1.055 * x.powf(1.0 / 2.4) - 0.055
            }
        };
        let mut maximum_error = 0.0_f32;
        for (input, output) in source.into_iter().zip(result.pixels()) {
            for channel in 0..3 {
                maximum_error = maximum_error.max((output[channel] - srgb(input[channel])).abs());
            }
            assert_eq!(output[3], input[3]);
        }
        eprintln!("Linear ICC to sRGB analytic-reference peak {maximum_error:.9e}");
        assert!(maximum_error < 1.0e-3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn color_profile_converter_freezes_both_files_and_changes_float_pixels() {
        let dir =
            std::env::temp_dir().join(format!("mondrian-icc-{}", mondrian_core::EffectId::new()));
        std::fs::create_dir(&dir).unwrap();
        let input = dir.join("source.icc");
        let output = dir.join("destination.icm");
        let white = [0.9642, 1.0, 0.8249];
        std::fs::write(&input, matrix_profile(512, white, None)).unwrap();
        std::fs::write(&output, matrix_profile(256, white, None)).unwrap();
        let kind = EffectType::ColorProfileConverter;
        let mut node = instantiate_effect_node(kind.clone()).unwrap();
        let input_id = kind.parameter_id("input_profile").unwrap();
        let output_id = kind.parameter_id("output_profile").unwrap();
        let bind = |node: &mut EffectNode, id, path: &std::path::Path| {
            node.set_static_value_by_parameter(
                id,
                PropertyValue::Resource(ParameterResourceReference::ExternalFile {
                    path: path.into(),
                }),
            )
            .unwrap();
        };
        bind(&mut node, &input_id, &input);
        let space = WorkingColorSpace::LinearRec709;
        assert!(matches!(
            PreparedEffectProgram::prepare(std::slice::from_ref(&node), &[], space),
            Err(EffectGraphBuildError::ResourceUnavailable { parameter_id, .. }) if parameter_id == output_id
        ));
        bind(&mut node, &output_id, &output);
        let program = PreparedEffectProgram::prepare(&[node], &[], space).unwrap();
        let graph = program.evaluate(TimelineTime::ZERO).unwrap();
        let pixels = [[0.5, 0.25, 0.75, 0.375]];
        let source = EffectFloatFrameView::new(
            EffectFrameExtent::new(1, 1),
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            ImageSampling::UNIT_SQUARE,
            &pixels,
        );
        let render = || apply_compiled_effect_graph_rgba_f32(source, &graph, 0).unwrap();
        let converted = render();
        for (value, expected) in
            converted.pixels()[0].into_iter().zip([0.25, 0.0625, 0.5625, 0.375])
        {
            assert!((value - expected).abs() <= 1.0e-4, "{value} vs {expected}");
        }
        assert!(program.root_resources_are_current().unwrap());
        std::fs::write(&output, matrix_profile(384, white, None)).unwrap();
        assert!(!program.root_resources_are_current().unwrap());
        std::fs::write(&output, matrix_profile(256, white, None)).unwrap();
        std::fs::write(&input, matrix_profile(384, white, None)).unwrap();
        assert!(!program.root_resources_are_current().unwrap());
        assert_eq!(render().pixels(), converted.pixels());
        std::fs::remove_file(&input).unwrap();
        assert!(matches!(
            program.root_resources_are_current(),
            Err(crate::EffectDependencyCheckError::Unreadable { path, .. }) if path == input
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
