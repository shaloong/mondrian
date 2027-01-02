//! Shared execution driver for one prepared visual frame closure.
//!
//! [`crate::PreparedVisualFrameClosure`] freezes recursive Timeline semantics,
//! but consumers must still materialize its nodes. This Module owns the one
//! deterministic child-before-parent walk and proves that every Adapter sees
//! only outputs belonging to the exact immutable closure. Preview and Export
//! provide pixels and product-specific failure behavior through
//! [`PreparedVisualExecutionAdapter`]; they do not implement another nested
//! traversal.

use crate::{
    PreparedAuxiliaryVisualSource, PreparedVisualAuxiliaryKey, PreparedVisualFrameClosure,
    PreparedVisualFrameNode, PreparedVisualFrameNodeId, PreparedVisualNestedBinding,
    PreparedVisualNestedSample,
};
use mondrian_core::timeline_data::TimelineClipExecutionRef;
use std::fmt;

/// Consumer Adapter invoked exactly once for every reachable prepared node.
///
/// Calls are deterministic and child-before-parent. `inputs` exposes only
/// already-materialized direct children and the exact inbound binding. The
/// Adapter remains responsible for decode, generated pixels, compositing,
/// Preview pending state, presentation, encoding, and publication.
pub trait PreparedVisualExecutionAdapter<T> {
    /// Materialized value retained for a parent or returned for the root.
    type Output;
    /// Consumer-owned execution failure.
    type Error;

    /// Materialize one prepared Sequence or standalone Clip occurrence.
    fn materialize_node(
        &mut self,
        inputs: PreparedVisualExecutionNodeInputs<'_, T, Self::Output>,
    ) -> Result<Self::Output, Self::Error>;
}

/// Immutable inputs for one Adapter call.
pub struct PreparedVisualExecutionNodeInputs<'a, T, O> {
    closure: &'a PreparedVisualFrameClosure<T>,
    node: &'a PreparedVisualFrameNode<T>,
    inbound: Option<InboundBinding<'a>>,
    outputs: &'a [Option<O>],
}

impl<'a, T, O> PreparedVisualExecutionNodeInputs<'a, T, O> {
    /// Owning immutable recursive closure.
    pub const fn closure(&self) -> &'a PreparedVisualFrameClosure<T> {
        self.closure
    }

    /// Exact node being materialized.
    pub const fn node(&self) -> &'a PreparedVisualFrameNode<T> {
        self.node
    }

    /// Whether this node is the closure root.
    pub fn is_root(&self) -> bool {
        self.node.id() == self.closure.root()
    }

    /// Outputs that coexist with this node's materialization.
    pub fn retained_outputs(&self) -> impl Iterator<Item = &'a O> + '_ {
        self.outputs.iter().filter_map(Option::as_ref)
    }

    /// Exact inbound ordinary or temporal nested binding.
    pub const fn inbound_binding(&self) -> Option<&'a PreparedVisualNestedBinding> {
        match self.inbound {
            Some(InboundBinding::Nested(binding)) => Some(binding),
            Some(InboundBinding::Auxiliary { .. }) | None => None,
        }
    }

    /// Exact inbound auxiliary consumer in its parent node.
    pub const fn inbound_auxiliary(
        &self,
    ) -> Option<(PreparedVisualFrameNodeId, &'a PreparedVisualAuxiliaryKey)> {
        match self.inbound {
            Some(InboundBinding::Auxiliary { parent, key }) => Some((parent, key)),
            Some(InboundBinding::Nested(_)) | None => None,
        }
    }

    /// Already-materialized output for one exact direct child.
    pub fn child_output(&self, child: PreparedVisualFrameNodeId) -> Option<&O> {
        if !self.node.bindings().iter().any(|binding| binding.child() == child) {
            return None;
        }
        self.outputs.get(child.index()).and_then(Option::as_ref)
    }

    /// Resolve and read one current or temporal nested child in a single
    /// closure-authoritative operation.
    pub fn nested_output(
        &self,
        placement: TimelineClipExecutionRef,
        sample: PreparedVisualNestedSample,
    ) -> Option<&O> {
        self.node
            .nested_child(placement, sample)
            .and_then(|child| self.child_output(child))
    }

    /// Resolve the materialized output of one exact visual source slot.
    pub fn auxiliary_output(&self, key: PreparedVisualAuxiliaryKey) -> Option<&O> {
        self.node
            .auxiliary_visual_sources()
            .iter()
            .find_map(|(candidate, source)| match source {
                PreparedAuxiliaryVisualSource::Child { child, .. } if *candidate == key => {
                    self.outputs.get(child.index()).and_then(Option::as_ref)
                }
                _ => None,
            })
    }
}

