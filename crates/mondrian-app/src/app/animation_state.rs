use super::*;

/// Resolve only the canonical properties of this container. Clip properties
/// retain their existing merged projection; a Transition borrows its own bag.
pub(super) fn animation_owner_properties(
    sequence: &Sequence,
    owner: AnimationOwner,
) -> Option<std::borrow::Cow<'_, mondrian_core::automation::PropertyBag>> {
    match owner {
        AnimationOwner::Clip(clip_id) => {
            sequence.find_clip(clip_id)?.property_bag().ok().map(std::borrow::Cow::Owned)
        }
        AnimationOwner::VideoTransition(id) => sequence
            .video_transitions
            .iter()
            .find(|transition| transition.id == id)
            .map(|transition| std::borrow::Cow::Borrowed(&transition.properties)),
    }
}

pub(super) fn effect_project_geometry(
    settings: &SequenceSettings,
    step: &str,
) -> mondrian_core::Result<mondrian_effects::EffectProjectGeometry> {
    let par = settings.pixel_aspect_ratio.exact_ratio().ok_or_else(|| {
        mondrian_core::MondrianError::WorkflowStepFailed {
            step_id: step.to_owned(),
            reason: "owner Sequence has no exact pixel aspect ratio".into(),
        }
    })?;
    mondrian_effects::EffectProjectGeometry::new(
        settings.resolution.width,
        settings.resolution.height,
        par,
    )
    .map_err(|error| mondrian_core::MondrianError::WorkflowStepFailed {
        step_id: step.to_owned(),
        reason: error.to_string(),
    })
}

impl AppState {
    /// Reconcile the sole key selection after a successful numeric author edit.
    pub(super) fn update_numeric_curve_selection(
        &mut self,
        owner: AnimationOwner,
        property: AnimationParameterAddress,
        edit: &super::product_action::ClipCurveEditPayload,
        keyframe_id: KeyframeId,
    ) {
        let selection = AnimationPropertySelection { owner, property: property.clone() };
        if let Some(removed) = edit.removed_keyframe_ids() {
            // Preserve the original linear membership work for bulk deletion.
            let removed: HashSet<_> = removed.iter().copied().collect();
            self.animation_selection.selected_keyframes.retain(|selected| {
                selected.property != selection || !removed.contains(&selected.keyframe_id)
            });
            self.set_active_animation_property(owner, property);
        } else if let Some(ids) = edit.retained_group_keyframe_ids() {
            self.set_animation_keyframe_selection(
                ids.iter()
                    .map(|id| AnimationKeyframeSelection {
                        property: selection.clone(),
                        keyframe_id: *id,
                    })
                    .collect(),
            );
        } else {
            self.select_animation_keyframe_only(AnimationKeyframeSelection {
                property: selection,
                keyframe_id,
            });
        }
    }

    pub(super) fn instantiate_effect_for_active_sequence(
        &self,
        effect_type: EffectType,
        step: &str,
    ) -> mondrian_core::Result<mondrian_effects::EffectNode> {
        let sequence = active_sequence_for_visual_effect(self, step)?;
        let geometry = effect_project_geometry(&sequence.settings, step)?;
        mondrian_effects::instantiate_effect_node_with_project_geometry(effect_type, geometry)
            .map_err(|error| mondrian_core::MondrianError::WorkflowStepFailed {
                step_id: step.to_owned(),
                reason: error.to_string(),
            })
    }

    pub fn active_animation_property_address(
        &self,
        owner: impl Into<AnimationOwner>,
    ) -> Option<&AnimationParameterAddress> {
        let owner = owner.into();
        self.animation_selection
            .active_property
            .as_ref()
            .filter(|selection| selection.owner == owner)
            .map(|selection| &selection.property)
            .or_else(|| self.animation_selection.remembered_active_properties.get(&owner))
    }

    pub fn active_animation_property_path(&self, clip_id: ClipId) -> Option<String> {
        let address = self.active_animation_property_address(clip_id)?;
        let sequence = self.active_sequence()?;
        let clip = sequence.find_clip(clip_id)?;
        clip.property_bag()
            .ok()?
            .property_by_address(address)
            .map(|(path, _)| path.to_owned())
    }

