use super::*;

pub(super) fn timeline_track_projection_from_sequence_track(
    track: &Track,
    is_video_track: bool,
    frame_rate: Rational,
    selected_clips: &[SelectedClipRef],
    selected_tracks: &[TrackId],
    library: Option<&AssetLibrary>,
    link_groups: &BTreeMap<ClipLinkGroupId, (usize, bool)>,
    targeted: bool,
    sync_locked: bool,
) -> TimelineTrackProjection {
    let muted = track.is_muted;
    let locked = track.is_locked;
    let visible = track.is_visible;
    let selected = selected_tracks.contains(&track.id);
    let mut clips = Vec::with_capacity(track.clips.len());
    let mut clip_ids = Vec::with_capacity(track.clips.len());
    let mut nested_sequence_ids = Vec::with_capacity(track.clips.len());
    for clip in &track.clips {
        let Some(view) = timeline_clip_from_sequence_clip(
            is_video_track,
            clip,
            frame_rate,
            selected_clips,
            library,
            track.is_locked,
            link_groups,
        ) else {
            continue;
        };
        clips.push(view);
        clip_ids.push(clip.id);
        nested_sequence_ids.push(clip.nested_sequence_id());
    }

    let track = if is_video_track {
        TimelineTrack::video(track.name.clone(), clips)
    } else {
        TimelineTrack::audio(track.name.clone(), clips)
    };
    TimelineTrackProjection {
        track: track
            .selected(selected)
            .targeted(targeted)
            .sync_locked(sync_locked)
            .visible(visible)
            .muted(muted)
            .locked(locked),
        clip_ids,
        nested_sequence_ids,
    }
}

pub(super) fn timeline_transition_views_for_track(
    sequence: &Sequence,
    track: &Track,
    frame_rate: Rational,
    selected_transition: Option<SelectedVideoTransitionRef>,
    handle_states: Option<&HashMap<VideoTransitionId, VideoTransitionHandleState>>,
) -> Vec<(VideoTransitionId, TimelineTransition)> {
    sequence
        .video_transitions
        .iter()
        .filter_map(|transition| {
            let left = track.clips.iter().find(|clip| clip.id == transition.left)?;
            let right = track.clips.iter().find(|clip| clip.id == transition.right)?;
            let start_frame = transition
                .sequence_range
                .start
                .to_frame_position(frame_rate, FrameRounding::Floor)
                .ok()?
                .frame
                .max(0);
            let end_frame = transition
                .sequence_range
                .end()
                .ok()?
                .to_frame_position(frame_rate, FrameRounding::Ceil)
                .ok()?
                .frame
                .max(start_frame.saturating_add(1));
            let cut_frame = left
                .end_position()
                .ok()?
                .to_frame_position(frame_rate, FrameRounding::Nearest)
                .ok()?
                .frame
                .max(0);
            let minimum_start_frame = left
                .position
                .to_frame_position(frame_rate, FrameRounding::Floor)
                .ok()?
                .frame
                .max(0);
            let maximum_end_frame = right
                .end_position()
                .ok()?
                .to_frame_position(frame_rate, FrameRounding::Ceil)
                .ok()?
                .frame
                .max(end_frame);
            let label = video_transitions::display_name(&transition.transition_type, None);
            let mut view = TimelineTransition::new(
                label,
                start_frame,
                end_frame.saturating_sub(start_frame),
                cut_frame,
                minimum_start_frame,
                maximum_end_frame,
            )
            .selected(
                selected_transition
                    .is_some_and(|selection| selection.transition_id == transition.id),
            )
            .enabled(transition.is_enabled);
            if let Some(handle_states) = handle_states {
                let issue = match handle_states.get(&transition.id) {
                    Some(VideoTransitionHandleState::Available) => None,
                    Some(VideoTransitionHandleState::Insufficient) => {
                        Some("当前源素材句柄不足，预览和导出将失败关闭".to_owned())
                    }
                    Some(VideoTransitionHandleState::Unresolved { reason }) => {
                        Some(format!("无法解析当前源素材句柄：{reason}"))
                    }
                    Some(VideoTransitionHandleState::InvalidAuthorState { reason }) => {
                        Some(format!("视频转场作者状态无效：{reason}"))
                    }
                    None => Some("视频转场缺少句柄诊断快照".to_owned()),
                };
                if let Some(issue) = issue {
                    view = view.with_handle_issue(issue);
                }
            }
            Some((transition.id, view))
        })
        .collect()
}