#[derive(Clone, Copy)]
enum InboundBinding<'a> {
    Nested(&'a PreparedVisualNestedBinding),
    Auxiliary {
        parent: PreparedVisualFrameNodeId,
        key: &'a PreparedVisualAuxiliaryKey,
    },
}

/// Execute every reachable node through one consumer Adapter.
///
/// The driver validates the closure as a rooted tree, derives one stable
/// post-order without recursion, and retains child outputs until their parent
/// has run. This matches the closure's conservative active-byte admission and
/// avoids consumer-owned recursive materialization stacks.
pub fn execute_prepared_visual_closure<T, A>(
    closure: &PreparedVisualFrameClosure<T>,
    adapter: &mut A,
) -> Result<A::Output, PreparedVisualExecutionError<A::Error>>
where
    A: PreparedVisualExecutionAdapter<T>,
{
    // Validate the entire closure before any child DSP. An omitted producer
    // binding must never turn a stripped temporal graph into a silent bypass.
    for node in closure.nodes() {
        if node.evaluation().has_unbound_temporal_sources() {
            return Err(PreparedVisualExecutionError::Structure(
                PreparedVisualExecutionStructureError::UnboundTemporalSource { node: node.id() },
            ));
        }
        if let Some((key, _)) = node
            .auxiliary_visual_sources()
            .iter()
            .find(|(_, source)| matches!(source, PreparedAuxiliaryVisualSource::Unavailable(_)))
        {
            return Err(PreparedVisualExecutionError::Structure(
                PreparedVisualExecutionStructureError::UnresolvedAuxiliaryVisualSource {
                    node: node.id(),
                    slot: key.slot,
                },
            ));
        }
    }
    let schedule = PreparedVisualExecutionSchedule::prepare(closure)
        .map_err(PreparedVisualExecutionError::Structure)?;
    let mut outputs = std::iter::repeat_with(|| None)
        .take(closure.len())
        .collect::<Vec<Option<A::Output>>>();

    for entry in &schedule.entries {
        let node = closure.node(entry.node).ok_or_else(|| {
            PreparedVisualExecutionError::Structure(
                PreparedVisualExecutionStructureError::MissingNode { node: entry.node },
            )
        })?;
        let children = node.bindings().iter().map(PreparedVisualNestedBinding::child).chain(
            node.auxiliary_visual_sources()
                .iter()
                .filter_map(|(_, source)| auxiliary_child(source)),
        );
        for child in children {
            if outputs.get(child.index()).and_then(Option::as_ref).is_none() {
                return Err(PreparedVisualExecutionError::Structure(
                    PreparedVisualExecutionStructureError::ChildOutputUnavailable {
                        parent: node.id(),
                        child,
                    },
                ));
            }
        }
        let inbound = entry
            .inbound
            .map(|inbound| {
                closure
                    .node(inbound.parent)
                    .and_then(|parent| match inbound.edge {
                        InboundEdge::Nested(index) => parent
                            .bindings()
                            .get(index)
                            .filter(|binding| binding.child() == entry.node)
                            .map(InboundBinding::Nested),
                        InboundEdge::Auxiliary(index) => parent
                            .auxiliary_visual_sources()
                            .get(index)
                            .filter(|(_, source)| auxiliary_child(source) == Some(entry.node))
                            .map(|(key, _)| InboundBinding::Auxiliary {
                                parent: inbound.parent,
                                key,
                            }),
                    })
                    .ok_or(PreparedVisualExecutionError::Structure(
                        PreparedVisualExecutionStructureError::MissingInboundBinding {
                            parent: inbound.parent,
                            child: entry.node,
                        },
                    ))
            })
            .transpose()?;
        let output = adapter
            .materialize_node(PreparedVisualExecutionNodeInputs {
                closure,
                node,
                inbound,
                outputs: &outputs,
            })
            .map_err(PreparedVisualExecutionError::Adapter)?;
        outputs[entry.node.index()] = Some(output);
    }

    outputs.get_mut(closure.root().index()).and_then(Option::take).ok_or_else(|| {
        PreparedVisualExecutionError::Structure(
            PreparedVisualExecutionStructureError::RootOutputUnavailable { root: closure.root() },
        )
    })
}

#[derive(Debug, Clone, Copy)]
struct PreparedVisualExecutionInbound {
    parent: PreparedVisualFrameNodeId,
    edge: InboundEdge,
}

#[derive(Debug, Clone, Copy)]
enum InboundEdge {
    Nested(usize),
    Auxiliary(usize),
}

