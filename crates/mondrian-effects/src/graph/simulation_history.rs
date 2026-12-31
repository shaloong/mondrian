//! Bind all external simulation histories in execution order. A graph clone
//! and its checkpoint publications are one transaction. Readers never see
//! an incomplete state, even if a sibling consumer fails late.
use super::*;
use crate::{
    foam::history::{FlowHistory, FlowReplay},
    shatter::history::{FractureHistory, FractureReplay},
    simulation_history::{
        SimulationHistoryBudget, SimulationHistoryError, SimulationHistoryReader,
        SimulationOccurrence, SimulationSource,
    },
    wave_world::{
        history::{TerrainHistory, TerrainReplay},
        WaveWorldGrade,
    },
    MultiSourceEffect,
};

/// Limits replay to driving ports. Material ports remain current pictures.
struct Request {
    origin: TimelineTime,
    now: TimelineTime,
    ports: std::ops::Range<usize>,
}

enum Publication {
    Terrain(Box<crate::wave_world::history::Publication>),
    Foam(Box<crate::foam::history::Publication>),
}

impl Publication {
    fn publish(self) {
        match self {
            Self::Terrain(snapshot) => snapshot.publish(),
            Self::Foam(snapshot) => snapshot.publish(),
        }
    }
}

struct Update {
    effect: MultiSourceEffect,
    publication: Option<Publication>,
    held_bytes: usize,
}

enum Replay<'a> {
    Bound,
    Fracture(&'a crate::ShatterGrade, &'a FractureReplay),
    Terrain(&'a WaveWorldGrade, &'a TerrainReplay),
    Foam(&'a crate::FoamGrade, &'a FlowReplay),
}

impl<'a> Replay<'a> {
    fn from_effect(effect: &'a MultiSourceEffect) -> Option<Self> {
        match effect {
            MultiSourceEffect::Shatter(grade) => match &grade.fracture {
                FractureHistory::Current => None,
                FractureHistory::Pending(replay) => Some(Self::Fracture(grade, replay)),
                FractureHistory::Frozen { .. } => Some(Self::Bound),
            },
            MultiSourceEffect::WaveWorld(grade) => match &grade.history {
                TerrainHistory::Procedural => None,
                TerrainHistory::Pending(replay) => Some(Self::Terrain(grade, replay)),
                TerrainHistory::Bound(_) => Some(Self::Bound),
            },
            MultiSourceEffect::Foam(grade) => match &grade.history {
                FlowHistory::Procedural => None,
                FlowHistory::Pending(replay) => Some(Self::Foam(grade, replay)),
                FlowHistory::Bound(_) => Some(Self::Bound),
            },
            _ => None,
        }
    }

    fn request(&self) -> Option<Request> {
        match self {
            Self::Bound => None,
            Self::Fracture(grade, replay) => Some(Request {
                origin: replay.origin,
                now: replay.now,
                ports: usize::from(!grade.custom())..2,
            }),
            Self::Terrain(_, replay) => Some(Request {
                origin: replay.basin.origin,
                now: replay.now,
                ports: 0..1,
            }),
            Self::Foam(_, replay) => Some(Request {
                origin: replay.env.origin,
                now: replay.now,
                ports: 2..3,
            }),
        }
    }

