use mondrian_core::{
    AudioChannelLayout, AudioComponentEditId, AudioNoteLaneId, AudioProcessingScopeId,
    AudioProcessorInstanceId, ExactAutomationCurve, MixBusId, ProgramOutputId, SequenceId,
    SourceSampleTarget, TimeScale, TimelineTime, TimelineTimeRange, TrackId,
};
use mondrian_timeline::audio::{
    AudioComponentChannelMapping, AudioFadeCurve, AudioNote, AudioNoteTarget,
    AudioProcessorDefinitionRef, AudioProcessorNoteRoute, AudioProcessorParameter,
    AudioRouteDestination, AudioRouteSource, AudioTransitionCurve,
};
use std::collections::{BTreeMap, BTreeSet};

/// DSP execution contract selected by one consumer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioProcessingMode {
    /// Deadline-constrained realtime processing.
    Realtime,
    /// Deterministic offline processing.
    Offline,
}

/// Temporary audition selection applied while resolving a Signal Closure.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioAuditionOverlay {
    /// When non-empty, only these Track program sources are audible while all
    /// downstream and sidechain dependencies remain resolvable.
    pub soloed_tracks: BTreeSet<TrackId>,
}

/// Semantic compile request. Purpose is intentionally absent from fingerprints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioCompileRequest {
    /// Public Sequence output to resolve.
    pub output_id: ProgramOutputId,
    /// Optional non-program audition overlay.
    pub audition: AudioAuditionOverlay,
}

impl AudioCompileRequest {
    /// Resolve the canonical, non-auditioned Program Output.
    pub fn program(output_id: ProgramOutputId) -> Self {
        Self {
            output_id,
            audition: AudioAuditionOverlay::default(),
        }
    }
}

/// Exact source mapping derived from one immutable Clip placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledSourceTimeMap {
    /// Sequence position of component-local zero.
    pub sequence_start: TimelineTime,
    /// Source-media position corresponding to component-local zero.
    pub source_origin: TimelineTime,
    /// Exact source delta per component-local delta.
    pub scale: TimeScale,
    /// Half-open sample ownership retained from the canonical Clip map.
    pub sampling_boundary: mondrian_core::SourceSamplingBoundary,
}

impl CompiledSourceTimeMap {
    /// Resolve one Sequence time into source-media time.
    pub fn map(
        self,
        sequence_time: TimelineTime,
    ) -> Result<TimelineTime, mondrian_core::TimelineTimeError> {
        let local = sequence_time.checked_sub(self.sequence_start)?;
        let source_local = local.checked_scale(self.scale)?;
        self.source_origin.checked_add(source_local)
    }

    /// Resolve one Sequence time into the complete source-sampling contract.
    ///
    /// The exact coordinate and its half-open ownership stay coupled until the
    /// prepared renderer lowers them onto the physical audio sample grid.
    pub fn sample(
        self,
        sequence_time: TimelineTime,
    ) -> Result<SourceSampleTarget, mondrian_core::TimelineTimeError> {
        let time = self.map(sequence_time)?;
        Ok(match self.sampling_boundary {
            mondrian_core::SourceSamplingBoundary::Covering => SourceSampleTarget::covering(time),
            mondrian_core::SourceSamplingBoundary::StrictPredecessor => {
                SourceSampleTarget::strict_predecessor(time)
            }
        })
    }
}

/// Compiled source identity. No Track or time placement is persisted here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompiledAudioSource {
    /// One media Asset audio component.
    Media {
        asset_id: mondrian_core::AssetId,
        component_id: mondrian_core::AudioSourceComponentId,
    },
    /// One child public Sequence output selected by the owning nested Clip.
    NestedOutput {
        sequence_id: SequenceId,
        output_id: ProgramOutputId,
    },
}

/// One immutable semantic processor instance retained from authoring.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CompiledProcessor {
    pub(crate) instance_id: AudioProcessorInstanceId,
    pub(crate) definition: AudioProcessorDefinitionRef,
    pub(crate) parameters: BTreeMap<mondrian_core::ParameterId, AudioProcessorParameter>,
    pub(crate) opaque_state: Option<Vec<u8>>,
}