fn auxiliary_child(source: &PreparedAuxiliaryVisualSource) -> Option<PreparedVisualFrameNodeId> {
    match source {
        PreparedAuxiliaryVisualSource::Child { child, .. } => Some(*child),
        PreparedAuxiliaryVisualSource::Transparent { .. }
        | PreparedAuxiliaryVisualSource::TimeDisplacement(_)
        | PreparedAuxiliaryVisualSource::CleanPlate(_)
        | PreparedAuxiliaryVisualSource::Unavailable(_) => None,
    }
}

#[derive(Debug, Clone, Copy)]
struct PreparedVisualExecutionScheduleEntry {
    node: PreparedVisualFrameNodeId,
    inbound: Option<PreparedVisualExecutionInbound>,
}

struct PreparedVisualExecutionSchedule {
    entries: Vec<PreparedVisualExecutionScheduleEntry>,
}

impl PreparedVisualExecutionSchedule {
    fn prepare<T>(
        closure: &PreparedVisualFrameClosure<T>,
    ) -> Result<Self, PreparedVisualExecutionStructureError> {
        if closure.is_empty() {
            return Err(PreparedVisualExecutionStructureError::EmptyClosure);
        }
        let root = closure.root();
        if closure.node(root).is_none() {
            return Err(PreparedVisualExecutionStructureError::MissingNode { node: root });
        }

        let mut inbound = vec![None; closure.len()];
        let mut state = vec![0_u8; closure.len()];
        let mut entries = Vec::with_capacity(closure.len());
        let mut stack = vec![(root, false)];
        while let Some((node_id, exiting)) = stack.pop() {
            let Some(node) = closure.node(node_id) else {
                return Err(PreparedVisualExecutionStructureError::MissingNode { node: node_id });
            };
            if exiting {
                state[node_id.index()] = 2;
                entries.push(PreparedVisualExecutionScheduleEntry {
                    node: node_id,
                    inbound: inbound[node_id.index()],
                });
                continue;
            }
            match state[node_id.index()] {
                1 => {
                    return Err(PreparedVisualExecutionStructureError::Cycle { node: node_id });
                }
                2 => continue,
                _ => {}
            }
            state[node_id.index()] = 1;
            stack.push((node_id, true));
            let mut auxiliary_children = Vec::new();
            let mut input_history = std::collections::HashSet::new();
            for (index, (key, source)) in node.auxiliary_visual_sources().iter().enumerate() {
                if let Some(child) = auxiliary_child(source) {
                    if matches!(
                        key.address,
                        crate::PreparedVisualAuxiliaryAddress::InputHistory(_)
                    ) && !input_history.insert(child)
                    {
                        continue;
                    }
                    auxiliary_children.push((child, index));
                }
            }
            let mut push_child = |child,
                                  edge|
             -> Result<(), PreparedVisualExecutionStructureError> {
                if closure.node(child).is_none() {
                    return Err(PreparedVisualExecutionStructureError::MissingNode { node: child });
                }
                if inbound[child.index()]
                    .replace(PreparedVisualExecutionInbound { parent: node_id, edge })
                    .is_some()
                {
                    return Err(PreparedVisualExecutionStructureError::MultipleParents { child });
                }
                stack.push((child, false));
                Ok(())
            };
            for (child, index) in auxiliary_children.into_iter().rev() {
                push_child(child, InboundEdge::Auxiliary(index))?;
            }
            for (index, binding) in node.bindings().iter().enumerate().rev() {
                if binding.parent() != node_id {
                    return Err(
                        PreparedVisualExecutionStructureError::BindingParentMismatch {
                            owner: node_id,
                            declared: binding.parent(),
                        },
                    );
                }
                push_child(binding.child(), InboundEdge::Nested(index))?;
            }
        }
        if let Some(index) = state.iter().position(|state| *state != 2) {
            let node = PreparedVisualFrameNodeId::from_index_for_execution(index)?;
            return Err(PreparedVisualExecutionStructureError::UnreachableNode { node });
        }
        Ok(Self { entries })
    }
}

impl PreparedVisualFrameNodeId {
    fn from_index_for_execution(
        index: usize,
    ) -> Result<Self, PreparedVisualExecutionStructureError> {
        let index = u32::try_from(index)
            .map_err(|_| PreparedVisualExecutionStructureError::NodeIndexOverflow { index })?;
        Ok(Self::from_raw_for_execution(index))
    }
}

