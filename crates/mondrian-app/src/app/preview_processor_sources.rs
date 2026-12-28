//! Invocation-bound source requests to the original Preview media producer.
//!
//! A live CPU operation waits with its original Control. Runtime owns admission
//! and Frame Store leases; producer completion never restarts plugin DSP.

use std::hash::{Hash, Hasher};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, Instant};

use mondrian_core::timeline_data::RenderPlanSource;
use mondrian_effects::{
    EffectProcessorControl, EffectTemporalExecutionError, PreparedTemporalFrameSet,
};
use mondrian_renderer::{
    BasicTitleRasterFrame, CpuColorFrame, PreparedTimelineClipInputPlan,
    PreparedTimelinePreviewEffectRoutes, PreparedVisualFrameClosure, TimelinePictureSource,
    TimelineTemporalDemandBatch, TimelineTemporalSource,
};

use super::preview_access_mode::{
    MediaPreviewKey, MediaPreviewRequestIntent, PreviewMediaWorkPolicy,
};
use super::preview_auxiliary::{reserve_auxiliary_working_set, PreviewAuxiliaryWorkReservation};
use super::preview_frame_store::PreviewFrameStoreAdapter;
use super::preview_media_frame::MediaPreviewFrame;
use super::preview_processor_feedback::PreviewProcessorFeedbackScope;
use super::preview_timeline_execution::auxiliary_projection::PreviewAuxiliaryProjectionContext;
use super::preview_timeline_execution::{PreviewTimelineMediaFrame, PreviewTimelineTitleFrame};
use super::preview_title_task::PreviewTitleRasterRequest;
use super::preview_unavailability::{PreviewOutputStage, PreviewUnavailability};
use super::preview_viewer_plan::{ResolvedPreviewElement, ResolvedPreviewTransitionInput};

mod child;
pub(crate) use child::PreviewProcessorSourceDefinitions;

const SOURCE_WAIT_POLL: Duration = Duration::from_millis(1);
const MAX_SOURCE_REQUEST_FRAMES: usize = 256;

#[derive(Debug, Clone)]
struct MediaBinding {
    origin: MediaBindingOrigin,
    key: Result<MediaPreviewKey, PreviewUnavailability>,
}

#[derive(Debug, Clone)]
enum MediaBindingOrigin {
    Captured {
        program: Arc<mondrian_renderer::PreparedVisualProgram>,
        clip_id: mondrian_core::ClipId,
        request: super::preview_timeline_execution::PreviewTimelineMediaRequest,
    },
    Resolved {
        node: Option<mondrian_renderer::PreparedVisualFrameNodeId>,
        plan: Arc<PreparedTimelineClipInputPlan>,
    },
    /// An original prepared node and raw Clip definition, before any endpoint
    /// clock or pixel is requested. The closure attests its frame/raster scope.
    Declared {
        node: mondrian_renderer::PreparedVisualFrameNodeId,
        clip_id: mondrian_core::ClipId,
        scale: mondrian_effects::EffectImageScaleRequirement,
    },
}

/// A job retains original resolved keys and lazily used declared source recipes.
/// The existing media producer and Store remain responsible for pixels.
#[derive(Clone)]
pub(crate) struct PreviewProcessorSourceWork {
    policy: PreviewMediaWorkPolicy,
    bindings: Arc<Vec<MediaBinding>>,
    visual_closure: Option<Arc<PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>>>,
    source_definitions: Option<Arc<PreviewProcessorSourceDefinitions>>,
}

impl std::fmt::Debug for PreviewProcessorSourceWork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewProcessorSourceWork")
            .field("policy", &self.policy)
            .field("sources", &self.bindings.len())
            .field(
                "closure_nodes",
                &self.visual_closure.as_ref().map(|closure| closure.len()),
            )
            .finish()
    }
}