    pub fn set_active_animation_property(
        &mut self,
        owner: impl Into<AnimationOwner>,
        property: AnimationParameterAddress,
    ) {
        let owner = owner.into();
        let changed_owner = self
            .animation_selection
            .active_property
            .as_ref()
            .map(|selection| selection.owner != owner)
            .unwrap_or(false);
        if changed_owner {
            self.animation_selection.selected_keyframes.clear();
            self.animation_selection.bubble_host = None;
        }
        self.animation_selection
            .remembered_active_properties
            .insert(owner, property.clone());
        self.animation_selection.active_property =
            Some(AnimationPropertySelection { owner, property });
    }

    pub fn clear_animation_selection(&mut self) {
        self.animation_selection.active_property = None;
        self.animation_selection.selected_keyframes.clear();
        self.animation_selection.bubble_host = None;
    }

    pub fn animation_bubble_host(&self) -> Option<AnimationBubbleHost> {
        self.animation_selection.bubble_host
    }

    pub fn set_animation_bubble_host(&mut self, host: AnimationBubbleHost) {
        self.animation_selection.bubble_host = Some(host);
    }

    pub fn clear_animation_keyframe_selection_for_clip(&mut self, clip_id: ClipId) {
        self.animation_selection
            .selected_keyframes
            .retain(|selection| selection.property.owner != AnimationOwner::Clip(clip_id));
    }

    /// Inspect copy intent without allocating an owned selection snapshot.
    pub(crate) fn has_selected_animation_keyframes_for_clip(&self, clip_id: ClipId) -> bool {
        self.animation_selection
            .selected_keyframes
            .iter()
            .any(|selection| selection.property.owner == AnimationOwner::Clip(clip_id))
    }

    pub fn selected_animation_keyframes_for_clip(
        &self,
        clip_id: ClipId,
    ) -> Vec<AnimationKeyframeSelection> {
        self.selected_animation_keyframes_for_owner(AnimationOwner::Clip(clip_id))
    }

    pub fn selected_animation_keyframes_for_owner(
        &self,
        owner: AnimationOwner,
    ) -> Vec<AnimationKeyframeSelection> {
        self.animation_selection
            .selected_keyframes
            .iter()
            .filter(|selection| selection.property.owner == owner)
            .cloned()
            .collect()
    }

    pub fn available_animation_interpolation_presets(
        &self,
        selection: SelectedClipRef,
        presets: &[InterpolationType],
    ) -> Vec<InterpolationType> {
        let selected = self.selected_animation_keyframes_for_clip(selection.clip_id);
        if selected.is_empty() {
            return presets.to_vec();
        }

        let Some(clip) = self.clip_snapshot(selection) else {
            return presets.to_vec();
        };
        let Ok(property_bag) = clip.property_bag() else {
            return presets.to_vec();
        };

        let current = selected
            .iter()
            .flat_map(|selection| {
                property_bag
                    .property_by_address(&selection.property.property)
                    .into_iter()
                    .flat_map(|(_, property)| property.channels())
                    .flat_map(|channel| channel.keyframes())
                    .filter(|keyframe| keyframe.id == selection.keyframe_id)
                    .map(|keyframe| {
                        interpolation_mode_from_keyframe(
                            keyframe.interp_in,
                            keyframe.interp_out,
                            keyframe.temporal_flags,
                        )
                    })
            })
            .collect::<Vec<_>>();

        if current.is_empty() {
            return presets.to_vec();
        }

        presets
            .iter()
            .copied()
            .filter(|preset| !current.iter().all(|current| current == preset))
            .collect()
    }

