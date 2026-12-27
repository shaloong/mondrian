//! Controller-thread census for VST3 units, program lists and event-bus channels.
use super::*;
use crate::plugin::{ProgramChangeRoutes, ProgramChangeTarget};

const MAX_DIRECTORY: usize = crate::initial_parameter_input::MAX_INITIAL_PARAMETERS;

#[derive(Clone, Copy)]
pub(super) struct ProgramChangeMapping {
    pub(super) unit_id: i32,
    pub(super) param_id: u32,
    pub(super) program_count: i32,
}

pub(super) fn observe(
    controller: Option<&ComPtr<IEditController>>,
    event_inputs: &[EventBusActivation],
) -> Result<(Vec<ProgramChangeMapping>, ProgramChangeRoutes)> {
    let mut mappings = Vec::new();
    let mut routes = ProgramChangeRoutes::empty();
    let Some(controller) = controller else {
        return Ok((mappings, routes));
    };
    let Some(info) = controller.cast::<IUnitInfo>() else {
        return Ok((mappings, routes));
    };
    // SAFETY: the caller owns this connected controller on its control
    // thread and supplies a valid output slot for each bounded query.
    unsafe {
        let lists = bounded_count(info.getProgramListCount())?;
        if lists == 0 {
            return Ok((mappings, routes));
        }
        let mut list_counts = reserved(lists)?;
        for index in 0..lists {
            let mut list: ProgramListInfo = std::mem::zeroed();
            if info.getProgramListInfo(index as i32, &mut list) != kResultOk
                || list.programCount < 0
            {
                return Err(invalid_directory());
            }
            list_counts.push((list.id, list.programCount));
        }
        list_counts.sort_unstable_by_key(|&(id, _)| id);
        if list_counts.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(invalid_directory());
        }

        let units = bounded_count(info.getUnitCount())?;
        let mut unit_lists = reserved(units)?;
        for index in 0..units {
            let mut unit: UnitInfo = std::mem::zeroed();
            if info.getUnitInfo(index as i32, &mut unit) != kResultOk {
                return Err(invalid_directory());
            }
            unit_lists.push((unit.id, unit.programListId));
        }
        unit_lists.sort_unstable_by_key(|&(id, _)| id);
        if unit_lists.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(invalid_directory());
        }

        let parameters = bounded_count(controller.getParameterCount())?;
        mappings = reserved(parameters.min(units))?;
        for index in 0..parameters {
            let mut parameter: ParameterInfo = std::mem::zeroed();
            if controller.getParameterInfo(index as i32, &mut parameter) != kResultOk {
                return Err(invalid_directory());
            }
            if parameter.flags & ParameterInfo_::ParameterFlags_::kIsProgramChange == 0 {
                continue;
            }
            let unit = unit_lists
                .binary_search_by_key(&parameter.unitId, |&(unit, _)| unit)
                .map_err(|_| invalid_directory())?;
            let list_id = unit_lists[unit].1;
            let list = list_counts
                .binary_search_by_key(&list_id, |&(id, _)| id)
                .map_err(|_| invalid_directory())?;
            let program_count = list_counts[list].1;
            if program_count == 0 {
                continue;
            }
            if parameter.stepCount != program_count - 1
                || parameter.flags & ParameterInfo_::ParameterFlags_::kIsReadOnly != 0
                || mappings.len() == units
            {
                return Err(invalid_directory());
            }
            mappings.push(ProgramChangeMapping {
                unit_id: parameter.unitId,
                param_id: parameter.id,
                program_count,
            });
        }
        mappings.sort_unstable_by_key(|mapping| mapping.unit_id);
        if mappings
            .windows(2)
            .any(|pair| pair[0].unit_id == pair[1].unit_id)
        {
            return Err(invalid_directory());
        }
        if mappings.is_empty() {
            return Ok((mappings, routes));
        }
        let bus_count = event_inputs.len().min(crate::audio::MAX_NATIVE_EVENT_BUSES);
        let mut unimplemented = true;
        for (bus, input) in event_inputs.iter().take(bus_count).enumerate() {
            if !input.active {
                continue;
            }
            for channel in 0..input.channel_count.min(MIDI_CHANNEL_COUNT) {
                let mut unit = 0;
                let result = info.getUnitByBus(
                    sdk_enum_i32(kEvent),
                    sdk_enum_i32(kInput),
                    bus as i32,
                    channel as i32,
                    &mut unit,
                );
                unimplemented &= result == kNotImplemented;
                if result == kResultOk {
                    if let Ok(index) = mappings.binary_search_by_key(&unit, |entry| entry.unit_id) {
                        routes.set(bus, channel, mappings[index].target());
                    }
                }
            }
        }
        // A single root program list belongs to the whole component.
        // If no narrower assignment was reported, one event bus makes
        // its global program selector unambiguous.
        if unimplemented
            && event_inputs.len() == 1
            && event_inputs[0].active
            && unit_lists.len() == 1
            && mappings.len() == 1
            && mappings[0].unit_id == 0
        {
            for channel in 0..event_inputs[0].channel_count.min(MIDI_CHANNEL_COUNT) {
                routes.set(0, channel, mappings[0].target());
            }
        }
    }
    Ok((mappings, routes))
}

impl ProgramChangeMapping {
    pub(super) fn target(self) -> ProgramChangeTarget {
        ProgramChangeTarget {
            param_id: self.param_id,
            program_count: self.program_count as u32,
        }
    }
}

fn invalid_directory() -> Error {
    Error::InvalidParameter("invalid or ambiguous VST3 program directory".into())
}
fn bounded_count(count: i32) -> Result<usize> {
    usize::try_from(count)
        .ok()
        .filter(|&count| count <= MAX_DIRECTORY)
        .ok_or_else(invalid_directory)
}
fn reserved<T>(count: usize) -> Result<Vec<T>> {
    let mut result = Vec::new();
    result
        .try_reserve_exact(count)
        .map_err(|_| invalid_directory())?;
    Ok(result)
}

pub(super) fn refresh(
    handler: &ComponentHandler,
    controller: Option<&ComPtr<IEditController>>,
    event_inputs: &[EventBusActivation],
) -> Result<Vec<ProgramChangeMapping>> {
    let revision = handler.program_route_revision();
    match observe(controller, event_inputs) {
        Ok((mappings, routes)) => {
            if handler.publish_program_routes(revision, Some(routes)) {
                Ok(mappings)
            } else {
                Err(Error::Other(
                    "VST3 program routing changed during observation".into(),
                ))
            }
        }
        Err(error) => {
            handler.publish_program_routes(revision, None);
            Err(error)
        }
    }
}