impl PreviewProcessorSourceWork {
    /// Original media-work deadline; downstream scopes may only shorten it.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.policy.deadline
    }

    /// Only an original Current playback request can own a terminal delivery.
    pub(crate) fn current_demand_identity(&self) -> Option<mondrian_playback::FrameDemandIdentity> {
        matches!(
            self.policy.intent,
            super::preview_access_mode::MediaPreviewRequestIntent::Current(_)
        )
        .then_some(self.policy.demand_identity)
        .flatten()
    }

    #[cfg(test)]
    pub(crate) fn from_bindings(
        policy: PreviewMediaWorkPolicy,
        bindings: impl IntoIterator<Item = (Arc<PreparedTimelineClipInputPlan>, MediaPreviewKey)>,
    ) -> Self {
        Self::from_scoped_bindings(
            policy,
            bindings.into_iter().map(|(plan, key)| (None, plan, key)),
        )
    }

    pub(crate) fn from_node_bindings(
        policy: PreviewMediaWorkPolicy,
        bindings: impl IntoIterator<
            Item = (
                mondrian_renderer::PreparedVisualFrameNodeId,
                Arc<PreparedTimelineClipInputPlan>,
                MediaPreviewKey,
            ),
        >,
    ) -> Self {
        Self::from_scoped_bindings(
            policy,
            bindings.into_iter().map(|(node, plan, key)| (Some(node), plan, key)),
        )
    }

    fn from_scoped_bindings(
        policy: PreviewMediaWorkPolicy,
        bindings: impl IntoIterator<
            Item = (
                Option<mondrian_renderer::PreparedVisualFrameNodeId>,
                Arc<PreparedTimelineClipInputPlan>,
                MediaPreviewKey,
            ),
        >,
    ) -> Self {
        let mut selected: Vec<MediaBinding> = Vec::new();
        for (node, plan, key) in bindings {
            if !selected.iter().any(|binding| {
                matches!(&binding.origin,
                    MediaBindingOrigin::Resolved { node: original_node, plan: original }
                        if *original_node == node && original.matches_semantics(&plan))
                    && binding.key.as_ref().ok() == Some(&key)
            }) {
                selected.push(MediaBinding {
                    origin: MediaBindingOrigin::Resolved { node, plan },
                    key: Ok(key),
                });
            }
        }
        Self {
            policy,
            bindings: Arc::new(selected),
            visual_closure: None,
            source_definitions: None,
        }
    }

    /// Retain the job's canonical closure, not a second source/time snapshot.
    pub(crate) fn with_visual_closure(
        mut self,
        closure: Arc<PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>>,
    ) -> Self {
        self.visual_closure = Some(closure);
        self
    }

    pub(crate) fn with_source_definitions(
        mut self,
        definitions: Option<Arc<PreviewProcessorSourceDefinitions>>,
    ) -> Self {
        self.source_definitions = definitions;
        self
    }

    /// Rebind only dispatch policy. Frozen source facts belong to the original
    /// prepared attempt; a Broker resubmission must neither reopen them nor keep
    /// a previous playback delivery/deadline as its scheduling authority.
    pub(crate) fn with_policy(mut self, policy: PreviewMediaWorkPolicy) -> Self {
        self.policy = policy;
        self
    }

    #[cfg(test)]
    pub(crate) fn shares_frozen_recipes(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.bindings, &other.bindings)
    }

    /// Freeze original physical/color recipes, not images. Only an actual
    /// demand reports a frozen source error; unavailable raw Media must not
    /// invalidate an endpoint whose complete graph never consumes that image.
    pub(crate) fn freeze_processor_sources(
        &mut self,
        mut freeze: impl FnMut(
            super::preview_timeline_execution::PreviewTimelineMediaRequest,
        ) -> Result<MediaPreviewKey, PreviewUnavailability>,
    ) -> Result<(), PreviewUnavailability> {
        let closure = self.visual_closure.as_ref().ok_or_else(|| {
            PreviewUnavailability::failed(
                PreviewOutputStage::TimelineEvaluation,
                "declared processor sources require the original visual closure",
            )
        })?;
        // Temporary planning index only. The original ordered bindings remain
        // the source-fact authority; repeated lower-Track occurrences do not
        // turn source capture into a quadratic scan of the complete prefix.
        let mut captured: std::collections::HashSet<_> = self
            .bindings
            .iter()
            .filter_map(|binding| match &binding.origin {
                MediaBindingOrigin::Declared { node, clip_id, scale } => {
                    Some((*node, *clip_id, *scale))
                }
                MediaBindingOrigin::Resolved { .. } | MediaBindingOrigin::Captured { .. } => None,
            })
            .collect();
        for node in closure.nodes() {
            for (clip_id, content) in child::declared_processor_sources(
                node.program(),
                &node.evaluation().plan().elements,
            )? {
                let mondrian_core::timeline_data::ClipContent::Media { asset_id, interpretation } =
                    content
                else {
                    continue;
                };
                // A later exact Clip graph selects its own scale restriction.
                // Keep ordinary/proxy and unit/full recipes distinct; no
                // decode or proxy generation is admitted by this callback.
                for scale in [
                    mondrian_effects::EffectImageScaleRequirement::Any,
                    mondrian_effects::EffectImageScaleRequirement::Unit,
                ] {
                    if !captured.insert((node.id(), clip_id, scale)) {
                        continue;
                    }
                    let request = super::preview_timeline_execution::preview_temporal_media_request(
                        *asset_id,
                        // This is a rebindable physical recipe, not evidence
                        // of a decoded frame or a mapped endpoint clock.
                        mondrian_core::SourceSampleTarget::covering(
                            mondrian_core::TimelineTime::ZERO,
                        ),
                        interpretation.color_space_override,
                        interpretation.alpha,
                        interpretation.picture_overrides(),
                        node.program().schedule().auto_tone_map_media(),
                        node.execution_resolution(),
                        node.color_context(),
                        scale,
                    );
                    Arc::make_mut(&mut self.bindings).push(MediaBinding {
                        origin: MediaBindingOrigin::Declared { node: node.id(), clip_id, scale },
                        key: freeze(request),
                    });
                }
            }
        }
        if let Some(definitions) = &self.source_definitions {
            let mut captured: std::collections::HashSet<_> = self
                .bindings
                .iter()
                .filter_map(|binding| {
                    if let MediaBindingOrigin::Captured { program, clip_id, request } =
                        &binding.origin
                    {
                        Some((program.sequence_id(), *clip_id, request.clone()))
                    } else {
                        None
                    }
                })
                .collect();
            for domain in &definitions.domains {
                for (clip_id, content) in child::runtime_source_clips(domain.program.schedule()) {
                    let mondrian_core::timeline_data::ClipContent::Media {
                        asset_id,
                        interpretation,
                    } = content
                    else {
                        continue;
                    };
                    for scale in [
                        mondrian_effects::EffectImageScaleRequirement::Any,
                        mondrian_effects::EffectImageScaleRequirement::Unit,
                    ] {
                        let request =
                            super::preview_timeline_execution::preview_temporal_media_request(
                                *asset_id,
                                mondrian_core::SourceSampleTarget::covering(
                                    mondrian_core::TimelineTime::ZERO,
                                ),
                                interpretation.color_space_override,
                                interpretation.alpha,
                                interpretation.picture_overrides(),
                                domain.program.schedule().auto_tone_map_media(),
                                domain.resolution,
                                &domain.color,
                                scale,
                            );
                        if !captured.insert((
                            domain.program.sequence_id(),
                            clip_id,
                            request.clone(),
                        )) {
                            continue;
                        }
                        Arc::make_mut(&mut self.bindings).push(MediaBinding {
                            origin: MediaBindingOrigin::Captured {
                                program: domain.program.clone(),
                                clip_id,
                                request: request.clone(),
                            },
                            key: freeze(request),
                        });
                    }
                }
            }
        }
        Ok(())
    }

    fn checked_clip_source_node<'a>(
        &'a self,
        node: Option<
            &'a mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
        >,
        plan: &PreparedTimelineClipInputPlan,
        space: mondrian_core::WorkingColorSpace,
    ) -> Result<
        Option<&'a mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>>,
        EffectTemporalExecutionError,
    > {
        let unavailable = |reason: String| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason }.into()
        };
        let node = plan
            .source_context()
            .map(|context| self.context_owner(node, context).map_err(unavailable))
            .transpose()?
            .or(node);
        if let Some(node) = node {
            self.validate_node(node).map_err(unavailable)?;
            if let Some(context) = plan.source_context() {
                self.validate_context(node, context).map_err(unavailable)?;
                if space != context.color_context().working_color_space()
                    || !plan.belongs_to_frame(context.program(), context.execution_request())
                {
                    return Err(unavailable(
                        "source changed its frozen child context".into(),
                    ));
                }
            } else if space != node.color_context().working_color_space()
                || !plan.belongs_to_frame(node.program(), node.evaluation().execution_request())
            {
                return Err(unavailable(
                    "source changed the original Preview node or working space".into(),
                ));
            }
        }
        Ok(node)
    }

    /// A contextual child still belongs to the retained original closure when
    /// an ordinary Clip job has no explicitly selected node. Resolve and prove
    /// that anchor without changing the caller's optional current-Clip context.
    fn context_owner<'a>(
        &'a self,
        supplied: Option<
            &'a mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
        >,
        context: &mondrian_renderer::PreparedVisualFrameSourceContext,
    ) -> Result<
        &'a mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
        String,
    > {
        let owner = supplied
            .or_else(|| {
                let closure = self.visual_closure.as_ref()?;
                closure.node(closure.root())
            })
            .ok_or_else(|| "child source lost its original Preview owner".to_owned())?;
        self.validate_context(owner, context)?;
        Ok(owner)
    }

    fn clip_context<'a>(
        &'a self,
        node: Option<
            &'a mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
        >,
        plan: &PreparedTimelineClipInputPlan,
    ) -> Result<
        (
            &'a mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
            mondrian_renderer::PreparedVisualFrameSourceContext,
        ),
        String,
    > {
        let closure = self.visual_closure.as_deref();
        let owner = if let Some(context) = plan.source_context() {
            self.context_owner(node, context)?
        } else if let Some(node) = node {
            node
        } else {
            let mut matches =
                closure.into_iter().flat_map(|closure| closure.nodes()).filter(|node| {
                    plan.belongs_to_frame(node.program(), node.evaluation().execution_request())
                });
            let owner =
                matches.next().ok_or("Clip source is outside its original Preview closure")?;
            if matches.next().is_some() {
                return Err("Clip source has an ambiguous original Preview occurrence".into());
            }
            owner
        };
        let context = plan
            .source_context()
            .map_or_else(|| owner.source_context(), |ctx| ctx.as_ref().clone());
        self.validate_context(owner, &context)?;
        if !plan.belongs_to_frame(context.program(), context.execution_request()) {
            return Err("Clip source changed its original Preview frame".into());
        }
        Ok((owner, context))
    }

    fn validate_context(
        &self,
        root: &mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
        context: &mondrian_renderer::PreparedVisualFrameSourceContext,
    ) -> Result<(), String> {
        self.validate_node(root)?;
        if Arc::ptr_eq(root.program(), context.program())
            && root.instance_path() == context.instance_path()
            && root.position() == context.position()
            && root.execution_resolution() == context.execution_resolution()
            && root.color_context().media_input(false) == context.color_context().media_input(false)
            && root.color_context().media_input(true) == context.color_context().media_input(true)
        {
            return Ok(());
        }
        self.source_definitions
            .as_ref()
            .ok_or_else(|| "Preview child source definitions were not captured".to_owned())?
            .validate_context(root, context)
    }

    fn title_materialization(
        &self,
        node: Option<
            &mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
        >,
        plan: &PreparedTimelineClipInputPlan,
        space: mondrian_core::WorkingColorSpace,
    ) -> Result<mondrian_renderer::PreparedVisualMaterializationContract, String> {
        let node = plan
            .source_context()
            .map(|context| self.context_owner(node, context))
            .transpose()?
            .or(node);
        let original = node.or_else(|| {
            self.visual_closure.as_ref()?.nodes().iter().find(|node| {
                plan.belongs_to_frame(node.program(), node.evaluation().execution_request())
            })
        });
        let Some(original) = original else {
            // An ordinary Clip CPU job retains its exact Program/dispatch in
            // the original input plan, not a named/child frame closure. The
            // renderer already proved that scope before lending this producer.
            // Its bound actual title plane proves the original color/density;
            // no media recipe or another execution context is reconstructed.
            if plan.source_context().is_some()
                || plan
                    .title_image_domain()
                    .is_none_or(|domain| domain.image().working_color_space() != space)
            {
                return Err("title source lost its original producer context or plane".into());
            }
            return Ok(plan.materialization_contract());
        };
        self.validate_node(original)?;
        if let Some(context) = plan.source_context() {
            self.validate_context(original, context)?;
            if !plan.belongs_to_frame(context.program(), context.execution_request())
                || space != context.color_context().working_color_space()
            {
                return Err("title source changed its original frame or working space".into());
            }
            Ok(context.materialization_contract())
        } else {
            if !plan.belongs_to_frame(
                original.program(),
                original.evaluation().execution_request(),
            ) || space != original.color_context().working_color_space()
            {
                return Err("title source changed its original node or working space".into());
            }
            Ok(original.materialization_contract())
        }
    }

    fn source_key_in_context(
        &self,
        root: &mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
        context: &mondrian_renderer::PreparedVisualFrameSourceContext,
        plan: &PreparedTimelineClipInputPlan,
        source: &TimelineTemporalSource,
        scale: mondrian_effects::EffectImageScaleRequirement,
    ) -> Result<MediaPreviewKey, String> {
        self.validate_context(root, context)?;
        if !plan.belongs_to_frame(context.program(), context.execution_request()) {
            return Err("source plan differs from its original child frame context".into());
        }
        if root.instance_path() == context.instance_path() {
            return self.source_key_in_node(Some(root), plan, source, scale);
        }
        let TimelineTemporalSource::Media {
            asset_id,
            source_sample,
            color_space_override,
            picture_overrides,
            alpha_interpretation,
            auto_tone_map,
        } = source
        else {
            return Err("child input has no captured media recipe".into());
        };
        let original = plan.current_source().map_err(|error| error.to_string())?;
        let mut configuration = source.clone();
        let (
            TimelineTemporalSource::Media { source_sample: requested, .. },
            TimelineTemporalSource::Media { source_sample: bound, .. },
        ) = (&mut configuration, &original)
        else {
            return Err("original child input is not file-backed".into());
        };
        *requested = *bound;
        if configuration != original {
            return Err("child source changed its original interpretation".into());
        }
        let request = super::preview_timeline_execution::preview_temporal_media_request(
            *asset_id,
            mondrian_core::SourceSampleTarget::covering(mondrian_core::TimelineTime::ZERO),
            *color_space_override,
            *alpha_interpretation,
            *picture_overrides,
            *auto_tone_map,
            context.execution_resolution(),
            context.color_context(),
            scale,
        );
        let mut selected = None;
        for binding in self.bindings.iter() {
            let MediaBindingOrigin::Captured { program, clip_id, request: captured } =
                &binding.origin
            else {
                continue;
            };
            if !Arc::ptr_eq(program, context.program())
                || *clip_id != plan.placement().clip_id
                || *captured != request
            {
                continue;
            }
            let key = binding.key.as_ref().map_err(|error| error.detail().to_owned())?;
            if key.asset_id != *asset_id {
                return Err("child recipe belongs to another media asset".into());
            }
            let mut key = key.clone();
            key.decode =
                key.decode.at_source_sample(*source_sample).map_err(|error| error.to_string())?;
            if selected.as_ref().is_some_and(|previous| previous != &key) {
                return Err("child has conflicting captured physical recipes".into());
            }
            selected = Some(key);
        }
        selected
            .ok_or_else(|| "child has no original frozen media recipe in this image domain".into())
    }

    fn source_key_for_plan(
        &self,
        root: Option<
            &mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
        >,
        plan: &PreparedTimelineClipInputPlan,
        source: &TimelineTemporalSource,
        scale: mondrian_effects::EffectImageScaleRequirement,
    ) -> Result<MediaPreviewKey, String> {
        match plan.source_context() {
            Some(context) => {
                let root = self.context_owner(root, context)?;
                self.source_key_in_context(root, context, plan, source, scale)
            }
            None => self.source_key_in_node(root, plan, source, scale),
        }
    }

    /// Select the original physical recipe, not another image's semantic key.
    /// Conflicting recipes remain visible and refuse before publishing work.
    #[cfg(test)]
    fn source_key(
        &self,
        plan: &PreparedTimelineClipInputPlan,
        source: &TimelineTemporalSource,
    ) -> Result<MediaPreviewKey, String> {
        self.source_key_for_scale(
            plan,
            source,
            mondrian_effects::EffectImageScaleRequirement::Any,
        )
    }

    #[cfg(test)]
    fn source_key_for_scale(
        &self,
        plan: &PreparedTimelineClipInputPlan,
        source: &TimelineTemporalSource,
        scale: mondrian_effects::EffectImageScaleRequirement,
    ) -> Result<MediaPreviewKey, String> {
        self.source_key_in_node(None, plan, source, scale)
    }

    fn source_key_in_node(
        &self,
        node: Option<
            &mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
        >,
        plan: &PreparedTimelineClipInputPlan,
        source: &TimelineTemporalSource,
        scale: mondrian_effects::EffectImageScaleRequirement,
    ) -> Result<MediaPreviewKey, String> {
        let TimelineTemporalSource::Media { asset_id, source_sample, .. } = source else {
            return Err("input has no file-backed source contract".into());
        };
        if let Some(node) = node {
            self.validate_node(node)?;
            if !plan.belongs_to_frame(node.program(), node.evaluation().execution_request()) {
                return Err("input belongs to another original Preview node".into());
            }
        }
        let frame_admitted = node.is_some() || self.visual_closure.as_ref().map_or_else(
            || {
                self.bindings.iter().any(|binding| {
                    matches!(&binding.origin,
                        MediaBindingOrigin::Resolved { plan: original, .. } if original.shares_frame_origin(plan))
                })
            },
            |closure| {
                closure.nodes().iter().any(|node| {
                    plan.belongs_to_frame(node.program(), node.evaluation().execution_request())
                })
            },
        );
        if !frame_admitted {
            return Err("input frame is outside the original prepared job".into());
        }
        let original = plan.current_source().map_err(|error| error.to_string())?;
        let mut configuration = source.clone();
        let (
            TimelineTemporalSource::Media { source_sample: requested, .. },
            TimelineTemporalSource::Media { source_sample: bound, .. },
        ) = (&mut configuration, &original)
        else {
            return Err("original input has no file-backed source contract".into());
        };
        *requested = *bound;
        if configuration != original {
            return Err(
                "historical raw-source interpretation differs from the original input".into(),
            );
        }
        let declared_matches = |binding: &MediaBinding| match &binding.origin {
            MediaBindingOrigin::Declared { node: binding_node, clip_id, scale: selected_scale } => {
                *clip_id == plan.placement().clip_id
                    && node.is_none_or(|node| node.id() == *binding_node)
                    && *selected_scale == scale
                    && self
                        .visual_closure
                        .as_ref()
                        .and_then(|closure| closure.node(*binding_node))
                        .is_some_and(|node| {
                            plan.belongs_to_frame(
                                node.program(),
                                node.evaluation().execution_request(),
                            )
                        })
            }
            MediaBindingOrigin::Resolved { .. } | MediaBindingOrigin::Captured { .. } => false,
        };
        let has_declared_recipe = self.bindings.iter().any(declared_matches);
        let mut selected = None;
        for binding in self.bindings.iter() {
            let applies = match &binding.origin {
                MediaBindingOrigin::Resolved { node: binding_node, plan: original } => {
                    !has_declared_recipe
                        && node.is_none_or(|node| binding_node.is_none_or(|id| id == node.id()))
                        && original.shares_clip_source_origin(plan)
                }
                MediaBindingOrigin::Declared { .. } => declared_matches(binding),
                MediaBindingOrigin::Captured { .. } => false,
            };
            if !applies {
                continue;
            }
            let key = binding.key.as_ref().map_err(|reason| reason.detail().to_owned())?;
            if key.asset_id != *asset_id {
                return Err("source key belongs to another Clip asset".into());
            }
            let mut key = key.clone();
            key.decode =
                key.decode.at_source_sample(*source_sample).map_err(|error| error.to_string())?;
            if selected.as_ref().is_some_and(|previous| previous != &key) {
                return Err("Clip has ambiguous original frozen media source keys".into());
            }
            selected = Some(key);
        }
        selected.ok_or_else(|| "Clip has no original frozen media source key".into())
    }

    fn validate_node(
        &self,
        node: &mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
    ) -> Result<(), String> {
        if self
            .visual_closure
            .as_ref()
            .and_then(|closure| closure.node(node.id()))
            .is_some_and(|original| std::ptr::eq(original, node))
        {
            Ok(())
        } else {
            Err("source node is outside the original Preview closure".into())
        }
    }

    pub(crate) fn from_elements(
        policy: PreviewMediaWorkPolicy,
        elements: &[ResolvedPreviewElement],
    ) -> Self {
        // Current pixels cannot recover deferred/history source facts or origin.
        if let Some(sources) = elements.iter().find_map(|element| match element {
            ResolvedPreviewElement::RegisteredTransition { sources, .. } => Some(sources),
            _ => None,
        }) {
            return sources.clone().with_policy(policy);
        }
        let mut bindings = Vec::new();
        let mut media =
            |frame: &MediaPreviewFrame,
             route: Option<&mondrian_renderer::PreparedTimelinePreviewEffectRoute>| {
                if let Some(plan) = route.and_then(|route| route.processor_input_plan())
                    && let Some(key) = frame.source_key()
                {
                    bindings.push(MediaBinding {
                        origin: MediaBindingOrigin::Resolved { node: None, plan: Arc::clone(plan) },
                        key: Ok(key.clone()),
                    });
                }
            };
        // Bind exact resolved placements, retaining their already-admitted keys.
        {
            let mut transition = |input: &ResolvedPreviewTransitionInput| {
                if let ResolvedPreviewTransitionInput::Media {
                    frame, prepared_effect_route, ..
                } = input
                {
                    media(frame, prepared_effect_route.as_deref());
                }
            };
            for element in elements {
                let element = element.without_auxiliary();
                if let ResolvedPreviewElement::CrossDissolve { left, right, .. } = element {
                    transition(left);
                    transition(right);
                }
            }
        }
        for element in elements {
            let element = element.without_auxiliary();
            if let ResolvedPreviewElement::Media { frame, prepared_effect_route, .. } = element {
                media(frame, prepared_effect_route.as_deref());
            }
        }
        Self {
            policy,
            bindings: Arc::new(bindings),
            visual_closure: None,
            source_definitions: None,
        }
    }
}

