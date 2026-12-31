//! Clip-owned image connections; EffectNode continues to own identity/parameters.
use crate::{Clip, Sequence, Track};
use mondrian_core::{
    AuthoringFootprint, AuthoringFootprintCollector, AuthoringFootprintError, AuthoringList,
    ClipId, EffectId, MondrianError,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// The shared image executor addresses connected inputs with u16 slots.
/// A concrete provider may admit a smaller layout under its resource contract.
pub const MAX_EFFECT_IMAGE_INPUTS: usize = u16::MAX as usize;

/// Image identity, independent of a plugin's port declaration or frame availability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EffectImageInputSource {
    /// This occurrence's original entering image before the selected Effect.
    Upstream,
    /// Another picture Clip in the same Sequence, after its image program and
    /// before placement transform/opacity/blending. Track/Clip contribution
    /// visibility does not select this image. The original source mapper and
    /// image program own retime, color, effects, masks and grades.
    ///
    /// Requested owner author time maps through Sequence time to this Clip;
    /// no second mutable time offset or source map is persisted here. Nominal
    /// placement bounds do not decide hidden-source availability.
    ClipImage { clip_id: ClipId },
}

/// One explicit connected port; omitted ports are disconnected, not absent images.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectImageInput {
    /// Exact definition port identity, never a presentation label or port index.
    pub port: String,
    pub source: EffectImageInputSource,
}

/// Per-occurrence topology owned by its real Clip. Absence of this row keeps
/// a definition's existing fixed-input contract; a present empty row explicitly
/// selects zero connected ports. Native required/optional admission still belongs
/// to the definition compiler, which must consume this row before execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectImageInputConnections {
    pub effect_id: EffectId,
    pub inputs: AuthoringList<EffectImageInput>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EffectImageInputError {
    #[error("Clip {clip_id} image connections reference missing Effect {effect_id}")]
    MissingEffect {
        clip_id: ClipId,
        effect_id: EffectId,
    },
    #[error("Vector geometry Effect {effect_id} cannot consume a raster image")]
    GeometryOnly { effect_id: EffectId },
    #[error("Clip {clip_id} repeats image connections for Effect {effect_id}")]
    DuplicateEffect {
        clip_id: ClipId,
        effect_id: EffectId,
    },
    #[error("Effect {effect_id} image port count {count} exceeds {MAX_EFFECT_IMAGE_INPUTS}")]
    TooManyInputs { effect_id: EffectId, count: usize },
    #[error("Effect {effect_id} has an empty or NUL-containing image port")]
    InvalidPort { effect_id: EffectId },
    #[error("Effect {effect_id} repeats image port {port}")]
    DuplicatePort { effect_id: EffectId, port: String },
    #[error("Audio Clip {clip_id} cannot own image connections")]
    AudioOwner { clip_id: ClipId },
    #[error("Clip {owner} image input references missing picture Clip {source_clip}")]
    MissingSource { owner: ClipId, source_clip: ClipId },
    #[error("Clip {source_clip} has no independent picture source for Clip {owner}")]
    NonPictureSource { owner: ClipId, source_clip: ClipId },
    #[error("Clip image source cycle closes from {owner} to {source_clip}")]
    Cycle { owner: ClipId, source_clip: ClipId },
    #[error("Image source identity {clip_id} occurs more than once")]
    DuplicateClip { clip_id: ClipId },
}

impl From<EffectImageInputError> for MondrianError {
    fn from(error: EffectImageInputError) -> Self {
        Self::WorkflowStepFailed {
            step_id: "effect_image_inputs".into(),
            reason: error.to_string(),
        }
    }
}

impl EffectImageInputConnections {
    fn validate_ports(&self) -> Result<(), EffectImageInputError> {
        if self.inputs.len() > MAX_EFFECT_IMAGE_INPUTS {
            return Err(EffectImageInputError::TooManyInputs {
                effect_id: self.effect_id,
                count: self.inputs.len(),
            });
        }
        let mut ports = HashSet::with_capacity(self.inputs.len());
        for input in &self.inputs {
            if input.port.is_empty() || input.port.contains('\0') {
                return Err(EffectImageInputError::InvalidPort { effect_id: self.effect_id });
            }
            if !ports.insert(&input.port) {
                return Err(EffectImageInputError::DuplicatePort {
                    effect_id: self.effect_id,
                    port: input.port.clone(),
                });
            }
        }
        Ok(())
    }
}

impl Clip {
    pub fn image_inputs_for_effect(&self, effect_id: EffectId) -> Option<&[EffectImageInput]> {
        self.effect_image_inputs
            .iter()
            .find(|row| row.effect_id == effect_id)
            .map(|row| row.inputs.as_slice())
    }

    /// Edit a draft's port layout atomically. The enclosing Sequence transaction
    /// must additionally validate strong source references and acyclicity.
    pub fn set_effect_image_inputs(
        &mut self,
        effect_id: EffectId,
        inputs: Option<Vec<EffectImageInput>>,
    ) -> Result<(), EffectImageInputError> {
        let effect = self
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .ok_or(EffectImageInputError::MissingEffect { clip_id: self.id, effect_id })?;
        if inputs.is_some() && effect.effect_type.requires_title_geometry() {
            return Err(EffectImageInputError::GeometryOnly { effect_id });
        }
        let row =
            inputs.map(|inputs| EffectImageInputConnections { effect_id, inputs: inputs.into() });
        if let Some(row) = &row {
            row.validate_ports()?;
        }
        let index = self.effect_image_inputs.iter().position(|row| row.effect_id == effect_id);
        match (index, row) {
            (Some(index), Some(row)) => self.effect_image_inputs[index] = row,
            (None, Some(row)) => self.effect_image_inputs.push(row),
            (Some(index), None) => {
                self.effect_image_inputs.remove(index);
            }
            (None, None) => {}
        }
        Ok(())
    }

