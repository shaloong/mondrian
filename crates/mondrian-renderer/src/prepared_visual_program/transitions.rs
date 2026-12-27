//! Definition-bound Transition preparation inside the original visual owner.

use super::*;
use mondrian_core::timeline_data::{
    FlatVideoTransitionDefinition, FlatVideoTransitionDefinitionSnapshot,
};
use mondrian_effects::{prepare_video_transition_evaluator, PreparedVideoTransitionEvaluator};

/// One evaluated registered occurrence, retaining the original compiler binding.
/// This carries frame parameters only; instances and inputs remain with the
/// dispatched job's existing compositor, Control and processor bank.
#[derive(Debug, Clone)]
pub struct TimelineRegisteredTransitionPlan {
    evaluator: Arc<PreparedVideoTransitionEvaluator>,
    params: serde_json::Value,
    retained_bytes: usize,
    sequence_time: TimelineTime,
    frame_seed: i64,
}

impl TimelineRegisteredTransitionPlan {
    pub fn evaluator(&self) -> &PreparedVideoTransitionEvaluator {
        &self.evaluator
    }
    pub fn parameters(&self) -> &serde_json::Value {
        &self.params
    }
    pub const fn sequence_time(&self) -> TimelineTime {
        self.sequence_time
    }
    pub const fn frame_seed(&self) -> i64 {
        self.frame_seed
    }
    /// Conservative owner-local immutable backing charge, computed once while
    /// lowering. Original evaluator captures were measured at preparation time.
    pub const fn retained_bytes_estimate(&self) -> usize {
        self.retained_bytes
    }

    /// Choose a staging representation explicitly admitted by this provider.
    /// Float32 is retained for every choice; no alpha signal is clamped.
    pub fn output_alpha(&self) -> mondrian_core::ColorFrameAlpha {
        use mondrian_core::ColorFrameAlpha::*;
        [
            StraightFloat,
            PremultipliedFloat,
            StraightCoverage,
            PremultipliedCoverage,
            Opaque,
        ]
        .into_iter()
        .find(|alpha| self.evaluator.binding().alpha_contract().admits_named_output(*alpha))
        .expect("prepared named provider declares a nonempty valid output set")
    }

    /// Borrow this frame's values for the existing ordered compositor. The
    /// consumer chooses an explicit staging representation; execution checks it
    /// against the original provider's alpha contract before allocating pixels.
    pub fn composite_layer(
        &self,
        output_alpha: mondrian_core::ColorFrameAlpha,
    ) -> crate::TimelineRegisteredTransitionLayer<'_> {
        crate::TimelineRegisteredTransitionLayer {
            source_context: None,
            evaluator: &self.evaluator,
            params: &self.params,
            sequence_time: self.sequence_time,
            frame_seed: self.frame_seed,
            output_alpha,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) enum PreparedVisualTransition {
    Ready,
    Registered {
        evaluator: Arc<PreparedVideoTransitionEvaluator>,
        retained_bytes: usize,
        // The ordinary plan can retain this operation, but Product source
        // owners do not yet resolve its named inputs. Keep Product preflight
        // closed until those Preview/Export consumers are connected and qualified.
        reason: Arc<str>,
    },
    Blocked(Arc<str>),
}

impl PreparedVisualTransition {
    pub(super) fn prepare(
        id: VideoTransitionId,
        author: Arc<FlatVideoTransitionDefinitionSnapshot>,
        geometry: std::result::Result<EffectProjectGeometry, String>,
    ) -> Self {
        match &author.definition {
            FlatVideoTransitionDefinition::CrossDissolve
                if author.properties.iter().next().is_none()
                    && author.params.as_object().is_some_and(|params| params.is_empty()) =>
            {
                Self::Ready
            }
            FlatVideoTransitionDefinition::CrossDissolve => Self::Blocked(Arc::from(
                "Cross Dissolve carries unsupported definition state",
            )),
            FlatVideoTransitionDefinition::External { .. } => {
                let geometry = match geometry {
                    Ok(geometry) => geometry,
                    Err(reason) => return Self::Blocked(Arc::from(reason)),
                };
                match prepare_video_transition_evaluator(id, author, geometry) {
                    Ok(evaluator) => Self::Registered {
                        retained_bytes: evaluator.retained_bytes_estimate(),
                        evaluator: Arc::new(evaluator),
                        reason: Arc::from(
                            "registered Transition requires its ordered native input consumer",
                        ),
                    },
                    Err(error) => Self::Blocked(Arc::from(error.to_string())),
                }
            }
        }
    }