fn timeline_clip_from_sequence_clip(
    is_video_track: bool,
    clip: &Clip,
    frame_rate: Rational,
    selected_clips: &[SelectedClipRef],
    library: Option<&AssetLibrary>,
    track_locked: bool,
    link_groups: &BTreeMap<ClipLinkGroupId, (usize, bool)>,
) -> Option<TimelineClip> {
    let selected = selected_clips.iter().any(|selection| selection.clip_id == clip.id);
    let label = clip.label.clone().unwrap_or_else(|| default_clip_label(clip));
    let is_video = is_video_track;
    let kind = if clip.is_adjustment_layer() {
        TimelineClipKind::Adjustment
    } else if clip.is_nested_sequence() {
        TimelineClipKind::NestedSequence
    } else if clip.is_solid_color() {
        TimelineClipKind::SolidColor
    } else if clip.is_basic_title() {
        TimelineClipKind::BasicTitle
    } else if is_video {
        TimelineClipKind::Video
    } else {
        TimelineClipKind::Audio
    };
    let start = clip
        .position
        .to_frame_position(frame_rate, FrameRounding::Nearest)
        .ok()?
        .frame
        .max(0);
    let duration = clip
        .duration
        .to_frame_position(frame_rate, FrameRounding::Ceil)
        .ok()?
        .frame
        .max(1);
    let mut view = TimelineClip::new(label, start, duration)
        .kind(kind)
        .selected(selected)
        .disabled(clip.is_disabled)
        .nested(clip.is_nested_sequence());
    view.link_group_editable = !track_locked;
    if let Some(group) = clip.link_group {
        let (member_count, editable) = link_groups.get(&group).copied().unwrap_or((2, false));
        view = view.linked(group, member_count, editable);
    }
    if let Some(color) = timeline_clip_color(clip, is_video) {
        view = view.with_color(color);
    }
    if kind == TimelineClipKind::Audio
        && let Some(lib) = library
        && let Some(asset_id) = clip.media_asset_id()
        && let Ok(Some(record)) = lib.get_asset(asset_id)
        && let Some(selection) =
            record.admitted_audio_source_selection(AudioSourceComponentId::primary())
    {
        view = view.with_source_identity(
            record.id,
            selection,
            clip.source_origin().to_f64(),
            clip.source_terminal_boundary().ok()?.to_f64(),
        );
    }
    Some(view)
}

pub(in crate::app_ui) fn default_clip_label(clip: &Clip) -> String {
    if clip.is_adjustment_layer() {
        "Adjustment".to_string()
    } else if clip.is_nested_sequence() {
        "Nested Sequence".to_string()
    } else if clip.is_solid_color() {
        "Solid Color".to_string()
    } else if clip.is_basic_title() {
        "Basic Title".to_string()
    } else {
        format!("Clip {}", clip.id)
    }
}

pub(super) fn timeline_clip_color(clip: &Clip, is_video_track: bool) -> Option<Color> {
    if let Some(color) = clip.content.solid_color() {
        return Some(color);
    }
    let colors = current_theme().colors.clone();
    if clip.is_adjustment_layer() {
        Some(colors.timeline_clip_adjustment)
    } else if clip.is_basic_title() {
        Some(colors.timeline_clip_title)
    } else if clip.is_nested_sequence() {
        Some(colors.timeline_clip_nested)
    } else if is_video_track {
        Some(colors.timeline_clip_video)
    } else {
        Some(colors.timeline_clip_audio)
    }
}

pub(super) fn clip_rotation_degrees(clip: &Clip, time: TimelineTime) -> f32 {
    let author_time = clip.clamped_visual_author_time(time).unwrap_or(clip.clip_time_in);
    clip.transform
        .to_property_bag()
        .evaluate(Transform2D::ROTATION_PATH, author_time)
        .and_then(|value| value.as_f32())
        .unwrap_or(0.0)
}

pub(super) fn opacity_curve_model_for_clip(
    clip: &Clip,
    time_base: mondrian_core::Rational,
    author_time: TimelineTime,
) -> Option<InspectorCurveModel> {
    let bag = clip.transform.to_property_bag();
    let opacity = bag.property(Transform2D::OPACITY_PATH)?;
    numeric_curve_model_for_property(opacity, clip, time_base, author_time)
}

