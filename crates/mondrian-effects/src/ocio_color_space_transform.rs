use crate::{
    EffectEvalContext, EffectGraphBuildError, EffectNode, EffectPreparationContext, EffectRenderOp,
    EffectResourceDependency, EffectResourceRecovery, PreparedEffectEvaluator,
};
use mondrian_core::{
    ocio_color_space_identity_name, ColorEngine, OcioCpuProcessorSession,
    OcioNamedColorSpaceTransform, TimelineTime, WorkingColorSpace,
};
use std::sync::Arc;

mod mode;
pub use mode::OcioTransformMode;
pub(crate) use mode::CDL_ROWS;

/// The authored named conversion and its explicit return to the Sequence working space.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PreparedOcioColorSpaceTransform {
    to_output: Arc<OcioNamedColorSpaceTransform>,
    to_working: Option<Arc<OcioNamedColorSpaceTransform>>,
    working_space: WorkingColorSpace,
}

impl PreparedOcioColorSpaceTransform {
    /// The authored route and optional working-space normalization, in execution order.
    pub fn passes(&self) -> impl Iterator<Item = &Arc<OcioNamedColorSpaceTransform>> {
        std::iter::once(&self.to_output).chain(self.to_working.iter())
    }

    /// Working-space contract at the effect's output.
    pub const fn working_space(&self) -> WorkingColorSpace {
        self.working_space
    }

    /// Number of Float32 conversions needed by this route.
    pub fn pass_count(&self) -> usize {
        1 + usize::from(self.to_working.is_some())
    }
}

/// Execution failure from a frozen OCIO transform.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("OCIO color-space effect failed: {reason}")]
pub struct OcioColorSpaceTransformError {
    /// Diagnostic from the stock OCIO processor.
    pub reason: String,
}

pub(crate) fn apply_controlled<E>(
    route: &PreparedOcioColorSpaceTransform,
    pixels: &mut [[f32; 4]],
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), crate::adjustment::ControlledRenderOpF32Error<E>> {
    use crate::adjustment::ControlledRenderOpF32Error;
    let mut session = OcioCpuProcessorSession::default();
    checkpoint().map_err(ControlledRenderOpF32Error::Checkpoint)?;
    for tile in pixels.chunks_mut(4096) {
        checkpoint().map_err(ControlledRenderOpF32Error::Checkpoint)?;
        for transform in route.passes() {
            session
                .convert_named_float(transform, tile.as_flattened_mut())
                .map_err(|reason| {
                    ControlledRenderOpF32Error::OcioColorSpaceTransform(
                        OcioColorSpaceTransformError { reason },
                    )
                })?;
        }
    }
    Ok(())
}