/// Ordered, immutable processor operations.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct CompiledRack {
    pub(crate) processors: Vec<CompiledProcessor>,
}

/// Non-placement processing scope compiled from one author definition.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CompiledProcessingScope {
    pub(crate) id: AudioProcessingScopeId,
    pub(crate) input_gain_db: f64,
    pub(crate) input_gain_automation: Option<ExactAutomationCurve>,
    pub(crate) rack: CompiledRack,
}

/// One generated PCM-bearing operation derived from a real Clip placement.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledAudioContribution {
    /// Stable author origin.
    pub edit_id: AudioComponentEditId,
    /// Owning Clip placement identity.
    pub clip_id: mondrian_core::ClipId,
    /// Derived owning Track identity.
    pub track_id: TrackId,
    /// Derived Sequence-time audible interval.
    pub sequence_range: TimelineTimeRange,
    /// Derived exact source mapping.
    pub source_time_map: CompiledSourceTimeMap,
    /// Media component or nested public output.
    pub source: CompiledAudioSource,
    /// Author-selected standard or explicit source-to-Sequence channel mapping.
    pub(crate) channel_mapping: AudioComponentChannelMapping,
    /// Referenced non-placement processing definition.
    pub(crate) processing_scope: AudioProcessingScopeId,
    /// Scope-local coordinate at component-local zero.
    pub(crate) scope_in: TimelineTime,
    /// Edit-local automation coordinate at component-local zero.
    pub(crate) local_time_in: TimelineTime,
    pub(crate) volume_db: f64,
    pub(crate) volume_automation: Option<ExactAutomationCurve>,
    pub(crate) pan: f64,
    pub(crate) pan_automation: Option<ExactAutomationCurve>,
    pub(crate) fade_in: Option<(TimelineTime, AudioFadeCurve)>,
    pub(crate) fade_out: Option<(TimelineTime, AudioFadeCurve)>,
}

/// Immutable compiled channel-strip mathematics.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CompiledChannelStrip {
    pub(crate) input_trim_db: f64,
    pub(crate) pre_fader: CompiledRack,
    pub(crate) fader_db: f64,
    pub(crate) fader_automation: Option<ExactAutomationCurve>,
    pub(crate) post_fader: CompiledRack,
}

/// Track mixer semantics resolved from the same Sequence snapshot.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CompiledTrackChannel {
    pub(crate) muted: bool,
    pub(crate) strip: CompiledChannelStrip,
}

/// One enabled Route edge retained by the selected Signal Closure.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CompiledRoute {
    pub(crate) id: mondrian_core::AudioRouteId,
    pub(crate) source: AudioRouteSource,
    pub(crate) destination: AudioRouteDestination,
    pub(crate) gain_db: f64,
    pub(crate) gain_automation: Option<ExactAutomationCurve>,
}

/// One enabled typed processor auxiliary-input Route retained by the selected
/// Signal Closure.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CompiledProcessorSidechainRoute {
    pub(crate) id: mondrian_core::AudioRouteId,
    pub(crate) source: AudioRouteSource,
    pub(crate) processor_id: mondrian_core::AudioProcessorInstanceId,
    pub(crate) bus_key: String,
    pub(crate) gain_db: f64,
    pub(crate) gain_automation: Option<ExactAutomationCurve>,
}

/// One compiled explicit Transition relationship.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CompiledTransition {
    pub(crate) left: AudioComponentEditId,
    pub(crate) right: AudioComponentEditId,
    pub(crate) sequence_range: TimelineTimeRange,
    pub(crate) curve: AudioTransitionCurve,
}

/// Selected immutable author score, not an executable native event stream.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CompiledNoteLane {
    pub(crate) id: AudioNoteLaneId,
    pub(crate) target: AudioNoteTarget,
    pub(crate) notes: Vec<AudioNote>,
}

