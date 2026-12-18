//! Host-only progress and original endpoint ranges for the Transition adapter.
use super::*;

pub(super) fn validate_description(
    description: &OpenFxFilterDescription,
) -> Result<(), OpenFxEffectRegistrationError> {
    if description.frame_order == OpenFxFrameOrder::Required {
        return Err(OpenFxEffectRegistrationError::Schema(
            "ordered OpenFX Transition requires a continuity owner for its endpoint range".into(),
        ));
    }
    let mut progress = description
        .parameters
        .iter()
        .filter(|parameter| parameter.name == crate::openfx_host::OPENFX_TRANSITION_PROGRESS);
    if progress
        .next()
        .is_none_or(|parameter| !matches!(parameter.default_value, OpenFxParameterValue::Double(_)))
        || progress.next().is_some()
    {
        return Err(OpenFxEffectRegistrationError::Schema(
            "Transition requires exactly one scalar host progress parameter".into(),
        ));
    }
    Ok(())
}

pub(super) fn parameters(
    author: &mondrian_core::timeline_data::FlatVideoTransitionDefinitionSnapshot,
    context: mondrian_effects::EffectTransitionEvalContext,
    bound: &[BoundParameter],
) -> Result<serde_json::Value, String> {
    let frame = context.effect.frame_context.ok_or("Transition has no original Sequence grid")?;
    let (first, last) = frame.available_frames().map_err(|error| error.to_string())?;
    let input_frames = context.input_ranges.map(|range| {
        mondrian_effects::EffectFrameContext::new(
            frame.frame_rate(),
            frame.project_geometry(),
            range,
        )
        .and_then(mondrian_effects::EffectFrameContext::available_frames)
        .map_err(|error| error.to_string())
    });
    let [from, to] = input_frames;
    let lowered = super::parameters::lower(
        bound,
        &author.properties,
        context.effect.time,
        frame,
        std::convert::identity,
    )?;
    let progress = context.progress.normalized_f64().ok_or("invalid exact Transition progress")?;
    let mut values = lowered.values;
    values.insert(
        crate::openfx_host::OPENFX_TRANSITION_PROGRESS.into(),
        OpenFxParameterBinding::transition_progress(
            frame.frame_coordinate(context.effect.time),
            frame.frame_coordinate(context.progress.duration),
            progress,
        ),
    );
    serde_json::to_value(OpenFxGraphParameters {
        author_frame_rate: frame.frame_rate(),
        author_time: Some(context.effect.time),
        timing: OpenFxRenderTiming {
            frame: frame.frame_coordinate(context.effect.time),
            frame_rate: frame.frame_rate().to_f64(),
            first_frame: first as f64,
            last_frame: last as f64,
        },
        values,
        binary_parameters: lowered.binary,
        input_ranges: Some(
            crate::openfx_host::OpenFxTransitionInputRanges::from_frame_ranges([from?, to?])
                .into_ranges(),
        ),
    })
    .map_err(|error| error.to_string())
}