pub(crate) fn prepare(
    effect: &EffectNode,
    working_space: WorkingColorSpace,
    resources: EffectPreparationContext<'_>,
) -> Result<PreparedEffectEvaluator, EffectGraphBuildError> {
    let kind = &effect.effect_type;
    let input_id = kind.parameter_id("input_color_space").expect("built-in input ID");
    let output_id = kind.parameter_id("output_color_space").expect("built-in output ID");
    let working_name = ocio_color_space_identity_name(working_space.into());
    let input = effect.evaluate_text_parameter(&input_id, TimelineTime::ZERO);
    let output = effect.evaluate_text_parameter(&output_id, TimelineTime::ZERO);
    let mode = OcioTransformMode::from_node(effect).ok_or_else(|| {
        EffectGraphBuildError::InvalidAuthorState {
            effect_key: kind.key(),
            effect_id: effect.id,
            reason: "OCIO effect requires a valid transform mode".to_owned(),
        }
    })?;
    if mode == OcioTransformMode::Convert && input.is_none() && output.is_none() {
        return Ok(PreparedEffectEvaluator::new(Arc::new(|_, _, _| Ok(()))));
    }
    let input = input.as_deref().unwrap_or(working_name);
    let output = output.as_deref().unwrap_or(working_name);
    let failure = |parameter_id, recovery, reason| EffectGraphBuildError::ResourceUnavailable {
        effect_key: kind.key(),
        effect_id: effect.id,
        parameter_id,
        recovery,
        reason,
    };
    let id = |key: &str| kind.parameter_id(key).expect("OCIO parameter");
    let operation = mode
        .operation(effect)
        .map_err(|(key, reason)| failure(id(key), EffectResourceRecovery::AuthorEdit, reason))?;
    let active = match mode {
        OcioTransformMode::Convert => output_id.clone(),
        OcioTransformMode::DisplayInput => id("view"),
        OcioTransformMode::Look => id("look"),
        OcioTransformMode::File => id("file"),
        OcioTransformMode::Cdl => id("mode"),
    };
    let engine = resources.color_engine().ok_or_else(|| {
        failure(
            active.clone(),
            EffectResourceRecovery::AuthorEdit,
            "OCIO color-space conversion requires the project color engine".to_owned(),
        )
    })?;
    if let ColorEngine::CustomOcio { identity } = engine
        && identity.working_space() != working_name
    {
        return Err(failure(
            active,
            EffectResourceRecovery::ExternalChange,
            "OCIO effect requires the pinned project working space".to_owned(),
        ));
    }
    let mut prepared = if mode == OcioTransformMode::Convert {
        let route_error = |reason: String| {
            let (parameter_id, recovery) =
                if reason.contains("canonical name") || reason.contains("contain no NUL") {
                    let id = if reason.contains(&format!("'{output}'")) {
                        output_id.clone()
                    } else {
                        input_id.clone()
                    };
                    (id, EffectResourceRecovery::AuthorEdit)
                } else {
                    (output_id.clone(), EffectResourceRecovery::ExternalChange)
                };
            failure(parameter_id, recovery, reason)
        };
        if input == output {
            OcioNamedColorSpaceTransform::prepare(engine, input, output).map_err(route_error)?;
            return Ok(PreparedEffectEvaluator::new(Arc::new(|_, _, _| Ok(()))));
        }
        let routes = [(input, output), (output, working_name)];
        let count = if output == working_name { 1 } else { 2 };
        OcioNamedColorSpaceTransform::prepare_batch(engine, &routes[..count])
            .map_err(route_error)?
    } else {
        vec![
            OcioNamedColorSpaceTransform::prepare_effect(engine, working_space, operation)
                .map_err(|reason| {
                    let recovery = if reason.contains("dependency resources changed")
                        || reason.contains("outside the pinned manifest")
                    {
                        EffectResourceRecovery::ExternalChange
                    } else {
                        EffectResourceRecovery::AuthorEdit
                    };
                    failure(active.clone(), recovery, reason)
                })?,
        ]
    }
    .into_iter();
    let route = Arc::new(PreparedOcioColorSpaceTransform {
        to_output: Arc::new(prepared.next().expect("first OCIO route")),
        to_working: prepared.next().map(Arc::new),
        working_space,
    });
    let mut evaluator =
        PreparedEffectEvaluator::new(Arc::new(move |_, _: EffectEvalContext, graph| {
            graph.append_unary(EffectRenderOp::OcioColorSpaceTransform {
                route: Arc::clone(&route),
            });
            Ok(())
        }))
        .with_retained_resource_bytes(std::mem::size_of::<PreparedOcioColorSpaceTransform>());
    if matches!(engine, ColorEngine::CustomOcio { .. }) {
        let dependency = EffectResourceDependency::project_ocio(engine)
            .map_err(|reason| failure(active, EffectResourceRecovery::ExternalChange, reason))?;
        evaluator = evaluator.with_dependency(dependency);
    }
    Ok(evaluator)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        apply_compiled_effect_graph_rgba_f32, instantiate_effect_node, EffectDependencyCheckError,
        EffectFloatFrameView, EffectFrameExtent, EffectType, EffectValueFormat,
        LutPreparationCache, PreparedEffectProgram,
    };
    use mondrian_core::{
        ColorFrameAlpha, ColorSpace, ImageSampling, OcioConfigSource, PropertyValue,
    };

    #[test]
    fn ocio_color_space_transform_graph_executes_named_routes_and_detects_lut_drift() {
        let directory = std::env::temp_dir().join(format!(
            "mondrian-ocio-effect-{}",
            mondrian_core::EffectId::new()
        ));
        std::fs::create_dir(&directory).unwrap();
        let config = directory.join("config.ocio");
        let lut = directory.join("test.cube");
        std::fs::write(&config, r#"ocio_profile_version: 2.1
search_path: .
strictparsing: true
roles:
  default: Linear Rec.2020
  scene_linear: Linear Rec.2020
displays:
  Test Display:
    - !<View> {name: Test View, colorspace: Authored Output}
    - !<View> {name: Decode View, colorspace: Authored Input}
looks:
  - !<Look>
    name: Test Look
    process_space: Linear Rec.2020
    transform: !<MatrixTransform> {matrix: [0.5, 0, 0, 0, 0, 0.75, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]}
  - !<Look>
    name: Missing LUT
    process_space: Linear Rec.2020
    transform: !<FileTransform> {src: not-in-manifest.cube}
colorspaces:
  - !<ColorSpace>
    name: Linear Rec.2020
    isdata: false
  - !<ColorSpace>
    name: Authored Input
    isdata: false
    to_scene_reference: !<MatrixTransform> {matrix: [0.5, 0, 0, 0, 0, 0.75, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]}
  - !<ColorSpace>
    name: Authored Output
    isdata: false
    from_scene_reference: !<FileTransform> {src: test.cube, interpolation: tetrahedral}
"#).unwrap();
        std::fs::write(&lut, "LUT_3D_SIZE 2\n0 0 0\n0.5 0 0\n0 0.5 0\n0.5 0.5 0\n0 0 0.5\n0.5 0 0.5\n0 0.5 0.5\n0.5 0.5 0.5\n").unwrap();
        let working = WorkingColorSpace::LinearRec2020;
        let engine = ColorEngine::custom_ocio(
            OcioConfigSource::Path { path: config.clone() },
            working,
            ColorSpace::Rec709,
            "Test Display",
            "Test View",
        )
        .expect("pin custom config and LUT");
        let mut node = instantiate_effect_node(EffectType::OcioColorSpaceTransform).unwrap();
        for (parameter, value) in [
            ("input_color_space", "Authored Input"),
            ("output_color_space", "Authored Output"),
        ] {
            let id = node.effect_type.parameter_id(parameter).unwrap();
            node.set_static_value_by_parameter(&id, PropertyValue::Text(value.to_string()))
                .unwrap();
        }
        let cache = LutPreparationCache::uncached();
        let program = PreparedEffectProgram::prepare_hierarchical_with_resources(
            &[node],
            &[],
            &[],
            &[],
            working,
            None,
            EffectPreparationContext::with_project_color_engine(&cache, &engine),
            false,
        )
        .expect("compile authored OCIO effect");
        let graph = program.evaluate(TimelineTime::ZERO).unwrap();
        let pixels = [[0.4, 0.8, 0.6, 0.375], [0.6, 0.4, 0.2, 0.0]];
        let extent = EffectFrameExtent::new(2, 1);
        let source = EffectFloatFrameView::new(
            extent,
            EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            ImageSampling::UNIT_SQUARE,
            &pixels,
        );
        let output = apply_compiled_effect_graph_rgba_f32(source, &graph, 0).unwrap();
        assert_eq!(output.alpha(), ColorFrameAlpha::StraightCoverage);
        for (actual, input) in output.pixels().iter().zip(pixels) {
            assert_eq!(actual[3].to_bits(), input[3].to_bits());
            for (channel, scale) in [0.5, 0.75, 1.0].into_iter().enumerate() {
                assert!(
                    (actual[channel] - input[channel] * scale).abs() <= 2.0e-6,
                    "{actual:?}"
                );
            }
        }
        assert!(program.root_resources_are_current().expect("same pinned dependency"));
        let decode = ColorEngine::custom_ocio(
            OcioConfigSource::Path { path: config },
            working,
            ColorSpace::Rec709,
            "Test Display",
            "Decode View",
        )
        .unwrap();
        use mondrian_core::{OcioEffectCatalog, OcioEffectOperation, OcioSceneCdl};
        let catalog = OcioEffectCatalog::for_engine(&engine).unwrap();
        assert_eq!(
            catalog.displays,
            vec![("Test Display".to_owned(), vec!["Test View".to_owned()])]
        );
        let file = catalog.files.first().expect("a frozen LUT reference");
        let compile = |engine: &ColorEngine, mode: &str, key: &str, selection: &str| {
            let kind = EffectType::OcioColorSpaceTransform;
            let mut node = instantiate_effect_node(kind.clone()).unwrap();
            for (name, value) in [
                ("mode", PropertyValue::Enum(mode.to_owned())),
                ("display", PropertyValue::Text("Test Display".to_owned())),
                // A hidden endpoint must not influence another operation.
                (
                    "input_color_space",
                    PropertyValue::Text("stale space".to_owned()),
                ),
                ("slope_red", PropertyValue::Float(0.5)),
                ("offset_green", PropertyValue::Float(0.5)),
                ("power_blue", PropertyValue::Float(2.0)),
                (key, PropertyValue::Text(selection.to_owned())),
            ] {
                node.set_static_value_by_parameter(&kind.parameter_id(name).unwrap(), value)
                    .unwrap();
            }
            PreparedEffectProgram::prepare_hierarchical_with_resources(
                &[node],
                &[],
                &[],
                &[],
                working,
                None,
                EffectPreparationContext::with_project_color_engine(&cache, engine),
                false,
            )
        };
        assert!(compile(&engine, "file", "file", "../test.cube").is_err());
        assert!(compile(&engine, "display_input", "view", "Decode View").is_err());
        assert!(compile(&engine, "look", "look", "Missing LUT").is_err());
        assert!(compile(&engine, "look", "look", "Missing|Test Look").is_err());
        let mut fingerprints = std::collections::HashSet::new();
        let mut frozen_file = None;
        for (engine, mode, key, selection, expected) in [
            (&engine, "file", "file", file.as_str(), [0.2, 0.4, 0.3]),
            (
                &decode,
                "display_input",
                "view",
                "Decode View",
                [0.2, 0.6, 0.6],
            ),
            (&engine, "look", "look", "Test Look", [0.2, 0.6, 0.6]),
            (&engine, "cdl", "look", "Test Look", [0.2, 1.3, 0.36]),
        ] {
            let prepared = compile(engine, mode, key, selection).unwrap();
            let matched = prepared.evaluate(TimelineTime::ZERO).unwrap();
            assert!(fingerprints.insert(matched.semantic_fingerprint()));
            let applied = apply_compiled_effect_graph_rgba_f32(source, &matched, 0).unwrap();
            for (actual, reference) in applied.pixels()[0].iter().zip(expected) {
                assert!(
                    (actual - reference).abs() < 1e-4,
                    "{mode}: {actual} vs {reference}"
                );
            }
            for (actual, before) in applied.pixels().iter().zip(pixels) {
                assert_eq!(actual[3].to_bits(), before[3].to_bits());
            }
            if mode == "file" {
                frozen_file = Some((matched, applied.pixels().to_vec()));
            }
        }
        let (frozen_file, original_file_pixels) = frozen_file.unwrap();
        // Same endpoints and even the same native matrix may be authored in
        // different ways. Both request and processor identity must survive.
        let custom = |operation| {
            OcioNamedColorSpaceTransform::prepare_effect(&engine, working, operation).unwrap()
        };
        let cdl = |slope| {
            let mut values = OcioSceneCdl::IDENTITY;
            values[0] = slope;
            values[1] = 0.75;
            custom(OcioEffectOperation::Cdl(OcioSceneCdl::new(values).unwrap()))
        };
        let a = cdl(0.5);
        let b = cdl(1.5);
        assert_ne!(a, b);
        assert_ne!(a, custom(OcioEffectOperation::Look("Test Look".to_owned())));
        let mut session = OcioCpuProcessorSession::default();
        for (transform, expected) in [(&a, 0.2), (&b, 0.6), (&a, 0.2)] {
            let mut value = pixels[0];
            session.convert_named_float(transform, &mut value).unwrap();
            assert!((value[0] - expected).abs() < 1e-5);
        }
        std::fs::write(
            lut,
            "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n",
        )
        .unwrap();
        assert!(matches!(
            program.root_resources_are_current(),
            Err(EffectDependencyCheckError::ProjectOcio { reason }) if reason.contains("dependency resources changed")
        ));
        let historical = apply_compiled_effect_graph_rgba_f32(source, &graph, 0).unwrap();
        assert_eq!(historical.pixels(), output.pixels());
        assert!(compile(&engine, "file", "file", file).is_err());
        let historical_file =
            apply_compiled_effect_graph_rgba_f32(source, &frozen_file, 0).unwrap();
        assert_eq!(historical_file.pixels(), original_file_pixels);
        std::fs::remove_dir_all(directory).unwrap();
    }
}