    pub fn selected_animation_interpolation_mode(
        &self,
        selection: SelectedClipRef,
    ) -> Option<InterpolationType> {
        let selected = self.selected_animation_keyframes_for_clip(selection.clip_id);
        if selected.is_empty() {
            return None;
        }

        let clip = self.clip_snapshot(selection)?;
        let property_bag = clip.property_bag().ok()?;
        let mut modes = selected
            .iter()
            .flat_map(|selection| {
                property_bag
                    .property_by_address(&selection.property.property)
                    .into_iter()
                    .flat_map(|(_, property)| property.channels())
                    .flat_map(|channel| channel.keyframes())
                    .filter(|keyframe| keyframe.id == selection.keyframe_id)
                    .map(|keyframe| {
                        interpolation_mode_from_keyframe(
                            keyframe.interp_in,
                            keyframe.interp_out,
                            keyframe.temporal_flags,
                        )
                    })
            })
            .collect::<Vec<_>>();
        let first = modes.pop()?;
        if modes.into_iter().all(|mode| mode == first) {
            Some(first)
        } else {
            None
        }
    }

    pub fn is_animation_keyframe_selected(&self, selection: &AnimationKeyframeSelection) -> bool {
        self.animation_selection.selected_keyframes.contains(selection)
    }

    pub fn select_animation_keyframe_only(&mut self, selection: AnimationKeyframeSelection) {
        self.set_active_animation_property(
            selection.property.owner,
            selection.property.property.clone(),
        );
        self.animation_selection.selected_keyframes.clear();
        self.animation_selection.selected_keyframes.insert(selection);
    }

    pub fn toggle_animation_keyframe_selection(&mut self, selection: AnimationKeyframeSelection) {
        self.set_active_animation_property(
            selection.property.owner,
            selection.property.property.clone(),
        );
        if !self.animation_selection.selected_keyframes.insert(selection.clone()) {
            self.animation_selection.selected_keyframes.remove(&selection);
        }
    }

    pub fn set_animation_keyframe_selection(
        &mut self,
        selections: Vec<AnimationKeyframeSelection>,
    ) {
        if let Some(first) = selections.first() {
            self.set_active_animation_property(
                first.property.owner,
                first.property.property.clone(),
            );
        }
        self.animation_selection.selected_keyframes = selections.into_iter().collect();
    }

    pub fn retain_animation_keyframe_selection_for_clip(
        &mut self,
        clip_id: ClipId,
        valid_keys: &HashSet<KeyframeId>,
    ) {
        self.animation_selection.selected_keyframes.retain(|selection| {
            selection.property.owner != AnimationOwner::Clip(clip_id)
                || valid_keys.contains(&selection.keyframe_id)
        });
    }

    pub fn has_animation_clipboard(&self) -> bool {
        matches!(&self.clipboard, Some(AppClipboard::AnimationKeyframes(clipboard)) if !clipboard.entries.is_empty())
    }

    pub fn copy_selected_animation_keyframes(
        &mut self,
        selection: SelectedClipRef,
    ) -> mondrian_core::Result<bool> {
        let selected = self.selected_animation_keyframes_for_clip(selection.clip_id);
        if selected.is_empty() {
            return Ok(false);
        }
        let clip = self.clip_snapshot(selection).ok_or_else(|| {
            mondrian_core::MondrianError::ClipNotFound { clip_id: selection.clip_id.to_string() }
        })?;
        let property_bag = clip.property_bag()?;
        self.capture_animation_keyframes(&property_bag, selected)
    }

    /// Publish one fully resolved canonical selection into the sole clipboard.
    pub(super) fn capture_animation_keyframes(
        &mut self,
        property_bag: &mondrian_core::automation::PropertyBag,
        selected: Vec<AnimationKeyframeSelection>,
    ) -> mondrian_core::Result<bool> {
        let Some(clipboard) = Self::prepare_animation_keyframes(property_bag, selected)? else {
            return Ok(false);
        };
        self.clipboard = Some(AppClipboard::AnimationKeyframes(clipboard));
        Ok(true)
    }