/// Borrowed non-Note graph facts for the existing prepared logical policy.
/// The compiler can expose these immutable facts before creating Note owners,
/// without constructing or publishing an incomplete executable Program.
#[derive(Clone, Copy)]
pub(crate) struct CompiledAudioGraph<'a> {
    pub(crate) musical_timeline: Option<&'a mondrian_core::MusicalTimeline>,
    pub(crate) contributions: &'a [CompiledAudioContribution],
    pub(crate) processing_scopes: &'a BTreeMap<AudioProcessingScopeId, CompiledProcessingScope>,
    pub(crate) transitions: &'a [CompiledTransition],
    pub(crate) track_channels: &'a BTreeMap<TrackId, CompiledTrackChannel>,
    pub(crate) buses: &'a BTreeMap<MixBusId, CompiledChannelStrip>,
    pub(crate) bus_order: &'a [MixBusId],
    pub(crate) output: &'a CompiledChannelStrip,
    pub(crate) routes: &'a [CompiledRoute],
    pub(crate) sidechain_routes: &'a [CompiledProcessorSidechainRoute],
    pub(crate) note_routes: &'a [AudioProcessorNoteRoute],
}

impl CompiledAudioGraph<'_> {
    /// The selected active Track rack is the sole authority for a Note target.
    /// This borrows only common graph facts, including pruned/bypassed racks.
    pub(crate) fn note_target_processor(
        &self,
        target: &AudioNoteTarget,
    ) -> Option<&CompiledProcessor> {
        let channel = self.track_channels.get(&target.track_id)?;
        channel
            .strip
            .pre_fader
            .processors
            .iter()
            .chain(&channel.strip.post_fader.processors)
            .find(|processor| processor.instance_id == target.processor_id)
    }
}

/// Stack-local selected Note requests, not retained payload or execution permission.
#[derive(Clone, Copy)]
pub(crate) struct CompiledNoteStorageRequest {
    pub(crate) lanes: usize,
    pub(crate) events: usize,
    pub(crate) expression_points: usize,
    pub(crate) modulation_curves: usize,
    pub(crate) key_bytes: usize,
    pub(crate) compiler_bytes: usize,
}

/// Shared authored rows stay alive with the compiled score. Count their
/// backing conservatively, including spare capacity on the author snapshot.
pub(crate) fn note_expression_extent(notes: &[AudioNote]) -> Option<(usize, usize, usize)> {
    use mondrian_timeline::audio::{
        AudioNoteExpressionKind, AudioNoteExpressionPoint, AudioNoteParameterModulation,
    };
    use std::alloc::Layout;
    let mut points = 0usize;
    let mut curves = 0usize;
    let mut bytes = 0usize;
    for note in notes {
        let modulations = note.parameter_modulations.as_ref();
        if let Some(modulations) = modulations {
            curves = curves.checked_add(modulations.len())?;
            bytes = bytes.checked_add(
                Layout::array::<AudioNoteParameterModulation>(modulations.capacity())
                    .ok()?
                    .size(),
            )?;
            for curve in modulations {
                bytes = bytes.checked_add(curve.parameter.storage_owner().capacity())?;
            }
        }
        let expressions = AudioNoteExpressionKind::ALL.map(|kind| note.expression(kind).1);
        for curve in expressions
            .into_iter()
            .flatten()
            .chain(modulations.into_iter().flatten().map(|curve| &curve.points))
        {
            points = points.checked_add(curve.len())?;
            bytes = bytes.checked_add(
                Layout::array::<AudioNoteExpressionPoint>(curve.capacity()).ok()?.size(),
            )?;
        }
    }
    Some((points, curves, bytes))
}