pub(super) fn numeric_curve_model_for_property(
    property: &mondrian_core::automation::AnimatedProperty,
    clip: &Clip,
    time_base: mondrian_core::Rational,
    author_time: TimelineTime,
) -> Option<InspectorCurveModel> {
    let range = mondrian_core::TimelineTimeRange::new(
        clip.clip_time_in,
        clip.clip_time_out().ok()?.checked_sub(clip.clip_time_in).ok()?,
    )
    .ok()?;
    numeric_curve_model_in_range(property, range, Some(range), time_base, author_time)
}

/// A missing display contract does not disable otherwise valid scalar animation.
/// Derived soft bounds are a view only; hard bounds retain the scalar type domain.
fn numeric_curve_value_axis(
    property: &mondrian_core::automation::AnimatedProperty,
    author_time: TimelineTime,
) -> Option<mondrian_ui_widgets::CurveValueAxis> {
    use mondrian_core::automation::ParameterNumericRange;
    if let Some(numeric) =
        property.descriptor.schema.numeric.as_ref().and_then(|values| values.first())
    {
        return mondrian_ui_widgets::CurveValueAxis::new(
            numeric.soft_range,
            numeric.hard_range,
            if property.value_type() == PropertyValueType::Int {
                Some(numeric.step.unwrap_or(1.0).round().max(1.0))
            } else {
                numeric.step
            },
        )
        .ok();
    }
    let (min, max) = match property.value_type() {
        PropertyValueType::Float => (-f64::from(f32::MAX), f64::from(f32::MAX)),
        PropertyValueType::Double => (-f64::MAX, f64::MAX),
        PropertyValueType::Int => (i64::MIN as f64, i64::MAX as f64),
        _ => return None,
    };
    let current = property.evaluate(author_time).as_numeric_f64()?;
    if !current.is_finite() {
        return None;
    }
    let mut low = current;
    let mut high = current;
    for key in property.channels().first()?.keyframes() {
        low = low.min(key.value.projection());
        high = high.max(key.value.projection());
    }
    let pad = low.abs().max(high.abs()).max(1.0) * 0.1;
    low = (low - pad).max(min);
    high = (high + pad).min(max);
    if !low.is_finite() || !high.is_finite() || !(high - low).is_finite() || low >= high {
        let pad = current.abs().max(1.0) * 0.1;
        low = (current - pad).max(min);
        high = (current + pad).min(max);
    }
    mondrian_ui_widgets::CurveValueAxis::new(
        ParameterNumericRange::new(low, high).ok()?,
        ParameterNumericRange::new(min, max).ok()?,
        (property.value_type() == PropertyValueType::Int).then_some(1.0),
    )
    .ok()
}