    /// Resolve canonical logical key groups without publishing UI state.
    pub(super) fn prepare_animation_keyframes(
        property_bag: &mondrian_core::automation::PropertyBag,
        selected: Vec<AnimationKeyframeSelection>,
    ) -> mondrian_core::Result<Option<AnimationClipboard>> {
        if selected.is_empty() {
            return Ok(None);
        }
        let stale_selection =
            || super::curve_clipboard::CurveClipboardError::InvalidSelection.into_core();
        let mut owners: HashMap<_, Vec<_>> = HashMap::new();
        for selection in selected {
            owners
                .entry(selection.property.property)
                .or_default()
                .push(selection.keyframe_id);
        }
        let mut resolved = Vec::new();
        for (address, ids) in owners {
            let (_, property) =
                property_bag.property_by_address(&address).ok_or_else(stale_selection)?;
            let groups = property.capture_keyframe_groups(&ids).map_err(|_| stale_selection())?;
            for keys in groups {
                let time = keys.first().ok_or_else(stale_selection)?.keyframe.time;
                resolved.push((address.clone(), time, property.channel_count(), keys));
            }
        }
        let anchor_time =
            resolved.iter().map(|(_, time, _, _)| *time).min().ok_or_else(stale_selection)?;
        let mut entries = Vec::with_capacity(resolved.len());
        for (property, time, source_channel_count, channel_keyframes) in resolved {
            entries.push(AnimationClipboardEntry {
                property,
                relative_time: time.checked_sub(anchor_time)?,
                source_channel_count,
                channel_keyframes,
            });
        }

        entries.sort_by(|a, b| {
            a.relative_time.cmp(&b.relative_time).then_with(|| a.property.cmp(&b.property))
        });
        if entries.is_empty() {
            return Ok(None);
        }
        Ok(Some(AnimationClipboard { entries }))
    }

    pub fn paste_animation_keyframes(
        &mut self,
        selection: SelectedClipRef,
        destination_clip_time: TimelineTime,
    ) -> mondrian_core::Result<bool> {
        let Some(AppClipboard::AnimationKeyframes(clipboard)) = self.clipboard.clone() else {
            return Ok(false);
        };
        if clipboard.entries.is_empty() {
            return Ok(false);
        }

        let clip = self.clip_snapshot(selection).ok_or_else(|| {
            mondrian_core::MondrianError::ClipNotFound { clip_id: selection.clip_id.to_string() }
        })?;
        let property_bag = clip.property_bag()?;
        let active_property = self.active_animation_property_address(selection.clip_id).cloned();
        let mut batches: HashMap<String, Vec<_>> = HashMap::new();
        let mut selections = Vec::with_capacity(clipboard.entries.len());

        for entry in clipboard.entries {
            let destination_property =
                if property_bag.property_by_address(&entry.property).is_some() {
                    entry.property
                } else if let Some(active) = active_property.as_ref().filter(|active| {
                    active.parameter_id == entry.property.parameter_id
                        && property_bag.property_by_address(active).is_some()
                }) {
                    active.clone()
                } else {
                    property_bag
                        .unique_address_for_parameter_id(&entry.property.parameter_id)
                        .ok_or_else(|| mondrian_core::MondrianError::WorkflowStepFailed {
                            step_id: "paste_animation_keyframes".to_owned(),
                            reason: format!(
                                "参数 {} 在目标 Clip 中缺失或存在多个实例",
                                entry.property.parameter_id
                            ),
                        })?
                };
            let (path, destination) = property_bag
                .property_by_address(&destination_property)
                .ok_or_else(|| mondrian_core::MondrianError::WorkflowStepFailed {
                    step_id: "paste_animation_keyframes".to_owned(),
                    reason: format!(
                        "目标参数实例 {} / {} 已失效",
                        destination_property.animation_track_id, destination_property.parameter_id
                    ),
                })?;
            if destination.channel_count() != entry.source_channel_count {
                return Err(
                    super::curve_clipboard::CurveClipboardError::IncompatibleClipboard.into_core(),
                );
            }
            let id = KeyframeId::new();
            let time = destination_clip_time.checked_add(entry.relative_time)?;
            let mut keys = entry.channel_keyframes;
            for key in &mut keys {
                key.keyframe.id = id;
                key.keyframe.time = time;
            }
            batches.entry(path.to_owned()).or_default().push(keys);
            selections.push(AnimationKeyframeSelection {
                property: AnimationPropertySelection {
                    owner: crate::app::AnimationOwner::Clip(selection.clip_id),
                    property: destination_property,
                },
                keyframe_id: id,
            });
        }

        let mutations = batches
            .into_iter()
            .map(|(path, keyframes)| PropertyMutation::PasteKeyframeGroups { path, keyframes })
            .collect();
        self.mutate_clip_properties(selection, mutations, "粘贴关键帧")?;
        self.set_animation_keyframe_selection(selections);
        Ok(true)
    }

