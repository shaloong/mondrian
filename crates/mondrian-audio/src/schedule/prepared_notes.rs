//! Immutable score-grid lowering and cached factory-port binding.
//!
//! Projection consumes exact author endpoints once. Later phases contain only
//! integer samples and cannot quantize again. This is metadata, not permission
//! to process notes, assign native IDs, enter state or create a Session ledger.

use super::{AudioResourceFootprintError, PreparedProcessor};
use crate::plan::{CompiledAudioProgram, CompiledNoteLane};
use crate::{
    AudioCompileError, AudioNoteExecutionLimits, AudioProcessorFactoryStorageBorrow,
    AudioProcessorFactoryStorageError, AudioProcessorInsertionPoint, AudioProcessorOccurrence,
    AudioProcessorOccurrenceOwner,
};
use mondrian_core::{
    AudioNoteId, AudioNoteLaneId, AudioSampleLoop, AudioSamplePosition, AudioSampleRate,
    AudioSampleRounding,
};
use mondrian_timeline::audio::{
    AudioNoteExpressionKind, AudioNoteTarget, AudioProcessorDefinitionRef,
};
use std::mem::size_of;

/// Pure format admission on the actual selected target, before resolver IO.
/// A VST Note always needs an authored musical reference; CLAP keeps None.
pub(super) fn admits_note_format(
    definition: &AudioProcessorDefinitionRef,
    has_music: bool,
) -> bool {
    matches!(definition, AudioProcessorDefinitionRef::Clap { .. })
        || has_music && matches!(definition, AudioProcessorDefinitionRef::Vst3 { .. })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum PreparedNotePhase {
    Off,
    On,
    Expression(AudioNoteExpressionKind),
    ParameterModulation(u16),
}

/// Complete author identity plus once-projected absolute Sequence sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PreparedNoteEvent {
    pub(crate) sample: i64,
    pub(crate) phase: PreparedNotePhase,
    pub(crate) lane_id: AudioNoteLaneId,
    pub(crate) note_id: AudioNoteId,
    /// Stable lane-ID rank into this score's target array, never a native ID.
    pub(crate) target_slot: usize,
    pub(crate) channel: u8,
    pub(crate) key: u8,
    /// Velocity for edges, otherwise the expression value or modulation delta.
    pub(crate) velocity: f64,
    /// Initial per-kind values, also used by cold chase and loop reentry.
    pub(crate) initial_expressions: [Option<f64>; 2],
    /// The On endpoint's contiguous points for each kind in author order.
    pub(crate) expression_ranges: [[usize; 2]; 2],
    /// This On's parameter curves in the same expression schedule.
    pub(crate) modulation_curves: [usize; 2],
    /// Mutual edge index for On/Off. An expression refers to its original On.
    pub(crate) mate_event_index: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ExpressionPoint {
    sample: i64,
    phase: PreparedNotePhase,
    value: f64,
    on_index: usize,
}

/// One owner for expression data. The index provides chronological access while
/// each On's range supports a binary search when chasing that voice.
#[derive(Debug, Clone, Default, PartialEq)]
struct ExpressionSchedule {
    points: Vec<ExpressionPoint>,
    by_time: Vec<usize>,
    /// One nonempty range into points per projected note parameter curve.
    modulation_curves: Vec<[usize; 2]>,
}

impl ExpressionSchedule {
    fn storage_bytes(&self) -> Option<usize> {
        expression_storage_bytes(
            self.points.capacity(),
            self.by_time.capacity(),
            self.modulation_curves.capacity(),
        )
    }

    fn partition(&self, before: impl Fn(i64) -> bool) -> usize {
        self.by_time.partition_point(|&index| before(self.points[index].sample))
    }
}

fn expression_storage_bytes(points: usize, indices: usize, curves: usize) -> Option<usize> {
    let points = std::alloc::Layout::array::<ExpressionPoint>(points).ok()?.size();
    let indices = std::alloc::Layout::array::<usize>(indices).ok()?.size();
    points
        .checked_add(indices)?
        .checked_add(std::alloc::Layout::array::<[usize; 2]>(curves).ok()?.size())
}

#[derive(Clone, Copy)]
pub(crate) struct ScheduledNoteEvent {
    pub(crate) event: PreparedNoteEvent,
    pub(crate) iteration: u64,
    pub(crate) execution_sample: i64,
    pub(crate) on_execution_sample: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProjectedLane {
    lane_id: AudioNoteLaneId,
    target: AudioNoteTarget,
}

/// No factory query, native port or mutable execution state exists in this IR.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProjectedNoteScore {
    sample_rate: u32,
    lanes: Vec<ProjectedLane>,
    events: Vec<PreparedNoteEvent>,
    on_events_by_author: Vec<usize>,
    expressions: ExpressionSchedule,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RequestedTarget {
    lane_id: AudioNoteLaneId,
    occurrence: AudioProcessorOccurrence,
    input_port_key: String,
}

/// Purely resolved Track/rack requests; factory creation remains a separate step.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RequestedNoteScore {
    sample_rate: u32,
    targets: Vec<RequestedTarget>,
    events: Vec<PreparedNoteEvent>,
    on_events_by_author: Vec<usize>,
    expressions: ExpressionSchedule,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreparedNoteTarget {
    pub(crate) lane_id: AudioNoteLaneId,
    pub(crate) processor_slot: usize,
    pub(crate) occurrence: AudioProcessorOccurrence,
    pub(crate) input_port_key: String,
    /// Stable actual input-port ID supplied by the frozen factory contract.
    pub(crate) native_port_id: u32,
    /// Current restored input ABI index, not a UUID hash or author list position.
    pub(crate) native_port_index: u16,
    /// Position in the immutable admitted input list, used by processor block I/O.
    pub(crate) port_index: u16,
    pub(crate) channel_count: u8,
    pub(crate) requires_pressure: bool,
    pub(crate) requires_tuning_channels: u16,
    pub(crate) requires_parameter_modulation: bool,
    pub(crate) completion: crate::AudioNoteCompletionPolicy,
    pub(crate) limits: AudioNoteExecutionLimits,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PreparedNoteScore {
    sample_rate: u32,
    targets: Vec<PreparedNoteTarget>,
    events: Vec<PreparedNoteEvent>,
    on_events_by_author: Vec<usize>,
    expressions: ExpressionSchedule,
}

fn invalid(detail: &str) -> AudioCompileError {
    AudioCompileError::InvalidPreparedGraph(detail.to_owned())
}

// One accepted-capacity predicate for actual fresh arrays and cloned port keys.
// It is logical payload policy, not a grant or a physical allocation ceiling.
fn require_requested_capacity(actual: usize, requested: usize) -> Result<(), AudioCompileError> {
    if actual > requested {
        return Err(invalid("prepared Note storage capacity exceeds request"));
    }
    Ok(())
}

// The real consumers are ProjectedLane, PreparedNoteEvent, RequestedTarget and
// PreparedNoteTarget; all contain nonzero-sized identity/scalar fields.
fn reserve<T>(count: usize) -> Result<Vec<T>, AudioCompileError> {
    count
        .checked_mul(std::mem::size_of::<T>())
        .ok_or(AudioCompileError::NoteEventCountOverflow)?;
    let mut values = Vec::new();
    values
        .try_reserve_exact(count)
        .map_err(|_| invalid("prepared Note storage allocation refused"))?;
    require_requested_capacity(values.capacity(), count)?;
    Ok(values)
}

// One private lowering model, consumed by all four real IR phases. This counts
// logical requested payload, not a Root grant, retained compiled A or an OS peak.
// Consuming transitions include both row arrays while IntoIter owns its backing.
enum NotePhaseRows {
    Project { lanes: usize },
    Resolve { projected: usize, requested: usize },
    Bind { requested: usize, prepared: usize },
    Retained { prepared: usize },
}

fn note_phase_payload_bytes(
    rows: NotePhaseRows,
    events: usize,
    key_bytes: usize,
) -> Result<usize, AudioCompileError> {
    let project = matches!(&rows, NotePhaseRows::Project { .. });
    let index_entries = events
        .div_ceil(2)
        .checked_mul(if project { 3 } else { 1 })
        .ok_or(AudioCompileError::NoteEventCountOverflow)?;
    note_phase_payload_with_index(rows, events, key_bytes, index_entries)
}

fn note_phase_payload_with_index(
    rows: NotePhaseRows,
    events: usize,
    key_bytes: usize,
    index_entries: usize,
) -> Result<usize, AudioCompileError> {
    use std::alloc::Layout;

    let overflow = || AudioCompileError::NoteEventCountOverflow;
    let row_bytes = match rows {
        NotePhaseRows::Project { lanes } => {
            Layout::array::<ProjectedLane>(lanes).map_err(|_| overflow())?.size()
        }
        NotePhaseRows::Resolve { projected, requested } => {
            let source = Layout::array::<ProjectedLane>(projected).map_err(|_| overflow())?.size();
            let destination =
                Layout::array::<RequestedTarget>(requested).map_err(|_| overflow())?.size();
            source.checked_add(destination).ok_or_else(overflow)?
        }
        NotePhaseRows::Bind { requested, prepared } => {
            let source =
                Layout::array::<RequestedTarget>(requested).map_err(|_| overflow())?.size();
            let destination =
                Layout::array::<PreparedNoteTarget>(prepared).map_err(|_| overflow())?.size();
            source.checked_add(destination).ok_or_else(overflow)?
        }
        NotePhaseRows::Retained { prepared } => {
            Layout::array::<PreparedNoteTarget>(prepared).map_err(|_| overflow())?.size()
        }
    };
    let event_bytes = Layout::array::<PreparedNoteEvent>(events).map_err(|_| overflow())?.size();
    let index_bytes = Layout::array::<usize>(index_entries).map_err(|_| overflow())?.size();
    row_bytes
        .checked_add(event_bytes)
        .and_then(|bytes| bytes.checked_add(index_bytes))
        .and_then(|bytes| bytes.checked_add(key_bytes))
        .ok_or_else(overflow)
}

/// Reuse each real phase's accepted requested payload for pre-clone admission.
pub(crate) fn requested_note_lowering_peak_bytes(
    lanes: usize,
    events: usize,
    key_bytes: usize,
    expression_points: usize,
    modulation_curves: usize,
) -> Result<usize, AudioCompileError> {
    [
        NotePhaseRows::Project { lanes },
        NotePhaseRows::Resolve { projected: lanes, requested: lanes },
        NotePhaseRows::Bind { requested: lanes, prepared: lanes },
        NotePhaseRows::Retained { prepared: lanes },
    ]
    .into_iter()
    .try_fold(0_usize, |peak, rows| {
        note_phase_payload_bytes(rows, events, key_bytes).map(|bytes| peak.max(bytes))
    })?
    .checked_add(
        expression_storage_bytes(expression_points, expression_points, modulation_curves)
            .ok_or(AudioCompileError::NoteEventCountOverflow)?,
    )
    .ok_or(AudioCompileError::NoteEventCountOverflow)
}

fn require_phase_payload(actual: usize, requested: usize) -> Result<(), AudioCompileError> {
    if actual > requested {
        return Err(invalid("prepared Note phase payload exceeds request"));
    }
    Ok(())
}

impl ProjectedNoteScore {
    pub(crate) fn project_program(
        program: &crate::plan::CompiledAudioProgram,
        rate: AudioSampleRate,
    ) -> Result<Self, AudioCompileError> {
        let graph = program.graph();
        Self::project_with_parameter_lanes(&program.note_lanes, rate, |target, id| {
            let processor = graph.note_target_processor(target)?;
            let lane = processor.parameters.keys().position(|key| key == id)?;
            u16::try_from(lane).ok()
        })
    }

    #[cfg(test)]
    pub(crate) fn project(
        lanes: &[CompiledNoteLane],
        rate: AudioSampleRate,
    ) -> Result<Self, AudioCompileError> {
        Self::project_with_parameter_lanes(lanes, rate, |_, _| None)
    }

    fn project_with_parameter_lanes(
        lanes: &[CompiledNoteLane],
        rate: AudioSampleRate,
        parameter_lane: impl Fn(&AudioNoteTarget, &mondrian_core::ParameterId) -> Option<u16>,
    ) -> Result<Self, AudioCompileError> {
        let mut event_count = 0_usize;
        let mut expression_count = 0_usize;
        let mut modulation_count = 0_usize;
        let mut lane_count = 0_usize;
        for lane in lanes {
            let (points, curves, _) = crate::plan::note_expression_extent(&lane.notes)
                .ok_or(AudioCompileError::NoteEventCountOverflow)?;
            expression_count = expression_count
                .checked_add(points)
                .ok_or(AudioCompileError::NoteEventCountOverflow)?;
            modulation_count = modulation_count
                .checked_add(curves)
                .ok_or(AudioCompileError::NoteEventCountOverflow)?;
            event_count = event_count
                .checked_add(
                    lane.notes
                        .len()
                        .checked_mul(2)
                        .ok_or(AudioCompileError::NoteEventCountOverflow)?,
                )
                .ok_or(AudioCompileError::NoteEventCountOverflow)?;
            if !lane.notes.is_empty() {
                lane_count =
                    lane_count.checked_add(1).ok_or(AudioCompileError::NoteEventCountOverflow)?;
            }
        }
        // Compute the model before allocating. Defer a new model error until
        // the original projection/identity checks finish, preserving priority.
        let requested_payload = lanes
            .iter()
            .filter(|lane| !lane.notes.is_empty())
            .try_fold(0_usize, |bytes, lane| {
                bytes
                    .checked_add(lane.target.input_port_key.len())
                    .ok_or(AudioCompileError::NoteEventCountOverflow)
            })
            .and_then(|keys| {
                note_phase_payload_bytes(
                    NotePhaseRows::Project { lanes: lane_count },
                    event_count,
                    keys,
                )
            });
        let mut projected_lanes = reserve::<ProjectedLane>(lane_count)?;
        for lane in lanes.iter().filter(|lane| !lane.notes.is_empty()) {
            let target = lane.target.clone();
            require_requested_capacity(
                target.input_port_key.capacity(),
                lane.target.input_port_key.len(),
            )?;
            projected_lanes.push(ProjectedLane { lane_id: lane.id, target });
        }
        projected_lanes.sort_unstable_by_key(|lane| lane.lane_id);
        if projected_lanes.windows(2).any(|pair| pair[0].lane_id == pair[1].lane_id) {
            return Err(invalid("prepared Note lane identities are not unique"));
        }
        let mut events = reserve::<PreparedNoteEvent>(event_count)?;
        let mut points = reserve::<ExpressionPoint>(expression_count)?;
        let mut modulation_curves = reserve::<[usize; 2]>(modulation_count)?;
        // All selected endpoints finish (or report their exact error) before a
        // target-format decision or any caller can begin factory resolution.
        for lane in lanes {
            if lane.notes.is_empty() {
                continue;
            }
            let target_slot = projected_lanes
                .binary_search_by_key(&lane.id, |value| value.lane_id)
                .map_err(|_| invalid("prepared Note lane rank is absent"))?;
            for note in &lane.notes {
                let pair = events.len() / 2;
                let project = |time| {
                    AudioSamplePosition::from_timeline_time(time, rate, AudioSampleRounding::Ceil)
                        .map(|position| position.sample())
                        .map_err(|source| AudioCompileError::NoteSampleProjection {
                            lane_id: lane.id,
                            note_id: note.id,
                            source,
                        })
                };
                let start = project(note.start)?;
                let end = project(note.end)?;
                if end <= start {
                    return Err(AudioCompileError::CollapsedNoteDuration {
                        lane_id: lane.id,
                        note_id: note.id,
                        start_sample: start,
                        end_sample: end,
                    });
                }
                let mut initial_expressions = [None; 2];
                let mut expression_ranges = [[0; 2]; 2];
                for kind in AudioNoteExpressionKind::ALL {
                    let first_point = points.len();
                    let (mut initial, authored) = note.expression(kind);
                    for point in authored.into_iter().flat_map(|points| points.iter()) {
                        let time = note
                            .start
                            .checked_add(point.offset)
                            .map_err(|_| invalid("Note expression time overflowed"))?;
                        let sample = project(time)?;
                        // No control interval exists at the exclusive release
                        // sample. At any other shared sample the later point wins.
                        if sample >= end {
                            break;
                        }
                        if sample == start {
                            initial = Some(point.value);
                        } else if points.len() > first_point
                            && points.last().is_some_and(|last| last.sample == sample)
                        {
                            points.last_mut().expect("point in this note").value = point.value;
                        } else {
                            points.push(ExpressionPoint {
                                sample,
                                phase: PreparedNotePhase::Expression(kind),
                                value: point.value,
                                on_index: pair,
                            });
                        }
                    }
                    initial_expressions[kind as usize] = initial;
                    expression_ranges[kind as usize] = [first_point, points.len()];
                }
                let first_curve = modulation_curves.len();
                for curve in note.parameter_modulations.iter().flatten() {
                    let parameter =
                        parameter_lane(&lane.target, &curve.parameter).ok_or_else(|| {
                            invalid("Note modulation parameter is absent from its processor")
                        })?;
                    let phase = PreparedNotePhase::ParameterModulation(parameter);
                    let first = points.len();
                    for point in &curve.points {
                        let time = note
                            .start
                            .checked_add(point.offset)
                            .map_err(|_| invalid("Note modulation time overflowed"))?;
                        let sample = project(time)?;
                        if sample >= end {
                            break;
                        }
                        if points.len() > first
                            && points.last().is_some_and(|last| last.sample == sample)
                        {
                            points.last_mut().expect("point in this curve").value = point.value;
                        } else {
                            points.push(ExpressionPoint {
                                sample,
                                phase,
                                value: point.value,
                                on_index: pair,
                            });
                        }
                    }
                    if first < points.len() {
                        modulation_curves.push([first, points.len()]);
                    }
                }
                modulation_curves[first_curve..]
                    .sort_unstable_by_key(|&[first, _]| points[first].phase);
                events.push(PreparedNoteEvent {
                    sample: start,
                    phase: PreparedNotePhase::On,
                    lane_id: lane.id,
                    note_id: note.id,
                    target_slot,
                    channel: note.channel,
                    key: note.key,
                    velocity: note.on_velocity,
                    initial_expressions,
                    expression_ranges,
                    modulation_curves: [first_curve, modulation_curves.len()],
                    mate_event_index: pair,
                });
                events.push(PreparedNoteEvent {
                    sample: end,
                    phase: PreparedNotePhase::Off,
                    lane_id: lane.id,
                    note_id: note.id,
                    target_slot,
                    channel: note.channel,
                    key: note.key,
                    velocity: note.off_velocity,
                    initial_expressions: [None; 2],
                    expression_ranges: [[0; 2]; 2],
                    modulation_curves: [0; 2],
                    mate_event_index: pair,
                });
            }
        }
        events.sort_unstable_by_key(|event| {
            (event.sample, event.phase, event.lane_id, event.note_id)
        });
        let mut pairs = reserve::<[usize; 2]>(event_count / 2)?;
        pairs.resize(event_count / 2, [usize::MAX; 2]);
        let mut on_events_by_author = reserve::<usize>(event_count / 2)?;
        for (index, event) in events.iter().enumerate() {
            pairs[event.mate_event_index][usize::from(event.phase == PreparedNotePhase::Off)] =
                index;
            if event.phase == PreparedNotePhase::On {
                on_events_by_author.push(index);
            }
        }
        for event in &mut events {
            event.mate_event_index =
                pairs[event.mate_event_index][usize::from(event.phase == PreparedNotePhase::On)];
        }
        let mut by_time = reserve::<usize>(points.len())?;
        for (index, point) in points.iter_mut().enumerate() {
            point.on_index = pairs[point.on_index][0];
            by_time.push(index);
        }
        by_time.sort_unstable_by_key(|&index| {
            let point = points[index];
            let on = events[point.on_index];
            (point.sample, point.phase, on.lane_id, on.note_id)
        });
        require_requested_capacity(points.capacity(), expression_count)?;
        require_requested_capacity(by_time.capacity(), points.len())?;
        require_requested_capacity(modulation_curves.capacity(), modulation_count)?;
        on_events_by_author
            .sort_unstable_by_key(|&index| (events[index].lane_id, events[index].note_id));
        // These capacities overlap physically until pair projection finishes.
        require_requested_capacity(pairs.capacity(), event_count / 2)?;
        require_requested_capacity(on_events_by_author.capacity(), event_count / 2)?;
        #[cfg(test)]
        phase_envelope_tests::observe_pair_projection(&pairs, &on_events_by_author, &events);
        let project_index_entries = pairs
            .capacity()
            .checked_mul(2)
            .and_then(|count| count.checked_add(on_events_by_author.capacity()))
            .ok_or(AudioCompileError::NoteEventCountOverflow)?;
        drop(pairs);
        let requested_payload = requested_payload?;
        let key_capacity = projected_lanes.iter().try_fold(0_usize, |bytes, lane| {
            bytes
                .checked_add(lane.target.input_port_key.capacity())
                .ok_or(AudioCompileError::NoteEventCountOverflow)
        })?;
        let actual_payload = note_phase_payload_with_index(
            NotePhaseRows::Project { lanes: projected_lanes.capacity() },
            events.capacity(),
            key_capacity,
            project_index_entries,
        )?;
        require_phase_payload(actual_payload, requested_payload)?;
        #[cfg(test)]
        phase_envelope_tests::observe_project(&projected_lanes, &events, &on_events_by_author);
        Ok(Self {
            sample_rate: rate.hz(),
            lanes: projected_lanes,
            events,
            on_events_by_author,
            expressions: ExpressionSchedule { points, by_time, modulation_curves },
        })
    }

    /// Deliberate current runtime boundary. Removing this guard alone is not an
    /// execution grant: Root must first connect whole-root admission and ledger.
    pub(crate) fn require_runtime_support(&self) -> Result<(), AudioCompileError> {
        if let Some(lane) = self.lanes.first() {
            return Err(AudioCompileError::NoteExecutionNotSupported {
                lane_id: lane.lane_id,
                processor_id: lane.target.processor_id,
            });
        }
        Ok(())
    }

    /// Resolve every selected target's format/occurrence before factory IO. Bus,
    /// Output, Scope and nested IDs cannot substitute for the exact Track rack.
    pub(crate) fn resolve_targets(
        self,
        program: &CompiledAudioProgram,
    ) -> Result<RequestedNoteScore, AudioCompileError> {
        require_requested_capacity(self.on_events_by_author.capacity(), self.events.len() / 2)?;
        let source_capacity = self.lanes.capacity();
        let lane_count = self.lanes.len();
        let requested_payload = self
            .lanes
            .iter()
            .try_fold(0_usize, |bytes, lane| {
                bytes
                    .checked_add(lane.target.input_port_key.len())
                    .ok_or(AudioCompileError::NoteEventCountOverflow)
            })
            .and_then(|keys| {
                note_phase_payload_bytes(
                    NotePhaseRows::Resolve { projected: lane_count, requested: lane_count },
                    self.events.len(),
                    keys,
                )
            });
        let key_capacity = self.lanes.iter().try_fold(0_usize, |bytes, lane| {
            bytes
                .checked_add(lane.target.input_port_key.capacity())
                .ok_or(AudioCompileError::NoteEventCountOverflow)
        });
        let mut targets = reserve::<RequestedTarget>(self.lanes.len())?;
        let mut source_lanes = self.lanes.into_iter();
        #[cfg(test)]
        phase_envelope_tests::observe_resolve(
            &source_lanes,
            source_capacity,
            &targets,
            &self.events,
            &self.on_events_by_author,
        );
        for _ in 0..lane_count {
            let Some(lane) = source_lanes.next() else {
                break;
            };
            let channel = program
                .track_channels
                .get(&lane.target.track_id)
                .ok_or_else(|| invalid("prepared Note target Track is absent"))?;
            let mut matched = None;
            for (insertion, rack) in [
                (
                    AudioProcessorInsertionPoint::PreFader,
                    &channel.strip.pre_fader,
                ),
                (
                    AudioProcessorInsertionPoint::PostFader,
                    &channel.strip.post_fader,
                ),
            ] {
                for processor in &rack.processors {
                    if processor.instance_id != lane.target.processor_id {
                        continue;
                    }
                    if matched.is_some() {
                        return Err(invalid("prepared Note target occurrence is ambiguous"));
                    }
                    matched = Some((insertion, processor));
                }
            }
            let (insertion, processor) = matched.ok_or_else(|| {
                invalid("prepared Note target processor is absent from its Track rack")
            })?;
            if !admits_note_format(&processor.definition, program.musical_timeline.is_some()) {
                return Err(AudioCompileError::NoteExecutionNotSupported {
                    lane_id: lane.lane_id,
                    processor_id: lane.target.processor_id,
                });
            }
            targets.push(RequestedTarget {
                lane_id: lane.lane_id,
                occurrence: AudioProcessorOccurrence {
                    instance_id: processor.instance_id,
                    owner: AudioProcessorOccurrenceOwner::Track(lane.target.track_id),
                    insertion,
                },
                input_port_key: lane.target.input_port_key,
            });
            #[cfg(test)]
            phase_envelope_tests::observe_resolve(
                &source_lanes,
                source_capacity,
                &targets,
                &self.events,
                &self.on_events_by_author,
            );
        }
        // The emptied iterator still owns its original allocation. Count its
        // captured backing capacity, not the remaining slice length, until Drop.
        let requested_payload = requested_payload?;
        let actual_payload = note_phase_payload_with_index(
            NotePhaseRows::Resolve {
                projected: source_capacity,
                requested: targets.capacity(),
            },
            self.events.capacity(),
            key_capacity?,
            self.on_events_by_author.capacity(),
        )?;
        require_phase_payload(actual_payload, requested_payload)?;
        drop(source_lanes);
        Ok(RequestedNoteScore {
            sample_rate: self.sample_rate,
            targets,
            events: self.events,
            on_events_by_author: self.on_events_by_author,
            expressions: self.expressions,
        })
    }
}

impl RequestedNoteScore {
    /// Future prepare_rack opt-in must consult this exact occurrence. Current
    /// ordinary prepare keeps the runtime guard and passes false to all racks.
    pub(crate) fn requests_input_for(&self, occurrence: AudioProcessorOccurrence) -> bool {
        self.targets.iter().any(|target| target.occurrence == occurrence)
    }

    /// Only cached factory metadata is read; no resolver/create/native query.
    /// Moves the already quantized events unchanged into the immutable Plan.
    pub(crate) fn bind(
        self,
        processors: &[PreparedProcessor],
        rate: AudioSampleRate,
    ) -> Result<PreparedNoteScore, AudioCompileError> {
        if self.sample_rate != rate.hz() {
            return Err(AudioCompileError::InvalidRenderContract);
        }
        require_requested_capacity(self.on_events_by_author.capacity(), self.events.len() / 2)?;
        let source_capacity = self.targets.capacity();
        let lane_count = self.targets.len();
        let event_count = self.events.len();
        let key_length = self.targets.iter().try_fold(0_usize, |bytes, target| {
            bytes
                .checked_add(target.input_port_key.len())
                .ok_or(AudioCompileError::NoteEventCountOverflow)
        });
        let requested_payload = key_length
            .as_ref()
            .map_err(|_| AudioCompileError::NoteEventCountOverflow)
            .and_then(|keys| {
                note_phase_payload_bytes(
                    NotePhaseRows::Bind { requested: lane_count, prepared: lane_count },
                    event_count,
                    *keys,
                )
            });
        let key_capacity = self.targets.iter().try_fold(0_usize, |bytes, target| {
            bytes
                .checked_add(target.input_port_key.capacity())
                .ok_or(AudioCompileError::NoteEventCountOverflow)
        });
        let mut targets = reserve::<PreparedNoteTarget>(self.targets.len())?;
        let mut source_targets = self.targets.into_iter();
        #[cfg(test)]
        phase_envelope_tests::observe_bind(
            &source_targets,
            source_capacity,
            &targets,
            &self.events,
            &self.on_events_by_author,
        );
        for _ in 0..lane_count {
            let Some(request) = source_targets.next() else {
                break;
            };
            let mut matches = processors
                .iter()
                .enumerate()
                .filter(|(_, processor)| processor.occurrence == request.occurrence);
            let (processor_slot, processor) = matches
                .next()
                .ok_or_else(|| invalid("prepared Note factory occurrence is absent"))?;
            if matches.next().is_some() {
                return Err(invalid("prepared Note factory occurrence is ambiguous"));
            }
            let contract = processor.factory.note_inputs();
            let (port_index, port) = contract
                .ports
                .iter()
                .enumerate()
                .find(|(_, port)| port.port_key == request.input_port_key)
                .ok_or_else(|| {
                    invalid(
                    "prepared Note stable input-port key is absent from the exact factory contract",
                )
                })?;
            targets.push(PreparedNoteTarget {
                lane_id: request.lane_id,
                processor_slot,
                occurrence: request.occurrence,
                input_port_key: request.input_port_key,
                native_port_id: port.native_id,
                native_port_index: port.native_index,
                port_index: port_index as u16,
                channel_count: port.channel_count,
                requires_pressure: false,
                requires_tuning_channels: 0,
                requires_parameter_modulation: false,
                completion: port.completion,
                limits: contract.limits,
            });
            #[cfg(test)]
            phase_envelope_tests::observe_bind(
                &source_targets,
                source_capacity,
                &targets,
                &self.events,
                &self.on_events_by_author,
            );
        }
        for event in &self.events {
            let target = targets
                .get_mut(event.target_slot)
                .ok_or_else(|| invalid("prepared Note event target rank is absent"))?;
            if target.lane_id != event.lane_id {
                return Err(invalid("prepared Note event target identity differs"));
            }
            if event.channel >= target.channel_count {
                return Err(invalid(
                    "prepared Note channel exceeds admitted input channels",
                ));
            }
            for kind in AudioNoteExpressionKind::ALL {
                let [first, end] = event.expression_ranges[kind as usize];
                if event.initial_expressions[kind as usize].is_none() && first == end {
                    continue;
                }
                let port = &processors[target.processor_slot].factory.note_inputs().ports
                    [usize::from(target.port_index)];
                match kind {
                    AudioNoteExpressionKind::Pressure if port.supports_pressure => {
                        target.requires_pressure = true;
                    }
                    AudioNoteExpressionKind::Tuning
                        if port.tuning_channels & (1 << event.channel) != 0 =>
                    {
                        target.requires_tuning_channels |= 1 << event.channel;
                    }
                    AudioNoteExpressionKind::Pressure => {
                        return Err(invalid(
                            "prepared Note input does not admit per-note pressure",
                        ));
                    }
                    AudioNoteExpressionKind::Tuning => {
                        return Err(invalid(
                            "prepared Note input does not admit tuning on this channel",
                        ));
                    }
                }
            }
            let [first, end] = event.modulation_curves;
            target.requires_parameter_modulation |= first != end;
            for &[point, _] in &self.expressions.modulation_curves[first..end] {
                let PreparedNotePhase::ParameterModulation(lane) =
                    self.expressions.points[point].phase
                else {
                    return Err(invalid("prepared Note modulation curve has no parameter"));
                };
                if target.completion.uses_key_address()
                    || processors[target.processor_slot]
                        .parameter_ids
                        .get(usize::from(lane))
                        .is_none()
                    || !processors[target.processor_slot]
                        .factory
                        .supports_note_parameter_modulation(lane)
                        .map_err(|_| {
                            invalid("could not verify the prepared Note modulation capability")
                        })?
                {
                    return Err(invalid(
                        "prepared Note target does not admit modulation of this parameter",
                    ));
                }
            }
        }
        // Existing grid/occurrence/port/rank errors win over a new phase refusal.
        let requested_payload = requested_payload?;
        let actual_payload = note_phase_payload_with_index(
            NotePhaseRows::Bind {
                requested: source_capacity,
                prepared: targets.capacity(),
            },
            self.events.capacity(),
            key_capacity?,
            self.on_events_by_author.capacity(),
        )?;
        require_phase_payload(actual_payload, requested_payload)?;
        drop(source_targets);
        let mut bound = PreparedNoteScore {
            sample_rate: self.sample_rate,
            targets,
            events: self.events,
            on_events_by_author: self.on_events_by_author,
            expressions: self.expressions,
        };
        bound.validate_pairs().map_err(invalid)?;
        bound.validate_key_addressed_notes()?;
        let retained_upper = note_phase_payload_bytes(
            NotePhaseRows::Retained { prepared: lane_count },
            event_count,
            key_length?,
        )?
        .checked_add(
            bound
                .expressions
                .storage_bytes()
                .ok_or(AudioCompileError::NoteEventCountOverflow)?,
        )
        .ok_or(AudioCompileError::NoteEventCountOverflow)?;
        let retained_actual =
            bound.storage_bytes().map_err(|_| AudioCompileError::NoteEventCountOverflow)?;
        require_phase_payload(retained_actual, retained_upper)?;
        #[cfg(test)]
        phase_envelope_tests::observe_retained(&bound);
        Ok(bound)
    }
}

fn validate_key_addresses(
    events: &[PreparedNoteEvent],
    targets: &[PreparedNoteTarget],
    on_indices: &mut [usize],
    is_key_addressed: impl Fn(&PreparedNoteTarget) -> bool,
) -> Result<(), AudioCompileError> {
    let address = |event: &PreparedNoteEvent| {
        let target = &targets[event.target_slot];
        (
            target.processor_slot,
            target.port_index,
            event.channel,
            event.key,
        )
    };
    // Both callers borrow proved endpoint indices from the same prepared score.
    on_indices.sort_unstable_by_key(|&i| (address(&events[i]), events[i].sample, i));
    for pair in on_indices.windows(2) {
        let first = &events[pair[0]];
        let second = &events[pair[1]];
        if is_key_addressed(&targets[first.target_slot])
            && address(first) == address(second)
            && events[first.mate_event_index].sample > second.sample
        {
            return Err(invalid(
                "overlapping Notes on one key-addressed processor input",
            ));
        }
    }
    Ok(())
}

impl PreparedNoteScore {
    /// A key-addressed format cannot preserve two independent authored notes
    /// held at once on one processor port/channel/key. Temporarily reuse the
    /// already admitted On index before publishing the immutable score.
    fn validate_key_addressed_notes(&mut self) -> Result<(), AudioCompileError> {
        if !self.targets.iter().any(|target| target.completion.uses_key_address()) {
            return Ok(());
        }
        validate_key_addresses(
            &self.events,
            &self.targets,
            &mut self.on_events_by_author,
            |target| target.completion.uses_key_address(),
        )?;
        self.on_events_by_author.sort_unstable_by_key(|&i| {
            let on = &self.events[i];
            (on.lane_id, on.note_id)
        });
        Ok(())
    }

    /// Reuse the regular Note collision rule for a prospective policy change.
    /// The original author index stays immutable while the old Session is held.
    pub(crate) fn validate_replacement_key_addresses<E: From<AudioCompileError>>(
        &self,
        is_new_key_addressed: impl Fn(&PreparedNoteTarget) -> bool,
        admit_scratch: impl FnOnce(usize) -> Result<(), E>,
    ) -> Result<(), E> {
        let affected =
            self.on_events_by_author.iter().copied().filter(|&index| {
                is_new_key_addressed(&self.targets[self.events[index].target_slot])
            });
        let count = affected.clone().count();
        if count < 2 {
            return Ok(());
        }
        let bytes = std::alloc::Layout::array::<usize>(count)
            .map_err(|_| AudioCompileError::NoteEventCountOverflow)?
            .size();
        admit_scratch(bytes)?;
        let mut scratch = reserve::<usize>(count)?;
        scratch.extend(affected);
        validate_key_addresses(&self.events, &self.targets, &mut scratch, |_| true)?;
        Ok(())
    }

    /// Compare the cached immutable binding, without resolver/native queries or
    /// allocating another contract. Called before Session storage and dispatch.
    pub(crate) fn matches_factory_contracts(
        &self,
        processors: &[super::PreparedProcessor],
    ) -> bool {
        self.targets.iter().all(|target| {
            let Some(processor) = processors.get(target.processor_slot) else {
                return false;
            };
            let contract = processor.factory.note_inputs();
            let Some(port) = contract.ports.get(usize::from(target.port_index)) else {
                return false;
            };
            processor.occurrence == target.occurrence
                && port.native_index == target.native_port_index
                && port.native_id == target.native_port_id
                && port.port_key == target.input_port_key
                && port.channel_count == target.channel_count
                && (!target.requires_pressure || port.supports_pressure)
                && (target.requires_tuning_channels & !port.tuning_channels == 0)
                && port.completion == target.completion
                && contract.limits == target.limits
        }) && self.on_events_by_author.iter().all(|&index| {
            let event = self.events[index];
            let [first, end] = event.modulation_curves;
            let processor = &processors[self.targets[event.target_slot].processor_slot];
            self.expressions.modulation_curves[first..end].iter().all(|&[point, _]| {
                let PreparedNotePhase::ParameterModulation(lane) =
                    self.expressions.points[point].phase
                else {
                    return false;
                };
                processor.parameter_ids.get(usize::from(lane)).is_some()
                    && processor
                        .factory
                        .supports_note_parameter_modulation(lane)
                        .is_ok_and(|supported| supported)
            })
        })
    }

    #[cfg(test)]
    pub(crate) fn from_test_parts(
        targets: Vec<PreparedNoteTarget>,
        mut events: Vec<PreparedNoteEvent>,
    ) -> Result<Self, AudioCompileError> {
        events.sort_unstable_by_key(|event| {
            (event.sample, event.phase, event.lane_id, event.note_id)
        });
        for index in 0..events.len() {
            let event = events[index];
            events[index].mate_event_index = events
                .iter()
                .enumerate()
                .find_map(|(mate, other)| {
                    (other.phase != event.phase
                        && other.lane_id == event.lane_id
                        && other.note_id == event.note_id
                        && other.target_slot == event.target_slot)
                        .then_some(mate)
                })
                .unwrap_or(usize::MAX);
        }
        let mut on_events_by_author = events
            .iter()
            .enumerate()
            .filter_map(|(i, event)| (event.phase == PreparedNotePhase::On).then_some(i))
            .collect::<Vec<_>>();
        on_events_by_author.sort_unstable_by_key(|&i| (events[i].lane_id, events[i].note_id));
        let score = Self {
            sample_rate: 48_000,
            targets,
            events,
            on_events_by_author,
            expressions: ExpressionSchedule::default(),
        };
        score.validate_pairs().map_err(invalid)?;
        Ok(score)
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
    pub(crate) const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    #[cfg(test)]
    pub(crate) fn events(&self) -> &[PreparedNoteEvent] {
        &self.events
    }
    pub(crate) fn targets(&self) -> &[PreparedNoteTarget] {
        &self.targets
    }

    /// Recover the latest step at a normal or chased onset using the original
    /// projected curve. Both admission and delivery use this same iterator.
    pub(crate) fn onset_modulation(
        &self,
        event: PreparedNoteEvent,
    ) -> impl Iterator<Item = crate::AudioNoteInputPayload> + '_ {
        let [first, end] = event.modulation_curves;
        self.expressions.modulation_curves[first..end]
            .iter()
            .filter_map(move |&[first, end]| {
                let points = &self.expressions.points[first..end];
                let count = points.partition_point(|point| point.sample <= event.sample);
                let point = points.get(count.checked_sub(1)?)?;
                let PreparedNotePhase::ParameterModulation(lane) = point.phase else {
                    unreachable!("validated modulation curve");
                };
                Some(crate::AudioNoteInputPayload::ParameterModulation {
                    lane,
                    amount: point.value,
                })
            })
    }

    /// Validate the one paired IR once at its construction/bind boundary.
    /// Private immutable fields then carry that invariant into every window.
    /// Orphan/ambiguous test IR remains refused; it cannot become a chase grant.
    pub(crate) fn validate_pairs(&self) -> Result<(), &'static str> {
        if !self.events.len().is_multiple_of(2)
            || self.on_events_by_author.len() != self.events.len() / 2
        {
            return Err("Off has no retained original On");
        }
        let mut prior = None;
        for &index in &self.on_events_by_author {
            let on = self.events.get(index).ok_or("Off has no retained original On")?;
            let identity = (on.lane_id, on.note_id);
            if on.phase != PreparedNotePhase::On {
                return Err("Off has no retained original On");
            }
            if prior.is_some_and(|old| old >= identity) {
                return Err("duplicate authored Note On");
            }
            prior = Some(identity);
        }
        for (index, event) in self.events.iter().enumerate() {
            if !matches!(event.phase, PreparedNotePhase::Off | PreparedNotePhase::On) {
                return Err("expression must refer to a prepared Note On");
            }
            let target = self
                .targets
                .get(event.target_slot)
                .ok_or("prepared Note event target rank is absent")?;
            if event.lane_id != target.lane_id {
                return Err("prepared Note event target identity differs");
            }
            let mate = self
                .events
                .get(event.mate_event_index)
                .ok_or("Off has no retained original On")?;
            if mate.mate_event_index != index
                || mate.phase == event.phase
                || mate.note_id != event.note_id
                || mate.lane_id != event.lane_id
            {
                return Err("Off has no retained original On");
            }
            if mate.target_slot != event.target_slot
                || mate.channel != event.channel
                || mate.key != event.key
            {
                return Err("Off changed its original input port");
            }
            if event.phase == PreparedNotePhase::On && event.sample >= mate.sample {
                return Err("Off changed its original input port");
            }
            for kind in AudioNoteExpressionKind::ALL {
                let [first, end] = event.expression_ranges[kind as usize];
                let points = self
                    .expressions
                    .points
                    .get(first..end)
                    .ok_or("invalid prepared Note expression range")?;
                let initial = event.initial_expressions[kind as usize];
                if initial.is_some_and(|value| !kind.accepts(value)) {
                    return Err("invalid prepared Note onset expression");
                }
                if initial.is_some() || !points.is_empty() {
                    let admitted = match kind {
                        AudioNoteExpressionKind::Pressure => target.requires_pressure,
                        AudioNoteExpressionKind::Tuning => {
                            event.channel < 16
                                && target.requires_tuning_channels & (1 << event.channel) != 0
                        }
                    };
                    if event.phase != PreparedNotePhase::On || !admitted {
                        return Err("invalid prepared Note expression target");
                    }
                }
                let mut previous = event.sample;
                for point in points {
                    if point.on_index != index
                        || point.sample <= previous
                        || point.sample >= mate.sample
                        || point.phase != PreparedNotePhase::Expression(kind)
                        || !kind.accepts(point.value)
                    {
                        return Err("invalid prepared Note expression point");
                    }
                    previous = point.sample;
                }
            }
            let [first, end] = event.modulation_curves;
            let curves = self
                .expressions
                .modulation_curves
                .get(first..end)
                .ok_or("invalid prepared Note modulation range")?;
            if !curves.is_empty()
                && (event.phase != PreparedNotePhase::On
                    || !target.requires_parameter_modulation
                    || target.completion.uses_key_address())
            {
                return Err("invalid prepared Note modulation target");
            }
            let mut previous_lane = None;
            for &[first, end] in curves {
                let points = self
                    .expressions
                    .points
                    .get(first..end)
                    .ok_or("invalid prepared Note modulation point range")?;
                let Some(PreparedNotePhase::ParameterModulation(lane)) =
                    points.first().map(|p| p.phase)
                else {
                    return Err("invalid prepared Note modulation curve");
                };
                if previous_lane.is_some_and(|previous| previous >= lane) {
                    return Err("duplicated or unordered prepared Note modulation lane");
                }
                previous_lane = Some(lane);
                let mut previous_sample = None;
                for point in points {
                    if point.on_index != index
                        || point.phase != PreparedNotePhase::ParameterModulation(lane)
                        || point.sample < event.sample
                        || point.sample >= mate.sample
                        || previous_sample.is_some_and(|sample| sample >= point.sample)
                        || !point.value.is_finite()
                    {
                        return Err("invalid prepared Note modulation point");
                    }
                    previous_sample = Some(point.sample);
                }
            }
            if index > 0 && event_order(self.events[index - 1]) > event_order(*event) {
                return Err("prepared Note event order differs");
            }
        }
        Ok(())
    }

    pub(crate) fn window(
        &self,
        start: i64,
        end: i64,
        cutoff: i64,
    ) -> Result<PreparedNoteWindow<'_>, &'static str> {
        if end < start {
            return Err("Note window overflow");
        }
        let begin = self.events.partition_point(|event| event.sample < start.max(cutoff));
        let finish = self.events.partition_point(|event| event.sample < end);
        Ok(PreparedNoteWindow {
            score: self,
            cutoff,
            normal: begin.min(finish),
            finish,
            expressions: self.expressions.partition(|sample| sample < start.max(cutoff)),
            expression_end: self.expressions.partition(|sample| sample < end),
            chase: 0,
            include_chase: start <= cutoff && cutoff < end,
        })
    }

    /// The pure cold batch is a point at S, not a guessed future window.
    /// Inclusive lookup also preserves the signed entry domain at i64::MAX.
    pub(crate) fn entry_events(&self, cutoff: i64) -> PreparedNoteWindow<'_> {
        PreparedNoteWindow {
            score: self,
            cutoff,
            normal: self.events.partition_point(|event| event.sample < cutoff),
            finish: self.events.partition_point(|event| event.sample <= cutoff),
            expressions: self.expressions.partition(|sample| sample < cutoff),
            expression_end: self.expressions.partition(|sample| sample <= cutoff),
            chase: 0,
            include_chase: true,
        }
    }

    pub(crate) fn linear_note_event(
        &self,
        event: PreparedNoteEvent,
        cutoff: i64,
    ) -> ScheduledNoteEvent {
        ScheduledNoteEvent {
            event,
            iteration: 0,
            execution_sample: event.sample,
            on_execution_sample: self.effective_on_sample(event, cutoff),
        }
    }

    /// One contiguous DSP span in the processor's compensated execution clock.
    /// Endpoints at the loop-out belong to the next call, where old releases
    /// are sent before the repeated interval's chased and authored onsets.
    pub(crate) fn playback_window(
        &self,
        execution: std::ops::Range<i64>,
        cutoff: i64,
        sample_loop: Option<AudioSampleLoop>,
    ) -> Result<impl Iterator<Item = ScheduledNoteEvent> + use<'_>, &'static str> {
        let (project, offset, iteration, project_cutoff, release) = match sample_loop {
            Some(range) => {
                let segment = range.segment_at(execution.start);
                let extent = execution
                    .end
                    .checked_sub(execution.start)
                    .and_then(|frames| u64::try_from(frames).ok())
                    .ok_or("Note window overflow")?;
                if extent > segment.frames_until_wrap
                    || range.start().rate().hz() != self.sample_rate
                {
                    return Err("Note window crosses its compensated loop boundary or sample grid");
                }
                let loop_start = range.start().sample();
                let loop_end = range.end().sample();
                let period = loop_end - loop_start;
                let project = segment.project_start;
                let offset = execution.start - project;
                let iteration = (offset / period) as u64;
                let project_cutoff = if iteration == 0 {
                    cutoff
                } else {
                    cutoff.saturating_sub(offset).max(loop_start)
                };
                let release = if segment.starts_iteration && cutoff < execution.start && extent > 0
                {
                    let previous_offset = offset - period;
                    let previous_cutoff = if previous_offset == 0 {
                        cutoff
                    } else {
                        cutoff.saturating_sub(previous_offset).max(loop_start)
                    };
                    Some((loop_end, previous_offset, previous_cutoff))
                } else {
                    None
                };
                (project, offset, iteration, project_cutoff, release)
            }
            None => (execution.start, 0, 0, cutoff, None),
        };
        let normal = self.window(project, execution.end - offset, project_cutoff)?;
        let releases =
            release
                .into_iter()
                .flat_map(move |(loop_end, previous_offset, previous_cutoff)| {
                    self.on_events_by_author.iter().filter_map(move |&index| {
                        let on = self.events[index];
                        let event = self.events[on.mate_event_index];
                        (on.sample < loop_end && event.sample >= loop_end).then(|| {
                            ScheduledNoteEvent {
                                event,
                                iteration: iteration - 1,
                                execution_sample: execution.start,
                                on_execution_sample: on.sample.max(previous_cutoff)
                                    + previous_offset,
                            }
                        })
                    })
                });
        Ok(releases.chain(normal.map(move |event| ScheduledNoteEvent {
            event,
            iteration,
            execution_sample: event.sample + offset,
            on_execution_sample: self.effective_on_sample(event, project_cutoff) + offset,
        })))
    }

    fn effective_on_sample(&self, event: PreparedNoteEvent, cutoff: i64) -> i64 {
        let on = if event.phase == PreparedNotePhase::On {
            event
        } else {
            self.events[event.mate_event_index]
        };
        on.sample.max(cutoff)
    }

    /// Actual retained allocation-requested payload, not len estimates or
    /// allocator overhead. The enclosing Plan header has its existing coverage.
    pub(crate) fn storage_bytes(&self) -> Result<usize, AudioResourceFootprintError> {
        let event_bytes = self
            .events
            .capacity()
            .checked_mul(std::mem::size_of::<PreparedNoteEvent>())
            .ok_or(AudioResourceFootprintError::ExtentOverflow)?;
        let target_bytes = self
            .targets
            .capacity()
            .checked_mul(std::mem::size_of::<PreparedNoteTarget>())
            .ok_or(AudioResourceFootprintError::ExtentOverflow)?;
        let index_bytes = self
            .on_events_by_author
            .capacity()
            .checked_mul(size_of::<usize>())
            .ok_or(AudioResourceFootprintError::ExtentOverflow)?;
        self.targets.iter().try_fold(
            event_bytes
                .checked_add(index_bytes)
                .and_then(|bytes| bytes.checked_add(target_bytes))
                .and_then(|bytes| bytes.checked_add(self.expressions.storage_bytes()?))
                .ok_or(AudioResourceFootprintError::ExtentOverflow)?,
            |bytes, target| {
                bytes
                    .checked_add(target.input_port_key.capacity())
                    .ok_or(AudioResourceFootprintError::ExtentOverflow)
            },
        )
    }

    pub(crate) fn visit_host_owned_storage<'a>(
        &'a self,
        visitor: &mut dyn FnMut(
            AudioProcessorFactoryStorageBorrow<'a>,
        ) -> Result<(), AudioProcessorFactoryStorageError>,
    ) -> Result<(), AudioProcessorFactoryStorageError> {
        visitor(AudioProcessorFactoryStorageBorrow::complete(&self.events)?)?;
        visitor(AudioProcessorFactoryStorageBorrow::complete(&self.targets)?)?;
        visitor(AudioProcessorFactoryStorageBorrow::complete(
            &self.on_events_by_author,
        )?)?;
        if self.expressions.points.capacity() != 0 {
            visitor(AudioProcessorFactoryStorageBorrow::complete(
                &self.expressions.points,
            )?)?;
        }
        if self.expressions.by_time.capacity() != 0 {
            visitor(AudioProcessorFactoryStorageBorrow::complete(
                &self.expressions.by_time,
            )?)?;
        }
        if self.expressions.modulation_curves.capacity() != 0 {
            visitor(AudioProcessorFactoryStorageBorrow::complete(
                &self.expressions.modulation_curves,
            )?)?;
        }
        for target in &self.targets {
            visitor(AudioProcessorFactoryStorageBorrow::complete(
                &target.input_port_key,
            )?)?;
        }
        Ok(())
    }
}