    fn bind<R: SimulationHistoryReader>(
        &self,
        source: impl Fn(usize) -> Option<SimulationSource>,
        reader: &mut R,
        available_bytes: usize,
    ) -> Result<Update, SimulationHistoryError<R::Error>> {
        use SimulationHistoryError::{Binding, Budget};
        match self {
            Self::Bound => Err(Binding),
            Self::Fracture(grade, replay) => {
                let resolved =
                    replay.bind(grade, [source(0), source(1)], reader, available_bytes)?;
                let held_bytes = resolved.retained_bytes();
                Ok(Update {
                    effect: MultiSourceEffect::Shatter(Arc::new(resolved)),
                    publication: None,
                    held_bytes,
                })
            }
            Self::Terrain(grade, replay) => {
                let grant = available_bytes.checked_sub(replay.workspace()).ok_or(Budget)?;
                let (resolved, publication) =
                    replay.bind(grade, source(0).ok_or(Binding)?, reader, grant)?;
                let held_bytes = resolved
                    .retained_bytes()
                    .saturating_add(publication.as_ref().map_or(0, |_| replay.snapshot_bytes()));
                Ok(Update {
                    effect: MultiSourceEffect::WaveWorld(Arc::new(resolved)),
                    publication: publication.map(|p| Publication::Terrain(Box::new(p))),
                    held_bytes,
                })
            }
            Self::Foam(grade, replay) => {
                let (resolved, publication) =
                    replay.bind(grade, source(2).ok_or(Binding)?, reader, available_bytes)?;
                let held_bytes = resolved
                    .retained_bytes()
                    .saturating_add(publication.as_ref().map_or(0, |p| p.bytes()));
                Ok(Update {
                    effect: MultiSourceEffect::Foam(Arc::new(resolved)),
                    publication: publication.map(|p| Publication::Foam(Box::new(p))),
                    held_bytes,
                })
            }
        }
    }
}

struct Consumer<'a> {
    id: EffectGraphNodeId,
    effect: &'a MultiSourceEffect,
    ports: &'a [Option<EffectGraphNodeId>],
    replay: Replay<'a>,
}