    pub fn clip_snapshot(&self, selection: SelectedClipRef) -> Option<Clip> {
        let seq = self.active_sequence()?;
        find_clip_by_selection(seq, selection).cloned()
    }

    pub fn set_clip_media_interpretation(
        &mut self,
        selection: SelectedClipRef,
        interpretation: mondrian_timeline::clip::MediaInterpretation,
    ) -> mondrian_core::Result<bool> {
        let changed = self.commit_active_sequence_edit("解释素材", |seq| {
            let Some(location) = seq.clip_track_location(selection.clip_id) else {
                return Err(mondrian_core::MondrianError::ClipNotFound {
                    clip_id: selection.clip_id.to_string(),
                });
            };
            if location.is_locked {
                return Err(mondrian_core::MondrianError::TrackLocked {
                    track_id: location.track_id.to_string(),
                });
            }

            let clip = find_clip_mut_by_selection(seq, selection).ok_or_else(|| {
                mondrian_core::MondrianError::ClipNotFound {
                    clip_id: selection.clip_id.to_string(),
                }
            })?;
            let current = clip.media_interpretation_mut().ok_or_else(|| {
                mondrian_core::MondrianError::WorkflowStepFailed {
                    step_id: "set_clip_media_interpretation".to_string(),
                    reason: "只有媒体 Clip 可以设置素材解释".to_string(),
                }
            })?;
            if *current == interpretation {
                return Ok(false);
            }
            *current = interpretation;
            Ok(true)
        })?;
        if !changed {
            return Ok(false);
        }
        Ok(true)
    }

    /// Directly set clip position for canvas drag.
    pub fn set_clip_position_direct(
        &mut self,
        selection: SelectedClipRef,
        pos: glam::Vec2,
    ) -> mondrian_core::Result<bool> {
        let _sequence_id = self.commit_active_sequence_edit("move clip", |seq| {
            let clip = find_clip_mut_by_selection(seq, selection).ok_or_else(|| {
                mondrian_core::MondrianError::ClipNotFound {
                    clip_id: selection.clip_id.to_string(),
                }
            })?;
            clip.transform.set_position(pos);
            Ok(seq.id)
        })?;
        Ok(true)
    }

    /// Directly set clip scale for canvas drag.
    pub fn set_clip_scale_direct(
        &mut self,
        selection: SelectedClipRef,
        scale: glam::Vec2,
    ) -> mondrian_core::Result<bool> {
        let _sequence_id = self.commit_active_sequence_edit("scale clip", |seq| {
            let clip = find_clip_mut_by_selection(seq, selection).ok_or_else(|| {
                mondrian_core::MondrianError::ClipNotFound {
                    clip_id: selection.clip_id.to_string(),
                }
            })?;
            clip.transform.set_scale(scale);
            Ok(seq.id)
        })?;
        Ok(true)
    }

    pub fn mutate_clip_property(
        &mut self,
        selection: SelectedClipRef,
        mutation: PropertyMutation,
        description: impl Into<String>,
    ) -> mondrian_core::Result<bool> {
        self.mutate_clip_properties(selection, vec![mutation], description)
    }

