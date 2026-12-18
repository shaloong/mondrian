//! Host author controls for the mandatory Retimer pseudo-parameter.
//! Values and animation remain in the original Core PropertyBag.
use super::*;
use mondrian_core::automation::ParameterEnumOption;
use mondrian_core::{Rational, TimelineTime};

pub(super) use crate::openfx_host::OPENFX_RETIMER_SOURCE_TIME as SOURCE_TIME;
pub(super) const MODE_ID: &str = "openfx.host.retimer.mapping";
pub(super) const FRAME_ID: &str = "openfx.host.retimer.source_frame";

/// Immutable definition bindings only; no second author-value store.
pub(super) struct Controls {
    mode: ParameterId,
    frame: ParameterId,
}

impl Controls {
    pub(super) fn define(
        description: &OpenFxFilterDescription,
        properties: &mut PropertyBag,
    ) -> Result<Self, OpenFxEffectRegistrationError> {
        let invalid = |reason: String| OpenFxEffectRegistrationError::Schema(reason);
        let mut mandated = description.parameters.iter().filter(|p| p.name == SOURCE_TIME);
        if mandated
            .next()
            .is_none_or(|p| !matches!(p.default_value, OpenFxParameterValue::Double(_)))
            || mandated.next().is_some()
        {
            return Err(invalid(
                "Retimer requires exactly one scalar Double SourceTime".into(),
            ));
        }
        let mode = ParameterId::new(MODE_ID).map_err(|e| invalid(e.to_string()))?;
        let frame = ParameterId::new(FRAME_ID).map_err(|e| invalid(e.to_string()))?;
        let mut mapping = PropertyDescriptor::try_new(
            MODE_ID,
            "Time Mapping",
            PropertyValue::Enum("identity".into()),
        )
        .map_err(|e| invalid(e.to_string()))?
        .with_parameter_id(mode.clone())
        .with_animatable(false)
        .with_enum_options(vec![
            ParameterEnumOption::new("identity", "Identity", "openfx-retimer-identity"),
            ParameterEnumOption::new("custom", "Custom Source Frame", "openfx-retimer-custom"),
        ]);
        mapping.schema.message_id = "openfx-retimer-mapping".into();
        let hard =
            ParameterNumericRange::new(-f64::MAX, f64::MAX).map_err(|e| invalid(e.to_string()))?;
        // A bounded inspector slider is not a bound on typed or animated frames.
        let soft =
            ParameterNumericRange::new(-1000.0, 1000.0).map_err(|e| invalid(e.to_string()))?;
        let numeric =
            ParameterNumericContract::new(hard, soft, None, ParameterInvalidValuePolicy::Reject)
                .map_err(|e| invalid(e.to_string()))?;
        let mut source = PropertyDescriptor::try_new(
            FRAME_ID,
            "Custom Source Frame",
            PropertyValue::Double(0.0),
        )
        .map_err(|e| invalid(e.to_string()))?
        .with_parameter_id(frame.clone())
        .with_animatable(true)
        .with_numeric_contract(ParameterUnit::Unitless, numeric);
        source.schema.message_id = "openfx-retimer-source-frame".into();
        for (order, descriptor) in [(0, &mut mapping), (1, &mut source)] {
            descriptor.ui_metadata.display_order = Some(order);
            descriptor.ui_metadata.group_name = Some("Retimer Time Mapping".into());
            descriptor.validate().map_err(|e| invalid(e.to_string()))?;
        }
        properties.define(mapping);
        properties.define(source);
        Ok(Self { mode, frame })
    }

