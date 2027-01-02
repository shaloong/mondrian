//! Simulation-time maps are reduced to one first-contact record per tile.
//! No source raster or reference to a reader survives this binding.
use super::*;
use crate::picture_sampling::{affine, sample};
use crate::simulation_history::{
    SimulationHistoryError, SimulationHistoryReader, SimulationRevision, SimulationSample,
    SimulationSource,
};
use mondrian_core::TimelineTime;

type Evidence = [Option<(SimulationSource, Option<SimulationRevision>)>; 2];

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum FractureHistory {
    Current,
    Pending(Arc<FractureReplay>),
    Frozen {
        releases: Arc<Vec<Event>>,
        evidence: Arc<Evidence>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Step {
    pub time: TimelineTime,
    pub packet: Event,
    pub mapping: [f32; 4],
    pub fixed_white: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FractureReplay {
    pub origin: TimelineTime,
    pub now: TimelineTime,
    pub extent: EffectFrameExtent,
    pub aspect: f32,
    pub gradient: bool,
    pub steps: Vec<Step>,
}

fn hash_values(values: impl IntoIterator<Item = f32>, state: &mut impl Hasher) {
    for v in values {
        if v == 0. { 0 } else { v.to_bits() }.hash(state);
    }
}

impl FractureHistory {
    pub(super) fn retained_bytes(&self) -> usize {
        match self {
            Self::Current => 0,
            Self::Pending(replay) => {
                size_of::<FractureReplay>()
                    + replay.steps.capacity() * size_of::<Step>()
                    + size_of::<[usize; 2]>()
            }
            Self::Frozen { releases, .. } => {
                size_of::<Evidence>()
                    + size_of::<Vec<Event>>()
                    + releases.capacity() * size_of::<Event>()
                    + size_of::<[usize; 4]>()
            }
        }
    }
    pub(super) fn hash_state(&self, state: &mut impl Hasher) {
        match self {
            Self::Current => {}
            Self::Pending(replay) => {
                1u8.hash(state);
                (
                    replay.origin,
                    replay.now,
                    replay.extent,
                    replay.aspect.to_bits(),
                    replay.gradient,
                    replay.steps.len(),
                )
                    .hash(state);
                for step in &replay.steps {
                    (step.time, step.fixed_white).hash(state);
                    hash_values(step.packet.into_iter().flatten().chain(step.mapping), state);
                }
            }
            Self::Frozen { releases, evidence } => {
                2u8.hash(state);
                evidence.hash(state);
                releases.len().hash(state);
                hash_values(releases.iter().flatten().flatten().copied(), state);
            }
        }
    }
}

impl ShatterGrade {
    pub(crate) fn pack_replay(
        &self,
        impacts: &[Impact],
        steps: &mut [Step],
    ) -> Result<(), ShatterError> {
        // The partition cells are shared. Reuse validated drag and force packet
        // generation exactly as on the current-picture path.
        let compiled = Self::new(self.partition.clone(), self.settings, impacts)?;
        for (step, packet) in steps.iter_mut().zip(compiled.events) {
            step.packet = packet;
        }
        Ok(())
    }
}

impl FractureReplay {
    fn workspace(&self, grade: &ShatterGrade) -> usize {
        let n = grade.tiles().len();
        // The working release packet becomes the result. Connectivity is
        // temporary and a single borrowed source is charged to the host.
        let groups = if grade.custom() {
            n * size_of::<solids::Group>()
        } else {
            0
        };
        grade
            .retained_bytes()
            .saturating_sub(grade.fracture.retained_bytes())
            .saturating_add(n * size_of::<Event>())
            .saturating_add(
                size_of::<Evidence>() + size_of::<Vec<Event>>() + size_of::<[usize; 6]>(),
            )
            .saturating_add(groups)
    }

    pub(crate) fn bind<R: SimulationHistoryReader>(
        &self,
        grade: &ShatterGrade,
        sources: [Option<SimulationSource>; 2],
        reader: &mut R,
        available_bytes: usize,
    ) -> Result<ShatterGrade, SimulationHistoryError<R::Error>> {
        use SimulationHistoryError::{Binding, Budget, Source};
        if grade.custom() != sources[0].is_some() || self.gradient != sources[1].is_some() {
            return Err(Binding);
        }
        let first = sources[0].or(sources[1]).ok_or(Binding)?;
        let check = |r: &mut R, time| {
            r.check().map_err(|error| Source { source_key: Box::new(first), time, error })
        };
        check(reader, self.now)?;
        let available_bytes = available_bytes.checked_sub(self.workspace(grade)).ok_or(Budget)?;
        let mut evidence = [None; 2];
        for (slot, source) in evidence.iter_mut().zip(sources) {
            if let Some(source) = source {
                let token = reader.revision(source).map_err(|error| Source {
                    source_key: Box::new(source),
                    time: self.now,
                    error,
                })?;
                *slot = Some((source, token));
            }
        }
        let mut releases = scene::reserve::<Event>(grade.tiles().len()).map_err(|_| Budget)?;
        releases.resize(grade.tiles().len(), [[0.; 4]; 4]);
        let mut attached = releases.len();
        let weights = Vec3::from_array(grade.settings.luminance);
        for (index, step) in self.steps.iter().enumerate() {
            check(reader, step.time)?;
            let request = |source| SimulationSample {
                source,
                time: step.time,
                field_extent: self.extent,
                available_bytes,
            };
            let groups = if let Some(source) = sources[0] {
                let frame = request(source).read(reader)?;
                solids::components_for(grade, frame, step.mapping, &releases, &mut || {
                    Ok::<_, EffectFloatFrameError>(())
                })
                .map_err(|_| Budget)?
            } else {
                Vec::new()
            };
            check(reader, step.time)?;
            let gradient = sources[1].map(|source| request(source).read(reader)).transpose()?;
            for i in 0..releases.len() {
                if releases[i][0][3] != 0. {
                    continue;
                }
                let (uv, id, pinned, hidden) = solids::piece(grade, i, &groups, step.fixed_white);
                // Union roots are always the lowest cell number. Every
                // member inherits that root's impulse, age and rotation seed.
                if i == id as usize {
                    let luma = gradient.map(|g| {
                        sample(g.frame, affine(g.transform, uv), false)
                            .truncate()
                            .dot(weights)
                            .clamp(0., 1.)
                    });
                    let impulse = if pinned {
                        None
                    } else {
                        solids::impact(&step.packet, uv, self.aspect, luma)
                    };
                    // Impact layout shared with the device. The release flag
                    // is independent of velocity: two impulses may cancel.
                    releases[i] = [
                        impulse.map_or([0.; 4], |v| v.extend(1.).to_array()),
                        [uv.x, uv.y, id as f32, 0.],
                        [index as f32, 0., 0., 0.],
                        step.packet[3],
                    ];
                } else {
                    releases[i] = releases[id as usize];
                }
                releases[i][1][3] = hidden as f32;
                if releases[i][0][3] != 0. {
                    attached -= 1;
                }
            }
            if attached == 0 {
                break;
            }
        }
        check(reader, self.now)?;
        let mut result = grade.clone();
        result.fracture = FractureHistory::Frozen {
            releases: Arc::new(releases),
            evidence: Arc::new(evidence),
        };
        Ok(result)
    }
}