impl PreviewProcessorSourceWork {
    /// Resolve the original node before CPU DSP. Independent prepared snapshots
    /// must never be combined into one mutable source-service scope.
    pub(crate) fn resolved_node(
        &self,
        elements: &[ResolvedPreviewElement],
    ) -> Result<
        Option<&mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>>,
        String,
    > {
        let mut selected: Option<
            &mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
        > = None;
        for element in elements {
            let ResolvedPreviewElement::RegisteredTransition { plan, node, sources } = element
            else {
                continue;
            };
            if !Arc::ptr_eq(&self.bindings, &sources.bindings)
                || !matches!((&self.visual_closure, &sources.visual_closure),
                    (Some(a), Some(b)) if Arc::ptr_eq(a, b))
                || match (&self.source_definitions, &sources.source_definitions) {
                    (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
                    (None, None) => false,
                    _ => true,
                }
            {
                return Err("resolved Preview mixes original source snapshots".into());
            }
            let original = self
                .visual_closure
                .as_ref()
                .and_then(|closure| closure.node(*node))
                .ok_or_else(|| "resolved Preview lost its original node".to_owned())?;
            let binding = plan
                .evaluator()
                .binding()
                .named_inputs()
                .ok_or_else(|| "registered Preview lost its named origin".to_owned())?;
            original
                .program()
                .validate_transition_input_binding(binding)
                .map_err(|e| e.to_string())?;
            if plan.sequence_time() != original.time()
                || selected.is_some_and(|previous| !std::ptr::eq(previous, original))
            {
                return Err("resolved Preview changed its original frame node".into());
            }
            selected = Some(original);
        }
        Ok(selected)
    }

    /// Mandatory in-process correlation, not persistent-cache admission. Policy,
    /// deadlines and cancellation do not describe pixels and are excluded.
    pub(crate) fn hash_frozen_node_sources(
        &self,
        node: mondrian_renderer::PreparedVisualFrameNodeId,
        hash: &mut impl Hasher,
    ) {
        node.hash(hash);
        if let Some(closure) = &self.visual_closure {
            for node in closure.nodes() {
                node.program().visual_author_fingerprint().hash(hash);
                node.time().hash(hash);
                node.execution_resolution().hash(hash);
                node.color_context().working_color_space().hash(hash);
                node.color_context().engine().hash(hash);
            }
        }
        if let Some(definitions) = &self.source_definitions {
            definitions.hash_frozen_domains(hash);
        }
        self.bindings.len().hash(hash);
        for binding in self.bindings.iter() {
            match &binding.origin {
                MediaBindingOrigin::Resolved { node, plan } => {
                    0u8.hash(hash);
                    node.hash(hash);
                    plan.placement().clip_id.hash(hash);
                }
                MediaBindingOrigin::Declared { node, clip_id, scale } => {
                    1u8.hash(hash);
                    node.hash(hash);
                    clip_id.hash(hash);
                    scale.hash(hash);
                }
                MediaBindingOrigin::Captured { program, clip_id, request } => {
                    2u8.hash(hash);
                    program.visual_author_fingerprint().hash(hash);
                    program.effect_registry_revision().hash(hash);
                    clip_id.hash(hash);
                    request.hash(hash);
                }
            }
            match &binding.key {
                Ok(key) => {
                    0u8.hash(hash);
                    key.hash(hash);
                }
                Err(error) => {
                    1u8.hash(hash);
                    error.detail().hash(hash);
                }
            }
        }
    }
}

type SourceReply<T> = Result<T, PreviewUnavailability>;

enum PreviewProcessorSourceDemand {
    AuxiliaryWorkingSet {
        bytes: usize,
        projection: Option<Arc<PreviewAuxiliaryProjectionContext>>,
        reply: mpsc::SyncSender<SourceReply<Option<PreviewAuxiliaryWorkReservation>>>,
    },
    Media {
        keys: Vec<MediaPreviewKey>,
        ready: Vec<Option<MediaPreviewFrame>>,
        reply: mpsc::SyncSender<SourceReply<Vec<MediaPreviewFrame>>>,
    },
    Title {
        request: PreviewTitleRasterRequest,
        reply: mpsc::SyncSender<SourceReply<BasicTitleRasterFrame>>,
    },
    TitleMetadata {
        request: PreviewTitleRasterRequest,
        reply: mpsc::SyncSender<SourceReply<mondrian_renderer::BasicTitleRasterMetadata>>,
    },
}

/// Move-only reply capability for one bounded dependency batch. Partial Ready
/// inputs live only for this invocation and retain their original Store leases.
pub(crate) struct PreviewProcessorSourceRequest {
    scope: PreviewProcessorFeedbackScope,
    policy: PreviewMediaWorkPolicy,
    demand: PreviewProcessorSourceDemand,
    active: Arc<AtomicBool>,
    retry_admission: bool,
}

impl std::fmt::Debug for PreviewProcessorSourceRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewProcessorSourceRequest")
            .field("scope", &self.scope)
            .field(
                "sources",
                &match &self.demand {
                    PreviewProcessorSourceDemand::AuxiliaryWorkingSet { .. } => 0,
                    PreviewProcessorSourceDemand::Media { keys, .. } => keys.len(),
                    PreviewProcessorSourceDemand::Title { .. }
                    | PreviewProcessorSourceDemand::TitleMetadata { .. } => 1,
                },
            )
            .field("active", &self.is_active())
            .finish()
    }
}