    pub(super) fn blocker(&self) -> Option<&Arc<str>> {
        match self {
            Self::Ready => None,
            Self::Registered { reason, .. } | Self::Blocked(reason) => Some(reason),
        }
    }

    pub(super) fn retained_bytes_estimate(&self) -> usize {
        let payload = match self {
            Self::Ready => 0,
            Self::Registered { retained_bytes, reason, .. } => {
                retained_bytes.saturating_add(reason.len())
            }
            Self::Blocked(reason) => reason.len(),
        };
        std::mem::size_of::<Self>().saturating_add(payload)
    }
}

impl PreparedVisualProgram {
    /// Lower one active occurrence from this frozen schedule, without evaluating
    /// either endpoint or materializing its current image. Input ranges are
    /// nominal metadata declared by the original complete-image producers, not
    /// physical media bounds or permission to fetch a particular time.
    ///
    /// The exact Sequence time selects original author progress and animation.
    /// The render seed is retained independently: an off-grid seed is not a
    /// dispatched frame coordinate. Ordinary Product preflight remains closed
    /// until its named source owner is connected.
    pub fn evaluate_registered_transition_at(
        &self,
        transition_id: VideoTransitionId,
        sequence_time: TimelineTime,
        frame_seed: i64,
        input_ranges: [mondrian_core::TimelineTimeRange; 2],
    ) -> Result<TimelineRegisteredTransitionPlan> {
        let evaluator = self.video_transition_evaluator(transition_id)?;
        let range = self.schedule().video_transition_range(transition_id)?;
        if !range.contains(sequence_time)? {
            return Err(transition_blocker_error(
                transition_id,
                "Transition is not active at the requested Sequence time",
            ));
        }
        let progress = mondrian_core::timeline_data::FlatTransitionProgress {
            elapsed: sequence_time.checked_sub(range.start)?,
            duration: range.duration,
        };
        let grid = self.evaluation_time_base();
        let geometry = evaluator.binding().project_geometry().ok_or_else(|| {
            transition_blocker_error(transition_id, "Transition has no prepared project geometry")
        })?;
        let frame_context =
            EffectFrameContext::new(Rational::new(grid.den, grid.num), geometry, range)
                .map_err(|error| transition_blocker_error(transition_id, error.to_string()))?;
        let params = evaluator
            .evaluate(mondrian_effects::EffectTransitionEvalContext {
                effect: mondrian_effects::EffectEvalContext {
                    time: sequence_time,
                    working_color_space: self.schedule().source_working_color_space(),
                    frame_context: Some(frame_context),
                },
                progress,
                input_ranges,
            })
            .map_err(|error| transition_blocker_error(transition_id, error.to_string()))?;
        use mondrian_core::AuthoringFootprint;
        let mut footprint = mondrian_core::AuthoringFootprintCollector::new();
        params
            .collect_authoring_footprint(&mut footprint)
            .map_err(|error| transition_blocker_error(transition_id, error.to_string()))?;
        let parameter_bytes = usize::try_from(footprint.finish().total_bytes()).map_err(|_| {
            transition_blocker_error(transition_id, "frame parameter size overflow")
        })?;
        let Some(PreparedVisualTransition::Registered { evaluator, retained_bytes, .. }) =
            self.transitions.get(&transition_id)
        else {
            unreachable!("registered evaluator was admitted above")
        };
        let retained_bytes = std::mem::size_of::<TimelineRegisteredTransitionPlan>()
            .checked_add(*retained_bytes)
            .and_then(|bytes| bytes.checked_add(parameter_bytes))
            .ok_or_else(|| transition_blocker_error(transition_id, "frame plan size overflow"))?;
        Ok(TimelineRegisteredTransitionPlan {
            evaluator: Arc::clone(evaluator),
            params,
            retained_bytes,
            sequence_time,
            frame_seed,
        })
    }

