//! Freeze the exact historical states read by a time-expanded program.
//! The temporal planner keeps the full authored stack at every instant, even
//! when a particular tap consumes only a prefix of that stack.
use super::*;
use crate::simulation_history::{
    SimulationHistoryBudget, SimulationHistoryError, SimulationHistoryReader, SimulationOccurrence,
    SimulationSource,
};

impl PreparedTemporalValueProgram {
    fn live_at(&self, context: usize) -> impl Fn(EffectGraphNodeId) -> bool + '_ {
        move |node_id| {
            let value = TemporalValueAddress::Graph { context, node_id };
            // Every reachable value except the final output has at least one
            // incoming read. Reuse the planner's index instead of rebuilding it.
            self.root == value || self.remaining_uses.contains_key(&value)
        }
    }
}

impl PreparedEffectTemporalExecution {
    /// True only for pending simulation stages actually read by this program.
    pub fn needs_simulation_history(&self) -> bool {
        self.program
            .contexts()
            .iter()
            .enumerate()
            .any(|(i, context)| context.graph.needs_simulation_history_for(self.program.live_at(i)))
    }

    /// Exact source obligations of all live simulation stages, including
    /// sampled prefixes. Each source carries its own author time.
    pub fn simulation_sources(
        &self,
        occurrence: SimulationOccurrence,
    ) -> impl Iterator<Item = SimulationSource> + '_ {
        self.program.contexts().iter().enumerate().flat_map(move |(i, context)| {
            context.graph.simulation_sources_for(occurrence, self.program.live_at(i))
        })
    }

    /// Bind replay fields without re-evaluating author state, changing the
    /// source slots, or replacing the producer's domain and cancellation token.
    /// The root and sampled contexts are published together. Failed bindings
    /// retain no bytes against the caller's grant.
    pub fn bind_simulation_history<R: SimulationHistoryReader>(
        &self,
        occurrence: SimulationOccurrence,
        budget: &mut SimulationHistoryBudget,
        reader: &mut R,
    ) -> Result<Self, SimulationHistoryError<R::Error>> {
        use SimulationHistoryError::{Binding, Budget};
        // A frozen replay belongs to one invocation. Reject a second binding
        // even when all its consumers have already been resolved.
        if self.program.contexts().iter().enumerate().any(|(i, context)| {
            context.graph.has_bound_simulation_history_for(self.program.live_at(i))
        }) {
            return Err(Binding);
        }
        if !self.needs_simulation_history() {
            return Ok(self.clone());
        }
        let grant = budget.remaining();
        let mut local = SimulationHistoryBudget::new(grant);
        // Only the contexts and the program header are detached. All schedule,
        // read, liveness, and demand storage remains shared with the author.
        let bytes = std::mem::size_of_val(self.program.contexts())
            .checked_add(size_of::<PreparedTemporalValueProgram>())
            .and_then(|n| n.checked_add(4 * size_of::<usize>()))
            .ok_or(Budget)?;
        local.retain(bytes)?;
        // The planner visits the output first. Running backward through a
        // trail would otherwise replay from the origin for each earlier tap.
        // Reorder only the solves, never context indices or blend operations.
        let count = self.program.contexts().len();
        let temporary = count.checked_mul(size_of::<usize>()).ok_or(Budget)?;
        local.retain(temporary)?;
        let mut order = Vec::new();
        order.try_reserve_exact(count).map_err(|_| Budget)?;
        order.extend(0..count);
        order.sort_unstable_by_key(|&i| self.program.contexts[i].time);
        let mut result = self.clone();
        let program = Arc::make_mut(&mut result.program);
        let contexts = Arc::make_mut(&mut program.contexts);
        for i in order {
            let context = &mut contexts[i];
            let live = self.program.live_at(i);
            if !context.graph.needs_simulation_history_for(&live) {
                continue;
            }
            context.graph = context.graph.bind_simulation_history_for(
                occurrence,
                &mut local,
                reader,
                Some(context.time),
                live,
            )?;
        }
        program.fingerprint = fingerprint_program(
            &program.contexts,
            &program.ordered_values,
            &program.remaining_uses,
            &program.temporal_samples,
            program.root,
        );
        result.graph = program.contexts.first().ok_or(Binding)?.graph.clone();
        budget.retain(grant - local.remaining() - temporary)?;
        Ok(result)
    }
}