impl PreviewProcessorSourceRequest {
    pub(crate) fn scope(&self) -> PreviewProcessorFeedbackScope {
        self.scope
    }
    pub(crate) fn needs_admission_retry(&self) -> bool {
        self.retry_admission
    }

    pub(crate) fn is_active(&self) -> bool {
        source_wait_is_active(&self.active, self.policy.deadline)
    }

    /// A subframe request can land in an input picture already held by this
    /// CPU job. Resolve only a complete batch here. A miss leaves the entire
    /// request, including its deadline and reply channel, with Runtime.
    pub(crate) fn try_reply_from_resolved<'a>(
        &self,
        inputs: impl Iterator<Item = &'a MediaPreviewFrame> + Clone,
    ) -> bool {
        let PreviewProcessorSourceDemand::Media { keys, reply, .. } = &self.demand else {
            return false;
        };
        let mut frames = Vec::new();
        for key in keys {
            if !self.is_active() {
                return true;
            }
            let Some(frame) = inputs
                .clone()
                .find_map(|input| input.borrow_decoded_target(key, self.policy.intent))
            else {
                return false;
            };
            frames.push(frame);
        }
        if self.is_active() {
            let _ = reply.try_send(Ok(frames));
        }
        true
    }

    /// Media and title fixtures have no working-set authority.
    #[cfg(test)]
    pub(crate) fn poll(
        &mut self,
        fetch: impl FnMut(&MediaPreviewKey, PreviewMediaWorkPolicy) -> PreviewTimelineMediaFrame,
        title: impl FnMut(&PreviewTitleRasterRequest) -> PreviewTimelineTitleFrame,
        metadata: impl FnMut(
            &PreviewTitleRasterRequest,
        ) -> super::preview_title_task::PreviewTitleMetadataOutcome,
    ) -> bool {
        assert!(!matches!(
            self.demand,
            PreviewProcessorSourceDemand::AuxiliaryWorkingSet { .. }
        ));
        self.poll_with_store(&Default::default(), fetch, title, metadata)
    }

    /// Poll through Runtime's ordinary admission path. Acquired frames are kept
    /// across pending/admission retries, and no completion authority is created.
    pub(crate) fn poll_with_store(
        &mut self,
        store: &std::cell::RefCell<PreviewFrameStoreAdapter>,
        mut fetch: impl FnMut(&MediaPreviewKey, PreviewMediaWorkPolicy) -> PreviewTimelineMediaFrame,
        mut title: impl FnMut(&PreviewTitleRasterRequest) -> PreviewTimelineTitleFrame,
        mut metadata: impl FnMut(
            &PreviewTitleRasterRequest,
        ) -> super::preview_title_task::PreviewTitleMetadataOutcome,
    ) -> bool {
        let is_active = || source_wait_is_active(&self.active, self.policy.deadline);
        if !is_active() {
            return true;
        }
        self.retry_admission = false;
        let (keys, ready, reply) = match &mut self.demand {
            PreviewProcessorSourceDemand::AuxiliaryWorkingSet { bytes, projection, reply } => {
                let mut store = store.borrow_mut();
                let result = (|| {
                    if let Some(projection) = projection {
                        projection.admit(&mut store)?;
                    }
                    reserve_auxiliary_working_set(&mut store, *bytes)
                })();
                if is_active() {
                    let _ = reply.try_send(result);
                }
                return true;
            }
            PreviewProcessorSourceDemand::Media { keys, ready, reply } => (keys, ready, reply),
            PreviewProcessorSourceDemand::Title { request, reply } => {
                let result = title(request);
                if !is_active() {
                    return true;
                }
                return match result {
                    PreviewTimelineTitleFrame::Ready(frame) => {
                        let _ = reply.try_send(Ok(frame));
                        true
                    }
                    PreviewTimelineTitleFrame::Pending => false,
                    PreviewTimelineTitleFrame::Unavailable { reason } => {
                        let _ = reply.try_send(Err(reason));
                        true
                    }
                };
            }
            PreviewProcessorSourceDemand::TitleMetadata { request, reply } => {
                use super::preview_title_task::PreviewTitleMetadataOutcome;
                let result = metadata(request);
                if !is_active() {
                    return true;
                }
                return match result {
                    PreviewTitleMetadataOutcome::Ready(value) => {
                        let _ = reply.try_send(Ok(value));
                        true
                    }
                    PreviewTitleMetadataOutcome::Pending => false,
                    PreviewTitleMetadataOutcome::Unavailable(error) => {
                        let _ = reply.try_send(Err(error.into()));
                        true
                    }
                };
            }
        };
        for (key, slot) in keys.iter().zip(&mut *ready) {
            if slot.is_some() {
                continue;
            }
            if !is_active() {
                return true;
            }
            let result = fetch(key, self.policy);
            // Admission can retire the execution before returning.
            if !is_active() {
                return true;
            }
            match result {
                PreviewTimelineMediaFrame::Ready(frame) => {
                    if frame.presentation_quality()
                        != mondrian_playback::FramePresentationQuality::Ready
                        || frame.source_key() != Some(key)
                    {
                        let _ = reply.try_send(Err(PreviewUnavailability::blocked(
                            PreviewOutputStage::MediaDecode,
                            "frozen source dependency requires an exact Ready media sample",
                        )));
                        return true;
                    }
                    *slot = Some(frame);
                }
                PreviewTimelineMediaFrame::Pending { wait } => {
                    self.retry_admission |= wait == super::preview_timeline_execution::PreviewTimelineMediaWait::RetryAdmission;
                }
                PreviewTimelineMediaFrame::Unavailable { reason } => {
                    let _ = reply.try_send(Err(reason));
                    return true;
                }
            }
        }
        if ready.iter().all(Option::is_some) {
            let frames = ready
                .iter_mut()
                .map(|slot| slot.take().expect("complete source batch"))
                .collect();
            if is_active() {
                let _ = reply.try_send(Ok(frames));
            }
            true
        } else {
            false
        }
    }
}