pub(super) fn numeric_curve_model_in_range(
    property: &mondrian_core::automation::AnimatedProperty,
    visible_range: mondrian_core::TimelineTimeRange,
    time_bounds: Option<mondrian_core::TimelineTimeRange>,
    time_base: mondrian_core::Rational,
    author_time: TimelineTime,
) -> Option<InspectorCurveModel> {
    if !property.descriptor.schema.is_animatable
        || property.channel_count() != 1
        || !matches!(
            property.value_type(),
            PropertyValueType::Float | PropertyValueType::Double | PropertyValueType::Int
        )
    {
        return None;
    }
    let value_axis = numeric_curve_value_axis(property, author_time)?;
    let start_tick = visible_range.start;
    let end_tick = visible_range.end().ok()?;
    let duration_ticks = end_tick.checked_sub(start_tick).ok()?;
    if duration_ticks.is_zero() {
        return None;
    }

    let author_value = |value: PropertyValue| {
        let value = value.as_numeric_f64()?;
        value.is_finite().then_some(value)
    };
    let normalized_time = |keyframe_time: TimelineTime| {
        let elapsed = keyframe_time.checked_sub(start_tick).ok()?.to_f64();
        Some((elapsed / duration_ticks.to_f64()).clamp(0.0, 1.0) as f32)
    };

    let channel_keys = property.channels().first()?.keyframes();
    let first = channel_keys.partition_point(|key| key.time < start_tick);
    let last = channel_keys.partition_point(|key| key.time <= end_tick);
    let visible = channel_keys.get(first..last)?;
    let mut keys = Vec::with_capacity(visible.len().saturating_add(2));
    if visible.first().is_none_or(|key| key.time > start_tick) {
        keys.push(InspectorCurveKeyModel {
            keyframe_id: None,
            interpolation: None,
            point: CurvePoint {
                x: 0.0,
                y: author_value(property.evaluate(start_tick))?,
            },
        });
    }
    for key in visible {
        keys.push(InspectorCurveKeyModel {
            keyframe_id: Some(key.id),
            interpolation: Some(interpolation_preset_for_keyframe(key)),
            point: CurvePoint {
                x: normalized_time(key.time)?,
                y: key.value.projection(),
            },
        });
    }
    if visible.last().is_none_or(|key| key.time < end_tick) {
        keys.push(InspectorCurveKeyModel {
            keyframe_id: None,
            interpolation: None,
            point: CurvePoint {
                x: 1.0,
                y: author_value(property.evaluate(end_tick))?,
            },
        });
    }

    const DISPLAY_SEGMENTS: i64 = 128;
    let display_points = (0..=DISPLAY_SEGMENTS)
        .map(|index| {
            let scale = TimeScale::new(index, DISPLAY_SEGMENTS).ok()?;
            let sample_time =
                start_tick.checked_add(duration_ticks.checked_scale(scale).ok()?).ok()?;
            Some(CurvePoint {
                x: index as f32 / DISPLAY_SEGMENTS as f32,
                y: author_value(property.evaluate(sample_time))?,
            })
        })
        .collect::<Option<Vec<_>>>()?;

    Some(InspectorCurveModel {
        selected_keyframe_ids: Vec::new(),
        author_time,
        frame_time_step: TimelineTime::from_frame_position(mondrian_core::FramePosition::new(
            1, time_base,
        ))
        .ok()?,
        curve_source: std::sync::Arc::new(property.clone()),
        visible_range,
        time_bounds,
        property: property.address(),
        value_axis,
        keys,
        display_points,
    })
}

fn interpolation_preset_for_keyframe<T>(
    keyframe: &mondrian_core::automation::Keyframe<T>,
) -> InterpolationType {
    if keyframe.temporal_flags.auto_bezier {
        return InterpolationType::AutoBezier;
    }
    if keyframe.temporal_flags.continuous && !keyframe.temporal_flags.broken_handles {
        return InterpolationType::ContinuousBezier;
    }
    match (keyframe.interp_in, keyframe.interp_out) {
        (KeyframeInterpolation::Hold, KeyframeInterpolation::Hold) => InterpolationType::Hold,
        (KeyframeInterpolation::Linear, KeyframeInterpolation::Linear) => InterpolationType::Linear,
        (KeyframeInterpolation::Linear, KeyframeInterpolation::Bezier(_)) => {
            InterpolationType::EaseIn
        }
        (KeyframeInterpolation::Bezier(_), KeyframeInterpolation::Linear) => {
            InterpolationType::EaseOut
        }
        _ => InterpolationType::Bezier,
    }
}

