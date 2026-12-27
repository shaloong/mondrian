//! Shared lowering of original author PropertyBag values and curves.
use super::*;

pub(super) struct LoweredParameters {
    pub(super) values: BTreeMap<String, OpenFxParameterBinding>,
    pub(super) binary: BTreeMap<String, ParameterId>,
}

pub(super) fn lower<E>(
    parameters: &[BoundParameter],
    properties: &PropertyBag,
    time: mondrian_core::TimelineTime,
    frame_context: mondrian_effects::EffectFrameContext,
    invalid: impl Fn(String) -> E,
) -> Result<LoweredParameters, E> {
    let mut values = BTreeMap::new();
    let mut binary = BTreeMap::new();
    for parameter in parameters.iter() {
        // The native instance resolves hidden spatial defaults once.
        if parameter.native_project_default {
            continue;
        }

        if matches!(parameter.default_value, OpenFxParameterValue::Bytes(_)) {
            if let Some(id) = &parameter.parameter_id {
                binary.insert(parameter.name.clone(), id.clone());
            }
            continue;
        }

        let value = match &parameter.parameter_id {
            Some(parameter_id) => {
                match properties
                    .unique_address_for_parameter_id(parameter_id)
                    .and_then(|address| properties.property_by_address(&address))
                    .map(|(_, property)| property.evaluate(time))
                {
                    Some(PropertyValue::Double(value)) if value.is_finite() => {
                        OpenFxParameterValue::Double(value)
                    }
                    Some(PropertyValue::DoubleVec2(value))
                        if value.iter().all(|value| value.is_finite()) =>
                    {
                        OpenFxParameterValue::Double2(value)
                    }
                    Some(PropertyValue::DoubleVec3(value))
                        if value.iter().all(|value| value.is_finite()) =>
                    {
                        OpenFxParameterValue::Double3(value)
                    }
                    Some(PropertyValue::DoubleRgb(value))
                        if value.iter().all(|value| value.is_finite()) =>
                    {
                        OpenFxParameterValue::Rgb(value)
                    }
                    Some(PropertyValue::DoubleColor(value))
                        if value.iter().all(|value| value.is_finite()) =>
                    {
                        OpenFxParameterValue::Rgba(value)
                    }
                    Some(PropertyValue::IntVec2(value)) => OpenFxParameterValue::Integer2(value),
                    Some(PropertyValue::IntVec3(value)) => OpenFxParameterValue::Integer3(value),
                    Some(PropertyValue::ParametricCurves(curves))
                        if matches!(
                            parameter.default_value,
                            OpenFxParameterValue::ParametricCurves(_)
                        ) =>
                    {
                        OpenFxParameterValue::ParametricCurves(curves)
                    }
                    Some(PropertyValue::Enum(key))
                        if matches!(parameter.default_value, OpenFxParameterValue::Choice(_)) =>
                    {
                        OpenFxParameterValue::Choice(key.parse::<i32>().map_err(|_| {
                            invalid(format!(
                                "parameter `{}` has invalid Choice key",
                                parameter.name
                            ))
                        })?)
                    }
                    Some(PropertyValue::Enum(key))
                        if matches!(
                            parameter.default_value,
                            OpenFxParameterValue::StrChoice(_)
                        ) =>
                    {
                        OpenFxParameterValue::StrChoice(key)
                    }
                    Some(PropertyValue::Text(text))
                        if matches!(parameter.default_value, OpenFxParameterValue::String(_)) =>
                    {
                        OpenFxParameterValue::String(text)
                    }
                    Some(PropertyValue::Text(text))
                        if matches!(parameter.default_value, OpenFxParameterValue::Custom(_)) =>
                    {
                        OpenFxParameterValue::Custom(text)
                    }
                    Some(PropertyValue::Resource(reference))
                        if matches!(parameter.default_value, OpenFxParameterValue::String(_)) =>
                    {
                        let text = match reference {
                            ParameterResourceReference::Unbound => String::new(),
                            ParameterResourceReference::ExternalFile { path }
                                if path.is_absolute() =>
                            {
                                path.into_native_path()
                                    .map_err(|error| invalid(error.to_string()))?
                                    .to_str()
                                    .ok_or_else(|| {
                                        invalid(format!(
                                            "parameter `{}` requires a UTF-8 path",
                                            parameter.name
                                        ))
                                    })?
                                    .to_owned()
                            }
                            _ => {
                                return Err(invalid(format!(
                                    "parameter `{}` requires an external path",
                                    parameter.name
                                )))
                            }
                        };
                        OpenFxParameterValue::String(text)
                    }
                    Some(PropertyValue::Bool(value)) => OpenFxParameterValue::Boolean(value),
                    Some(PropertyValue::Int(value)) => {
                        OpenFxParameterValue::Integer(i32::try_from(value).map_err(|_| {
                            invalid(format!(
                                "parameter `{}` exceeds the OFX Integer range",
                                parameter.name
                            ))
                        })?)
                    }
                    _ => {
                        return Err(invalid(format!(
                            "parameter `{}` has no valid value",
                            parameter.name
                        )))
                    }
                }
            }
            None => parameter.default_value.clone(),
        };
        let curve = match &parameter.parameter_id {
            Some(id) => {
                let address = properties.unique_address_for_parameter_id(id).ok_or_else(|| {
                    invalid(format!(
                        "parameter `{}` has no unique author binding",
                        parameter.name
                    ))
                })?;
                let (_, property) = properties.property_by_address(&address).ok_or_else(|| {
                    invalid(format!(
                        "parameter `{}` has no author property",
                        parameter.name
                    ))
                })?;
                (property.is_enabled() && property.is_animated()).then(|| property.clone())
            }
            None => None,
        };
        let binding = if let Some(property) = curve {
            let rate = frame_context.frame_rate();
            let grid = mondrian_core::TimeScale::new(rate.num, rate.den)
                .map_err(|error| invalid(error.to_string()))?;
            OpenFxParameterBinding::curve(value, property, grid)
        } else {
            OpenFxParameterBinding::constant(value)
        };
        values.insert(parameter.name.clone(), binding);
    }
    Ok(LoweredParameters { values, binary })
}