    pub(super) fn binding(
        &self,
        effect: &mondrian_effects::EffectNode,
        time: TimelineTime,
        rate: Rational,
    ) -> Result<OpenFxParameterBinding, String> {
        match effect.evaluate_parameter(&self.mode, time) {
            Some(PropertyValue::Enum(mode)) if mode == "identity" => {
                Ok(OpenFxParameterBinding::identity_time())
            }
            Some(PropertyValue::Enum(mode)) if mode == "custom" => {
                let value = match effect.evaluate_parameter(&self.frame, time) {
                    Some(PropertyValue::Double(value)) if value.is_finite() => value,
                    _ => return Err("Retimer custom source frame must be a finite Double".into()),
                };
                let address = effect
                    .properties
                    .unique_address_for_parameter_id(&self.frame)
                    .ok_or("Retimer source frame has no unique author binding")?;
                let (_, property) = effect
                    .properties
                    .property_by_address(&address)
                    .ok_or("Retimer source frame has no author property")?;
                let value = OpenFxParameterValue::Double(value);
                if property.is_enabled() && property.is_animated() {
                    let grid = mondrian_core::TimeScale::new(rate.num, rate.den)
                        .map_err(|e| e.to_string())?;
                    Ok(OpenFxParameterBinding::curve(value, property.clone(), grid))
                } else {
                    Ok(OpenFxParameterBinding::constant(value))
                }
            }
            _ => Err("Retimer requires a declared host time-mapping mode".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::openfx_host::{OpenFxParameterDescription, OpenFxParameterQueryMode};
    use mondrian_core::automation::{InterpolationType, Keyframe, PropertyMutation};
    use mondrian_core::{SampleAspectRatio, TimelineTimeRange, WorkingColorSpace};
    use mondrian_effects::{
        EffectFrameContext, EffectGraphNodeKind, LutPreparationCache, PreparedEffectProgram,
    };

    fn description() -> OpenFxFilterDescription {
        OpenFxFilterDescription {
            backend: crate::openfx_host::OpenFxRenderBackend::Cpu,
            frame_order: crate::openfx_host::OpenFxFrameOrder::Independent,
            instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
            buttons: Vec::new(),
            group_layout: Vec::new(),
            clips: crate::openfx_host::openfx_description_clips_fixture(),
            identifier: "test.host.retimer.author".into(),
            label: "Retimer".into(),
            parameters: vec![OpenFxParameterDescription {
                name: SOURCE_TIME.into(),
                label: "Foreign source label".into(),
                hint: String::new(),
                default_value: OpenFxParameterValue::Double(99.0),
                choices: Vec::new(),
                preferred_interpolation: mondrian_core::automation::ParameterInterpolation::Linear,
                double_type: Some(OpenFxDoubleType::Plain),
                spatial_defaults: None,
                show_time_marker: false,
                string_mode: None,
                parametric_channel_labels: Vec::new(),
                parametric_background: false,
                numeric_channels: Vec::new(),
                can_animate: false,
                secret: false,
                persistent: true,
                enabled: true,
            }],
        }
    }
    fn fixture() -> (mondrian_effects::EffectNode, EffectFrameContext) {
        let description = description();
        let plugin = OpenFxPluginDescriptor {
            identifier: description.identifier.clone(),
            api_version: 1,
            version_major: 1,
            version_minor: 0,
        };
        let inspection = OpenFxBinaryInspection::metadata_fixture(
            std::env::temp_dir().join("must-not-load-retimer.ofx"),
            "d".repeat(64),
            vec![plugin.clone()],
        );
        let kind = effect_type_for_plugin(&inspection, &plugin, OpenFxContext::Retimer).unwrap();
        let definition = build_definition_in_context(
            &std::env::temp_dir().join("must-not-start-retimer"),
            &inspection,
            &plugin,
            description,
            &kind,
            OpenFxContext::Retimer,
        )
        .unwrap();
        register_effect_definition(definition).unwrap();
        let effect = mondrian_effects::instantiate_effect_node(kind).unwrap();
        let rate = Rational::new(30000, 1001);
        let geometry =
            mondrian_effects::EffectProjectGeometry::new(3, 2, SampleAspectRatio::SQUARE).unwrap();
        let frames = TimelineTimeRange::new(
            TimelineTime::new(-1001, 30000).unwrap(),
            TimelineTime::new(1001, 100).unwrap(),
        )
        .unwrap();
        (
            effect,
            EffectFrameContext::new(rate, geometry, frames).unwrap(),
        )
    }
    fn binding(
        effect: &mondrian_effects::EffectNode,
        frame: EffectFrameContext,
        time: TimelineTime,
    ) -> OpenFxParameterBinding {
        let graph = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
            std::slice::from_ref(effect),
            &[],
            &[],
            &[],
            WorkingColorSpace::LinearRec709,
            frame,
            &LutPreparationCache::uncached(),
        )
        .unwrap()
        .evaluate(time)
        .unwrap();
        let params = graph
            .graph()
            .nodes
            .iter()
            .find_map(|node| match &node.kind {
                EffectGraphNodeKind::UnaryEffect {
                    op: mondrian_effects::EffectRenderOp::Custom { params, .. },
                    ..
                }
                | EffectGraphNodeKind::DomainEffect {
                    op: mondrian_effects::EffectRenderOp::Custom { params, .. },
                    ..
                } => Some(params.clone()),
                _ => None,
            })
            .unwrap();
        let values: OpenFxGraphParameters = serde_json::from_value(params).unwrap();
        values.values[SOURCE_TIME].clone()
    }
    #[test]
    fn mandatory_time_is_host_authored_and_bad_schemas_refuse() {
        let mut properties = PropertyBag::default();
        Controls::define(&description(), &mut properties).unwrap();
        let ids: std::collections::BTreeSet<_> =
            properties.iter().map(|(_, p)| p.descriptor.parameter_id().as_str()).collect();
        assert_eq!(ids, std::collections::BTreeSet::from([MODE_ID, FRAME_ID]));
        for value in [None, Some(OpenFxParameterValue::Double2([0.0; 2]))] {
            let mut description = description();
            if let Some(value) = value {
                description.parameters[0].default_value = value;
            } else {
                description.parameters.clear();
            }
            assert!(Controls::define(&description, &mut PropertyBag::default()).is_err());
        }
        let mut description = description();
        description.parameters.push(description.parameters[0].clone());
        assert!(Controls::define(&description, &mut PropertyBag::default()).is_err());
    }
    #[test]
    fn identity_explicit_zero_and_core_curve_survive_author_roundtrip() {
        let (mut effect, frame) = fixture();
        let t = TimelineTime::new(1001, 60000).unwrap();
        assert!(matches!(
            binding(&effect, frame, t).query_mode,
            OpenFxParameterQueryMode::IdentityTime {}
        ));
        let mode = ParameterId::new(MODE_ID).unwrap();
        let source = ParameterId::new(FRAME_ID).unwrap();
        effect
            .set_static_value_by_parameter(&mode, PropertyValue::Enum("custom".into()))
            .unwrap();
        effect
            .set_static_value_by_parameter(&source, PropertyValue::Double(0.0))
            .unwrap();
        assert_eq!(
            binding(&effect, frame, t),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Double(0.0))
        );
        for (time, value) in [
            (TimelineTime::ZERO, 2.0),
            (TimelineTime::new(4004, 30000).unwrap(), 10.0),
        ] {
            effect
                .properties
                .apply_mutation(PropertyMutation::SetKeyframe {
                    path: FRAME_ID.into(),
                    keyframe: Keyframe::from_preset(
                        time,
                        PropertyValue::Double(value),
                        InterpolationType::Linear,
                    ),
                })
                .unwrap();
        }
        let before = serde_json::to_value(&effect).unwrap();
        let restored: mondrian_effects::EffectNode =
            serde_json::from_value(before.clone()).unwrap();
        let actual = binding(&restored, frame, t);
        let OpenFxParameterQueryMode::Curve { property, time_scale } = actual.query_mode else {
            panic!("original Core curve")
        };
        let query = mondrian_core::PreparedPropertyQuery::prepare(&property, time_scale).unwrap();
        assert_eq!(
            query.evaluate(mondrian_core::AutomationQueryTime::new(0.5).unwrap()).unwrap(),
            PropertyValue::Double(3.0)
        );
        assert_eq!(query.key_times(), [0.0, 4.0]);
        assert_eq!(serde_json::to_value(&restored).unwrap(), before);
        effect
            .set_static_value_by_parameter(&mode, PropertyValue::Enum("identity".into()))
            .unwrap();
        assert!(matches!(
            binding(&effect, frame, t).query_mode,
            OpenFxParameterQueryMode::IdentityTime {}
        ));
        assert!(matches!(
            binding(&restored, frame, t).query_mode,
            OpenFxParameterQueryMode::Curve { .. }
        ));
    }
}