/// Context-independent exact-time semantic Signal Closure.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledAudioProgram {
    pub(crate) musical_timeline: Option<mondrian_core::MusicalTimeline>,
    pub(crate) output_id: ProgramOutputId,
    pub(crate) contributions: Vec<CompiledAudioContribution>,
    pub(crate) processing_scopes: BTreeMap<AudioProcessingScopeId, CompiledProcessingScope>,
    pub(crate) transitions: Vec<CompiledTransition>,
    pub(crate) track_channels: BTreeMap<TrackId, CompiledTrackChannel>,
    pub(crate) buses: BTreeMap<MixBusId, CompiledChannelStrip>,
    pub(crate) bus_order: Vec<MixBusId>,
    pub(crate) output: CompiledChannelStrip,
    pub(crate) routes: Vec<CompiledRoute>,
    pub(crate) sidechain_routes: Vec<CompiledProcessorSidechainRoute>,
    pub(crate) note_routes: Vec<AudioProcessorNoteRoute>,
    pub(crate) note_lanes: Vec<CompiledNoteLane>,
}

/// Whether one compiled Program Output can be omitted without changing PCM.
///
/// This evidence is deliberately conservative across the processor Adapter
/// Seam. An active processor may retain a tail or generate signal from silent
/// input, and the current processor Interface publishes no silence-preservation
/// proof, so its presence requires canonical execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioProgramExecutionDemand {
    /// The selected Signal Closure is proven to produce only exact silence.
    ProvenSilent,
    /// The selected Signal Closure must be prepared and executed.
    RequiresExecution,
}

impl AudioProgramExecutionDemand {
    /// Whether the canonical Program Output Runtime must execute.
    pub const fn requires_execution(self) -> bool {
        matches!(self, Self::RequiresExecution)
    }
}

impl CompiledAudioProgram {
    /// The constant reference for a Sequence without tempo changes.
    pub fn musical_time_reference(&self) -> Option<mondrian_core::MusicalTimeReference> {
        self.musical_timeline()
            .and_then(mondrian_core::MusicalTimeline::constant_reference)
    }

    /// Authored musical timeline of the owning Sequence.
    pub fn musical_timeline(&self) -> Option<&mondrian_core::MusicalTimeline> {
        self.musical_timeline.as_ref()
    }