pub(super) fn timeline_panel(model: &TimelinePanelModel, localizer: &Localizer) -> TimelineView {
    let action_model = std::rc::Rc::new(model.clone());
    let frame_rate = model.timeline_display.frame_rate();
    let in_out_time_base = Rational::new(frame_rate.den, frame_rate.num);
    let timeline = TimelineView::new(model.tracks.clone())
        .with_accessible_name(localizer.text("panel-timeline"))
        .enabled(model.enabled)
        .with_header_width(144.0)
        .with_timeline_display(model.timeline_display)
        .with_playhead(model.playhead_frame)
        .with_effect_markers(&model.effect_markers)
        .with_in_out_points(model.in_point_frame, model.out_point_frame)
        .on_clip_select({
            let action_model = action_model.clone();
            move |clip_ref, _clip, mode| {
                action_model.clip_identity(clip_ref, mode).map(timeline_select_clip_action)
            }
        })
        .on_transition_select({
            let action_model = action_model.clone();
            move |transition_ref, _transition| {
                action_model
                    .transition_identity(transition_ref)
                    .map(video_transition_select_action)
            }
        })
        .on_transition_resize({
            let action_model = action_model.clone();
            move |resize, _transition| {
                action_model
                    .transition_resize_payload(resize)
                    .map(video_transition_set_range_action)
            }
        })
        .on_cut_transition_create({
            let action_model = action_model.clone();
            move |cut_ref| {
                action_model
                    .cut_transition_payload(cut_ref)
                    .map(video_transition_create_cross_dissolve_action)
            }
        })
        .on_track_select({
            let action_model = action_model.clone();
            move |track_ref, _track| {
                action_model.track_identity(track_ref).map(|track| {
                    Action::Select(mondrian_editor_state::action::SelectionTarget::Track(
                        track.track_id,
                    ))
                })
            }
        })
        .on_track_move({
            let action_model = action_model.clone();
            move |movement, _track| action_model.track_move_payload(movement).map(track_move_action)
        })
        .on_track_control({
            let action_model = action_model.clone();
            move |control, track_ref, track| {
                if matches!(
                    control,
                    TimelineTrackControl::Target | TimelineTrackControl::SyncLock
                ) {
                    action_model
                        .track_targeting_payload(control, track_ref, track)
                        .map(track_set_edit_policy_action)
                } else {
                    action_model
                        .track_control_payload(control, track_ref, track)
                        .map(track_set_author_control_action)
                }
            }
        })
        .on_track_add(|kind| {
            let kind = match kind {
                mondrian_ui_widgets::TimelineTrackKind::Video => TrackAddKind::Video,
                mondrian_ui_widgets::TimelineTrackKind::Audio => TrackAddKind::Audio,
            };
            track_add_action(TrackAddPayload { kind })
        })
        .on_asset_drop({
            let action_model = action_model.clone();
            move |drop, _track| {
                action_model.asset_drop_payload(drop).map(timeline_drop_asset_action)
            }
        })
        .on_file_drop({
            let action_model = action_model.clone();
            move |drop, _track| action_model.file_drop_payload(drop).map(timeline_drop_file_action)
        })
        .on_edit_command({
            let action_model = action_model.clone();
            move |command| timeline_edit_command_action(&action_model, command)
        })
        .on_edit_command_available({
            let action_model = action_model.clone();
            move |command| action_model.edit_command_available(command)
        })
        .on_edit_command_shortcut(timeline_edit_command_shortcut_label)
        .on_clip_move({
            let action_model = action_model.clone();
            move |movement, _clip| {
                action_model.move_payload(movement).map(timeline_move_clip_action)
            }
        })
        .on_clip_trim({
            let action_model = action_model.clone();
            move |trim, _clip| action_model.trim_payload(trim).map(timeline_trim_clips_action)
        })
        .on_in_out_point(move |point, frame| {
            timeline_set_in_out_point_action(TimelineSetInOutPointPayload {
                point: timeline_in_out_point_payload_kind(point),
                position: FramePosition::new(frame.max(0), in_out_time_base),
            })
        })
        .on_seek(move |seek| timeline_seek_action_from_widget(seek, in_out_time_base))
        .with_waveform_display(model.waveform_display);
    let timeline = if let Some(source) = model.waveform_source.clone() {
        timeline.with_waveform_lookup(
            move |asset_id, selection, start_secs, end_secs, pixel_width| {
                source.lookup(asset_id, selection, start_secs, end_secs, pixel_width)
            },
        )
    } else {
        timeline
    };
    let timeline = if let Some(message) = &model.empty_message {
        timeline.with_empty_message(localizer.message(message))
    } else {
        timeline
    };
    let timeline = if let Some(scope) = model.menu_scope {
        timeline.on_clip_menu(move |hit, position| {
            Some(scope.request(hit, action_model.clip_id(hit)?, position))
        })
    } else {
        timeline
    };
    with_timeline_toolbar_icons(timeline)
}

fn timeline_seek_action_from_widget(seek: TimelineSeek, time_base: Rational) -> Action {
    timeline_seek_with_source_action(
        FramePosition::new(seek.frame, time_base),
        timeline_seek_source_from_widget(seek.source),
    )
}

fn timeline_seek_source_from_widget(source: WidgetTimelineSeekSource) -> AppTimelineSeekSource {
    match source {
        WidgetTimelineSeekSource::PointerDrag => AppTimelineSeekSource::PointerDrag,
        WidgetTimelineSeekSource::Settled => AppTimelineSeekSource::Settled,
    }
}

fn timeline_in_out_point_payload_kind(point: TimelineInOutPoint) -> TimelineInOutPointKind {
    match point {
        TimelineInOutPoint::In => TimelineInOutPointKind::In,
        TimelineInOutPoint::Out => TimelineInOutPointKind::Out,
    }
}