    pub fn mutate_clip_properties(
        &mut self,
        selection: SelectedClipRef,
        mutations: Vec<PropertyMutation>,
        description: impl Into<String>,
    ) -> mondrian_core::Result<bool> {
        let description = description.into();
        if mutations.is_empty() {
            return Ok(false);
        }
        let _sequence_id = self.commit_active_sequence_edit(description, |seq| {
            let Some(location) = seq.clip_track_location(selection.clip_id) else {
                return Err(mondrian_core::MondrianError::ClipNotFound {
                    clip_id: selection.clip_id.to_string(),
                });
            };
            if location.is_locked {
                return Err(mondrian_core::MondrianError::TrackLocked {
                    track_id: location.track_id.to_string(),
                });
            }

            let clip = find_clip_mut_by_selection(seq, selection).ok_or_else(|| {
                mondrian_core::MondrianError::ClipNotFound {
                    clip_id: selection.clip_id.to_string(),
                }
            })?;
            for mutation in mutations {
                clip.apply_property_mutation(mutation)?;
            }
            Ok(seq.id)
        })?;
        Ok(true)
    }

    pub fn add_effect_to_clip(
        &mut self,
        clip_id: ClipId,
        effect_type: EffectType,
    ) -> mondrian_core::Result<EffectId> {
        let sequence = active_sequence_for_visual_effect(self, "add_effect_to_clip")?;
        let clip = authorable_visual_effect_clip(sequence, clip_id, "add_effect_to_clip")?;
        if effect_type.requires_clip_media() && clip.media_asset_id().is_none() {
            return Err(mondrian_core::MondrianError::WorkflowStepFailed {
                step_id: "add_effect_to_clip".to_owned(),
                reason: "Clip analysis requires a file-backed video Clip".to_owned(),
            });
        }
        let insertion = clip.effect_insertion_index(&effect_type)?;
        let mut effect =
            self.instantiate_effect_for_active_sequence(effect_type.clone(), "add_effect_to_clip")?;
        self.resolve_effect_resources(&mut effect)?;
        let description = format!("添加{}", effect_type.display_name());
        let (_sequence_id, effect_id) =
            self.commit_active_sequence_edit(description, move |seq| {
                let clip = seq.find_clip_mut(clip_id).ok_or_else(|| {
                    mondrian_core::MondrianError::ClipNotFound { clip_id: clip_id.to_string() }
                })?;
                let effect_id = clip.insert_effect_node_at(insertion, effect);
                Ok((seq.id, effect_id))
            })?;
        Ok(effect_id)
    }

    /// Edit the real Clip-owned input topology through the original authoring
    /// transaction. `None` and an explicit empty connection list are distinct.
    /// Rendering admission remains the Definition/Renderer compiler's authority.
    pub fn set_clip_effect_image_inputs(
        &mut self,
        clip_id: ClipId,
        effect_id: EffectId,
        inputs: Option<Vec<mondrian_timeline::EffectImageInput>>,
    ) -> mondrian_core::Result<bool> {
        let sequence = active_sequence_for_visual_effect(self, "set_clip_effect_image_inputs")?;
        let clip =
            authorable_visual_effect_clip(sequence, clip_id, "set_clip_effect_image_inputs")?;
        if !clip.effects.iter().any(|effect| effect.id == effect_id) {
            return Err(mondrian_core::MondrianError::WorkflowStepFailed {
                step_id: "set_clip_effect_image_inputs".into(),
                reason: format!("Effect {effect_id} does not belong to Clip {clip_id}"),
            });
        }
        if clip.image_inputs_for_effect(effect_id) == inputs.as_deref() {
            return Ok(false);
        }
        self.commit_active_sequence_edit("修改特效图像输入", move |sequence| {
            let clip = sequence.find_clip_mut(clip_id).ok_or_else(|| {
                mondrian_core::MondrianError::ClipNotFound { clip_id: clip_id.to_string() }
            })?;
            clip.set_effect_image_inputs(effect_id, inputs)?;
            Ok(())
        })?;
        Ok(true)
    }