fn source_wait_is_active(active: &AtomicBool, deadline: Option<Instant>) -> bool {
    active.load(Ordering::Acquire) && deadline.is_none_or(|deadline| Instant::now() < deadline)
}

struct SourceWaitOwner(Arc<AtomicBool>);
impl Drop for SourceWaitOwner {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// The bounded channel returns this same allocation on backpressure. The
/// producer keeps its deadline, cancellation owner, reply port and frame
/// leases intact for the next attempt.
pub(crate) type PreviewSourcePublisher<'a> = dyn FnMut(
        Box<PreviewProcessorSourceRequest>,
    ) -> Result<(), mpsc::TrySendError<Box<PreviewProcessorSourceRequest>>>
    + 'a;

pub(crate) struct PreviewProcessorSourceClient<'a> {
    scope: PreviewProcessorFeedbackScope,
    work: &'a PreviewProcessorSourceWork,
    resolved: &'a [super::preview_viewer_plan::ResolvedPreviewElement],
    publish: &'a mut PreviewSourcePublisher<'a>,
}

impl<'a> PreviewProcessorSourceClient<'a> {
    pub(crate) fn with_work<'loan>(
        &'loan mut self,
        work: &'loan PreviewProcessorSourceWork,
    ) -> PreviewProcessorSourceClient<'loan> {
        PreviewProcessorSourceClient::new(self.scope, work, self.publish)
            .with_resolved_inputs(self.resolved)
    }

    pub(crate) fn policy(&self) -> PreviewMediaWorkPolicy {
        self.work.policy
    }

    pub(crate) fn snapshot_for_node(
        &self,
        node: &mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
    ) -> Result<PreviewProcessorSourceWork, String> {
        self.work.validate_node(node)?;
        Ok(self.work.clone())
    }
    pub(crate) fn new(
        scope: PreviewProcessorFeedbackScope,
        work: &'a PreviewProcessorSourceWork,
        publish: &'a mut PreviewSourcePublisher<'a>,
    ) -> Self {
        Self { scope, work, publish, resolved: &[] }
    }

    /// Borrow only this CPU attempt's original media for confirmed color reuse.
    pub(crate) fn with_resolved_inputs(
        mut self,
        resolved: &'a [super::preview_viewer_plan::ResolvedPreviewElement],
    ) -> Self {
        self.resolved = resolved;
        self
    }

    #[cfg(test)]
    pub(crate) fn resolve(
        &mut self,
        plan: &PreparedTimelineClipInputPlan,
        batch: &TimelineTemporalDemandBatch,
        current: Option<&CpuColorFrame>,
        space: mondrian_core::WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError> {
        let cpu =
            mondrian_renderer::TimelineCompositeScratch::default().cpu_visual_execution_lease();
        PreviewTimelineProcessorSources::new(self, None, cpu)
            .resolve_in_node(plan, batch, current, space, None, admit, control)
    }
}

impl PreviewTimelineProcessorSources<'_, '_> {
    #[allow(clippy::too_many_arguments)]
    fn resolve_in_node(
        &mut self,
        plan: &PreparedTimelineClipInputPlan,
        batch: &TimelineTemporalDemandBatch,
        current: Option<&CpuColorFrame>,
        space: mondrian_core::WorkingColorSpace,
        ready: Option<&std::collections::HashMap<MediaPreviewKey, MediaPreviewFrame>>,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError> {
        let unavailable = |reason: String| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason }.into()
        };
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        plan.validate_source_demands(batch)?;
        let node = self.client.work.checked_clip_source_node(self.node, plan, space)?;
        if let Some(domain) = batch.title_image_domain() {
            let materialization =
                self.client.work.title_materialization(node, plan, space).map_err(unavailable)?;
            let coverage = batch.effect_demands().coverage_bytes();
            admit(coverage)?;
            return plan.prepare_sources(
                batch,
                space,
                &mut |demand, control| {
                    let TimelineTemporalSource::BasicTitle { title } = &demand.source else {
                        return Err(unavailable(
                            "title batch changed its original source family".into(),
                        ));
                    };
                    let request = PreviewTitleRasterRequest {
                        title: title.as_ref().clone(),
                        author_resolution: materialization.author_resolution(),
                        sample_aspect_ratio: materialization.sample_aspect_ratio(),
                        title_safe_margin: materialization.title_safe_margin(),
                        sampled_resolution: domain.producer_resolution(),
                        working_color_space: space,
                    };
                    let identity = request.identity();
                    let raster = self.client.fetch_title(
                        request,
                        batch.execution_request().cancellation().deadline(),
                        control,
                    )?;
                    if !raster.matches_request(identity)
                        || raster.diagnostics().face_fingerprint != domain.font_fingerprint()
                    {
                        return Err(unavailable(
                            "title pixels changed the original request or font".into(),
                        ));
                    }
                    let held = coverage
                        .checked_add(raster.retained_bytes())
                        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
                    domain
                        .image()
                        .materialize::<TitleInputError>(
                            &raster,
                            |bytes| {
                                admit(held.checked_add(bytes).ok_or(
                                    EffectTemporalExecutionError::SourceCoverageSizeOverflow,
                                ).map_err(TitleInputError::Execution)?)
                                .map_err(TitleInputError::Execution)
                            },
                            || {
                                control.check().map_err(|_| {
                                    TitleInputError::Execution(
                                        EffectTemporalExecutionError::Canceled,
                                    )
                                })
                            },
                        )
                        .map_err(|error| match error {
                            TitleInputError::Raster(error) => unavailable(error.to_string()),
                            TitleInputError::Execution(error) => error,
                        })
                },
                &mut |_| Ok(()),
                control,
            );
        }
        let current_source =
            plan.current_source().map_err(|error| unavailable(error.to_string()))?;
        let mut keys = Vec::new();
        for demand in batch.source_demands() {
            if matches!(demand.source, TimelineTemporalSource::SolidColor { .. })
                || (demand.source == current_source && current.is_some())
            {
                continue;
            }
            if !matches!(demand.source, TimelineTemporalSource::Media { .. }) {
                return Err(unavailable(
                    "historical nested source is not yet admitted".into(),
                ));
            }
            let key = self
                .client
                .work
                .source_key_for_plan(
                    node,
                    plan,
                    &demand.source,
                    batch.graph().image_scale_requirement(),
                )
                .map_err(unavailable)?;
            if !keys.contains(&key) {
                if keys.len() == MAX_SOURCE_REQUEST_FRAMES {
                    return Err(unavailable(
                        "plugin source dependency batch exceeds the host frame limit".into(),
                    ));
                }
                keys.push(key);
            }
        }
        if keys.is_empty() {
            return plan.prepare_available_sources(batch, current, space, admit, control);
        }
        let frames = if let Some(ready) = ready {
            keys.iter()
                .map(|key| {
                    ready.get(key).cloned().ok_or_else(|| {
                        unavailable(
                            "original child source inventory does not cover its batch".into(),
                        )
                    })
                })
                .collect::<Result<Vec<_>, _>>()?
        } else {
            self.client.fetch(
                keys.clone(),
                batch.execution_request().cancellation().deadline(),
                control,
            )?
        };
        // The prepared source owns its already-budgeted working allocation.
        let mut color = self.cpu.processor_input_color_session();
        plan.prepare_sources(
            batch,
            space,
            &mut |demand, control| {
                control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
                if demand.source == current_source
                    && let Some(frame) = current
                {
                    return Ok(frame.clone());
                }
                let key = self
                    .client
                    .work
                    .source_key_for_plan(
                        node,
                        plan,
                        &demand.source,
                        batch.graph().image_scale_requirement(),
                    )
                    .map_err(unavailable)?;
                let index =
                    keys.iter().position(|candidate| *candidate == key).ok_or_else(|| {
                        unavailable("source reply does not cover the original demand".into())
                    })?;
                let decoded = &frames[index];
                let source =
                    super::preview_viewer_plan::resolved_preview_media_frames(self.client.resolved)
                        .find(|input| decoded.confirms_resolved_input(input))
                        .unwrap_or(decoded);
                let frame = source
                    .working_frame_with_session(&mut color)
                    .map_err(|error| unavailable(error.to_string()))?;
                control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
                Ok(frame.frame)
            },
            admit,
            control,
        )
    }
}