pub(super) fn timeline_edit_command_action(
    model: &TimelinePanelModel,
    command: TimelineEditCommand,
) -> Option<Action> {
    match command {
        TimelineEditCommand::CutSelection => Some(Action::Cut),
        TimelineEditCommand::CopySelection => Some(Action::Copy),
        TimelineEditCommand::PasteAtPlayhead => Some(Action::Paste),
        TimelineEditCommand::DuplicateSelection => Some(Action::Duplicate),
        TimelineEditCommand::DeleteSelection => Some(Action::DeleteSelection),
        TimelineEditCommand::RippleDeleteSelection => Some(Action::RippleDeleteSelection),
        TimelineEditCommand::SplitAtPlayhead => Some(Action::SplitClipAtPlayhead),
        TimelineEditCommand::TrimSelectionInToPlayhead => Some(
            timeline_trim_selected_clips_to_playhead_action(TimelineTrimPayloadEdge::In),
        ),
        TimelineEditCommand::TrimSelectionOutToPlayhead => Some(
            timeline_trim_selected_clips_to_playhead_action(TimelineTrimPayloadEdge::Out),
        ),
        TimelineEditCommand::RollSelectedCutToPlayhead => {
            Some(timeline_roll_selected_cut_to_playhead_action())
        }
        TimelineEditCommand::EnableSelection => {
            Some(timeline_set_selected_clips_enabled_action(true))
        }
        TimelineEditCommand::DisableSelection => {
            Some(timeline_set_selected_clips_enabled_action(false))
        }
        TimelineEditCommand::LinkSelection => Some(timeline_link_selected_clips_action()),
        TimelineEditCommand::UnlinkSelection => Some(timeline_unlink_selected_clips_action()),
        TimelineEditCommand::LiftInOutRange => Some(timeline_lift_range_action()),
        TimelineEditCommand::ExtractInOutRange => Some(timeline_extract_range_action()),
        TimelineEditCommand::OpenNestedSequence(clip_ref) => {
            model.open_nested_payload(clip_ref).map(timeline_open_nested_sequence_action)
        }
        TimelineEditCommand::MarkInAtPlayhead => Some(Action::MarkInAtPlayhead),
        TimelineEditCommand::MarkOutAtPlayhead => Some(Action::MarkOutAtPlayhead),
        TimelineEditCommand::ClearInOutPoints => Some(timeline_clear_in_out_points_action()),
        TimelineEditCommand::TogglePlayback => Some(Action::TogglePlay),
    }
}

pub(super) fn timeline_edit_command_shortcut_label(command: TimelineEditCommand) -> Option<String> {
    let action = match command {
        TimelineEditCommand::OpenNestedSequence(_)
        | TimelineEditCommand::LinkSelection
        | TimelineEditCommand::UnlinkSelection
        | TimelineEditCommand::LiftInOutRange
        | TimelineEditCommand::ExtractInOutRange => return None,
        TimelineEditCommand::ClearInOutPoints => return None,
        TimelineEditCommand::TogglePlayback => return Some("Space".to_owned()),
        TimelineEditCommand::CutSelection => Action::Cut,
        TimelineEditCommand::CopySelection => Action::Copy,
        TimelineEditCommand::PasteAtPlayhead => Action::Paste,
        TimelineEditCommand::DuplicateSelection => Action::Duplicate,
        TimelineEditCommand::DeleteSelection => Action::DeleteSelection,
        TimelineEditCommand::RippleDeleteSelection => Action::RippleDeleteSelection,
        TimelineEditCommand::SplitAtPlayhead => Action::SplitClipAtPlayhead,
        TimelineEditCommand::TrimSelectionInToPlayhead => {
            timeline_trim_selected_clips_to_playhead_action(TimelineTrimPayloadEdge::In)
        }
        TimelineEditCommand::TrimSelectionOutToPlayhead => {
            timeline_trim_selected_clips_to_playhead_action(TimelineTrimPayloadEdge::Out)
        }
        TimelineEditCommand::RollSelectedCutToPlayhead => {
            timeline_roll_selected_cut_to_playhead_action()
        }
        TimelineEditCommand::EnableSelection => timeline_set_selected_clips_enabled_action(true),
        TimelineEditCommand::DisableSelection => timeline_set_selected_clips_enabled_action(false),
        TimelineEditCommand::MarkInAtPlayhead => Action::MarkInAtPlayhead,
        TimelineEditCommand::MarkOutAtPlayhead => Action::MarkOutAtPlayhead,
    };
    shortcut_label_for_action(&action)
}