    pub fn set_clip_effect_enabled(
        &mut self,
        clip_id: ClipId,
        effect_id: EffectId,
        enabled: bool,
    ) -> mondrian_core::Result<bool> {
        let sequence = active_sequence_for_visual_effect(self, "set_clip_effect_enabled")?;
        let clip = authorable_visual_effect_clip(sequence, clip_id, "set_clip_effect_enabled")?;
        let current = clip.effect_enabled(effect_id).ok_or_else(|| {
            mondrian_core::MondrianError::WorkflowStepFailed {
                step_id: "set_clip_effect_enabled".to_owned(),
                reason: format!("Effect {effect_id} does not belong to Clip {clip_id}"),
            }
        })?;
        if current == enabled {
            return Ok(false);
        }
        let _sequence_id = self.commit_active_sequence_edit("切换特效启用状态", |seq| {
            let clip = seq.find_clip_mut(clip_id).ok_or_else(|| {
                mondrian_core::MondrianError::ClipNotFound { clip_id: clip_id.to_string() }
            })?;
            clip.set_effect_enabled(effect_id, enabled)?;
            Ok(seq.id)
        })?;
        Ok(true)
    }

    pub fn remove_effect_from_clip(
        &mut self,
        clip_id: ClipId,
        effect_id: EffectId,
    ) -> mondrian_core::Result<bool> {
        let sequence = active_sequence_for_visual_effect(self, "remove_effect_from_clip")?;
        let clip = authorable_visual_effect_clip(sequence, clip_id, "remove_effect_from_clip")?;
        if !clip.effects.iter().any(|effect| effect.id == effect_id) {
            return Err(mondrian_core::MondrianError::WorkflowStepFailed {
                step_id: "remove_effect_from_clip".to_owned(),
                reason: format!("Effect {effect_id} does not belong to Clip {clip_id}"),
            });
        }
        let _sequence_id = self.commit_active_sequence_edit("删除特效", |seq| {
            let clip = seq.find_clip_mut(clip_id).ok_or_else(|| {
                mondrian_core::MondrianError::ClipNotFound { clip_id: clip_id.to_string() }
            })?;
            clip.remove_effect(effect_id)?;
            Ok(seq.id)
        })?;
        Ok(true)
    }

    pub fn reorder_effect_for_clip(
        &mut self,
        clip_id: ClipId,
        effect_id: EffectId,
        placement: mondrian_timeline::EffectRelativePlacement,
    ) -> mondrian_core::Result<bool> {
        let sequence = active_sequence_for_visual_effect(self, "reorder_effect_for_clip")?;
        let clip = authorable_visual_effect_clip(sequence, clip_id, "reorder_effect_for_clip")?;
        if !clip.effect_relative_placement_would_change(effect_id, placement)? {
            return Ok(false);
        }
        let _sequence_id = self.commit_active_sequence_edit("调整特效顺序", |seq| {
            let clip = seq.find_clip_mut(clip_id).ok_or_else(|| {
                mondrian_core::MondrianError::ClipNotFound { clip_id: clip_id.to_string() }
            })?;
            clip.reorder_effect_relative(effect_id, placement)?;
            Ok(seq.id)
        })?;
        Ok(true)
    }
}

fn active_sequence_for_visual_effect<'a>(
    state: &'a AppState,
    step_id: &str,
) -> mondrian_core::Result<&'a Sequence> {
    state
        .active_sequence()
        .ok_or_else(|| mondrian_core::MondrianError::WorkflowStepFailed {
            step_id: step_id.to_owned(),
            reason: "no active Sequence".to_owned(),
        })
}

fn authorable_visual_effect_clip<'a>(
    sequence: &'a Sequence,
    clip_id: ClipId,
    step_id: &str,
) -> mondrian_core::Result<&'a Clip> {
    let location = sequence.clip_track_location(clip_id).ok_or_else(|| {
        mondrian_core::MondrianError::ClipNotFound { clip_id: clip_id.to_string() }
    })?;
    if !location.is_video_track {
        return Err(mondrian_core::MondrianError::WorkflowStepFailed {
            step_id: step_id.to_owned(),
            reason: "visual Effects require a video Clip".to_owned(),
        });
    }
    if location.is_locked {
        return Err(mondrian_core::MondrianError::TrackLocked {
            track_id: location.track_id.to_string(),
        });
    }
    sequence
        .find_clip(clip_id)
        .ok_or_else(|| mondrian_core::MondrianError::ClipNotFound { clip_id: clip_id.to_string() })
}
