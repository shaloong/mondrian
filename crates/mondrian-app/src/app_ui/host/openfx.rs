use super::*;
use crate::app_ui::{openfx_overlay_paint, openfx_pointer, shell};

impl AppUiHost {
    /// Qualify an action for a native effect observed on the actually visible
    /// picture. The caller must still resolve this provenance through
    /// the resident processor before sending plugin actions.
    pub fn presented_native_effect_frame(
        &self,
        occurrence: mondrian_effects::EffectProcessorOccurrenceId,
    ) -> Option<crate::openfx_host::OpenFxNativeFrameIdentity> {
        self.presented_openfx_frame(occurrence).map(|frame| frame.origin())
    }

    /// Sampled layer placement from the same presentation as the native frame.
    pub fn presented_openfx_layer_projection(
        &self,
        occurrence: mondrian_effects::EffectProcessorOccurrenceId,
    ) -> Option<OpenFxViewerLayerProjection> {
        self.presented_openfx_frame(occurrence)?.projection()
    }

    pub(super) fn presented_openfx_frame(
        &self,
        occurrence: mondrian_effects::EffectProcessorOccurrenceId,
    ) -> Option<crate::app::preview_viewer_overlay::PresentedOpenFxFrame> {
        let visible = self.window_preview_state.borrow();
        let state = self.app_state.borrow();
        WindowPreviewSnapshot::new(&visible, self.preview_service.as_ref())
            .presented_openfx_frame(&state, occurrence)
    }

    /// Reconcile one selected Effect against the actual visible frame. This
    /// runs on the paint turn; the existing Preview event wakes it on delivery.
    pub(crate) fn update_selected_openfx_overlay(
        &mut self,
        theme: &mondrian_ui_theme::Theme,
        pixels_per_point: f32,
    ) {
        let selected = self.selected_openfx_occurrence();
        let binding = selected.and_then(|occurrence| {
            self.openfx_overlay_binding(
                occurrence,
                openfx_overlay_paint::palette(theme),
                pixels_per_point,
            )
        });
        let Some(binding) = binding else {
            self.reset_selected_openfx_overlay();
            return;
        };
        if self.openfx_overlay_selection.as_ref().map(|selection| &selection.binding)
            != Some(&binding)
        {
            self.reset_selected_openfx_overlay();
            if self.preview_service.submit_viewer_overlay_draw(binding.clone()) {
                self.openfx_overlay_selection = Some(SelectedOpenFxOverlay {
                    binding,
                    projection: None,
                    persistent_revision: 0,
                    raster: None,
                });
            }
            return;
        }
        let Some(draw) = self.preview_service.take_viewer_overlay_draw(&binding) else {
            return;
        };
        let mut redraw = false;
        let mut overlay = None;
        let mut pointer_projection = None;
        let mut raster = None;
        if let Some(projection) = draw.projection {
            use crate::app_ui::openfx_overlay_paint::OpenFxCanvasOverlay;
            use crate::openfx_host::OverlayResult;
            let (prepared, requested) = match draw.completion.result {
                OverlayResult::Drawn { commands, redraw } => (
                    OpenFxCanvasOverlay::new(
                        binding.texture_key.clone(),
                        projection,
                        commands,
                        theme.typography.small.font_size,
                    ),
                    redraw,
                ),
                OverlayResult::RasterDrawn { redraw } => {
                    let prepared = draw.completion.raster.map(|pixels| {
                        let (paint, upload) = OpenFxCanvasOverlay::new_raster(
                            binding.texture_key.clone(),
                            projection,
                            pixels,
                        );
                        raster = Some(upload);
                        paint
                    });
                    (prepared, redraw)
                }
                _ => (None, false),
            };
            overlay = prepared.map(|overlay| {
                Box::new(overlay) as Box<dyn mondrian_ui_widgets::ViewerCanvasOverlay>
            });
            pointer_projection = overlay.as_ref().map(|_| projection);
            redraw = requested && overlay.is_some();
        }
        self.publish_selected_openfx_feedback(&binding, draw.completion.feedback);
        let installed = shell::set_viewer_canvas_overlay(&mut self.root, &mut overlay);
        if let Some(selection) = &mut self.openfx_overlay_selection {
            selection.projection = installed.then_some(pointer_projection).flatten();
            selection.raster = installed.then_some(raster).flatten();
        }
        if installed && redraw {
            self.preview_service.submit_viewer_overlay_draw(binding);
        }
    }

    pub(in crate::app_ui) fn selected_openfx_overlay_raster(
        &self,
    ) -> Option<&openfx_overlay_paint::OverlayTextureUpload> {
        self.openfx_overlay_selection.as_ref()?.raster.as_ref()
    }