    /// Remap the copied subset only. References outside that subset retain their
    /// identity and must still resolve in the destination Sequence.
    pub fn remap_effect_image_source_clips(&mut self, ids: &HashMap<ClipId, ClipId>) {
        if self.effect_image_inputs.is_empty() {
            return;
        }
        for row in &mut self.effect_image_inputs {
            for input in &mut row.inputs {
                if let EffectImageInputSource::ClipImage { clip_id } = &mut input.source
                    && let Some(replacement) = ids.get(clip_id)
                {
                    *clip_id = *replacement;
                }
            }
        }
    }

    fn validate_image_connections(&self) -> Result<(), EffectImageInputError> {
        if self.effect_image_inputs.is_empty() {
            return Ok(());
        }
        let effects = self.effects.iter().map(|effect| effect.id).collect::<HashSet<_>>();
        let mut owners = HashSet::with_capacity(self.effect_image_inputs.len());
        for row in &self.effect_image_inputs {
            if !effects.contains(&row.effect_id) {
                return Err(EffectImageInputError::MissingEffect {
                    clip_id: self.id,
                    effect_id: row.effect_id,
                });
            }
            if !owners.insert(row.effect_id) {
                return Err(EffectImageInputError::DuplicateEffect {
                    clip_id: self.id,
                    effect_id: row.effect_id,
                });
            }
            row.validate_ports()?;
        }
        Ok(())
    }
}

impl Sequence {
    /// Current Sequence pictures which can feed the owner without adding an image
    /// dependency cycle. Visibility and timing do not change source identity.
    pub fn effect_image_source_candidates(
        &self,
        owner: ClipId,
    ) -> impl Iterator<Item = (&Track, &Clip)> {
        let mut consumers = HashMap::<ClipId, Vec<ClipId>>::new();
        for clip in self.video_tracks.iter().flat_map(|track| &track.clips) {
            for input in clip.effect_image_inputs.iter().flat_map(|row| &row.inputs) {
                if let EffectImageInputSource::ClipImage { clip_id } = input.source {
                    consumers.entry(clip_id).or_default().push(clip.id);
                }
            }
        }
        let mut excluded = HashSet::from([owner]);
        let mut frontier = vec![owner];
        while let Some(source) = frontier.pop() {
            if let Some(dependents) = consumers.get(&source) {
                frontier.extend(dependents.iter().copied().filter(|clip| excluded.insert(*clip)));
            }
        }
        self.video_tracks
            .iter()
            .flat_map(|track| track.clips.iter().map(move |clip| (track, clip)))
            .filter(move |(_, clip)| !clip.is_adjustment_layer() && !excluded.contains(&clip.id))
    }

    /// Validate all saved connections, including disabled occurrences. Enabling
    /// one later must not expose a latent dangling reference or source cycle.
    pub fn validate_effect_image_inputs(&self) -> Result<(), EffectImageInputError> {
        let mut ids = HashSet::new();
        let mut pictures = HashMap::new();
        for track in self.video_tracks.iter().chain(&self.audio_tracks) {
            for clip in &track.clips {
                if !ids.insert(clip.id) {
                    return Err(EffectImageInputError::DuplicateClip { clip_id: clip.id });
                }
            }
        }
        for track in &self.audio_tracks {
            for clip in &track.clips {
                if !clip.effect_image_inputs.is_empty() {
                    return Err(EffectImageInputError::AudioOwner { clip_id: clip.id });
                }
            }
        }
        for clip in self.video_tracks.iter().flat_map(|track| &track.clips) {
            clip.validate_image_connections()?;
            pictures.insert(clip.id, clip);
        }
        let mut edges = HashMap::<ClipId, Vec<ClipId>>::new();
        for clip in pictures.values() {
            for row in &clip.effect_image_inputs {
                for input in &row.inputs {
                    let EffectImageInputSource::ClipImage { clip_id } = input.source else {
                        continue;
                    };
                    let source =
                        pictures.get(&clip_id).ok_or(EffectImageInputError::MissingSource {
                            owner: clip.id,
                            source_clip: clip_id,
                        })?;
                    if source.is_adjustment_layer() {
                        return Err(EffectImageInputError::NonPictureSource {
                            owner: clip.id,
                            source_clip: clip_id,
                        });
                    }
                    edges.entry(clip.id).or_default().push(clip_id);
                }
            }
        }
        // Iterative DFS: input size may be large and must not consume the Rust
        // call stack. A gray target identifies an actual closing cycle edge.
        let mut states = HashMap::<ClipId, u8>::new();
        let mut stack = Vec::new();
        for &root in pictures.keys() {
            if states.get(&root).copied().unwrap_or(0) != 0 {
                continue;
            }
            states.insert(root, 1);
            stack.push((root, 0));
            while let Some((owner, next)) = stack.last_mut() {
                let targets = edges.get(owner).map(Vec::as_slice).unwrap_or_default();
                if *next == targets.len() {
                    states.insert(*owner, 2);
                    stack.pop();
                    continue;
                }
                let source = targets[*next];
                *next += 1;
                match states.get(&source).copied().unwrap_or(0) {
                    1 => {
                        return Err(EffectImageInputError::Cycle {
                            owner: *owner,
                            source_clip: source,
                        })
                    }
                    2 => {}
                    _ => {
                        states.insert(source, 1);
                        stack.push((source, 0));
                    }
                }
            }
        }
        Ok(())
    }
}

impl AuthoringFootprint for EffectImageInputConnections {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        collector.collect(&self.inputs)
    }
}

impl AuthoringFootprint for EffectImageInput {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        collector.collect(&self.port)
    }
}

#[cfg(test)]
mod tests;