fn event_order(event: PreparedNoteEvent) -> (i64, PreparedNotePhase, AudioNoteLaneId, AudioNoteId) {
    (event.sample, event.phase, event.lane_id, event.note_id)
}

/// One allocation-free merge of paired original events and deterministic cold
/// retriggers. Both prospective preflight and admitted delivery consume it.
/// The sole ledger owns cutoff; this view retains no epoch or delivery state.
#[derive(Clone)]
pub(crate) struct PreparedNoteWindow<'a> {
    score: &'a PreparedNoteScore,
    cutoff: i64,
    normal: usize,
    finish: usize,
    expressions: usize,
    expression_end: usize,
    chase: usize,
    include_chase: bool,
}
impl PreparedNoteWindow<'_> {
    fn normal(&mut self) -> Option<PreparedNoteEvent> {
        while self.normal < self.finish {
            let event = self.score.events[self.normal];
            if event.phase == PreparedNotePhase::Off
                && event.sample == self.cutoff
                && self.score.events[event.mate_event_index].sample < self.cutoff
            {
                self.normal += 1;
            } else {
                return Some(event);
            }
        }
        None
    }
    fn chased(&mut self) -> Option<PreparedNoteEvent> {
        if !self.include_chase {
            return None;
        }
        while let Some(&index) = self.score.on_events_by_author.get(self.chase) {
            let mut on = self.score.events[index];
            let off = self.score.events[on.mate_event_index];
            if on.sample < self.cutoff && self.cutoff < off.sample {
                for kind in AudioNoteExpressionKind::ALL {
                    let [first, end] = on.expression_ranges[kind as usize];
                    let points = &self.score.expressions.points[first..end];
                    let prior = points.partition_point(|point| point.sample <= self.cutoff);
                    if prior > 0 {
                        on.initial_expressions[kind as usize] = Some(points[prior - 1].value);
                    }
                }
                on.sample = self.cutoff;
                return Some(on);
            }
            self.chase += 1;
        }
        None
    }

    fn expression(&mut self) -> Option<PreparedNoteEvent> {
        while self.expressions < self.expression_end {
            let index = self.score.expressions.by_time[self.expressions];
            let point = self.score.expressions.points[index];
            let on = self.score.events[point.on_index];
            if point.sample == on.sample || (point.sample == self.cutoff && on.sample < self.cutoff)
            {
                // The corresponding normal or chased On already carries this step.
                self.expressions += 1;
            } else {
                return Some(PreparedNoteEvent {
                    sample: point.sample,
                    phase: point.phase,
                    velocity: point.value,
                    initial_expressions: [None; 2],
                    expression_ranges: [[0; 2]; 2],
                    modulation_curves: [0; 2],
                    mate_event_index: point.on_index,
                    ..on
                });
            }
        }
        None
    }
}
impl Iterator for PreparedNoteWindow<'_> {
    type Item = PreparedNoteEvent;
    fn next(&mut self) -> Option<Self::Item> {
        let edge = match (self.normal(), self.chased()) {
            (Some(normal), Some(chased)) if event_order(normal) <= event_order(chased) => {
                Some((normal, false))
            }
            (_, Some(chased)) => Some((chased, true)),
            (Some(normal), None) => Some((normal, false)),
            (None, None) => None,
        };
        if let Some(change) = self.expression()
            && edge.is_none_or(|(event, _)| event_order(change) < event_order(event))
        {
            self.expressions += 1;
            return Some(change);
        }
        let (event, chased) = edge?;
        if chased {
            self.chase += 1;
        } else {
            self.normal += 1;
        }
        Some(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{
        CompiledChannelStrip, CompiledProcessor, CompiledRack, CompiledTrackChannel,
    };
    use crate::{
        AudioProcessingMode, AudioProcessor, AudioProcessorAuxiliaryInputContract,
        AudioProcessorExecutionContract, AudioProcessorFactory, AudioProcessorHostError,
        AudioProcessorPrepareRequest, AudioProcessorResolver, AudioProcessorTail,
        AudioRenderContract,
    };
    use mondrian_core::{AudioProcessorInstanceId, ProgramOutputId, TimelineTime, TrackId};
    use mondrian_timeline::audio::AudioNote;
    use std::collections::BTreeMap;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    fn rate(value: u32) -> AudioSampleRate {
        AudioSampleRate::new(value).unwrap()
    }
    fn time(n: i64, d: i64) -> TimelineTime {
        TimelineTime::new(n, d).unwrap()
    }
    fn target() -> AudioNoteTarget {
        AudioNoteTarget {
            track_id: TrackId::new(),
            processor_id: AudioProcessorInstanceId::new(),
            input_port_key: " notes.é ".to_owned(),
        }
    }
    fn note(start: TimelineTime, end: TimelineTime) -> AudioNote {
        AudioNote {
            id: AudioNoteId::new(),
            start,
            end,
            channel: 3,
            key: 60,
            on_velocity: -0.0,
            off_velocity: f64::from_bits(0x3fd3_3333_3333_3335),
            initial_pressure: None,
            pressure_points: None,
            initial_tuning: None,
            parameter_modulations: None,
            tuning_points: None,
        }
    }
    fn lane(target: &AudioNoteTarget, notes: Vec<AudioNote>) -> CompiledNoteLane {
        CompiledNoteLane {
            id: AudioNoteLaneId::new(),
            target: target.clone(),
            notes,
        }
    }
    fn strip() -> CompiledChannelStrip {
        CompiledChannelStrip {
            input_trim_db: 0.0,
            pre_fader: CompiledRack::default(),
            fader_db: 0.0,
            fader_automation: None,
            post_fader: CompiledRack::default(),
        }
    }
    fn clap() -> AudioProcessorDefinitionRef {
        AudioProcessorDefinitionRef::Clap {
            plugin_id: "owned-metadata-only".to_owned(),
            schema_version: 1,
            audio_port_config: None,
            binary_sha256: Some([1; 32]),
        }
    }
    fn program(
        lanes: Vec<CompiledNoteLane>,
        definition: AudioProcessorDefinitionRef,
        insertion: AudioProcessorInsertionPoint,
    ) -> CompiledAudioProgram {
        let mut channels = BTreeMap::new();
        for lane in &lanes {
            let channel = channels
                .entry(lane.target.track_id)
                .or_insert_with(|| CompiledTrackChannel { muted: false, strip: strip() });
            let rack = if insertion == AudioProcessorInsertionPoint::PreFader {
                &mut channel.strip.pre_fader
            } else {
                &mut channel.strip.post_fader
            };
            if !rack
                .processors
                .iter()
                .any(|processor| processor.instance_id == lane.target.processor_id)
            {
                rack.processors.push(CompiledProcessor {
                    instance_id: lane.target.processor_id,
                    definition: definition.clone(),
                    parameters: BTreeMap::new(),
                    opaque_state: None,
                });
            }
        }
        // Pure semantic fixture for projection/target checks. No routing/audio
        // execution or real compiled-author validation is claimed by it.
        CompiledAudioProgram {
            musical_timeline: None,
            output_id: ProgramOutputId::new(),
            contributions: Vec::new(),
            processing_scopes: BTreeMap::new(),
            transitions: Vec::new(),
            track_channels: channels,
            buses: BTreeMap::new(),
            bus_order: Vec::new(),
            output: strip(),
            routes: Vec::new(),
            sidechain_routes: Vec::new(),
            note_routes: Vec::new(),
            note_lanes: lanes,
        }
    }
    fn render() -> AudioRenderContract {
        AudioRenderContract {
            sample_rate: 48_000,
            channel_layout: mondrian_core::AudioChannelLayout::Mono,
            max_block_frames: 16,
            processing_mode: AudioProcessingMode::Offline,
            processor_session_scratch_budget_bytes: 1024 * 1024,
            public_output_lookahead_budget_frames: 1024,
            compensation_delay_scratch_budget_bytes: 1024 * 1024,
        }
    }
    fn port_contract() -> crate::AudioProcessorNoteInputContract {
        crate::AudioProcessorNoteInputContract {
            ports: vec![
                crate::AudioProcessorNoteInputPort {
                    completion: crate::AudioNoteCompletionPolicy::NativeEnd,
                    supports_pressure: true,
                    supports_choke: true,
                    channel_input: crate::AudioChannelInput::Unsupported,
                    tuning_channels: 0,
                    channel_count: 16,
                    port_key: "other".to_owned(),
                    native_id: 7,
                    native_index: 0,
                },
                crate::AudioProcessorNoteInputPort {
                    completion: crate::AudioNoteCompletionPolicy::NativeEnd,
                    supports_pressure: true,
                    supports_choke: true,
                    channel_input: crate::AudioChannelInput::Unsupported,
                    tuning_channels: 0,
                    channel_count: 16,
                    port_key: " notes.é ".to_owned(),
                    native_id: 123,
                    native_index: 1,
                },
            ],
            limits: AudioNoteExecutionLimits {
                input_events: 8,
                output_ends: 8,
                retained_records: 8,
                live_voices: 8,
            },
        }
    }

    struct MetadataFactory {
        notes: crate::AudioProcessorNoteInputContract,
        queries: Arc<AtomicUsize>,
    }
    impl AudioProcessorFactory for MetadataFactory {
        fn execution_contract(&self) -> AudioProcessorExecutionContract {
            AudioProcessorExecutionContract::new(0, AudioProcessorTail::None, false, true, true, 0)
                .unwrap()
        }
        fn auxiliary_input_contract(&self) -> AudioProcessorAuxiliaryInputContract {
            AudioProcessorAuxiliaryInputContract::default()
        }
        fn note_input_contract(&self) -> crate::AudioProcessorNoteInputContract {
            self.queries.fetch_add(1, Ordering::Relaxed);
            self.notes.clone()
        }
        fn supports_note_parameter_modulation(&self, lane: u16) -> bool {
            lane == 1
        }
        fn create(
            &self,
            _native_child_settlement: Option<&mondrian_core::NativeChildSettlementRegistrar>,
        ) -> Result<Box<dyn AudioProcessor>, AudioProcessorHostError> {
            Err(AudioProcessorHostError::Unavailable(
                "metadata fixture cannot create/DSP".to_owned(),
            ))
        }
    }
    struct MetadataResolver {
        factory: Arc<MetadataFactory>,
    }
    impl AudioProcessorResolver for MetadataResolver {
        fn prepare(
            &self,
            _: AudioProcessorPrepareRequest<'_>,
        ) -> Result<Arc<dyn AudioProcessorFactory>, AudioProcessorHostError> {
            Ok(self.factory.clone())
        }
    }
    fn prepared(
        occurrence: AudioProcessorOccurrence,
        contract: crate::AudioProcessorNoteInputContract,
        queries: Arc<AtomicUsize>,
    ) -> PreparedProcessor {
        let resolver = MetadataResolver {
            factory: Arc::new(MetadataFactory { notes: contract, queries }),
        };
        let definition = clap();
        let parameters = BTreeMap::new();
        let factory = crate::processor_host::PreparedProcessorFactoryBinding::resolve(
            &resolver,
            AudioProcessorPrepareRequest::new(occurrence, &definition, &parameters, None, render())
                .with_note_input_requested(true),
        )
        .unwrap();
        PreparedProcessor {
            occurrence,
            parameter_ids: Vec::new(),
            parameter_curves: Vec::new(),
            owner_time_offset: TimelineTime::ZERO,
            main_compensation_delay_frames: 0,
            input_signal_delay_frames: 0,
            auxiliary_buses: 0..0,
            output_buses: 0..0,
            main_output_buffer: None,
            routes_generated_notes: false,
            factory,
        }
    }

    #[test]
    fn endpoints_use_one_selected_ceil_and_keep_original_uuid_and_velocity_bits() {
        let target = target();
        let note = note(time(1001, 30000), time(2002, 30000));
        let id = note.id;
        let lane = lane(&target, vec![note]);
        for (hz, start, end) in [(44_100, 1472, 2943), (48_000, 1602, 3204)] {
            let score = ProjectedNoteScore::project(std::slice::from_ref(&lane), rate(hz)).unwrap();
            assert_eq!(score.events.len(), 2);
            assert_eq!(
                (score.events[0].sample, score.events[1].sample),
                (start, end)
            );
            assert_eq!((score.events[0].note_id, score.events[1].note_id), (id, id));
            assert_eq!(score.events[0].velocity.to_bits(), (-0.0_f64).to_bits());
            assert_eq!(score.events[1].velocity.to_bits(), 0x3fd3_3333_3333_3335);
        }
    }

    #[test]
    fn stable_sample_phase_lane_and_note_id_order_ignores_author_list_order() {
        let target = target();
        let mut lanes = vec![
            lane(
                &target,
                vec![
                    note(time(0, 1), time(1, 48000)),
                    note(time(0, 1), time(1, 48000)),
                ],
            ),
            lane(&target, vec![note(time(1, 48000), time(2, 48000))]),
        ];
        let original = ProjectedNoteScore::project(&lanes, rate(48000)).unwrap();
        lanes.reverse();
        for lane in &mut lanes {
            lane.notes.reverse();
        }
        let reversed = ProjectedNoteScore::project(&lanes, rate(48000)).unwrap();
        assert_eq!(reversed, original);
        let keys: Vec<_> = original
            .events
            .iter()
            .map(|event| (event.sample, event.phase, event.lane_id, event.note_id))
            .collect();
        assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
        let at_one: Vec<_> = original
            .events
            .iter()
            .filter(|event| event.sample == 1)
            .map(|event| event.phase)
            .collect();
        assert_eq!(
            at_one,
            [
                PreparedNotePhase::Off,
                PreparedNotePhase::Off,
                PreparedNotePhase::On
            ]
        );
    }

    #[test]
    fn collapse_and_overflow_are_checked_before_runtime_or_target_refusal() {
        let target = target();
        let mut lanes = vec![
            lane(&target, vec![note(time(0, 1), time(1, 1))]),
            lane(&target, vec![note(time(1, 192000), time(1, 96000))]),
        ];
        let bad_lane = lanes[1].id;
        let bad_note = lanes[1].notes[0].id;
        assert_eq!(
            ProjectedNoteScore::project(&lanes, rate(48000)).unwrap_err(),
            AudioCompileError::CollapsedNoteDuration {
                lane_id: bad_lane,
                note_id: bad_note,
                start_sample: 1,
                end_sample: 1
            }
        );
        lanes[1].notes[0].start = time(i64::MAX - 1, 1);
        lanes[1].notes[0].end = time(i64::MAX, 1);
        assert!(matches!(
            ProjectedNoteScore::project(&lanes, rate(48000)),
            Err(AudioCompileError::NoteSampleProjection {
                source: mondrian_core::AudioTimeError::PositionOverflow,
                ..
            })
        ));
    }

    #[test]
    fn builtin_and_vst_targets_keep_the_original_typed_unsupported_result() {
        let target = target();
        let lane = lane(&target, vec![note(time(0, 1), time(1, 1))]);
        let expected = AudioCompileError::NoteExecutionNotSupported {
            lane_id: lane.id,
            processor_id: target.processor_id,
        };
        for definition in [
            AudioProcessorDefinitionRef::BuiltIn {
                definition_id: "gain".to_owned(),
                schema_version: 1,
            },
            AudioProcessorDefinitionRef::Vst3 {
                class_id: "owned".to_owned(),
                vendor: None,
                schema_version: 1,
                binary_sha256: Some([1; 32]),
            },
        ] {
            let program = program(
                vec![lane.clone()],
                definition,
                AudioProcessorInsertionPoint::PreFader,
            );
            let projected = ProjectedNoteScore::project(&program.note_lanes, rate(48000)).unwrap();
            assert_eq!(projected.resolve_targets(&program).unwrap_err(), expected);
        }
    }

    #[test]
    fn exact_track_pre_post_occurrence_and_cached_port_bind_without_extra_factory_query() {
        for insertion in [
            AudioProcessorInsertionPoint::PreFader,
            AudioProcessorInsertionPoint::PostFader,
        ] {
            let target = target();
            let lane = lane(&target, vec![note(time(0, 1), time(1, 1))]);
            let program = program(vec![lane.clone()], clap(), insertion);
            let projected = ProjectedNoteScore::project(&program.note_lanes, rate(48000)).unwrap();
            let before = projected.events.clone();
            let requested = projected.resolve_targets(&program).unwrap();
            let occurrence = AudioProcessorOccurrence {
                instance_id: target.processor_id,
                owner: AudioProcessorOccurrenceOwner::Track(target.track_id),
                insertion,
            };
            assert!(requested.requests_input_for(occurrence));
            assert!(!requested.requests_input_for(AudioProcessorOccurrence {
                owner: AudioProcessorOccurrenceOwner::Track(TrackId::new()),
                ..occurrence
            }));
            let queries = Arc::new(AtomicUsize::new(0));
            let processor = prepared(occurrence, port_contract(), queries.clone());
            assert_eq!(queries.load(Ordering::Relaxed), 1); // actual binding capture
            let bound = requested.bind(&[processor], rate(48000)).unwrap();
            assert_eq!(queries.load(Ordering::Relaxed), 1); // no getter/native query in bind
            assert_eq!(bound.events(), before.as_slice());
            assert_eq!(bound.sample_rate(), 48000);
            assert_eq!(bound.targets()[0].occurrence, occurrence);
            assert_eq!(bound.targets()[0].native_port_id, 123);
            assert_eq!(bound.targets()[0].native_port_index, 1);
            assert_eq!(bound.targets()[0].input_port_key, " notes.é ");
            assert_eq!(bound.targets()[0].limits, port_contract().limits);
        }
    }

    #[test]
    fn key_addressed_notes_reject_cross_lane_overlap_but_allow_retrigger() {
        use crate::AudioNoteCompletionPolicy::SuccessfulKeyOffBlock;
        for (next_start, second_channel, expected) in [(1, 3, false), (2, 3, true), (1, 4, true)] {
            let target = target();
            let mut first = note(time(0, 1), time(2, 1));
            first.channel = 3;
            let mut second = note(time(next_start, 1), time(3, 1));
            second.channel = second_channel;
            let insertion = AudioProcessorInsertionPoint::PreFader;
            let program = program(
                vec![lane(&target, vec![first]), lane(&target, vec![second])],
                clap(),
                insertion,
            );
            let sample_rate = rate(48_000);
            let requested = ProjectedNoteScore::project(&program.note_lanes, sample_rate)
                .unwrap()
                .resolve_targets(&program)
                .unwrap();
            let occurrence = AudioProcessorOccurrence {
                instance_id: target.processor_id,
                owner: AudioProcessorOccurrenceOwner::Track(target.track_id),
                insertion,
            };
            let mut ports = port_contract();
            for port in &mut ports.ports {
                port.completion = SuccessfulKeyOffBlock;
                port.supports_pressure = false;
                port.supports_choke = false;
            }
            ports.limits.output_ends = 0;
            ports.limits.live_voices = 0;
            let processor = prepared(occurrence, ports, Arc::new(AtomicUsize::new(0)));
            let result = requested.bind(&[processor], sample_rate);
            if expected {
                result.unwrap().validate_pairs().unwrap();
            } else {
                assert!(result.unwrap_err().to_string().contains("overlapping Notes"));
            }
        }
    }

    #[test]
    fn binding_refuses_wrong_grid_occurrence_and_nonexact_port_key() {
        let target = target();
        let program = program(
            vec![lane(&target, vec![note(time(0, 1), time(1, 1))])],
            clap(),
            AudioProcessorInsertionPoint::PreFader,
        );
        let requested = ProjectedNoteScore::project(&program.note_lanes, rate(48000))
            .unwrap()
            .resolve_targets(&program)
            .unwrap();
        let occurrence = requested.targets[0].occurrence;
        let queries = Arc::new(AtomicUsize::new(0));
        let processor = prepared(occurrence, port_contract(), queries);
        assert!(matches!(
            requested.clone().bind(std::slice::from_ref(&processor), rate(44100)),
            Err(AudioCompileError::InvalidRenderContract)
        ));
        let mut wrong_key = requested.clone();
        wrong_key.targets[0].input_port_key = "notes.é".to_owned();
        assert!(wrong_key.bind(std::slice::from_ref(&processor), rate(48000)).is_err());
        let wrong = prepared(
            AudioProcessorOccurrence {
                owner: AudioProcessorOccurrenceOwner::Bus(mondrian_core::MixBusId::new()),
                ..occurrence
            },
            port_contract(),
            Arc::new(AtomicUsize::new(0)),
        );
        assert!(requested.clone().bind(&[wrong], rate(48000)).is_err());
        assert!(requested.bind(&[], rate(48000)).is_err());
    }

    #[test]
    fn authored_onset_pressure_requires_an_exact_voice_expression_path() {
        let target = target();
        let mut authored = note(time(0, 1), time(1, 1));
        let pressure = f64::from_bits(0x3fd5_5555_5555_5556);
        authored.initial_pressure = Some(pressure);
        let program = program(
            vec![lane(&target, vec![authored])],
            clap(),
            AudioProcessorInsertionPoint::PreFader,
        );
        let rate = rate(48000);
        let requested = ProjectedNoteScore::project(&program.note_lanes, rate)
            .unwrap()
            .resolve_targets(&program)
            .unwrap();
        let occurrence = requested.targets[0].occurrence;
        let queries = Arc::new(AtomicUsize::new(0));
        let ports = port_contract();
        let mut unavailable_ports = ports.clone();
        for port in &mut unavailable_ports.ports {
            port.supports_pressure = false;
        }
        let unsupported = prepared(occurrence, unavailable_ports, queries.clone());
        assert!(requested
            .clone()
            .bind(&[unsupported], rate)
            .unwrap_err()
            .to_string()
            .contains("does not admit per-note pressure"));
        let supported = prepared(occurrence, ports, queries);
        let score = requested.bind(&[supported], rate).unwrap();
        assert!(score.targets()[0].requires_pressure);
        assert_eq!(
            score.events()[0].initial_expressions[0].map(f64::to_bits),
            Some(pressure.to_bits())
        );
        assert_eq!(score.events()[1].initial_expressions, [None; 2]);
    }

    #[test]
    fn expression_steps_project_per_kind_and_chase_without_double_delivery() {
        use mondrian_timeline::audio::AudioNoteExpressionPoint;
        let target = target();
        let mut authored = note(time(0, 1), time(5, 48_000));
        authored.initial_pressure = Some(0.125);
        authored.pressure_points = Some(
            [
                AudioNoteExpressionPoint { offset: time(3, 96_000), value: 0.25 },
                AudioNoteExpressionPoint { offset: time(4, 96_000), value: 0.5 },
                AudioNoteExpressionPoint { offset: time(6, 96_000), value: 0.75 },
                AudioNoteExpressionPoint { offset: time(9, 96_000), value: 1.0 },
            ]
            .into(),
        );
        authored.initial_tuning = Some(-3.0);
        authored.tuning_points = Some(
            [
                AudioNoteExpressionPoint { offset: time(3, 96_000), value: 1.0 },
                AudioNoteExpressionPoint { offset: time(4, 96_000), value: 7.0 },
                AudioNoteExpressionPoint { offset: time(9, 96_000), value: -4.0 },
            ]
            .into(),
        );
        let channel = authored.channel;
        let program = program(
            vec![lane(&target, vec![authored])],
            clap(),
            AudioProcessorInsertionPoint::PreFader,
        );
        let rate = rate(48_000);
        let requested = ProjectedNoteScore::project(&program.note_lanes, rate)
            .unwrap()
            .resolve_targets(&program)
            .unwrap();
        let mut ports = port_contract();
        let rejected = prepared(
            requested.targets[0].occurrence,
            ports.clone(),
            Arc::new(AtomicUsize::new(0)),
        );
        assert!(requested
            .clone()
            .bind(&[rejected], rate)
            .unwrap_err()
            .to_string()
            .contains("does not admit tuning on this channel"));
        ports.ports[1].tuning_channels = 1 << channel;
        let processor = prepared(
            requested.targets[0].occurrence,
            ports,
            Arc::new(AtomicUsize::new(0)),
        );
        let score = requested.bind(&[processor], rate).unwrap();
        assert!(score.targets()[0].requires_pressure);
        let events = score.window(0, 6, 0).unwrap().collect::<Vec<_>>();
        assert_eq!(events.len(), 5);
        assert_eq!(events[0].initial_expressions, [Some(0.125), Some(-3.0)]);
        let expression = PreparedNotePhase::Expression;
        assert_eq!(
            (events[1].phase, events[1].sample, events[1].velocity),
            (expression(AudioNoteExpressionKind::Pressure), 2, 0.5)
        );
        assert_eq!(
            (events[2].phase, events[2].sample, events[2].velocity),
            (expression(AudioNoteExpressionKind::Tuning), 2, 7.0)
        );
        assert_eq!(
            (events[3].phase, events[3].sample, events[3].velocity),
            (expression(AudioNoteExpressionKind::Pressure), 3, 0.75)
        );
        assert_eq!(
            (events[4].phase, events[4].sample),
            (PreparedNotePhase::Off, 5)
        );
        for (cutoff, pressure, tuning) in [
            (1, 0.125, -3.0),
            (2, 0.5, 7.0),
            (3, 0.75, 7.0),
            (4, 0.75, 7.0),
        ] {
            let entry = score.entry_events(cutoff).collect::<Vec<_>>();
            assert_eq!(entry.len(), 1);
            assert_eq!(entry[0].phase, PreparedNotePhase::On);
            assert_eq!(entry[0].sample, cutoff);
            assert_eq!(entry[0].initial_expressions, [Some(pressure), Some(tuning)]);
        }
        assert!(score.entry_events(5).next().is_none());
    }

    #[test]
    fn modulation_projects_to_its_lane_and_chases_once_at_each_entry() {
        use mondrian_timeline::audio::{AudioNoteExpressionPoint, AudioNoteParameterModulation};
        let target = target();
        let mut authored = note(time(0, 1), time(5, 48_000));
        let parameter = mondrian_core::ParameterId::new("native.pitch").unwrap();
        authored.parameter_modulations = Some(
            [AudioNoteParameterModulation {
                parameter: parameter.clone(),
                points: [
                    AudioNoteExpressionPoint { offset: time(0, 1), value: -0.125 },
                    AudioNoteExpressionPoint { offset: time(3, 96_000), value: 0.25 },
                    AudioNoteExpressionPoint { offset: time(4, 96_000), value: 0.5 },
                    AudioNoteExpressionPoint { offset: time(3, 48_000), value: 0.0 },
                    AudioNoteExpressionPoint { offset: time(9, 96_000), value: 1.0 },
                ]
                .into(),
            }]
            .into(),
        );
        let program = program(
            vec![lane(&target, vec![authored])],
            clap(),
            AudioProcessorInsertionPoint::PreFader,
        );
        let rate = rate(48_000);
        let requested =
            ProjectedNoteScore::project_with_parameter_lanes(&program.note_lanes, rate, |_, id| {
                (id == &parameter).then_some(1)
            })
            .unwrap()
            .resolve_targets(&program)
            .unwrap();
        let mut processor = prepared(
            requested.targets[0].occurrence,
            port_contract(),
            Arc::new(AtomicUsize::new(0)),
        );
        assert!(requested
            .clone()
            .bind(std::slice::from_ref(&processor), rate)
            .unwrap_err()
            .to_string()
            .contains("does not admit modulation"));
        processor.parameter_ids = vec![
            mondrian_core::ParameterId::new("native.mix").unwrap(),
            parameter,
        ];
        let score = requested.bind(&[processor], rate).unwrap();
        let modulation =
            |amount| crate::AudioNoteInputPayload::ParameterModulation { lane: 1, amount };
        let events = score.window(0, 6, 0).unwrap().collect::<Vec<_>>();
        assert_eq!(
            events.iter().map(|event| (event.sample, event.phase)).collect::<Vec<_>>(),
            [
                (0, PreparedNotePhase::On),
                (2, PreparedNotePhase::ParameterModulation(1)),
                (3, PreparedNotePhase::ParameterModulation(1)),
                (5, PreparedNotePhase::Off),
            ]
        );
        assert_eq!(
            score.onset_modulation(events[0]).collect::<Vec<_>>(),
            [modulation(-0.125)]
        );
        assert_eq!((events[1].velocity, events[2].velocity), (0.5, 0.0));
        for (cutoff, chased) in [(1, -0.125), (2, 0.5), (3, 0.0), (4, 0.0)] {
            let entry = score.entry_events(cutoff).collect::<Vec<_>>();
            assert_eq!(
                entry.len(),
                1,
                "curve point at the cutoff is delivered with Note On"
            );
            assert_eq!(entry[0].phase, PreparedNotePhase::On);
            assert_eq!(
                score.onset_modulation(entry[0]).collect::<Vec<_>>(),
                [modulation(chased)]
            );
            let repeated = score.window(cutoff, cutoff + 1, cutoff).unwrap().collect::<Vec<_>>();
            assert_eq!(repeated, entry);
        }
        assert!(score.entry_events(5).next().is_none());
    }

    #[test]
    fn retained_capacity_and_actual_note_storage_visits_include_vec_and_key_owners() {
        let target = target();
        let program = program(
            vec![lane(&target, vec![note(time(0, 1), time(1, 1))])],
            clap(),
            AudioProcessorInsertionPoint::PreFader,
        );
        let requested = ProjectedNoteScore::project(&program.note_lanes, rate(48000))
            .unwrap()
            .resolve_targets(&program)
            .unwrap();
        let processor = prepared(
            requested.targets[0].occurrence,
            port_contract(),
            Arc::new(AtomicUsize::new(0)),
        );
        let mut bound = requested.bind(&[processor], rate(48000)).unwrap();
        bound.events.reserve_exact(5);
        bound.targets.reserve_exact(3);
        bound.targets[0].input_port_key.reserve_exact(11);
        let expected = bound.events.capacity() * std::mem::size_of::<PreparedNoteEvent>()
            + bound.targets.capacity() * std::mem::size_of::<PreparedNoteTarget>()
            + bound.on_events_by_author.capacity() * size_of::<usize>()
            + bound.targets[0].input_port_key.capacity();
        assert_eq!(bound.storage_bytes().unwrap(), expected);
        assert!(
            expected
                > bound.events.len() * std::mem::size_of::<PreparedNoteEvent>()
                    + bound.targets.len() * std::mem::size_of::<PreparedNoteTarget>()
                    + bound.targets[0].input_port_key.len()
        );
        let mut visited = Vec::new();
        bound
            .visit_host_owned_storage(&mut |storage| {
                visited.push(storage);
                Ok(())
            })
            .unwrap();
        assert_eq!(visited.len(), 4);
        assert_eq!(visited[0].address(), bound.events.as_ptr() as usize);
        assert_eq!(visited[1].address(), bound.targets.as_ptr() as usize);
        assert_eq!(
            visited[2].address(),
            bound.on_events_by_author.as_ptr() as usize
        );
        assert_eq!(
            visited[3].address(),
            bound.targets[0].input_port_key.as_ptr() as usize
        );
        assert_eq!(
            visited.iter().map(|storage| storage.layout().size()).sum::<usize>(),
            expected
        );
        assert!(visited
            .iter()
            .all(|storage| storage.kind()
                == crate::AudioProcessorFactoryStorageKind::CompleteAllocation));
    }

    #[test]
    fn public_cutoff_merges_held_and_original_ons_by_author_identity() {
        let target = target();
        let notes = [
            (60_u128, 1, 8),
            (40, 2, 8),
            (30, 5, 7),
            (10, 0, 5),
            (20, 3, 4),
        ]
        .into_iter()
        .map(|(id, on, off)| {
            let mut value = note(time(on, 48000), time(off, 48000));
            value.id = AudioNoteId(uuid::Uuid::from_u128(id));
            value
        })
        .collect();
        let program = program(
            vec![lane(&target, notes)],
            clap(),
            AudioProcessorInsertionPoint::PreFader,
        );
        let requested = ProjectedNoteScore::project(&program.note_lanes, rate(48000))
            .unwrap()
            .resolve_targets(&program)
            .unwrap();
        let processor = prepared(
            requested.targets[0].occurrence,
            port_contract(),
            Arc::new(AtomicUsize::new(0)),
        );
        let mut score = requested.bind(&[processor], rate(48000)).unwrap();
        assert_eq!(
            score.window(2, 5, 5).unwrap().count(),
            0,
            "PDC priming is not the public cutoff"
        );
        let actual: Vec<_> = score
            .window(2, 8, 5)
            .unwrap()
            .map(|e| (e.sample, e.phase, e.note_id.0.as_u128()))
            .collect();
        assert_eq!(
            actual,
            [
                (5, PreparedNotePhase::On, 30),
                (5, PreparedNotePhase::On, 40),
                (5, PreparedNotePhase::On, 60),
                (7, PreparedNotePhase::Off, 30)
            ]
        );
        assert_eq!(score.window(-5, 0, -5).unwrap().count(), 0);
        assert_eq!(score.entry_events(i64::MAX).count(), 0);
        assert_eq!(
            score
                .window(-5, 1, -5)
                .unwrap()
                .filter(|e| e.phase == PreparedNotePhase::On)
                .count(),
            1
        );
        // Corruption never turns a missing mate/index into an executable Off.
        let mate = score.events[0].mate_event_index;
        score.events[0].mate_event_index = usize::MAX;
        assert_eq!(
            score.validate_pairs(),
            Err("Off has no retained original On")
        );
        score.events[0].mate_event_index = mate;
        score.on_events_by_author.pop();
        assert_eq!(
            score.validate_pairs(),
            Err("Off has no retained original On")
        );
    }

    #[derive(Default)]
    struct NeverResolver {
        calls: AtomicUsize,
    }
    impl AudioProcessorResolver for NeverResolver {
        fn prepare(
            &self,
            _: AudioProcessorPrepareRequest<'_>,
        ) -> Result<Arc<dyn AudioProcessorFactory>, AudioProcessorHostError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Err(AudioProcessorHostError::Unavailable(
                "must be refused before factory".to_owned(),
            ))
        }
    }

    #[test]
    fn ordinary_prepare_keeps_endpoint_errors_and_valid_clap_runtime_refusal_before_factory() {
        let target = target();
        let mut program = program(
            vec![lane(&target, vec![note(time(1, 192000), time(1, 96000))])],
            clap(),
            AudioProcessorInsertionPoint::PreFader,
        );
        let resolver = NeverResolver::default();
        let prepare = |program: CompiledAudioProgram| {
            super::super::PreparedAudioPlan::prepare_with_processor_resolver(
                Arc::new(program),
                render(),
                super::super::AudioKernelBackend::ScalarReference,
                &resolver,
            )
        };
        assert!(matches!(
            prepare(program.clone()),
            Err(AudioCompileError::CollapsedNoteDuration { .. })
        ));
        program.note_lanes[0].notes[0].start = time(i64::MAX - 1, 1);
        program.note_lanes[0].notes[0].end = time(i64::MAX, 1);
        assert!(matches!(
            prepare(program.clone()),
            Err(AudioCompileError::NoteSampleProjection {
                source: mondrian_core::AudioTimeError::PositionOverflow,
                ..
            })
        ));
        program.note_lanes[0].notes[0].start = TimelineTime::ZERO;
        program.note_lanes[0].notes[0].end = time(1, 1);
        assert_eq!(
            prepare(program.clone()).unwrap_err(),
            AudioCompileError::NoteExecutionNotSupported {
                lane_id: program.note_lanes[0].id,
                processor_id: target.processor_id
            }
        );
        assert_eq!(resolver.calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn empty_scores_keep_zero_payload_and_do_not_request_a_factory_port() {
        let program = program(Vec::new(), clap(), AudioProcessorInsertionPoint::PreFader);
        let projected = ProjectedNoteScore::project(&[], rate(48000)).unwrap();
        assert!(projected.require_runtime_support().is_ok());
        let requested = projected.resolve_targets(&program).unwrap();
        let bound = requested.bind(&[], rate(48000)).unwrap();
        assert!(bound.is_empty());
        assert!(bound.targets().is_empty());
        assert_eq!(bound.storage_bytes().unwrap(), 0);
    }

    #[test]
    fn impossible_event_extent_refuses_before_any_storage_request() {
        assert!(matches!(
            reserve::<PreparedNoteEvent>(usize::MAX),
            Err(AudioCompileError::NoteEventCountOverflow)
        ));
        assert!(reserve::<PreparedNoteEvent>(0).unwrap().is_empty());
    }

    // Actual IR owner/capacity controls; no execution or allocator ceiling grant.
    mod accepted_capacity_controls {
        use super::*;

        fn observed_vec_excess<T>() {
            assert!(
                std::mem::size_of::<T>() > 0,
                "real reserve consumer is not ZST"
            );
            let values = Vec::<T>::with_capacity(8);
            let actual = values.capacity();
            assert!(actual > 1);
            assert!(values.is_empty(), "length is not allocated capacity");
            assert!(matches!(
                require_requested_capacity(actual, 1),
                Err(AudioCompileError::InvalidPreparedGraph(detail))
                    if detail == "prepared Note storage capacity exceeds request"
            ));
            assert!(require_requested_capacity(actual, actual).is_ok());
            assert_eq!(
                values.capacity(),
                actual,
                "refusal does not resize an owner"
            );
        }

        #[test]
        fn real_overreserved_arrays_use_capacity_for_every_ir_reserve_consumer() {
            observed_vec_excess::<ProjectedLane>();
            observed_vec_excess::<PreparedNoteEvent>();
            observed_vec_excess::<RequestedTarget>();
            observed_vec_excess::<PreparedNoteTarget>();
            for count in [0, 1, 3] {
                assert!(reserve::<ProjectedLane>(count).unwrap().capacity() <= count);
                assert!(reserve::<PreparedNoteEvent>(count).unwrap().capacity() <= count);
                assert!(reserve::<RequestedTarget>(count).unwrap().capacity() <= count);
                assert!(reserve::<PreparedNoteTarget>(count).unwrap().capacity() <= count);
            }
        }

        #[test]
        fn real_overreserved_string_is_refused_against_byte_length_without_mutation() {
            let mut key = String::with_capacity(64);
            key.push_str(" notes.é ");
            let requested = key.len();
            let actual = key.capacity();
            let pointer = key.as_ptr();
            assert!(requested > key.chars().count(), "request is UTF-8 bytes");
            assert!(actual > requested);
            assert!(matches!(
                require_requested_capacity(actual, requested),
                Err(AudioCompileError::InvalidPreparedGraph(detail))
                    if detail == "prepared Note storage capacity exceeds request"
            ));
            assert_eq!(key.as_ptr(), pointer);
            assert_eq!(key.capacity(), actual);
            assert_eq!(key, " notes.é ");
            assert!(require_requested_capacity(actual, actual).is_ok());
        }

        #[test]
        fn project_checks_its_actual_owned_key_against_original_bytes() {
            let target = target();
            let mut program = program(
                vec![lane(&target, vec![note(time(0, 1), time(1, 1))])],
                clap(),
                AudioProcessorInsertionPoint::PreFader,
            );
            let original = &mut program.note_lanes[0].target.input_port_key;
            original.reserve_exact(64);
            let original_capacity = original.capacity();
            let original_pointer = original.as_ptr();
            let original_length = original.len();
            assert!(original_capacity > original_length);
            let projected = ProjectedNoteScore::project(&program.note_lanes, rate(48000)).unwrap();
            let cloned = &projected.lanes[0].target.input_port_key;
            assert_eq!(cloned, &program.note_lanes[0].target.input_port_key);
            assert!(cloned.capacity() <= original_length);
            assert_ne!(
                cloned.as_ptr(),
                original_pointer,
                "a new live String owns its clone"
            );
            assert_eq!(
                program.note_lanes[0].target.input_port_key.capacity(),
                original_capacity
            );
            assert_eq!(
                program.note_lanes[0].target.input_port_key.as_ptr(),
                original_pointer
            );
        }

        #[test]
        fn consuming_ir_transitions_move_events_and_each_key_once_with_literal_bits() {
            let target = target();
            let first = note(time(0, 1), time(1, 1));
            let second = note(time(1, 1), time(2, 1));
            let first_id = first.id;
            let second_id = second.id;
            let program = program(
                vec![lane(&target, vec![first]), lane(&target, vec![second])],
                clap(),
                AudioProcessorInsertionPoint::PostFader,
            );
            let projected = ProjectedNoteScore::project(&program.note_lanes, rate(48000)).unwrap();
            assert_eq!(projected.lanes.len(), 2);
            assert_eq!(projected.events.len(), 4);
            assert!(projected.lanes.capacity() <= 2);
            assert!(projected.events.capacity() <= 4);
            let event_pointer = projected.events.as_ptr();
            let event_capacity = projected.events.capacity();
            let keys: Vec<_> = projected
                .lanes
                .iter()
                .map(|lane| {
                    (
                        lane.lane_id,
                        lane.target.input_port_key.as_ptr(),
                        lane.target.input_port_key.capacity(),
                    )
                })
                .collect();
            let expected = [
                (
                    0,
                    PreparedNotePhase::On,
                    program.note_lanes[0].id,
                    first_id,
                    0x8000_0000_0000_0000,
                ),
                (
                    48000,
                    PreparedNotePhase::Off,
                    program.note_lanes[0].id,
                    first_id,
                    0x3FD3_3333_3333_3335,
                ),
                (
                    48000,
                    PreparedNotePhase::On,
                    program.note_lanes[1].id,
                    second_id,
                    0x8000_0000_0000_0000,
                ),
                (
                    96000,
                    PreparedNotePhase::Off,
                    program.note_lanes[1].id,
                    second_id,
                    0x3FD3_3333_3333_3335,
                ),
            ];
            for (event, &(sample, phase, lane_id, note_id, velocity)) in
                projected.events.iter().zip(&expected)
            {
                assert_eq!(
                    (
                        event.sample,
                        event.phase,
                        event.lane_id,
                        event.note_id,
                        event.velocity.to_bits()
                    ),
                    (sample, phase, lane_id, note_id, velocity)
                );
                assert_eq!((event.channel, event.key), (3, 60));
            }
            let requested = projected.resolve_targets(&program).unwrap();
            assert_eq!(requested.targets.len(), 2);
            assert!(requested.targets.capacity() <= 2);
            assert_eq!(requested.events.as_ptr(), event_pointer);
            assert_eq!(requested.events.capacity(), event_capacity);
            for target in &requested.targets {
                let &(_, pointer, capacity) =
                    keys.iter().find(|key| key.0 == target.lane_id).unwrap();
                assert_eq!(target.input_port_key.as_ptr(), pointer);
                assert_eq!(target.input_port_key.capacity(), capacity);
            }
            let queries = Arc::new(AtomicUsize::new(0));
            let processor = prepared(
                requested.targets[0].occurrence,
                port_contract(),
                queries.clone(),
            );
            let frozen_queries = queries.load(Ordering::Relaxed);
            let bound = requested.bind(&[processor], rate(48000)).unwrap();
            assert_eq!(bound.targets.len(), 2);
            assert!(bound.targets.capacity() <= 2);
            assert_eq!(bound.events.as_ptr(), event_pointer);
            assert_eq!(bound.events.capacity(), event_capacity);
            assert_eq!(
                queries.load(Ordering::Relaxed),
                frozen_queries,
                "bind only borrows cached metadata"
            );
            for target in &bound.targets {
                let &(_, pointer, capacity) =
                    keys.iter().find(|key| key.0 == target.lane_id).unwrap();
                assert_eq!(target.input_port_key.as_ptr(), pointer);
                assert_eq!(target.input_port_key.capacity(), capacity);
                assert_eq!(
                    (
                        target.processor_slot,
                        target.native_port_id,
                        target.native_port_index
                    ),
                    (0, 123, 1)
                );
            }
            assert_eq!(bound.events.len(), expected.len());
            for (event, &(sample, phase, lane_id, note_id, velocity)) in
                bound.events.iter().zip(&expected)
            {
                assert_eq!(
                    (
                        event.sample,
                        event.phase,
                        event.lane_id,
                        event.note_id,
                        event.velocity.to_bits()
                    ),
                    (sample, phase, lane_id, note_id, velocity)
                );
            }
        }

        #[test]
        fn empty_ir_stays_zero_capacity_through_all_consuming_stages() {
            let target = target();
            let program = program(
                vec![lane(&target, Vec::new())],
                clap(),
                AudioProcessorInsertionPoint::PreFader,
            );
            let projected = ProjectedNoteScore::project(&program.note_lanes, rate(48000)).unwrap();
            assert_eq!(
                (projected.lanes.capacity(), projected.events.capacity()),
                (0, 0)
            );
            assert!(projected.require_runtime_support().is_ok());
            let requested = projected.resolve_targets(&program).unwrap();
            assert_eq!(
                (requested.targets.capacity(), requested.events.capacity()),
                (0, 0)
            );
            let bound = requested.bind(&[], rate(48000)).unwrap();
            assert_eq!((bound.targets.capacity(), bound.events.capacity()), (0, 0));
            assert_eq!(bound.storage_bytes().unwrap(), 0);
        }

        #[test]
        fn accepted_capacity_checks_keep_existing_projection_and_binding_error_order() {
            let target = target();
            let bad = lane(&target, vec![note(time(1, 192000), time(1, 96000))]);
            assert_eq!(
                ProjectedNoteScore::project(std::slice::from_ref(&bad), rate(48000)).unwrap_err(),
                AudioCompileError::CollapsedNoteDuration {
                    lane_id: bad.id,
                    note_id: bad.notes[0].id,
                    start_sample: 1,
                    end_sample: 1
                }
            );
            let program = program(
                vec![lane(&target, vec![note(time(0, 1), time(1, 1))])],
                clap(),
                AudioProcessorInsertionPoint::PreFader,
            );
            let requested = ProjectedNoteScore::project(&program.note_lanes, rate(48000))
                .unwrap()
                .resolve_targets(&program)
                .unwrap();
            assert_eq!(
                requested.bind(&[], rate(44100)).unwrap_err(),
                AudioCompileError::InvalidRenderContract,
                "grid refusal precedes target/factory absence"
            );
            assert!(matches!(
                reserve::<PreparedNoteEvent>(usize::MAX),
                Err(AudioCompileError::NoteEventCountOverflow)
            ));
        }

        #[test]
        fn public_nonempty_guard_still_refuses_before_any_factory_resolution() {
            let target = target();
            let program = program(
                vec![lane(&target, vec![note(time(0, 1), time(1, 1))])],
                clap(),
                AudioProcessorInsertionPoint::PreFader,
            );
            let expected = AudioCompileError::NoteExecutionNotSupported {
                lane_id: program.note_lanes[0].id,
                processor_id: target.processor_id,
            };
            let resolver = NeverResolver::default();
            let error = super::super::super::PreparedAudioPlan::prepare_with_processor_resolver(
                Arc::new(program),
                render(),
                super::super::super::AudioKernelBackend::ScalarReference,
                &resolver,
            )
            .unwrap_err();
            assert_eq!(error, expected);
            assert_eq!(resolver.calls.load(Ordering::Relaxed), 0);
        }
    }
}
#[cfg(test)]
#[path = "prepared_notes/phase_envelope_tests.rs"]
mod phase_envelope_tests;

#[cfg(test)]
#[path = "prepared_notes/admission_peak_tests.rs"]
mod admission_peak_tests;