    pub(in crate::app_ui) fn discard_openfx_overlay_raster(&mut self) {
        if let Some(selection) = &mut self.openfx_overlay_selection {
            selection.projection = None;
            selection.raster = None;
            self.preview_service.cancel_viewer_overlay_draw();
            shell::set_viewer_canvas_overlay(&mut self.root, &mut None);
        }
    }

    fn selected_openfx_occurrence(&self) -> Option<mondrian_effects::EffectProcessorOccurrenceId> {
        let state = self.app_state.borrow();
        (self.mode == AppUiMode::Workspace
            && !state.is_playing()
            && state.gallery_comparison().is_none())
        .then(|| state.primary_selected_effect())
        .flatten()
        .filter(|selection| selection.clip.is_video_track)
        .map(|selection| selection.effect_id.into())
    }

    pub(in crate::app_ui) fn openfx_pointer_target(
        &self,
        pixels_per_point: f32,
    ) -> Option<(
        crate::app::preview_viewer_overlay::ViewerOverlayBinding,
        crate::app::preview_viewer_overlay::OpenFxViewerCanonicalProjection,
    )> {
        let selection = self.current_openfx_overlay_selection(pixels_per_point)?;
        Some((selection.binding.clone(), selection.projection?))
    }

    fn current_openfx_overlay_selection(
        &self,
        pixels_per_point: f32,
    ) -> Option<&SelectedOpenFxOverlay> {
        let selection = self.openfx_overlay_selection.as_ref()?;
        let binding = self.openfx_overlay_binding(
            self.selected_openfx_occurrence()?,
            selection.binding.palette,
            pixels_per_point,
        )?;
        (binding == selection.binding).then_some(selection)
    }

    pub(in crate::app_ui) fn submit_openfx_pointer_input(
        &self,
        binding: &crate::app::preview_viewer_overlay::ViewerOverlayBinding,
        input: crate::openfx_host::OverlayInput,
    ) -> Option<crate::app::preview_viewer_overlay::ViewerOverlayInputReply> {
        self.preview_service.submit_viewer_overlay_input(binding.clone(), input)
    }

    pub(in crate::app_ui) fn openfx_pointer_author_target(
        &self,
    ) -> Option<openfx_pointer::ViewerParameterEditTarget> {
        let state = self.app_state.borrow();
        self.selected_openfx_occurrence()?;
        if state.project_lifecycle_blocks_actions() {
            return None;
        }
        let selected = state.primary_selected_effect()?;
        let view = state
            .native_visual_author_view(
                state.active_sequence_id()?,
                selected.clip.clip_id,
                selected.effect_id,
            )
            .ok()?;
        let timeline_time = state.current_timeline_time().ok()??;
        Some(openfx_pointer::ViewerParameterEditTarget { view, timeline_time })
    }

    pub(in crate::app_ui) fn openfx_control_deadline(&self) -> Option<Instant> {
        self.live_openfx_edit
            .as_ref()
            .and_then(|edit| edit.awaiting_frame)
            .into_iter()
            .chain(self.pending_openfx_state_command.as_ref().map(|pending| pending.deadline))
            .chain(
                self.app_state
                    .borrow()
                    .has_standard_openfx_catalog_work()
                    .then(|| Instant::now() + Duration::from_millis(25)),
            )
            .min()
    }

