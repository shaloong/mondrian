//! Declaration-selected General factories; source recipes remain Renderer-owned.
use super::*;
use mondrian_effects::{
    EffectEvalContext, EffectFrameContext, EffectImageInputDeclaration,
    EffectImageInputNominalRange, EffectNode, EffectProcessorInputClock, PreparedEffectImageInputs,
};

/// Validate the declaration without inferring any optional connection intent.
/// The minimum required layout proves that every required input can be connected.
pub(super) fn requires_input_selection(
    description: &OpenFxFilterDescription,
) -> Result<bool, OpenFxEffectRegistrationError> {
    let required = description
        .clips
        .iter()
        .filter(|clip| clip.name != "Output" && !clip.optional)
        .map(|clip| clip.name.clone())
        .collect();
    crate::openfx_host::OpenFxInputLayout::named(description, required)?;
    Ok(description
        .clips
        .iter()
        .any(crate::openfx_host::OpenFxInputLayout::supports_general_input))
}

pub(super) fn serialize_parameters(
    effect: &EffectNode,
    parameters: OpenFxGraphParameters,
) -> Result<Option<serde_json::Value>, EffectGraphBuildError> {
    serde_json::to_value(parameters)
        .map(Some)
        .map_err(|error| invalid(effect, error))
}

fn invalid(effect: &EffectNode, reason: impl std::fmt::Display) -> EffectGraphBuildError {
    EffectGraphBuildError::InvalidAuthorState {
        effect_key: effect.effect_type.key(),
        effect_id: effect.id,
        reason: reason.to_string(),
    }
}

fn input_ranges(
    effect: &EffectNode,
    inputs: &PreparedEffectImageInputs,
    frame: EffectFrameContext,
) -> Result<Box<[crate::openfx_host::OpenFxInputRange]>, EffectGraphBuildError> {
    if inputs.clock() != EffectProcessorInputClock::Clip {
        return Err(invalid(
            effect,
            "General Clip inputs require the owning Clip author clock",
        ));
    }
    inputs
        .ports()
        .iter()
        .map(|port| {
            let range = match port.nominal_range {
                EffectImageInputNominalRange::Finite(range) => range,
                EffectImageInputNominalRange::Unbounded => {
                    return Ok(crate::openfx_host::OpenFxInputRange::UNBOUNDED);
                }
            };
            let interval =
                EffectFrameContext::new(frame.frame_rate(), frame.project_geometry(), range)
                    .map_err(|error| invalid(effect, error))?;
            let (first, last) =
                interval.available_frames().map_err(|error| invalid(effect, error))?;
            Ok(crate::openfx_host::OpenFxInputRange { first: first as f64, last: last as f64 })
        })
        .collect()
}

/// Keep the existing parameter compiler and exact machine-local native selection.
/// Preparation freezes names only; no native instance or Timeline state is owned here.
pub(super) fn with_input_selection(
    definition: EffectDefinition,
    helper: &Path,
    inspection: &OpenFxBinaryInspection,
    plugin: &OpenFxPluginDescriptor,
    description: OpenFxFilterDescription,
    parameters: Arc<Vec<BoundParameter>>,
    lower: impl Fn(&EffectNode, EffectEvalContext) -> Result<OpenFxGraphParameters, EffectGraphBuildError>
        + Send
        + Sync
        + 'static,
) -> EffectDefinition {
    let retained_bytes = serde_json::to_vec(&(
        helper,
        &inspection.binary_path,
        inspection.binary_sha256(),
        &inspection.plugins,
        plugin,
        &description,
        parameters.as_ref(),
    ))
    .map_or(usize::MAX, |bytes| bytes.len().saturating_mul(4))
    .saturating_add(std::mem::size_of::<OpenFxProcessorFactory>())
    .saturating_add(std::mem::size_of::<OpenFxFilterDescription>())
    .saturating_add(parameters.capacity().saturating_mul(std::mem::size_of::<BoundParameter>()));
    let helper = helper.to_owned();
    let inspection = inspection.clone();
    let plugin = plugin.clone();
    let declaration = description
        .clips
        .iter()
        .filter(|clip| crate::openfx_host::OpenFxInputLayout::supports_general_input(clip))
        .map(|clip| EffectImageInputDeclaration {
            name: clip.name.clone(),
            optional: clip.optional,
        })
        .collect();
    definition.with_image_input_processor_factory(
        declaration,
        Arc::new(move |effect, evaluation, inputs| {
            let mut parameters = lower(effect, evaluation)?;
            let frame = evaluation
                .frame_context
                .ok_or_else(|| invalid(effect, "General requires its original frame context"))?;
            parameters.input_ranges = Some(input_ranges(effect, inputs, frame)?);
            serialize_parameters(effect, parameters)
        }),
        Arc::new(move |names| {
            general_processor_factory(&helper, &inspection, &plugin, &description, names.to_vec())
                .map_err(|error| EffectGraphBuildError::InvalidExecutionContract {
                    reason: error.to_string(),
                })
        }),
        retained_bytes,
    )
}
