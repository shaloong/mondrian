use mondrian_core::automation::{ParameterEnumDomain, ParameterValueWrite};
use mondrian_core::{EffectId, PropertyValue};
use mondrian_editor_state::Action;
use mondrian_effects::{EffectProcessorChoiceOption, EffectProcessorParameterPresentation};
use serde::{Deserialize, Serialize};

use super::panels::InspectorEffectPropertyModel;
use super::resource_dialog::InspectorPropertyTarget;
use crate::app::ui_actions::APP_SHELL_NAMESPACE;

const SELECT_INSTANCE_CHOICE: &str = "select_inspector_instance_choice";

/// An Inspector menu intent. Only the current presented menu can authorize
/// a key selected from a native menu, even when a click was queued earlier.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InstanceChoiceSelection {
    pub(super) target: InspectorPropertyTarget,
    key: String,
    from_instance: bool,
}

impl InstanceChoiceSelection {
    pub(super) fn action(
        target: InspectorPropertyTarget,
        key: &str,
        from_instance: bool,
    ) -> Action {
        let payload = Self { target, key: key.to_owned(), from_instance };
        Action::Custom {
            namespace: APP_SHELL_NAMESPACE.to_owned(),
            name: SELECT_INSTANCE_CHOICE.to_owned(),
            payload: serde_json::to_value(payload).expect("serializable Inspector choice"),
        }
    }

    pub(super) fn decode(action: &Action) -> Option<serde_json::Result<Self>> {
        let Action::Custom { namespace, name, payload } = action else {
            return None;
        };
        (namespace == APP_SHELL_NAMESPACE && name == SELECT_INSTANCE_CHOICE)
            .then(|| Self::deserialize(payload))
    }

    pub(super) fn resolve(
        self,
        property: &InspectorEffectPropertyModel,
        current_rows: &[EffectProcessorParameterPresentation],
    ) -> Option<Action> {
        let InspectorPropertyTarget::Effect { effect_id, .. } = &self.target else {
            return None;
        };
        if property.schema.enum_domain == ParameterEnumDomain::Declared {
            return None;
        }
        let admitted = match presented_options(current_rows, *effect_id, property) {
            Some(options) => options.iter().any(|option| option.key == self.key),
            None => {
                !self.from_instance
                    && property.schema.enum_options.iter().any(|option| option.key == self.key)
            }
        };
        admitted.then(|| {
            self.target.write_action(|parameter| ParameterValueWrite::Value {
                parameter,
                value: PropertyValue::Enum(self.key),
            })
        })
    }
}

pub(super) fn presented_options<'a>(
    rows: &'a [EffectProcessorParameterPresentation],
    effect_id: EffectId,
    property: &InspectorEffectPropertyModel,
) -> Option<&'a [EffectProcessorChoiceOption]> {
    let declared = &property.schema.enum_options;
    let row = presented_parameter(rows, effect_id, &property.path)?;
    (!row.options.is_empty()
        && (property.schema.enum_domain != ParameterEnumDomain::Declared
            || (row.options.len() == declared.len()
                && row
                    .options
                    .iter()
                    .all(|option| declared.iter().any(|known| known.key == option.key)))))
    .then_some(row.options.as_ref())
}

pub(super) fn presented_parameter<'a>(
    rows: &'a [EffectProcessorParameterPresentation],
    effect_id: EffectId,
    path: &str,
) -> Option<&'a EffectProcessorParameterPresentation> {
    if rows.is_empty() {
        return None;
    }
    let prefix = mondrian_core::effect_data::namespaced_effect_path(effect_id, "");
    let local_path = path.strip_prefix(&prefix)?;
    rows.iter().find(|row| {
        row.parameter_path()
            .is_some_and(|path| path.strip_prefix("effect.").unwrap_or(path) == local_path)
    })
}

pub(super) fn presented_enabled(
    rows: &[EffectProcessorParameterPresentation],
    effect_id: EffectId,
    path: &str,
    initially_disabled: bool,
) -> bool {
    presented_parameter(rows, effect_id, path)
        .and_then(|row| row.enabled)
        .unwrap_or(!initially_disabled)
}

pub(super) fn presented_transition_parameter_enabled(
    rows: &[EffectProcessorParameterPresentation],
    path: &str,
    initially_disabled: bool,
) -> bool {
    rows.iter()
        .find(|row| row.parameter_path() == Some(path))
        .and_then(|row| row.enabled)
        .unwrap_or(!initially_disabled)
}