    fn apply_live_openfx_edits(
        &mut self,
        owner: LiveOpenFxEditOwner,
        initial: openfx_pointer::ViewerParameterEditTarget,
        edits: Vec<crate::openfx_host::OverlayParameterEdit>,
        keys: &[crate::openfx_host::OpenFxKeyEdit],
        edit_label: Option<String>,
        ending: bool,
    ) -> mondrian_core::Result<bool> {
        if owner == LiveOpenFxEditOwner::Pointer
            && edits.is_empty()
            && keys.is_empty()
            && self.live_openfx_edit.is_none()
        {
            return Ok(false);
        }
        let changed = {
            let mut state = self.app_state.borrow_mut();
            if self.live_openfx_edit.is_none() {
                let id = mondrian_core::AuthoringGestureId::new();
                if !state.begin_native_viewer_parameter_gesture(id, &initial.view)? {
                    return Err(openfx_live_edit_error(
                        "could not acquire the sequence gesture",
                    ));
                }
                self.live_openfx_edit =
                    Some(LiveOpenFxEdit { id, owner, target: initial, awaiting_frame: None });
            }
            let active = self.live_openfx_edit.as_mut().unwrap();
            let view = &active.target.view;
            if active.owner != owner
                || state.project_lifecycle_blocks_actions()
                || !state.native_visual_author_view_is_current(view)
                || state.current_timeline_time()? != Some(active.target.timeline_time)
                || state.native_viewer_parameter_gesture() != Some(active.id)
            {
                return Err(openfx_live_edit_error(
                    "the captured authoring target changed",
                ));
            }
            let effect = state
                .active_sequence()
                .and_then(|sequence| sequence.find_clip(view.clip_id()))
                .and_then(|clip| clip.effects.iter().find(|effect| effect.id == view.effect_id()))
                .ok_or_else(|| openfx_live_edit_error("the edited effect is absent"))?;
            let (writes, keys) =
                crate::openfx_effect::lower_native_parameter_edits(effect, edits, keys)?;
            let changed = state.update_native_viewer_parameter_gesture(
                active.id,
                view,
                &writes,
                &keys,
                edit_label.as_deref(),
            )?;
            if ending {
                state.settle_native_viewer_parameter_gesture(active.id, true)?;
                self.live_openfx_edit = None;
            } else if changed {
                active.target.view = state.native_visual_author_view(
                    view.sequence_id(),
                    view.clip_id(),
                    view.effect_id(),
                )?;
                // Bound a lost/failed Preview without extending any worker deadline.
                if owner == LiveOpenFxEditOwner::Pointer {
                    active.awaiting_frame = Some(Instant::now() + Duration::from_secs(2));
                }
            }
            changed
        };
        if changed {
            self.mark_dirty();
        }
        Ok(changed)
    }

    pub(in crate::app_ui) fn cancel_live_openfx_edits(&mut self) {
        if let Some(active) = &self.live_openfx_edit {
            let result = self
                .app_state
                .borrow_mut()
                .settle_native_viewer_parameter_gesture(active.id, false);
            match result {
                Ok(()) => {
                    self.live_openfx_edit = None;
                    self.mark_dirty();
                }
                Err(error) => tracing::warn!(%error, "could not restore the OpenFX Viewer gesture"),
            }
        }
    }

    fn cancel_owned_openfx_edits(&mut self, owner: LiveOpenFxEditOwner) -> bool {
        if self.live_openfx_edit.as_ref().is_some_and(|active| active.owner == owner) {
            self.cancel_live_openfx_edits();
            true
        } else {
            false
        }
    }

    pub(in crate::app_ui) fn cancel_openfx_keyboard_edits(
        &mut self,
        scope: std::num::NonZeroU64,
    ) -> bool {
        self.cancel_owned_openfx_edits(LiveOpenFxEditOwner::Keyboard(scope))
    }

    pub(in crate::app_ui) fn openfx_keyboard_group_is_current(
        &self,
        scope: std::num::NonZeroU64,
    ) -> bool {
        self.live_openfx_edit.as_ref().is_some_and(|active| {
            active.owner == LiveOpenFxEditOwner::Keyboard(scope)
                && self.openfx_pointer_author_target().as_ref() == Some(&active.target)
                && self.app_state.borrow().native_viewer_parameter_gesture() == Some(active.id)
        })
    }

    #[cfg(test)]
    pub(in crate::app_ui) fn poll_openfx_pointer(
        &mut self,
        pointer: &mut openfx_pointer::OpenFxPointer,
        density: f32,
        preempted: bool,
    ) -> (Vec<mondrian_ui_core::types::UiEvent>, bool) {
        let output = self.poll_openfx_pointer_session(pointer, density, preempted);
        (output.replay, output.repaint)
    }

    pub(in crate::app_ui) fn cancel_openfx_pointer_edits(&mut self) -> bool {
        self.cancel_owned_openfx_edits(LiveOpenFxEditOwner::Pointer)
    }