impl PreviewProcessorSourceClient<'_> {
    /// Reference roots release current attribution as soon as each wave is
    /// consumed. Use the same bounded, deadline-aware transport as live inputs.
    pub(super) fn fetch_reference_frames(
        &mut self,
        keys: &[MediaPreviewKey],
        deadline: Option<Instant>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Vec<MediaPreviewFrame>, EffectTemporalExecutionError> {
        let mut policy = self.work.policy;
        if let MediaPreviewRequestIntent::Current(demand) = policy.intent {
            policy.intent = MediaPreviewRequestIntent::CurrentReference(demand);
        }
        self.fetch_media(keys.to_vec(), policy, deadline, control)
    }

    pub(super) fn fetch(
        &mut self,
        keys: Vec<MediaPreviewKey>,
        deadline: Option<Instant>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Vec<MediaPreviewFrame>, EffectTemporalExecutionError> {
        self.fetch_media(keys, self.work.policy, deadline, control)
    }

    fn fetch_media(
        &mut self,
        keys: Vec<MediaPreviewKey>,
        policy: PreviewMediaWorkPolicy,
        deadline: Option<Instant>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Vec<MediaPreviewFrame>, EffectTemporalExecutionError> {
        let unavailable = |reason: String| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason }.into()
        };
        if keys.is_empty() || keys.len() > MAX_SOURCE_REQUEST_FRAMES {
            return Err(unavailable("invalid source dependency batch size".into()));
        }
        self.fetch_source(policy, deadline, control, |reply| {
            PreviewProcessorSourceDemand::Media { ready: vec![None; keys.len()], keys, reply }
        })
    }

    /// Only Runtime owns the Store. Charge the actual decoded domains of this
    /// sample before any child or root can materialize working pixels.
    pub(super) fn reserve_auxiliary(
        &mut self,
        bytes: usize,
        projection: Option<&Arc<PreviewAuxiliaryProjectionContext>>,
        deadline: Option<Instant>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Option<PreviewAuxiliaryWorkReservation>, EffectTemporalExecutionError> {
        if bytes == 0 && projection.is_none() {
            return Ok(None);
        }
        self.fetch_source(self.work.policy, deadline, control, |reply| {
            PreviewProcessorSourceDemand::AuxiliaryWorkingSet {
                bytes,
                projection: projection.cloned(),
                reply,
            }
        })
    }

    pub(super) fn fetch_title(
        &mut self,
        request: PreviewTitleRasterRequest,
        deadline: Option<Instant>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<BasicTitleRasterFrame, EffectTemporalExecutionError> {
        self.fetch_source(self.work.policy, deadline, control, |reply| {
            PreviewProcessorSourceDemand::Title { request, reply }
        })
    }

    fn fetch_title_metadata(
        &mut self,
        request: PreviewTitleRasterRequest,
        deadline: Option<Instant>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_renderer::BasicTitleRasterMetadata, EffectTemporalExecutionError> {
        let identity = request.identity();
        let metadata = self.fetch_source(self.work.policy, deadline, control, |reply| {
            PreviewProcessorSourceDemand::TitleMetadata { request, reply }
        })?;
        if !metadata.matches_request(identity) {
            return Err(mondrian_effects::EffectExecutionError::InputUnavailable {
                reason: "title metadata changed its original request or font binding".into(),
            }
            .into());
        }
        Ok(metadata)
    }

    fn fetch_title_wave(
        &mut self,
        input: &mondrian_renderer::PreparedTimelineTemporalTitleInput,
        space: mondrian_core::WorkingColorSpace,
        deadline: Instant,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Vec<BasicTitleRasterFrame>, EffectTemporalExecutionError> {
        let count = input.source_samples().len();
        if count > MAX_SOURCE_REQUEST_FRAMES {
            return Err(mondrian_effects::EffectExecutionError::InputUnavailable {
                reason: "title source wave exceeds the original host frame limit".into(),
            }
            .into());
        }
        let materialization = input.materialization_contract();
        let mut held = count
            .checked_mul(std::mem::size_of::<BasicTitleRasterFrame>())
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        admit(held)?;
        let mut rasters: Vec<BasicTitleRasterFrame> = Vec::with_capacity(count);
        for (_, title) in input.source_samples() {
            control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
            let request = PreviewTitleRasterRequest {
                title: title.clone(),
                author_resolution: materialization.author_resolution(),
                sample_aspect_ratio: materialization.sample_aspect_ratio(),
                title_safe_margin: materialization.title_safe_margin(),
                sampled_resolution: input.producer_resolution(),
                working_color_space: space,
            };
            if let Some(raster) =
                rasters.iter().find(|raster| raster.matches_request(request.identity()))
            {
                rasters.push(raster.clone());
                continue;
            }
            let raster = self.fetch_title(request, Some(deadline), control)?;
            held = held
                .checked_add(raster.retained_bytes())
                .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
            admit(held)?;
            rasters.push(raster);
        }
        Ok(rasters)
    }

    /// Both source families retain the same original wait owner, transport
    /// backpressure and shortened deadline; replies keep their physical types.
    fn fetch_source<T>(
        &mut self,
        mut policy: PreviewMediaWorkPolicy,
        deadline: Option<Instant>,
        control: &mut EffectProcessorControl<'_>,
        demand: impl FnOnce(mpsc::SyncSender<SourceReply<T>>) -> PreviewProcessorSourceDemand,
    ) -> Result<T, EffectTemporalExecutionError> {
        let unavailable = |reason: String| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason }.into()
        };
        policy.deadline =
            [policy.deadline, deadline, control.deadline()].into_iter().flatten().min();
        let poll_wait = || {
            policy.deadline.map_or(SOURCE_WAIT_POLL, |deadline| {
                SOURCE_WAIT_POLL.min(deadline.saturating_duration_since(Instant::now()))
            })
        };
        let mut check = || {
            control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
            if policy.deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(EffectTemporalExecutionError::Canceled);
            }
            Ok(())
        };
        check()?;
        let (reply, receiver) = mpsc::sync_channel(1);
        let active = Arc::new(AtomicBool::new(true));
        let _owner = SourceWaitOwner(active.clone());
        let request = PreviewProcessorSourceRequest {
            scope: self.scope,
            policy,
            demand: demand(reply),
            active,
            retry_admission: false,
        };
        check()?;
        if self.resolved.is_empty()
            || !request.try_reply_from_resolved(
                super::preview_viewer_plan::resolved_preview_media_frames(self.resolved),
            )
        {
            let mut request = Box::new(request);
            loop {
                match (self.publish)(request) {
                    Ok(()) => break,
                    Err(mpsc::TrySendError::Full(back)) => {
                        request = back;
                        std::thread::park_timeout(poll_wait());
                        check()?;
                    }
                    Err(mpsc::TrySendError::Disconnected(_)) => {
                        check()?;
                        return Err(unavailable("source request transport disconnected".into()));
                    }
                }
            }
        }
        loop {
            check()?;
            match receiver.recv_timeout(poll_wait()) {
                Ok(reply) => {
                    // The producer and the invocation may settle during the
                    // same wait. Revalidate before consuming either reply.
                    check()?;
                    return reply.map_err(|reason| unavailable(reason.detail().to_owned()));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    check()?;
                    return Err(unavailable("source request owner retired".into()));
                }
            }
        }
    }
}

/// One original Preview node borrows the existing transport and CPU owner. The
/// shared renderer executes returned named work only after this source loan ends.
pub(crate) struct PreviewTimelineProcessorSources<'loan, 'transport> {
    client: &'loan mut PreviewProcessorSourceClient<'transport>,
    node: Option<
        &'loan mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
    >,
    cpu: mondrian_renderer::TimelineCpuVisualExecutionLease,
}

impl<'loan, 'transport> PreviewTimelineProcessorSources<'loan, 'transport> {
    pub(crate) fn new(
        client: &'loan mut PreviewProcessorSourceClient<'transport>,
        node: Option<
            &'loan mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
        >,
        cpu: mondrian_renderer::TimelineCpuVisualExecutionLease,
    ) -> Self {
        Self { client, node, cpu }
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_named(
        &mut self,
        binding: &mondrian_effects::EffectProcessorNamedInputBinding,
        slot: Option<u16>,
        request: mondrian_effects::EffectProcessorInputRequest,
        authority: &mondrian_renderer::TimelineFrameExecutionAuthority,
        space: mondrian_core::WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_effects::PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        let unavailable = |reason: String| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason }.into()
        };
        let scoped = control
            .input_scope::<mondrian_renderer::TimelineTransitionInputScope>()
            .and_then(|scope| scope.source_context().cloned());
        let root;
        let node = if let Some(context) = scoped.as_deref() {
            self.client.work.context_owner(self.node, context).map_err(unavailable)?;
            context
        } else {
            let original = self.node.ok_or_else(|| {
                unavailable("named Preview input has no original frame node".into())
            })?;
            self.client.work.validate_node(original).map_err(unavailable)?;
            root = original.source_context();
            &root
        };
        if space != node.color_context().working_color_space() {
            return Err(unavailable(
                "named source changed its original Preview working space".into(),
            ));
        }
        mondrian_renderer::PreparedTimelineCompositeInput::prepare_transition_from_context(
            node,
            binding,
            slot,
            request,
            self.cpu.clone(),
            &mut |element, plan, temporal, admit, control| {
                if temporal.is_some() {
                    return Err(unavailable(
                        "endpoint preparation cannot accept an extracted frame batch".into(),
                    ));
                }
                self.prepare_element(
                    node,
                    element,
                    plan,
                    authority,
                    request.deadline,
                    admit,
                    control,
                )
            },
            admit,
            control,
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn prepare_element(
        &mut self,
        node: &mondrian_renderer::PreparedVisualFrameSourceContext,
        element: &mondrian_renderer::TimelineRenderPlanElement,
        plan: &Arc<PreparedTimelineClipInputPlan>,
        authority: &mondrian_renderer::TimelineFrameExecutionAuthority,
        deadline: Instant,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_renderer::TimelineCompositeInputSource, EffectTemporalExecutionError> {
        let unavailable = |reason: String| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason }.into()
        };
        if let mondrian_renderer::TimelineRenderPlanElement::NestedSequence(nested) = element {
            return self.prepare_runtime_child(
                node,
                nested.placement,
                &nested.temporal_source(),
                plan,
                authority,
                deadline,
                admit,
                control,
            );
        }
        if let mondrian_renderer::TimelineRenderPlanElement::BasicTitle(title) = element {
            let cancellation = authority.cancellation().with_deadline(
                authority.cancellation().deadline().map_or(deadline, |own| own.min(deadline)),
            );
            let owner = plan.bind(&mondrian_renderer::TimelineFrameExecutionAuthority::new(
                authority.generation(),
                authority.continuity(),
                cancellation,
            ));
            if let Some(input) = mondrian_renderer::PreparedTimelineTemporalTitleInput::prepare(
                node.program(),
                title,
                &owner,
            )
            .map_err(|error| unavailable(error.to_string()))?
            {
                let raw = self.client.fetch_title_wave(
                    &input,
                    node.color_context().working_color_space(),
                    deadline,
                    admit,
                    control,
                )?;
                let batch = input
                    .bind_images(&owner, &raw, node.color_context().working_color_space())
                    .map_err(|error| unavailable(error.to_string()))?;
                return self.prepare_title_source(node, plan, &batch, &raw, admit, control);
            }
            let materialization = node.materialization_contract();
            let deadline =
                authority.cancellation().deadline().map_or(deadline, |own| own.min(deadline));
            let raster = self.client.fetch_title(
                PreviewTitleRasterRequest {
                    title: title.title.clone(),
                    author_resolution: materialization.author_resolution(),
                    sample_aspect_ratio: materialization.sample_aspect_ratio(),
                    title_safe_margin: materialization.title_safe_margin(),
                    sampled_resolution: node.execution_resolution(),
                    working_color_space: node.color_context().working_color_space(),
                },
                Some(deadline),
                control,
            )?;
            // The original title worker/cache owns source production.
            // Admit its shared pixels before retaining them as input work.
            admit(raster.retained_bytes())?;
            control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
            let processor_input_plan = title
                .effect_graph
                .requires_processor_input_service()
                .then(|| {
                    plan.as_ref()
                        .clone()
                        .with_title_raster(&raster, node.execution_resolution())
                        .map(Arc::new)
                        .map_err(|error| unavailable(error.to_string()))
                })
                .transpose()?;
            let source_to_display_affine = raster.sampled_source_to_author();
            let frame = raster.into_frame();
            let source_authoring = mondrian_core::Resolution {
                width: frame.descriptor().width,
                height: frame.descriptor().height,
            };
            return Ok(mondrian_renderer::TimelineCompositeInputSource::Pixels {
                placement: title.placement,
                frame,
                source_authoring,
                source_to_display_affine,
                processor_input_plan,
            });
        }
        let mondrian_renderer::TimelineRenderPlanElement::Media(media) = element else {
            return Err(unavailable(
                "Preview source has no admitted image recipe".into(),
            ));
        };
        let source = plan.current_source().map_err(|e| unavailable(e.to_string()))?;
        let key = self
            .client
            .work
            .source_key_in_context(
                self.client.work.context_owner(self.node, node).map_err(unavailable)?,
                node,
                plan,
                &source,
                media.effect_graph.image_scale_requirement(),
            )
            .map_err(unavailable)?;
        let deadline =
            authority.cancellation().deadline().map_or(deadline, |own| own.min(deadline));
        let frames = self.client.fetch(vec![key], Some(deadline), control)?;
        let frame = &frames[0];
        let peak = (frame.width() as usize)
            .checked_mul(frame.height() as usize)
            .and_then(|n| n.checked_mul(4 * std::mem::size_of::<[f32; 4]>()))
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        admit(peak.max(frame.reserved_cpu_bytes()))?;
        let mut color = self.cpu.processor_input_color_session();
        let working = frame
            .working_frame_with_session(&mut color)
            .map_err(|e| unavailable(e.to_string()))?;
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        Ok(mondrian_renderer::TimelineCompositeInputSource::Pixels {
            placement: media.placement,
            frame: working.frame,
            source_authoring: frame.logical_resolution(),
            source_to_display_affine: frame.source_to_display_affine(),
            processor_input_plan: media
                .effect_graph
                .requires_processor_input_service()
                .then(|| plan.clone()),
        })
    }

    fn prepare_title_source(
        &mut self,
        node: &mondrian_renderer::PreparedVisualFrameSourceContext,
        plan: &Arc<PreparedTimelineClipInputPlan>,
        batch: &TimelineTemporalDemandBatch,
        raw: &[BasicTitleRasterFrame],
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_renderer::TimelineCompositeInputSource, EffectTemporalExecutionError> {
        let unavailable = |reason: String| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason }.into()
        };
        let Some(domain) = batch.title_image_domain() else {
            if !batch.source_demands().is_empty() {
                return Err(unavailable("title work has no bound image domain".into()));
            }
            let frames = plan.prepare_sources(
                batch,
                node.color_context().working_color_space(),
                &mut |_, _| {
                    Err(unavailable(
                        "source-free title work requested pixels".into(),
                    ))
                },
                admit,
                control,
            )?;
            return mondrian_renderer::TimelineCompositeInputSource::temporal(
                batch,
                frames,
                plan.clone(),
                node.color_context().clone(),
                node.execution_resolution(),
                [1., 0., 0., 0., 1., 0.],
                admit,
            );
        };
        let extent = domain.image().extent();
        let image_bytes = (extent.width() as usize)
            .checked_mul(extent.height() as usize)
            .and_then(|n| n.checked_mul(std::mem::size_of::<[f32; 4]>()))
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        let raw_bytes = raw
            .iter()
            .try_fold(0usize, |n, raster| n.checked_add(raster.retained_bytes()))
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        let producer_peak = raw_bytes
            .checked_add(image_bytes)
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        let peak = batch
            .effect_demands()
            .coverage_bytes()
            .checked_add(producer_peak)
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        // Grant all retained raw replies, all source tiles and one temporary
        // common-plane image before any materialization. Each image retires as
        // prepare_sources copies its tile; no second raster cache is introduced.
        admit(peak)?;
        let materialization = node.materialization_contract();
        let space = node.color_context().working_color_space();
        let frames = plan.prepare_sources(
            batch,
            space,
            &mut |demand, control| {
                let TimelineTemporalSource::BasicTitle { title } = &demand.source else {
                    return Err(unavailable(
                        "title batch contains another source family".into(),
                    ));
                };
                let request = mondrian_renderer::basic_title_raster_request_identity(
                    title,
                    materialization.author_resolution(),
                    materialization.title_safe_margin(),
                    domain.producer_resolution(),
                    space,
                    materialization.sample_aspect_ratio(),
                );
                let raster = raw
                    .iter()
                    .find(|raster| {
                        raster.matches_request(request)
                            && raster.diagnostics().face_fingerprint == domain.font_fingerprint()
                    })
                    .ok_or_else(|| {
                        unavailable("original title replies do not cover the frozen request".into())
                    })?;
                domain
                    .image()
                    .materialize::<TitleInputError>(
                        raster,
                        |_| Ok(()), // The complete peak was granted above.
                        || {
                            control.check().map_err(|_| {
                                TitleInputError::Execution(EffectTemporalExecutionError::Canceled)
                            })
                        },
                    )
                    .map_err(|error| match error {
                        TitleInputError::Raster(error) => unavailable(error.to_string()),
                        TitleInputError::Execution(error) => error,
                    })
            },
            &mut |bytes| {
                admit(
                    bytes
                        .checked_add(producer_peak)
                        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
                )
            },
            control,
        )?;
        mondrian_renderer::TimelineCompositeInputSource::temporal(
            batch,
            frames,
            plan.clone(),
            node.color_context().clone(),
            mondrian_core::Resolution { width: extent.width(), height: extent.height() },
            domain.image().sampled_source_to_author(),
            admit,
        )
    }
}