    pub(crate) fn graph(&self) -> CompiledAudioGraph<'_> {
        CompiledAudioGraph {
            musical_timeline: self.musical_timeline(),
            contributions: &self.contributions,
            processing_scopes: &self.processing_scopes,
            transitions: &self.transitions,
            track_channels: &self.track_channels,
            buses: &self.buses,
            bus_order: &self.bus_order,
            output: &self.output,
            routes: &self.routes,
            sidechain_routes: &self.sidechain_routes,
            note_routes: &self.note_routes,
        }
    }

    /// Actual retained selected Note payload for the existing logical policy.
    /// All-empty scores add no executable Note weight; spare empty metadata is
    /// outside this policy. This does not bound compiler or preparation peaks.
    pub(crate) fn compiled_note_payload_bytes(
        &self,
    ) -> Result<usize, crate::AudioResourceFootprintError> {
        use crate::AudioResourceFootprintError::ExtentOverflow;
        use std::alloc::Layout;

        if self.note_lanes.iter().all(|lane| lane.notes.is_empty()) {
            return Ok(0);
        }
        let lane_bytes = Layout::array::<CompiledNoteLane>(self.note_lanes.capacity())
            .map_err(|_| ExtentOverflow)?
            .size();
        self.note_lanes.iter().try_fold(lane_bytes, |bytes, lane| {
            let note_bytes = Layout::array::<AudioNote>(lane.notes.capacity())
                .map_err(|_| ExtentOverflow)?
                .size();
            let (_, _, expression_bytes) =
                note_expression_extent(&lane.notes).ok_or(ExtentOverflow)?;
            bytes
                .checked_add(note_bytes)
                .and_then(|bytes| bytes.checked_add(expression_bytes))
                .and_then(|bytes| bytes.checked_add(lane.target.input_port_key.capacity()))
                .ok_or(ExtentOverflow)
        })
    }

    pub(crate) fn retained_note_storage_request(
        &self,
    ) -> Result<CompiledNoteStorageRequest, crate::AudioResourceFootprintError> {
        use crate::AudioResourceFootprintError::ExtentOverflow;
        let mut request = CompiledNoteStorageRequest {
            lanes: 0,
            events: 0,
            expression_points: 0,
            modulation_curves: 0,
            key_bytes: 0,
            compiler_bytes: self.compiled_note_payload_bytes()?,
        };
        for lane in self.note_lanes.iter().filter(|lane| !lane.notes.is_empty()) {
            let (points, curves, _) = note_expression_extent(&lane.notes).ok_or(ExtentOverflow)?;
            request.expression_points =
                request.expression_points.checked_add(points).ok_or(ExtentOverflow)?;
            request.modulation_curves =
                request.modulation_curves.checked_add(curves).ok_or(ExtentOverflow)?;
            request.lanes = request.lanes.checked_add(1).ok_or(ExtentOverflow)?;
            request.events = lane
                .notes
                .len()
                .checked_mul(2)
                .and_then(|count| request.events.checked_add(count))
                .ok_or(ExtentOverflow)?;
            request.key_bytes = request
                .key_bytes
                .checked_add(lane.target.input_port_key.len())
                .ok_or(ExtentOverflow)?;
        }
        Ok(request)
    }

    /// Public output produced by this Signal Closure.
    pub fn output_id(&self) -> ProgramOutputId {
        self.output_id
    }

    /// Generated contributions and their deterministic author origins.
    pub fn contributions(&self) -> &[CompiledAudioContribution] {
        &self.contributions
    }

    /// Derive conservative execution demand from the selected Signal Closure.
    ///
    /// Disabled sources and mute-gated `PostMute` paths have already been
    /// removed by compilation. Any remaining source Contribution or active
    /// processor can affect the public output. This is the only semantic
    /// evidence consumers may use to replace execution with exact silence.
    pub fn execution_demand(&self) -> AudioProgramExecutionDemand {
        let has_processors =
            self.processing_scopes.values().any(|scope| !scope.rack.processors.is_empty())
                || self.track_channels.values().any(|channel| {
                    !channel.strip.pre_fader.processors.is_empty()
                        || !channel.strip.post_fader.processors.is_empty()
                })
                || self.buses.values().any(|strip| {
                    !strip.pre_fader.processors.is_empty()
                        || !strip.post_fader.processors.is_empty()
                })
                || !self.output.pre_fader.processors.is_empty()
                || !self.output.post_fader.processors.is_empty();
        if self.contributions.is_empty() && !has_processors {
            AudioProgramExecutionDemand::ProvenSilent
        } else {
            AudioProgramExecutionDemand::RequiresExecution
        }
    }
}

/// Render-contract-specific immutable preparation request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioRenderContract {
    /// Concrete Evaluation Grid.
    pub sample_rate: u32,
    /// Semantic output layout and canonical interleaving order.
    pub channel_layout: AudioChannelLayout,
    /// Largest block admitted by the Session.
    pub max_block_frames: usize,
    /// Realtime or offline processor contract.
    pub processing_mode: AudioProcessingMode,
    /// Maximum processor-private scratch and hosted Note state in one prepared Session.
    pub processor_session_scratch_budget_bytes: usize,
    /// Maximum internal frames evaluated before Timeline-aligned public PCM.
    pub public_output_lookahead_budget_frames: usize,
    /// Maximum interleaved PDC storage retained by one prepared Session.
    pub compensation_delay_scratch_budget_bytes: usize,
}

impl AudioRenderContract {
    pub(crate) fn validate(self) -> Result<(), crate::AudioCompileError> {
        if self.sample_rate == 0
            || self.max_block_frames == 0
            || u32::try_from(self.max_block_frames).is_err()
        {
            return Err(crate::AudioCompileError::InvalidRenderContract);
        }
        Ok(())
    }

    /// Conservative default admission budget for processor scratch and hosted Note state.
    pub const DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES: usize = 256 * 1024 * 1024;
    /// Conservative default admission budget for public-output lookahead.
    pub const DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES: usize = 480_000;
    /// Conservative default admission budget for PDC delay-line storage.
    pub const DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES: usize = 256 * 1024 * 1024;

    /// Channel count derived from the sole layout authority.
    pub const fn channel_count(self) -> usize {
        self.channel_layout.channel_count()
    }
}