    pub(in crate::app_ui) fn poll_openfx_pointer_session(
        &mut self,
        pointer: &mut openfx_pointer::OpenFxPointer,
        density: f32,
        preempted: bool,
    ) -> OpenFxPointerOutcome {
        use crate::openfx_host::{OverlayPenPhase, OverlayResult};
        let Some(binding) = pointer.binding().cloned() else {
            let restored = self.cancel_owned_openfx_edits(LiveOpenFxEditOwner::Pointer);
            return OpenFxPointerOutcome { repaint: restored, ..Default::default() };
        };
        // Draw may go stale while the worker waits for the writeback receipt
        // from this same Pen action. Keep the gesture's frozen projection
        // while its actual frame and presentation still own the pointer.
        let current = self.current_openfx_overlay_selection(density);
        let bound_frame_is_current = current.is_some_and(|selection| selection.binding == binding);
        if preempted || pointer.is_cancelled() {
            pointer.cancel();
        } else if let Some(active) = self
            .live_openfx_edit
            .as_ref()
            .filter(|active| active.owner == LiveOpenFxEditOwner::Pointer)
        {
            if self.openfx_pointer_author_target().as_ref() != Some(&active.target)
                || self.app_state.borrow().native_viewer_parameter_gesture() != Some(active.id)
                || density != binding.pixels_per_point
            {
                pointer.cancel();
            } else if let Some(deadline) = active.awaiting_frame {
                match current
                    .and_then(|selection| Some((&selection.binding, selection.projection?)))
                {
                    Some((replacement, projection))
                        if replacement.frame.origin() != binding.frame.origin() =>
                    {
                        if replacement.occurrence == binding.occurrence
                            && replacement.frame.worker() == binding.frame.worker()
                            && replacement.frame.origin().same_instance(binding.frame.origin())
                            && replacement.presentation == binding.presentation
                            && replacement.frame.projection() == binding.frame.projection()
                        {
                            pointer.rebind(replacement.clone(), projection);
                            self.live_openfx_edit.as_mut().unwrap().awaiting_frame = None;
                        } else {
                            pointer.cancel();
                        }
                    }
                    _ if Instant::now() < deadline => return OpenFxPointerOutcome::default(),
                    _ => pointer.cancel(),
                }
            } else if !bound_frame_is_current {
                pointer.cancel();
            }
        } else if !bound_frame_is_current {
            pointer.cancel();
        }
        if pointer.is_cancelled() {
            self.cancel_owned_openfx_edits(LiveOpenFxEditOwner::Pointer);
        }
        let output =
            pointer.poll(&mut |binding, input| self.submit_openfx_pointer_input(binding, input));
        let mut repaint = false;
        let mut authored = false;
        let mut interrupted = output.interrupted;
        if let Some((binding, mut completion, author)) = output.completion {
            if let (Some(phase), Some(author), OverlayResult::Input { edits, edit_label, .. }) =
                (output.live_phase, author, &mut completion.result)
            {
                match self.apply_live_openfx_edits(
                    LiveOpenFxEditOwner::Pointer,
                    author,
                    std::mem::take(edits),
                    &completion.keys,
                    edit_label.take(),
                    matches!(phase, OverlayPenPhase::Up),
                ) {
                    Ok(changed) => {
                        authored = changed;
                        if changed {
                            self.confirm_openfx_viewer_edit(
                                &binding,
                                completion
                                    .feedback
                                    .as_ref()
                                    .map(|feedback| feedback.action_sequence),
                            );
                        } else {
                            self.finish_openfx_pointer_input(binding, completion, None);
                        }
                        // Even a net-zero reply may have a queued move or release.
                        repaint = true;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "OpenFX Viewer edit stopped");
                        pointer.cancel();
                        interrupted = true;
                        repaint = true;
                    }
                }
            } else {
                repaint = self.finish_openfx_pointer_input(binding, completion, None);
            }
        }
        if pointer.is_cancelled() {
            repaint |= self.cancel_owned_openfx_edits(LiveOpenFxEditOwner::Pointer);
        }
        OpenFxPointerOutcome {
            replay: output.replay,
            repaint,
            authored,
            interrupted,
        }
    }

    pub(super) fn commit_openfx_pointer_edits(
        &self,
        target: openfx_pointer::ViewerParameterEditTarget,
        edits: Vec<crate::openfx_host::OverlayParameterEdit>,
    ) -> mondrian_core::Result<bool> {
        self.commit_openfx_parameter_edits(target, edits, &[], None)
            .map(|commit| commit.is_some_and(|commit| commit.changed))
    }

    fn commit_openfx_parameter_edits(
        &self,
        target: openfx_pointer::ViewerParameterEditTarget,
        edits: Vec<crate::openfx_host::OverlayParameterEdit>,
        keys: &[crate::openfx_host::OpenFxKeyEdit],
        label: Option<&str>,
    ) -> mondrian_core::Result<Option<OpenFxParameterCommit>> {
        let mut state = self.app_state.borrow_mut();
        if state.project_lifecycle_blocks_actions()
            || !state.native_visual_author_view_is_current(&target.view)
            || state.current_timeline_time()? != Some(target.timeline_time)
        {
            return Ok(None);
        }
        let clip_id = target.view.clip_id();
        let effect_id = target.view.effect_id();
        let Some(effect) = state
            .active_sequence()
            .and_then(|sequence| sequence.find_clip(clip_id))
            .and_then(|clip| clip.effects.iter().find(|effect| effect.id == effect_id))
        else {
            return Ok(None);
        };
        let (mut writes, keys) =
            crate::openfx_effect::lower_native_parameter_edits(effect, edits, keys)?;
        let resources_resolved = resolve_openfx_resources(&state, &mut writes)?;
        let changed = state.set_effect_parameter_values_and_keys(
            clip_id,
            effect_id,
            &writes,
            &keys,
            label.unwrap_or("调整特效属性"),
        )?;
        Ok(Some(OpenFxParameterCommit { changed, resources_resolved }))
    }

    fn commit_openfx_transition_edits(
        &self,
        target: &OpenFxTransitionAuthor,
        edits: Vec<crate::openfx_host::OverlayParameterEdit>,
        keys: &[crate::openfx_host::OpenFxKeyEdit],
    ) -> mondrian_core::Result<Option<OpenFxParameterCommit>> {
        let mut state = self.app_state.borrow_mut();
        if !target.is_current(&state)? {
            return Ok(None);
        }
        let Some(transition) = state.active_sequence().and_then(|sequence| {
            sequence.video_transitions.iter().find(|entry| entry.id == target.transition)
        }) else {
            return Ok(None);
        };
        let (mut writes, keys) = crate::openfx_effect::lower_native_parameter_edits(
            crate::openfx_effect::OpenFxParameterOwner::Transition(transition),
            edits,
            keys,
        )?;
        let resources_resolved = resolve_openfx_resources(&state, &mut writes)?;
        let changed = state.set_video_transition_parameter_values_and_keys(
            target.transition,
            &writes,
            &keys,
        )?;
        Ok(Some(OpenFxParameterCommit { changed, resources_resolved }))
    }

    fn confirm_openfx_viewer_edit(
        &self,
        binding: &crate::app::preview_viewer_overlay::ViewerOverlayBinding,
        action_sequence: Option<u64>,
    ) {
        if let Some(action_sequence) = action_sequence {
            let state = self.app_state.borrow();
            let snapshot = state.preview_execution_snapshot(Instant::now());
            self.preview_service
                .confirm_viewer_overlay_edit(&snapshot, binding, action_sequence);
        }
    }

    pub(in crate::app_ui) fn finish_openfx_pointer_input(
        &mut self,
        binding: crate::app::preview_viewer_overlay::ViewerOverlayBinding,
        completion: crate::openfx_host::OpenFxOverlayCompletion,
        author: Option<openfx_pointer::ViewerParameterEditTarget>,
    ) -> bool {
        use crate::openfx_host::OverlayResult;
        let action_sequence = completion.feedback.as_ref().map(|feedback| feedback.action_sequence);
        self.publish_selected_openfx_feedback(&binding, completion.feedback);
        match completion.result {
            OverlayResult::Input { redraw, edits, .. }
                if (redraw || author.is_some() && !edits.is_empty())
                    && self
                        .openfx_pointer_target(binding.pixels_per_point)
                        .is_some_and(|(current, _)| current == binding) =>
            {
                if let Some(author) = author
                    && binding.occurrence == author.view.effect_id().into()
                    && !edits.is_empty()
                {
                    match self.commit_openfx_pointer_edits(author, edits) {
                        Ok(true) => {
                            self.confirm_openfx_viewer_edit(&binding, action_sequence);
                            self.mark_dirty();
                            return true;
                        }
                        Ok(false) => {}
                        Err(error) => {
                            tracing::warn!(%error, "OpenFX Viewer parameter edit rejected")
                        }
                    }
                }
                if redraw {
                    self.preview_service.submit_viewer_overlay_draw(binding);
                }
                redraw
            }
            OverlayResult::Closed { .. } => {
                self.reset_selected_openfx_overlay();
                true
            }
            _ => false,
        }
    }

    pub(in crate::app_ui) fn finish_openfx_key_input(
        &mut self,
        binding: &crate::app::preview_viewer_overlay::ViewerOverlayBinding,
        completion: crate::openfx_host::OpenFxOverlayCompletion,
        author: Option<openfx_pointer::ViewerParameterEditTarget>,
        scope: Option<std::num::NonZeroU64>,
    ) -> mondrian_core::Result<bool> {
        use crate::openfx_host::{OverlayKeyEditGroup, OverlayResult};
        let action_sequence = completion.feedback.as_ref().map(|feedback| feedback.action_sequence);
        self.publish_selected_openfx_feedback(binding, completion.feedback);
        let OverlayResult::Input { status, redraw, edits, edit_label, key_edit_group } =
            completion.result
        else {
            return Ok(false);
        };
        let author = author.filter(|author| binding.occurrence == author.view.effect_id().into());
        let changed = if let Some(group) = key_edit_group {
            let (Some(scope), Some(author)) = (scope, author) else {
                return Err(openfx_live_edit_error(
                    "keyboard edit group lost its authoring target",
                ));
            };
            self.apply_live_openfx_edits(
                LiveOpenFxEditOwner::Keyboard(scope),
                author,
                edits,
                &completion.keys,
                edit_label,
                group == OverlayKeyEditGroup::End,
            )?
        } else if status == 0
            && let Some(author) = author
            && (!edits.is_empty() || !completion.keys.is_empty())
        {
            self.commit_openfx_parameter_edits(
                author,
                edits,
                &completion.keys,
                edit_label.as_deref(),
            )?
            .is_some_and(|commit| commit.changed)
        } else {
            false
        };
        if changed {
            self.confirm_openfx_viewer_edit(binding, action_sequence);
            self.mark_dirty();
        } else if redraw {
            self.preview_service.submit_viewer_overlay_draw(binding.clone());
        }
        Ok(changed)
    }

    fn publish_selected_openfx_feedback(
        &mut self,
        binding: &crate::app::preview_viewer_overlay::ViewerOverlayBinding,
        feedback: Option<crate::openfx_host::OpenFxOverlayFeedback>,
    ) {
        if let Some(feedback) = feedback
            && let Some(selection) = &mut self.openfx_overlay_selection
            && selection.binding == *binding
        {
            let revision = feedback.feedback.snapshot.persistent_revision();
            let publish_persistent = revision > selection.persistent_revision;
            selection.persistent_revision = selection.persistent_revision.max(revision);
            let mut state = self.app_state.borrow_mut();
            if state.publish_openfx_overlay_feedback(
                binding.occurrence,
                feedback,
                publish_persistent,
            ) {
                self.root.sync_current_notifications(&state);
            }
        }
    }

    pub(super) fn reset_selected_openfx_overlay(&mut self) {
        if self.openfx_overlay_selection.take().is_some() {
            self.preview_service.cancel_viewer_overlay_draw();
            shell::set_viewer_canvas_overlay(&mut self.root, &mut None);
        }
    }

    fn openfx_overlay_binding(
        &self,
        occurrence: mondrian_effects::EffectProcessorOccurrenceId,
        palette: [[f32; 4]; 7],
        pixels_per_point: f32,
    ) -> Option<crate::app::preview_viewer_overlay::ViewerOverlayBinding> {
        if !pixels_per_point.is_finite()
            || pixels_per_point <= 0.0
            || !crate::openfx_host::OverlayGeometry::valid_palette(&palette)
        {
            return None;
        }
        let frame = self.presented_openfx_frame(occurrence)?;
        frame.projection()?;
        let presentation = self.viewer_presentation_geometry(pixels_per_point)?;
        let visible = self.window_preview_state.borrow();
        let texture_key = match &*visible {
            ViewerPreviewState::Ready(ViewerFrameContent::Raster(frame)) => frame.key.clone(),
            ViewerPreviewState::Ready(ViewerFrameContent::ExternalTexture(texture))
                if texture.presentation == Some(presentation.presentation) =>
            {
                texture.key.clone()
            }
            // GPU textures are prefiltered to one spatial presentation. The
            // Viewer skips an old texture while zoom or pixel density changes.
            _ => return None,
        };
        Some(crate::app::preview_viewer_overlay::ViewerOverlayBinding {
            occurrence,
            frame,
            texture_key,
            presentation,
            pixels_per_point,
            palette,
        })
    }

    pub(super) fn begin_openfx_state_command(
        &mut self,
        action: &Action,
    ) -> mondrian_core::Result<bool> {
        use crate::app::product_action::{VideoTransitionProductAction, VisualEffectProductAction};
        let button = match ProductAction::decode_external(action) {
            Ok(Some(ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
                button,
            )))) => Some((OpenFxButtonOwner::Clip(button.target), button.name)),
            Ok(Some(ProductAction::VideoTransition(
                VideoTransitionProductAction::PressButton(button),
            ))) => Some((
                OpenFxButtonOwner::Transition(button.transition_id),
                button.name,
            )),
            _ => None,
        };
        if let Some((owner, name)) = button {
            return self.begin_openfx_button(action, owner, name).map(|()| true);
        }
        if !matches!(
            action,
            Action::SaveProject | Action::SaveProjectAs(_) | Action::Copy
        ) {
            return Ok(false);
        }
        if self.pending_openfx_state_command.is_some() {
            return Err(openfx_state_command_error(
                "another OpenFX state command is pending",
            ));
        }
        let Some(author) = self.openfx_pointer_author_target() else {
            return Ok(false);
        };
        {
            let state = self.app_state.borrow();
            // Existing Save/Copy cancellation owns an interrupted Viewer gesture.
            if state.native_viewer_parameter_gesture().is_some()
                || !app_state_action_enabled(action, &state)
                || (matches!(action, Action::Copy)
                    && !openfx_persistence_copy_target(&state, author.view.clip_id()))
            {
                return Ok(false);
            }
        }
        let occurrence = author.view.effect_id().into();
        let Some(frame) = self.presented_openfx_frame(occurrence) else {
            return Ok(false);
        };
        if !self
            .root
            .native_visual_gui_registry()
            .owns_open_editor(&author.view, frame.origin().processor_owner())
        {
            return Ok(false);
        }
        let command = match action {
            Action::SaveProject => OpenFxStateCommand::Save,
            Action::SaveProjectAs(path) => OpenFxStateCommand::SaveAs(
                AppState::confirm_project_save_as(path.clone())
                    .map_err(|error| openfx_state_command_error(&error.to_string()))?,
            ),
            Action::Copy => OpenFxStateCommand::Copy,
            _ => unreachable!(),
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        let reply = self
            .preview_service
            .submit_private_state(occurrence, frame, deadline, None)
            .ok_or_else(|| {
                openfx_state_command_error(
                    "the current OpenFX owner could not admit synchronization",
                )
            })?;
        self.pending_openfx_state_command = Some(PendingOpenFxStateCommand {
            command,
            author: OpenFxStateAuthor::Clip(author),
            frame,
            deadline,
            reply,
        });
        Ok(true)
    }

    fn begin_openfx_button(
        &mut self,
        action: &Action,
        owner: OpenFxButtonOwner,
        name: String,
    ) -> mondrian_core::Result<()> {
        if self.pending_openfx_state_command.is_some() {
            return Err(openfx_state_command_error(
                "another OpenFX state command is pending",
            ));
        }
        let author = {
            let state = self.app_state.borrow();
            if state.native_viewer_parameter_gesture().is_some()
                || !app_state_action_enabled(action, &state)
            {
                return Err(openfx_state_command_error(
                    "the OpenFX button is unavailable",
                ));
            }
            let sequence = state
                .active_sequence_id()
                .ok_or_else(|| openfx_state_command_error("the button Sequence is unavailable"))?;
            let timeline_time = state
                .current_timeline_time()?
                .ok_or_else(|| openfx_state_command_error("the author time is unavailable"))?;
            match owner {
                OpenFxButtonOwner::Clip(target) => {
                    let view = state.native_visual_author_view(
                        sequence,
                        target.clip_id,
                        target.effect_id,
                    )?;
                    OpenFxStateAuthor::Clip(openfx_pointer::ViewerParameterEditTarget {
                        view,
                        timeline_time,
                    })
                }
                OpenFxButtonOwner::Transition(transition) => {
                    let session = state.authoring_session_id().ok_or_else(|| {
                        openfx_state_command_error("the authoring session is unavailable")
                    })?;
                    OpenFxStateAuthor::Transition(OpenFxTransitionAuthor {
                        session,
                        sequence,
                        generation: state.project_author_generation(),
                        transition,
                        time: timeline_time,
                    })
                }
            }
        };
        let occurrence = author.occurrence();
        let frame = self.presented_openfx_frame(occurrence).ok_or_else(|| {
            openfx_state_command_error("the button has no current presented instance")
        })?;
        let deadline = Instant::now() + Duration::from_secs(2);
        let reply = self
            .preview_service
            .submit_private_state(occurrence, frame, deadline, Some(name))
            .ok_or_else(|| openfx_state_command_error("the presented OpenFX instance is busy"))?;
        self.pending_openfx_state_command = Some(PendingOpenFxStateCommand {
            command: OpenFxStateCommand::PressButton,
            author,
            frame,
            deadline,
            reply,
        });
        Ok(())
    }

    pub(super) fn poll_openfx_state_command(&mut self) -> bool {
        let Some(waiting) = self.pending_openfx_state_command.as_ref() else {
            return false;
        };
        let response = match waiting.reply.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) if Instant::now() < waiting.deadline => {
                return false
            }
            Err(_) => Err(openfx_state_command_error(
                "OpenFX persistence synchronization did not finish",
            )),
        };
        let pending =
            self.pending_openfx_state_command.take().expect("admitted persistence command");
        let previous = self.app_state.borrow().status_publication_id();
        if let Err(error) = self.finish_openfx_state_command(pending, response) {
            self.set_unreported_action_error_status(previous, &error);
        }
        self.mark_dirty();
        true
    }

    pub(super) fn finish_openfx_state_command(
        &mut self,
        pending: PendingOpenFxStateCommand,
        response: mondrian_core::Result<Option<crate::openfx_host::OpenFxPrivateStateProposal>>,
    ) -> mondrian_core::Result<()> {
        use crate::app::preview_viewer_overlay::OpenFxParameterCompletion;
        let PendingOpenFxStateCommand { command, author, frame, deadline, .. } = pending;
        let occurrence = author.occurrence();
        if let Err(error) =
            self.admit_openfx_state_proposal(&command, author, frame, deadline, response)
        {
            // A native callback may already have changed plugin-private data.
            // Rebuild the current request using the project's committed values.
            self.preview_service.invalidate_viewer_frames();
            if let Err(preview_error) = self.renew_still_frame_demand_after_output_retirement() {
                tracing::warn!(%preview_error, "could not renew Preview after rejecting an OpenFX proposal");
            }
            let state = self.app_state.borrow();
            self.preview_service.confirm_native_parameter_edit(
                &state.preview_execution_snapshot(Instant::now()),
                occurrence,
                frame,
                OpenFxParameterCompletion::ReplaceOwner,
            );
            return Err(error);
        }
        match command {
            OpenFxStateCommand::Save => self.dispatch_settled_editor_action(Action::SaveProject),
            OpenFxStateCommand::Copy => self.dispatch_settled_editor_action(Action::Copy),
            OpenFxStateCommand::PressButton => Ok(()),
            OpenFxStateCommand::SaveAs(target) => {
                self.app_state.borrow_mut().save_confirmed_project_as_from_action(target)
            }
        }
    }

    fn admit_openfx_state_proposal(
        &mut self,
        command: &OpenFxStateCommand,
        author: OpenFxStateAuthor,
        frame: crate::app::preview_viewer_overlay::PresentedOpenFxFrame,
        deadline: Instant,
        response: mondrian_core::Result<Option<crate::openfx_host::OpenFxPrivateStateProposal>>,
    ) -> mondrian_core::Result<()> {
        let proposal = response?;
        let occurrence = author.occurrence();
        let pressing_button = matches!(command, OpenFxStateCommand::PressButton);
        let author_is_current = match (&author, pressing_button) {
            (OpenFxStateAuthor::Clip(author), true) => {
                let state = self.app_state.borrow();
                state.native_visual_author_view_is_current(&author.view)
                    && state.current_timeline_time()? == Some(author.timeline_time)
            }
            (OpenFxStateAuthor::Clip(author), false) => {
                self.openfx_pointer_author_target().as_ref() == Some(author)
                    && self
                        .root
                        .native_visual_gui_registry()
                        .owns_open_editor(&author.view, frame.origin().processor_owner())
            }
            (OpenFxStateAuthor::Transition(author), true) => {
                author.is_current(&self.app_state.borrow())?
            }
            (OpenFxStateAuthor::Transition(_), false) => false,
        };
        if Instant::now() >= deadline
            || !author_is_current
            || self.presented_openfx_frame(occurrence) != Some(frame)
        {
            return Err(openfx_state_command_error(
                "the OpenFX action author changed",
            ));
        }
        if pressing_button && proposal.is_none() {
            return Err(openfx_state_command_error(
                "the effect button returned no completion",
            ));
        }
        if matches!(command, OpenFxStateCommand::Copy) {
            let state = self.app_state.borrow();
            if !matches!(&author, OpenFxStateAuthor::Clip(author)
                if openfx_persistence_copy_target(&state, author.view.clip_id()))
            {
                return Err(openfx_state_command_error("the OpenFX copy target changed"));
            }
        }
        if let Some(proposal) = proposal {
            let sequence = proposal.action_sequence();
            let commit = match author {
                OpenFxStateAuthor::Clip(author) => {
                    self.commit_openfx_parameter_edits(author, proposal.edits, &proposal.keys, None)
                }
                OpenFxStateAuthor::Transition(author) => {
                    self.commit_openfx_transition_edits(&author, proposal.edits, &proposal.keys)
                }
            }?
            .ok_or_else(|| openfx_state_command_error("the OpenFX persistence author changed"))?;
            use crate::app::preview_viewer_overlay::OpenFxParameterCompletion;
            // The archive owns the resolved path. A fresh owner restores this
            // value directly without replaying the plugin's relative proposal.
            if !commit.changed && (commit.resources_resolved || pressing_button) {
                // Even a value-free button may change private render state.
                // Publish a fresh still ticket for the action's confirmation.
                self.preview_service.invalidate_viewer_frames();
                self.renew_still_frame_demand_after_output_retirement()
                    .map_err(|error| openfx_state_command_error(&error.to_string()))?;
            }
            let completion = if commit.resources_resolved {
                OpenFxParameterCompletion::ReplaceOwner
            } else {
                OpenFxParameterCompletion::PrivateState(sequence)
            };
            let state = self.app_state.borrow();
            let snapshot = state.preview_execution_snapshot(Instant::now());
            self.preview_service
                .confirm_native_parameter_edit(&snapshot, occurrence, frame, completion);
        }
        Ok(())
    }
}