// Preserve cancellation separately from a producer's raster failure.
enum TitleInputError {
    Raster(mondrian_renderer::BasicTitleRasterError),
    Execution(EffectTemporalExecutionError),
}
impl From<mondrian_renderer::BasicTitleRasterError> for TitleInputError {
    fn from(error: mondrian_renderer::BasicTitleRasterError) -> Self {
        Self::Raster(error)
    }
}

impl mondrian_renderer::TimelineProcessorSources for PreviewTimelineProcessorSources<'_, '_> {
    fn prepare_adjustment_backdrop(
        &mut self,
        plan: &Arc<PreparedTimelineClipInputPlan>,
        image: mondrian_effects::EffectProcessorInputImage,
        authority: &mondrian_renderer::TimelineFrameExecutionAuthority,
        deadline: Instant,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_effects::PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        let (owner, context) =
            self.client.work.clip_context(self.node, plan).map_err(|reason| {
                mondrian_effects::EffectExecutionError::InputUnavailable { reason }
            })?;
        let mut producer =
            PreviewTimelineProcessorSources::new(self.client, Some(owner), self.cpu.clone());
        mondrian_renderer::PreparedTimelineCompositeInput::prepare_adjustment_backdrop(
            &context,
            plan,
            image,
            deadline,
            self.cpu.clone(),
            &mut |element, scope, _, admit, control| {
                producer.prepare_element(
                    &context, element, scope, authority, deadline, admit, control,
                )
            },
            admit,
            control,
        )
    }