/// Structural failure detected before or during the shared execution walk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreparedVisualExecutionStructureError {
    /// A Preview decision still requires source projection before execution.
    UnresolvedAuxiliaryVisualSource {
        /// Exact consumer frame instance.
        node: PreparedVisualFrameNodeId,
        /// Unresolved graph input slot.
        slot: u32,
    },
    /// A temporal input has no producer-selected pixel domain.
    UnboundTemporalSource {
        /// Node whose source image preparation is incomplete.
        node: PreparedVisualFrameNodeId,
    },
    /// A valid prepared closure must contain one root.
    EmptyClosure,
    /// A node ID did not resolve inside its closure.
    MissingNode {
        /// Missing closure-local node.
        node: PreparedVisualFrameNodeId,
    },
    /// A binding was stored under a different parent.
    BindingParentMismatch {
        /// Node whose binding collection owns the edge.
        owner: PreparedVisualFrameNodeId,
        /// Parent identity declared by the edge.
        declared: PreparedVisualFrameNodeId,
    },
    /// Prepared closures are execution-instance trees, not shared DAGs.
    MultipleParents {
        /// Child reached from more than one parent edge.
        child: PreparedVisualFrameNodeId,
    },
    /// A nested binding formed a cycle.
    Cycle {
        /// Node that re-entered the active traversal path.
        node: PreparedVisualFrameNodeId,
    },
    /// A node was not reachable from the declared root.
    UnreachableNode {
        /// Detached closure-local node.
        node: PreparedVisualFrameNodeId,
    },
    /// Platform node index could not fit the typed closure identity.
    NodeIndexOverflow {
        /// Native index that exceeded the typed identity.
        index: usize,
    },
    /// A child did not finish before its parent Adapter call.
    ChildOutputUnavailable {
        /// Parent whose Adapter call was about to begin.
        parent: PreparedVisualFrameNodeId,
        /// Direct child with no retained output.
        child: PreparedVisualFrameNodeId,
    },
    /// The schedule's recorded inbound edge no longer resolves exactly.
    MissingInboundBinding {
        /// Parent recorded by the execution schedule.
        parent: PreparedVisualFrameNodeId,
        /// Child whose exact edge could not be recovered.
        child: PreparedVisualFrameNodeId,
    },
    /// The root Adapter call produced no retained output.
    RootOutputUnavailable {
        /// Declared closure root.
        root: PreparedVisualFrameNodeId,
    },
}

impl fmt::Display for PreparedVisualExecutionStructureError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnresolvedAuxiliaryVisualSource { node, slot } => write!(
                formatter,
                "node {} auxiliary visual source slot {slot} has not been projected",
                node.index(),
            ),
            Self::UnboundTemporalSource { node } => {
                write!(
                    formatter,
                    "node {node:?} has unbound temporal source image domains"
                )
            }
            Self::EmptyClosure => write!(formatter, "prepared visual execution closure is empty"),
            Self::MissingNode { node } => write!(
                formatter,
                "prepared visual execution references missing node {}",
                node.index()
            ),
            Self::BindingParentMismatch { owner, declared } => write!(
                formatter,
                "prepared visual node {} owns a binding declared for parent {}",
                owner.index(),
                declared.index()
            ),
            Self::MultipleParents { child } => write!(
                formatter,
                "prepared visual execution node {} has multiple parents",
                child.index()
            ),
            Self::Cycle { node } => write!(
                formatter,
                "prepared visual execution cycle reaches node {}",
                node.index()
            ),
            Self::UnreachableNode { node } => write!(
                formatter,
                "prepared visual execution node {} is unreachable from the root",
                node.index()
            ),
            Self::NodeIndexOverflow { index } => {
                write!(
                    formatter,
                    "prepared visual execution node index {index} overflowed"
                )
            }
            Self::ChildOutputUnavailable { parent, child } => write!(
                formatter,
                "prepared visual child {} was unavailable before parent {}",
                child.index(),
                parent.index()
            ),
            Self::MissingInboundBinding { parent, child } => write!(
                formatter,
                "prepared visual node {} lost its inbound binding from parent {}",
                child.index(),
                parent.index()
            ),
            Self::RootOutputUnavailable { root } => write!(
                formatter,
                "prepared visual root {} produced no output",
                root.index()
            ),
        }
    }
}

impl std::error::Error for PreparedVisualExecutionStructureError {}

/// Shared driver failure without erasing consumer diagnostics.
#[derive(Debug)]
pub enum PreparedVisualExecutionError<E> {
    /// Canonical closure/schedule invariant failed.
    Structure(PreparedVisualExecutionStructureError),
    /// Preview- or Export-owned Adapter failed.
    Adapter(E),
}

impl<E: fmt::Display> fmt::Display for PreparedVisualExecutionError<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Structure(error) => error.fmt(formatter),
            Self::Adapter(error) => error.fmt(formatter),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for PreparedVisualExecutionError<E> {}