impl CompiledEffectGraph {
    fn simulation_consumers(&self) -> impl Iterator<Item = Consumer<'_>> {
        self.schedule.ordered_nodes.iter().filter_map(|&id| {
            let EffectGraphNodeKind::MultiSource { effect, sources, .. } =
                &self.graph.node(id)?.kind
            else {
                return None;
            };
            Some(Consumer {
                id,
                effect,
                ports: sources,
                replay: Replay::from_effect(effect)?,
            })
        })
    }

    /// True only before host binding and only for reachable dynamic stages.
    pub fn needs_simulation_history(&self) -> bool {
        self.needs_simulation_history_for(|_| true)
    }

    pub(crate) fn needs_simulation_history_for(
        &self,
        live: impl Fn(EffectGraphNodeId) -> bool,
    ) -> bool {
        self.simulation_consumers().any(|c| live(c.id) && c.replay.request().is_some())
    }

    pub(crate) fn has_bound_simulation_history_for(
        &self,
        live: impl Fn(EffectGraphNodeId) -> bool,
    ) -> bool {
        self.simulation_consumers()
            .any(|c| live(c.id) && matches!(c.replay, Replay::Bound))
    }

    fn simulation_source(
        &self,
        consumer: &Consumer<'_>,
        port: usize,
        occurrence: SimulationOccurrence,
    ) -> Option<SimulationSource> {
        let request = consumer.replay.request()?;
        if !request.ports.contains(&port) {
            return None;
        }
        let source = consumer.ports.get(port).copied().flatten()?;
        let stage =
            self.stage_bindings.iter().find(|s| s.emitted_nodes().contains(&consumer.id))?;
        let binding = stage.auxiliary_sources().iter().find(|p| p.producer() == source)?;
        Some(SimulationSource {
            occurrence,
            stage_index: stage.stage_index(),
            stage_origin: stage.origin(),
            effect_id: binding.effect_id(),
            slot: binding.slot(),
            reference: binding.reference(),
            origin: request.origin,
            now: request.now,
        })
    }

    /// Enumerate pending historical sources with exact ownership. Current-only
    /// pictures in the same stage do not require historical reader support.
    pub fn simulation_sources(
        &self,
        occurrence: SimulationOccurrence,
    ) -> impl Iterator<Item = SimulationSource> + '_ {
        self.simulation_sources_for(occurrence, |_| true)
    }

    pub(crate) fn simulation_sources_for<'a>(
        &'a self,
        occurrence: SimulationOccurrence,
        live: impl Fn(EffectGraphNodeId) -> bool + 'a,
    ) -> impl Iterator<Item = SimulationSource> + 'a {
        self.simulation_consumers()
            .filter(move |c| live(c.id))
            .flat_map(move |consumer| {
                consumer
                    .replay
                    .request()
                    .into_iter()
                    .flat_map(|r| r.ports)
                    .filter_map(move |port| self.simulation_source(&consumer, port, occurrence))
            })
    }

    /// Validate a request against frozen graph evidence, including origin and
    /// the invocation clock. Authoring source keys alone cannot prove a time.
    pub fn owns_simulation_source(&self, source: &SimulationSource) -> bool {
        self.simulation_sources(source.occurrence).any(|candidate| candidate == *source)
    }

    /// Freeze the exact historical state *before* planning either backend.
    /// The grant excludes the original graph, resident inputs and sibling roots.
    /// Only an immutable source graph may be bound. Reusing a previous result
    /// under a different root must never silently substitute that root's field.
    pub fn bind_simulation_history<R: SimulationHistoryReader>(
        self: &Arc<Self>,
        occurrence: SimulationOccurrence,
        budget: &mut SimulationHistoryBudget,
        reader: &mut R,
    ) -> Result<Arc<Self>, SimulationHistoryError<R::Error>> {
        self.bind_simulation_history_for(occurrence, budget, reader, None, |_| true)
    }

    pub(crate) fn bind_simulation_history_for<R: SimulationHistoryReader>(
        self: &Arc<Self>,
        occurrence: SimulationOccurrence,
        budget: &mut SimulationHistoryBudget,
        reader: &mut R,
        exact_time: Option<TimelineTime>,
        live: impl Fn(EffectGraphNodeId) -> bool,
    ) -> Result<Arc<Self>, SimulationHistoryError<R::Error>> {
        use SimulationHistoryError::{Binding, Budget};
        let live = &live;
        let consumers = || self.simulation_consumers().filter(move |c| live(c.id));
        let count = consumers().count();
        if count == 0 {
            return Ok(self.clone());
        }
        // Reserve the transaction itself before calling into the host. The
        // private graph can be discarded on any error, so only unpublished
        // snapshots need a side list, not another copy of all effects.
        let publication_bytes = count.checked_mul(size_of::<Publication>()).ok_or(Budget)?;
        let available_bytes = budget.remaining().checked_sub(publication_bytes).ok_or(Budget)?;
        let mut held = consumers().fold(self.retained_bytes_estimate(), |total, c| {
            total.saturating_sub(render_op_retained_bytes_estimate(&c.effect.render_op()))
        });
        if held > available_bytes {
            return Err(Budget);
        }
        let mut publications = Vec::new();
        publications.try_reserve_exact(count).map_err(|_| Budget)?;
        let mut graph = self.graph.clone();
        for consumer in consumers() {
            if let Some(time) = exact_time {
                // A static graph repeated at another tap cannot prove that
                // its replay controls were evaluated on that tap's clock.
                if consumer.replay.request().is_none_or(|r| r.now != time) {
                    return Err(Binding);
                }
            }
            let grant = available_bytes.checked_sub(held).ok_or(Budget)?;
            let update = consumer.replay.bind(
                |port| self.simulation_source(&consumer, port, occurrence),
                reader,
                grant,
            );
            reader.finish_replay();
            let update = update?;
            held = held
                .checked_add(update.held_bytes)
                .filter(|v| *v <= available_bytes)
                .ok_or(Budget)?;
            let node = graph.nodes.iter_mut().find(|node| node.id == consumer.id).ok_or(Binding)?;
            let EffectGraphNodeKind::MultiSource { effect, .. } = &mut node.kind else {
                return Err(Binding);
            };
            *effect = update.effect;
            if let Some(snapshot) = update.publication {
                publications.push(snapshot);
            }
        }
        let graph = self.with_bound_graph(graph);
        budget.retain(graph.retained_bytes_estimate())?;
        for snapshot in publications {
            snapshot.publish();
        }
        Ok(graph)
    }
}