    fn prepare_picture_source(
        &mut self,
        plan: &Arc<PreparedTimelineClipInputPlan>,
        element: &mondrian_renderer::TimelineRenderPlanElement,
        read_pixels: bool,
        authority: &mondrian_renderer::TimelineFrameExecutionAuthority,
        deadline: Instant,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<TimelinePictureSource, EffectTemporalExecutionError> {
        let (owner, context) =
            self.client.work.clip_context(self.node, plan).map_err(|reason| {
                mondrian_effects::EffectExecutionError::InputUnavailable { reason }
            })?;
        let mut producer =
            PreviewTimelineProcessorSources::new(self.client, Some(owner), self.cpu.clone());
        if let mondrian_renderer::TimelineRenderPlanElement::Media(media) = element {
            let authority = mondrian_renderer::TimelineFrameExecutionAuthority::new(
                authority.generation(),
                authority.continuity(),
                authority.cancellation().with_deadline(deadline),
            );
            let attempt = plan.bind(&authority);
            let unavailable = |error: mondrian_renderer::TimelineTemporalPreparationError| {
                mondrian_effects::EffectExecutionError::InputUnavailable {
                    reason: error.to_string(),
                }
            };
            if let Some(input) = mondrian_renderer::PreparedTimelineTemporalMediaInput::prepare(
                context.program(),
                media,
                &attempt,
            )
            .map_err(unavailable)?
            {
                let mut ready = std::collections::HashMap::new();
                let mut retained = 0usize;
                let domain = if input.source_samples().len() == 0 {
                    (
                        attempt.frame_extent(),
                        context
                            .materialization_contract()
                            .image_sampling(context.execution_resolution())
                            .map_err(|error| unavailable(error.into()))?,
                    )
                } else {
                    producer.prepare_temporal_media_domain(
                        &context,
                        plan,
                        &input,
                        &mut ready,
                        &mut retained,
                        deadline,
                        admit,
                        control,
                    )?
                };
                let batch = input.bind_image_domain(&attempt, domain).map_err(unavailable)?;
                let frames = if read_pixels {
                    retained = retained
                        .checked_add(
                            ready
                                .capacity()
                                .checked_mul(
                                    std::mem::size_of::<(MediaPreviewKey, MediaPreviewFrame)>() * 2,
                                )
                                .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
                        )
                        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
                    let mut with_ready = |bytes: usize| {
                        admit(
                            retained
                                .checked_add(bytes)
                                .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
                        )
                    };
                    Some(producer.resolve_in_node(
                        plan,
                        &batch,
                        None,
                        context.color_context().working_color_space(),
                        Some(&ready),
                        &mut with_ready,
                        control,
                    )?)
                } else {
                    None
                };
                drop(ready);
                return batch.prepare_named_picture(plan, frames, admit);
            }
        }
        if let mondrian_renderer::TimelineRenderPlanElement::NestedSequence(nested) = element {
            let definitions = producer.client.work.source_definitions.clone().ok_or_else(|| {
                mondrian_effects::EffectExecutionError::InputUnavailable {
                    reason: "Preview child definitions were not captured".into(),
                }
            })?;
            if let Some(source) = plan.prepare_temporal_nested_picture(
                nested,
                &context,
                definitions.policy,
                |id| definitions.program(id),
                authority,
                deadline,
                read_pixels,
                &mut |demand, admit, control| {
                    producer.prepare_runtime_child(
                        &context,
                        demand.placement,
                        &demand.source,
                        plan,
                        authority,
                        deadline,
                        admit,
                        control,
                    )
                },
                admit,
                control,
            )? {
                return Ok(source);
            }
        }
        producer
            .prepare_element(&context, element, plan, authority, deadline, admit, control)
            .map(TimelinePictureSource::Raw)
    }

    fn validate_clip_scope(
        &mut self,
        plan: &PreparedTimelineClipInputPlan,
        space: mondrian_core::WorkingColorSpace,
    ) -> Result<(), EffectTemporalExecutionError> {
        let unavailable = |reason: &str| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason: reason.into() }
                .into()
        };
        let context = plan
            .source_context()
            .ok_or_else(|| unavailable("recursive Clip has no frozen Preview context"))?;
        self.client.work.context_owner(self.node, context).map_err(|reason| {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason }
        })?;
        if !plan.belongs_to_frame(context.program(), context.execution_request())
            || space != context.color_context().working_color_space()
        {
            return Err(unavailable(
                "recursive Clip changed its original Preview frame or color",
            ));
        }
        Ok(())
    }

    fn prepare_clip_source(
        &mut self,
        plan: &PreparedTimelineClipInputPlan,
        batch: &TimelineTemporalDemandBatch,
        authority: &mondrian_renderer::TimelineFrameExecutionAuthority,
        space: mondrian_core::WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Option<mondrian_effects::PreparedEffectProcessorInput>, EffectTemporalExecutionError>
    {
        let [demand] = batch.source_demands() else {
            return Ok(None);
        };
        if !matches!(demand.source, TimelineTemporalSource::NestedSequence { .. }) {
            return Ok(None);
        }
        let unavailable = |reason: &str| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason: reason.into() }
                .into()
        };
        plan.validate_source_demands(batch)?;
        let (original, node) =
            self.client.work.clip_context(self.node, plan).map_err(|reason| {
                mondrian_effects::EffectExecutionError::InputUnavailable { reason }
            })?;
        if space != node.color_context().working_color_space() {
            return Err(unavailable(
                "raw child changed its original Preview context",
            ));
        }
        let deadline = batch
            .execution_request()
            .cancellation()
            .deadline()
            .ok_or_else(|| unavailable("raw child has no bounded input deadline"))?;
        let scope_bytes =
            std::mem::size_of::<PreparedTimelineClipInputPlan>() + 2 * std::mem::size_of::<usize>();
        admit(scope_bytes)?;
        let plan = Arc::new(plan.clone());
        // Ordinary Clip fallback retains the whole original closure instead of
        // a named-Transition node. Reborrow that same owner for child preparation;
        // no reconstructed node or mutable anchor state escapes this callback.
        let mut producer =
            PreviewTimelineProcessorSources::new(self.client, Some(original), self.cpu.clone());
        let source = producer.prepare_runtime_child(
            &node,
            demand.placement,
            &demand.source,
            &plan,
            authority,
            deadline,
            &mut |bytes| {
                admit(
                    scope_bytes
                        .checked_add(bytes)
                        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
                )
            },
            control,
        )?;
        source
            .into_raw_processor_input(
                batch.execution_request().output_time(),
                batch.execution_request().output_frame_seed(),
                space,
                admit,
            )
            .map(Some)
    }

    fn title_metadata(
        &mut self,
        plan: &PreparedTimelineClipInputPlan,
        title: &mondrian_core::EvaluatedBasicTitle,
        producer_resolution: mondrian_core::Resolution,
        space: mondrian_core::WorkingColorSpace,
        deadline: Instant,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_renderer::BasicTitleRasterMetadata, EffectTemporalExecutionError> {
        let materialization = self
            .client
            .work
            .title_materialization(self.node, plan, space)
            .map_err(
                |reason| mondrian_effects::EffectExecutionError::InputUnavailable { reason },
            )?;
        self.client.fetch_title_metadata(
            PreviewTitleRasterRequest {
                title: title.clone(),
                author_resolution: materialization.author_resolution(),
                sample_aspect_ratio: materialization.sample_aspect_ratio(),
                title_safe_margin: materialization.title_safe_margin(),
                sampled_resolution: producer_resolution,
                working_color_space: space,
            },
            Some(deadline),
            control,
        )
    }

    fn attest_current_clip_raster(
        &self,
        plan: &PreparedTimelineClipInputPlan,
        space: mondrian_core::WorkingColorSpace,
    ) -> Result<bool, EffectTemporalExecutionError> {
        self.client.work.checked_clip_source_node(self.node, plan, space)?;
        Ok(true)
    }

    fn resolve_clip(
        &mut self,
        plan: &PreparedTimelineClipInputPlan,
        batch: &TimelineTemporalDemandBatch,
        current: Option<&CpuColorFrame>,
        space: mondrian_core::WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError> {
        self.resolve_in_node(plan, batch, current, space, None, admit, control)
    }

    fn prepare_transition_input(
        &mut self,
        binding: &mondrian_effects::EffectProcessorNamedInputBinding,
        slot: u16,
        request: mondrian_effects::EffectProcessorInputRequest,
        authority: &mondrian_renderer::TimelineFrameExecutionAuthority,
        space: mondrian_core::WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_effects::PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        self.prepare_named(
            binding,
            Some(slot),
            request,
            authority,
            space,
            admit,
            control,
        )
    }

    fn prepare_transition_backdrop(
        &mut self,
        binding: &mondrian_effects::EffectProcessorNamedInputBinding,
        request: mondrian_effects::EffectProcessorInputRequest,
        authority: &mondrian_renderer::TimelineFrameExecutionAuthority,
        space: mondrian_core::WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_effects::PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        self.prepare_named(binding, None, request, authority, space, admit, control)
    }
}

#[cfg(test)]
#[path = "preview_processor_sources_tests.rs"]
mod tests;