    /// Resolve a producer slot from this exact compiled Transition origin.
    /// Equal author IDs/revisions do not authorize another program's binding.
    /// Historical time selects animation and source mapping, never another
    /// active Transition. Source jobs and DSP remain with the original caller.
    pub fn transition_input_placement_at(
        &self,
        binding: &mondrian_effects::EffectProcessorNamedInputBinding,
        slot: u16,
        sequence_time: TimelineTime,
    ) -> Result<mondrian_core::timeline_data::TimelineClipExecutionRef> {
        let id = self.validate_transition_input_binding(binding)?;
        if slot >= 2 {
            return Err(transition_blocker_error(
                id,
                "Transition input slot is not left or right",
            ));
        }
        self.schedule().transition_input_placement_at(id, slot, sequence_time)
    }

    /// Attest this exact frozen named origin without projecting an endpoint
    /// clock. Source-recipe capture and the common lower-Track boundary need
    /// author identity, not an arbitrarily selected endpoint value.
    pub fn validate_transition_input_binding(
        &self,
        binding: &mondrian_effects::EffectProcessorNamedInputBinding,
    ) -> Result<VideoTransitionId> {
        let mondrian_effects::EffectProcessorOccurrenceId::VideoTransition(id) =
            binding.occurrence_id()
        else {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "compile_video_transition_input".into(),
                reason: "named input requires its original VideoTransition occurrence".into(),
            });
        };
        let evaluator = self.video_transition_evaluator(id)?;
        if !evaluator
            .binding()
            .named_inputs()
            .is_some_and(|expected| binding.shares_origin(expected))
        {
            return Err(transition_blocker_error(
                id,
                "input belongs to another compiled Transition origin or layout",
            ));
        }
        Ok(id)
    }

    /// Borrow the registered backend compiled from this exact schedule's frozen
    /// author allocation. Instances and frame execution remain on the caller's
    /// original Session/Control. Product preflight still requires the original
    /// Preview/Export named source owners to be implemented and qualified.
    pub fn video_transition_evaluator(
        &self,
        transition_id: VideoTransitionId,
    ) -> Result<&PreparedVideoTransitionEvaluator> {
        match self.transitions.get(&transition_id) {
            Some(PreparedVisualTransition::Registered { evaluator, .. }) => {
                evaluator
                    .check_runtime_availability()
                    .map_err(|error| transition_blocker_error(transition_id, error.to_string()))?;
                Ok(evaluator)
            }
            Some(PreparedVisualTransition::Blocked(reason)) => {
                Err(transition_blocker_error(transition_id, reason))
            }
            Some(PreparedVisualTransition::Ready) => Err(transition_blocker_error(
                transition_id,
                "built-in Transition does not use a registered evaluator",
            )),
            None => Err(transition_blocker_error(
                transition_id,
                "Transition is absent from this frozen visual program",
            )),
        }
    }

    /// Endpoint subplans may use a successfully compiled registered definition
    /// while the complete ordered consumer remains closed. This admission does
    /// not resolve pixels, create a native instance or invoke parameter callbacks.
    pub(crate) fn ensure_transition_input_definition_ready(
        &self,
        transition_id: VideoTransitionId,
    ) -> Result<()> {
        match self.transitions.get(&transition_id) {
            Some(PreparedVisualTransition::Ready) => Ok(()),
            Some(PreparedVisualTransition::Registered { .. }) => {
                self.video_transition_evaluator(transition_id).map(|_| ())
            }
            _ => self.ensure_transition_ready(transition_id),
        }
    }
}
