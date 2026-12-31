//! Resolve stage-scoped simulation histories without changing slot addresses
//! or mutating the author graph shared by multiple frame occurrences.
use super::*;
use crate::{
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

type TerrainConsumer<'a> = (
    EffectGraphNodeId,
    &'a WaveWorldGrade,
    &'a [Option<EffectGraphNodeId>],
);

impl CompiledEffectGraph {
    fn terrain_consumers(&self) -> impl Iterator<Item = TerrainConsumer<'_>> {
        self.schedule.ordered_nodes.iter().filter_map(|id| {
            let EffectGraphNodeKind::MultiSource {
                effect: MultiSourceEffect::WaveWorld(grade),
                sources,
                ..
            } = &self.graph.node(*id)?.kind
            else {
                return None;
            };
            (!matches!(grade.history, TerrainHistory::Procedural)).then_some((
                *id,
                grade.as_ref(),
                sources.as_ref(),
            ))
        })
    }

    /// True only before host binding and only for reachable dynamic stages.
    pub fn needs_simulation_history(&self) -> bool {
        self.terrain_consumers()
            .any(|(_, grade, _)| matches!(grade.history, TerrainHistory::Pending(_)))
    }

    fn simulation_source(
        &self,
        id: EffectGraphNodeId,
        source: EffectGraphNodeId,
        occurrence: SimulationOccurrence,
        replay: &TerrainReplay,
    ) -> Option<SimulationSource> {
        let stage = self.stage_bindings.iter().find(|s| s.emitted_nodes().contains(&id))?;
        let binding = stage.auxiliary_sources().iter().find(|p| p.producer() == source)?;
        Some(SimulationSource {
            occurrence,
            stage_index: stage.stage_index(),
            stage_origin: stage.origin(),
            effect_id: binding.effect_id(),
            slot: binding.slot(),
            reference: binding.reference(),
            origin: replay.basin.origin,
            now: replay.now,
        })
    }

    /// Validate a request against frozen graph evidence, including origin and
    /// the invocation clock. Authoring source keys alone cannot prove a time.
    pub fn owns_simulation_source(&self, source: &SimulationSource) -> bool {
        self.terrain_consumers().any(|(id, grade, ports)| {
            let (TerrainHistory::Pending(replay), [Some(port)]) = (&grade.history, ports) else {
                return false;
            };
            self.simulation_source(id, *port, source.occurrence, replay).as_ref() == Some(source)
        })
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
        use SimulationHistoryError::{Binding, Budget};
        let mut updates = Vec::new();
        let available_bytes = budget.remaining();
        if self.terrain_consumers().next().is_none() {
            return Ok(self.clone());
        }
        // The authoring model and its checkpoint bank stay in the original
        // graph. Charge the cloned graph metadata and other retained grades,
        // plus each replacement surface and any unpublished snapshots.
        let mut held = self
            .terrain_consumers()
            .fold(self.retained_bytes_estimate(), |total, (_, grade, _)| {
                total.saturating_sub(grade.retained_bytes())
            });
        for (id, grade, sources) in self.terrain_consumers() {
            let TerrainHistory::Pending(replay) = &grade.history else {
                return Err(Binding);
            };
            let [Some(map)] = sources else {
                return Err(Binding);
            };
            let source = self.simulation_source(id, *map, occurrence, replay).ok_or(Binding)?;
            let grant = available_bytes
                .checked_sub(held)
                .and_then(|v| v.checked_sub(replay.workspace()))
                .ok_or(Budget)?;
            let (resolved, publication) = replay.bind(grade, source, reader, grant)?;
            let retained = resolved.retained_bytes()
                + publication.as_ref().map_or(0, |_| replay.snapshot_bytes());
            held = held.checked_add(retained).filter(|v| *v <= available_bytes).ok_or(Budget)?;
            updates.try_reserve(1).map_err(|_| Budget)?;
            updates.push((id, Arc::new(resolved), publication));
        }
        let mut graph = self.graph.clone();
        for (id, resolved, _) in &updates {
            let node = graph.nodes.iter_mut().find(|node| node.id == *id).ok_or(Binding)?;
            let EffectGraphNodeKind::MultiSource {
                effect: MultiSourceEffect::WaveWorld(grade),
                ..
            } = &mut node.kind
            else {
                return Err(Binding);
            };
            *grade = Arc::clone(resolved);
        }
        let graph = self.with_bound_graph(graph);
        budget.retain(graph.retained_bytes_estimate())?;
        // Earlier stages do not become warm when a later stage fails.
        for (_, _, snapshot) in updates {
            if let Some(snapshot) = snapshot {
                snapshot.publish();
            }
        }
        Ok(graph)
    }
}
