//! Semantic Action adapter for the application composition root.
//!
//! UI intent is routed to the owning domain Interface. Project mutations go
//! through `AuthoringSession`; transport intent goes through `PlaybackEngine`.

use crate::app::media_asset_mutation::MediaAssetMutationKind;
use crate::app::preview_quality::normalize_preview_resolution_scale;
use crate::app::product_action::{
    AssetAudioComponentRebindPayload, AssetLibraryMovePayload, AssetLibrarySelectionPayload,
    AssetProductAction, AssetRelinkPayload, AssetRenameFolderPayload, AssetRenamePayload,
    AssetSetInterpretationPayload, AssetSetProxyModePayload, AssetTargetPayload, ClipProductAction,
    ExportDraftEdit, ExportProductAction, ParameterValueWrite, ProductAction,
    ProjectCreateWithSettingsPayload, ProjectProductAction, ProjectRecoverFromAutosavePayload,
    SequenceProductAction, TimelineClipSelectionModePayload, TimelineProductAction, TrackAddKind,
    TrackAuthorControl, TrackEditPolicyControl, TrackProductAction, VideoTransitionProductAction,
    VideoTransitionTargetPayload, ViewerProductAction, VisualEffectProductAction,
    VisualEffectSetParameterValuePayload,
};
#[cfg(test)]
use crate::app::product_action::{
    TimelineMoveClipPayload, TimelineSelectClipPayload, TIMELINE_NAMESPACE,
};
use crate::app::proxy_generation::{
    resolve_app_state_proxy_color_contract, ProxyGenerationOrigin, ProxyGenerationRequestOutcome,
};
use crate::app::selection::resolve_track_selection;
use crate::app::timeline_position::lower_nearest_sequence_frame;
use crate::app::AppMessage;
#[cfg(test)]
use crate::app::SelectedClipRef;
use crate::app::{AppClipboardKind, AppState, ClipOverlapMode, ClipSelectionMode};
use mondrian_assets::{AssetKind, AssetRecord};
use mondrian_core::automation::PropertyHost;
#[cfg(test)]
use mondrian_core::automation::{PropertyMutation, PropertyValue};
use mondrian_core::events::AppEvent;
use mondrian_core::types::{AssetId, ClipId, EffectId, FramePosition};
use mondrian_core::{FrameRounding, MondrianError, Result, TimelineTime};
use mondrian_export::queue::ExportCancelOutcome;
#[cfg(test)]
use mondrian_timeline::audio::AudioComponentSource;
#[cfg(test)]
use mondrian_timeline::clip::Transform2D;
use mondrian_timeline::clip::{Clip, TrimEdge};
use std::path::PathBuf;
#[cfg(test)]
use std::time::Duration;

enum AssetLibrarySubject {
    Asset(String),
    Folder(String),
}

impl AppState {
    /// Dispatch one semantic Action into its owning product Interface.
    ///
    /// An Action handled by a shell-only Interface, an unknown namespace, or
    /// an unimplemented product path is rejected. A caller must never infer
    /// successful execution from a silent no-op.
    pub fn dispatch_action(&mut self, action: mondrian_editor_state::Action) -> Result<()> {
        use mondrian_editor_state::Action;

        let is_portable_cancel = matches!(
            &action,
            Action::Custom { namespace, name, .. }
                if namespace == crate::app::ui_actions::APP_SHELL_NAMESPACE
                    && name == crate::app::ui_actions::APP_SHELL_CANCEL_PORTABLE_PACKAGE_EXPORT
        );
        if self.project_lifecycle_blocks_actions() && !is_portable_cancel {
            return Err(MondrianError::ActionNotExecuted {
                action: "project_lifecycle_handoff".to_owned(),
                reason: "项目正在打开或安全关闭，或持久化所有权未能证明；作者操作保持冻结"
                    .to_owned(),
            });
        }

        if self.cancel_native_viewer_parameter_gesture()? && matches!(action, Action::Undo) {
            return Ok(());
        }
        if let Some(gesture) = super::parameter_gesture::ParameterGestureAction::decode(&action)? {
            return self.dispatch_parameter_gesture(gesture);
        }

        if let Some(stroke) = super::paint_authoring::PaintStrokeAction::decode(&action)? {
            return self.commit_paint_stroke(stroke);
        }

        if let Some(product_action) = ProductAction::decode_external(&action).map_err(|error| {
            let step_id = error.dispatch_step_id();
            MondrianError::WorkflowStepFailed { step_id, reason: error.to_string() }
        })? {
            return self.dispatch_product_action(product_action);
        }

        match action {
            // ── 播放控制（已有方法）───────────────────────────────────────
            Action::Play => self.play(),
            Action::Pause => self.pause(),
            Action::TogglePlay => {
                if self.is_playing() {
                    self.pause()
                } else {
                    self.play()
                }
            }
            Action::ShuttleReverse => {
                self.shuttle(mondrian_playback::PlaybackShuttleDirection::Reverse)
            }
            Action::ShuttleStop => self.pause(),
            Action::ShuttleForward => {
                self.shuttle(mondrian_playback::PlaybackShuttleDirection::Forward)
            }
            Action::Seek(position) => {
                let frame = self.sequence_frame_from_action_position("seek", position)?;
                self.seek(frame)
            }
            Action::StepForward => {
                self.seek(self.current_frame().checked_add(1).ok_or_else(|| {
                    MondrianError::ActionNotExecuted {
                        action: "step_forward".to_owned(),
                        reason: "timeline frame arithmetic overflow".to_owned(),
                    }
                })?)
            }
            Action::StepBack => {
                let previous = self.current_frame().checked_sub(1).ok_or_else(|| {
                    MondrianError::ActionNotExecuted {
                        action: "step_back".to_owned(),
                        reason: "timeline frame arithmetic overflow".to_owned(),
                    }
                })?;
                self.seek(previous.max(0))
            }
            Action::GoToStart => self.seek(0),
            Action::GoToEnd => {
                let end = self.last_content_frame()?;
                if end >= 0 {
                    self.seek(end)
                } else {
                    Err(MondrianError::ActionNotExecuted {
                        action: "go_to_end".to_owned(),
                        reason: "active Sequence has no valid terminal frame".to_owned(),
                    })
                }
            }

            // ── 选择（当前 AppState 可表达 track / clip / mask / animation selection）──
            Action::Select(target) => self.select_from_action(target),
            Action::SelectAll => {
                self.select_all_clips();
                Ok(())
            }
            Action::DeselectAll => {
                self.clear_selection();
                Ok(())
            }

            // ── 撤销/重做（已有方法）─────────────────────────────────────
            Action::Undo => {
                if self.undo_timeline()? {
                    Ok(())
                } else {
                    Err(MondrianError::ActionNotExecuted {
                        action: "undo".to_owned(),
                        reason: "撤销历史为空".to_owned(),
                    })
                }
            }
            Action::Redo => {
                if self.redo_timeline()? {
                    Ok(())
                } else {
                    Err(MondrianError::ActionNotExecuted {
                        action: "redo".to_owned(),
                        reason: "重做历史为空".to_owned(),
                    })
                }
            }

            // ── 剪贴板（动画关键帧优先，否则使用 timeline clip clipboard）──
            Action::Copy => self.copy_from_action(),
            Action::Cut => self.cut_from_action(),
            Action::Paste => self.paste_from_action(),
            Action::Duplicate => self.duplicate_from_action(),

            // ── 时间线编辑（复用已有 undoable 命令层）────────────────────
            Action::DeleteSelection => self.delete_selection_from_ui(false),
            Action::RippleDeleteSelection => self.delete_selection_from_ui(true),
            Action::SplitClipAtPlayhead => {
                let split_count = self.split_at_playhead()?;
                require_action_executed(
                    split_count > 0,
                    "split_clip_at_playhead",
                    "播放头未命中可拆分的未锁定片段",
                )
            }
            Action::MarkInAtPlayhead => self.mark_in_at_current_frame(),
            Action::MarkOutAtPlayhead => self.mark_out_at_current_frame(),
            Action::NudgeClip { clip_id, delta_frames } => {
                self.nudge_clip_from_action(clip_id, delta_frames)
            }
            Action::MoveClipToTrack { clip_id, target_track, position } => {
                let frame =
                    self.sequence_frame_from_action_position("move_clip_to_track", position)?;
                self.move_clip_to_track_from_action(clip_id, target_track, frame)
            }
            Action::TrimClipStart { clip_id, new_source_in } => {
                self.trim_clip_source_from_action(clip_id, TrimEdge::In, new_source_in)
            }
            Action::TrimClipEnd { clip_id, new_source_out } => {
                self.trim_clip_source_from_action(clip_id, TrimEdge::Out, new_source_out)
            }
            // ── 项目操作 ──────────────────────────────────────────────────
            Action::OpenProject(path) => self.open_project_from_action(path),
            Action::SaveProject => {
                self.request_project_save().map_err(|error| {
                    self.note_save_failure(
                        false,
                        false,
                        super::ProjectPersistenceFailureCategory::RequestRejected,
                    );
                    mondrian_core::MondrianError::Other(error)
                })?;
                self.set_status_hint(AppMessage::new("status-saving"), false);
                Ok(())
            }
            Action::SaveProjectAs(path) => self.save_project_as_from_action(path),
            Action::CloseProject => {
                self.close_project().map_err(mondrian_core::MondrianError::Other)?;
                Ok(())
            }
            Action::ImportMedia(paths) => self.import_media_from_action(paths),

            Action::Custom { namespace, name, payload }
                if namespace == crate::app::ui_actions::APP_SHELL_NAMESPACE
                    && name == crate::app::ui_actions::APP_SHELL_EXPORT_PORTABLE_PACKAGE =>
            {
                let target: PathBuf = serde_json::from_value(payload).map_err(|error| {
                    MondrianError::WorkflowStepFailed {
                        step_id: "export_portable_package".to_owned(),
                        reason: error.to_string(),
                    }
                })?;
                self.request_portable_project_export(target).map_err(MondrianError::Other)
            }
            Action::Custom { namespace, name, .. }
                if namespace == crate::app::ui_actions::APP_SHELL_NAMESPACE
                    && name == crate::app::ui_actions::APP_SHELL_CANCEL_PORTABLE_PACKAGE_EXPORT =>
            {
                require_action_executed(
                    self.cancel_portable_project_export(),
                    "cancel_portable_package_export",
                    "当前没有正在运行的项目打包",
                )
            }

            Action::Custom { namespace, name, .. } => {
                if let Some(error) = ProductAction::unknown_external_action_error(&namespace, &name)
                {
                    Err(error)
                } else {
                    Err(MondrianError::WorkflowStepFailed {
                        step_id: "dispatch_action".to_owned(),
                        reason: format!(
                            "Action has no AppState product Interface implementation: Custom {{ namespace: {namespace:?}, name: {name:?} }}"
                        ),
                    })
                }
            }
            unsupported => Err(MondrianError::WorkflowStepFailed {
                step_id: "dispatch_action".to_owned(),
                reason: format!(
                    "Action has no AppState product Interface implementation: {unsupported:?}"
                ),
            }),
        }
    }

    fn copy_from_action(&mut self) -> Result<()> {
        if !self.can_copy_to_app_clipboard() {
            return Err(action_not_executed(
                "copy",
                "当前没有可复制的片段或动画关键帧",
            ));
        }
        let Some(selection) = self.primary_selected_clip() else {
            let copied = self.copy_selected_clips_to_clipboard()?;
            return require_action_executed(copied, "copy", "当前没有可复制的片段");
        };
        if self.has_selected_animation_keyframes_for_clip(selection.clip_id) {
            let copied = self.copy_selected_animation_keyframes(selection)?;
            require_action_executed(copied, "copy", "当前没有可复制的动画关键帧")
        } else {
            let copied = self.copy_selected_clips_to_clipboard()?;
            require_action_executed(copied, "copy", "当前没有可复制的片段")
        }
    }

    fn cut_from_action(&mut self) -> Result<()> {
        let removed = self.cut_selected_clips_to_clipboard()?;
        require_action_executed(removed > 0, "cut", "当前没有可剪切的未锁定片段")
    }

    fn open_project_from_action(&mut self, path: PathBuf) -> Result<()> {
        if path.as_os_str().is_empty() {
            return Err(action_not_executed("open_project", "项目路径不能为空"));
        }
        self.request_project_open(path).map_err(|err| {
            let reason = err.to_string();
            self.set_status_hint(
                AppMessage::new("status-open-failed")
                    .with_message("reason", AppMessage::from_anyhow(&err)),
                true,
            );
            MondrianError::WorkflowStepFailed { step_id: "open_project".to_string(), reason }
        })
    }

    fn save_project_as_from_action(&mut self, path: PathBuf) -> Result<()> {
        if path.as_os_str().is_empty() {
            return Err(action_not_executed("save_project_as", "目标路径不能为空"));
        }
        if !self.has_open_project() {
            let reason = "当前无可另存项目".to_string();
            self.set_status_hint(
                AppMessage::new("status-save-failed")
                    .with_message("error", AppMessage::new("reason-no-project-save-as")),
                true,
            );
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "save_project_as".to_string(),
                reason,
            });
        }
        let target =
            Self::confirm_project_save_as(path).map_err(|err| self.save_project_as_failure(err))?;
        self.save_confirmed_project_as_from_action(target)
    }

    pub(crate) fn save_confirmed_project_as_from_action(
        &mut self,
        target: super::ConfirmedProjectSaveAs,
    ) -> Result<()> {
        let display_path = target.target_file.display().to_string();
        self.submit_confirmed_project_save_as(target)
            .map_err(|err| self.save_project_as_failure(err))?;
        self.set_status_hint(
            AppMessage::new("status-save-as-started").with_text("path", display_path),
            false,
        );
        Ok(())
    }

    fn save_project_as_failure(&mut self, err: anyhow::Error) -> MondrianError {
        // A rejected Save As never acquired destination authority. Reopen the picker.
        self.note_save_failure(
            false,
            true,
            super::ProjectPersistenceFailureCategory::RequestRejected,
        );
        let reason = err.to_string();
        self.set_status_hint(
            AppMessage::new("status-save-as-failed")
                .with_message("reason", AppMessage::from_anyhow(&err)),
            true,
        );
        MondrianError::WorkflowStepFailed { step_id: "save_project_as".to_string(), reason }
    }

    fn create_project_from_ui(&mut self, payload: ProjectCreateWithSettingsPayload) -> Result<()> {
        if payload.project_file.as_os_str().is_empty() {
            return Err(action_not_executed("create_project", "项目路径不能为空"));
        }
        let project_file = super::ensure_project_extension(payload.project_file);
        let name = if payload.name.trim().is_empty() {
            project_file
                .file_stem()
                .and_then(|stem| stem.to_str())
                .filter(|stem| !stem.trim().is_empty())
                .map(|stem| stem.trim().to_string())
                .unwrap_or_else(|| "Untitled".to_string())
        } else {
            payload.name.trim().to_string()
        };

        self.create_new_project_with_settings_at(
            project_file.clone(),
            &name,
            payload.sequence_settings,
            payload.color_environment,
            payload.project_settings,
        )
        .map_err(|err| {
            let reason = err.to_string();
            self.set_status_hint(
                AppMessage::new("status-create-project-failed")
                    .with_message("reason", AppMessage::from_anyhow(&err)),
                true,
            );
            MondrianError::WorkflowStepFailed { step_id: "create_project".to_string(), reason }
        })?;
        self.set_status_hint(
            AppMessage::new("status-created-project")
                .with_text("path", (project_file.display()).to_string()),
            false,
        );
        Ok(())
    }

    fn recover_project_from_autosave_ui(
        &mut self,
        payload: ProjectRecoverFromAutosavePayload,
    ) -> Result<()> {
        let project_file = payload.candidate.project_file.clone();
        self.open_project_from_autosave_snapshot(payload.candidate).map_err(|err| {
            let reason = err.to_string();
            self.set_status_hint(
                AppMessage::new("status-recovery-failed")
                    .with_message("reason", AppMessage::from_anyhow(&err)),
                true,
            );
            MondrianError::WorkflowStepFailed { step_id: "recover_project".to_string(), reason }
        })?;
        self.set_status_hint(
            AppMessage::new("status-recovered")
                .with_text("path", (project_file.display()).to_string()),
            false,
        );
        Ok(())
    }

    fn import_media_from_action(&mut self, paths: Vec<PathBuf>) -> Result<()> {
        self.import_media_into_folder_from_action(paths, None)
    }

    fn import_media_into_folder_from_action(
        &mut self,
        paths: Vec<PathBuf>,
        folder_id: Option<&str>,
    ) -> Result<()> {
        if paths.is_empty() {
            return Err(action_not_executed(
                "import_media",
                "没有提供待导入的媒体文件",
            ));
        }
        if paths.iter().any(|path| path.as_os_str().is_empty()) {
            let reason = "媒体路径不能为空".to_string();
            self.set_status_hint(
                AppMessage::new("status-import-failed")
                    .with_message("reason", AppMessage::new("reason-empty-media-path")),
                true,
            );
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "import_media".to_string(),
                reason,
            });
        }

        let library = self.asset_library_handle().ok_or_else(|| {
            let reason = "素材库未连接".to_string();
            self.set_status_hint(
                AppMessage::new("status-import-failed")
                    .with_message("reason", AppMessage::new("reason-library-disconnected")),
                true,
            );
            MondrianError::WorkflowStepFailed { step_id: "import_media".to_string(), reason }
        })?;

        if let Some(folder_id) = folder_id
            && !library.folder_exists(folder_id)?
        {
            let reason = format!("目标素材文件夹不存在：{folder_id}");
            self.set_status_hint(
                AppMessage::new("status-import-failed").with_text("reason", reason.clone()),
                true,
            );
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "import_media".to_string(),
                reason,
            });
        }

        drop(library);
        self.start_media_import_batch(paths, folder_id.map(str::to_owned))
    }

    fn relink_asset_from_ui(&mut self, payload: AssetRelinkPayload) -> Result<()> {
        self.request_media_asset_mutation(
            payload.asset_id,
            Some(payload.path),
            MediaAssetMutationKind::Relink,
        )
        .map_err(|err| {
            let reason = err.to_string();
            self.set_status_hint(
                AppMessage::new("status-relink-failed")
                    .with_message("reason", AppMessage::from_error(&err)),
                true,
            );
            MondrianError::WorkflowStepFailed { step_id: "relink_asset".to_string(), reason }
        })?;
        Ok(())
    }

    fn refresh_audio_components_from_ui(&mut self, payload: AssetTargetPayload) -> Result<()> {
        self.request_media_asset_mutation(
            payload.asset_id,
            None,
            MediaAssetMutationKind::RefreshAudioComponents,
        )
        .map_err(|error| {
            let reason = error.to_string();
            self.set_status_hint(
                AppMessage::new("status-audio-probe-failed")
                    .with_message("reason", AppMessage::from_error(&error)),
                true,
            );
            MondrianError::WorkflowStepFailed {
                step_id: "assets_refresh_audio_components".to_string(),
                reason,
            }
        })?;
        self.set_status_hint(AppMessage::new("status-audio-probe-started"), false);
        Ok(())
    }

    fn rebind_audio_component_from_ui(
        &mut self,
        payload: AssetAudioComponentRebindPayload,
    ) -> Result<()> {
        self.request_media_asset_mutation(
            payload.asset_id,
            None,
            MediaAssetMutationKind::RebindAudioComponent {
                component_id: payload.component_id,
                stream_index: payload.stream_index,
            },
        )
        .map_err(|error| {
            let reason = error.to_string();
            self.set_status_hint(
                AppMessage::new("status-audio-rebind-failed")
                    .with_message("reason", AppMessage::from_error(&error)),
                true,
            );
            MondrianError::WorkflowStepFailed {
                step_id: "assets_rebind_audio_component".to_string(),
                reason,
            }
        })?;
        self.set_status_hint(AppMessage::new("status-audio-rebind-started"), false);
        Ok(())
    }

    fn rename_asset_from_ui(&mut self, payload: AssetRenamePayload) -> Result<()> {
        let library = self.asset_library_handle().ok_or_else(|| {
            let reason = "素材库未连接".to_string();
            self.set_status_hint(
                AppMessage::new("status-rename-asset-failed")
                    .with_message("reason", AppMessage::new("reason-library-disconnected")),
                true,
            );
            MondrianError::WorkflowStepFailed { step_id: "rename_asset".to_string(), reason }
        })?;
        let requested_name = payload.name.trim();
        let asset =
            library
                .get_asset(payload.asset_id)?
                .ok_or_else(|| MondrianError::AssetNotFound {
                    asset_id: payload.asset_id.to_string(),
                })?;
        if asset.name == requested_name {
            return Err(action_not_executed(
                "rename_asset",
                "素材已经使用请求的名称",
            ));
        }
        library.rename_asset(payload.asset_id, &payload.name).map_err(|err| {
            let reason = err.to_string();
            self.set_status_hint(
                AppMessage::new("status-rename-asset-failed")
                    .with_message("reason", AppMessage::from_error(&err)),
                true,
            );
            MondrianError::WorkflowStepFailed { step_id: "rename_asset".to_string(), reason }
        })?;
        self.event_bus.publish(mondrian_core::events::AppEvent::AssetLibraryReloaded);
        self.set_status_hint(
            AppMessage::new("status-renamed-asset")
                .with_text("name", (payload.name.trim()).to_string()),
            false,
        );
        Ok(())
    }

    fn set_asset_interpretation_from_ui(
        &mut self,
        payload: AssetSetInterpretationPayload,
    ) -> Result<()> {
        payload.interpretation.camera_raw.validate().map_err(|error| {
            MondrianError::WorkflowStepFailed {
                step_id: "set_asset_interpretation".to_owned(),
                reason: error.to_string(),
            }
        })?;
        let library = self.asset_library_handle().ok_or_else(|| {
            let reason = "素材库未连接".to_string();
            self.set_status_hint(
                AppMessage::new("status-interpret-failed")
                    .with_message("reason", AppMessage::new("reason-library-disconnected")),
                true,
            );
            MondrianError::WorkflowStepFailed {
                step_id: "set_asset_interpretation".to_string(),
                reason,
            }
        })?;
        let asset_name =
            library
                .get_asset(payload.asset_id)?
                .ok_or_else(|| MondrianError::AssetNotFound {
                    asset_id: payload.asset_id.to_string(),
                })?;
        if asset_name.interpretation == payload.interpretation {
            return Err(action_not_executed(
                "set_asset_interpretation",
                "素材已经使用请求的解释设置",
            ));
        }
        let asset_name = asset_name.name;
        library
            .set_asset_interpretation(payload.asset_id, payload.interpretation)
            .map_err(|err| {
                let reason = err.to_string();
                self.set_status_hint(
                    AppMessage::new("status-interpret-failed")
                        .with_message("reason", AppMessage::from_error(&err)),
                    true,
                );
                MondrianError::WorkflowStepFailed {
                    step_id: "set_asset_interpretation".to_string(),
                    reason,
                }
            })?;
        self.invalidate_source_monitor_for_asset(payload.asset_id);
        self.event_bus.publish(AppEvent::AssetLibraryReloaded);
        self.set_status_hint(
            AppMessage::new("status-interpreted").with_text("asset_name", asset_name.clone()),
            false,
        );
        Ok(())
    }

    fn rename_folder_from_ui(&mut self, payload: AssetRenameFolderPayload) -> Result<()> {
        let library = self.asset_library_handle().ok_or_else(|| {
            let reason = "素材库未连接".to_string();
            self.set_status_hint(
                AppMessage::new("status-rename-folder-failed")
                    .with_message("reason", AppMessage::new("reason-library-disconnected")),
                true,
            );
            MondrianError::WorkflowStepFailed { step_id: "rename_folder".to_string(), reason }
        })?;
        let requested_name = payload.name.trim();
        let folder = library
            .list_folders()?
            .into_iter()
            .find(|folder| folder.id == payload.folder_id)
            .ok_or_else(|| MondrianError::AssetDbError {
                reason: format!("文件夹不存在：{}", payload.folder_id),
            })?;
        if folder.name == requested_name {
            return Err(action_not_executed(
                "rename_folder",
                "文件夹已经使用请求的名称",
            ));
        }
        library.rename_folder(&payload.folder_id, &payload.name).map_err(|err| {
            let reason = err.to_string();
            self.set_status_hint(
                AppMessage::new("status-rename-folder-failed")
                    .with_message("reason", AppMessage::from_error(&err)),
                true,
            );
            MondrianError::WorkflowStepFailed { step_id: "rename_folder".to_string(), reason }
        })?;
        self.event_bus.publish(mondrian_core::events::AppEvent::AssetLibraryReloaded);
        self.set_status_hint(
            AppMessage::new("status-renamed-folder")
                .with_text("name", (payload.name.trim()).to_string()),
            false,
        );
        Ok(())
    }

    fn proxy_asset_from_ui(&mut self, asset_id: AssetId) -> Result<AssetRecord> {
        let library = self.asset_library_handle().ok_or_else(|| {
            let reason = "素材库未连接".to_string();
            self.set_status_hint(
                AppMessage::new("status-proxy-mode-failed")
                    .with_message("reason", AppMessage::new("reason-library-disconnected")),
                true,
            );
            MondrianError::WorkflowStepFailed {
                step_id: "set_asset_proxy_mode".to_string(),
                reason,
            }
        })?;
        let asset = library.get_asset(asset_id)?.ok_or_else(|| {
            let error = MondrianError::AssetNotFound { asset_id: asset_id.to_string() };
            self.set_status_hint(
                AppMessage::new("status-proxy-mode-failed")
                    .with_message("reason", AppMessage::from_error(&error)),
                true,
            );
            error
        })?;
        if !matches!(asset.kind, AssetKind::Video) {
            let reason = "只有视频素材支持代理模式".to_string();
            self.set_status_hint(
                AppMessage::new("status-proxy-mode-failed")
                    .with_message("reason", AppMessage::new("reason-proxy-video-only")),
                true,
            );
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "set_asset_proxy_mode".to_string(),
                reason,
            });
        }
        Ok(asset)
    }

    fn set_asset_proxy_mode_from_ui(&mut self, payload: AssetSetProxyModePayload) -> Result<()> {
        let asset = self.proxy_asset_from_ui(payload.asset_id)?;
        if self.proxy_mode_assets().contains(&payload.asset_id) == payload.enabled {
            return Err(action_not_executed(
                "set_asset_proxy_mode",
                "素材代理偏好已经处于请求状态",
            ));
        }
        if payload.enabled && !self.project_settings().proxy_enabled {
            let reason = "项目已禁用代理工作流，请先在项目设置中启用代理".to_string();
            self.set_status_hint(
                AppMessage::new("status-proxy-mode-failed")
                    .with_message("reason", AppMessage::new("reason-proxy-project-disabled")),
                true,
            );
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "set_asset_proxy_mode".into(),
                reason,
            });
        }
        if payload.enabled && asset.file_path().is_none() {
            return Err(action_not_executed(
                "set_asset_proxy_mode",
                "视频素材没有文件源",
            ));
        }

        // The preference is an author transaction; generation availability
        // cannot erase it. A failed generation remains recoverable by retry
        // or relinking the same Asset.
        self.set_asset_proxy_mode(payload.asset_id, payload.enabled)?;
        if !payload.enabled {
            self.set_status_hint(
                AppMessage::new("status-proxy-disabled").with_text("name", asset.name.to_string()),
                false,
            );
            return Ok(());
        }

        match self.submit_asset_proxy_generation(&asset) {
            Ok(outcome) => {
                self.report_proxy_generation_request(&asset, outcome, "status-proxy-enabled")
            }
            Err(error) => self.set_status_hint(
                AppMessage::new("status-proxy-intent-generation-failed")
                    .with_text("name", asset.name.to_string())
                    .with_text("reason", error.to_string()),
                true,
            ),
        }
        Ok(())
    }

    fn retry_asset_proxy_from_ui(&mut self, asset_id: AssetId) -> Result<()> {
        let asset = self.proxy_asset_from_ui(asset_id)?;
        if !self.project_settings().proxy_enabled || !self.proxy_mode_assets().contains(&asset_id) {
            return Err(action_not_executed(
                "retry_asset_proxy",
                "素材或项目未启用代理工作流",
            ));
        }
        match self.submit_asset_proxy_generation(&asset) {
            Ok(outcome) => {
                self.report_proxy_generation_request(&asset, outcome, "status-proxy-ready");
                Ok(())
            }
            Err(error) => {
                self.set_status_hint(
                    AppMessage::new("status-proxy-failed").with_text("detail", error.to_string()),
                    true,
                );
                Err(error)
            }
        }
    }

    fn submit_asset_proxy_generation(
        &self,
        asset: &AssetRecord,
    ) -> Result<ProxyGenerationRequestOutcome> {
        let error = |reason: String| MondrianError::WorkflowStepFailed {
            step_id: "generate_asset_proxy".to_owned(),
            reason,
        };
        let source_path = asset
            .file_path()
            .map(PathBuf::from)
            .ok_or_else(|| error("视频素材没有文件源".to_owned()))?;
        let color = resolve_app_state_proxy_color_contract(self, asset).map_err(error)?;
        let outcome = self.request_proxy_generation(
            asset.id,
            source_path,
            self.proxy_config(),
            color,
            ProxyGenerationOrigin::User,
        );
        match outcome {
            ProxyGenerationRequestOutcome::RetainedFailure(failure)
            | ProxyGenerationRequestOutcome::Failed(failure) => Err(error(failure.detail)),
            outcome => Ok(outcome),
        }
    }

    fn report_proxy_generation_request(
        &mut self,
        asset: &AssetRecord,
        outcome: ProxyGenerationRequestOutcome,
        fresh_message: &'static str,
    ) {
        let id = match outcome {
            ProxyGenerationRequestOutcome::AlreadyFresh
            | ProxyGenerationRequestOutcome::Admitted {
                prior_status: mondrian_media::ProxyStatus::Fresh,
            } => fresh_message,
            ProxyGenerationRequestOutcome::Admitted {
                prior_status: mondrian_media::ProxyStatus::Stale,
            } => "status-proxy-regenerating",
            ProxyGenerationRequestOutcome::Admitted {
                prior_status: mondrian_media::ProxyStatus::Missing,
            }
            | ProxyGenerationRequestOutcome::Deduplicated { .. } => "status-proxy-generating",
            ProxyGenerationRequestOutcome::RetainedFailure(failure)
            | ProxyGenerationRequestOutcome::Failed(failure) => {
                self.set_status_hint(
                    AppMessage::new("status-proxy-failed").with_text("detail", failure.detail),
                    true,
                );
                return;
            }
        };
        self.set_status_hint(
            AppMessage::new(id).with_text("name", asset.name.to_string()),
            false,
        );
    }

    fn remove_asset_library_entries(
        &mut self,
        payload: AssetLibrarySelectionPayload,
    ) -> Result<()> {
        if payload.asset_ids.is_empty() && payload.folder_ids.is_empty() {
            return Err(action_not_executed(
                "remove_asset_library_entries",
                "当前没有可删除的素材或文件夹选择",
            ));
        }
        let library = self.asset_library_handle().ok_or_else(|| {
            let reason = "素材库未连接".to_string();
            self.set_status_hint(
                AppMessage::new("status-remove-assets-failed")
                    .with_message("reason", AppMessage::new("reason-library-disconnected")),
                true,
            );
            MondrianError::WorkflowStepFailed {
                step_id: "remove_asset_library_entries".to_string(),
                reason,
            }
        })?;
        let single_subject = match (payload.asset_ids.as_slice(), payload.folder_ids.as_slice()) {
            ([asset_id], []) => library
                .get_asset(*asset_id)?
                .map(|asset| AssetLibrarySubject::Asset(asset.name)),
            ([], [folder_id]) => library
                .list_folders()?
                .into_iter()
                .find(|folder| folder.id == *folder_id)
                .map(|folder| AssetLibrarySubject::Folder(folder.name)),
            _ => None,
        };
        let outcome = library
            .retire_assets_and_delete_folders(&payload.asset_ids, &payload.folder_ids)
            .map_err(|err| {
                let reason = err.to_string();
                self.set_status_hint(
                    AppMessage::new("status-remove-assets-failed")
                        .with_message("reason", AppMessage::from_error(&err)),
                    true,
                );
                MondrianError::WorkflowStepFailed {
                    step_id: "remove_asset_library_entries".to_string(),
                    reason,
                }
            })?;

        if outcome.retired_assets + outcome.deleted_folders == 0 {
            return Err(action_not_executed(
                "remove_asset_library_entries",
                "素材库已经处于请求的状态",
            ));
        }
        let mut retired_ids = Vec::new();
        for asset_id in payload.asset_ids {
            if !retired_ids.contains(&asset_id) {
                retired_ids.push(asset_id);
                self.invalidate_source_monitor_for_asset(asset_id);
                self.event_bus
                    .publish(mondrian_core::events::AppEvent::AssetRetired { asset_id });
            }
        }
        self.event_bus.publish(mondrian_core::events::AppEvent::AssetLibraryReloaded);
        if let Some(subject) = single_subject {
            let message = match subject {
                AssetLibrarySubject::Asset(name) => {
                    AppMessage::new("status-removed-asset").with_text("name", name.clone())
                }
                AssetLibrarySubject::Folder(name) => {
                    AppMessage::new("status-removed-folder").with_text("name", name.clone())
                }
            };
            self.set_status_hint(message, false);
        } else {
            self.set_status_hint(
                AppMessage::new("status-removed-selection")
                    .with_count("assets", outcome.retired_assets)
                    .with_count("folders", outcome.deleted_folders),
                false,
            );
        }
        Ok(())
    }

    fn move_asset_library_entries(&mut self, mut payload: AssetLibraryMovePayload) -> Result<()> {
        if payload.asset_ids.is_empty() && payload.folder_ids.is_empty() {
            return Err(action_not_executed(
                "move_asset_library_entries",
                "当前没有可移动的素材或文件夹选择",
            ));
        }
        if let Some(target_folder_id) = payload.target_folder_id.as_deref() {
            payload.folder_ids.retain(|folder_id| folder_id != target_folder_id);
        }
        if payload.asset_ids.is_empty() && payload.folder_ids.is_empty() {
            return Err(action_not_executed(
                "move_asset_library_entries",
                "目标文件夹不能同时作为唯一移动对象",
            ));
        }
        let library = self.asset_library_handle().ok_or_else(|| {
            let reason = "素材库未连接".to_string();
            self.set_status_hint(
                AppMessage::new("status-move-assets-failed")
                    .with_message("reason", AppMessage::new("reason-library-disconnected")),
                true,
            );
            MondrianError::WorkflowStepFailed {
                step_id: "move_asset_library_entries".to_string(),
                reason,
            }
        })?;
        let folders = library.list_folders().map_err(|err| {
            let reason = err.to_string();
            self.set_status_hint(
                AppMessage::new("status-move-assets-failed")
                    .with_message("reason", AppMessage::from_error(&err)),
                true,
            );
            MondrianError::WorkflowStepFailed {
                step_id: "move_asset_library_entries".to_string(),
                reason,
            }
        })?;
        let single_subject = match (payload.asset_ids.as_slice(), payload.folder_ids.as_slice()) {
            ([asset_id], []) => library
                .get_asset(*asset_id)?
                .map(|asset| AssetLibrarySubject::Asset(asset.name)),
            ([], [folder_id]) => folders
                .iter()
                .find(|folder| folder.id == *folder_id)
                .map(|folder| AssetLibrarySubject::Folder(folder.name.clone())),
            _ => None,
        };
        let target_name = match payload.target_folder_id.as_deref() {
            Some(folder_id) => folders
                .iter()
                .find(|folder| folder.id == folder_id)
                .map(|folder| folder.name.clone())
                .map(|name| AppMessage::new("status-opaque-detail").with_text("detail", name))
                .unwrap_or_else(|| {
                    AppMessage::new("status-opaque-detail")
                        .with_text("detail", folder_id.to_string())
                }),
            None => AppMessage::new("asset-all"),
        };
        let outcome = library
            .move_assets_and_folders(
                &payload.asset_ids,
                &payload.folder_ids,
                payload.target_folder_id.as_deref(),
            )
            .map_err(|err| {
                let reason = err.to_string();
                self.set_status_hint(
                    AppMessage::new("status-move-assets-failed")
                        .with_message("reason", AppMessage::from_error(&err)),
                    true,
                );
                MondrianError::WorkflowStepFailed {
                    step_id: "move_asset_library_entries".to_string(),
                    reason,
                }
            })?;

        if outcome.moved_assets + outcome.moved_folders == 0 {
            return Err(action_not_executed(
                "move_asset_library_entries",
                "素材库已经处于请求的组织状态",
            ));
        }
        self.event_bus.publish(mondrian_core::events::AppEvent::AssetLibraryReloaded);
        if let Some(subject) = single_subject {
            let message = match subject {
                AssetLibrarySubject::Asset(name) => AppMessage::new("status-moved-asset")
                    .with_text("name", name.clone())
                    .with_message("target_name", target_name),
                AssetLibrarySubject::Folder(name) => AppMessage::new("status-moved-folder")
                    .with_text("name", name.clone())
                    .with_message("target_name", target_name),
            };
            self.set_status_hint(message, false);
        } else {
            self.set_status_hint(
                AppMessage::new("status-moved-selection")
                    .with_count("assets", outcome.moved_assets)
                    .with_count("folders", outcome.moved_folders)
                    .with_message("target_name", target_name),
                false,
            );
        }
        Ok(())
    }

    fn duplicate_from_action(&mut self) -> Result<()> {
        if !self.can_cut_to_app_clipboard() {
            return Err(action_not_executed(
                "duplicate",
                "当前没有可复制的未锁定片段",
            ));
        }
        let duplicated = self.duplicate_selected_clips_after_selection()?;
        require_action_executed(duplicated > 0, "duplicate", "当前没有可复制的未锁定片段")
    }

    fn paste_from_action(&mut self) -> Result<()> {
        if !self.can_paste_from_app_clipboard() {
            return Err(action_not_executed(
                "paste",
                "剪贴板为空或当前没有可用的粘贴目标",
            ));
        }
        match self.active_clipboard_kind() {
            Some(AppClipboardKind::AnimationKeyframes) => {
                self.paste_animation_keyframes_from_action()
            }
            Some(AppClipboardKind::Clips) => self.paste_clip_clipboard_from_action(),
            Some(AppClipboardKind::AudioAutomation) | None => Err(action_not_executed(
                "paste",
                "剪贴板为空或当前没有可用的粘贴目标",
            )),
        }
    }

    fn paste_clip_clipboard_from_action(&mut self) -> Result<()> {
        let pasted = self.paste_clip_clipboard_at_playhead()?;
        require_action_executed(pasted > 0, "paste", "剪贴板为空或当前没有可用的粘贴目标")
    }

    fn paste_animation_keyframes_from_action(&mut self) -> Result<()> {
        let Some(selection) = self.primary_selected_clip() else {
            return Err(action_not_executed("paste", "当前没有动画关键帧粘贴目标"));
        };
        let timeline_time = self.current_timeline_time()?.unwrap_or(TimelineTime::ZERO);
        let destination_time = self
            .active_sequence()
            .and_then(|sequence| sequence.find_clip(selection.clip_id))
            .map(|clip| clip.clamped_visual_author_time(timeline_time))
            .transpose()?
            .ok_or_else(|| missing_clip_error("paste_animation_keyframes", selection.clip_id))?;
        let pasted = self.paste_animation_keyframes(selection, destination_time)?;
        require_action_executed(pasted, "paste", "动画关键帧剪贴板为空")
    }

    fn nudge_clip_from_action(&mut self, clip_id: ClipId, delta_frames: i64) -> Result<()> {
        if delta_frames == 0 {
            return Err(action_not_executed("nudge_clip", "移动帧数不能为零"));
        }
        let (track_id, _is_video_track, frame) =
            self.clip_action_location("nudge_clip", clip_id)?;
        self.move_clip_to_track_with_mode(
            track_id,
            clip_id,
            frame.saturating_add(delta_frames).max(0),
            ClipOverlapMode::Overwrite,
        )
    }

    fn move_clip_to_track_from_action(
        &mut self,
        clip_id: ClipId,
        target_track_id: mondrian_core::types::TrackId,
        frame: i64,
    ) -> Result<()> {
        self.move_clip_to_track_with_mode(
            target_track_id,
            clip_id,
            frame.max(0),
            ClipOverlapMode::Overwrite,
        )
    }

    /// Lower one exact Action position onto the active Sequence evaluation
    /// grid. `FramePosition::time_base` is part of the input value and is
    /// therefore converted to exact author time before the single, explicit
    /// nearest-frame quantization at this Adapter seam.
    fn sequence_frame_from_action_position(
        &self,
        step_id: &'static str,
        position: FramePosition,
    ) -> Result<i64> {
        let sequence = self.active_sequence().ok_or_else(|| missing_sequence_error(step_id))?;
        lower_nearest_sequence_frame(sequence, position, step_id)
    }

    fn trim_clip_source_from_action(
        &mut self,
        clip_id: ClipId,
        edge: TrimEdge,
        source_time: FramePosition,
    ) -> Result<()> {
        let target_frame = {
            let Some(seq) = self.active_sequence() else {
                return Err(missing_sequence_error("trim_clip_source"));
            };
            let clip = seq
                .find_clip(clip_id)
                .ok_or_else(|| missing_clip_error("trim_clip_source", clip_id))?;
            source_trim_target_time(clip, edge, source_time)?
                .to_frame_position(seq.settings.frame_rate, FrameRounding::Nearest)?
                .frame
        };
        self.trim_clips_bulk_to_frame(&[clip_id], edge, target_frame).map(|_| ())
    }

    fn clip_action_location(
        &self,
        step_id: &'static str,
        clip_id: ClipId,
    ) -> Result<(mondrian_core::types::TrackId, bool, i64)> {
        let Some(seq) = self.active_sequence() else {
            return Err(missing_sequence_error(step_id));
        };
        let location = seq
            .clip_track_location(clip_id)
            .ok_or_else(|| missing_clip_error(step_id, clip_id))?;
        let frame = seq
            .find_clip(clip_id)
            .ok_or_else(|| missing_clip_error(step_id, clip_id))?
            .position
            .to_frame_position(seq.settings.frame_rate, FrameRounding::Nearest)?
            .frame;
        Ok((location.track_id, location.is_video_track, frame))
    }

    fn select_from_action(
        &mut self,
        target: mondrian_editor_state::action::SelectionTarget,
    ) -> Result<()> {
        match target {
            mondrian_editor_state::action::SelectionTarget::Clip(clip_id) => {
                self.select_clip_for_action("select_clip", clip_id)
            }
            mondrian_editor_state::action::SelectionTarget::AllClips => {
                self.select_all_clips();
                Ok(())
            }
            mondrian_editor_state::action::SelectionTarget::Track(track_id) => self
                .select_track_by_id(track_id)
                .map(|_| ())
                .ok_or_else(|| MondrianError::TrackNotFound { track_id: track_id.to_string() }),
            mondrian_editor_state::action::SelectionTarget::AllTracks => {
                self.select_all_tracks();
                Ok(())
            }
        }
    }

    pub(super) fn select_clip_for_action(
        &mut self,
        step_id: &'static str,
        clip_id: ClipId,
    ) -> Result<()> {
        if self.active_sequence().is_none() {
            return Err(missing_sequence_error(step_id));
        }
        self.select_clip_by_id(clip_id)
            .map(|_| ())
            .ok_or_else(|| missing_clip_error(step_id, clip_id))
    }

    fn select_effect_for_action(
        &mut self,
        step_id: &'static str,
        clip_id: ClipId,
        effect_id: EffectId,
    ) -> Result<()> {
        if self.active_sequence().is_none() {
            return Err(missing_sequence_error(step_id));
        }
        self.select_effect_by_id(clip_id, effect_id)
            .map(|_| ())
            .ok_or_else(|| missing_effect_error(step_id, clip_id, effect_id))
    }

    fn delete_selection_from_ui(&mut self, ripple: bool) -> Result<()> {
        if let Some(selection) = self.selected_video_transition() {
            if ripple {
                return Err(MondrianError::WorkflowStepFailed {
                    step_id: "ripple_delete_video_transition".to_owned(),
                    reason: "Ripple Delete does not apply to a visual Transition".to_owned(),
                });
            }
            return self.dispatch_video_transition_product_action(
                VideoTransitionProductAction::Remove(VideoTransitionTargetPayload {
                    transition_id: selection.transition_id,
                }),
            );
        }

        let selections = self
            .selection
            .selected_clips
            .iter()
            .map(|selection| {
                (
                    selection.track_id,
                    selection.is_video_track,
                    selection.clip_id,
                )
            })
            .collect::<Vec<_>>();
        if !selections.is_empty() {
            self.remove_clips_bulk(&selections, ripple)?;
            self.clear_selection();
            return Ok(());
        }

        self.delete_selected_tracks_from_ui()
    }

    fn delete_selected_tracks_from_ui(&mut self) -> Result<()> {
        let track_ids = self.selection.selected_track_ids.clone();
        if track_ids.is_empty() {
            return Err(action_not_executed(
                "delete_selection",
                "当前没有可删除的时间线选择",
            ));
        }

        let Some(seq) = self.active_sequence() else {
            return Err(missing_sequence_error("delete_selected_tracks"));
        };
        let tracks = track_ids
            .into_iter()
            .map(|track_id| {
                resolve_track_selection(seq, track_id)
                    .map(|selection| (selection.track_id, selection.is_video_track))
                    .ok_or_else(|| MondrianError::TrackNotFound { track_id: track_id.to_string() })
            })
            .collect::<Result<Vec<_>>>()?;

        self.remove_tracks_bulk(&tracks)?;
        self.clear_selection();
        Ok(())
    }

    pub fn can_undo_action(&self) -> bool {
        self.authoring_history().is_some_and(|history| history.can_undo())
    }

    pub fn can_redo_action(&self) -> bool {
        self.authoring_history().is_some_and(|history| history.can_redo())
    }

    pub(super) fn dispatch_product_action(&mut self, action: ProductAction) -> Result<()> {
        match action {
            ProductAction::Timeline(action) => self.dispatch_timeline_product_action(action),
            ProductAction::Track(action) => self.dispatch_track_product_action(action),
            ProductAction::VideoTransition(action) => {
                self.dispatch_video_transition_product_action(action)
            }
            ProductAction::Audio(action) => self.dispatch_audio_product_action(action),
            ProductAction::Asset(action) => self.dispatch_asset_product_action(action),
            ProductAction::Viewer(action) => self.dispatch_viewer_product_action(action),
            ProductAction::Clip(action) => self.dispatch_clip_product_action(action),
            ProductAction::Project(action) => self.dispatch_project_product_action(action),
            ProductAction::Sequence(action) => self.dispatch_sequence_product_action(action),
            ProductAction::Export(action) => self.dispatch_export_product_action(action),
            ProductAction::VisualEffect(action) => {
                self.dispatch_visual_effect_product_action(action)
            }
            ProductAction::Grade(action) => self.dispatch_grade_product_action(action),
            ProductAction::DynamicHdr(edit) => self.dispatch_dynamic_hdr_product_action(edit),
            ProductAction::Gallery(action) => self.dispatch_gallery_product_action(action),
            ProductAction::VisualMask(action) => self.dispatch_visual_mask_product_action(action),
        }
    }

    fn dispatch_asset_product_action(&mut self, action: AssetProductAction) -> Result<()> {
        match action {
            AssetProductAction::PrepareDrag(payload) => self.prepare_asset_drag(payload),
            AssetProductAction::RefreshAudioComponents(payload) => {
                self.refresh_audio_components_from_ui(payload)
            }
            AssetProductAction::RebindAudioComponent(payload) => {
                self.rebind_audio_component_from_ui(payload)
            }
            AssetProductAction::CreateGenerated(payload) => match payload.kind {
                mondrian_core::types::GeneratedAssetKind::AdjustmentLayer => self
                    .create_adjustment_layer_asset_in_folder(None, payload.folder_id.as_deref())
                    .map(|_| ()),
                mondrian_core::types::GeneratedAssetKind::SolidColor => self
                    .create_solid_color_asset_in_folder(None, payload.folder_id.as_deref())
                    .map(|_| ()),
            },
            AssetProductAction::CreateFolder(payload) => self
                .create_default_folder_in_library(payload.parent_folder_id.as_deref())
                .map(|_| ()),
            AssetProductAction::ImportFiles(payload) => self
                .import_media_into_folder_from_action(payload.paths, payload.folder_id.as_deref()),
            AssetProductAction::Relink(payload) => self.relink_asset_from_ui(payload),
            AssetProductAction::DecideRelink(decision) => self.decide_relink(decision),
            AssetProductAction::SetInterpretation(payload) => {
                self.set_asset_interpretation_from_ui(payload)
            }
            AssetProductAction::Rename(payload) => self.rename_asset_from_ui(payload),
            AssetProductAction::RenameFolder(payload) => self.rename_folder_from_ui(payload),
            AssetProductAction::SetProxyMode(payload) => self.set_asset_proxy_mode_from_ui(payload),
            AssetProductAction::RetryProxy(payload) => {
                self.retry_asset_proxy_from_ui(payload.asset_id)
            }
            AssetProductAction::RemoveEntries(payload) => {
                self.remove_asset_library_entries(*payload)
            }
            AssetProductAction::MoveEntries(payload) => self.move_asset_library_entries(*payload),
        }
    }

    fn dispatch_video_transition_product_action(
        &mut self,
        action: VideoTransitionProductAction,
    ) -> Result<()> {
        match action {
            VideoTransitionProductAction::Select(payload) => self
                .select_video_transition_by_id(payload.transition_id)
                .map(|_| ())
                .ok_or_else(|| MondrianError::WorkflowStepFailed {
                    step_id: "video_transition_select".to_owned(),
                    reason: format!(
                        "visual Transition does not exist: {}",
                        payload.transition_id
                    ),
                }),
            VideoTransitionProductAction::CreateCrossDissolve(payload) => {
                match self.create_default_cross_dissolve(
                    payload.left_clip_id,
                    payload.right_clip_id,
                    payload.handle_policy,
                ) {
                    Ok(outcome) => {
                        self.select_video_transition_by_id(outcome.transition_id);
                        self.set_status_hint(
                            AppMessage::new("status-cross-dissolve-created"),
                            false,
                        );
                        Ok(())
                    }
                    Err(error) => {
                        self.set_status_hint(
                            AppMessage::new("status-cross-dissolve-failed")
                                .with_text("error", error.to_string()),
                            true,
                        );
                        Err(error)
                    }
                }
            }
            VideoTransitionProductAction::CreateRegistered(payload) => {
                match self.create_registered_video_transition(payload) {
                    Ok(outcome) => {
                        self.select_video_transition_by_id(outcome.transition_id);
                        self.set_status_hint(AppMessage::new("status-transition-created"), false);
                        Ok(())
                    }
                    Err(error) => {
                        self.set_status_hint(
                            AppMessage::new("status-transition-create-failed")
                                .with_text("error", error.to_string()),
                            true,
                        );
                        Err(error)
                    }
                }
            }
            VideoTransitionProductAction::SetParameterValue(payload) => {
                let changed = self.set_video_transition_parameter_value(*payload)?;
                require_action_executed(
                    changed,
                    "video_transition_set_parameter_value",
                    "Transition parameter already has the requested author value",
                )
            }
            VideoTransitionProductAction::PressButton(_) => {
                Err(MondrianError::WorkflowStepFailed {
                    step_id: "video_transition_press_button".into(),
                    reason: "an OpenFX Transition button requires its presented native instance"
                        .into(),
                })
            }
            VideoTransitionProductAction::CurveClipboard(payload) => self
                .dispatch_visual_curve_clipboard(
                    crate::app::AnimationOwner::VideoTransition(payload.transition_id),
                    payload.parameter,
                    None,
                    payload.operation,
                ),
            VideoTransitionProductAction::EditNumericCurve(payload) => {
                let edit = super::clip_authoring::numeric_curve_edit_from_payload(&payload.edit)?;
                let outcome = self.edit_video_transition_numeric_curve(
                    payload.transition_id,
                    payload.parameter.clone(),
                    edit,
                )?;
                if !outcome.changed && self.parameter_gesture_command.is_some() {
                    return Ok(());
                }
                require_action_executed(
                    outcome.changed,
                    "video_transition_edit_numeric_curve",
                    "Transition curve already contains the requested key state",
                )?;
                self.update_numeric_curve_selection(
                    crate::app::AnimationOwner::VideoTransition(payload.transition_id),
                    payload.parameter,
                    &payload.edit,
                    outcome.keyframe_id,
                );
                Ok(())
            }
            VideoTransitionProductAction::ToggleCurrentKey(payload) => {
                self.toggle_video_transition_current_key(payload)
            }
            VideoTransitionProductAction::SetRange(payload) => {
                match self.set_video_transition_range(
                    payload.transition_id,
                    payload.requested_range,
                    payload.handle_policy,
                ) {
                    Ok(outcome) => {
                        require_action_executed(
                            outcome.changed,
                            "video_transition_set_range",
                            "visual Transition already has the requested range",
                        )?;
                        self.select_video_transition_by_id(payload.transition_id);
                        Ok(())
                    }
                    Err(error) => {
                        self.set_status_hint(
                            AppMessage::new("status-transition-update-failed")
                                .with_text("error", error.to_string()),
                            true,
                        );
                        Err(error)
                    }
                }
            }
            VideoTransitionProductAction::Remove(payload) => {
                self.remove_video_transition(payload.transition_id)?;
                self.clear_selection();
                Ok(())
            }
        }
    }

    fn dispatch_timeline_product_action(&mut self, action: TimelineProductAction) -> Result<()> {
        match action {
            TimelineProductAction::SelectClip(payload) => {
                let mode = match payload.mode {
                    TimelineClipSelectionModePayload::Replace => ClipSelectionMode::Replace,
                    TimelineClipSelectionModePayload::Toggle => ClipSelectionMode::Toggle,
                    TimelineClipSelectionModePayload::Preserve => ClipSelectionMode::Preserve,
                };
                self.select_clip_unit_by_id(payload.clip_id, mode)
                    .map(|_| ())
                    .ok_or_else(|| missing_clip_error("timeline_select_clip", payload.clip_id))
            }
            TimelineProductAction::MoveClip(payload) => self.move_clip_from_product_action(payload),
            TimelineProductAction::TrimClips(payload) => {
                self.trim_clips_from_product_action(payload).map(|_| ())
            }
            TimelineProductAction::PrecisionEdit(payload) => self.apply_precision_edit(payload),
            TimelineProductAction::Seek(payload) => self.seek_from_product_action(payload),
            TimelineProductAction::SetInOutPoint(payload) => {
                self.set_timeline_in_out_point(payload)
            }
            TimelineProductAction::ClearInOutPoints => self.clear_timeline_in_out_points(),
            TimelineProductAction::ApplyRangeEdit(kind) => {
                self.apply_timeline_range_edit(kind).map(|_| ())
            }
            TimelineProductAction::EditSelection(edit) => self.apply_timeline_selection_edit(edit),
            TimelineProductAction::CreateBasicTitle => {
                self.create_basic_title_at_playhead().map(|_| ())
            }
            TimelineProductAction::CreateTimecodeTitle => {
                self.create_timecode_title_at_playhead().map(|_| ())
            }
            TimelineProductAction::CreateNumbersTitle => {
                self.create_numbers_title_at_playhead().map(|_| ())
            }
            TimelineProductAction::CreateClipInfoTitle => {
                self.create_clip_info_title_at_playhead().map(|_| ())
            }
            TimelineProductAction::CreateMetadataBurnIn => {
                self.create_metadata_burn_in_at_playhead().map(|_| ())
            }
            TimelineProductAction::PlaceAsset(payload) => self.place_asset_on_timeline(payload),
            TimelineProductAction::PlaceFile(payload) => self.queue_file_on_timeline(payload),
            TimelineProductAction::InsertAsset(payload) => {
                self.insert_asset_from_ui(*payload).map(|_| ())
            }
            TimelineProductAction::PrecomposeSelection(payload) => {
                self.precompose_selection(payload)
            }
        }
    }

    fn dispatch_track_product_action(&mut self, action: TrackProductAction) -> Result<()> {
        match action {
            TrackProductAction::Add(payload) => {
                if self.active_sequence().is_none() {
                    return Err(action_not_executed(
                        "track_add",
                        "there is no active Sequence",
                    ));
                }
                match payload.kind {
                    TrackAddKind::Video => self.add_video_track(),
                    TrackAddKind::Audio => self.add_audio_track(),
                }
                .map_err(|error| MondrianError::WorkflowStepFailed {
                    step_id: "track_add".to_owned(),
                    reason: error.to_string(),
                })
            }
            TrackProductAction::Move(payload) => {
                self.move_track(payload.track_id, payload.placement).and_then(|changed| {
                    require_action_executed(
                        changed,
                        "track_move",
                        "Track already has the requested relative placement",
                    )
                })
            }
            TrackProductAction::SetAuthorControl(payload) => {
                let changed = match payload.control {
                    TrackAuthorControl::Visibility => {
                        self.set_track_visible(payload.track_id, payload.enabled)?
                    }
                    TrackAuthorControl::Mute => {
                        self.set_track_muted(payload.track_id, payload.enabled)?
                    }
                    TrackAuthorControl::Lock => {
                        self.set_track_locked(payload.track_id, payload.enabled)?
                    }
                };
                require_action_executed(
                    changed,
                    "track_set_author_control",
                    "Track author control already has the requested value",
                )
            }
            TrackProductAction::SetEditPolicy(payload) => {
                let changed = match payload.control {
                    TrackEditPolicyControl::Target => {
                        self.set_timeline_track_targeted(payload.track_id, payload.enabled)?
                    }
                    TrackEditPolicyControl::SyncLock => {
                        self.set_timeline_track_sync_locked(payload.track_id, payload.enabled)?
                    }
                };
                require_action_executed(
                    changed,
                    "track_set_edit_policy",
                    "Track edit policy already has the requested value",
                )
            }
        }
    }

    fn dispatch_visual_effect_product_action(
        &mut self,
        action: VisualEffectProductAction,
    ) -> Result<()> {
        match action {
            VisualEffectProductAction::InstallOpenFxBundle(payload) => {
                self.install_openfx_bundle(super::openfx_catalog::OpenFxBundleSelection {
                    path: payload.path,
                    context: payload.context,
                })
            }
            VisualEffectProductAction::AddToClip(payload) => {
                let effect_id = self.add_effect_to_clip(payload.clip_id, payload.effect_type)?;
                self.select_effect_for_action(
                    "visual_effect_add_to_clip",
                    payload.clip_id,
                    effect_id,
                )
            }
            VisualEffectProductAction::Select(payload) => {
                if self.primary_selected_effect().is_some_and(|selected| {
                    selected.clip.clip_id == payload.clip_id
                        && selected.effect_id == payload.effect_id
                }) {
                    return Err(action_not_executed(
                        "visual_effect_select",
                        "Effect is already the active Inspector selection",
                    ));
                }
                self.select_effect_for_action(
                    "visual_effect_select",
                    payload.clip_id,
                    payload.effect_id,
                )
            }
            VisualEffectProductAction::SetEnabled(payload) => require_action_executed(
                self.set_clip_effect_enabled(payload.clip_id, payload.effect_id, payload.enabled)?,
                "visual_effect_set_enabled",
                "Effect already has the requested enabled state",
            ),
            VisualEffectProductAction::AnalyzeStabilization(payload) => {
                self.start_clip_stabilization(payload.clip_id, payload.effect_id)
            }
            VisualEffectProductAction::CancelStabilization(payload) => {
                self.cancel_clip_stabilization(payload.clip_id, payload.effect_id)
            }
            VisualEffectProductAction::AnalyzePointTracking(payload) => {
                self.start_point_tracking(payload.clip_id, payload.effect_id)
            }
            VisualEffectProductAction::CancelPointTracking(payload) => {
                self.cancel_point_tracking(payload.clip_id, payload.effect_id)
            }
            VisualEffectProductAction::BakePointTrack(payload) => {
                self.bake_point_track(payload.clip_id, payload.effect_id, payload.target_clip_id)
            }
            VisualEffectProductAction::AnalyzeMotion(payload) => {
                self.start_motion_analysis(payload.clip_id, payload.effect_id)
            }
            VisualEffectProductAction::CancelMotion(payload) => {
                self.cancel_motion_analysis(payload.clip_id, payload.effect_id)
            }
            VisualEffectProductAction::BakeCamera(payload) => {
                self.bake_camera(payload.clip_id, payload.effect_id)
            }
            VisualEffectProductAction::BakePlanarTrack(payload) => require_action_executed(
                self.bake_planar_track(payload.clip_id, payload.effect_id, payload.target_clip_id)?,
                "visual_effect_bake_planar_track",
                "No surface animation was written",
            ),
            VisualEffectProductAction::PressButton(_) => Err(MondrianError::WorkflowStepFailed {
                step_id: "visual_effect_press_button".to_owned(),
                reason: "the effect button requires a presented native instance".to_owned(),
            }),
            VisualEffectProductAction::SetImageInputs(payload) => require_action_executed(
                self.set_clip_effect_image_inputs(
                    payload.clip_id,
                    payload.effect_id,
                    payload.inputs,
                )?,
                "visual_effect_set_image_inputs",
                "Effect already has the requested image inputs",
            ),
            VisualEffectProductAction::Remove(payload) => require_action_executed(
                self.remove_effect_from_clip(payload.clip_id, payload.effect_id)?,
                "visual_effect_remove",
                "Effect was not removed",
            ),
            VisualEffectProductAction::Reorder(payload) => require_action_executed(
                self.reorder_effect_for_clip(
                    payload.clip_id,
                    payload.effect_id,
                    payload.placement,
                )?,
                "visual_effect_reorder",
                "Effect chain already has the requested relative order",
            ),
            VisualEffectProductAction::SetParameterValue(payload) => {
                let changed = self.set_effect_parameter_value(*payload)?;
                if self.parameter_gesture_command.is_some() {
                    Ok(())
                } else {
                    require_action_executed(changed, "visual_effect_set_parameter_value", "Effect parameter already has the requested value at the current author time")
                }
            }
            VisualEffectProductAction::EditNumericCurve(payload) => {
                let edit = super::clip_authoring::numeric_curve_edit_from_payload(&payload.edit)?;
                let clip_id = payload.clip_id;
                let property = payload.parameter.clone();
                let selection_edit = payload.edit.clone();
                let outcome = self.edit_effect_numeric_curve(
                    payload.clip_id,
                    payload.effect_id,
                    payload.parameter,
                    edit,
                )?;
                if !outcome.changed && self.parameter_gesture_command.is_some() {
                    return Ok(());
                }
                require_action_executed(
                    outcome.changed,
                    "visual_effect_edit_numeric_curve",
                    "Effect curve already contains the requested key state",
                )?;
                self.update_numeric_curve_selection(
                    crate::app::AnimationOwner::Clip(clip_id),
                    property,
                    &selection_edit,
                    outcome.keyframe_id,
                );
                Ok(())
            }
            VisualEffectProductAction::ToggleCurrentKey(payload) => require_action_executed(
                self.toggle_effect_current_key(
                    payload.clip_id,
                    payload.effect_id,
                    payload.parameter,
                )?,
                "visual_effect_toggle_current_key",
                "Effect parameter key was not changed",
            ),
            VisualEffectProductAction::ResetChannelMixerMatrix(payload) => require_action_executed(
                self.reset_channel_mixer_matrix(payload.clip_id, payload.effect_id)?,
                "visual_effect_reset_channel_mixer_matrix",
                "Channel mixer matrix already has the identity weights",
            ),
        }
    }

    fn dispatch_export_product_action(&mut self, action: ExportProductAction) -> Result<()> {
        match action {
            ExportProductAction::EditDraft(edit) => {
                if let ExportDraftEdit::Sequence(Some(sequence_id)) = edit.as_ref()
                    && self.sequence_by_id(*sequence_id).is_none()
                {
                    return Err(action_not_executed(
                        "edit_export_draft",
                        format!("Export draft Sequence no longer exists: {sequence_id}"),
                    ));
                }
                let changed = match *edit {
                    ExportDraftEdit::BuiltinPreset(preset) => {
                        self.set_export_draft_builtin_preset(preset)
                    }
                    ExportDraftEdit::Preset(preset) => self.set_export_draft_preset(preset),
                    ExportDraftEdit::Sequence(sequence_id) => {
                        self.set_export_draft_sequence_id(sequence_id)
                    }
                    ExportDraftEdit::Range(range) => self.set_export_draft_range(range),
                    ExportDraftEdit::OutputPath(output_path) => {
                        self.set_export_draft_output_path(output_path)
                    }
                    ExportDraftEdit::OutputPolicy(policy) => {
                        self.set_export_draft_output_policy(policy)
                    }
                    ExportDraftEdit::ImportAncillary(path) => {
                        self.import_export_draft_ancillary(path)?
                    }
                    ExportDraftEdit::ClearAncillary => self.clear_export_draft_ancillary(),
                    ExportDraftEdit::ImportRegulatoryPse(path) => {
                        self.import_export_draft_regulatory_pse(path)?
                    }
                    ExportDraftEdit::ClearRegulatoryPse => self.clear_export_draft_regulatory_pse(),
                };
                require_action_executed(
                    changed,
                    "edit_export_draft",
                    "Export draft already has the requested value",
                )
            }
            ExportProductAction::Enqueue(request) => {
                self.enqueue_timeline_export(*request).map(|_| ())
            }
            ExportProductAction::EnqueueDraft => self.enqueue_current_export_draft().map(|_| ()),
            ExportProductAction::Cancel(job_id) => match self.cancel_export_job(job_id) {
                ExportCancelOutcome::Requested => Ok(()),
                ExportCancelOutcome::AlreadyRequested => Err(action_not_executed(
                    "cancel_export",
                    "Export cancellation was already requested",
                )),
                ExportCancelOutcome::TooLateCommitting => Err(action_not_executed(
                    "cancel_export",
                    "Export already crossed irreversible publication",
                )),
                ExportCancelOutcome::AlreadyTerminal => Err(action_not_executed(
                    "cancel_export",
                    "Export attempt is already terminal",
                )),
                ExportCancelOutcome::NotFound => Err(action_not_executed(
                    "cancel_export",
                    format!("Export job is no longer retained: {job_id}"),
                )),
            },
            ExportProductAction::Retry(payload) => {
                self.retry_export_job(payload.job_id, payload.output_path).map(|_| ())
            }
            ExportProductAction::ClearTerminalHistory => require_action_executed(
                self.clear_terminal_export_history() > 0,
                "clear_terminal_export_history",
                "Export queue has no retained terminal evidence",
            ),
        }
    }

    fn dispatch_viewer_product_action(&mut self, action: ViewerProductAction) -> Result<()> {
        match action {
            ViewerProductAction::OpenSource(payload) => self.open_source_monitor(payload.asset_id),
            ViewerProductAction::ControlSource(payload) => {
                self.control_source_monitor(payload.source_id, payload.command)
            }
            ViewerProductAction::SetPreviewResolutionScale(payload) => {
                self.set_preview_resolution_scale_from_ui(payload.scale)
            }
        }
    }

    fn dispatch_clip_product_action(&mut self, action: ClipProductAction) -> Result<()> {
        match action {
            ClipProductAction::SetEnabled(payload) => require_action_executed(
                self.set_clip_enabled_by_id(payload.clip_id, payload.enabled)?,
                "clip_set_enabled",
                "Clip already has the requested enabled state",
            ),
            ClipProductAction::SetSolidColor(payload) => require_action_executed(
                self.set_clip_solid_color_by_id(payload.clip_id, payload.color)?,
                "clip_set_solid_color",
                "Solid Color Clip already has the requested source color",
            ),
            ClipProductAction::SetBlendMode(payload) => require_action_executed(
                self.set_clip_blend_mode_by_id(payload.clip_id, payload.blend_mode)?,
                "clip_set_blend_mode",
                "Video Clip already has the requested blend mode",
            ),
            ClipProductAction::SetRate(payload) => require_action_executed(
                self.set_clip_rate_from_action(
                    payload.clip_id,
                    payload.rate,
                    payload.include_linked,
                )?,
                "clip_set_rate",
                "Clip already has the requested source-time rate",
            ),
            ClipProductAction::HoldFrame(payload) => require_action_executed(
                self.hold_video_clip_from_action(payload.clip_id, payload.sequence_time)?,
                "clip_hold_frame",
                "Clip already holds the requested source picture",
            ),
            ClipProductAction::WriteParameterValues(payload) => {
                let changed =
                    self.write_clip_parameter_values(std::slice::from_ref(payload.as_ref()))?;
                if self.parameter_gesture_command.is_some() {
                    Ok(())
                } else {
                    require_action_executed(changed, "clip_write_parameter_values", "Clip parameters already have the requested values at the current author time")
                }
            }
            ClipProductAction::WriteParameterBatch(batch) => require_action_executed(
                self.write_clip_parameter_values(&batch)?,
                "clip_write_parameter_batch",
                "No selected clip parameters changed",
            ),
            ClipProductAction::CurveClipboard(payload) => self.dispatch_curve_clipboard(*payload),
            ClipProductAction::ToggleCurrentKey(payload) => {
                self.toggle_clip_current_key(payload.clip_id, payload.parameter)
            }
            ClipProductAction::EditNumericCurve(payload) => {
                let clip_id = payload.clip_id;
                let property = payload.parameter.clone();
                let selection_edit = payload.edit.clone();
                let outcome = self.edit_clip_numeric_curve_payload(*payload)?;
                if !outcome.changed && self.parameter_gesture_command.is_some() {
                    return Ok(());
                }
                require_action_executed(
                    outcome.changed,
                    "clip_edit_numeric_curve",
                    "Numeric curve already contains the requested key state",
                )?;
                self.update_numeric_curve_selection(
                    crate::app::AnimationOwner::Clip(clip_id),
                    property,
                    &selection_edit,
                    outcome.keyframe_id,
                );
                Ok(())
            }
        }
    }

    fn dispatch_project_product_action(&mut self, action: ProjectProductAction) -> Result<()> {
        match action {
            ProjectProductAction::CreateWithSettings(payload) => {
                self.create_project_from_ui(payload)
            }
            ProjectProductAction::RecoverFromAutosave(payload) => {
                self.recover_project_from_autosave_ui(payload)
            }
            ProjectProductAction::UpdateNewSequenceDefaults(payload) => {
                self.update_new_sequence_defaults(payload.settings)
            }
            ProjectProductAction::UpdateColorEnvironment(payload) => {
                self.update_project_color_environment(payload.color_environment)
            }
            ProjectProductAction::RetryAutosave => self.retry_autosave(),
            ProjectProductAction::UpdateSettings(payload) => {
                self.update_project_settings(payload.color_environment, payload.proxy_enabled)
            }
        }
    }

    fn dispatch_sequence_product_action(&mut self, action: SequenceProductAction) -> Result<()> {
        match action {
            SequenceProductAction::New => {
                let next = self.sequences().len() + 1;
                self.new_sequence(&format!("Sequence {next}")).map(|_| ())
            }
            SequenceProductAction::CreateNamed(payload) => {
                let name = payload.name.trim();
                if name.is_empty() {
                    return Err(MondrianError::WorkflowStepFailed {
                        step_id: "create_named".into(),
                        reason: "序列名称不能为空".into(),
                    });
                }
                match payload.duplicate_of {
                    Some(id) => self.duplicate_sequence(id, name).map(|_| ()),
                    None => self.new_sequence(name).map(|_| ()),
                }
            }
            SequenceProductAction::ReturnToParent => require_action_executed(
                self.return_to_parent_sequence()?,
                "return_to_parent_sequence",
                "当前不在嵌套序列中",
            ),
            SequenceProductAction::SetActiveDefault => {
                let sequence_id =
                    self.active_sequence_id().ok_or_else(|| MondrianError::WorkflowStepFailed {
                        step_id: "set_default_sequence".to_owned(),
                        reason: "当前没有活动序列".to_owned(),
                    })?;
                self.set_default_sequence(sequence_id)
            }
            SequenceProductAction::SwitchActive(payload) => {
                self.switch_active_sequence(payload.sequence_id)
            }
            SequenceProductAction::OpenNested(payload) => {
                self.open_nested_sequence(payload.sequence_id)
            }
            SequenceProductAction::Duplicate(payload) => {
                let source = self.sequence_by_id(payload.sequence_id).ok_or_else(|| {
                    MondrianError::WorkflowStepFailed {
                        step_id: "duplicate_sequence".to_owned(),
                        reason: format!("序列不存在: {}", payload.sequence_id),
                    }
                })?;
                let name = format!("{} Copy", source.name);
                self.duplicate_sequence(payload.sequence_id, name).map(|_| ())
            }
            SequenceProductAction::Delete(payload) => self.delete_sequence(payload.sequence_id),
            SequenceProductAction::UpdateSettings(payload) => {
                self.apply_sequence_settings_draft(*payload)
            }
            SequenceProductAction::SetMusicalTimeReference(payload) => self.commit_sequence_edit(
                payload.sequence_id,
                "编辑音乐时间参考",
                |sequence| {
                    sequence.audio_program.musical_timeline = payload.reference;
                    Ok(())
                },
            ),
        }
    }

    fn set_preview_resolution_scale_from_ui(&mut self, scale: f32) -> Result<()> {
        let scale = normalize_preview_resolution_scale(scale);
        if self.source_monitor().is_some() {
            return self.set_source_preview_scale(scale);
        }

        let sequence_id = self
            .active_sequence_id()
            .or_else(|| self.active_sequence().map(|sequence| sequence.id))
            .ok_or_else(|| MondrianError::WorkflowStepFailed {
                step_id: "viewer_ui_action".to_string(),
                reason: "当前无序列".to_string(),
            })?;
        let sequence = self
            .sequences()
            .iter()
            .find(|sequence| sequence.id == sequence_id)
            .or_else(|| self.active_sequence().filter(|sequence| sequence.id == sequence_id))
            .ok_or_else(|| MondrianError::WorkflowStepFailed {
                step_id: "viewer_ui_action".to_string(),
                reason: format!("序列不存在: {sequence_id}"),
            })?;

        let current =
            normalize_preview_resolution_scale(sequence.settings.preview.resolution_scale);
        if (current - scale).abs() <= f32::EPSILON {
            return Ok(());
        }

        self.commit_sequence_edit(sequence_id, "修改预览分辨率", |sequence| {
            let mut settings = sequence.settings.clone();
            settings.preview.resolution_scale = scale;
            sequence.apply_settings(settings)
        })?;
        self.set_status_hint(
            AppMessage::new("status-preview-resolution")
                .with_text("scale", (preview_resolution_scale_label(scale)).to_string()),
            false,
        );
        Ok(())
    }

    pub(super) fn prepare_asset_drag(&mut self, payload: AssetTargetPayload) -> Result<()> {
        let library = self.asset_library_handle().ok_or_else(|| {
            let reason = "素材库未连接".to_string();
            self.set_status_hint(
                AppMessage::new("status-asset-prepare-failed")
                    .with_message("reason", AppMessage::new("reason-library-disconnected")),
                true,
            );
            MondrianError::WorkflowStepFailed { step_id: "assets_prepare_drag".into(), reason }
        })?;
        let asset = library.get_asset(payload.asset_id)?.ok_or_else(|| {
            let error = MondrianError::AssetNotFound { asset_id: payload.asset_id.to_string() };
            self.set_status_hint(
                AppMessage::new("status-asset-prepare-failed")
                    .with_message("reason", AppMessage::from_error(&error)),
                true,
            );
            error
        })?;
        let media_probe = asset.media_probe();
        if matches!(
            asset.kind,
            AssetKind::Audio | AssetKind::Video | AssetKind::StillImage
        ) && media_probe.is_none()
        {
            let reason = "文件素材的探测证据缺失或已失效，请先刷新或重新链接素材".to_owned();
            self.set_status_hint(
                AppMessage::new("status-asset-prepare-failed")
                    .with_message("reason", AppMessage::new("reason-probe-evidence-missing")),
                true,
            );
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "assets_prepare_drag".to_owned(),
                reason,
            });
        }
        let duration = match asset.kind {
            AssetKind::AdjustmentLayer | AssetKind::SolidColor => {
                self.default_visual_placement_drag_duration()?
            }
            AssetKind::StillImage => self.default_visual_placement_drag_duration()?,
            AssetKind::Audio | AssetKind::Video => {
                let duration = if asset.kind == AssetKind::Video {
                    super::clip_source::asset_picture_duration(&asset)?
                } else {
                    super::clip_source::asset_audio_component_duration(
                        &asset,
                        mondrian_core::AudioSourceComponentId::primary(),
                    )?
                };
                let Some(duration) = duration.filter(|duration| *duration > TimelineTime::ZERO)
                else {
                    let reason = "媒体探测没有证明正的源时长，不能创建虚构长度的 Clip".to_owned();
                    self.set_status_hint(
                        AppMessage::new("status-asset-prepare-failed").with_message(
                            "reason",
                            AppMessage::new("reason-probe-duration-missing"),
                        ),
                        true,
                    );
                    return Err(MondrianError::WorkflowStepFailed {
                        step_id: "assets_prepare_drag".to_owned(),
                        reason,
                    });
                };
                duration
            }
        };
        let lane = match asset.kind {
            AssetKind::Audio => AppMessage::new("status-audio-track"),
            AssetKind::Video
            | AssetKind::StillImage
            | AssetKind::AdjustmentLayer
            | AssetKind::SolidColor => AppMessage::new("status-video-track"),
        };
        self.begin_drag_asset(asset.id, asset.name.clone(), duration);
        self.set_status_hint(
            AppMessage::new("status-drag-ready")
                .with_text("name", asset.name.to_string())
                .with_message("lane", lane),
            false,
        );
        Ok(())
    }

    fn set_effect_parameter_value(
        &mut self,
        payload: VisualEffectSetParameterValuePayload,
    ) -> Result<bool> {
        let VisualEffectSetParameterValuePayload { clip_id, effect_id, write } = payload;
        self.set_effect_parameter_values(clip_id, effect_id, &[write])
    }

    /// Commit one final value per distinct effect parameter at the current author time.
    /// Invalid or stale addresses reject the entire batch before publication.
    pub(crate) fn set_effect_parameter_values(
        &mut self,
        clip_id: ClipId,
        effect_id: EffectId,
        writes: &[ParameterValueWrite],
    ) -> Result<bool> {
        self.set_effect_parameter_values_described(clip_id, effect_id, writes, "调整特效属性")
    }

    pub(crate) fn set_effect_parameter_values_described(
        &mut self,
        clip_id: ClipId,
        effect_id: EffectId,
        writes: &[ParameterValueWrite],
        description: &str,
    ) -> Result<bool> {
        self.set_effect_parameter_values_and_keys(clip_id, effect_id, writes, &[], description)
    }

    pub(crate) fn set_effect_parameter_values_and_keys(
        &mut self,
        clip_id: ClipId,
        effect_id: EffectId,
        writes: &[ParameterValueWrite],
        keys: &[crate::openfx_host::OpenFxKeyEdit],
        description: &str,
    ) -> Result<bool> {
        self.ensure_clip_track_unlocked("visual_effect_set_parameter_value", clip_id)?;
        let (_, is_video_track, _) =
            self.clip_action_location("visual_effect_set_parameter_value", clip_id)?;
        if !is_video_track {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "visual_effect_set_parameter_value".to_owned(),
                reason: "visual Effects require a video Clip".to_owned(),
            });
        }
        let current_time = self.current_timeline_time()?.unwrap_or(TimelineTime::ZERO);
        let Some(sequence_id) = self.active_sequence_id() else {
            return Err(missing_sequence_error("visual_effect_set_parameter_value"));
        };
        let mutations = {
            let sequence = self
                .active_sequence()
                .ok_or_else(|| missing_sequence_error("visual_effect_set_parameter_value"))?;
            let clip = sequence
                .find_clip(clip_id)
                .ok_or_else(|| missing_clip_error("visual_effect_set_parameter_value", clip_id))?;
            let end = clip.end_position()?;
            let author_time = clip.timeline_to_clip_time(current_time.clamp(clip.position, end))?;
            let effect =
                clip.effects.iter().find(|effect| effect.id == effect_id).ok_or_else(|| {
                    MondrianError::WorkflowStepFailed {
                        step_id: "visual_effect_set_parameter_value".to_owned(),
                        reason: format!("Effect {effect_id} does not belong to Clip {clip_id}"),
                    }
                })?;
            let mut targets = std::collections::HashSet::new();
            let mut mutations = Vec::with_capacity(writes.len());
            for write in writes {
                if writes.len() > 1 && !targets.insert(write.parameter()) {
                    return Err(MondrianError::WorkflowStepFailed {
                        step_id: "visual_effect_set_parameter_value".to_owned(),
                        reason: "an effect parameter may occur only once in a value batch"
                            .to_owned(),
                    });
                }
                let write = self.resolve_resource_parameter_write(write)?;
                if let Some(mutation) =
                    effect.properties.prepare_parameter_write(&write, author_time)?
                {
                    mutations.push(mutation);
                }
            }
            if !keys.is_empty() {
                mutations.extend(crate::openfx_effect::lower_native_key_edits(
                    effect,
                    sequence.settings.frame_rate,
                    author_time,
                    keys,
                )?);
            }
            mutations
        };
        if mutations.is_empty() {
            return Ok(false);
        }
        let _sequence_id = self.commit_sequence_edit(sequence_id, description, |sequence| {
            let rate = sequence.settings.frame_rate;
            let clip = sequence
                .find_clip_mut(clip_id)
                .ok_or_else(|| missing_clip_error("visual_effect_set_parameter_value", clip_id))?;
            let effect =
                clip.effects.iter_mut().find(|effect| effect.id == effect_id).ok_or_else(|| {
                    MondrianError::WorkflowStepFailed {
                        step_id: "visual_effect_set_parameter_value".to_owned(),
                        reason: format!("Effect {effect_id} does not belong to Clip {clip_id}"),
                    }
                })?;
            effect.apply_property_mutations(mutations)?;
            if !keys.is_empty() {
                crate::openfx_effect::validate_authored_bytes(&effect.properties, rate)?;
            }
            Ok(sequence.id)
        })?;
        Ok(true)
    }

    fn reset_channel_mixer_matrix(&mut self, clip_id: ClipId, effect_id: EffectId) -> Result<bool> {
        const STEP: &str = "visual_effect_reset_channel_mixer_matrix";
        self.ensure_clip_track_unlocked(STEP, clip_id)?;
        let (_, is_video_track, _) = self.clip_action_location(STEP, clip_id)?;
        if !is_video_track {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: STEP.to_owned(),
                reason: "visual Effects require a video Clip".to_owned(),
            });
        }
        let current_time = self.current_timeline_time()?.unwrap_or(TimelineTime::ZERO);
        let Some(sequence_id) = self.active_sequence_id() else {
            return Err(missing_sequence_error(STEP));
        };
        let mutations = {
            let sequence = self.active_sequence().ok_or_else(|| missing_sequence_error(STEP))?;
            let clip =
                sequence.find_clip(clip_id).ok_or_else(|| missing_clip_error(STEP, clip_id))?;
            let end = clip.end_position()?;
            let author_time = clip.timeline_to_clip_time(current_time.clamp(clip.position, end))?;
            let effect =
                clip.effects.iter().find(|effect| effect.id == effect_id).ok_or_else(|| {
                    MondrianError::WorkflowStepFailed {
                        step_id: STEP.to_owned(),
                        reason: format!("Effect {effect_id} does not belong to Clip {clip_id}"),
                    }
                })?;
            if effect.effect_type != mondrian_effects::EffectType::ChannelMixer {
                return Ok(false);
            }
            let mut mutations =
                Vec::with_capacity(super::channel_mixer_matrix::CHANNEL_MIXER_MATRIX_KEYS.len());
            for key in super::channel_mixer_matrix::CHANNEL_MIXER_MATRIX_KEYS {
                let parameter_id = effect.effect_type.parameter_id(key).map_err(|error| {
                    MondrianError::WorkflowStepFailed {
                        step_id: STEP.to_owned(),
                        reason: format!(
                            "Channel mixer weight `{key}` has no definition-stable identity: {error}"
                        ),
                    }
                })?;
                let address = effect
                    .properties
                    .unique_address_for_parameter_id(&parameter_id)
                    .ok_or_else(|| MondrianError::WorkflowStepFailed {
                        step_id: STEP.to_owned(),
                        reason: format!(
                            "Channel mixer weight `{key}` is missing or ambiguous in this Effect"
                        ),
                    })?;
                let write = ParameterValueWrite::ResetToDefault { parameter: address };
                if let Some(mutation) =
                    effect.properties.prepare_parameter_write(&write, author_time)?
                {
                    mutations.push(mutation);
                }
            }
            mutations
        };
        if mutations.is_empty() {
            return Ok(false);
        }
        self.commit_sequence_edit(sequence_id, "重置色彩矩阵", move |sequence| {
            let clip = sequence
                .find_clip_mut(clip_id)
                .ok_or_else(|| missing_clip_error(STEP, clip_id))?;
            let effect =
                clip.effects.iter_mut().find(|effect| effect.id == effect_id).ok_or_else(|| {
                    MondrianError::WorkflowStepFailed {
                        step_id: STEP.to_owned(),
                        reason: format!("Effect {effect_id} does not belong to Clip {clip_id}"),
                    }
                })?;
            for mutation in mutations {
                effect.apply_property_mutation(mutation)?;
            }
            Ok(sequence.id)
        })?;
        Ok(true)
    }

    fn ensure_clip_track_unlocked(&self, step_id: &'static str, clip_id: ClipId) -> Result<()> {
        let Some(seq) = self.active_sequence() else {
            return Err(missing_sequence_error(step_id));
        };
        let Some(location) = seq.clip_track_location(clip_id) else {
            return Err(missing_clip_error(step_id, clip_id));
        };
        if location.is_locked {
            return Err(MondrianError::TrackLocked { track_id: location.track_id.to_string() });
        }
        Ok(())
    }
}

/// Map a source-local trim coordinate into exact Sequence-local author time.
///
/// The caller lowers the result once onto the active Sequence evaluation grid;
/// the source frame grid must never be reused to interpret a Sequence position.
fn source_trim_target_time(
    clip: &Clip,
    edge: TrimEdge,
    source_time: FramePosition,
) -> Result<TimelineTime> {
    let source_time = TimelineTime::from_frame_position(source_time)?;
    let speed = clip.source_time_scale();
    if speed.numerator() <= 0 {
        return Err(MondrianError::WorkflowStepFailed {
            step_id: "trim_clip_source".to_string(),
            reason: "source trim requires a positive finite speed multiplier".to_string(),
        });
    }
    let source_origin = clip.source_origin();
    let source_terminal = clip.source_terminal_boundary()?;
    match edge {
        TrimEdge::In if source_time >= source_terminal => {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "trim_clip_source".to_string(),
                reason: "source in must be before current source out".to_string(),
            });
        }
        TrimEdge::Out if source_time <= source_origin => {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "trim_clip_source".to_string(),
                reason: "source out must be after current source in".to_string(),
            });
        }
        _ => {}
    }

    let source_delta = source_time.checked_sub(source_origin)?;
    let timeline_delta = source_delta.checked_scale(speed.reciprocal()?)?;
    Ok(clip.position.checked_add(timeline_delta)?.max(TimelineTime::ZERO))
}

#[cfg(test)]
fn unique_temp_path(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "mondrian-{label}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos()
    ))
}

#[cfg(test)]
fn remove_temp_path(path: &std::path::Path) {
    if path.is_dir() {
        let _ = std::fs::remove_dir_all(path);
    } else {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
fn write_minimal_wav(path: &std::path::Path) {
    let sample_rate = 8_000u32;
    let channels = 1u16;
    let bits_per_sample = 16u16;
    let samples = [0i16; 16];
    let data_size = (samples.len() * std::mem::size_of::<i16>()) as u32;
    let byte_rate = sample_rate * channels as u32 * bits_per_sample as u32 / 8;
    let block_align = channels * bits_per_sample / 8;
    let mut bytes = Vec::with_capacity(44 + data_size as usize);

    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_size).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&channels.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&byte_rate.to_le_bytes());
    bytes.extend_from_slice(&block_align.to_le_bytes());
    bytes.extend_from_slice(&bits_per_sample.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_size.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }

    std::fs::write(path, bytes).expect("write wav fixture");
}

#[cfg(test)]
fn poll_media_imports_until_idle(state: &mut AppState) {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while state.pending_media_import_batches() > 0 || !state.pending_timeline_file_drops.is_empty()
    {
        state.poll_media_imports();
        if state.pending_media_import_batches() == 0 && state.pending_timeline_file_drops.is_empty()
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for background media import"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
fn poll_media_asset_mutations_until_idle(state: &mut AppState) {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while state.media_asset_mutation_diagnostics().outstanding > 0 {
        state.poll_media_asset_mutations();
        if state.media_asset_mutation_diagnostics().outstanding == 0 {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for background media Asset mutation"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn action_not_executed(action: &'static str, reason: impl Into<String>) -> MondrianError {
    MondrianError::ActionNotExecuted { action: action.to_owned(), reason: reason.into() }
}

fn require_action_executed(
    executed: bool,
    action: &'static str,
    reason: &'static str,
) -> Result<()> {
    if executed {
        Ok(())
    } else {
        Err(action_not_executed(action, reason))
    }
}

fn preview_resolution_scale_label(scale: f32) -> String {
    let percent = normalize_preview_resolution_scale(scale) * 100.0;
    if (percent.fract()).abs() <= f32::EPSILON {
        format!("{}%", percent.round() as u32)
    } else {
        format!("{percent:.1}%")
    }
}

fn missing_sequence_error(step_id: &'static str) -> MondrianError {
    MondrianError::WorkflowStepFailed {
        step_id: step_id.to_string(),
        reason: "当前没有活动序列".to_string(),
    }
}

fn missing_clip_error(step_id: &'static str, clip_id: ClipId) -> MondrianError {
    MondrianError::WorkflowStepFailed {
        step_id: step_id.to_string(),
        reason: format!("片段不存在: {clip_id}"),
    }
}

fn missing_effect_error(
    step_id: &'static str,
    clip_id: ClipId,
    effect_id: EffectId,
) -> MondrianError {
    MondrianError::WorkflowStepFailed {
        step_id: step_id.to_string(),
        reason: format!("效果不存在: clip={clip_id}, effect={effect_id}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tt(frame: i64, time_base: mondrian_core::Rational) -> mondrian_core::TimelineTime {
        let numerator = frame.checked_mul(time_base.num).expect("test time fits i64");
        mondrian_core::TimelineTime::new(numerator, time_base.den).expect("valid test time")
    }

    fn assert_action_not_executed(error: MondrianError, expected_action: &'static str) -> String {
        match error {
            MondrianError::ActionNotExecuted { action, reason } => {
                assert_eq!(action, expected_action);
                assert!(!reason.trim().is_empty());
                reason
            }
            other => panic!("expected ActionNotExecuted for {expected_action}, got {other:?}"),
        }
    }
    use crate::app::ui_actions::{
        assets_create_adjustment_layer_action, assets_create_folder_action,
        assets_create_solid_color_action, assets_delete_asset_action, assets_delete_folder_action,
        assets_delete_selection_action, assets_import_files_action, assets_move_asset_action,
        assets_move_folder_action, assets_move_selection_action, assets_prepare_drag_action,
        assets_rebind_audio_component_action, assets_refresh_audio_components_action,
        assets_relink_asset_action, assets_rename_asset_action, assets_rename_folder_action,
        assets_set_interpretation_action, assets_set_proxy_mode_action,
        audio_component_edit_action, clip_edit_numeric_curve_action, clip_set_blend_mode_action,
        clip_set_enabled_action, clip_set_solid_color_action, clip_write_parameter_values_action,
        export_cancel_action, export_clear_terminal_history_action, export_edit_draft_action,
        export_enqueue_action, project_create_with_settings_action,
        project_recover_from_autosave_action, project_update_color_environment_action,
        project_update_new_sequence_defaults_action, sequence_delete_action,
        sequence_duplicate_action, sequence_new_action, sequence_return_to_parent_action,
        sequence_set_active_default_action, sequence_switch_active_action,
        sequence_update_settings_action, timeline_clear_in_out_points_action,
        timeline_create_basic_title_action, timeline_drop_asset_action, timeline_drop_file_action,
        timeline_insert_asset_action, timeline_link_selected_clips_action,
        timeline_move_clip_action, timeline_open_nested_sequence_action,
        timeline_roll_selected_cut_to_playhead_action, timeline_seek_action,
        timeline_seek_with_source_action, timeline_select_clip_action,
        timeline_set_in_out_point_action, timeline_set_selected_clips_enabled_action,
        timeline_trim_clips_action, timeline_trim_selected_clips_to_playhead_action,
        timeline_unlink_selected_clips_action, track_add_action, track_move_action,
        track_set_author_control_action, track_set_edit_policy_action,
        viewer_set_preview_resolution_scale_action, visual_effect_add_to_clip_action,
        visual_effect_remove_action, visual_effect_reorder_action, visual_effect_select_action,
        visual_effect_set_enabled_action, visual_effect_set_parameter_value_action,
        AssetsCreateAssetPayload, AssetsCreateFolderPayload, AssetsDeleteAssetPayload,
        AssetsDeleteFolderPayload, AssetsDeleteSelectionPayload, AssetsImportFilesPayload,
        AssetsMoveAssetPayload, AssetsMoveFolderPayload, AssetsMoveSelectionPayload,
        AssetsPrepareDragPayload, AssetsRebindAudioComponentPayload,
        AssetsRefreshAudioComponentsPayload, AssetsRelinkAssetPayload, AssetsRenameAssetPayload,
        AssetsRenameFolderPayload, AssetsSetInterpretationPayload, AssetsSetProxyModePayload,
        ClipCurveEditPayload, ClipEditNumericCurvePayload, ClipSetBlendModePayload,
        ClipSetEnabledPayload, ClipSetSolidColorPayload, ClipWriteParameterValuesPayload,
        ExportDraftEdit, ParameterValueWrite, ProjectCreateWithSettingsPayload,
        ProjectRecoverFromAutosavePayload, ProjectUpdateColorEnvironmentPayload,
        ProjectUpdateNewSequenceDefaultsPayload, SequenceTargetPayload,
        SequenceUpdateSettingsPayload, TimelineDropAssetPayload, TimelineDropFilePayload,
        TimelineExportRequest, TimelineInOutPointKind, TimelineInsertAssetPayload,
        TimelineSeekSource, TimelineSetInOutPointPayload, TimelineTrimClipsPayload,
        TimelineTrimPayloadEdge, TrackAddKind, TrackAddPayload, TrackAuthorControl,
        TrackEditPolicyControl, TrackMovePayload, TrackSetAuthorControlPayload,
        TrackSetEditPolicyPayload, ViewerSetPreviewResolutionScalePayload,
        VisualEffectAddToClipPayload, VisualEffectReorderPayload, VisualEffectSetEnabledPayload,
        VisualEffectSetParameterValuePayload, VisualEffectTargetPayload,
    };
    use mondrian_assets::AssetLibrary;
    use mondrian_core::automation::{
        AnimationParameterAddress, QualifierSample, QualifierSampleOperation, QualifierSampleSet,
    };
    use mondrian_core::timeline_data::{AssetMediaInterpretation, MediaColorInterpretation};
    use mondrian_core::types::{
        AssetId, AudioComponentEditId, AudioSourceComponentId, ClipLinkGroupId, EffectId,
        FramePosition, MaskId, TrackId,
    };
    use mondrian_core::{BlendMode, Color, ColorSpace, NormalizedCurve, NormalizedCurvePoint};
    use mondrian_core::{ProjectSettings, Rational, Resolution, WorkingColorSpace};
    use mondrian_effects::EffectType;
    use mondrian_media::info::{AudioCodec, ChannelLayout};
    use mondrian_media::{AudioStreamInfo, MediaInfo};
    use mondrian_timeline::audio::{AudioFade, AudioFadeCurve};
    use mondrian_timeline::clip::Clip;
    use mondrian_timeline::sequence::{
        PreviewRenderFormat, Sequence, SequencePreviewSettings, SequenceSettings,
    };
    use mondrian_timeline::{
        AudioComponentAddress, AudioComponentEditRequest, AudioComponentMutation,
        EffectRelativePlacement, InsertAutomationPolicy, InsertTimelineStatePolicy,
        InsertTransitionPolicy, TrackRelativePlacement,
    };

    fn audio_component_action(
        track_id: TrackId,
        clip_id: ClipId,
        edit_id: AudioComponentEditId,
        mutation: AudioComponentMutation,
    ) -> mondrian_editor_state::Action {
        audio_component_edit_action(AudioComponentEditRequest {
            address: AudioComponentAddress { track_id, clip_id, edit_id },
            mutation,
        })
    }

    fn pinned_test_custom_engine(working_space: &str) -> mondrian_core::ColorEngine {
        mondrian_core::ColorEngine::CustomOcio {
            identity: Box::new(
                mondrian_core::CustomOcioProjectIdentity::from_pinned_parts(
                    mondrian_core::OcioConfigSource::Environment,
                    "0".repeat(64),
                    "0".repeat(64),
                    working_space.to_owned(),
                    vec![mondrian_core::CustomOcioOutputIdentity::from_pinned_parts(
                        ColorSpace::Rec709,
                        "Test Display".to_owned(),
                        "Test View".to_owned(),
                        "Test Display Color Space".to_owned(),
                        mondrian_core::CustomOcioLookIdentity::None,
                    )
                    .expect("valid Custom OCIO output binding")],
                    Vec::new(),
                    Vec::new(),
                )
                .expect("structurally valid Custom OCIO identity"),
            ),
        }
    }

    fn state_with_two_video_tracks() -> (
        AppState,
        mondrian_core::types::TrackId,
        mondrian_core::types::ClipId,
    ) {
        state_with_two_video_tracks_at_rate(SequenceSettings::default().frame_rate)
    }

    fn state_with_two_video_tracks_at_rate(
        frame_rate: Rational,
    ) -> (
        AppState,
        mondrian_core::types::TrackId,
        mondrian_core::types::ClipId,
    ) {
        let mut state = AppState::new();
        let mut sequence = Sequence::new("edit");
        sequence.settings.frame_rate = frame_rate;
        sequence.add_video_track();
        let tb = sequence.time_base();
        let track_id = sequence.video_tracks[0].id;
        let clip = Clip::new(AssetId::new(), tt(10, tb), tt(20, tb)).expect("valid clip");
        let clip_id = clip.id;
        sequence.video_tracks[0].add_clip(clip).expect("add clip");
        state.test_set_sequence(Some(sequence));
        (state, track_id, clip_id)
    }

    fn audio_test_media_info() -> MediaInfo {
        let stream = |index, stream_id, language: &str, is_default| AudioStreamInfo {
            index,
            stream_id: Some(stream_id),
            language: Some(language.to_owned()),
            title: None,
            is_default,
            codec: AudioCodec::Aac,
            duration: Some(Duration::from_secs(1)),
            sample_rate: 48_000,
            channels: 2,
            channel_layout: ChannelLayout::Stereo,
            bit_depth: 24,
            avg_bitrate: 256_000,
            source_timecode: None,
        };
        MediaInfo {
            duration: Duration::from_secs(1),
            file_size: 1,
            container: "mov".to_string(),
            video_streams: Vec::new(),
            audio_streams: vec![stream(1, 10, "eng", false), stream(3, 30, "jpn", true)],
            has_video: false,
            has_audio: true,
        }
    }

    fn commit_probed_test_media(library: &AssetLibrary, path: &std::path::Path) -> AssetId {
        let canonical_path = path.canonicalize().expect("canonical test media");
        let info = mondrian_media::probe_media_info(&canonical_path).expect("probe test media");
        let fingerprint = mondrian_core::MediaFileFingerprint::capture(&canonical_path);
        let candidate =
            mondrian_assets::AssetMediaProbeCandidate::new(canonical_path, fingerprint, info)
                .expect("test media candidate");
        library.commit_media_probe(candidate, None).expect("commit test media")
    }

    fn state_with_audio_asset() -> (
        PathBuf,
        AppState,
        TrackId,
        mondrian_core::ClipId,
        mondrian_core::AudioComponentEditId,
        AudioSourceComponentId,
    ) {
        let root = unique_temp_path("audio-component-action");
        let library = AssetLibrary::open(root.join("library")).expect("asset library");
        let media_path = root.join("component-source.mov");
        std::fs::write(&media_path, [0u8]).expect("media fixture");
        let canonical_path = media_path.canonicalize().expect("canonical media fixture");
        let fingerprint = mondrian_core::MediaFileFingerprint::capture(&canonical_path);
        let candidate = mondrian_assets::AssetMediaProbeCandidate::new(
            canonical_path,
            fingerprint,
            audio_test_media_info(),
        )
        .expect("valid media candidate");
        let asset_id = library.commit_media_probe(candidate, None).expect("register audio asset");
        let asset = library.get_asset(asset_id).expect("asset query").expect("asset");
        let alternate_component = asset
            .audio_components
            .components
            .iter()
            .find(|component| component.id != AudioSourceComponentId::primary())
            .expect("secondary Component")
            .id;

        let mut state = AppState::new();
        let mut sequence = Sequence::new("audio source selection");
        let track_id = sequence.audio_tracks[0].id;
        let clip = Clip::new(asset_id, TimelineTime::ZERO, tt(25, sequence.time_base()))
            .expect("audio Clip");
        let clip_id = clip.id;
        sequence
            .add_media_audio_clip(track_id, clip, AudioSourceComponentId::primary())
            .expect("add audio Clip");
        let edit_id = sequence.audio_tracks[0].clips[0].audio_components[0].id;
        state.test_set_sequence(Some(sequence));
        state.test_set_asset_library(Some(library));
        (root, state, track_id, clip_id, edit_id, alternate_component)
    }

    fn opacity_parameter_address(state: &AppState, clip_id: ClipId) -> AnimationParameterAddress {
        clip_parameter_address(state, clip_id, Transform2D::OPACITY_PATH)
    }

    fn clip_parameter_address(
        state: &AppState,
        clip_id: ClipId,
        path: &str,
    ) -> AnimationParameterAddress {
        let clip = state
            .active_sequence()
            .and_then(|sequence| sequence.find_clip(clip_id))
            .expect("clip");
        clip.intrinsic_parameter_bag()
            .address_for_path(path)
            .expect("Clip parameter address")
    }

    fn clip_parameter_action(
        clip_id: ClipId,
        parameter: AnimationParameterAddress,
        value: PropertyValue,
    ) -> mondrian_editor_state::Action {
        clip_write_parameter_values_action(ClipWriteParameterValuesPayload {
            clip_id,
            writes: vec![ParameterValueWrite::Value { parameter, value }],
        })
    }

    fn opacity_property_selection(
        state: &AppState,
        clip_id: ClipId,
    ) -> crate::app::AnimationPropertySelection {
        crate::app::AnimationPropertySelection {
            owner: crate::app::AnimationOwner::Clip(clip_id),
            property: opacity_parameter_address(state, clip_id),
        }
    }

    fn opacity_keyframe_selection(
        state: &AppState,
        clip_id: ClipId,
        time: TimelineTime,
    ) -> crate::app::AnimationKeyframeSelection {
        let property = opacity_property_selection(state, clip_id);
        let keyframe_id = state
            .active_sequence()
            .and_then(|sequence| sequence.find_clip(clip_id))
            .and_then(|clip| {
                let bag = clip.transform.to_property_bag();
                bag.property_by_address(&property.property)
                    .and_then(|(_, property)| property.keyframe_at(time))
                    .map(|keyframe| keyframe.id)
            })
            .unwrap_or_default();
        crate::app::AnimationKeyframeSelection { property, keyframe_id }
    }

    fn add_default_effect_with_first_property(
        state: &mut AppState,
        effect_type: EffectType,
    ) -> (EffectId, String, AnimationParameterAddress, PropertyValue) {
        let effect: mondrian_effects::EffectNode =
            mondrian_effects::EffectNodeExt::with_defaults(effect_type);
        let effect_id = effect.id;
        let clip = &mut state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0]
            .clips[0];
        clip.add_effect_node(effect);
        let effect = clip
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .expect("inserted effect");
        let (path, property) = effect
            .properties
            .iter()
            .next()
            .expect("effect should expose at least one property");
        let address = AnimationParameterAddress {
            animation_track_id: property.track_id,
            parameter_id: property.descriptor.parameter_id().clone(),
        };
        (
            effect_id,
            path.to_string(),
            address,
            property.static_value().clone(),
        )
    }

    fn different_property_value(value: &PropertyValue) -> PropertyValue {
        match value {
            PropertyValue::Bool(value) => PropertyValue::Bool(!value),
            PropertyValue::Int(value) => PropertyValue::Int(value.saturating_add(1)),
            PropertyValue::Float(value) => PropertyValue::Float(*value + 0.5),
            PropertyValue::Double(value) => PropertyValue::Double(*value + 0.5),
            PropertyValue::DoubleVec2(value) => {
                PropertyValue::DoubleVec2(value.map(|component| component + 0.5))
            }
            PropertyValue::DoubleVec3(value) => {
                PropertyValue::DoubleVec3(value.map(|component| component + 0.5))
            }
            PropertyValue::DoubleRgb(value) => {
                PropertyValue::DoubleRgb(value.map(|component| component + 0.5))
            }
            PropertyValue::DoubleColor(value) => {
                PropertyValue::DoubleColor(value.map(|component| component + 0.5))
            }
            PropertyValue::IntVec2(value) => {
                PropertyValue::IntVec2(value.map(|component| component.saturating_add(1)))
            }
            PropertyValue::IntVec3(value) => {
                PropertyValue::IntVec3(value.map(|component| component.saturating_add(1)))
            }
            PropertyValue::Curve(value) => {
                let mut points = value.points().to_vec();
                points[0].y = if points[0].y < 0.5 {
                    points[0].y + 0.25
                } else {
                    points[0].y - 0.25
                };
                PropertyValue::Curve(
                    mondrian_core::NormalizedCurve::new(points).expect("changed test curve"),
                )
            }
            PropertyValue::ParametricCurves(value) => {
                let mut channels = value.channels().to_vec();
                if channels[0].pop().is_none() {
                    channels[0]
                        .push(mondrian_core::ParametricPoint { x: value.domain()[0], y: 0.0 });
                }
                PropertyValue::ParametricCurves(
                    mondrian_core::ParametricCurves::new(value.domain(), channels)
                        .expect("changed parametric test curve"),
                )
            }
            PropertyValue::QualifierSamples(value) => {
                let mut samples = value.samples().to_vec();
                samples.push(mondrian_core::automation::QualifierSample::new(
                    [0.25, 0.5, 0.75],
                    mondrian_core::automation::QualifierSampleOperation::Include,
                ));
                PropertyValue::QualifierSamples(
                    mondrian_core::automation::QualifierSampleSet::new(samples)
                        .expect("changed qualifier samples"),
                )
            }
            PropertyValue::Vec2(value) => PropertyValue::Vec2(*value + glam::Vec2::splat(0.5)),
            PropertyValue::Vec3(value) => PropertyValue::Vec3(*value + glam::Vec3::splat(0.5)),
            PropertyValue::Color(_) => PropertyValue::Color(Color::from_hex(0x44AAFF)),
            PropertyValue::Vec4(value) => {
                let mut changed = *value;
                changed[0] += 0.5;
                PropertyValue::Vec4(changed)
            }
            PropertyValue::Enum(value) => PropertyValue::Enum(value.clone()),
            PropertyValue::Resource(reference) => match reference {
                mondrian_core::automation::ParameterResourceReference::Unbound => {
                    PropertyValue::Resource(
                        mondrian_core::automation::ParameterResourceReference::ExternalFile {
                            path: std::path::PathBuf::from("test-resource.cube").into(),
                        },
                    )
                }
                _ => PropertyValue::Resource(
                    mondrian_core::automation::ParameterResourceReference::Unbound,
                ),
            },
            PropertyValue::VisualSource(reference) => {
                PropertyValue::VisualSource(match reference {
                    mondrian_core::VisualSourceReference::Unbound => {
                        mondrian_core::VisualSourceReference::Asset {
                            asset_id: AssetId::new(),
                            retime: mondrian_core::VisualSourceRetime::default(),
                        }
                    }
                    mondrian_core::VisualSourceReference::Asset { .. }
                    | mondrian_core::VisualSourceReference::Clip { .. }
                    | mondrian_core::VisualSourceReference::Sequence { .. } => {
                        mondrian_core::VisualSourceReference::Unbound
                    }
                })
            }
            PropertyValue::MaskReference(reference) => {
                PropertyValue::MaskReference(reference.is_none().then(mondrian_core::MaskId::new))
            }
            PropertyValue::MaskCorrespondencePoints(value) => {
                let points = if value.points().is_empty() {
                    vec![mondrian_core::MaskCorrespondencePoint {
                        id: 1,
                        source: 0.25,
                        destination: 0.5,
                        interpolation: mondrian_core::MaskCorrespondenceInterpolation::Smooth,
                    }]
                } else {
                    Vec::new()
                };
                PropertyValue::MaskCorrespondencePoints(
                    mondrian_core::MaskCorrespondencePoints::new(points).unwrap(),
                )
            }
            PropertyValue::Text(value) => PropertyValue::Text(format!("{value} edited")),
            PropertyValue::Bytes(value) => PropertyValue::Bytes(value.clone()),
        }
    }

    #[test]
    fn dispatch_undo_redo_reject_unexecuted_history_intents() {
        for (action, expected_action, expected_reason) in [
            (mondrian_editor_state::Action::Undo, "undo", "撤销历史为空"),
            (mondrian_editor_state::Action::Redo, "redo", "重做历史为空"),
        ] {
            let mut state = AppState::new();
            let error =
                state.dispatch_action(action).expect_err("empty history must reject the intent");
            match error {
                MondrianError::ActionNotExecuted { action, reason } => {
                    assert_eq!(action, expected_action);
                    assert_eq!(reason, expected_reason);
                }
                other => panic!("expected ActionNotExecuted, got {other:?}"),
            }
        }
    }

    #[test]
    fn dispatch_timeline_ui_namespace_rejects_unknown_action_names() {
        let mut state = AppState::new();
        let err = state
            .dispatch_action(mondrian_editor_state::Action::Custom {
                namespace: TIMELINE_NAMESPACE.into(),
                name: "unknown".into(),
                payload: serde_json::Value::Null,
            })
            .expect_err("registered UI namespace should reject unknown action names");

        match err {
            MondrianError::WorkflowStepFailed { step_id, reason } => {
                assert_eq!(step_id, "timeline_ui_action.unknown");
                assert!(reason.contains("unknown app UI action"));
            }
            other => panic!("expected unknown UI action workflow error, got {other:?}"),
        }
    }

    #[test]
    fn dispatch_recognized_product_action_rejects_malformed_payload_before_legacy_routing() {
        let mut state = AppState::new();
        let error = state
            .dispatch_action(mondrian_editor_state::Action::Custom {
                namespace: TIMELINE_NAMESPACE.to_owned(),
                name: crate::app::product_action::TIMELINE_MOVE_CLIP.to_owned(),
                payload: serde_json::json!({"clip_id": ClipId::new()}),
            })
            .expect_err("recognized malformed product payload must fail closed");

        match error {
            MondrianError::WorkflowStepFailed { step_id, reason } => {
                assert_eq!(step_id, "timeline_ui_action.move_clip");
                assert!(reason.contains("recognized product action"));
            }
            other => panic!("expected product decode workflow error, got {other:?}"),
        }
    }

    #[test]
    fn migrated_product_actions_fail_closed_on_malformed_payloads() {
        for (namespace, name, expected_step) in [
            (
                crate::app::product_action::PROJECT_NAMESPACE,
                crate::app::product_action::PROJECT_CREATE_WITH_SETTINGS,
                "project_action.create_with_settings",
            ),
            (
                crate::app::product_action::SEQUENCE_NAMESPACE,
                crate::app::product_action::SEQUENCE_NEW,
                "sequence_action.new",
            ),
            (
                crate::app::product_action::EXPORT_NAMESPACE,
                crate::app::product_action::EXPORT_CLEAR_TERMINAL_HISTORY,
                "export_action.clear_terminal_history",
            ),
        ] {
            let mut state = AppState::new();
            let error = state
                .dispatch_action(mondrian_editor_state::Action::Custom {
                    namespace: namespace.to_owned(),
                    name: name.to_owned(),
                    payload: serde_json::json!({}),
                })
                .expect_err("recognized malformed product payload must fail closed");

            match error {
                MondrianError::WorkflowStepFailed { step_id, reason } => {
                    assert_eq!(step_id, expected_step);
                    assert!(reason.contains("invalid payload"));
                }
                other => panic!("expected malformed product payload failure, got {other:?}"),
            }
        }
    }

    #[test]
    fn dispatch_export_product_action_rejects_empty_output_path_without_queueing() {
        let mut state = AppState::new();
        state.test_set_sequence(Some(Sequence::new("export")));

        let err = state
            .dispatch_action(export_enqueue_action(TimelineExportRequest {
                preset: mondrian_export::preset::ExportPreset::h264_aac_sdr_1080p(),
                sequence_id: None,
                range: mondrian_export::preset::TimelineExportRange::EntireSequence,
                output_path: PathBuf::new(),
                output_policy: mondrian_export::preset::ExportOutputPolicy::CreateNew,
                broadcast_qc: None,
                regulatory_pse: None,
                frozen_ancillary: None,
            }))
            .expect_err("empty output path should fail");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(state.render_queue.list_jobs().is_empty());
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error));
    }

    #[test]
    fn dispatch_export_product_action_updates_draft_fields() {
        let mut state = AppState::new();
        let sequence = Sequence::new("Export");
        let sequence_id = sequence.id;
        state.test_set_sequence(Some(sequence));
        let builtin = mondrian_export::preset::BuiltinExportPreset::ProRes4444Alpha;
        let mut customized = builtin.preset();
        customized.video_signal.range = mondrian_export::preset::ExportParameter::FollowSequence;

        state
            .dispatch_action(export_edit_draft_action(ExportDraftEdit::BuiltinPreset(
                builtin,
            )))
            .expect("set preset");
        state
            .dispatch_action(export_edit_draft_action(ExportDraftEdit::Preset(
                customized.clone(),
            )))
            .expect("customize preset");
        state
            .dispatch_action(export_edit_draft_action(ExportDraftEdit::Sequence(Some(
                sequence_id,
            ))))
            .expect("set sequence");
        state
            .dispatch_action(export_edit_draft_action(ExportDraftEdit::Range(
                mondrian_export::preset::TimelineExportRange::EntireSequence,
            )))
            .expect("set range");
        state
            .dispatch_action(export_edit_draft_action(ExportDraftEdit::OutputPath(
                "E:/renders/out.mp4".to_owned(),
            )))
            .expect("set output path");

        assert_eq!(state.export_draft.selected_builtin_preset, builtin);
        assert_eq!(state.export_draft.preset, customized);
        assert_eq!(state.export_draft.selected_sequence_id, Some(sequence_id));
        assert_eq!(
            state.export_draft.range,
            mondrian_export::preset::TimelineExportRange::EntireSequence
        );
        assert_eq!(state.export_draft.output_path, "E:/renders/out.mp4");
    }

    #[test]
    fn export_draft_edit_rejects_noops_and_stale_sequence_targets() {
        let mut state = AppState::new();
        let sequence = Sequence::new("Export");
        state.test_set_sequence(Some(sequence));

        let error = state
            .dispatch_action(export_edit_draft_action(ExportDraftEdit::BuiltinPreset(
                state.export_draft.selected_builtin_preset,
            )))
            .expect_err("unchanged Export draft must not report a mutation");
        assert_action_not_executed(error, "edit_export_draft");

        let before = state.export_draft.clone();
        let error = state
            .dispatch_action(export_edit_draft_action(ExportDraftEdit::Sequence(Some(
                mondrian_core::types::SequenceId::new(),
            ))))
            .expect_err("stale Sequence target must fail closed");
        assert_action_not_executed(error, "edit_export_draft");
        assert_eq!(state.export_draft, before);
    }

    #[test]
    fn export_queue_actions_reject_stale_or_empty_targets() {
        let mut state = AppState::new();
        let job_id = mondrian_core::types::JobId::new();

        let error = state
            .dispatch_action(export_cancel_action(job_id))
            .expect_err("cancel missing job must not report success");
        assert_action_not_executed(error, "cancel_export");
        let error = state
            .dispatch_action(export_clear_terminal_history_action())
            .expect_err("empty terminal history must not report a clear");
        assert_action_not_executed(error, "clear_terminal_export_history");

        assert!(state.render_queue.list_jobs().is_empty());
    }

    #[test]
    fn dispatch_timeline_ui_selects_clip() {
        let (mut state, track_id, clip_id) = state_with_two_video_tracks();

        state
            .dispatch_action(timeline_select_clip_action(TimelineSelectClipPayload {
                clip_id,
                mode: TimelineClipSelectionModePayload::Replace,
            }))
            .expect("dispatch select");

        assert_eq!(
            state.selection.selected_clips,
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }]
        );
    }

    #[test]
    fn dispatch_timeline_ui_selects_clip_by_authoritative_clip_id() {
        let (mut state, track_id, clip_id) = state_with_two_video_tracks();
        state.selection.selected_mask = Some((MaskId::new(), clip_id, track_id));
        let property = opacity_property_selection(&state, clip_id);
        let keyframe = opacity_keyframe_selection(
            &state,
            clip_id,
            tt(12, state.active_sequence().expect("sequence").time_base()),
        );
        state.animation_selection.active_property = Some(property);
        state.animation_selection.selected_keyframes.insert(keyframe);

        state
            .dispatch_action(timeline_select_clip_action(TimelineSelectClipPayload {
                clip_id,
                mode: TimelineClipSelectionModePayload::Replace,
            }))
            .expect("dispatch select");

        assert_eq!(
            state.selection.selected_clips,
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }]
        );
        assert!(state.selection.selected_mask.is_none());
        assert!(state.animation_selection.active_property.is_none());
        assert!(state.animation_selection.selected_keyframes.is_empty());
    }

    #[test]
    fn timeline_link_actions_are_group_aware_and_one_undo_step() {
        let mut state = AppState::new();
        let mut sequence = Sequence::new("links");
        let tb = sequence.time_base();
        let first = Clip::new(AssetId::new(), tt(0, tb), tt(10, tb)).expect("first Clip");
        let first_id = first.id;
        let second = Clip::new(AssetId::new(), tt(10, tb), tt(10, tb)).expect("second Clip");
        let second_id = second.id;
        sequence.video_tracks[0].add_clip(first).expect("add first");
        sequence.video_tracks[1].add_clip(second).expect("add second");
        state.test_set_sequence(Some(sequence));

        state
            .dispatch_action(timeline_select_clip_action(TimelineSelectClipPayload {
                clip_id: first_id,
                mode: TimelineClipSelectionModePayload::Replace,
            }))
            .expect("select first");
        state
            .dispatch_action(timeline_select_clip_action(TimelineSelectClipPayload {
                clip_id: second_id,
                mode: TimelineClipSelectionModePayload::Toggle,
            }))
            .expect("add second");
        assert_eq!(state.selected_clips().len(), 2);

        state
            .dispatch_action(timeline_link_selected_clips_action())
            .expect("link selection");
        let linked_group = state
            .active_sequence()
            .expect("sequence")
            .video_tracks
            .iter()
            .flat_map(|track| &track.clips)
            .find(|clip| clip.id == first_id)
            .and_then(|clip| clip.link_group)
            .expect("link group");
        assert!(state
            .active_sequence()
            .expect("sequence")
            .video_tracks
            .iter()
            .flat_map(|track| &track.clips)
            .filter(|clip| clip.id == first_id || clip.id == second_id)
            .all(|clip| clip.link_group == Some(linked_group)));

        state.clear_selection();
        state
            .dispatch_action(timeline_select_clip_action(TimelineSelectClipPayload {
                clip_id: second_id,
                mode: TimelineClipSelectionModePayload::Replace,
            }))
            .expect("select linked member");
        assert_eq!(
            state
                .selected_clips()
                .iter()
                .map(|selection| selection.clip_id)
                .collect::<Vec<_>>(),
            vec![second_id, first_id]
        );

        assert!(state.undo_timeline().expect("undo link"));
        assert!(state
            .active_sequence()
            .expect("sequence")
            .video_tracks
            .iter()
            .flat_map(|track| &track.clips)
            .all(|clip| clip.link_group.is_none()));
        assert!(state.redo_timeline().expect("redo link"));
        state
            .dispatch_action(timeline_unlink_selected_clips_action())
            .expect("unlink selection");
        assert!(state
            .active_sequence()
            .expect("sequence")
            .video_tracks
            .iter()
            .flat_map(|track| &track.clips)
            .all(|clip| clip.link_group.is_none()));
    }

    #[test]
    fn dispatch_timeline_ui_seek_updates_playback_frame() {
        let (mut state, _, _) = state_with_two_video_tracks();
        let time_base = state.active_sequence().expect("sequence").time_base();

        state
            .dispatch_action(timeline_seek_with_source_action(
                FramePosition::new(33, time_base),
                TimelineSeekSource::PointerDrag,
            ))
            .expect("dispatch seek");

        assert_eq!(state.current_frame(), 33);
        assert_eq!(
            state.last_timeline_seek_source,
            TimelineSeekSource::PointerDrag
        );

        state
            .dispatch_action(timeline_seek_action(FramePosition::new(44, time_base)))
            .expect("dispatch seek");

        assert_eq!(state.current_frame(), 44);
        assert_eq!(state.last_timeline_seek_source, TimelineSeekSource::Settled);
    }

    #[test]
    fn rejected_timeline_product_seek_does_not_change_transport() {
        let (mut state, _, _) = state_with_two_video_tracks();
        let time_base = state.active_sequence().expect("sequence").time_base();
        state.seek(12).expect("initial seek");
        let before = state.playback_engine.snapshot();
        let source_before = state.last_timeline_seek_source;

        state
            .dispatch_action(timeline_seek_action(FramePosition::new(-1, time_base)))
            .expect_err("negative product seek must fail closed");

        assert_eq!(state.playback_engine.snapshot(), before);
        assert_eq!(state.last_timeline_seek_source, source_before);
    }

    #[test]
    fn dispatch_timeline_ui_opens_nested_sequence() {
        let mut state = AppState::new();
        let child = Sequence::new("child");
        let child_id = child.id;
        let mut parent = Sequence::new("parent");
        let tb = parent.time_base();
        parent.video_tracks[0]
            .add_clip(
                Clip::new_nested_sequence(
                    child_id,
                    tt(0, tb),
                    tt(24, tb),
                    Some("child".to_owned()),
                )
                .expect("valid clip"),
            )
            .expect("add nested clip");
        state.test_set_active_sequence(parent.id);
        state.test_set_sequence(Some(parent));
        state.test_add_sequence(child);

        state
            .dispatch_action(timeline_open_nested_sequence_action(
                SequenceTargetPayload { sequence_id: child_id },
            ))
            .expect("open nested sequence");

        assert_eq!(state.active_sequence_id(), Some(child_id));
        assert_eq!(
            state.active_sequence().map(|sequence| sequence.id),
            Some(child_id)
        );
        assert_eq!(state.test_navigation_stack().len(), 1);
    }

    #[test]
    fn nested_navigation_rejects_sequence_not_referenced_by_active_parent() {
        let mut state = AppState::new();
        let parent = Sequence::new("parent");
        let parent_id = parent.id;
        let unrelated = Sequence::new("unrelated");
        let unrelated_id = unrelated.id;
        state.test_set_active_sequence(parent_id);
        state.test_set_sequence(Some(parent));
        state.test_add_sequence(unrelated);

        let error = state
            .dispatch_action(timeline_open_nested_sequence_action(
                SequenceTargetPayload { sequence_id: unrelated_id },
            ))
            .expect_err("unrelated Sequence must not enter nested navigation");

        assert!(matches!(error, MondrianError::ActionNotExecuted { .. }));
        assert_eq!(state.active_sequence_id(), Some(parent_id));
        assert!(state.test_navigation_stack().is_empty());
    }

    #[test]
    fn dispatch_sequence_product_action_returns_to_parent_sequence() {
        let mut state = AppState::new();
        let child = Sequence::new("child");
        let child_id = child.id;
        let parent = Sequence::new("parent");
        let parent_id = parent.id;
        state.test_set_active_sequence(child_id);
        state.test_set_sequence(Some(child));
        state.test_add_sequence(parent);
        state.test_set_navigation_stack(vec![parent_id]);

        state
            .dispatch_action(sequence_return_to_parent_action())
            .expect("return to parent sequence");

        assert_eq!(state.active_sequence_id(), Some(parent_id));
        assert_eq!(
            state.active_sequence().map(|sequence| sequence.id),
            Some(parent_id)
        );
        assert!(state.test_navigation_stack().is_empty());
    }

    #[test]
    fn sequence_return_to_parent_without_parent_is_not_reported_as_success() {
        let mut state = AppState::new();
        state.test_set_sequence(Some(Sequence::new("root")));

        let error = state
            .dispatch_action(sequence_return_to_parent_action())
            .expect_err("root Sequence has no parent transition to execute");

        assert!(matches!(error, MondrianError::ActionNotExecuted { .. }));
        assert!(state.test_navigation_stack().is_empty());
    }

    #[test]
    fn dispatch_sequence_product_action_sets_active_sequence_as_default() {
        let mut state = AppState::new();
        let sequence = Sequence::new("default candidate");
        let sequence_id = sequence.id;
        state.test_set_active_sequence(sequence_id);
        state.test_set_sequence(Some(sequence.clone()));
        state.test_add_sequence(sequence);

        state
            .dispatch_action(sequence_set_active_default_action())
            .expect("set active default sequence");

        assert_eq!(state.default_sequence_id(), Some(sequence_id));
    }

    #[test]
    fn dispatch_sequence_product_action_creates_new_sequence() {
        let mut state = AppState::new();
        state.test_set_sequence(Some(Sequence::new("Existing")));

        state.dispatch_action(sequence_new_action()).expect("create sequence");

        assert_eq!(state.sequences().len(), 2);
        assert_eq!(
            state.active_sequence().map(|sequence| sequence.name.as_str()),
            Some("Sequence 2")
        );
        assert_eq!(
            state.active_sequence_id(),
            state.active_sequence().map(|sequence| sequence.id)
        );
    }

    #[test]
    fn sequence_new_without_authoring_session_returns_the_real_failure() {
        let mut state = AppState::new();

        let error = state
            .dispatch_action(sequence_new_action())
            .expect_err("Sequence creation requires an Authoring Session");

        assert!(
            matches!(error, MondrianError::WorkflowStepFailed { .. }),
            "{error:?}"
        );
        assert!(state.sequences().is_empty());
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_sequence_product_action_switches_active_sequence() {
        let mut state = AppState::new();
        let first = Sequence::new("first");
        let second = Sequence::new("second");
        let second_id = second.id;
        state.test_set_active_sequence(first.id);
        state.test_set_sequence(Some(first.clone()));
        state.test_add_sequence(first);
        state.test_add_sequence(second);

        state
            .dispatch_action(sequence_switch_active_action(SequenceTargetPayload {
                sequence_id: second_id,
            }))
            .expect("switch sequence");

        assert_eq!(state.active_sequence_id(), Some(second_id));
        assert_eq!(
            state.active_sequence().map(|sequence| sequence.name.as_str()),
            Some("second")
        );
    }

    #[test]
    fn dispatch_sequence_product_action_duplicates_sequence_and_activates_copy() {
        let mut state = AppState::new();
        let source = Sequence::new("source");
        let source_id = source.id;
        state.test_set_active_sequence(source_id);
        state.test_set_sequence(Some(source.clone()));
        state.test_add_sequence(source);

        state
            .dispatch_action(sequence_duplicate_action(SequenceTargetPayload {
                sequence_id: source_id,
            }))
            .expect("duplicate sequence");

        assert_eq!(state.sequences().len(), 2);
        assert_ne!(state.active_sequence_id(), Some(source_id));
        assert_eq!(
            state.active_sequence().map(|sequence| sequence.name.as_str()),
            Some("source Copy")
        );
    }

    #[test]
    fn dispatch_sequence_product_action_deletes_sequence_and_keeps_fallback_active() {
        let mut state = AppState::new();
        let first = Sequence::new("first");
        let first_id = first.id;
        let second = Sequence::new("second");
        let second_id = second.id;
        state.test_set_active_sequence(second_id);
        state.test_set_default_sequence(second_id);
        state.test_set_sequence(Some(second.clone()));
        state.test_add_sequence(first);
        state.test_add_sequence(second);

        state
            .dispatch_action(sequence_delete_action(SequenceTargetPayload {
                sequence_id: second_id,
            }))
            .expect("delete sequence");

        assert_eq!(state.sequences().len(), 1);
        assert_eq!(state.active_sequence_id(), Some(first_id));
        assert_eq!(state.default_sequence_id(), Some(first_id));
        assert_eq!(
            state.active_sequence().map(|sequence| sequence.name.as_str()),
            Some("first")
        );
    }

    #[test]
    fn dispatch_sequence_product_action_updates_settings_atomically() {
        let mut state = AppState::new();
        let sequence = Sequence::new("offline");
        let sequence_id = sequence.id;
        state.test_set_active_sequence(sequence_id);
        state.test_set_sequence(Some(sequence.clone()));
        state.test_add_sequence(sequence);
        let settings = SequenceSettings {
            resolution: Resolution::UHD4K,
            frame_rate: Rational::FPS_2997,
            audio_sample_rate: 96_000,
            preview: SequencePreviewSettings {
                cache_enabled: false,
                ..SequencePreviewSettings::default()
            },
            ..SequenceSettings::default()
        };
        state
            .dispatch_action(sequence_update_settings_action(
                SequenceUpdateSettingsPayload {
                    sequence_id,
                    name: "Final Cut".to_owned(),
                    settings: settings.clone(),
                    scene_lights: None,
                    scene_camera: None,
                },
            ))
            .expect("update sequence settings");

        let active = state.active_sequence().expect("active sequence");
        assert_eq!(active.name, "Final Cut");
        assert_eq!(active.settings, settings);
        assert_eq!(state.sequences()[0].name, "Final Cut");
        assert!(state.can_undo_action());

        state.undo_timeline().expect("undo");
        let active = state.active_sequence().expect("active sequence");
        assert_eq!(active.name, "offline");
        assert_eq!(active.settings, SequenceSettings::default());
    }

    #[test]
    fn sequence_rename_and_camera_change_share_one_undo_step() {
        use mondrian_timeline::scene_camera::CameraPose;

        let mut state = AppState::new();
        let sequence = Sequence::new("Original");
        state.test_set_active_sequence(sequence.id);
        state.test_set_sequence(Some(sequence.clone()));
        state.test_add_sequence(sequence.clone());
        let mut camera = sequence.scene_camera.clone();
        camera
            .set_manual_pose(None, CameraPose { yaw: 32., ..Default::default() })
            .unwrap();
        let change = sequence_update_settings_action(SequenceUpdateSettingsPayload {
            sequence_id: sequence.id,
            name: "Renamed".into(),
            settings: sequence.settings,
            scene_lights: None,
            scene_camera: Some(camera.clone()),
        });
        state.dispatch_action(change).unwrap();
        let updated = state.active_sequence().unwrap();
        assert_eq!(updated.name, "Renamed");
        assert_eq!(updated.scene_camera, camera);
        state.undo_timeline().unwrap();
        let restored = state.active_sequence().unwrap();
        assert_eq!(restored.name, "Original");
        assert_eq!(restored.scene_camera, sequence.scene_camera);
    }

    #[test]
    fn sequence_lighting_edits_commit_and_undo_with_the_settings_draft() {
        use mondrian_timeline::scene_light::{SceneLight, SceneLightSample};

        let mut state = AppState::new();
        let sequence = Sequence::new("Composition");
        let sequence_id = sequence.id;
        state.test_set_active_sequence(sequence_id);
        state.test_set_sequence(Some(sequence.clone()));
        state.test_add_sequence(sequence.clone());
        let light = SceneLight::new("Fill", SceneLightSample::default());
        let change = sequence_update_settings_action(SequenceUpdateSettingsPayload {
            sequence_id,
            name: sequence.name,
            settings: sequence.settings,
            scene_lights: Some(vec![light.clone()].into()),
            scene_camera: None,
        });
        state.dispatch_action(change).unwrap();
        assert_eq!(
            state.active_sequence().unwrap().scene_lights.as_slice(),
            std::slice::from_ref(&light)
        );
        state.undo_timeline().unwrap();
        assert!(state.active_sequence().unwrap().scene_lights.is_empty());
        state.redo_timeline().unwrap();
        assert_eq!(
            state.active_sequence().unwrap().scene_lights.as_slice(),
            &[light]
        );
    }

    #[test]
    fn dispatch_sequence_product_action_rejects_invalid_settings_without_renaming() {
        let mut state = AppState::new();
        let sequence = Sequence::new("original");
        let sequence_id = sequence.id;
        state.test_set_active_sequence(sequence_id);
        state.test_set_sequence(Some(sequence.clone()));
        state.test_add_sequence(sequence);
        let invalid_settings = SequenceSettings {
            audio_sample_rate: 12_345,
            ..SequenceSettings::default()
        };

        let err = state
            .dispatch_action(sequence_update_settings_action(
                SequenceUpdateSettingsPayload {
                    sequence_id,
                    name: "Should Not Stick".to_owned(),
                    settings: invalid_settings,
                    scene_lights: None,
                    scene_camera: None,
                },
            ))
            .expect_err("invalid settings should fail");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        let active = state.active_sequence().expect("active sequence");
        assert_eq!(active.name, "original");
        assert_eq!(active.settings, SequenceSettings::default());
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_sequence_product_action_rejects_custom_ocio_working_space_mismatch_atomically() {
        let mut state = AppState::new();
        let sequence = Sequence::new("original");
        let sequence_id = sequence.id;
        state.test_set_active_sequence(sequence_id);
        state.test_set_sequence(Some(sequence.clone()));
        state.test_add_sequence(sequence);
        let mut settings = SequenceSettings::default();
        settings.color.working_color_space = WorkingColorSpace::AcesCg;
        *state.test_project_color_environment_mut() = mondrian_core::ProjectColorEnvironment::new(
            pinned_test_custom_engine("Linear Rec.2020"),
        );

        let error = state
            .dispatch_action(sequence_update_settings_action(
                SequenceUpdateSettingsPayload {
                    sequence_id,
                    name: "Must Not Stick".to_owned(),
                    settings,
                    scene_lights: None,
                    scene_camera: None,
                },
            ))
            .expect_err("Custom OCIO working mismatch must fail before mutation");

        assert!(error.to_string().contains("pins working space 'Linear Rec.2020'"));
        let active = state.active_sequence().expect("active sequence");
        assert_eq!(active.name, "original");
        assert_eq!(active.settings, SequenceSettings::default());
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_sequence_product_action_rejects_standard_working_space_mismatch_atomically() {
        let mut state = AppState::new();
        let sequence = Sequence::new("original");
        let sequence_id = sequence.id;
        state.test_set_active_sequence(sequence_id);
        state.test_set_sequence(Some(sequence.clone()));
        state.test_add_sequence(sequence);
        let mut settings = SequenceSettings::default();
        settings.color.working_color_space = WorkingColorSpace::LinearP3D65;

        let error = state
            .dispatch_action(sequence_update_settings_action(
                SequenceUpdateSettingsPayload {
                    sequence_id,
                    name: "changed".to_owned(),
                    settings,
                    scene_lights: None,
                    scene_camera: None,
                },
            ))
            .expect_err("Standard working mismatch must fail before mutation");

        assert!(error.to_string().contains("Mondrian Standard"));
        let active = state.active_sequence().expect("active sequence");
        assert_eq!(active.name, "original");
        assert_eq!(active.settings, SequenceSettings::default());
        assert!(!state.can_undo_action());
    }

    #[test]
    fn new_sequence_adopts_custom_ocio_pinned_working_space() {
        let mut state = AppState::new();
        let mut existing = Sequence::new("Existing");
        existing.settings.color.working_color_space = WorkingColorSpace::AcesCg;
        state.test_set_sequence(Some(existing));
        *state.test_project_color_environment_mut() =
            mondrian_core::ProjectColorEnvironment::new(pinned_test_custom_engine("ACEScg"));
        let defaults = state.test_new_sequence_defaults_mut();
        defaults.color.working_color_space = WorkingColorSpace::AcesCg;

        state.new_sequence("Custom Working").expect("new sequence");

        assert_eq!(
            state
                .active_sequence()
                .expect("new active sequence")
                .settings
                .color
                .working_color_space,
            WorkingColorSpace::AcesCg
        );
    }

    #[test]
    fn dispatch_viewer_product_action_updates_preview_scale_without_stopping_playback() {
        let mut state = AppState::new();
        let sequence = Sequence::new("preview");
        let sequence_id = sequence.id;
        state.test_set_active_sequence(sequence_id);
        state.test_set_sequence(Some(sequence.clone()));
        state.test_add_sequence(sequence);
        state.play().expect("play");

        state
            .dispatch_action(viewer_set_preview_resolution_scale_action(
                ViewerSetPreviewResolutionScalePayload { scale: 0.25 },
            ))
            .expect("set preview scale");

        assert_eq!(
            state
                .active_sequence()
                .expect("active sequence")
                .settings
                .preview
                .resolution_scale,
            0.25
        );
        assert_eq!(state.sequences()[0].settings.preview.resolution_scale, 0.25);
        assert!(state.is_playing());
        assert!(state.can_undo_action());

        state.undo_timeline().expect("undo");
        assert_eq!(
            state
                .active_sequence()
                .expect("active sequence")
                .settings
                .preview
                .resolution_scale,
            SequenceSettings::default().preview.resolution_scale
        );
    }

    #[test]
    fn dispatch_viewer_product_action_clamps_out_of_range_preview_scale() {
        let mut state = AppState::new();
        let sequence = Sequence::new("preview");
        let sequence_id = sequence.id;
        state.test_set_active_sequence(sequence_id);
        state.test_set_sequence(Some(sequence.clone()));
        state.test_add_sequence(sequence);

        state
            .dispatch_action(viewer_set_preview_resolution_scale_action(
                ViewerSetPreviewResolutionScalePayload { scale: 0.0 },
            ))
            .expect("set preview scale");

        assert_eq!(
            state
                .active_sequence()
                .expect("active sequence")
                .settings
                .preview
                .resolution_scale,
            0.125
        );
    }

    #[test]
    fn dispatch_timeline_ui_track_controls_update_real_tracks() {
        let (mut state, video_track_id, _) = state_with_two_video_tracks();
        let audio_track_id = state.active_sequence().expect("sequence").audio_tracks[0].id;

        state
            .dispatch_action(track_set_author_control_action(
                TrackSetAuthorControlPayload {
                    track_id: video_track_id,
                    control: TrackAuthorControl::Visibility,
                    enabled: false,
                },
            ))
            .expect("toggle visibility");
        assert!(!state.active_sequence().expect("sequence").video_tracks[0].is_visible);
        assert!(state.can_undo_action());

        state
            .dispatch_action(track_set_author_control_action(
                TrackSetAuthorControlPayload {
                    track_id: audio_track_id,
                    control: TrackAuthorControl::Mute,
                    enabled: true,
                },
            ))
            .expect("toggle mute");
        assert!(state.active_sequence().expect("sequence").audio_tracks[0].is_muted);

        state
            .dispatch_action(track_set_author_control_action(
                TrackSetAuthorControlPayload {
                    track_id: video_track_id,
                    control: TrackAuthorControl::Lock,
                    enabled: true,
                },
            ))
            .expect("toggle lock");
        assert!(state.active_sequence().expect("sequence").video_tracks[0].is_locked);

        state.undo_timeline().expect("undo lock");
        assert!(!state.active_sequence().expect("sequence").video_tracks[0].is_locked);
        assert!(!state.active_sequence().expect("sequence").video_tracks[0].is_visible);
        assert!(state.active_sequence().expect("sequence").audio_tracks[0].is_muted);
    }

    #[test]
    fn track_product_actions_separate_author_history_from_session_policy_and_reject_noops() {
        let (mut state, video_track_id, _) = state_with_two_video_tracks();
        let sequence_id = state.active_sequence_id().expect("active Sequence");
        let initial_generation = state.project_author_generation();
        let initial_history = state
            .authoring_history()
            .and_then(|history| history.undo_description())
            .map(str::to_owned);

        let edit_policy = track_set_edit_policy_action(TrackSetEditPolicyPayload {
            track_id: video_track_id,
            control: TrackEditPolicyControl::Target,
            enabled: false,
        });
        state.dispatch_action(edit_policy.clone()).expect("disable Track Target");
        assert!(!state.timeline_track_targeted(sequence_id, video_track_id));
        assert_eq!(state.project_author_generation(), initial_generation);
        assert_eq!(
            state.authoring_history().and_then(|history| history.undo_description()),
            initial_history.as_deref()
        );
        assert_action_not_executed(
            state.dispatch_action(edit_policy).expect_err("repeated policy is a no-op"),
            "track_set_edit_policy",
        );
        assert_eq!(state.project_author_generation(), initial_generation);

        let author_control = track_set_author_control_action(TrackSetAuthorControlPayload {
            track_id: video_track_id,
            control: TrackAuthorControl::Visibility,
            enabled: false,
        });
        state.dispatch_action(author_control.clone()).expect("hide video Track");
        assert_eq!(state.project_author_generation(), initial_generation + 1);
        assert_eq!(
            state.authoring_history().and_then(|history| history.undo_description()),
            Some("切换轨道可见性")
        );
        assert_action_not_executed(
            state
                .dispatch_action(author_control)
                .expect_err("repeated author value is a no-op"),
            "track_set_author_control",
        );
        assert_eq!(state.project_author_generation(), initial_generation + 1);
    }

    #[test]
    fn dispatch_track_product_action_moves_track_relative_to_stable_anchor() {
        let (mut state, first_track_id, _) = state_with_two_video_tracks();
        let second_track_id = state.active_sequence().expect("sequence").video_tracks[1].id;

        let action = track_move_action(TrackMovePayload {
            track_id: second_track_id,
            placement: TrackRelativePlacement::Before(first_track_id),
        });
        state.dispatch_action(action.clone()).expect("move track");

        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert_eq!(sequence.video_tracks[0].id, second_track_id);
        assert_eq!(sequence.video_tracks[1].id, first_track_id);
        assert!(state.can_undo_action());
        let generation = state.project_author_generation();
        assert_action_not_executed(
            state.dispatch_action(action).expect_err("satisfied Track relation is a no-op"),
            "track_move",
        );
        assert_eq!(state.project_author_generation(), generation);
    }

    #[test]
    fn dispatch_timeline_ui_drops_asset_to_video_track() {
        let (mut state, target_track_id, _) = state_with_two_video_tracks();
        let library_root = unique_temp_path("timeline-drop-asset-library");
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let asset_id = library
            .create_solid_color_asset(Some("Slate"))
            .expect("create solid color asset");
        state.test_set_asset_library(Some(library));
        let time_base = state.active_sequence().expect("sequence").time_base();

        state
            .dispatch_action(timeline_drop_asset_action(TimelineDropAssetPayload {
                asset_id,
                target_track_id,
                position: FramePosition::new(40, time_base),
            }))
            .expect("drop asset");

        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        let created = sequence.video_tracks[0]
            .clips
            .iter()
            .find(|clip| clip.library_asset_id() == Some(asset_id))
            .expect("created clip");
        assert_eq!(created.position, tt(40, tb));
        assert_eq!(created.label.as_deref(), Some("Slate"));
        assert!(state.dragging_asset().is_none());
        assert!(state.can_undo_action());
        assert!(
            state.status_hint.as_ref().is_some_and(|(message, is_error)| !*is_error
                && crate::app_ui::localization::chinese_product_message(message)
                    .contains("已添加素材"))
        );

        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_external_wav_drop_imports_and_places_after_background_probe() {
        let media_root = unique_temp_path("timeline-external-wav-media");
        std::fs::create_dir_all(&media_root).expect("media root");
        let media_path = media_root.join("tone.wav");
        write_minimal_wav(&media_path);
        let library_root = unique_temp_path("timeline-external-wav-library");
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let mut sequence = Sequence::new("external audio");
        let target_track_id = sequence.add_audio_track();
        let time_base = sequence.time_base();
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.test_set_asset_library(Some(library.clone()));
        state.media_import =
            crate::app::media_import::MediaImportExecution::with_in_process_test_backend();
        state.media_import.bind_project(state.project_id());

        state
            .dispatch_action(timeline_drop_file_action(TimelineDropFilePayload {
                path: media_path.clone(),
                target_track_id,
                position: FramePosition::new(20, time_base),
            }))
            .expect("queue external drop");
        assert!(library.list_assets().expect("before probe").is_empty());
        poll_media_imports_until_idle(&mut state);

        let assets = library.list_assets().expect("assets after drop");
        assert_eq!(
            assets.len(),
            1,
            "status: {:?}; import: {:?}",
            state.status_hint,
            state.media_import_diagnostics()
        );
        let sequence = state.active_sequence().expect("sequence");
        let target = sequence
            .audio_tracks
            .iter()
            .find(|track| track.id == target_track_id)
            .expect("target audio track");
        assert_eq!(target.clips.len(), 1);
        assert_eq!(target.clips[0].library_asset_id(), Some(assets[0].id));
        assert!(state.can_undo_action());

        remove_temp_path(&media_root);
        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_timeline_ui_performs_atomic_professional_insert() {
        let (mut state, target_track_id, original_clip_id) = state_with_two_video_tracks();
        let secondary_track_id = state.active_sequence().expect("sequence").video_tracks[1].id;
        let library_root = unique_temp_path("timeline-insert-asset-library");
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let asset_id = library
            .create_solid_color_asset(Some("Insert"))
            .expect("create solid color asset");
        state.test_set_asset_library(Some(library));
        let time_base = state.active_sequence().expect("sequence").time_base();

        let generation_before = state.project_author_generation();
        state
            .dispatch_action(timeline_insert_asset_action(TimelineInsertAssetPayload {
                asset_id,
                at: tt(15, time_base),
                source_in: TimelineTime::ZERO,
                duration: tt(5, time_base),
                video_target_track_id: Some(target_track_id),
                audio_target_track_id: None,
                ripple_track_ids: vec![target_track_id, secondary_track_id],
                automation_policy: InsertAutomationPolicy::FollowEditorialContent,
                transition_policy: InsertTransitionPolicy::RejectAffected,
                timeline_state_policy: InsertTimelineStatePolicy::FollowEdit,
            }))
            .expect("Insert Edit");

        let sequence = state.active_sequence().expect("sequence");
        let track = &sequence.video_tracks[0];
        let tb = sequence.time_base();
        assert_eq!(state.project_author_generation(), generation_before + 1);
        assert_eq!(
            track
                .clips
                .iter()
                .find(|clip| clip.id == original_clip_id)
                .expect("left fragment")
                .duration,
            tt(5, tb)
        );
        assert!(track.clips.iter().any(|clip| {
            clip.library_asset_id() == Some(asset_id)
                && clip.position == tt(15, tb)
                && clip.duration == tt(5, tb)
        }));
        assert!(track.clips.iter().any(|clip| {
            clip.id != original_clip_id
                && clip.library_asset_id() != Some(asset_id)
                && clip.position == tt(20, tb)
                && clip.duration == tt(15, tb)
        }));
        assert!(state.can_undo_action());
        state.undo_timeline().expect("undo Insert");
        let restored = state.active_sequence().expect("restored sequence");
        assert_eq!(restored.video_tracks[0].clips.len(), 1);
        assert_eq!(restored.video_tracks[0].clips[0].position, tt(10, tb));
        assert_eq!(restored.video_tracks[0].clips[0].duration, tt(20, tb));

        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_timeline_ui_rejects_incompatible_asset_drop_without_clip_mutation() {
        let (mut state, _, _) = state_with_two_video_tracks();
        let target_track_id = state.active_sequence().expect("sequence").audio_tracks[0].id;
        let initial_audio_clip_count =
            state.active_sequence().expect("sequence").audio_tracks[0].clips.len();
        let library_root = unique_temp_path("timeline-drop-incompatible-library");
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let asset_id = library
            .create_solid_color_asset(Some("Video Only"))
            .expect("create solid color asset");
        state.test_set_asset_library(Some(library));
        let time_base = state.active_sequence().expect("sequence").time_base();

        let err = state
            .dispatch_action(timeline_drop_asset_action(TimelineDropAssetPayload {
                asset_id,
                target_track_id,
                position: FramePosition::new(12, time_base),
            }))
            .expect_err("solid color should not drop onto audio track");

        assert!(matches!(err, MondrianError::UnsupportedFormat { .. }));
        assert_eq!(
            state.active_sequence().expect("sequence").audio_tracks[0].clips.len(),
            initial_audio_clip_count
        );
        assert!(state.dragging_asset().is_none());
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error));

        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_timeline_ui_adds_video_and_audio_tracks() {
        let (mut state, _, _) = state_with_two_video_tracks();
        let initial_video_tracks = state.active_sequence().expect("sequence").video_tracks.len();
        let initial_audio_tracks = state.active_sequence().expect("sequence").audio_tracks.len();

        state
            .dispatch_action(track_add_action(TrackAddPayload {
                kind: TrackAddKind::Video,
            }))
            .expect("add video track");
        state
            .dispatch_action(track_add_action(TrackAddPayload {
                kind: TrackAddKind::Audio,
            }))
            .expect("add audio track");

        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert_eq!(sequence.video_tracks.len(), initial_video_tracks + 1);
        assert_eq!(sequence.audio_tracks.len(), initial_audio_tracks + 1);
        assert!(state.can_undo_action());

        state.undo_timeline().expect("undo audio track add");
        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert_eq!(sequence.video_tracks.len(), initial_video_tracks + 1);
        assert_eq!(sequence.audio_tracks.len(), initial_audio_tracks);

        state.undo_timeline().expect("undo video track add");
        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert_eq!(sequence.video_tracks.len(), initial_video_tracks);
        assert_eq!(sequence.audio_tracks.len(), initial_audio_tracks);
    }

    #[test]
    fn dispatch_timeline_ui_moves_clip_to_target_track() {
        let (mut state, source_track_id, clip_id) = state_with_two_video_tracks();
        let time_base = state.active_sequence().expect("sequence").time_base();
        let target_track_id = state.active_sequence().unwrap().video_tracks[1].id;
        state.selection.selected_clips = vec![SelectedClipRef {
            track_id: source_track_id,
            is_video_track: true,
            clip_id,
        }];

        state
            .dispatch_action(timeline_move_clip_action(TimelineMoveClipPayload {
                target_track_id,
                clip_id,
                position: FramePosition::new(42, time_base),
            }))
            .expect("dispatch move");

        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        assert!(sequence.video_tracks[0].clips.is_empty());
        let moved = &sequence.video_tracks[1].clips[0];
        assert_eq!(moved.id, clip_id);
        assert_eq!(moved.position, tt(42, tb));
        assert_eq!(
            state.selection.selected_clips,
            vec![SelectedClipRef {
                track_id: target_track_id,
                is_video_track: true,
                clip_id,
            }]
        );
        assert!(state.can_undo_action());
    }

    #[test]
    fn semantic_move_converts_input_time_base_before_sequence_grid_quantization() {
        let (mut state, _, clip_id) = state_with_two_video_tracks_at_rate(Rational::FPS_2997);
        let target_track = state.active_sequence().expect("sequence").video_tracks[1].id;

        state
            .dispatch_action(mondrian_editor_state::Action::MoveClipToTrack {
                clip_id,
                target_track,
                position: FramePosition::new(24, Rational::new(1, 24)),
            })
            .expect("move exact one second onto Sequence grid");

        let sequence = state.active_sequence().expect("sequence");
        assert!(sequence.video_tracks[0].clips.is_empty());
        assert_eq!(
            sequence.video_tracks[1].clips[0].position,
            tt(30, sequence.time_base())
        );
    }

    #[test]
    fn semantic_seek_converts_input_time_base_before_sequence_grid_quantization() {
        let (mut state, _, _) = state_with_two_video_tracks_at_rate(Rational::FPS_2997);

        state
            .dispatch_action(mondrian_editor_state::Action::Seek(FramePosition::new(
                24,
                Rational::new(1, 24),
            )))
            .expect("seek exact one second onto Sequence grid");

        assert_eq!(state.current_frame(), 30);
    }

    #[test]
    fn product_timeline_gestures_lower_their_explicit_input_grid_once() {
        let input_grid = Rational::new(1, 24);

        let (mut move_state, _, move_clip_id) =
            state_with_two_video_tracks_at_rate(Rational::FPS_2997);
        let target_track = move_state.active_sequence().expect("sequence").video_tracks[1].id;
        move_state
            .dispatch_action(timeline_move_clip_action(TimelineMoveClipPayload {
                target_track_id: target_track,
                clip_id: move_clip_id,
                position: FramePosition::new(24, input_grid),
            }))
            .expect("move exact one second onto Sequence grid");
        let move_time_base = move_state.active_sequence().expect("sequence").time_base();
        assert_eq!(
            move_state.active_sequence().expect("sequence").video_tracks[1].clips[0].position,
            tt(30, move_time_base)
        );

        let (mut trim_state, _, trim_clip_id) =
            state_with_two_video_tracks_at_rate(Rational::FPS_2997);
        trim_state
            .dispatch_action(timeline_trim_clips_action(TimelineTrimClipsPayload {
                clip_ids: vec![trim_clip_id],
                edge: TimelineTrimPayloadEdge::In,
                position: FramePosition::new(16, input_grid),
            }))
            .expect("trim two-thirds of one second onto Sequence grid");
        let trim_time_base = trim_state.active_sequence().expect("sequence").time_base();
        assert_eq!(
            trim_state.active_sequence().expect("sequence").video_tracks[0].clips[0].position,
            tt(20, trim_time_base)
        );

        let (mut seek_state, _, _) = state_with_two_video_tracks_at_rate(Rational::FPS_2997);
        seek_state
            .dispatch_action(timeline_seek_action(FramePosition::new(24, input_grid)))
            .expect("seek exact one second onto Sequence grid");
        assert_eq!(seek_state.current_frame(), 30);
    }

    #[test]
    fn semantic_sequence_positions_fail_closed_for_invalid_time_bases() {
        let (mut state, source_track, clip_id) =
            state_with_two_video_tracks_at_rate(Rational::FPS_2997);
        let target_track = state.active_sequence().expect("sequence").video_tracks[1].id;
        let invalid = FramePosition::new(24, Rational::new(0, 24));

        state
            .dispatch_action(mondrian_editor_state::Action::Seek(invalid))
            .expect_err("invalid seek time base must fail");
        state
            .dispatch_action(mondrian_editor_state::Action::Seek(FramePosition::new(
                -1,
                Rational::new(1, 24),
            )))
            .expect_err("negative Sequence time must fail");
        state
            .dispatch_action(mondrian_editor_state::Action::MoveClipToTrack {
                clip_id,
                target_track,
                position: invalid,
            })
            .expect_err("invalid move time base must fail");

        assert_eq!(state.current_frame(), 0);
        let sequence = state.active_sequence().expect("sequence");
        assert_eq!(sequence.video_tracks[0].id, source_track);
        assert_eq!(sequence.video_tracks[0].clips[0].id, clip_id);
        assert!(sequence.video_tracks[1].clips.is_empty());
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_timeline_ui_rejects_cross_media_clip_move() {
        let (mut state, source_track_id, clip_id) = state_with_two_video_tracks();
        let time_base = state.active_sequence().expect("sequence").time_base();
        let target_track_id = state.active_sequence().unwrap().audio_tracks[0].id;
        state.selection.selected_clips = vec![SelectedClipRef {
            track_id: source_track_id,
            is_video_track: true,
            clip_id,
        }];

        let err = state
            .dispatch_action(timeline_move_clip_action(TimelineMoveClipPayload {
                target_track_id,
                clip_id,
                position: FramePosition::new(42, time_base),
            }))
            .expect_err("cross-media move should fail");

        assert!(matches!(
            err,
            MondrianError::WorkflowStepFailed { step_id, .. } if step_id == "move_clip"
        ));
        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert_eq!(sequence.video_tracks[0].clips.len(), 1);
        assert_eq!(sequence.video_tracks[0].clips[0].id, clip_id);
        assert!(sequence.audio_tracks[0].clips.is_empty());
        assert_eq!(
            state.selection.selected_clips,
            vec![SelectedClipRef {
                track_id: source_track_id,
                is_video_track: true,
                clip_id,
            }]
        );
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_timeline_ui_trims_clip_edge() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let time_base = state.active_sequence().expect("sequence").time_base();

        state
            .dispatch_action(timeline_trim_clips_action(TimelineTrimClipsPayload {
                clip_ids: vec![clip_id],
                edge: TimelineTrimPayloadEdge::In,
                position: FramePosition::new(16, time_base),
            }))
            .expect("dispatch trim");

        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        let clip = &sequence.video_tracks[0].clips[0];
        assert_eq!(clip.position, tt(16, tb));
        assert_eq!(clip.duration, tt(14, tb));
    }

    #[test]
    fn dispatch_timeline_ui_trims_multiple_clip_edges() {
        let (mut state, _, first_clip_id) = state_with_two_video_tracks();
        let tb = state.active_sequence().expect("sequence").time_base();
        let second_clip = Clip::new(AssetId::new(), tt(12, tb), tt(30, tb)).expect("valid clip");
        let second_clip_id = second_clip.id;
        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[1]
            .add_clip(second_clip)
            .expect("add second clip");

        state
            .dispatch_action(timeline_trim_clips_action(TimelineTrimClipsPayload {
                clip_ids: vec![first_clip_id, second_clip_id],
                edge: TimelineTrimPayloadEdge::In,
                position: FramePosition::new(16, tb),
            }))
            .expect("dispatch batch trim");

        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        let first = &sequence.video_tracks[0].clips[0];
        let second = &sequence.video_tracks[1].clips[0];
        assert_eq!(first.position, tt(16, tb));
        assert_eq!(first.duration, tt(14, tb));
        assert_eq!(second.position, tt(16, tb));
        assert_eq!(second.duration, tt(26, tb));
    }

    #[test]
    fn dispatch_timeline_ui_trims_current_selection_to_playhead() {
        let (mut state, first_track_id, first_clip_id) = state_with_two_video_tracks();
        let tb = state.active_sequence().expect("sequence").time_base();
        let second_clip = Clip::new(AssetId::new(), tt(12, tb), tt(30, tb)).expect("valid clip");
        let second_clip_id = second_clip.id;
        let second_track_id = state.active_sequence().expect("sequence").video_tracks[1].id;
        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[1]
            .add_clip(second_clip)
            .expect("add second clip");
        state.selection.selected_clips = vec![
            SelectedClipRef {
                track_id: first_track_id,
                is_video_track: true,
                clip_id: first_clip_id,
            },
            SelectedClipRef {
                track_id: second_track_id,
                is_video_track: true,
                clip_id: second_clip_id,
            },
        ];
        state.seek(18).expect("seek");

        state
            .dispatch_action(timeline_trim_selected_clips_to_playhead_action(
                TimelineTrimPayloadEdge::In,
            ))
            .expect("dispatch selected trim");

        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        let first = &sequence.video_tracks[0].clips[0];
        let second = &sequence.video_tracks[1].clips[0];
        assert_eq!(first.position, tt(18, tb));
        assert_eq!(first.duration, tt(12, tb));
        assert_eq!(second.position, tt(18, tb));
        assert_eq!(second.duration, tt(24, tb));
    }

    #[test]
    fn dispatch_timeline_ui_rolls_single_selected_cut_to_playhead() {
        let (mut state, track_id, clip_a_id) = state_with_two_video_tracks();
        let tb = state.active_sequence().expect("sequence").time_base();
        // This test moves a real admissible cut. Generated content has a
        // placement-owned duration and can be extended without media metadata.
        let first = state
            .active_sequence_mut_uncommitted()
            .unwrap()
            .find_clip_mut(clip_a_id)
            .unwrap();
        first.content = mondrian_core::timeline_data::ClipContent::SolidColor {
            asset_id: AssetId::new(),
            color: Color::BLACK,
        };
        let clip_b = Clip::new(AssetId::new(), tt(30, tb), tt(20, tb)).expect("valid clip");
        let clip_b_id = clip_b.id;
        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0]
            .add_clip(clip_b)
            .expect("add adjacent clip");
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id: clip_a_id }];
        state.seek(35).expect("seek");

        state
            .dispatch_action(timeline_roll_selected_cut_to_playhead_action())
            .expect("roll selected cut");

        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        let first = sequence.video_tracks[0]
            .clips
            .iter()
            .find(|clip| clip.id == clip_a_id)
            .expect("first clip");
        let second = sequence.video_tracks[0]
            .clips
            .iter()
            .find(|clip| clip.id == clip_b_id)
            .expect("second clip");
        assert_eq!(first.duration, tt(25, tb));
        assert_eq!(second.position, tt(35, tb));
        assert_eq!(second.duration, tt(15, tb));
        assert_eq!(second.source_origin(), tt(5, tb));
    }

    #[test]
    fn dispatch_timeline_ui_rejects_unproven_source_extension() {
        let (mut state, track_id, clip_a_id) = state_with_two_video_tracks();
        let tb = state.active_sequence().expect("sequence").time_base();
        let clip_b = Clip::new(AssetId::new(), tt(30, tb), tt(20, tb)).expect("valid clip");
        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0]
            .add_clip(clip_b)
            .expect("add adjacent clip");
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id: clip_a_id }];
        state.seek(35).expect("seek");

        let before = state.active_sequence().unwrap().clone();
        let generation = state.project_author_generation();
        assert!(state.dispatch_action(timeline_roll_selected_cut_to_playhead_action()).is_err());
        assert_eq!(state.project_author_generation(), generation);
        assert_eq!(state.active_sequence(), Some(&before));
    }

    #[test]
    fn dispatch_timeline_ui_sets_current_selection_enabled_state_atomically() {
        let (mut state, first_track_id, first_clip_id) = state_with_two_video_tracks();
        let tb = state.active_sequence().expect("sequence").time_base();
        let second_clip = Clip::new(AssetId::new(), tt(40, tb), tt(10, tb)).expect("valid clip");
        let second_clip_id = second_clip.id;
        let second_track_id = state.active_sequence().expect("sequence").video_tracks[1].id;
        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[1]
            .add_clip(second_clip)
            .expect("add second clip");
        state.selection.selected_clips = vec![
            SelectedClipRef {
                track_id: first_track_id,
                is_video_track: true,
                clip_id: first_clip_id,
            },
            SelectedClipRef {
                track_id: second_track_id,
                is_video_track: true,
                clip_id: second_clip_id,
            },
        ];

        state
            .dispatch_action(timeline_set_selected_clips_enabled_action(false))
            .expect("disable selection");

        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert!(sequence.video_tracks[0].clips[0].is_disabled);
        assert!(sequence.video_tracks[1].clips[0].is_disabled);

        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[1].is_locked = true;
        let result = state.dispatch_action(timeline_set_selected_clips_enabled_action(true));

        assert!(result.is_err());
        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert!(
            sequence.video_tracks[0].clips[0].is_disabled,
            "locked-track rejection must not partially enable earlier selected clips"
        );
        assert!(sequence.video_tracks[1].clips[0].is_disabled);
    }

    #[test]
    fn dispatch_trim_clip_start_uses_source_in_time() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let tb = state.active_sequence().expect("sequence").time_base();

        state
            .dispatch_action(mondrian_editor_state::Action::TrimClipStart {
                clip_id,
                new_source_in: FramePosition::new(5, tb),
            })
            .expect("trim source in");

        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        let clip = &sequence.video_tracks[0].clips[0];
        assert_eq!(clip.position, tt(15, tb));
        assert_eq!(clip.duration, tt(15, tb));
        assert_eq!(clip.source_origin(), tt(5, tb));
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_trim_clip_start_lowers_24fps_source_time_on_2997_sequence_grid() {
        let (mut state, _, clip_id) = state_with_two_video_tracks_at_rate(Rational::FPS_2997);

        state
            .dispatch_action(mondrian_editor_state::Action::TrimClipStart {
                clip_id,
                new_source_in: FramePosition::new(1, Rational::new(1, 24)),
            })
            .expect("trim source in across frame grids");

        let sequence = state.active_sequence().expect("sequence");
        let sequence_time_base = sequence.time_base();
        let clip = &sequence.video_tracks[0].clips[0];
        assert_eq!(clip.position, tt(11, sequence_time_base));
        assert_eq!(clip.duration, tt(19, sequence_time_base));
        assert_eq!(clip.source_origin(), tt(1, sequence_time_base));
    }

    #[test]
    fn dispatch_trim_clip_start_lowers_2997_source_time_on_24fps_sequence_grid() {
        let (mut state, _, clip_id) = state_with_two_video_tracks_at_rate(Rational::FPS_24);

        state
            .dispatch_action(mondrian_editor_state::Action::TrimClipStart {
                clip_id,
                new_source_in: FramePosition::new(15, Rational::new(1_001, 30_000)),
            })
            .expect("trim source in across frame grids");

        let sequence = state.active_sequence().expect("sequence");
        let sequence_time_base = sequence.time_base();
        let clip = &sequence.video_tracks[0].clips[0];
        assert_eq!(clip.position, tt(22, sequence_time_base));
        assert_eq!(clip.duration, tt(8, sequence_time_base));
        assert_eq!(clip.source_origin(), tt(12, sequence_time_base));
    }

    #[test]
    fn dispatch_trim_clip_end_uses_source_out_time() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let tb = state.active_sequence().expect("sequence").time_base();

        state
            .dispatch_action(mondrian_editor_state::Action::TrimClipEnd {
                clip_id,
                new_source_out: FramePosition::new(12, tb),
            })
            .expect("trim source out");

        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        let clip = &sequence.video_tracks[0].clips[0];
        assert_eq!(clip.position, tt(10, tb));
        assert_eq!(clip.duration, tt(12, tb));
        assert_eq!(
            clip.source_terminal_boundary().expect("source terminal"),
            tt(12, tb)
        );
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_trim_clip_end_rejects_source_out_before_source_in() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let tb = state.active_sequence().expect("sequence").time_base();

        let err = state
            .dispatch_action(mondrian_editor_state::Action::TrimClipEnd {
                clip_id,
                new_source_out: FramePosition::new(0, tb),
            })
            .expect_err("invalid source out should be rejected");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        assert_eq!(sequence.video_tracks[0].clips[0].duration, tt(20, tb));
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_source_trim_fails_closed_for_invalid_source_time_base() {
        let (mut state, _, clip_id) = state_with_two_video_tracks_at_rate(Rational::FPS_2997);

        state
            .dispatch_action(mondrian_editor_state::Action::TrimClipStart {
                clip_id,
                new_source_in: FramePosition::new(1, Rational::new(0, 24)),
            })
            .expect_err("invalid source coordinate must fail");

        let sequence = state.active_sequence().expect("sequence");
        let time_base = sequence.time_base();
        let clip = &sequence.video_tracks[0].clips[0];
        assert_eq!(clip.position, tt(10, time_base));
        assert_eq!(clip.duration, tt(20, time_base));
        assert_eq!(clip.source_origin(), TimelineTime::ZERO);
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_import_media_rejects_empty_paths_before_library_lookup() {
        let mut state = AppState::new();

        let error = state
            .dispatch_action(mondrian_editor_state::Action::ImportMedia(Vec::new()))
            .expect_err("empty import is not an executable intent");

        assert_action_not_executed(error, "import_media");
        assert!(state.status_hint.is_none());
    }

    #[test]
    fn dispatch_asset_batch_actions_reject_empty_inputs_before_library_lookup() {
        let cases = [
            (
                assets_import_files_action(AssetsImportFilesPayload {
                    paths: Vec::new(),
                    folder_id: None,
                }),
                "import_media",
            ),
            (
                assets_delete_selection_action(AssetsDeleteSelectionPayload {
                    asset_ids: Vec::new(),
                    folder_ids: Vec::new(),
                }),
                "remove_asset_library_entries",
            ),
            (
                assets_move_selection_action(AssetsMoveSelectionPayload {
                    asset_ids: Vec::new(),
                    folder_ids: Vec::new(),
                    target_folder_id: None,
                }),
                "move_asset_library_entries",
            ),
        ];

        for (action, expected_action) in cases {
            let mut state = AppState::new();
            let error = state
                .dispatch_action(action)
                .expect_err("an empty batch is not an executable intent");
            assert_action_not_executed(error, expected_action);
        }
    }

    #[test]
    fn dispatch_import_media_reports_missing_asset_library() {
        let mut state = AppState::new();
        let err = state
            .dispatch_action(mondrian_editor_state::Action::ImportMedia(vec![
                PathBuf::from("missing.mov"),
            ]))
            .expect_err("missing asset library should fail");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error));
    }

    #[test]
    fn dispatch_import_media_rejects_invalid_path_without_adding_assets() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("import-media-library");
        state.test_set_asset_library(Some(
            AssetLibrary::open(library_root.clone()).expect("library"),
        ));
        let missing_path = library_root.join("missing.mov");

        state
            .dispatch_action(mondrian_editor_state::Action::ImportMedia(vec![
                missing_path,
            ]))
            .expect("invalid media path is reported by background import completion");

        assert_eq!(state.pending_media_import_batches(), 1);
        assert!(
            state.status_hint.as_ref().is_some_and(|(message, is_error)| !*is_error
                && crate::app_ui::localization::chinese_product_message(message)
                    .contains("正在导入"))
        );
        poll_media_imports_until_idle(&mut state);
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error));
        let assets = state.asset_library().expect("library").list_assets().expect("list assets");
        assert!(assets.is_empty());

        remove_temp_path(&library_root);
    }

    #[test]
    fn proxy_import_policy_follows_project_settings() {
        let mut state = AppState::new();

        state.auto_proxy_enabled = true;
        state.test_project_settings_mut().proxy_enabled = false;
        assert!(!state.should_auto_generate_proxy_for_import());

        state.auto_proxy_enabled = false;
        state.test_project_settings_mut().proxy_enabled = true;
        assert!(state.should_auto_generate_proxy_for_import());
    }

    #[test]
    fn project_proxy_config_controls_media_proxy_generation_contract() {
        let mut state = AppState::new();
        let cache_root = unique_temp_path("project-proxy-cache");
        state.test_project_settings_mut().proxy_resolution = Resolution::FHD;
        state.test_project_settings_mut().cache_dir = Some(cache_root.clone());

        let proxy_config = state.proxy_config();

        assert_eq!(
            proxy_config.resolution,
            mondrian_media::ProxyResolution::P1080
        );
        assert_eq!(proxy_config.cache_dir, cache_root.join("proxy"));

        remove_temp_path(&cache_root);
    }

    #[test]
    fn dispatch_assets_import_files_places_media_in_target_folder() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-import-folder-library");
        let media_root = unique_temp_path("assets-import-folder-media");
        std::fs::create_dir_all(&media_root).expect("media root");
        let media_path = media_root.join("tone.wav");
        write_minimal_wav(&media_path);

        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let folder_id = library.create_folder("Rushes", None).expect("create folder");
        state.test_set_asset_library(Some(library));

        state
            .dispatch_action(assets_import_files_action(AssetsImportFilesPayload {
                paths: vec![media_path.clone()],
                folder_id: Some(folder_id.clone()),
            }))
            .expect("schedule media import into folder");

        assert_eq!(state.pending_media_import_batches(), 1);

        poll_media_imports_until_idle(&mut state);

        let library = state.asset_library().expect("library");
        let assets = library.list_assets().expect("list assets");
        assert_eq!(assets.len(), 1);
        assert_eq!(assets[0].name, "tone.wav");
        assert_eq!(assets[0].folder_id.as_deref(), Some(folder_id.as_str()));
        assert!(
            state.status_hint.as_ref().is_some_and(|(message, is_error)| !*is_error
                && message.id == "status-import-summary"
                && message.args.get("imported") == Some(&crate::app::AppMessageValue::Number(1)))
        );
        let english = crate::app_ui::localization::Localizer::new(
            crate::app_ui::localization::AppUiLocale::EnUs,
        )
        .expect("English catalog");
        let terminal = &state.status_hint.as_ref().expect("async import terminal fact").0;
        assert_eq!(english.message(terminal), "Imported one media file");
        assert!(state.notifications.iter().any(|notification| {
            notification.message.id == "notification-import-complete"
                && notification.severity
                    == crate::app::notifications::AppNotificationSeverity::Success
        }));

        remove_temp_path(&library_root);
        remove_temp_path(&media_root);
    }

    #[test]
    fn dispatch_assets_import_files_rejects_missing_target_folder_before_importing() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-import-missing-folder-library");
        state.test_set_asset_library(Some(
            AssetLibrary::open(library_root.clone()).expect("library"),
        ));

        let err = state
            .dispatch_action(assets_import_files_action(AssetsImportFilesPayload {
                paths: vec![PathBuf::from("E:/media/missing.wav")],
                folder_id: Some("deleted-folder".to_owned()),
            }))
            .expect_err("missing folder should fail");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error));
        assert!(state
            .asset_library()
            .expect("library")
            .list_assets()
            .expect("list assets")
            .is_empty());

        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_assets_prepare_drag_reads_library_asset() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-prepare-drag-library");
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let asset_id = library
            .create_solid_color_asset(Some("Brand Solid"))
            .expect("create solid color asset");
        state.test_set_asset_library(Some(library));

        state
            .dispatch_action(assets_prepare_drag_action(AssetsPrepareDragPayload {
                asset_id,
            }))
            .expect("prepare drag");

        let dragging = state.dragging_asset().expect("dragging asset");
        assert_eq!(dragging.asset_id, asset_id);
        assert_eq!(dragging.name, "Brand Solid");
        assert!(dragging.duration > TimelineTime::ZERO);
        assert!(
            state.status_hint.as_ref().is_some_and(|(message, is_error)| {
                !*is_error
                    && crate::app_ui::localization::chinese_product_message(message)
                        .contains("Brand Solid")
            })
        );

        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_assets_prepare_drag_reports_missing_library() {
        let mut state = AppState::new();

        let err = state
            .dispatch_action(assets_prepare_drag_action(AssetsPrepareDragPayload {
                asset_id: AssetId::new(),
            }))
            .expect_err("missing asset library should fail");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(state.dragging_asset().is_none());
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error));
    }

    #[test]
    fn dispatch_assets_audio_component_rebind_reports_missing_library() {
        let mut state = AppState::new();

        let error = state
            .dispatch_action(assets_rebind_audio_component_action(
                AssetsRebindAudioComponentPayload {
                    asset_id: AssetId::new(),
                    component_id: AudioSourceComponentId::new(),
                    stream_index: 3,
                },
            ))
            .expect_err("missing asset library should fail");

        assert!(matches!(
            error,
            MondrianError::WorkflowStepFailed { step_id, .. }
                if step_id == "assets_rebind_audio_component"
        ));
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error));
    }

    #[test]
    fn dispatch_assets_audio_component_refresh_reports_missing_library() {
        let mut state = AppState::new();

        let error = state
            .dispatch_action(assets_refresh_audio_components_action(
                AssetsRefreshAudioComponentsPayload { asset_id: AssetId::new() },
            ))
            .expect_err("missing asset library should fail");

        assert!(matches!(
            error,
            MondrianError::WorkflowStepFailed { step_id, .. }
                if step_id == "assets_refresh_audio_components"
        ));
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error));
    }

    #[test]
    fn dispatch_assets_delete_asset_retires_membership_without_mutating_author_state() {
        let (mut state, _, _) = state_with_two_video_tracks();
        let library_root = unique_temp_path("assets-delete-action-library");
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let asset_id = library.create_solid_color_asset(Some("Temp Plate")).expect("create asset");
        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].clips[0]
            .content =
            mondrian_core::timeline_data::ClipContent::SolidColor { asset_id, color: Color::BLACK };
        state.test_set_asset_library(Some(library));
        state.set_asset_proxy_mode(asset_id, true).expect("proxy preference");
        let sequence_before = state.active_sequence().expect("sequence").clone();
        let events = state.event_bus.subscribe();

        state
            .dispatch_action(assets_delete_asset_action(AssetsDeleteAssetPayload {
                asset_id,
            }))
            .expect("delete asset");

        let record = state
            .asset_library()
            .expect("library")
            .get_asset(asset_id)
            .expect("get asset")
            .expect("retained strong record");
        assert!(record.membership.is_retired());
        assert!(state
            .asset_library()
            .expect("library")
            .list_assets()
            .expect("visible")
            .is_empty());
        assert_eq!(state.active_sequence().expect("sequence"), &sequence_before);
        assert!(state.is_asset_proxy_mode(asset_id));
        assert!(state.can_undo_action());
        assert!(
            state.status_hint.as_ref().is_some_and(|(message, is_error)| !*is_error
                && crate::app_ui::localization::chinese_product_message(message)
                    .contains("Temp Plate"))
        );
        let mut saw_asset_retired = false;
        while let Ok(event) = events.try_recv() {
            if matches!(event, AppEvent::AssetRetired { asset_id: event_asset_id } if event_asset_id == asset_id)
            {
                saw_asset_retired = true;
            }
        }
        assert!(saw_asset_retired);

        state
            .dispatch_action(mondrian_editor_state::Action::Undo)
            .expect("Undo proxy intent");
        assert!(!state.is_asset_proxy_mode(asset_id));
        assert!(state
            .asset_library()
            .expect("library")
            .get_asset(asset_id)
            .expect("lookup after Undo")
            .expect("record after Undo")
            .membership
            .is_retired());
        state
            .dispatch_action(mondrian_editor_state::Action::Redo)
            .expect("Redo proxy intent");
        assert!(state.is_asset_proxy_mode(asset_id));
        assert!(state
            .asset_library()
            .expect("library")
            .get_asset(asset_id)
            .expect("lookup after Redo")
            .expect("record after Redo")
            .membership
            .is_retired());

        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_assets_delete_asset_reports_missing_library() {
        let mut state = AppState::new();

        let err = state
            .dispatch_action(assets_delete_asset_action(AssetsDeleteAssetPayload {
                asset_id: AssetId::new(),
            }))
            .expect_err("missing library should fail");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error));
    }

    #[test]
    fn dispatch_assets_relink_asset_reports_missing_library() {
        let mut state = AppState::new();

        let err = state
            .dispatch_action(assets_relink_asset_action(AssetsRelinkAssetPayload {
                asset_id: AssetId::new(),
                path: PathBuf::from("E:/media/relinked.mov"),
            }))
            .expect_err("missing library should fail");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(
            state.status_hint.as_ref().is_some_and(|(message, is_error)| {
                *is_error
                    && crate::app_ui::localization::chinese_product_message(message)
                        .contains("重新链接素材失败")
            })
        );
    }

    #[test]
    fn dispatch_assets_relink_rejects_generated_asset_without_admitting_probe() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-relink-generated-library");
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let asset_id =
            library.create_solid_color_asset(Some("Generated")).expect("generated asset");
        state.test_set_asset_library(Some(library));

        let error = state
            .dispatch_action(assets_relink_asset_action(AssetsRelinkAssetPayload {
                asset_id,
                path: PathBuf::from("replacement.mov"),
            }))
            .expect_err("generated Asset cannot be relinked");

        assert!(matches!(
            error,
            MondrianError::WorkflowStepFailed { step_id, .. } if step_id == "relink_asset"
        ));
        assert_eq!(state.media_asset_mutation_diagnostics().outstanding, 0);

        remove_temp_path(&library_root);
    }

    #[test]
    fn relink_difference_cancel_and_stale_confirmation_preserve_binding() {
        use crate::app::ui_actions::{asset_decide_relink_action, AssetRelinkDecision};
        let folder = tempfile::tempdir().expect("test folder");
        let original = folder.path().join("clip.wav");
        let replacement = folder.path().join("alternate.wav");
        write_minimal_wav(&original);
        write_minimal_wav(&replacement);
        let library = AssetLibrary::open(folder.path().join("library")).expect("library");
        let asset_id = commit_probed_test_media(&library, &original);
        let original_revision = library.database_revision().unwrap();
        let (mut state, _, _) = state_with_two_video_tracks();
        state.test_set_asset_library(Some(library));
        state.seek(12).expect("bind still");
        let original_ticket =
            state.pending_playback_frame_demand_identity().expect("original picture");
        let mut previous_decision = None;
        for accept in [false, true] {
            state
                .dispatch_action(assets_relink_asset_action(AssetsRelinkAssetPayload {
                    asset_id,
                    path: replacement.clone(),
                }))
                .expect("admit");
            assert_eq!(
                state.status_hint().map(|(message, _)| message.id),
                Some("status-relink-analyzing")
            );
            if accept {
                state.set_status_hint(crate::app::AppMessage::new("status-saving"), false);
            }
            let deadline = std::time::Instant::now() + Duration::from_secs(8);
            while state.pending_relink_decision().is_none() {
                state.poll_media_asset_mutations();
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            let decision = state.pending_relink_decision().expect("review");
            assert_eq!(
                state.status_hint().map(|(message, _)| message.id),
                accept.then_some("status-saving")
            );
            let before = state.media_asset_mutation_diagnostics();
            assert_eq!((before.outstanding, before.transport_occupied), (1, 0));
            assert_eq!(
                state.asset_library().unwrap().database_revision().unwrap(),
                original_revision
            );
            if let Some(stale) = previous_decision {
                assert!(state.dispatch_action(asset_decide_relink_action(stale)).is_err());
                assert_eq!(state.pending_relink_decision(), Some(decision));
                std::fs::write(&replacement, b"changed after review").unwrap();
            }
            previous_decision = Some(AssetRelinkDecision { accept: true, ..decision });
            state
                .dispatch_action(asset_decide_relink_action(AssetRelinkDecision {
                    accept,
                    ..decision
                }))
                .expect("decide");
            assert_eq!(
                state.asset_library().unwrap().database_revision().unwrap(),
                original_revision
            );
            assert_eq!(state.media_asset_mutation_diagnostics().outstanding, 0);
            assert!(state.pending_relink_decision().is_none());
            assert!(state.media_asset_mutations.last_committed_relink.is_none());
            assert_eq!(
                state.pending_playback_frame_demand_identity(),
                Some(original_ticket)
            );
            if !accept {
                assert!(state.status_hint().is_none());
            }
        }
        let diagnostics = state.media_asset_mutation_diagnostics();
        assert_eq!((diagnostics.cancellations, diagnostics.failures), (1, 1));
    }

    #[test]
    fn dispatch_assets_relink_asset_updates_library_path_and_publishes_reload() {
        let (mut state, _, _) = state_with_two_video_tracks();
        let library_root = unique_temp_path("assets-relink-action-library");
        let media_root = unique_temp_path("assets-relink-action-media");
        std::fs::create_dir_all(&media_root).expect("media root");
        let original_path = media_root.join("original.wav");
        std::fs::create_dir_all(media_root.join("moved")).expect("moved folder");
        let replacement_path = media_root.join("moved").join("original.wav");
        write_minimal_wav(&original_path);
        write_minimal_wav(&replacement_path);

        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let asset_id = commit_probed_test_media(&library, &original_path);
        state.test_set_asset_library(Some(library));
        state.seek(12).expect("bind still");
        let old = state
            .playback_frame_presentation_ticket(mondrian_playback::FramePresentationQuality::Ready)
            .expect("initial ticket");
        state
            .complete_frame_presentation(old, std::time::Instant::now())
            .expect("settle picture");
        assert!(state.pending_playback_frame_demand_identity().is_none());
        let before = state.playback_diagnostic_snapshot();
        let events = state.event_bus.subscribe();

        state
            .dispatch_action(assets_relink_asset_action(AssetsRelinkAssetPayload {
                asset_id,
                path: replacement_path.clone(),
            }))
            .expect("relink asset");
        poll_media_asset_mutations_until_idle(&mut state);
        assert!(state.media_asset_mutations.last_committed_relink.is_some());
        let renewed = state
            .pending_playback_frame_demand_identity()
            .expect("relink needs a fresh picture");
        assert_ne!(renewed, old.identity());
        assert_eq!(state.playback_diagnostic_snapshot(), before);
        assert!(state.complete_frame_presentation(old, std::time::Instant::now()).is_none());
        assert_eq!(
            state.pending_playback_frame_demand_identity(),
            Some(renewed)
        );

        let asset = state
            .asset_library()
            .expect("library")
            .get_asset(asset_id)
            .expect("get asset")
            .expect("asset");
        let stored_path = asset.file_path().expect("file-backed Asset path");
        assert_eq!(
            stored_path.canonicalize().expect("canonical stored path"),
            replacement_path.canonicalize().expect("canonical replacement path")
        );
        assert!(
            state.status_hint.as_ref().is_some_and(|(message, is_error)| {
                !*is_error
                    && crate::app_ui::localization::chinese_product_message(message)
                        .contains("已重新链接素材")
                    && crate::app_ui::localization::chinese_product_message(message)
                        .contains("original.wav")
            })
        );
        assert!(events.try_iter().any(|event| matches!(event, AppEvent::AssetLibraryReloaded)));

        remove_temp_path(&library_root);
        remove_temp_path(&media_root);
    }

    #[test]
    fn audio_component_refresh_and_rebind_commit_only_after_background_probe() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-audio-mutation-library");
        let media_root = unique_temp_path("assets-audio-mutation-media");
        std::fs::create_dir_all(&media_root).expect("media root");
        let media_path = media_root.join("audio.wav");
        write_minimal_wav(&media_path);
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let asset_id = commit_probed_test_media(&library, &media_path);
        let asset = library.get_asset(asset_id).expect("query").expect("asset");
        let component =
            asset.audio_components.components.first().expect("primary Component").clone();
        state.test_set_asset_library(Some(library));
        let events = state.event_bus.subscribe();

        state
            .dispatch_action(assets_refresh_audio_components_action(
                AssetsRefreshAudioComponentsPayload { asset_id },
            ))
            .expect("admit refresh");
        assert_eq!(state.media_asset_mutation_diagnostics().outstanding, 1);
        poll_media_asset_mutations_until_idle(&mut state);

        state
            .dispatch_action(assets_rebind_audio_component_action(
                AssetsRebindAudioComponentPayload {
                    asset_id,
                    component_id: component.id,
                    stream_index: component.binding.stream_index,
                },
            ))
            .expect("admit rebind");
        assert_eq!(state.media_asset_mutation_diagnostics().outstanding, 1);
        poll_media_asset_mutations_until_idle(&mut state);

        let diagnostics = state.media_asset_mutation_diagnostics();
        assert_eq!(diagnostics.outstanding, 0);
        assert_eq!(diagnostics.terminals.len(), 2);
        assert!(diagnostics.terminals.iter().all(|terminal| {
            terminal.evidence.disposition == mondrian_core::ExecutionTerminalDisposition::Completed
        }));
        assert!(
            state.status_hint.as_ref().is_some_and(|(message, is_error)| {
                !*is_error
                    && crate::app_ui::localization::chinese_product_message(message)
                        .contains("映射到流")
            })
        );
        assert_eq!(
            events
                .try_iter()
                .filter(|event| matches!(event, AppEvent::AssetLibraryReloaded))
                .count(),
            2
        );

        remove_temp_path(&library_root);
        remove_temp_path(&media_root);
    }

    #[test]
    fn dispatch_assets_rename_asset_updates_library_and_publishes_reload() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-rename-action-library");
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let asset_id = library.create_solid_color_asset(Some("Old Name")).expect("create asset");
        state.test_set_asset_library(Some(library));
        let events = state.event_bus.subscribe();

        state
            .dispatch_action(assets_rename_asset_action(AssetsRenameAssetPayload {
                asset_id,
                name: "New Name".to_owned(),
            }))
            .expect("rename asset");

        let asset = state
            .asset_library()
            .expect("library")
            .get_asset(asset_id)
            .expect("get asset")
            .expect("asset");
        assert_eq!(asset.name, "New Name");
        assert!(
            state.status_hint.as_ref().is_some_and(|(message, is_error)| {
                !*is_error
                    && crate::app_ui::localization::chinese_product_message(message)
                        .contains("New Name")
            })
        );
        assert!(events.try_iter().any(|event| matches!(event, AppEvent::AssetLibraryReloaded)));

        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_assets_set_interpretation_updates_library_and_publishes_reload() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-interpret-action-library");
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let asset_id = library.create_solid_color_asset(Some("Shot A")).expect("create asset");
        state.test_set_asset_library(Some(library));
        let events = state.event_bus.subscribe();
        let interpretation = AssetMediaInterpretation {
            color: MediaColorInterpretation::Override { color_space: ColorSpace::Rec2100Pq },
            camera_raw: mondrian_core::CameraRawInterpretation {
                exposure_millistops: 1_000,
                white_balance: mondrian_core::CameraRawWhiteBalance::TemperatureTint {
                    temperature_kelvin: 5_600,
                    tint_milli: 25,
                },
                debayer_quality: mondrian_core::CameraRawDebayerQuality::Bilinear,
            },
            ..AssetMediaInterpretation::default()
        };

        let product = ProductAction::Asset(AssetProductAction::SetInterpretation(
            crate::app::product_action::AssetSetInterpretationPayload { asset_id, interpretation },
        ));
        let external = product.clone().into_external_action();
        assert_eq!(
            ProductAction::decode_external(&external)
                .expect("decode external interpretation action")
                .expect("recognized asset action"),
            product
        );
        state.dispatch_action(external).expect("set interpretation");

        let asset = state
            .asset_library()
            .expect("library")
            .get_asset(asset_id)
            .expect("get asset")
            .expect("asset");
        assert_eq!(asset.interpretation, interpretation);
        assert!(
            state.status_hint.as_ref().is_some_and(|(message, is_error)| {
                !*is_error
                    && crate::app_ui::localization::chinese_product_message(message)
                        .contains("已更新素材解释")
                    && crate::app_ui::localization::chinese_product_message(message)
                        .contains("Shot A")
            })
        );
        assert!(events.try_iter().any(|event| matches!(event, AppEvent::AssetLibraryReloaded)));

        let invalid = AssetMediaInterpretation {
            camera_raw: mondrian_core::CameraRawInterpretation {
                exposure_millistops: 5_001,
                ..mondrian_core::CameraRawInterpretation::default()
            },
            ..interpretation
        };
        state
            .dispatch_action(
                ProductAction::Asset(AssetProductAction::SetInterpretation(
                    crate::app::product_action::AssetSetInterpretationPayload {
                        asset_id,
                        interpretation: invalid,
                    },
                ))
                .into_external_action(),
            )
            .expect_err("invalid RAW bounds must fail closed");
        assert_eq!(
            state
                .asset_library()
                .expect("library")
                .get_asset(asset_id)
                .expect("get asset")
                .expect("asset")
                .interpretation,
            interpretation
        );

        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_assets_set_interpretation_rejects_invalid_camera_raw_bounds() {
        let mut state = AppState::new();
        let error = state
            .dispatch_action(assets_set_interpretation_action(
                AssetsSetInterpretationPayload {
                    asset_id: AssetId::new(),
                    interpretation: AssetMediaInterpretation {
                        camera_raw: mondrian_core::CameraRawInterpretation {
                            exposure_millistops: 5_001,
                            ..mondrian_core::CameraRawInterpretation::default()
                        },
                        ..AssetMediaInterpretation::default()
                    },
                },
            ))
            .expect_err("invalid RAW interpretation must fail closed");

        assert!(matches!(
            error,
            MondrianError::WorkflowStepFailed { ref step_id, ref reason }
                if step_id == "set_asset_interpretation" && reason.contains("outside")
        ));
    }

    #[test]
    fn dispatch_assets_rename_folder_updates_library_and_publishes_reload() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-rename-folder-action-library");
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let folder_id = library.create_folder("Old Bin", None).expect("create folder");
        state.test_set_asset_library(Some(library));
        let events = state.event_bus.subscribe();

        state
            .dispatch_action(assets_rename_folder_action(AssetsRenameFolderPayload {
                folder_id: folder_id.clone(),
                name: "New Bin".to_owned(),
            }))
            .expect("rename folder");

        let folder = state
            .asset_library()
            .expect("library")
            .list_folders()
            .expect("folders")
            .into_iter()
            .find(|folder| folder.id == folder_id)
            .expect("folder");
        assert_eq!(folder.name, "New Bin");
        assert!(events.try_iter().any(|event| matches!(event, AppEvent::AssetLibraryReloaded)));

        remove_temp_path(&library_root);
    }

    #[test]
    fn missing_project_save_as_reason_reformats_without_an_author_edit() {
        let mut state = AppState::new();
        let generation = state.project_author_generation();
        let error = state
            .save_project_as_from_action(PathBuf::from("draft.mdp"))
            .expect_err("no project");
        assert!(matches!(error, MondrianError::WorkflowStepFailed { .. }));
        let (message, is_error) = state.status_hint.as_ref().expect("failure status");
        assert!(*is_error);
        let english = crate::app_ui::localization::Localizer::new(
            crate::app_ui::localization::AppUiLocale::EnUs,
        )
        .expect("English")
        .message(message);
        assert!(english.contains("No project is available for Save As"));
        assert!(!english.contains("当前无可另存项目"));
        assert_eq!(state.project_author_generation(), generation);
        assert!(!state.has_open_project());
    }

    #[test]
    fn dispatch_assets_set_proxy_mode_reports_missing_library() {
        let mut state = AppState::new();

        let err = state
            .dispatch_action(assets_set_proxy_mode_action(AssetsSetProxyModePayload {
                asset_id: AssetId::new(),
                enabled: true,
            }))
            .expect_err("missing library should fail");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(
            state.status_hint.as_ref().is_some_and(|(message, is_error)| {
                *is_error
                    && crate::app_ui::localization::chinese_product_message(message)
                        .contains("设置代理模式失败")
            })
        );
    }

    #[test]
    #[ignore = "requires real FFmpeg proxy encoder execution"]
    fn proxy_retry_preserves_offline_author_intent_and_recovers_real_media() {
        use crate::app::product_action::{AssetProductAction, AssetTargetPayload, ProductAction};
        let temp = tempfile::tempdir().unwrap();
        let mut state = AppState::new();
        state.test_project_settings_mut().proxy_enabled = true;
        state.test_project_settings_mut().cache_dir = Some(temp.path().join("cache"));
        let library = AssetLibrary::open(temp.path().join("library")).unwrap();
        let media = temp.path().join("source.mp4");
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/small/h264-bframes.mp4");
        std::fs::copy(&fixture, &media).unwrap();
        let asset_id = commit_probed_test_media(&library, &media);
        state.test_set_asset_library(Some(library));
        std::fs::remove_file(&media).unwrap();
        let generation = state.project_author_generation();
        state
            .dispatch_action(assets_set_proxy_mode_action(AssetsSetProxyModePayload {
                asset_id,
                enabled: true,
            }))
            .expect("proxy preference remains meaningful while offline");
        assert!(state.is_asset_proxy_mode(asset_id));
        assert_eq!(state.project_author_generation(), generation + 1);
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error));

        let retry = || {
            ProductAction::Asset(AssetProductAction::RetryProxy(AssetTargetPayload {
                asset_id,
            }))
            .into_external_action()
        };
        assert!(
            state.dispatch_action(retry()).is_err(),
            "offline retry cannot generate an artifact"
        );
        assert!(state.is_asset_proxy_mode(asset_id));
        assert_eq!(state.project_author_generation(), generation + 1);

        std::fs::copy(&fixture, &media).unwrap();
        state.dispatch_action(retry()).expect("retry after original media returns");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
        let publication = loop {
            state.poll_proxy_generation();
            let diagnostics = state.proxy_generation_diagnostics();
            if let Some(record) = diagnostics
                .terminal_records
                .iter()
                .find(|record| record.asset_id == asset_id && record.publication.is_some())
            {
                break record.publication.clone().unwrap();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "proxy retry failed to produce media: {:?}",
                diagnostics.terminal_records
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert!(publication.media_path.is_file());
        let probe = mondrian_media::probe_media_info(&publication.media_path).unwrap();
        assert!(probe.primary_video().is_some());
        assert!(state.is_asset_proxy_mode(asset_id));
        assert_eq!(state.project_author_generation(), generation + 1);
        assert!(state
            .proxy_generation
            .finish_endurance_shutdown(
                std::time::Instant::now() + std::time::Duration::from_secs(5)
            )
            .lifecycle_closed());
    }

    #[test]
    fn dispatch_assets_set_proxy_mode_rejects_non_video_assets_without_state_change() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-proxy-audio-library");
        let media_root = unique_temp_path("assets-proxy-audio-media");
        std::fs::create_dir_all(&media_root).expect("media root");
        let media_path = media_root.join("tone.wav");
        write_minimal_wav(&media_path);
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let asset_id = commit_probed_test_media(&library, &media_path);
        state.test_set_asset_library(Some(library));

        let err = state
            .dispatch_action(assets_set_proxy_mode_action(AssetsSetProxyModePayload {
                asset_id,
                enabled: true,
            }))
            .expect_err("audio assets should not support proxy mode");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(!state.is_asset_proxy_mode(asset_id));
        assert!(
            state.status_hint.as_ref().is_some_and(|(message, is_error)| {
                *is_error
                    && crate::app_ui::localization::chinese_product_message(message)
                        .contains("只有视频素材支持代理模式")
            }),
            "status hint: {:?}",
            state.status_hint
        );

        remove_temp_path(&library_root);
        remove_temp_path(&media_root);
        let message = &state.status_hint.as_ref().expect("proxy rejection").0;
        let english = crate::app_ui::localization::Localizer::new(
            crate::app_ui::localization::AppUiLocale::EnUs,
        )
        .expect("English")
        .message(message);
        assert!(english.contains("Proxy mode is available only for video assets"));
        assert!(!english.contains("只有视频"));
    }

    #[test]
    fn dispatch_assets_delete_folder_unlinks_nested_assets_and_publishes_reload() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-delete-folder-action-library");
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let folder_id = library.create_folder("Rushes", None).expect("create folder");
        let child_id = library.create_folder("Selects", Some(&folder_id)).expect("create child");
        let asset_id =
            library.create_solid_color_asset(Some("Nested Plate")).expect("create asset");
        library.move_asset_to_folder(asset_id, Some(&child_id)).expect("move asset");
        state.test_set_asset_library(Some(library));
        let events = state.event_bus.subscribe();

        state
            .dispatch_action(assets_delete_folder_action(AssetsDeleteFolderPayload {
                folder_id: folder_id.clone(),
            }))
            .expect("delete folder");

        let library = state.asset_library().expect("library");
        assert!(!library.folder_exists(&folder_id).expect("parent gone"));
        assert!(!library.folder_exists(&child_id).expect("child gone"));
        let asset = library.get_asset(asset_id).expect("get asset").expect("asset kept");
        assert_eq!(asset.folder_id, None);
        assert!(
            state.status_hint.as_ref().is_some_and(|(message, is_error)| !*is_error
                && crate::app_ui::localization::chinese_product_message(message)
                    .contains("Rushes"))
        );
        let mut saw_reload = false;
        while let Ok(event) = events.try_recv() {
            if matches!(event, AppEvent::AssetLibraryReloaded) {
                saw_reload = true;
            }
        }
        assert!(saw_reload);

        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_assets_delete_folder_reports_missing_library() {
        let mut state = AppState::new();

        let err = state
            .dispatch_action(assets_delete_folder_action(AssetsDeleteFolderPayload {
                folder_id: "missing-folder".to_owned(),
            }))
            .expect_err("missing library should fail");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error));
    }

    #[test]
    fn dispatch_assets_delete_selection_is_one_library_transaction_and_keeps_timeline_refs() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-delete-selection-action-library");
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let folder_id = library.create_folder("Rushes", None).expect("create folder");
        let asset_id = library.create_solid_color_asset(Some("Plate")).expect("create asset");
        let keep_asset_id =
            library.create_solid_color_asset(Some("Keep")).expect("create keep asset");
        state.test_set_asset_library(Some(library));
        let mut sequence = Sequence::new("edit");
        let time_base = sequence.time_base();
        sequence.video_tracks[0]
            .add_clip(Clip::new(asset_id, tt(0, time_base), tt(24, time_base)).expect("valid clip"))
            .expect("add deleted asset clip");
        sequence.video_tracks[0]
            .add_clip(
                Clip::new(keep_asset_id, tt(24, time_base), tt(24, time_base)).expect("valid clip"),
            )
            .expect("add keep clip");
        state.test_set_sequence(Some(sequence));
        let events = state.event_bus.subscribe();

        state
            .dispatch_action(assets_delete_selection_action(
                AssetsDeleteSelectionPayload {
                    asset_ids: vec![asset_id],
                    folder_ids: vec![folder_id.clone()],
                },
            ))
            .expect("delete selection");

        let library = state.asset_library().expect("library");
        assert!(library
            .get_asset(asset_id)
            .expect("get retired")
            .expect("strong record")
            .membership
            .is_retired());
        assert!(library
            .list_assets()
            .expect("visible Assets")
            .iter()
            .all(|asset| asset.id != asset_id));
        assert!(library.get_asset(keep_asset_id).expect("get keep").is_some());
        assert!(!library.folder_exists(&folder_id).expect("folder removed"));
        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert!(sequence.video_tracks[0]
            .clips
            .iter()
            .any(|clip| clip.library_asset_id() == Some(asset_id)));
        assert!(sequence.video_tracks[0]
            .clips
            .iter()
            .any(|clip| clip.library_asset_id() == Some(keep_asset_id)));
        let events: Vec<AppEvent> = events.try_iter().collect();
        assert!(events.iter().any(
            |event| matches!(event, AppEvent::AssetRetired { asset_id: event_id } if *event_id == asset_id)
        ));
        assert!(events.iter().any(|event| matches!(event, AppEvent::AssetLibraryReloaded)));
        assert!(
            state.status_hint.as_ref().is_some_and(|(message, is_error)| {
                !*is_error
                    && message.args.get("assets") == Some(&crate::app::AppMessageValue::Number(1))
                    && message.args.get("folders") == Some(&crate::app::AppMessageValue::Number(1))
            })
        );

        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_assets_delete_selection_failure_publishes_no_partial_membership_or_events() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-delete-selection-atomic-library");
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let asset_id = library.create_solid_color_asset(Some("Keep")).expect("create asset");
        state.test_set_asset_library(Some(library));
        let events = state.event_bus.subscribe();

        let error = state
            .dispatch_action(assets_delete_selection_action(
                AssetsDeleteSelectionPayload {
                    asset_ids: vec![asset_id],
                    folder_ids: vec!["missing-folder".to_owned()],
                },
            ))
            .expect_err("invalid batch must fail");

        assert!(matches!(error, MondrianError::WorkflowStepFailed { .. }));
        let library = state.asset_library().expect("library");
        assert!(!library
            .get_asset(asset_id)
            .expect("asset")
            .expect("record")
            .membership
            .is_retired());
        assert_eq!(library.list_assets().expect("visible records").len(), 1);
        let events = events.try_iter().collect::<Vec<_>>();
        assert!(!events.iter().any(|event| {
            matches!(
                event,
                AppEvent::AssetRetired { asset_id: retired } if *retired == asset_id
            )
        }));
        assert!(!events.iter().any(|event| matches!(event, AppEvent::AssetLibraryReloaded)));

        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_assets_move_asset_updates_folder_and_publishes_reload() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-move-asset-action-library");
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let folder_id = library.create_folder("Rushes", None).expect("create folder");
        let asset_id = library.create_solid_color_asset(Some("Plate")).expect("create asset");
        state.test_set_asset_library(Some(library));
        let events = state.event_bus.subscribe();

        state
            .dispatch_action(assets_move_asset_action(AssetsMoveAssetPayload {
                asset_id,
                folder_id: Some(folder_id.clone()),
            }))
            .expect("move asset");

        let asset = state
            .asset_library()
            .expect("library")
            .get_asset(asset_id)
            .expect("get asset")
            .expect("asset");
        assert_eq!(asset.folder_id.as_deref(), Some(folder_id.as_str()));
        assert!(
            state.status_hint.as_ref().is_some_and(|(message, is_error)| !*is_error
                && crate::app_ui::localization::chinese_product_message(message).contains("Plate"))
        );
        assert!(events.try_iter().any(|event| matches!(event, AppEvent::AssetLibraryReloaded)));

        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_assets_move_folder_reparents_and_rejects_cycles() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-move-folder-action-library");
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let parent_id = library.create_folder("Parent", None).expect("create parent");
        let child_id = library.create_folder("Child", None).expect("create child");
        state.test_set_asset_library(Some(library));

        state
            .dispatch_action(assets_move_folder_action(AssetsMoveFolderPayload {
                folder_id: child_id.clone(),
                parent_folder_id: Some(parent_id.clone()),
            }))
            .expect("move folder");
        let folders = state.asset_library().expect("library").list_folders().expect("list");
        assert_eq!(
            folders
                .iter()
                .find(|folder| folder.id == child_id)
                .expect("child")
                .parent_id
                .as_deref(),
            Some(parent_id.as_str())
        );

        let err = state
            .dispatch_action(assets_move_folder_action(AssetsMoveFolderPayload {
                folder_id: parent_id.clone(),
                parent_folder_id: Some(child_id.clone()),
            }))
            .expect_err("moving parent into child should fail");
        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error));

        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_assets_move_selection_batches_assets_and_folders() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-move-selection-action-library");
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let target_id = library.create_folder("Target", None).expect("create target");
        let folder_id = library.create_folder("Bin", None).expect("create folder");
        let first_asset = library.create_solid_color_asset(Some("Plate A")).expect("asset a");
        let second_asset = library.create_solid_color_asset(Some("Plate B")).expect("asset b");
        state.test_set_asset_library(Some(library));
        let events = state.event_bus.subscribe();

        state
            .dispatch_action(assets_move_selection_action(AssetsMoveSelectionPayload {
                asset_ids: vec![first_asset, second_asset],
                folder_ids: vec![folder_id.clone()],
                target_folder_id: Some(target_id.clone()),
            }))
            .expect("move selection");

        let library = state.asset_library().expect("library");
        for asset_id in [first_asset, second_asset] {
            let asset = library.get_asset(asset_id).expect("get asset").expect("asset");
            assert_eq!(asset.folder_id.as_deref(), Some(target_id.as_str()));
        }
        let folders = library.list_folders().expect("list folders");
        assert_eq!(
            folders
                .iter()
                .find(|folder| folder.id == folder_id)
                .expect("moved folder")
                .parent_id
                .as_deref(),
            Some(target_id.as_str())
        );
        assert!(
            state.status_hint.as_ref().is_some_and(|(message, is_error)| {
                !*is_error
                    && message.args.get("assets") == Some(&crate::app::AppMessageValue::Number(2))
                    && message.args.get("folders") == Some(&crate::app::AppMessageValue::Number(1))
            })
        );
        assert_eq!(
            events
                .try_iter()
                .filter(|event| matches!(event, AppEvent::AssetLibraryReloaded))
                .count(),
            1
        );

        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_assets_move_selection_rejects_without_partial_asset_moves() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-move-selection-rollback-library");
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let original_folder_id = library.create_folder("Original", None).expect("original folder");
        let parent_id = library.create_folder("Parent", None).expect("parent folder");
        let child_id = library.create_folder("Child", Some(&parent_id)).expect("child folder");
        let asset_id = library.create_solid_color_asset(Some("Plate")).expect("asset");
        library
            .move_asset_to_folder(asset_id, Some(&original_folder_id))
            .expect("place asset");
        state.test_set_asset_library(Some(library));

        let err = state
            .dispatch_action(assets_move_selection_action(AssetsMoveSelectionPayload {
                asset_ids: vec![asset_id],
                folder_ids: vec![parent_id],
                target_folder_id: Some(child_id),
            }))
            .expect_err("invalid folder move should fail before moving assets");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        let library = state.asset_library().expect("library");
        let asset = library.get_asset(asset_id).expect("get asset").expect("asset");
        assert_eq!(
            asset.folder_id.as_deref(),
            Some(original_folder_id.as_str())
        );

        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_assets_create_actions_write_library_records() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-create-actions-library");
        state.test_set_asset_library(Some(
            AssetLibrary::open(library_root.clone()).expect("library"),
        ));

        state
            .dispatch_action(assets_create_adjustment_layer_action(
                AssetsCreateAssetPayload { folder_id: None },
            ))
            .expect("create adjustment layer");
        state
            .dispatch_action(assets_create_solid_color_action(AssetsCreateAssetPayload {
                folder_id: None,
            }))
            .expect("create solid color");
        state
            .dispatch_action(assets_create_folder_action(AssetsCreateFolderPayload {
                parent_folder_id: None,
            }))
            .expect("create first folder");
        let first_folder_id = state
            .asset_library()
            .expect("library")
            .list_folders()
            .expect("list folders")
            .into_iter()
            .find(|folder| folder.name == "文件夹 1")
            .expect("first folder")
            .id;
        state
            .dispatch_action(assets_create_folder_action(AssetsCreateFolderPayload {
                parent_folder_id: Some(first_folder_id.clone()),
            }))
            .expect("create second folder");

        let library = state.asset_library().expect("library");
        let assets = library.list_assets().expect("list assets");
        assert_eq!(assets.len(), 2);
        assert!(assets.iter().any(|asset| asset.kind == AssetKind::AdjustmentLayer));
        assert!(assets.iter().any(|asset| asset.kind == AssetKind::SolidColor));
        let folders = library.list_folders().expect("list folders");
        let folder_names = folders.iter().map(|folder| folder.name.clone()).collect::<Vec<_>>();
        assert_eq!(folder_names, vec!["文件夹 1", "文件夹 2"]);
        assert_eq!(folders[0].parent_id, None);
        assert_eq!(
            folders[1].parent_id.as_deref(),
            Some(first_folder_id.as_str())
        );
        assert!(
            state.status_hint.as_ref().is_some_and(|(message, is_error)| {
                !*is_error
                    && crate::app_ui::localization::chinese_product_message(message)
                        .contains("文件夹 2")
            })
        );

        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_assets_create_actions_place_assets_in_target_folder() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-create-in-folder-library");
        let library = AssetLibrary::open(library_root.clone()).expect("library");
        let folder_id = library.create_folder("Generated", None).expect("create folder");
        state.test_set_asset_library(Some(library));

        state
            .dispatch_action(assets_create_adjustment_layer_action(
                AssetsCreateAssetPayload { folder_id: Some(folder_id.clone()) },
            ))
            .expect("create adjustment in folder");
        state
            .dispatch_action(assets_create_solid_color_action(AssetsCreateAssetPayload {
                folder_id: Some(folder_id.clone()),
            }))
            .expect("create solid in folder");

        let assets = state.asset_library().expect("library").list_assets().expect("list assets");
        assert_eq!(assets.len(), 2);
        assert!(assets
            .iter()
            .all(|asset| asset.folder_id.as_deref() == Some(folder_id.as_str())));
        assert!(assets.iter().any(|asset| asset.kind == AssetKind::AdjustmentLayer));
        assert!(assets.iter().any(|asset| asset.kind == AssetKind::SolidColor));

        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_assets_create_actions_reject_missing_target_folder_without_asset() {
        let mut state = AppState::new();
        let library_root = unique_temp_path("assets-create-missing-folder-library");
        state.test_set_asset_library(Some(
            AssetLibrary::open(library_root.clone()).expect("library"),
        ));

        let err = state
            .dispatch_action(assets_create_solid_color_action(AssetsCreateAssetPayload {
                folder_id: Some("deleted-folder".to_owned()),
            }))
            .expect_err("missing folder should fail");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(state
            .asset_library()
            .expect("library")
            .list_assets()
            .expect("list assets")
            .is_empty());

        remove_temp_path(&library_root);
    }

    #[test]
    fn dispatch_open_project_rejects_empty_path() {
        let mut state = AppState::new();

        let error = state
            .dispatch_action(mondrian_editor_state::Action::OpenProject(PathBuf::new()))
            .expect_err("empty open path is not an executable intent");

        assert_action_not_executed(error, "open_project");
        assert!(state.status_hint.is_none());
    }

    #[test]
    fn dispatch_open_project_reports_missing_file() {
        let mut state = AppState::new();
        let missing = unique_temp_path("missing-project").join("missing.mdp");

        state
            .dispatch_action(mondrian_editor_state::Action::OpenProject(missing))
            .expect("admission must not do filesystem I/O");
        assert!(!state.has_open_project());
        state
            .wait_for_project_open()
            .expect_err("missing archive cannot install a Session");
        assert!(!state.has_open_project());
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error));
    }

    #[test]
    fn dispatch_save_project_as_requires_open_project() {
        let mut state = AppState::new();
        let target = unique_temp_path("save-as-no-project").join("copy.mdp");

        let err = state
            .dispatch_action(mondrian_editor_state::Action::SaveProjectAs(target))
            .expect_err("save as without project should fail");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error));
    }

    #[test]
    fn dispatch_save_project_as_rejects_empty_target_before_project_lookup() {
        let mut state = AppState::new();

        let error = state
            .dispatch_action(mondrian_editor_state::Action::SaveProjectAs(PathBuf::new()))
            .expect_err("empty save target is not an executable intent");

        assert_action_not_executed(error, "save_project_as");
        assert!(state.status_hint.is_none());
    }

    #[test]
    fn dispatch_project_recovery_reports_missing_autosave() {
        let mut state = AppState::new();
        let root = unique_temp_path("recover-missing-autosave");
        let project_file = root.join("cut.mdp");
        let autosave_file = root.join("autosave").join("missing.mdp");

        let err = state
            .dispatch_action(project_recover_from_autosave_action(
                ProjectRecoverFromAutosavePayload {
                    candidate: crate::app::CrashRecoveryCandidate {
                        project_id: mondrian_core::ProjectId::new(),
                        runtime_root: root.clone(),
                        project_file,
                        canonical_target: crate::app::RecoveryCanonicalTargetEvidence::Missing,
                        autosave_file,
                        author_generation: 1,
                        asset_library_revision: 0,
                        document_revision: 1,
                        archive_sha256: "0".repeat(64),
                        saved_at_unix_ms: 0,
                        total_snapshots: 1,
                    },
                },
            ))
            .expect_err("missing autosave should fail");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| *is_error));
        remove_temp_path(&root);
    }

    #[test]
    fn dispatch_save_project_as_writes_copy_and_adds_project_extension() {
        let mut state = AppState::new();
        let root = unique_temp_path("save-as-project");
        let source = root.join("source.mdp");
        state
            .create_new_project_at(source.clone(), "source", 1920, 1080, Rational::new(24, 1))
            .expect("create source project");
        let target_without_extension = root.join("copies").join("copy");
        let expected_target = target_without_extension.with_extension("mdp");

        state
            .dispatch_action(mondrian_editor_state::Action::SaveProjectAs(
                target_without_extension,
            ))
            .expect("save project as");

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while state.current_project_path() != Some(expected_target.as_path()) {
            state.poll_project_persistence();
            assert!(
                std::time::Instant::now() < deadline,
                "Save As completion timed out"
            );
            std::thread::yield_now();
        }
        assert!(expected_target.exists());
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| !*is_error));

        remove_temp_path(&root);
    }

    #[test]
    fn dispatch_project_create_with_settings_creates_project_and_library() {
        let mut state = AppState::new();
        let root = unique_temp_path("create-project-with-settings");
        let target_without_extension = root.join("full-create").join("cut");
        let expected_target = target_without_extension.with_extension("mdp");
        let sequence_settings = SequenceSettings {
            resolution: Resolution { width: 3840, height: 2160 },
            frame_rate: Rational::new(30000, 1001),
            preview: SequencePreviewSettings {
                format: PreviewRenderFormat::ProResProxy,
                ..SequencePreviewSettings::default()
            },
            ..SequenceSettings::default()
        };
        let project_settings =
            ProjectSettings { proxy_enabled: false, ..ProjectSettings::default() };

        state
            .dispatch_action(project_create_with_settings_action(
                ProjectCreateWithSettingsPayload {
                    project_file: target_without_extension,
                    name: "Full Create".into(),
                    sequence_settings: sequence_settings.clone(),
                    color_environment: mondrian_core::ProjectColorEnvironment::default(),
                    project_settings: project_settings.clone(),
                },
            ))
            .expect("create project");

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while state.current_project_path() != Some(expected_target.as_path()) {
            state.poll_project_persistence();
            assert!(
                std::time::Instant::now() < deadline,
                "Save As completion timed out"
            );
            std::thread::yield_now();
        }
        assert!(expected_target.exists());
        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert_eq!(sequence.name, "Full Create");
        assert_eq!(sequence.settings.resolution, sequence_settings.resolution);
        assert_eq!(sequence.settings.frame_rate, sequence_settings.frame_rate);
        assert_eq!(
            sequence.settings.preview.format,
            PreviewRenderFormat::ProResProxy
        );
        assert_eq!(
            sequence.settings.color.program_output.workflow,
            mondrian_timeline::sequence::ColorWorkflow::SceneReferred
        );
        let context = sequence
            .settings
            .root_program_color_context(state.project_color_environment())
            .expect("valid context");
        assert_eq!(
            context.engine(),
            &mondrian_core::ColorEngine::mondrian_standard()
        );
        assert_eq!(
            context.output_transform(),
            &mondrian_core::OutputTransformIntent::mondrian_standard()
        );
        assert!(!state.project_settings().proxy_enabled);
        assert_eq!(state.new_sequence_defaults(), &sequence_settings);
        assert!(state.asset_library().is_some());
        assert!(state.status_hint.as_ref().is_some_and(|(_, is_error)| !*is_error));

        remove_temp_path(&root);
    }

    #[test]
    fn dispatch_project_create_with_settings_rejects_empty_target() {
        let mut state = AppState::new();
        let error = state
            .dispatch_action(project_create_with_settings_action(
                ProjectCreateWithSettingsPayload {
                    project_file: PathBuf::new(),
                    name: "Invalid".into(),
                    sequence_settings: SequenceSettings::default(),
                    color_environment: mondrian_core::ProjectColorEnvironment::default(),
                    project_settings: ProjectSettings::default(),
                },
            ))
            .expect_err("empty project target is not an executable intent");

        assert_action_not_executed(error, "create_project");
        assert!(state.active_sequence().is_none());
    }

    #[test]
    fn updating_new_sequence_defaults_does_not_change_existing_sequence() {
        let mut state = AppState::new();
        let before = Sequence::new("Program");
        let sequence_id = before.id;
        let settings = before.settings.clone();
        state.test_set_sequence(Some(before));
        state
            .update_sequence_identity_and_settings(sequence_id, "Edited Program", settings)
            .expect("rename Sequence");
        assert_eq!(
            state.authoring_history().expect("history").diagnostics().undo_entries,
            1
        );
        let before_revision = state.active_sequence().expect("sequence").revision;
        let before_context = state
            .active_sequence()
            .expect("sequence")
            .settings
            .root_program_color_context(state.project_color_environment())
            .expect("valid context");
        let mut defaults = state.new_sequence_defaults().clone();
        defaults.resolution = Resolution::UHD4K;

        state
            .dispatch_action(project_update_new_sequence_defaults_action(
                ProjectUpdateNewSequenceDefaultsPayload { settings: defaults.clone() },
            ))
            .expect("update new-Sequence defaults");

        assert_eq!(state.new_sequence_defaults(), &defaults);
        assert_eq!(
            state.active_sequence().expect("active sequence").revision,
            before_revision
        );
        assert_eq!(
            state
                .active_sequence()
                .expect("active sequence")
                .settings
                .root_program_color_context(state.project_color_environment())
                .expect("valid context"),
            before_context
        );
        assert_eq!(
            state.authoring_history().expect("history").diagnostics().undo_entries,
            2
        );
        assert_eq!(
            state.authoring_history().expect("history").diagnostics().redo_entries,
            0
        );
    }

    #[test]
    fn unavailable_custom_ocio_does_not_block_structurally_valid_author_edits() {
        let mut state = AppState::new();
        *state.test_project_color_environment_mut() = mondrian_core::ProjectColorEnvironment::new(
            pinned_test_custom_engine("Linear Rec.2020"),
        );
        let mut defaults = state.new_sequence_defaults().clone();
        defaults.resolution = Resolution::UHD4K;

        state
            .dispatch_action(project_update_new_sequence_defaults_action(
                ProjectUpdateNewSequenceDefaultsPayload { settings: defaults.clone() },
            ))
            .expect("author intent remains editable without preparing execution dependencies");

        assert_eq!(state.new_sequence_defaults(), &defaults);
    }

    #[test]
    fn updating_project_color_environment_changes_resolution_without_rewriting_sequence() {
        let mut state = AppState::new();
        let sequence = Sequence::new("Program");
        let sequence_id = sequence.id;
        let original_settings = sequence.settings.clone();
        let original_revision = sequence.revision;
        state.test_set_active_sequence(sequence_id);
        state.test_set_sequence(Some(sequence.clone()));
        state.test_add_sequence(sequence);
        let color_environment =
            mondrian_core::ProjectColorEnvironment::new(mondrian_core::ColorEngine::Aces {
                preset: mondrian_core::AcesConfigPreset::StudioV4Aces2Ocio25,
            });

        state
            .dispatch_action(project_update_color_environment_action(
                ProjectUpdateColorEnvironmentPayload {
                    color_environment: color_environment.clone(),
                },
            ))
            .expect("replace Project color environment");

        let active = state.active_sequence().expect("active sequence");
        assert_eq!(active.settings, original_settings);
        assert_eq!(active.revision, original_revision);
        assert_eq!(state.project_color_environment(), &color_environment);
        assert_eq!(
            active
                .settings
                .root_program_color_context(state.project_color_environment())
                .expect("valid context")
                .engine(),
            color_environment.engine()
        );
        assert_eq!(
            state.authoring_history().expect("history").diagnostics().undo_entries,
            1
        );
    }

    #[test]
    fn project_color_environment_update_rejects_any_invalid_sequence_atomically() {
        let mut state = AppState::new();
        let aces_environment =
            mondrian_core::ProjectColorEnvironment::new(mondrian_core::ColorEngine::Aces {
                preset: mondrian_core::AcesConfigPreset::StudioV4Aces2Ocio25,
            });
        *state.test_project_color_environment_mut() = aces_environment.clone();
        let mut incompatible = Sequence::new("ACEScg Program");
        incompatible.settings.color.working_color_space = WorkingColorSpace::AcesCg;
        state.test_set_active_sequence(incompatible.id);
        state.test_set_sequence(Some(incompatible.clone()));
        state.test_add_sequence(incompatible);

        let error = state
            .dispatch_action(project_update_color_environment_action(
                ProjectUpdateColorEnvironmentPayload {
                    color_environment: mondrian_core::ProjectColorEnvironment::default(),
                },
            ))
            .expect_err("one incompatible Sequence must reject the whole Project change");

        assert!(error.to_string().contains("Mondrian Standard"));
        assert_eq!(state.project_color_environment(), &aces_environment);
        assert_eq!(
            state
                .active_sequence()
                .expect("active sequence")
                .settings
                .color
                .working_color_space,
            WorkingColorSpace::AcesCg
        );
        assert_eq!(
            state.authoring_history().expect("history").diagnostics().undo_entries,
            0
        );
    }

    #[test]
    fn invalid_new_sequence_defaults_are_rejected_atomically() {
        let mut state = AppState::new();
        let sequence = Sequence::new("Program");
        state.test_set_active_sequence(sequence.id);
        state.test_set_sequence(Some(sequence.clone()));
        state.test_add_sequence(sequence);
        let previous = state.new_sequence_defaults().clone();
        let previous_revision = state.active_sequence().expect("sequence").revision;
        let mut invalid = previous.clone();
        invalid.color.working_color_space = WorkingColorSpace::AcesCg;

        let error = state
            .dispatch_action(project_update_new_sequence_defaults_action(
                ProjectUpdateNewSequenceDefaultsPayload { settings: invalid },
            ))
            .expect_err("settings incompatible with the Project engine must not replace defaults");

        let message = error.to_string();
        assert!(message.contains("Mondrian Standard"));
        assert!(message.contains("not 'ACEScg'"));
        assert_eq!(state.new_sequence_defaults(), &previous);
        assert_eq!(
            state.active_sequence().expect("sequence").revision,
            previous_revision
        );
    }

    #[test]
    fn new_sequence_uses_updated_defaults_without_rewriting_existing_sequence() {
        let mut state = AppState::new();
        let sequence = Sequence::new("Existing");
        let existing_settings = sequence.settings.clone();
        state.test_set_active_sequence(sequence.id);
        state.test_set_sequence(Some(sequence.clone()));
        state.test_add_sequence(sequence);
        *state.test_project_color_environment_mut() =
            mondrian_core::ProjectColorEnvironment::new(mondrian_core::ColorEngine::Aces {
                preset: mondrian_core::AcesConfigPreset::StudioV4Aces2Ocio25,
            });
        let mut defaults = state.new_sequence_defaults().clone();
        defaults.resolution = Resolution::UHD4K;
        defaults.color.working_color_space = WorkingColorSpace::AcesCg;
        state
            .dispatch_action(project_update_new_sequence_defaults_action(
                ProjectUpdateNewSequenceDefaultsPayload { settings: defaults.clone() },
            ))
            .expect("update defaults");
        assert_eq!(state.sequences()[0].settings, existing_settings);
        state.new_sequence("Created From Defaults").expect("new sequence");
        assert_eq!(
            state.active_sequence().expect("new active sequence").settings,
            defaults
        );
    }

    #[test]
    fn dispatch_select_clip_resolves_selection_from_clip_id() {
        let (mut state, track_id, clip_id) = state_with_two_video_tracks();
        state.selection.selected_track_ids = vec![track_id];
        state.selection.selected_mask = Some((MaskId::new(), clip_id, track_id));

        state
            .dispatch_action(mondrian_editor_state::Action::Select(
                mondrian_editor_state::action::SelectionTarget::Clip(clip_id),
            ))
            .expect("select clip");

        assert_eq!(
            state.selection.selected_clips,
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }]
        );
        assert!(state.selection.selected_track_ids.is_empty());
        assert!(state.selection.selected_mask.is_none());
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_select_track_records_track_selection_and_clears_nested_selection() {
        let (mut state, track_id, clip_id) = state_with_two_video_tracks();
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }];
        state.selection.selected_mask = Some((MaskId::new(), clip_id, track_id));
        let property = opacity_property_selection(&state, clip_id);
        let keyframe = opacity_keyframe_selection(
            &state,
            clip_id,
            tt(10, state.active_sequence().expect("sequence").time_base()),
        );
        state.animation_selection.active_property = Some(property);
        state.animation_selection.selected_keyframes.insert(keyframe);

        state
            .dispatch_action(mondrian_editor_state::Action::Select(
                mondrian_editor_state::action::SelectionTarget::Track(track_id),
            ))
            .expect("select track");

        assert_eq!(state.selection.selected_track_ids, vec![track_id]);
        assert!(state.selection.selected_clips.is_empty());
        assert!(state.selection.selected_mask.is_none());
        assert!(state.animation_selection.active_property.is_none());
        assert!(state.animation_selection.selected_keyframes.is_empty());
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_select_track_rejects_unknown_track_id() {
        let (mut state, _, _) = state_with_two_video_tracks();
        let missing_track_id = TrackId::new();

        let err = state
            .dispatch_action(mondrian_editor_state::Action::Select(
                mondrian_editor_state::action::SelectionTarget::Track(missing_track_id),
            ))
            .expect_err("missing track should be rejected");

        assert!(
            matches!(err, MondrianError::TrackNotFound { track_id } if track_id == missing_track_id.to_string())
        );
    }

    #[test]
    fn dispatch_select_all_tracks_selects_video_and_audio_tracks() {
        let (mut state, video_track_id, clip_id) = state_with_two_video_tracks();
        let sequence = state.active_sequence_mut_uncommitted().expect("sequence");
        sequence.add_audio_track();
        let expected_track_ids = sequence
            .video_tracks
            .iter()
            .map(|track| track.id)
            .chain(sequence.audio_tracks.iter().map(|track| track.id))
            .collect::<Vec<_>>();
        state.selection.selected_clips = vec![SelectedClipRef {
            track_id: video_track_id,
            is_video_track: true,
            clip_id,
        }];
        state.selection.selected_mask = Some((MaskId::new(), clip_id, video_track_id));

        state
            .dispatch_action(mondrian_editor_state::Action::Select(
                mondrian_editor_state::action::SelectionTarget::AllTracks,
            ))
            .expect("select all tracks");

        assert_eq!(state.selection.selected_track_ids, expected_track_ids);
        assert!(state.selection.selected_clips.is_empty());
        assert!(state.selection.selected_mask.is_none());
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_select_all_selects_video_and_audio_clips() {
        let (mut state, video_track_id, video_clip_id) = state_with_two_video_tracks();
        let sequence = state.active_sequence_mut_uncommitted().expect("sequence");
        let audio_track_id = sequence.add_audio_track();
        let tb = sequence.time_base();
        let audio_clip = Clip::new(AssetId::new(), tt(30, tb), tt(10, tb)).expect("valid clip");
        let audio_clip_id = audio_clip.id;
        sequence
            .audio_track_mut(audio_track_id)
            .expect("audio track")
            .add_clip(audio_clip)
            .expect("add audio");
        state.selection.selected_track_ids = vec![video_track_id, audio_track_id];
        state.selection.selected_mask = Some((MaskId::new(), video_clip_id, video_track_id));
        state.animation_selection.active_property =
            Some(opacity_property_selection(&state, video_clip_id));

        state
            .dispatch_action(mondrian_editor_state::Action::SelectAll)
            .expect("select all");

        assert_eq!(
            state.selection.selected_clips,
            vec![
                SelectedClipRef {
                    track_id: video_track_id,
                    is_video_track: true,
                    clip_id: video_clip_id,
                },
                SelectedClipRef {
                    track_id: audio_track_id,
                    is_video_track: false,
                    clip_id: audio_clip_id,
                },
            ]
        );
        assert!(state.selection.selected_track_ids.is_empty());
        assert!(state.selection.selected_mask.is_none());
        assert!(state.animation_selection.active_property.is_none());
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_deselect_all_clears_app_selection_scopes() {
        let (mut state, track_id, clip_id) = state_with_two_video_tracks();
        state.selection.selected_track_ids = vec![track_id];
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }];
        state.selection.selected_mask = Some((MaskId::new(), clip_id, track_id));
        let property = opacity_property_selection(&state, clip_id);
        let keyframe = opacity_keyframe_selection(
            &state,
            clip_id,
            tt(10, state.active_sequence().expect("sequence").time_base()),
        );
        state.animation_selection.active_property = Some(property);
        state.animation_selection.selected_keyframes.insert(keyframe);

        state
            .dispatch_action(mondrian_editor_state::Action::DeselectAll)
            .expect("deselect all");

        assert!(state.selection.selected_track_ids.is_empty());
        assert!(state.selection.selected_clips.is_empty());
        assert!(state.selection.selected_mask.is_none());
        assert!(state.animation_selection.active_property.is_none());
        assert!(state.animation_selection.selected_keyframes.is_empty());
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_delete_selection_removes_selected_clip() {
        let (mut state, track_id, clip_id) = state_with_two_video_tracks();
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }];
        state.selection.selected_mask = Some((MaskId::new(), clip_id, track_id));
        state.animation_selection.active_property =
            Some(opacity_property_selection(&state, clip_id));

        state
            .dispatch_action(mondrian_editor_state::Action::DeleteSelection)
            .expect("delete selection");

        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert!(sequence.video_tracks[0].clips.is_empty());
        assert!(state.selection.selected_clips.is_empty());
        assert!(state.selection.selected_mask.is_none());
        assert!(state.animation_selection.active_property.is_none());
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_ripple_delete_selection_closes_gap_after_selected_clip() {
        let (mut state, track_id, clip_id) = state_with_two_video_tracks();
        let tb = state.active_sequence().expect("sequence").time_base();
        let trailing = Clip::new(AssetId::new(), tt(40, tb), tt(12, tb)).expect("valid clip");
        let trailing_id = trailing.id;
        state
            .active_sequence_mut_uncommitted()
            .expect("sequence")
            .video_track_mut(track_id)
            .expect("track")
            .add_clip(trailing)
            .expect("add trailing clip");
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }];

        state
            .dispatch_action(mondrian_editor_state::Action::RippleDeleteSelection)
            .expect("ripple delete selection");

        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        let track = sequence.video_tracks.iter().find(|track| track.id == track_id).expect("track");
        assert_eq!(track.clips.len(), 1);
        assert_eq!(track.clips[0].id, trailing_id);
        assert_eq!(track.clips[0].position, tt(20, tb));
        assert!(state.selection.selected_clips.is_empty());
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_mark_in_out_actions_update_active_sequence_bounds() {
        let (mut state, _, _) = state_with_two_video_tracks();
        state.seek(42).expect("seek");
        state
            .dispatch_action(mondrian_editor_state::Action::MarkInAtPlayhead)
            .expect("mark in");
        state.seek(16).expect("seek");
        state
            .dispatch_action(mondrian_editor_state::Action::MarkOutAtPlayhead)
            .expect("mark out");

        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        assert_eq!(sequence.in_point, Some(tt(42, tb)));
        assert_eq!(sequence.out_point, Some(tt(42, tb)));
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_timeline_ui_sets_explicit_in_out_points() {
        let (mut state, _, _) = state_with_two_video_tracks();
        let time_base = state.active_sequence().expect("sequence").time_base();
        state
            .dispatch_action(timeline_set_in_out_point_action(
                TimelineSetInOutPointPayload {
                    point: TimelineInOutPointKind::In,
                    position: FramePosition::new(32, time_base),
                },
            ))
            .expect("set in point");
        state
            .dispatch_action(timeline_set_in_out_point_action(
                TimelineSetInOutPointPayload {
                    point: TimelineInOutPointKind::Out,
                    position: FramePosition::new(16, time_base),
                },
            ))
            .expect("set out point");

        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        assert_eq!(sequence.in_point, Some(tt(32, tb)));
        assert_eq!(sequence.out_point, Some(tt(32, tb)));
    }

    #[test]
    fn dispatch_timeline_ui_clears_in_out_points() {
        let (mut state, _, _) = state_with_two_video_tracks();
        {
            let sequence = state.active_sequence_mut_uncommitted().expect("sequence");
            let tb = sequence.time_base();
            sequence.mark_in(tt(12, tb));
            sequence.mark_out(tt(48, tb));
        }

        state
            .dispatch_action(timeline_clear_in_out_points_action())
            .expect("clear in/out");

        let sequence = state.active_sequence().expect("sequence");
        assert_eq!(sequence.in_point, None);
        assert_eq!(sequence.out_point, None);
    }

    #[test]
    fn dispatch_delete_selection_preserves_locked_track() {
        let (mut state, track_id, clip_id) = state_with_two_video_tracks();
        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].is_locked = true;
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }];

        let err = state
            .dispatch_action(mondrian_editor_state::Action::DeleteSelection)
            .expect_err("locked track should reject delete");

        assert!(matches!(err, MondrianError::TrackLocked { .. }));
        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert_eq!(sequence.video_tracks[0].clips.len(), 1);
        assert_eq!(
            state.selection.selected_clips,
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }]
        );
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_delete_selection_removes_linked_audio_clip() {
        let mut state = AppState::new();
        let mut sequence = Sequence::new("linked edit");
        let audio_track_id = sequence.add_audio_track();
        let tb = sequence.time_base();
        let video_track_id = sequence.video_tracks[0].id;

        let mut video_clip = Clip::new(AssetId::new(), tt(10, tb), tt(20, tb)).expect("valid clip");
        let mut audio_clip = Clip::new(AssetId::new(), tt(10, tb), tt(20, tb)).expect("valid clip");
        let video_clip_id = video_clip.id;
        let link_group = ClipLinkGroupId::new();
        video_clip.link_group = Some(link_group);
        audio_clip.link_group = Some(link_group);

        sequence.video_tracks[0].add_clip(video_clip).expect("add video");
        sequence
            .audio_track_mut(audio_track_id)
            .expect("audio track")
            .add_clip(audio_clip)
            .expect("add audio");
        state.test_set_sequence(Some(sequence));
        state.selection.selected_clips = vec![SelectedClipRef {
            track_id: video_track_id,
            is_video_track: true,
            clip_id: video_clip_id,
        }];

        state
            .dispatch_action(mondrian_editor_state::Action::DeleteSelection)
            .expect("delete linked selection");

        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert!(sequence.video_tracks[0].clips.is_empty());
        assert!(sequence.audio_tracks[0].clips.is_empty());
        assert!(state.selection.selected_clips.is_empty());
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_delete_selection_removes_selected_track() {
        let (mut state, track_id, _clip_id) = state_with_two_video_tracks();
        state.selection.selected_track_ids = vec![track_id];

        state
            .dispatch_action(mondrian_editor_state::Action::DeleteSelection)
            .expect("delete selected track");

        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert!(!sequence.video_tracks.iter().any(|track| track.id == track_id));
        assert!(state.selection.selected_track_ids.is_empty());
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_delete_selection_removes_multiple_tracks_with_one_undo_snapshot() {
        let mut state = AppState::new();
        let mut sequence = Sequence::new("multi track edit");
        sequence.add_video_track();
        sequence.add_audio_track();
        let video_count = sequence.video_tracks.len();
        let audio_count = sequence.audio_tracks.len();
        let video_track_id = sequence.video_tracks[1].id;
        let audio_track_id = sequence.audio_tracks[1].id;
        state.test_set_sequence(Some(sequence));
        state.selection.selected_track_ids = vec![video_track_id, audio_track_id];

        state
            .dispatch_action(mondrian_editor_state::Action::DeleteSelection)
            .expect("delete selected tracks");

        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert_eq!(sequence.video_tracks.len(), video_count - 1);
        assert_eq!(sequence.audio_tracks.len(), audio_count - 1);
        assert!(!sequence.video_tracks.iter().any(|track| track.id == video_track_id));
        assert!(!sequence.audio_tracks.iter().any(|track| track.id == audio_track_id));
        assert!(state.selection.selected_track_ids.is_empty());

        assert!(state.undo_timeline().expect("undo track delete"));
        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert_eq!(sequence.video_tracks.len(), video_count);
        assert_eq!(sequence.audio_tracks.len(), audio_count);
        assert!(sequence.video_tracks.iter().any(|track| track.id == video_track_id));
        assert!(sequence.audio_tracks.iter().any(|track| track.id == audio_track_id));
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_delete_selection_rejects_removing_last_track_without_partial_mutation() {
        let mut state = AppState::new();
        let sequence = Sequence::new("single track edit");
        let track_ids = sequence.video_tracks.iter().map(|track| track.id).collect::<Vec<_>>();
        state.test_set_sequence(Some(sequence));
        state.selection.selected_track_ids = track_ids.clone();

        let err = state
            .dispatch_action(mondrian_editor_state::Action::DeleteSelection)
            .expect_err("deleting all video tracks should be rejected");

        assert!(matches!(
            err,
            MondrianError::WorkflowStepFailed { step_id, .. } if step_id == "remove_tracks"
        ));
        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert_eq!(sequence.video_tracks.len(), track_ids.len());
        assert_eq!(state.selection.selected_track_ids, track_ids);
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_delete_selection_rejects_stale_selected_track() {
        let (mut state, _, _) = state_with_two_video_tracks();
        let missing_track_id = TrackId::new();
        state.selection.selected_track_ids = vec![missing_track_id];

        let err = state
            .dispatch_action(mondrian_editor_state::Action::DeleteSelection)
            .expect_err("stale selected track should be rejected");

        assert!(
            matches!(err, MondrianError::TrackNotFound { track_id } if track_id == missing_track_id.to_string())
        );
        assert_eq!(state.selection.selected_track_ids, vec![missing_track_id]);
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_timeline_selection_actions_reject_missing_selection() {
        let actions = [
            (
                mondrian_editor_state::Action::DeleteSelection,
                "delete_selection",
            ),
            (
                mondrian_editor_state::Action::RippleDeleteSelection,
                "delete_selection",
            ),
            (
                timeline_trim_selected_clips_to_playhead_action(TimelineTrimPayloadEdge::In),
                "timeline_edit_selection",
            ),
            (
                timeline_roll_selected_cut_to_playhead_action(),
                "timeline_edit_selection",
            ),
            (
                timeline_set_selected_clips_enabled_action(false),
                "timeline_edit_selection",
            ),
        ];

        for (action, expected_action) in actions {
            let mut state = AppState::new();
            state.test_set_sequence(Some(Sequence::new("empty selection")));
            let error = state
                .dispatch_action(action)
                .expect_err("selection command requires a concrete target");
            assert_action_not_executed(error, expected_action);
            assert!(!state.can_undo_action());
        }
    }

    #[test]
    fn dispatch_split_clip_at_playhead_splits_intersecting_clip() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        state.seek(20).expect("seek");

        state
            .dispatch_action(mondrian_editor_state::Action::SplitClipAtPlayhead)
            .expect("split at playhead");

        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        let clips = &sequence.video_tracks[0].clips;
        assert_eq!(clips.len(), 2);
        assert_eq!(clips[0].id, clip_id);
        assert_eq!(clips[0].position, tt(10, tb));
        assert_eq!(clips[0].duration, tt(10, tb));
        assert_eq!(clips[1].position, tt(20, tb));
        assert_eq!(clips[1].duration, tt(10, tb));
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_split_clip_at_playhead_rejects_clip_boundary() {
        let (mut state, _, _) = state_with_two_video_tracks();
        state.seek(10).expect("seek");

        let error = state
            .dispatch_action(mondrian_editor_state::Action::SplitClipAtPlayhead)
            .expect_err("clip boundary has no splittable target");

        assert_action_not_executed(error, "split_clip_at_playhead");
        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert_eq!(sequence.video_tracks[0].clips.len(), 1);
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_nudge_clip_moves_with_undo_snapshot() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();

        state
            .dispatch_action(mondrian_editor_state::Action::NudgeClip { clip_id, delta_frames: 5 })
            .expect("nudge clip");

        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        assert_eq!(sequence.video_tracks[0].clips[0].position, tt(15, tb));
        assert!(state.can_undo_action());

        assert!(state.undo_timeline().expect("undo nudge"));
        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        assert_eq!(sequence.video_tracks[0].clips[0].position, tt(10, tb));
    }

    #[test]
    fn dispatch_nudge_clip_rejects_zero_delta() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();

        let error = state
            .dispatch_action(mondrian_editor_state::Action::NudgeClip { clip_id, delta_frames: 0 })
            .expect_err("zero delta is not an executable nudge");

        assert_action_not_executed(error, "nudge_clip");
        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        assert_eq!(sequence.video_tracks[0].clips[0].position, tt(10, tb));
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_move_clip_to_track_updates_selection_location() {
        let (mut state, source_track_id, clip_id) = state_with_two_video_tracks();
        let target_track_id = state.active_sequence().expect("sequence").video_tracks[1].id;
        let tb = state.active_sequence().expect("sequence").time_base();
        state.selection.selected_clips = vec![SelectedClipRef {
            track_id: source_track_id,
            is_video_track: true,
            clip_id,
        }];

        state
            .dispatch_action(mondrian_editor_state::Action::MoveClipToTrack {
                clip_id,
                target_track: target_track_id,
                position: FramePosition::new(42, tb),
            })
            .expect("move clip to track");

        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        assert!(sequence.video_tracks[0].clips.is_empty());
        assert_eq!(sequence.video_tracks[1].clips[0].id, clip_id);
        assert_eq!(sequence.video_tracks[1].clips[0].position, tt(42, tb));
        assert_eq!(
            state.selection.selected_clips,
            vec![SelectedClipRef {
                track_id: target_track_id,
                is_video_track: true,
                clip_id,
            }]
        );
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_move_clip_to_track_refreshes_linked_selection_location() {
        let (mut state, source_video_track_id, video_clip_id) = state_with_two_video_tracks();
        let sequence = state.active_sequence_mut_uncommitted().expect("sequence");
        let target_video_track_id = sequence.video_tracks[1].id;
        let source_audio_track_id = sequence.audio_tracks[0].id;
        sequence.add_audio_track();
        let tb = sequence.time_base();

        let audio_clip = Clip::new(AssetId::new(), tt(10, tb), tt(20, tb)).expect("valid clip");
        let audio_clip_id = audio_clip.id;
        sequence
            .add_media_audio_clip(
                source_audio_track_id,
                audio_clip,
                AudioSourceComponentId::primary(),
            )
            .expect("add audio");
        let link_group = ClipLinkGroupId::new();
        sequence.video_tracks[0].clips[0].link_group = Some(link_group);
        sequence.audio_tracks[0].clips[0].link_group = Some(link_group);
        state.selection.selected_clips = vec![
            SelectedClipRef {
                track_id: source_video_track_id,
                is_video_track: true,
                clip_id: video_clip_id,
            },
            SelectedClipRef {
                track_id: source_audio_track_id,
                is_video_track: false,
                clip_id: audio_clip_id,
            },
        ];

        state
            .dispatch_action(mondrian_editor_state::Action::MoveClipToTrack {
                clip_id: video_clip_id,
                target_track: target_video_track_id,
                position: FramePosition::new(24, tb),
            })
            .expect("move linked clip to track");

        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert!(!sequence.audio_tracks[0].clips.iter().any(|clip| clip.id == audio_clip_id));
        let target_audio_track_id = sequence
            .audio_tracks
            .iter()
            .find(|track| track.clips.iter().any(|clip| clip.id == audio_clip_id))
            .map(|track| track.id)
            .expect("linked audio should move to an audio track");
        assert_eq!(
            state.selection.selected_clips,
            vec![
                SelectedClipRef {
                    track_id: target_video_track_id,
                    is_video_track: true,
                    clip_id: video_clip_id,
                },
                SelectedClipRef {
                    track_id: target_audio_track_id,
                    is_video_track: false,
                    clip_id: audio_clip_id,
                },
            ]
        );
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_inspector_ui_sets_clip_enabled_state() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();

        state
            .dispatch_action(clip_set_enabled_action(ClipSetEnabledPayload {
                clip_id,
                enabled: false,
            }))
            .expect("dispatch enabled");

        let clip = &state.active_sequence().expect("sequence").video_tracks[0].clips[0];
        assert!(clip.is_disabled);
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_inspector_ui_sets_clip_opacity() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let opacity = opacity_parameter_address(&state, clip_id);

        state
            .dispatch_action(clip_parameter_action(
                clip_id,
                opacity,
                PropertyValue::Float(0.42),
            ))
            .expect("dispatch opacity");

        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        let clip = &sequence.video_tracks[0].clips[0];
        assert!((clip.transform.evaluate_opacity(sequence.playhead) - 0.42).abs() < 1.0e-6);
        assert!(state.can_undo_action());
    }

    #[test]
    fn clip_value_write_updates_authoritative_key_without_hidden_static_write() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let playhead = state.active_sequence().expect("sequence").playhead;
        let keyframe =
            mondrian_core::automation::Keyframe::linear(playhead, PropertyValue::Float(0.25));
        let keyframe_id = keyframe.id;
        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].clips[0]
            .apply_property_mutation(PropertyMutation::SetKeyframe {
                path: Transform2D::OPACITY_PATH.to_owned(),
                keyframe,
            })
            .expect("seed opacity key");
        let opacity = opacity_parameter_address(&state, clip_id);

        state
            .dispatch_action(clip_parameter_action(
                clip_id,
                opacity,
                PropertyValue::Float(0.42),
            ))
            .expect("write animated opacity");

        let property = state.active_sequence().expect("sequence").video_tracks[0].clips[0]
            .transform
            .to_property_bag()
            .property(Transform2D::OPACITY_PATH)
            .cloned()
            .expect("opacity property");
        let edited = property.keyframe_by_id(keyframe_id).expect("same key identity");
        assert_eq!(edited.value, PropertyValue::Float(0.42));
        assert_eq!(property.static_value(), &PropertyValue::Float(1.0));
    }

    #[test]
    fn clip_parameter_batch_rejects_stale_member_without_partial_commit() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let position = clip_parameter_address(&state, clip_id, Transform2D::POSITION_PATH);
        let stale = AnimationParameterAddress {
            animation_track_id: mondrian_core::AnimationTrackId::new(),
            parameter_id: mondrian_core::ParameterId::new_static("transform.opacity"),
        };
        let before = state.active_sequence().expect("sequence").clone();

        let error = state
            .dispatch_action(clip_write_parameter_values_action(
                ClipWriteParameterValuesPayload {
                    clip_id,
                    writes: vec![
                        ParameterValueWrite::Value {
                            parameter: position,
                            value: PropertyValue::Vec2(glam::Vec2::new(20.0, 10.0)),
                        },
                        ParameterValueWrite::Value {
                            parameter: stale,
                            value: PropertyValue::Float(0.5),
                        },
                    ],
                },
            ))
            .expect_err("stale batch member must fail closed");

        assert!(matches!(error, MondrianError::WorkflowStepFailed { .. }));
        assert_eq!(state.active_sequence().expect("sequence"), &before);
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_audio_component_source_selection_is_validated_and_undoable() {
        let (root, mut state, track_id, clip_id, edit_id, alternate_component) =
            state_with_audio_asset();
        let generation_before = state.project_author_generation();

        state
            .dispatch_action(audio_component_action(
                track_id,
                clip_id,
                edit_id,
                AudioComponentMutation::SetSource {
                    value: AudioComponentSource::Media { component_id: alternate_component },
                },
            ))
            .expect("select alternate Component");

        assert_eq!(
            state.active_sequence().expect("sequence").audio_tracks[0].clips[0].audio_components[0]
                .source,
            AudioComponentSource::Media { component_id: alternate_component }
        );
        assert_eq!(state.project_author_generation(), generation_before + 1);
        assert!(state.can_undo_action());
        assert!(state.undo_timeline().expect("undo source selection"));
        assert_eq!(
            state.active_sequence().expect("sequence").audio_tracks[0].clips[0].audio_components[0]
                .source,
            AudioComponentSource::Media { component_id: AudioSourceComponentId::primary() }
        );
        assert!(state.redo_timeline().expect("redo source selection"));
        assert_eq!(
            state.active_sequence().expect("sequence").audio_tracks[0].clips[0].audio_components[0]
                .source,
            AudioComponentSource::Media { component_id: alternate_component }
        );
        drop(state);
        remove_temp_path(&root);
    }

    #[test]
    fn dispatch_audio_component_source_rejects_locked_track_without_history() {
        let (root, mut state, track_id, clip_id, edit_id, alternate_component) =
            state_with_audio_asset();
        let mut locked = state.active_sequence().expect("sequence").clone();
        locked.audio_tracks[0].is_locked = true;
        state.test_set_sequence(Some(locked));
        let generation_before = state.project_author_generation();
        let history_before = state
            .authoring_history()
            .and_then(|history| history.undo_description())
            .map(str::to_owned);

        let error = state
            .dispatch_action(audio_component_action(
                track_id,
                clip_id,
                edit_id,
                AudioComponentMutation::SetSource {
                    value: AudioComponentSource::Media { component_id: alternate_component },
                },
            ))
            .expect_err("locked Track must reject source selection");

        assert!(matches!(error, MondrianError::TrackLocked { .. }));
        assert_eq!(state.project_author_generation(), generation_before);
        assert_eq!(
            state.authoring_history().and_then(|history| history.undo_description()),
            history_before.as_deref()
        );
        assert_eq!(
            state.active_sequence().expect("sequence").audio_tracks[0].clips[0].audio_components[0]
                .source,
            AudioComponentSource::Media { component_id: AudioSourceComponentId::primary() }
        );
        drop(state);
        remove_temp_path(&root);
    }

    #[test]
    fn dispatch_audio_component_same_source_is_a_noop_without_catalog_evidence() {
        let mut state = AppState::new();
        let mut sequence = Sequence::new("audio source no-op");
        let track_id = sequence.audio_tracks[0].id;
        let clip = Clip::new(
            AssetId::new(),
            TimelineTime::ZERO,
            tt(25, sequence.time_base()),
        )
        .expect("audio Clip");
        let clip_id = clip.id;
        sequence
            .add_media_audio_clip(track_id, clip, AudioSourceComponentId::primary())
            .expect("add audio Clip");
        let edit_id = sequence.audio_tracks[0].clips[0].audio_components[0].id;
        state.test_set_sequence(Some(sequence));
        let generation_before = state.project_author_generation();

        let error = state
            .dispatch_action(audio_component_action(
                track_id,
                clip_id,
                edit_id,
                AudioComponentMutation::SetSource {
                    value: AudioComponentSource::Media {
                        component_id: AudioSourceComponentId::primary(),
                    },
                },
            ))
            .expect_err("same source must not report execution");

        assert!(matches!(error, MondrianError::ActionNotExecuted { .. }));
        assert_eq!(state.project_author_generation(), generation_before);
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_audio_component_source_rejects_unknown_component_without_mutation() {
        let (root, mut state, track_id, clip_id, edit_id, _) = state_with_audio_asset();
        let before = serde_json::to_vec(state.active_sequence().expect("sequence"))
            .expect("serialize before Sequence");

        let error = state
            .dispatch_action(audio_component_action(
                track_id,
                clip_id,
                edit_id,
                AudioComponentMutation::SetSource {
                    value: AudioComponentSource::Media {
                        component_id: AudioSourceComponentId::new(),
                    },
                },
            ))
            .expect_err("unknown Component must fail closed");

        assert!(matches!(
            error,
            MondrianError::WorkflowStepFailed { step_id, .. }
                if step_id == "audio_edit_component"
        ));
        assert_eq!(
            serde_json::to_vec(state.active_sequence().expect("sequence"))
                .expect("serialize after Sequence"),
            before
        );
        assert!(!state.can_undo_action());
        drop(state);
        remove_temp_path(&root);
    }

    #[test]
    fn dispatch_inspector_audio_component_fields_are_typed_validated_and_undoable() {
        let (root, mut state, track_id, clip_id, edit_id, _) = state_with_audio_asset();
        let fade_in = AudioFade {
            duration: TimelineTime::new(1, 4).expect("fade in duration"),
            curve: AudioFadeCurve::EqualPower,
        };
        let fade_out = AudioFade {
            duration: TimelineTime::new(1, 8).expect("fade out duration"),
            curve: AudioFadeCurve::ConstantGain,
        };
        let matrix = mondrian_core::AudioChannelMixMatrix::new(
            mondrian_core::AudioChannelLayout::Stereo,
            mondrian_core::AudioChannelLayout::Stereo,
            [
                mondrian_core::AudioChannelMixEntry::new(0, 1, 1.0).expect("right from left"),
                mondrian_core::AudioChannelMixEntry::new(1, 0, 1.0).expect("left from right"),
            ],
        )
        .expect("stereo swap");
        for mutation in [
            AudioComponentMutation::SetEnabled { value: false },
            AudioComponentMutation::SetVolumeDb { value: -7.5 },
            AudioComponentMutation::SetPan { value: 0.25 },
            AudioComponentMutation::SetFadeIn { value: Some(fade_in) },
            AudioComponentMutation::SetFadeOut { value: Some(fade_out) },
            AudioComponentMutation::SetChannelMapping {
                value: mondrian_timeline::audio::AudioComponentChannelMapping::Explicit(
                    matrix.clone(),
                ),
            },
        ] {
            state
                .dispatch_action(audio_component_action(track_id, clip_id, edit_id, mutation))
                .expect("valid typed audio Component mutation");
        }

        let edit = &state.active_sequence().expect("sequence").audio_tracks[0].clips[0]
            .audio_components[0];
        assert!(!edit.enabled);
        assert_eq!(edit.volume_db, -7.5);
        assert_eq!(edit.pan, 0.25);
        assert_eq!(edit.fades.fade_in, Some(fade_in));
        assert_eq!(edit.fades.fade_out, Some(fade_out));
        assert_eq!(
            edit.channel_mapping,
            mondrian_timeline::audio::AudioComponentChannelMapping::Explicit(matrix.clone())
        );
        assert!(state.can_undo_action());

        state
            .dispatch_action(audio_component_action(
                track_id,
                clip_id,
                edit_id,
                AudioComponentMutation::SetExplicitChannelMixGain {
                    expected_source_layout: mondrian_core::AudioChannelLayout::Stereo,
                    expected_destination_layout: mondrian_core::AudioChannelLayout::Stereo,
                    source_channel: 0,
                    destination_channel: 1,
                    gain: 0.5,
                },
            ))
            .expect("guarded coefficient edit");
        let edit = &state.active_sequence().expect("sequence").audio_tracks[0].clips[0]
            .audio_components[0];
        let mondrian_timeline::audio::AudioComponentChannelMapping::Explicit(updated) =
            &edit.channel_mapping
        else {
            panic!("expected explicit matrix");
        };
        assert_eq!(updated.entries()[1].gain().get(), 0.5);

        assert!(state.undo_timeline().expect("undo coefficient"));
        assert_eq!(
            state.active_sequence().expect("sequence").audio_tracks[0].clips[0].audio_components[0]
                .channel_mapping,
            mondrian_timeline::audio::AudioComponentChannelMapping::Explicit(matrix)
        );
        assert!(state.undo_timeline().expect("undo explicit matrix"));
        assert_eq!(
            state.active_sequence().expect("sequence").audio_tracks[0].clips[0].audio_components[0]
                .channel_mapping,
            mondrian_timeline::audio::AudioComponentChannelMapping::Standard
        );
        assert!(state.undo_timeline().expect("undo fade out"));
        let edit = &state.active_sequence().expect("sequence").audio_tracks[0].clips[0]
            .audio_components[0];
        assert_eq!(edit.fades.fade_in, Some(fade_in));
        assert_eq!(edit.fades.fade_out, None);
        drop(state);
        remove_temp_path(&root);
    }

    #[test]
    fn dispatch_audio_component_noop_is_not_reported_as_executed() {
        let (root, mut state, track_id, clip_id, edit_id, _) = state_with_audio_asset();
        let error = state
            .dispatch_action(audio_component_action(
                track_id,
                clip_id,
                edit_id,
                AudioComponentMutation::SetVolumeDb { value: 0.0 },
            ))
            .expect_err("no-op audio mutation must not report success");

        assert!(matches!(error, MondrianError::ActionNotExecuted { .. }));
        assert!(!state.can_undo_action());
        drop(state);
        remove_temp_path(&root);
    }

    #[test]
    fn dispatch_inspector_audio_component_rejects_invalid_fade_atomically() {
        let (root, mut state, track_id, clip_id, edit_id, _) = state_with_audio_asset();
        let before = serde_json::to_vec(state.active_sequence().expect("sequence"))
            .expect("serialize before Sequence");
        let before_revision = state.active_sequence().expect("sequence").revision;

        let error = state
            .dispatch_action(audio_component_action(
                track_id,
                clip_id,
                edit_id,
                AudioComponentMutation::SetFadeIn {
                    value: Some(AudioFade {
                        duration: TimelineTime::new(100, 1).expect("oversized fade"),
                        curve: AudioFadeCurve::EqualPower,
                    }),
                },
            ))
            .expect_err("fade beyond Clip must fail closed");

        assert!(matches!(
            error,
            MondrianError::WorkflowStepFailed { step_id, .. }
                if step_id == "audio_edit_component"
        ));
        assert_eq!(
            serde_json::to_vec(state.active_sequence().expect("sequence"))
                .expect("serialize after Sequence"),
            before
        );
        assert_eq!(
            state.active_sequence().expect("sequence").revision,
            before_revision
        );
        assert!(!state.can_undo_action());
        drop(state);
        remove_temp_path(&root);
    }

    #[test]
    fn clip_audio_component_fields_survive_save_and_reopen() {
        let (root, mut state, track_id, clip_id, edit_id, _) = state_with_audio_asset();
        let project_file = state
            .authoring
            .as_ref()
            .expect("authoring Session")
            .project_file()
            .to_path_buf();
        let runtime_root = state
            .authoring
            .as_ref()
            .expect("authoring Session")
            .runtime_root()
            .to_path_buf();
        let fade = AudioFade {
            duration: TimelineTime::new(1, 4).expect("fade duration"),
            curve: AudioFadeCurve::EqualPower,
        };
        for mutation in [
            AudioComponentMutation::SetVolumeDb { value: -3.0 },
            AudioComponentMutation::SetPan { value: -0.5 },
            AudioComponentMutation::SetFadeIn { value: Some(fade) },
        ] {
            state
                .dispatch_action(audio_component_action(track_id, clip_id, edit_id, mutation))
                .expect("author audio field");
        }
        state.save_project_file().expect("save project");
        drop(state);

        let mut reopened = AppState::new();
        reopened.open_project_file(project_file).expect("reopen project");
        let edit = reopened
            .active_sequence()
            .expect("reopened sequence")
            .audio_tracks
            .iter()
            .flat_map(|track| &track.clips)
            .find(|clip| clip.id == clip_id)
            .and_then(|clip| clip.audio_components.iter().find(|edit| edit.id == edit_id))
            .expect("reopened audio Component Edit");
        assert_eq!(edit.volume_db, -3.0);
        assert_eq!(edit.pan, -0.5);
        assert_eq!(edit.fades.fade_in, Some(fade));
        let reopened_runtime_root = reopened
            .authoring
            .as_ref()
            .expect("reopened authoring Session")
            .runtime_root()
            .to_path_buf();
        drop(reopened);
        remove_temp_path(&reopened_runtime_root);
        remove_temp_path(&runtime_root);
        remove_temp_path(&root);
    }

    #[test]
    fn dispatch_audio_component_nested_source_accepts_only_child_public_output() {
        let mut child = Sequence::new("child");
        let initial_output = child.audio_program.outputs[0].id;
        let alternate_output = mondrian_core::ProgramOutputId::new();
        child.audio_program.outputs.push(mondrian_timeline::audio::AudioProgramOutput {
            id: alternate_output,
            name: "Dialogue".to_owned(),
            main_source: mondrian_timeline::audio::ProgramOutputMainSource::RoutedInputs,
            strip: mondrian_timeline::audio::AudioChannelStrip::default(),
        });

        let mut parent = Sequence::new("parent");
        let track_id = parent.audio_tracks[0].id;
        let clip = Clip::new_nested_sequence(
            child.id,
            TimelineTime::ZERO,
            tt(25, parent.time_base()),
            None,
        )
        .expect("nested Clip");
        let clip_id = clip.id;
        parent
            .add_nested_audio_clip(track_id, clip, initial_output)
            .expect("nested audio Clip");
        let edit_id = parent.audio_tracks[0].clips[0].audio_components[0].id;
        let mut state = AppState::new();
        state.test_set_sequence(Some(parent));
        state.test_set_sequences(vec![child]);

        state
            .dispatch_action(audio_component_action(
                track_id,
                clip_id,
                edit_id,
                AudioComponentMutation::SetSource {
                    value: AudioComponentSource::NestedOutput { output_id: alternate_output },
                },
            ))
            .expect("select child public output");

        assert_eq!(
            state.active_sequence().expect("parent").audio_tracks[0].clips[0].audio_components[0]
                .source,
            AudioComponentSource::NestedOutput { output_id: alternate_output }
        );
        assert!(state.undo_timeline().expect("undo nested source selection"));
        assert_eq!(
            state.active_sequence().expect("parent").audio_tracks[0].clips[0].audio_components[0]
                .source,
            AudioComponentSource::NestedOutput { output_id: initial_output }
        );

        let before = state.active_sequence().expect("parent").clone();
        let error = state
            .dispatch_action(audio_component_action(
                track_id,
                clip_id,
                edit_id,
                AudioComponentMutation::SetSource {
                    value: AudioComponentSource::NestedOutput {
                        output_id: mondrian_core::ProgramOutputId::new(),
                    },
                },
            ))
            .expect_err("unknown child output must fail closed");
        assert!(matches!(
            error,
            MondrianError::WorkflowStepFailed { step_id, .. }
                if step_id == "audio_edit_component"
        ));
        assert_eq!(state.active_sequence().expect("parent"), &before);
    }

    #[test]
    fn dispatch_inspector_ui_sets_clip_tint_color() {
        let mut state = AppState::new();
        let mut sequence = Sequence::new("solid color inspector");
        let tb = sequence.time_base();
        let clip = Clip::new_solid_color(AssetId::new(), Color::BLACK, tt(10, tb), tt(20, tb))
            .expect("solid color Clip");
        let clip_id = clip.id;
        sequence.video_tracks[0].add_clip(clip).expect("add solid color Clip");
        state.test_set_sequence(Some(sequence));
        let color = Color::from_rgba8(8, 144, 220, 192);

        state
            .dispatch_action(clip_set_solid_color_action(ClipSetSolidColorPayload {
                clip_id,
                color,
            }))
            .expect("dispatch tint");

        let clip = &state.active_sequence().expect("sequence").video_tracks[0].clips[0];
        assert_eq!(clip.content.solid_color(), Some(color));
        assert!(state.can_undo_action());
    }

    #[test]
    fn clip_blend_override_is_atomic_reversible_and_rejects_noop() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let set_multiply = clip_set_blend_mode_action(ClipSetBlendModePayload {
            clip_id,
            blend_mode: Some(BlendMode::Multiply),
        });
        assert!(
            state.product_action_availability().allows(&ProductAction::Clip(
                ClipProductAction::SetBlendMode(ClipSetBlendModePayload {
                    clip_id,
                    blend_mode: Some(BlendMode::Multiply),
                })
            ))
        );
        state.dispatch_action(set_multiply.clone()).expect("set Multiply");
        assert_eq!(
            state.active_sequence().expect("sequence").video_tracks[0].clips[0].blend_mode,
            Some(BlendMode::Multiply)
        );
        assert!(
            !state.product_action_availability().allows(&ProductAction::Clip(
                ClipProductAction::SetBlendMode(ClipSetBlendModePayload {
                    clip_id,
                    blend_mode: Some(BlendMode::Multiply),
                })
            ))
        );
        assert_action_not_executed(
            state.dispatch_action(set_multiply).expect_err("same mode is a no-op"),
            "clip_set_blend_mode",
        );
        assert!(state.undo_timeline().expect("undo blend mode"));
        assert_eq!(
            state.active_sequence().expect("sequence").video_tracks[0].clips[0].blend_mode,
            None
        );
        assert!(state.redo_timeline().expect("redo blend mode"));
        assert_eq!(
            state.active_sequence().expect("sequence").video_tracks[0].clips[0].blend_mode,
            Some(BlendMode::Multiply)
        );
        state
            .dispatch_action(clip_set_blend_mode_action(ClipSetBlendModePayload {
                clip_id,
                blend_mode: None,
            }))
            .expect("inherit Track mode");
        assert_eq!(
            state.active_sequence().expect("sequence").video_tracks[0].clips[0].blend_mode,
            None
        );
        let author_generation = state.project_author_generation();
        let stale_clip_id = ClipId::new();
        let stale_action = ClipSetBlendModePayload {
            clip_id: stale_clip_id,
            blend_mode: Some(BlendMode::Screen),
        };
        assert!(
            !state.product_action_availability().allows(&ProductAction::Clip(
                ClipProductAction::SetBlendMode(stale_action)
            ))
        );
        assert!(matches!(
            state.dispatch_action(clip_set_blend_mode_action(stale_action)),
            Err(MondrianError::ClipNotFound { .. })
        ));
        assert_eq!(state.project_author_generation(), author_generation);
    }

    #[test]
    fn dispatch_clip_parameter_action_sets_transform_atomically() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let position = clip_parameter_address(&state, clip_id, Transform2D::POSITION_PATH);
        let scale = clip_parameter_address(&state, clip_id, Transform2D::SCALE_PATH);
        let rotation = clip_parameter_address(&state, clip_id, Transform2D::ROTATION_PATH);

        state
            .dispatch_action(clip_write_parameter_values_action(
                ClipWriteParameterValuesPayload {
                    clip_id,
                    writes: vec![
                        ParameterValueWrite::Value {
                            parameter: position,
                            value: PropertyValue::Vec2(glam::Vec2::new(128.0, 72.0)),
                        },
                        ParameterValueWrite::Value {
                            parameter: scale,
                            value: PropertyValue::Vec2(glam::Vec2::splat(1.5)),
                        },
                        ParameterValueWrite::Value {
                            parameter: rotation,
                            value: PropertyValue::Float(-12.5),
                        },
                    ],
                },
            ))
            .expect("dispatch atomic transform");

        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        let clip = &sequence.video_tracks[0].clips[0];
        assert_eq!(
            clip.transform.get_position(sequence.playhead),
            glam::Vec2::new(128.0, 72.0)
        );
        assert_eq!(
            clip.transform.get_scale(sequence.playhead),
            glam::Vec2::splat(1.5)
        );
        let rotation = clip
            .transform
            .to_property_bag()
            .evaluate(Transform2D::ROTATION_PATH, sequence.playhead)
            .and_then(|value| value.as_f32())
            .expect("rotation value");
        assert!((rotation + 12.5).abs() < f32::EPSILON);
        assert!(state.can_undo_action());

        assert!(state.undo_timeline().expect("undo atomic transform"));
        let sequence = state.active_sequence().expect("sequence after undo");
        let clip = &sequence.video_tracks[0].clips[0];
        assert_eq!(
            clip.transform.get_position(sequence.playhead),
            glam::Vec2::ZERO
        );
        assert_eq!(clip.transform.get_scale(sequence.playhead), glam::Vec2::ONE);
    }

    #[test]
    fn clip_component_write_preserves_concurrent_sibling_and_exact_undo_redo() {
        for path in [
            Transform2D::POSITION_PATH,
            Transform2D::SCALE_PATH,
            Transform2D::ANCHOR_POINT_PATH,
        ] {
            let (mut state, _, clip_id) = state_with_two_video_tracks();
            let parameter = clip_parameter_address(&state, clip_id, path);
            let sibling = f32::from_bits(0x3f800001);
            state
                .dispatch_action(clip_parameter_action(
                    clip_id,
                    parameter.clone(),
                    PropertyValue::Vec2(glam::Vec2::new(1.0, sibling)),
                ))
                .expect("initial vector");
            let edit = clip_write_parameter_values_action(ClipWriteParameterValuesPayload {
                clip_id,
                writes: vec![ParameterValueWrite::Channels {
                    parameter: parameter.clone(),
                    channel_values: vec![(0, 1.25)],
                }],
            });
            state
                .dispatch_action(clip_parameter_action(
                    clip_id,
                    parameter,
                    PropertyValue::Vec2(glam::Vec2::new(1.0, sibling * 2.0)),
                ))
                .expect("concurrent sibling");
            let mut before = state.active_sequence().expect("sequence").clone();
            state.dispatch_action(edit).expect("component edit");
            let mut after = state.active_sequence().expect("sequence").clone();
            assert_eq!(
                after.revision,
                before.revision.checked_next().expect("revision")
            );
            let value = after
                .find_clip(clip_id)
                .expect("clip")
                .intrinsic_parameter_bag()
                .evaluate(path, TimelineTime::ZERO)
                .expect("value");
            assert_eq!(
                value,
                PropertyValue::Vec2(glam::Vec2::new(1.25, sibling * 2.0))
            );
            assert!(state.undo_timeline().expect("undo one component edit"));
            let undone = state.active_sequence().expect("sequence");
            assert_eq!(
                undone.revision,
                after.revision.checked_next().expect("revision")
            );
            // Undo restores author content but publishes a new monotonic revision.
            before.revision = undone.revision;
            assert_eq!(state.active_sequence().expect("sequence"), &before);
            assert!(state.redo_timeline().expect("redo"));
            let redone = state.active_sequence().expect("sequence");
            assert_eq!(
                redone.revision,
                before.revision.checked_next().expect("revision")
            );
            after.revision = redone.revision;
            assert_eq!(state.active_sequence().expect("sequence"), &after);
        }
    }

    #[test]
    fn whole_clip_transform_gesture_preserves_independent_axis_keys_and_undo() {
        let (mut state, _, clip_id) = state_with_two_video_tracks_at_rate(Rational::new(25, 1));
        let mut sequence = state.active_sequence().expect("sequence").clone();
        sequence
            .find_clip_mut(clip_id)
            .expect("clip")
            .apply_property_mutation(PropertyMutation::EnableAnimation {
                path: Transform2D::POSITION_PATH.to_owned(),
                time: TimelineTime::ZERO,
            })
            .expect("enable vector animation");
        state.test_set_sequence(Some(sequence));
        state.seek(13).expect("seek inside offset Clip");
        let parameter = clip_parameter_address(&state, clip_id, Transform2D::POSITION_PATH);
        state
            .dispatch_action(clip_write_parameter_values_action(
                ClipWriteParameterValuesPayload {
                    clip_id,
                    writes: vec![ParameterValueWrite::Channels {
                        parameter: parameter.clone(),
                        channel_values: vec![(0, 3.75)],
                    }],
                },
            ))
            .expect("write one independent axis");
        let before = state
            .active_sequence()
            .expect("sequence")
            .find_clip(clip_id)
            .expect("clip")
            .intrinsic_parameter_bag();
        let x = before
            .property(Transform2D::POSITION_PATH)
            .expect("position")
            .channel(0)
            .expect("x")
            .keyframes()
            .last()
            .expect("x key")
            .clone();
        assert_eq!(x.time, TimelineTime::new(3, 25).expect("Clip-local time"));
        state
            .dispatch_action(clip_parameter_action(
                clip_id,
                parameter,
                PropertyValue::Vec2(glam::Vec2::new(17.0, 29.0)),
            ))
            .expect("complete Viewer-style vector gesture");
        let after = state
            .active_sequence()
            .expect("sequence")
            .find_clip(clip_id)
            .expect("clip")
            .intrinsic_parameter_bag();
        let property = after.property(Transform2D::POSITION_PATH).expect("position");
        assert_eq!(
            property.evaluate(x.time),
            PropertyValue::Vec2(glam::Vec2::new(17.0, 29.0))
        );
        let edited = property.channel(0).expect("x").keyframes().last().expect("x key");
        assert_eq!(edited.id, x.id);
        assert_eq!(edited.interp_in, x.interp_in);
        assert_eq!(edited.interp_out, x.interp_out);
        assert_eq!(edited.temporal_flags, x.temporal_flags);
        assert!(state.undo_timeline().expect("undo complete gesture"));
        assert_eq!(
            state
                .active_sequence()
                .expect("sequence")
                .find_clip(clip_id)
                .expect("clip")
                .intrinsic_parameter_bag(),
            before
        );
        assert!(state.redo_timeline().expect("redo complete gesture"));
        assert_eq!(
            state
                .active_sequence()
                .expect("sequence")
                .find_clip(clip_id)
                .expect("clip")
                .intrinsic_parameter_bag(),
            after
        );
    }

    #[test]
    fn clip_component_write_rejects_invalid_atomic_batch_and_elides_noop() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let position = clip_parameter_address(&state, clip_id, Transform2D::POSITION_PATH);
        let scale = clip_parameter_address(&state, clip_id, Transform2D::SCALE_PATH);
        let before = state.active_sequence().expect("sequence").clone();
        let generation = state.project_author_generation();
        for channels in [
            vec![(0, 1.5), (0, 2.0)],
            vec![(2, 1.5)],
            vec![(0, f64::INFINITY)],
        ] {
            let payload = ClipWriteParameterValuesPayload {
                clip_id,
                writes: vec![
                    ParameterValueWrite::Channels {
                        parameter: position.clone(),
                        channel_values: vec![(0, 20.0)],
                    },
                    ParameterValueWrite::Channels {
                        parameter: scale.clone(),
                        channel_values: channels,
                    },
                ],
            };
            let action =
                ProductAction::Clip(ClipProductAction::WriteParameterValues(Box::new(payload)));
            assert!(!state.product_action_availability().allows(&action));
            assert!(state.dispatch_product_action(action).is_err());
            assert_eq!(state.active_sequence().expect("sequence"), &before);
            assert_eq!(state.project_author_generation(), generation);
            assert!(!state.can_undo_action());
        }
        let noop = clip_write_parameter_values_action(ClipWriteParameterValuesPayload {
            clip_id,
            writes: vec![ParameterValueWrite::Channels {
                parameter: scale,
                channel_values: vec![(0, 1.0)],
            }],
        });
        assert!(state.dispatch_action(noop).is_err());
        assert_eq!(state.active_sequence().expect("sequence"), &before);
        assert_eq!(state.project_author_generation(), generation);
        assert!(!state.can_undo_action());
    }

    #[test]
    fn compensated_anchor_write_preserves_picture_and_undoes_as_one_action() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let anchor = clip_parameter_address(&state, clip_id, Transform2D::ANCHOR_POINT_PATH);
        let position = clip_parameter_address(&state, clip_id, Transform2D::POSITION_PATH);
        let before = state.active_sequence().expect("sequence").video_tracks[0].clips[0]
            .transform
            .evaluate_matrix(TimelineTime::ZERO);
        state
            .dispatch_action(clip_write_parameter_values_action(
                ClipWriteParameterValuesPayload {
                    clip_id,
                    writes: vec![
                        ParameterValueWrite::Value {
                            parameter: anchor,
                            value: PropertyValue::Vec2(glam::Vec2::new(20.0, 10.0)),
                        },
                        ParameterValueWrite::Value {
                            parameter: position,
                            value: PropertyValue::Vec2(glam::Vec2::new(20.0, 10.0)),
                        },
                    ],
                },
            ))
            .expect("commit compensated anchor");
        let clip = &state.active_sequence().expect("sequence").video_tracks[0].clips[0];
        assert_eq!(clip.transform.evaluate_matrix(TimelineTime::ZERO), before);
        assert_eq!(
            clip.transform.get_anchor_point(TimelineTime::ZERO),
            glam::Vec2::new(20.0, 10.0)
        );
        assert!(state.undo_timeline().expect("undo anchor gesture"));
        let clip = &state.active_sequence().expect("sequence").video_tracks[0].clips[0];
        assert_eq!(
            clip.transform.get_anchor_point(TimelineTime::ZERO),
            glam::Vec2::ZERO
        );
        assert_eq!(
            clip.transform.get_position(TimelineTime::ZERO),
            glam::Vec2::ZERO
        );
    }

    #[test]
    fn empty_clip_parameter_write_fails_before_author_state_changes() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let before = state.active_sequence().expect("sequence").clone();

        let error = state
            .dispatch_product_action(ProductAction::Clip(
                ClipProductAction::WriteParameterValues(Box::new(
                    ClipWriteParameterValuesPayload { clip_id, writes: Vec::new() },
                )),
            ))
            .expect_err("empty Clip parameter gesture is not a product mutation");

        assert!(matches!(error, MondrianError::WorkflowStepFailed { .. }));
        assert_eq!(state.active_sequence().expect("sequence"), &before);
        assert!(!state.can_undo_action());
    }

    #[test]
    fn clip_parameter_write_with_non_finite_value_fails_before_author_state_changes() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let position = clip_parameter_address(&state, clip_id, Transform2D::POSITION_PATH);
        let before = state.active_sequence().expect("sequence").clone();

        let error = state
            .dispatch_product_action(ProductAction::Clip(
                ClipProductAction::WriteParameterValues(Box::new(
                    ClipWriteParameterValuesPayload {
                        clip_id,
                        writes: vec![ParameterValueWrite::Value {
                            parameter: position,
                            value: PropertyValue::Vec2(glam::Vec2::new(f32::NAN, 0.0)),
                        }],
                    },
                )),
            ))
            .expect_err("non-finite Clip gesture is not an author mutation");

        assert!(matches!(error, MondrianError::WorkflowStepFailed { .. }));
        assert_eq!(state.active_sequence().expect("sequence"), &before);
        assert!(!state.can_undo_action());
    }

    #[test]
    fn clip_visual_parameter_write_rejects_audio_track_clip_before_author_state_changes() {
        let (mut state, _, _) = state_with_two_video_tracks();
        let time_base = state.active_sequence().expect("sequence").time_base();
        let audio_clip =
            Clip::new(AssetId::new(), TimelineTime::ZERO, tt(10, time_base)).expect("audio clip");
        let audio_clip_id = audio_clip.id;
        let position = audio_clip
            .intrinsic_parameter_bag()
            .address_for_path(Transform2D::POSITION_PATH)
            .expect("position parameter");
        state.active_sequence_mut_uncommitted().expect("sequence").audio_tracks[0]
            .add_clip(audio_clip)
            .expect("add audio clip");
        let before = state.active_sequence().expect("sequence").clone();

        let error = state
            .dispatch_product_action(ProductAction::Clip(
                ClipProductAction::WriteParameterValues(Box::new(
                    ClipWriteParameterValuesPayload {
                        clip_id: audio_clip_id,
                        writes: vec![ParameterValueWrite::Value {
                            parameter: position,
                            value: PropertyValue::Vec2(glam::Vec2::new(10.0, 20.0)),
                        }],
                    },
                )),
            ))
            .expect_err("visual Clip parameters require a video Track Clip");

        assert!(matches!(error, MondrianError::WorkflowStepFailed { .. }));
        assert_eq!(state.active_sequence().expect("sequence"), &before);
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_inspector_ui_maps_incremental_curve_edits_to_opacity_keyframes() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let property = opacity_parameter_address(&state, clip_id);

        for point in [
            crate::app::test_curve_authoring::curve_author_point(
                &state, clip_id, &property, 0.0, 0.0,
            ),
            crate::app::test_curve_authoring::curve_author_point(
                &state, clip_id, &property, 0.5, 0.72,
            ),
            crate::app::test_curve_authoring::curve_author_point(
                &state, clip_id, &property, 1.0, 1.0,
            ),
        ] {
            state
                .dispatch_action(clip_edit_numeric_curve_action(
                    ClipEditNumericCurvePayload {
                        channel_index: 0,
                        clip_id,
                        parameter: property.clone(),
                        edit: ClipCurveEditPayload::Upsert { keyframe_id: None, point },
                    },
                ))
                .expect("dispatch curve point");
        }

        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        let clip = &sequence.video_tracks[0].clips[0];
        let tb = sequence.time_base();
        assert!((clip.transform.evaluate_opacity(tt(0, tb)) - 0.0).abs() < 1.0e-6);
        assert!((clip.transform.evaluate_opacity(tt(10, tb)) - 0.72).abs() < 1.0e-6);
        assert!((clip.transform.evaluate_opacity(tt(20, tb)) - 1.0).abs() < 1.0e-6);
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_inspector_clip_mutations_preserve_locked_track() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let opacity_property = opacity_parameter_address(&state, clip_id);
        let position_property = clip_parameter_address(&state, clip_id, Transform2D::POSITION_PATH);
        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].is_locked = true;

        for action in [
            clip_set_enabled_action(ClipSetEnabledPayload { clip_id, enabled: false }),
            clip_set_blend_mode_action(ClipSetBlendModePayload {
                clip_id,
                blend_mode: Some(BlendMode::Screen),
            }),
            clip_parameter_action(
                clip_id,
                opacity_property.clone(),
                PropertyValue::Float(0.42),
            ),
            clip_set_solid_color_action(ClipSetSolidColorPayload {
                clip_id,
                color: Color::from_hex(0x2255AA),
            }),
            clip_parameter_action(
                clip_id,
                position_property,
                PropertyValue::Vec2(glam::Vec2::new(128.0, 72.0)),
            ),
            clip_edit_numeric_curve_action(ClipEditNumericCurvePayload {
                channel_index: 0,
                clip_id,
                parameter: opacity_property,
                edit: ClipCurveEditPayload::Upsert {
                    keyframe_id: None,
                    point: crate::app::test_curve_authoring::curve_author_point(
                        &state,
                        clip_id,
                        &opacity_parameter_address(&state, clip_id),
                        0.0,
                        0.5,
                    ),
                },
            }),
        ] {
            let err = state
                .dispatch_action(action)
                .expect_err("locked track should reject inspector clip mutation");
            assert!(matches!(err, MondrianError::TrackLocked { .. }));
        }

        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        let clip = &sequence.video_tracks[0].clips[0];
        assert!(!clip.is_disabled);
        assert_eq!(clip.content.solid_color(), None);
        assert_eq!(
            clip.transform.get_position(sequence.playhead),
            glam::Vec2::ZERO
        );
        assert!((clip.transform.evaluate_opacity(sequence.playhead) - 1.0).abs() < 1.0e-6);
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_visual_effect_adds_registered_effect_to_clip() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();

        state
            .dispatch_action(visual_effect_add_to_clip_action(
                VisualEffectAddToClipPayload { clip_id, effect_type: EffectType::GaussianBlur },
            ))
            .expect("dispatch add effect");

        let clip = &state.active_sequence().expect("sequence").video_tracks[0].clips[0];
        assert_eq!(clip.effects.len(), 1);
        assert_eq!(clip.effects[0].effect_type, EffectType::GaussianBlur);
        let selected = state.primary_selected_effect().expect("new effect should be selected");
        assert_eq!(selected.clip.clip_id, clip_id);
        assert_eq!(selected.effect_id, clip.effects[0].id);
        assert!(state.can_undo_action());
        assert_eq!(
            state.authoring_history().and_then(|history| history.undo_description()),
            Some("添加高斯模糊")
        );

        assert!(state.undo_timeline().expect("undo add effect"));
        let clip = &state.active_sequence().expect("sequence").video_tracks[0].clips[0];
        assert!(clip.effects.is_empty());
        assert!(!state.can_undo_action());
        assert!(state.primary_selected_effect().is_none());
    }

    #[test]
    fn dispatch_visual_effect_selects_by_stable_identity_without_undo_history() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let effect: mondrian_effects::EffectNode =
            mondrian_effects::EffectNodeExt::with_defaults(EffectType::GaussianBlur);
        let effect_id = effect.id;
        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].clips[0]
            .add_effect_node(effect);

        state
            .dispatch_action(visual_effect_select_action(VisualEffectTargetPayload {
                clip_id,
                effect_id,
            }))
            .expect("dispatch select effect");

        let selected = state.primary_selected_effect().expect("selected effect");
        assert_eq!(selected.clip.clip_id, clip_id);
        assert_eq!(selected.effect_id, effect_id);
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_visual_effect_select_rejects_missing_effect_without_undo() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();

        let err = state
            .dispatch_action(visual_effect_select_action(VisualEffectTargetPayload {
                clip_id,
                effect_id: EffectId::new(),
            }))
            .expect_err("missing effect should reject selection");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(state.primary_selected_effect().is_none());
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_visual_effect_sets_enabled_state() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let effect: mondrian_effects::EffectNode =
            mondrian_effects::EffectNodeExt::with_defaults(EffectType::GaussianBlur);
        let effect_id = effect.id;
        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].clips[0]
            .add_effect_node(effect);

        state
            .dispatch_action(visual_effect_set_enabled_action(
                VisualEffectSetEnabledPayload { clip_id, effect_id, enabled: false },
            ))
            .expect("dispatch effect enabled");

        let effect =
            &state.active_sequence().expect("sequence").video_tracks[0].clips[0].effects[0];
        assert_eq!(effect.id, effect_id);
        assert!(!effect.is_enabled);
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_visual_effect_enabled_noop_is_rejected_without_undo_history() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let effect: mondrian_effects::EffectNode =
            mondrian_effects::EffectNodeExt::with_defaults(EffectType::GaussianBlur);
        let effect_id = effect.id;
        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].clips[0]
            .add_effect_node(effect);

        let error = state
            .dispatch_action(visual_effect_set_enabled_action(
                VisualEffectSetEnabledPayload { clip_id, effect_id, enabled: true },
            ))
            .expect_err("no-op effect enabled must not report success");

        assert_action_not_executed(error, "visual_effect_set_enabled");
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_visual_effect_enabled_rejects_missing_effect_without_undo() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();

        let err = state
            .dispatch_action(visual_effect_set_enabled_action(
                VisualEffectSetEnabledPayload {
                    clip_id,
                    effect_id: EffectId::new(),
                    enabled: false,
                },
            ))
            .expect_err("missing effect should reject mutation");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(!state.can_undo_action());
    }

    #[test]
    fn parameter_reset_clip_and_effect_roundtrips_exact_history_and_unicode_archives() {
        for effect_owned in [false, true] {
            let mut sequence = Sequence::new("Parameter reset");
            let mut clip = Clip::new_basic_title(
                "Reset",
                "Arial",
                TimelineTime::ZERO,
                TimelineTime::new(2, 1).expect("duration"),
            )
            .expect("title");
            let clip_id = clip.id;
            let (effect_id, address, default) = if effect_owned {
                let mut effect =
                    mondrian_effects::instantiate_effect_node(EffectType::Crop).expect("Crop");
                let (path, property) = effect.properties.iter().next().expect("parameter");
                let (path, address, default) = (
                    path.to_owned(),
                    property.address(),
                    property.descriptor.schema.default_value.clone(),
                );
                for (time, value) in [(0, 0.1), (1, 0.3), (2, 0.2)] {
                    effect
                        .properties
                        .apply_mutation(PropertyMutation::SetKeyframe {
                            path: path.clone(),
                            keyframe: mondrian_core::automation::Keyframe::from_preset(
                                TimelineTime::new(time, 1).expect("time"),
                                PropertyValue::Float(value),
                                mondrian_core::InterpolationType::ContinuousBezier,
                            ),
                        })
                        .expect("effect keys");
                }
                let id = effect.id;
                clip.add_effect_node(effect);
                (Some(id), address, default)
            } else {
                let bag = clip.property_bag().expect("bag");
                let property = bag.property(Transform2D::POSITION_PATH).expect("position");
                let address = property.address();
                let default = property.descriptor.schema.default_value.clone();
                for (time, x) in [(0, 10.0), (1, 30.0), (2, 20.0)] {
                    clip.apply_property_mutation(PropertyMutation::SetKeyframe {
                        path: Transform2D::POSITION_PATH.into(),
                        keyframe: mondrian_core::automation::Keyframe::from_preset(
                            TimelineTime::new(time, 1).expect("time"),
                            PropertyValue::Vec2(glam::Vec2::new(x, -x)),
                            mondrian_core::InterpolationType::AutoBezier,
                        ),
                    })
                    .expect("vector keys");
                }
                (None, address, default)
            };
            sequence.video_tracks[0].add_clip(clip).expect("clip");
            let mut state = AppState::new();
            state.test_set_sequence(Some(sequence));
            let action = |parameter| {
                let write = ParameterValueWrite::ResetToDefault { parameter };
                match effect_id {
                    Some(effect_id) => visual_effect_set_parameter_value_action(
                        VisualEffectSetParameterValuePayload { clip_id, effect_id, write },
                    ),
                    None => clip_write_parameter_values_action(ClipWriteParameterValuesPayload {
                        clip_id,
                        writes: vec![write],
                    }),
                }
            };
            let generation = state.project_author_generation();
            let history = state.authoring_history().expect("history").diagnostics();
            state.active_sequence_mut_uncommitted().expect("lock").video_tracks[0].is_locked = true;
            let locked = state.active_sequence().expect("locked").clone();
            state.dispatch_action(action(address.clone())).expect_err("locked reset");
            assert!(state
                .active_sequence()
                .expect("unchanged")
                .author_state_eq_ignoring_revision(&locked));
            assert_eq!(state.project_author_generation(), generation);
            assert_eq!(
                state.authoring_history().expect("history").diagnostics(),
                history
            );
            state.active_sequence_mut_uncommitted().expect("unlock").video_tracks[0].is_locked =
                false;
            let original = state.active_sequence().expect("original").clone();
            state
                .dispatch_action(action(AnimationParameterAddress {
                    animation_track_id: mondrian_core::AnimationTrackId::new(),
                    ..address.clone()
                }))
                .expect_err("stale parameter");
            assert!(state
                .active_sequence()
                .expect("unchanged")
                .author_state_eq_ignoring_revision(&original));
            assert_eq!(state.project_author_generation(), generation);
            state.dispatch_action(action(address.clone())).expect("reset");
            assert_eq!(state.project_author_generation(), generation + 1);
            let edited = state.active_sequence().expect("reset snapshot").clone();
            let clip = edited.find_clip(clip_id).expect("clip");
            let bag = match effect_id {
                Some(id) => clip
                    .effects
                    .iter()
                    .find(|effect| effect.id == id)
                    .expect("effect")
                    .properties
                    .clone(),
                None => clip.property_bag().expect("bag"),
            };
            let (_, property) = bag
                .property_by_address(&address)
                .expect("reset parameter retains stable identity");
            assert_eq!(property.address(), address);
            assert_eq!(property.static_value(), &default);
            assert!(property.is_at_default());
            let reset_history = state.authoring_history().expect("history").diagnostics();
            state
                .dispatch_action(action(address))
                .expect_err("already default refuses redundant command");
            assert_eq!(
                state.authoring_history().expect("history").diagnostics(),
                reset_history
            );
            assert_eq!(state.project_author_generation(), generation + 1);
            assert!(state.undo_timeline().expect("one Undo"));
            assert!(state
                .active_sequence()
                .expect("undone")
                .author_state_eq_ignoring_revision(&original));
            assert!(
                !state.can_undo_action(),
                "one transaction restores all vector channels and keys"
            );
            let directory = tempfile::tempdir().expect("archives");
            let undone = directory.path().join("参数重置撤销🙂.mdp");
            state.save_project_file_as(undone.clone()).expect("save undone");
            assert!(state.can_redo_action());
            let mut reopened = AppState::new();
            reopened.open_project_file(undone).expect("reopen original");
            assert!(reopened
                .active_sequence()
                .expect("original archive")
                .author_state_eq_ignoring_revision(&original));
            assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
            drop(reopened);
            assert!(state.redo_timeline().expect("Redo after save"));
            assert!(state
                .active_sequence()
                .expect("redone")
                .author_state_eq_ignoring_revision(&edited));
            let redone = directory.path().join("参数重置重做🙂.mdp");
            state.save_project_file_as(redone.clone()).expect("save redone");
            drop(state);
            let mut reopened = AppState::new();
            reopened.open_project_file(redone).expect("reopen reset");
            assert!(reopened
                .active_sequence()
                .expect("reset archive")
                .author_state_eq_ignoring_revision(&edited));
            assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
        }
    }

    #[test]
    fn dispatch_crop_parameter_by_stable_address_has_reversible_author_snapshot() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let (effect_id, path, parameter, initial_value) =
            add_default_effect_with_first_property(&mut state, EffectType::Crop);
        let next_value = different_property_value(&initial_value);

        state
            .dispatch_action(visual_effect_set_parameter_value_action(
                VisualEffectSetParameterValuePayload {
                    clip_id,
                    effect_id,
                    write: ParameterValueWrite::Value { parameter, value: next_value.clone() },
                },
            ))
            .expect("dispatch effect property");

        let property = state.active_sequence().expect("sequence").video_tracks[0].clips[0]
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .and_then(|effect| effect.properties.property(&path))
            .expect("updated property");
        assert_eq!(property.static_value(), &next_value);
        assert!(state.can_undo_action());

        assert!(state.undo_timeline().expect("undo effect property"));
        let property = state.active_sequence().expect("sequence").video_tracks[0].clips[0]
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .and_then(|effect| effect.properties.property(&path))
            .expect("restored property");
        assert_eq!(property.static_value(), &initial_value);

        assert!(state.redo_timeline().expect("redo Crop property"));
        let property = state.active_sequence().expect("sequence").video_tracks[0].clips[0]
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .and_then(|effect| effect.properties.property(&path))
            .expect("reapplied Crop property");
        assert_eq!(property.static_value(), &next_value);
    }

    #[test]
    fn dispatch_color_curve_by_stable_address_has_reversible_author_snapshot() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let effect = mondrian_effects::instantiate_effect_node(EffectType::Curves)
            .expect("Curves definition");
        let effect_id = effect.id;
        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].clips[0]
            .add_effect_node(effect);
        let master_id = EffectType::Curves.parameter_id("master").expect("master parameter ID");
        let (path, parameter, initial_value) = {
            let effect = state.active_sequence().expect("sequence").video_tracks[0].clips[0]
                .effects
                .iter()
                .find(|effect| effect.id == effect_id)
                .expect("Curves effect");
            let (path, property) = effect
                .properties
                .iter()
                .find(|(_, property)| property.descriptor.parameter_id() == &master_id)
                .expect("master curve property");
            (
                path.to_owned(),
                property.address(),
                property.static_value().clone(),
            )
        };
        let next_curve = NormalizedCurve::new(vec![
            NormalizedCurvePoint::new(0.0, 0.02),
            NormalizedCurvePoint::new(0.45, 0.62),
            NormalizedCurvePoint::new(1.0, 0.98),
        ])
        .expect("edited curve");
        let next_value = PropertyValue::Curve(next_curve);

        state
            .dispatch_action(visual_effect_set_parameter_value_action(
                VisualEffectSetParameterValuePayload {
                    clip_id,
                    effect_id,
                    write: ParameterValueWrite::Value { parameter, value: next_value.clone() },
                },
            ))
            .expect("dispatch curve edit");
        let property = state.active_sequence().expect("sequence").video_tracks[0].clips[0]
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .and_then(|effect| effect.properties.property(&path))
            .expect("updated curve");
        assert_eq!(property.static_value(), &next_value);
        assert!(state.can_undo_action());

        assert!(state.undo_timeline().expect("undo curve edit"));
        let property = state.active_sequence().expect("sequence").video_tracks[0].clips[0]
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .and_then(|effect| effect.properties.property(&path))
            .expect("restored curve");
        assert_eq!(property.static_value(), &initial_value);

        assert!(state.redo_timeline().expect("redo curve edit"));
        let property = state.active_sequence().expect("sequence").video_tracks[0].clips[0]
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .and_then(|effect| effect.properties.property(&path))
            .expect("reapplied curve");
        assert_eq!(property.static_value(), &next_value);
    }

    #[test]
    fn dispatch_qualifier_samples_by_stable_address_has_reversible_author_snapshot() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let effect = mondrian_effects::instantiate_effect_node(EffectType::Qualifier)
            .expect("Qualifier definition");
        let effect_id = effect.id;
        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].clips[0]
            .add_effect_node(effect);
        let samples_id =
            EffectType::Qualifier.parameter_id("samples").expect("samples parameter ID");
        let (path, parameter, initial_value) = {
            let effect = state.active_sequence().expect("sequence").video_tracks[0].clips[0]
                .effects
                .iter()
                .find(|effect| effect.id == effect_id)
                .expect("Qualifier effect");
            let (path, property) = effect
                .properties
                .iter()
                .find(|(_, property)| property.descriptor.parameter_id() == &samples_id)
                .expect("Qualifier samples property");
            (
                path.to_owned(),
                property.address(),
                property.static_value().clone(),
            )
        };
        let next_value = PropertyValue::QualifierSamples(
            QualifierSampleSet::new(vec![
                QualifierSample::new([0.05, 0.9, 0.12], QualifierSampleOperation::Include),
                QualifierSample::new([0.9, 0.08, 0.04], QualifierSampleOperation::Exclude),
            ])
            .expect("edited Qualifier samples"),
        );

        state
            .dispatch_action(visual_effect_set_parameter_value_action(
                VisualEffectSetParameterValuePayload {
                    clip_id,
                    effect_id,
                    write: ParameterValueWrite::Value { parameter, value: next_value.clone() },
                },
            ))
            .expect("dispatch Qualifier sample edit");
        let property = state.active_sequence().expect("sequence").video_tracks[0].clips[0]
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .and_then(|effect| effect.properties.property(&path))
            .expect("updated Qualifier samples");
        assert_eq!(property.static_value(), &next_value);
        assert!(state.can_undo_action());

        assert!(state.undo_timeline().expect("undo Qualifier samples"));
        let property = state.active_sequence().expect("sequence").video_tracks[0].clips[0]
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .and_then(|effect| effect.properties.property(&path))
            .expect("restored Qualifier samples");
        assert_eq!(property.static_value(), &initial_value);

        assert!(state.redo_timeline().expect("redo Qualifier samples"));
        let property = state.active_sequence().expect("sequence").video_tracks[0].clips[0]
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .and_then(|effect| effect.properties.property(&path))
            .expect("reapplied Qualifier samples");
        assert_eq!(property.static_value(), &next_value);
    }

    #[test]
    fn reshape_correspondence_edits_survive_undo_redo_and_project_reopen() {
        let mut state = AppState::new();
        let mut sequence = Sequence::new("Reshape point pairs");
        let mut clip = Clip::new_solid_color(
            AssetId::new(),
            mondrian_core::Color::BLACK,
            TimelineTime::ZERO,
            TimelineTime::new(2, 1).unwrap(),
        )
        .unwrap();
        let clip_id = clip.id;
        let effect = mondrian_effects::instantiate_effect_node(EffectType::Reshape).unwrap();
        let effect_id = effect.id;
        let parameter_id = EffectType::Reshape.parameter_id("correspondence_points").unwrap();
        let (_, property) = effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.parameter_id() == &parameter_id)
            .unwrap();
        let parameter = property.address();
        let initial = property.static_value().clone();
        let authored = different_property_value(&initial);
        clip.add_effect_node(effect);
        sequence.video_tracks[0].add_clip(clip).unwrap();
        state.test_set_sequence(Some(sequence));
        state
            .dispatch_action(visual_effect_set_parameter_value_action(
                VisualEffectSetParameterValuePayload {
                    clip_id,
                    effect_id,
                    write: ParameterValueWrite::Value {
                        parameter: parameter.clone(),
                        value: authored.clone(),
                    },
                },
            ))
            .unwrap();
        let current = |state: &AppState| {
            state
                .active_sequence()
                .unwrap()
                .find_clip(clip_id)
                .unwrap()
                .effects
                .iter()
                .find(|effect| effect.id == effect_id)
                .unwrap()
                .properties
                .property_by_address(&parameter)
                .expect("stable correspondence address")
                .1
                .static_value()
                .clone()
        };
        assert_eq!(current(&state), authored);
        assert!(state.undo_timeline().unwrap());
        assert_eq!(current(&state), initial);
        assert!(state.redo_timeline().unwrap());
        assert_eq!(current(&state), authored);

        let directory = tempfile::tempdir().unwrap();
        let project = directory.path().join("改变形状.mdp");
        state.save_project_file_as(project.clone()).unwrap();
        let mut reopened = AppState::new();
        reopened.open_project_file(project).unwrap();
        assert_eq!(current(&reopened), authored);
    }

    #[test]
    fn dispatch_basic_title_creation_and_inspector_edit_form_one_author_path() {
        let mut state = AppState::new();
        state.test_set_sequence(Some(Sequence::new("Basic Title")));

        state
            .dispatch_action(timeline_create_basic_title_action())
            .expect("dispatch Basic Title creation");

        let selection = state.primary_selected_clip().expect("selected Basic Title");
        let initial_text = state
            .active_sequence()
            .and_then(|sequence| sequence.find_clip(selection.clip_id))
            .and_then(|clip| clip.content.basic_title())
            .expect("Basic Title author state")
            .evaluate(TimelineTime::ZERO)
            .expect("evaluate initial title")
            .text;
        assert_eq!(initial_text, "标题");
        let text_parameter = state
            .active_sequence()
            .and_then(|sequence| sequence.find_clip(selection.clip_id))
            .expect("Basic Title Clip")
            .intrinsic_parameter_bag()
            .address_for_path(mondrian_core::BasicTitle::TEXT_PATH)
            .expect("Basic Title text parameter");

        state
            .dispatch_action(clip_parameter_action(
                selection.clip_id,
                text_parameter,
                PropertyValue::Text("Mondrian".to_owned()),
            ))
            .expect("dispatch Basic Title property edit");

        let edited_text = state
            .active_sequence()
            .and_then(|sequence| sequence.find_clip(selection.clip_id))
            .and_then(|clip| clip.content.basic_title())
            .expect("edited Basic Title")
            .evaluate(TimelineTime::ZERO)
            .expect("evaluate edited title")
            .text;
        assert_eq!(edited_text, "Mondrian");

        assert!(state.undo_timeline().expect("undo property edit"));
        let restored_text = state
            .active_sequence()
            .and_then(|sequence| sequence.find_clip(selection.clip_id))
            .and_then(|clip| clip.content.basic_title())
            .expect("restored Basic Title")
            .evaluate(TimelineTime::ZERO)
            .expect("evaluate restored title")
            .text;
        assert_eq!(restored_text, "标题");

        assert!(state.undo_timeline().expect("undo title creation"));
        assert!(state
            .active_sequence()
            .expect("sequence")
            .video_tracks
            .iter()
            .flat_map(|track| &track.clips)
            .all(|clip| clip.id != selection.clip_id));
    }

    #[test]
    fn basic_title_decoration_edits_reset_and_replay_by_stable_address() {
        use mondrian_core::BasicTitle;

        let mut state = AppState::new();
        state.test_set_sequence(Some(Sequence::new("Title decorations")));
        state.dispatch_action(timeline_create_basic_title_action()).unwrap();
        let clip_id = state.primary_selected_clip().unwrap().clip_id;
        let parameter =
            clip_parameter_address(&state, clip_id, BasicTitle::BACKGROUND_OPACITY_PATH);
        let opacity = |state: &AppState| {
            state
                .active_sequence()
                .unwrap()
                .find_clip(clip_id)
                .unwrap()
                .content
                .basic_title()
                .unwrap()
                .evaluate(TimelineTime::ZERO)
                .unwrap()
                .appearance
                .background_opacity
        };
        assert_eq!(opacity(&state), 0.0);
        state
            .dispatch_action(clip_parameter_action(
                clip_id,
                parameter.clone(),
                PropertyValue::Float(0.45),
            ))
            .unwrap();
        assert_eq!(opacity(&state), 0.45);
        assert!(state.undo_timeline().unwrap());
        assert_eq!(opacity(&state), 0.0);
        assert!(state.redo_timeline().unwrap());
        assert_eq!(opacity(&state), 0.45);
        state
            .dispatch_action(clip_write_parameter_values_action(
                ClipWriteParameterValuesPayload {
                    clip_id,
                    writes: vec![ParameterValueWrite::ResetToDefault { parameter }],
                },
            ))
            .unwrap();
        assert_eq!(opacity(&state), 0.0);
        assert!(state.undo_timeline().unwrap());
        assert_eq!(opacity(&state), 0.45);
    }

    #[test]
    fn clip_info_title_track_selection_uses_a_stable_undoable_property() {
        use mondrian_core::BasicTitle;

        let mut state = AppState::new();
        let sequence = Sequence::new("Clip Info authoring");
        let source_track = sequence.video_tracks[0].id;
        state.test_set_sequence(Some(sequence));
        state
            .dispatch_action(crate::app::ui_actions::timeline_create_clip_info_title_action())
            .unwrap();
        let clip_id = state.primary_selected_clip().unwrap().clip_id;
        let info = |state: &AppState| {
            state
                .active_sequence()
                .unwrap()
                .find_clip(clip_id)
                .unwrap()
                .content
                .basic_title()
                .unwrap()
                .clip_info()
                .unwrap()
                .unwrap()
        };
        assert_eq!(info(&state).track_id, None);
        let parameter = clip_parameter_address(&state, clip_id, BasicTitle::CLIP_INFO_TRACK_PATH);
        state
            .dispatch_action(clip_parameter_action(
                clip_id,
                parameter,
                PropertyValue::Text(source_track.to_string()),
            ))
            .unwrap();
        assert_eq!(info(&state).track_id, Some(source_track));
        assert!(state.undo_timeline().unwrap());
        assert_eq!(info(&state).track_id, None);
    }

    #[test]
    fn numbers_title_command_and_parameter_edit_are_undoable() {
        use mondrian_core::{BasicTitle, TimelineDisplaySettings};

        let mut state = AppState::new();
        state.test_set_sequence(Some(Sequence::new("Numbers authoring")));
        state
            .dispatch_action(crate::app::ui_actions::timeline_create_numbers_title_action())
            .unwrap();
        let id = state.primary_selected_clip().unwrap().clip_id;
        let evaluate = |state: &AppState| {
            let sequence = state.active_sequence().unwrap();
            sequence
                .find_clip(id)
                .unwrap()
                .content
                .basic_title()
                .unwrap()
                .evaluate_for_render(
                    TimelineTime::ZERO,
                    TimelineTime::ZERO,
                    sequence.settings.frame_rate,
                    TimelineDisplaySettings::frames(0),
                    None,
                )
                .unwrap()
                .text
        };
        assert_eq!(evaluate(&state), "0");
        let parameter = clip_parameter_address(&state, id, BasicTitle::NUMBERS_START_PATH);
        state
            .dispatch_action(clip_parameter_action(
                id,
                parameter,
                PropertyValue::Double(12.0),
            ))
            .unwrap();
        assert_eq!(evaluate(&state), "12");
        assert!(state.undo_timeline().unwrap());
        assert_eq!(evaluate(&state), "0");
        assert!(state.redo_timeline().unwrap());
        assert_eq!(evaluate(&state), "12");
    }

    #[test]
    fn timecode_title_clock_edits_render_and_undo_through_stable_addresses() {
        use mondrian_core::{BasicTitle, TimelineDisplaySettings, VisualSourceReference};

        let mut state = AppState::new();
        let mut sequence = Sequence::new("Timecode authoring");
        let media = Clip::new(
            mondrian_core::AssetId::new(),
            TimelineTime::ZERO,
            TimelineTime::new(5, 1).unwrap(),
        )
        .unwrap();
        let media_id = media.id;
        sequence.video_tracks[0].add_clip(media).unwrap();
        state.test_set_sequence(Some(sequence));
        state
            .dispatch_action(crate::app::ui_actions::timeline_create_timecode_title_action())
            .unwrap();
        let clip_id = state.primary_selected_clip().unwrap().clip_id;
        let edit = |state: &mut AppState, path, value| {
            let parameter = clip_parameter_address(state, clip_id, path);
            state.dispatch_action(clip_parameter_action(clip_id, parameter, value))
        };
        let evaluate = |state: &AppState| {
            let sequence = state.active_sequence().unwrap();
            sequence
                .find_clip(clip_id)
                .unwrap()
                .content
                .basic_title()
                .unwrap()
                .evaluate_for_render(
                    TimelineTime::ZERO,
                    TimelineTime::ZERO,
                    sequence.settings.frame_rate,
                    TimelineDisplaySettings::frames(0),
                    None,
                )
                .unwrap()
        };
        edit(
            &mut state,
            BasicTitle::TIMECODE_SOURCE_PATH,
            PropertyValue::Enum("custom".into()),
        )
        .unwrap();
        edit(
            &mut state,
            BasicTitle::TIMECODE_START_PATH,
            PropertyValue::Int(1800),
        )
        .unwrap();
        assert_eq!(evaluate(&state).text, "00:01:00:00");

        edit(
            &mut state,
            BasicTitle::TIMECODE_DROP_PATH,
            PropertyValue::Bool(true),
        )
        .unwrap();
        assert_eq!(evaluate(&state).text, "00:01:00;02");
        assert!(edit(
            &mut state,
            BasicTitle::TIMECODE_RATE_PATH,
            PropertyValue::Int(25)
        )
        .is_err());
        assert_eq!(evaluate(&state).text, "00:01:00;02");
        assert!(state.undo_timeline().unwrap());
        assert_eq!(evaluate(&state).text, "00:01:00:00");
        assert!(state.redo_timeline().unwrap());
        assert_eq!(evaluate(&state).text, "00:01:00;02");

        edit(
            &mut state,
            BasicTitle::TIMECODE_SOURCE_PATH,
            PropertyValue::Enum("sequence".into()),
        )
        .unwrap();
        assert_eq!(evaluate(&state).text, "00:00:00:00");
        assert!(state.undo_timeline().unwrap());
        assert_eq!(evaluate(&state).text, "00:01:00;02");

        edit(
            &mut state,
            BasicTitle::TIMECODE_BOX_PATH,
            PropertyValue::Bool(false),
        )
        .unwrap();
        assert_eq!(evaluate(&state).appearance.background_opacity, 0.0);
        assert!(state.undo_timeline().unwrap());
        assert_eq!(evaluate(&state).appearance.background_opacity, 1.0);

        let original_to_hide = |state: &AppState| {
            state
                .active_sequence()
                .unwrap()
                .find_clip(clip_id)
                .unwrap()
                .content
                .basic_title()
                .unwrap()
                .timecode_original_media_to_hide()
                .unwrap()
        };
        edit(
            &mut state,
            BasicTitle::TIMECODE_MEDIA_CLIP_PATH,
            PropertyValue::VisualSource(VisualSourceReference::Clip {
                clip_id: media_id,
                retime: Default::default(),
            }),
        )
        .unwrap();
        edit(
            &mut state,
            BasicTitle::TIMECODE_COMPOSITE_ORIGINAL_PATH,
            PropertyValue::Bool(false),
        )
        .unwrap();
        assert_eq!(original_to_hide(&state), Some(media_id));
        assert_eq!(evaluate(&state).appearance.background_opacity, 1.0);
        assert!(state.undo_timeline().unwrap());
        assert_eq!(original_to_hide(&state), None);
    }

    #[test]
    fn dispatch_visual_effect_parameter_noop_is_rejected_without_undo_history() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let (effect_id, _, parameter, initial_value) =
            add_default_effect_with_first_property(&mut state, EffectType::GaussianBlur);

        let error = state
            .dispatch_action(visual_effect_set_parameter_value_action(
                VisualEffectSetParameterValuePayload {
                    clip_id,
                    effect_id,
                    write: ParameterValueWrite::Value { parameter, value: initial_value },
                },
            ))
            .expect_err("no-op parameter edit must not report success");

        assert_action_not_executed(error, "visual_effect_set_parameter_value");
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_visual_effect_parameter_rejects_stale_address_without_undo() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let (effect_id, _, mut parameter, initial_value) =
            add_default_effect_with_first_property(&mut state, EffectType::GaussianBlur);
        parameter.parameter_id = mondrian_core::ParameterId::new_static("mondrian.test.missing");

        let err = state
            .dispatch_action(visual_effect_set_parameter_value_action(
                VisualEffectSetParameterValuePayload {
                    clip_id,
                    effect_id,
                    write: ParameterValueWrite::Value { parameter, value: initial_value },
                },
            ))
            .expect_err("missing effect property should reject mutation");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_visual_effect_removes_effect_instance() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let remove_effect: mondrian_effects::EffectNode =
            mondrian_effects::EffectNodeExt::with_defaults(EffectType::GaussianBlur);
        let keep_effect: mondrian_effects::EffectNode =
            mondrian_effects::EffectNodeExt::with_defaults(EffectType::Sharpen);
        let remove_id = remove_effect.id;
        let keep_id = keep_effect.id;
        let clip = &mut state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0]
            .clips[0];
        clip.add_effect_node(remove_effect);
        clip.add_effect_node(keep_effect);

        state
            .dispatch_action(visual_effect_remove_action(VisualEffectTargetPayload {
                clip_id,
                effect_id: remove_id,
            }))
            .expect("dispatch remove effect");

        let effects = &state.active_sequence().expect("sequence").video_tracks[0].clips[0].effects;
        assert_eq!(effects.len(), 1);
        assert_eq!(effects[0].id, keep_id);
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_visual_effect_remove_preserves_locked_track() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let effect: mondrian_effects::EffectNode =
            mondrian_effects::EffectNodeExt::with_defaults(EffectType::GaussianBlur);
        let effect_id = effect.id;
        let sequence = state.active_sequence_mut_uncommitted().expect("sequence");
        sequence.video_tracks[0].clips[0].add_effect_node(effect);
        sequence.video_tracks[0].is_locked = true;

        let err = state
            .dispatch_action(visual_effect_remove_action(VisualEffectTargetPayload {
                clip_id,
                effect_id,
            }))
            .expect_err("locked track should reject effect removal");

        assert!(matches!(err, MondrianError::TrackLocked { .. }));
        let effects = &state.active_sequence().expect("sequence").video_tracks[0].clips[0].effects;
        assert_eq!(effects.len(), 1);
        assert_eq!(effects[0].id, effect_id);
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_visual_effect_reorders_by_stable_anchor_with_undo_snapshot() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let first: mondrian_effects::EffectNode =
            mondrian_effects::EffectNodeExt::with_defaults(EffectType::GaussianBlur);
        let second: mondrian_effects::EffectNode =
            mondrian_effects::EffectNodeExt::with_defaults(EffectType::Sharpen);
        let third: mondrian_effects::EffectNode =
            mondrian_effects::EffectNodeExt::with_defaults(EffectType::BasicCorrection);
        let first_id = first.id;
        let second_id = second.id;
        let third_id = third.id;
        let clip = &mut state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0]
            .clips[0];
        clip.add_effect_node(first);
        clip.add_effect_node(second);
        clip.add_effect_node(third);

        state
            .dispatch_action(visual_effect_reorder_action(VisualEffectReorderPayload {
                clip_id,
                effect_id: first_id,
                placement: EffectRelativePlacement::After(third_id),
            }))
            .expect("dispatch reorder effects");

        let effects = &state.active_sequence().expect("sequence").video_tracks[0].clips[0].effects;
        assert_eq!(
            effects.iter().map(|effect| effect.id).collect::<Vec<_>>(),
            vec![second_id, third_id, first_id]
        );
        assert!(state.can_undo_action());

        assert!(state.undo_timeline().expect("undo reorder effects"));
        let effects = &state.active_sequence().expect("sequence").video_tracks[0].clips[0].effects;
        assert_eq!(
            effects.iter().map(|effect| effect.id).collect::<Vec<_>>(),
            vec![first_id, second_id, third_id]
        );
    }

    #[test]
    fn dispatch_visual_effect_reorder_rejects_stale_anchor_without_undo() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let effect: mondrian_effects::EffectNode =
            mondrian_effects::EffectNodeExt::with_defaults(EffectType::GaussianBlur);
        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].clips[0]
            .add_effect_node(effect);

        let effect_id =
            state.active_sequence().expect("sequence").video_tracks[0].clips[0].effects[0].id;
        let err = state
            .dispatch_action(visual_effect_reorder_action(VisualEffectReorderPayload {
                clip_id,
                effect_id,
                placement: EffectRelativePlacement::After(EffectId::new()),
            }))
            .expect_err("stale Effect anchor should reject reorder");

        assert!(matches!(err, MondrianError::WorkflowStepFailed { .. }));
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_visual_effect_reorder_preserves_locked_track() {
        let (mut state, _, clip_id) = state_with_two_video_tracks();
        let first: mondrian_effects::EffectNode =
            mondrian_effects::EffectNodeExt::with_defaults(EffectType::GaussianBlur);
        let second: mondrian_effects::EffectNode =
            mondrian_effects::EffectNodeExt::with_defaults(EffectType::Sharpen);
        let first_id = first.id;
        let second_id = second.id;
        let sequence = state.active_sequence_mut_uncommitted().expect("sequence");
        sequence.video_tracks[0].clips[0].add_effect_node(first);
        sequence.video_tracks[0].clips[0].add_effect_node(second);
        sequence.video_tracks[0].is_locked = true;

        let err = state
            .dispatch_action(visual_effect_reorder_action(VisualEffectReorderPayload {
                clip_id,
                effect_id: first_id,
                placement: EffectRelativePlacement::After(second_id),
            }))
            .expect_err("locked track should reject effect reorder");

        assert!(matches!(err, MondrianError::TrackLocked { .. }));
        let effects = &state.active_sequence().expect("sequence").video_tracks[0].clips[0].effects;
        assert_eq!(
            effects.iter().map(|effect| effect.id).collect::<Vec<_>>(),
            vec![first_id, second_id]
        );
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_copy_paste_actions_use_animation_keyframe_clipboard() {
        let (mut state, track_id, clip_id) = state_with_two_video_tracks();
        let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
        state.selection.selected_clips = vec![selection];
        let tb = state.active_sequence().expect("sequence").time_base();
        let source_time = tt(4, tb);
        let destination_time = tt(8, tb);
        state
            .mutate_clip_property(
                selection,
                PropertyMutation::SetKeyframe {
                    path: Transform2D::OPACITY_PATH.to_string(),
                    keyframe: mondrian_core::automation::Keyframe::linear(
                        source_time,
                        PropertyValue::Float(0.25),
                    ),
                },
                "seed opacity keyframe",
            )
            .expect("seed keyframe");
        let keyframe_selection = opacity_keyframe_selection(&state, clip_id, source_time);
        state.set_animation_keyframe_selection(vec![keyframe_selection]);
        state.seek(18).expect("seek");

        state
            .dispatch_action(mondrian_editor_state::Action::Copy)
            .expect("copy keyframe");
        state
            .dispatch_action(mondrian_editor_state::Action::Paste)
            .expect("paste keyframe");

        let property = state
            .clip_snapshot(selection)
            .and_then(|clip| clip.property_bag().ok())
            .and_then(|bag| bag.property(Transform2D::OPACITY_PATH).cloned())
            .expect("opacity property");
        let pasted = property.keyframe_at(destination_time).expect("pasted keyframe");
        assert_eq!(pasted.value, PropertyValue::Float(0.25));
        assert!(state.has_animation_clipboard());
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_key_paste_without_target_never_inserts_previous_clip_copy() {
        let (mut state, track_id, clip_id) = state_with_two_video_tracks();
        let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
        state.selection.selected_clips = vec![selection];
        state
            .dispatch_action(mondrian_editor_state::Action::Copy)
            .expect("copy clip first");
        let tb = state.active_sequence().expect("sequence").time_base();
        let times = [tt(4, tb), tt(8, tb)];
        for (time, value) in times.into_iter().zip([0.25, 0.75]) {
            state
                .mutate_clip_property(
                    selection,
                    PropertyMutation::SetKeyframe {
                        path: Transform2D::OPACITY_PATH.into(),
                        keyframe: mondrian_core::automation::Keyframe::linear(
                            time,
                            PropertyValue::Float(value),
                        ),
                    },
                    "seed copied key group",
                )
                .expect("seed key");
        }
        state.set_animation_keyframe_selection(
            times
                .into_iter()
                .map(|time| opacity_keyframe_selection(&state, clip_id, time))
                .collect(),
        );
        state
            .dispatch_action(mondrian_editor_state::Action::Copy)
            .expect("copy key group");
        assert!(state.has_animation_clipboard());
        state.selection.selected_clips.clear();
        state.seek(50).expect("seek to free clip paste position");
        let original = state.active_sequence().expect("original").clone();
        let generation = state.project_author_generation();
        let history = state.authoring_history().expect("history").diagnostics();
        let result = state.dispatch_action(mondrian_editor_state::Action::Paste);
        assert_eq!(
            state.active_sequence().expect("after refused key paste").video_tracks[0]
                .clips
                .len(),
            original.video_tracks[0].clips.len(),
            "key paste must never insert a previously copied clip when its target is absent"
        );
        assert!(
            result.is_err(),
            "key paste without a target must be refused"
        );
        assert!(!state.can_paste_from_app_clipboard());
        assert!(state
            .active_sequence()
            .expect("unchanged author state")
            .author_state_eq_ignoring_revision(&original));
        assert_eq!(state.project_author_generation(), generation);
        assert_eq!(
            state.authoring_history().expect("history").diagnostics(),
            history
        );
        assert!(state.selection.selected_clips.is_empty());
        assert!(
            state.has_animation_clipboard(),
            "refusal preserves the copied keys"
        );
    }

    #[test]
    fn dispatch_key_group_clipboard_switches_intent_and_roundtrips_history() {
        use mondrian_core::InterpolationType;
        for mode in [
            InterpolationType::AutoBezier,
            InterpolationType::ContinuousBezier,
        ] {
            let mut sequence = Sequence::new("clipboard group history");
            let tb = sequence.time_base();
            let title = Clip::new_basic_title("Clipboard", "Arial", tt(10, tb), tt(40, tb))
                .expect("self-contained title");
            let clip_id = title.id;
            let track_id = sequence.video_tracks[0].id;
            sequence.video_tracks[0].add_clip(title).expect("title clip");
            let mut state = AppState::new();
            state.test_set_sequence(Some(sequence));
            let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
            state.selection.selected_clips = vec![selection];
            state.dispatch_action(mondrian_editor_state::Action::Copy).expect("copy clips");
            assert_eq!(state.active_clipboard_kind(), Some(AppClipboardKind::Clips));
            let times = [tt(4, tb), tt(8, tb), tt(12, tb)];
            for (time, value) in times.into_iter().zip([0.2, 0.7, 0.3]) {
                state
                    .mutate_clip_property(
                        selection,
                        PropertyMutation::SetKeyframe {
                            path: Transform2D::OPACITY_PATH.into(),
                            keyframe: mondrian_core::automation::Keyframe::from_preset(
                                time,
                                PropertyValue::Float(value),
                                mode,
                            ),
                        },
                        "seed group",
                    )
                    .expect("seed constrained key");
            }
            state.set_animation_keyframe_selection(
                times
                    .into_iter()
                    .map(|time| opacity_keyframe_selection(&state, clip_id, time))
                    .collect(),
            );
            let original = state.active_sequence().expect("original").clone();
            let original_property = state
                .clip_snapshot(selection)
                .expect("title")
                .property_bag()
                .expect("bag")
                .property(Transform2D::OPACITY_PATH)
                .expect("opacity")
                .clone();
            let original_keys: Vec<_> = times
                .into_iter()
                .map(|time| original_property.keyframe_at(time).expect("original key"))
                .collect();
            let generation = state.project_author_generation();
            state
                .dispatch_action(mondrian_editor_state::Action::Copy)
                .expect("copy key group");
            assert_eq!(
                state.active_clipboard_kind(),
                Some(AppClipboardKind::AnimationKeyframes)
            );
            assert!(state.has_animation_clipboard() && !state.has_clip_clipboard());
            assert_eq!(state.project_author_generation(), generation);
            state.active_sequence_mut_uncommitted().expect("lock fixture").video_tracks[0]
                .is_locked = true;
            let locked = state.active_sequence().expect("locked source").clone();
            let history = state.authoring_history().expect("history").diagnostics();
            assert!(!state.can_paste_from_app_clipboard());
            state
                .dispatch_action(mondrian_editor_state::Action::Paste)
                .expect_err("locked key target refuses paste");
            assert!(state
                .active_sequence()
                .expect("refused source")
                .author_state_eq_ignoring_revision(&locked));
            assert_eq!(state.project_author_generation(), generation);
            assert_eq!(
                state.authoring_history().expect("history").diagnostics(),
                history
            );
            assert!(state.has_animation_clipboard() && !state.has_clip_clipboard());
            state.active_sequence_mut_uncommitted().expect("unlock fixture").video_tracks[0]
                .is_locked = false;
            state.seek(26).expect("paste at clip-local frame sixteen");
            state
                .dispatch_action(mondrian_editor_state::Action::Paste)
                .expect("paste group");
            assert_eq!(state.project_author_generation(), generation + 1);
            let edited = state.active_sequence().expect("edited").clone();
            let bag = state.clip_snapshot(selection).expect("title").property_bag().expect("bag");
            let property = bag.property(Transform2D::OPACITY_PATH).expect("opacity");
            for (source, frame) in original_keys.iter().zip([16, 20, 24]) {
                let key = property.keyframe_at(tt(frame, tb)).expect("pasted group key");
                assert_ne!(key.id, source.id);
                assert_eq!(key.value, source.value);
                assert_eq!(
                    mondrian_core::automation::interpolation_mode_from_keyframe(
                        key.interp_in,
                        key.interp_out,
                        key.temporal_flags,
                    ),
                    mode
                );
            }
            assert!(state.undo_timeline().expect("single paste Undo"));
            assert!(state
                .active_sequence()
                .expect("undone")
                .author_state_eq_ignoring_revision(&original));
            let directory = tempfile::tempdir().expect("archives");
            let undone_path = directory.path().join("关键帧粘贴撤销🙂.mdp");
            state.save_project_file_as(undone_path.clone()).expect("save undone");
            assert!(state.can_redo_action());
            let mut reopened = AppState::new();
            reopened.open_project_file(undone_path).expect("fresh undone reopen");
            assert!(reopened
                .active_sequence()
                .expect("saved original")
                .author_state_eq_ignoring_revision(&original));
            assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
            assert_eq!(reopened.active_clipboard_kind(), None);
            drop(reopened);
            assert!(state.redo_timeline().expect("Redo after save"));
            assert!(state
                .active_sequence()
                .expect("redone")
                .author_state_eq_ignoring_revision(&edited));
            let edited_path = directory.path().join("关键帧粘贴重做🙂.mdp");
            state.save_project_file_as(edited_path.clone()).expect("save edited");
            drop(state);
            let mut reopened = AppState::new();
            reopened.open_project_file(edited_path).expect("fresh edited reopen");
            assert!(reopened
                .active_sequence()
                .expect("saved edited")
                .author_state_eq_ignoring_revision(&edited));
            assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
            assert_eq!(reopened.active_clipboard_kind(), None);
        }
    }

    #[test]
    fn dispatch_partial_stale_key_copy_preserves_clipboard() {
        assert_stale_key_copy_refused(StaleKeyCopyCase::MissingKey);
    }

    #[test]
    fn dispatch_stale_key_copy_with_missing_property_preserves_clipboard() {
        assert_stale_key_copy_refused(StaleKeyCopyCase::MissingProperty);
    }

    #[test]
    fn dispatch_fully_stale_key_copy_never_copies_clip() {
        assert_stale_key_copy_refused(StaleKeyCopyCase::AllKeys);
    }

    #[derive(Debug, Clone, Copy)]
    enum StaleKeyCopyCase {
        MissingKey,
        MissingProperty,
        AllKeys,
    }

    fn assert_stale_key_copy_refused(case: StaleKeyCopyCase) {
        let (mut state, track_id, clip_id) = state_with_two_video_tracks();
        let selection = SelectedClipRef { track_id, is_video_track: true, clip_id };
        state.selection.selected_clips = vec![selection];
        state
            .dispatch_action(mondrian_editor_state::Action::Copy)
            .expect("copy clips first");
        let tb = state.active_sequence().expect("sequence").time_base();
        let times = [tt(4, tb), tt(8, tb)];
        for (time, value) in times.into_iter().zip([0.25, 0.75]) {
            state
                .mutate_clip_property(
                    selection,
                    PropertyMutation::SetKeyframe {
                        path: Transform2D::OPACITY_PATH.into(),
                        keyframe: mondrian_core::automation::Keyframe::linear(
                            time,
                            PropertyValue::Float(value),
                        ),
                    },
                    "seed source keys",
                )
                .expect("seed key");
        }
        let mut selected: Vec<_> = times
            .into_iter()
            .map(|time| opacity_keyframe_selection(&state, clip_id, time))
            .collect();
        state.set_animation_keyframe_selection(selected.clone());
        state
            .dispatch_action(mondrian_editor_state::Action::Copy)
            .expect("capture valid group");
        let clipboard = |state: &AppState| match &state.clipboard {
            Some(crate::app::AppClipboard::AnimationKeyframes(clipboard)) => Some(
                clipboard
                    .entries
                    .iter()
                    .map(|entry| {
                        (
                            entry.property.clone(),
                            entry.relative_time,
                            entry.source_channel_count,
                            entry.channel_keyframes.clone(),
                        )
                    })
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        };
        let original_clipboard = clipboard(&state);
        match case {
            StaleKeyCopyCase::MissingKey => {
                selected[1].keyframe_id = mondrian_core::KeyframeId::new()
            }
            StaleKeyCopyCase::MissingProperty => {
                selected[1].property.property.animation_track_id =
                    mondrian_core::AnimationTrackId::new()
            }
            StaleKeyCopyCase::AllKeys => {
                for key in &mut selected {
                    key.keyframe_id = mondrian_core::KeyframeId::new();
                }
            }
        }
        state.set_animation_keyframe_selection(selected);
        let original_selection = state.animation_selection.selected_keyframes.clone();
        let original_sequence = state.active_sequence().expect("original").clone();
        let generation = state.project_author_generation();
        let history = state.authoring_history().expect("history").diagnostics();
        let result = state.dispatch_action(mondrian_editor_state::Action::Copy);
        assert_eq!(
            state.active_clipboard_kind(),
            Some(AppClipboardKind::AnimationKeyframes),
            "{case:?}: a key-group request cannot turn into a clip copy"
        );
        assert_eq!(clipboard(&state), original_clipboard,
            "{case:?}: a stale member must refuse the whole capture, preserving the previous clipboard");
        assert!(
            result.is_err(),
            "{case:?}: stale copy intent must report refusal"
        );
        assert_eq!(
            state.animation_selection.selected_keyframes,
            original_selection
        );
        assert!(state
            .active_sequence()
            .expect("unchanged source")
            .author_state_eq_ignoring_revision(&original_sequence));
        assert_eq!(state.project_author_generation(), generation);
        assert_eq!(
            state.authoring_history().expect("history").diagnostics(),
            history
        );
    }

    #[test]
    fn dispatch_clipboard_actions_reject_missing_selection_or_clipboard() {
        let (mut state, track_id, clip_id) = state_with_two_video_tracks();

        let copy_error = state
            .dispatch_action(mondrian_editor_state::Action::Copy)
            .expect_err("copy without selection must fail");
        let cut_error = state
            .dispatch_action(mondrian_editor_state::Action::Cut)
            .expect_err("cut without selection must fail");
        let paste_error = state
            .dispatch_action(mondrian_editor_state::Action::Paste)
            .expect_err("paste without clipboard must fail");
        assert_action_not_executed(copy_error, "copy");
        assert_action_not_executed(cut_error, "cut");
        assert_action_not_executed(paste_error, "paste");
        assert!(!state.has_animation_clipboard());
        assert!(!state.can_undo_action());

        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }];
        let paste_error = state
            .dispatch_action(mondrian_editor_state::Action::Paste)
            .expect_err("a target cannot make an empty clipboard executable");
        assert_action_not_executed(paste_error, "paste");
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_copy_paste_actions_use_clip_clipboard_when_no_keyframes_selected() {
        let (mut state, track_id, clip_id) = state_with_two_video_tracks();
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }];
        state.selection.selected_mask = Some((MaskId::new(), clip_id, track_id));
        state.animation_selection.active_property =
            Some(opacity_property_selection(&state, clip_id));
        state.seek(50).expect("seek");

        state.dispatch_action(mondrian_editor_state::Action::Copy).expect("copy clip");
        state.dispatch_action(mondrian_editor_state::Action::Paste).expect("paste clip");

        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        let clips = &sequence.video_tracks[0].clips;
        assert_eq!(clips.len(), 2);
        assert!(clips.iter().any(|clip| clip.id == clip_id && clip.position == tt(10, tb)));
        let pasted = clips.iter().find(|clip| clip.id != clip_id).expect("pasted clip");
        assert_eq!(pasted.position, tt(50, tb));
        assert_eq!(pasted.duration, tt(20, tb));
        assert_eq!(state.active_clipboard_kind(), Some(AppClipboardKind::Clips));
        assert_eq!(
            state.selection.selected_clips,
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id: pasted.id }]
        );
        assert!(state.selection.selected_mask.is_none());
        assert!(state.animation_selection.active_property.is_none());
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_cut_action_copies_and_removes_selected_clips() {
        let (mut state, track_id, clip_id) = state_with_two_video_tracks();
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }];
        state.selection.selected_mask = Some((MaskId::new(), clip_id, track_id));
        state.animation_selection.active_property =
            Some(opacity_property_selection(&state, clip_id));

        state.dispatch_action(mondrian_editor_state::Action::Cut).expect("cut clip");

        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert!(sequence.video_tracks[0].clips.is_empty());
        assert!(state.selection.selected_clips.is_empty());
        assert!(state.selection.selected_mask.is_none());
        assert!(state.animation_selection.active_property.is_none());
        assert!(state.has_clip_clipboard());
        assert_eq!(state.active_clipboard_kind(), Some(AppClipboardKind::Clips));
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_cut_action_preserves_locked_track_and_clipboard() {
        let (mut state, track_id, clip_id) = state_with_two_video_tracks();
        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].is_locked = true;
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }];

        let err = state
            .dispatch_action(mondrian_editor_state::Action::Cut)
            .expect_err("locked track should reject cut");

        assert!(matches!(err, MondrianError::TrackLocked { .. }));
        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert_eq!(sequence.video_tracks[0].clips.len(), 1);
        assert!(!state.has_clip_clipboard());
        assert_eq!(state.active_clipboard_kind(), None);
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_duplicate_action_copies_selected_clips_after_selection_end() {
        let (mut state, track_id, clip_id) = state_with_two_video_tracks();
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }];
        state.selection.selected_mask = Some((MaskId::new(), clip_id, track_id));
        state.animation_selection.active_property =
            Some(opacity_property_selection(&state, clip_id));
        state.seek(0).expect("seek");

        state
            .dispatch_action(mondrian_editor_state::Action::Duplicate)
            .expect("duplicate clip");

        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        let clips = &sequence.video_tracks[0].clips;
        assert_eq!(clips.len(), 2);
        let duplicated = clips.iter().find(|clip| clip.id != clip_id).expect("duplicate");
        assert_eq!(duplicated.position, tt(30, tb));
        assert_eq!(duplicated.duration, tt(20, tb));
        assert_eq!(state.current_frame(), 30);
        assert_eq!(
            state.selection.selected_clips,
            vec![SelectedClipRef {
                track_id,
                is_video_track: true,
                clip_id: duplicated.id,
            }]
        );
        assert!(state.selection.selected_mask.is_none());
        assert!(state.animation_selection.active_property.is_none());
        assert!(!state.has_clip_clipboard());
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_duplicate_action_rejects_missing_selection() {
        let (mut state, _, _) = state_with_two_video_tracks();

        let error = state
            .dispatch_action(mondrian_editor_state::Action::Duplicate)
            .expect_err("duplicate without selection must fail");

        assert_action_not_executed(error, "duplicate");
        let sequence = state.active_sequence().expect("sequence");
        let _tb = sequence.time_base();
        assert_eq!(sequence.video_tracks[0].clips.len(), 1);
        assert!(!state.can_undo_action());
    }

    #[test]
    fn dispatch_copy_paste_clip_actions_rebuild_linked_clip_pairs() {
        let mut state = AppState::new();
        let mut sequence = Sequence::new("linked clipboard");
        let tb = sequence.time_base();
        let video_track_id = sequence.video_tracks[0].id;
        let audio_track_id = sequence.audio_tracks[0].id;

        let mut video_clip = Clip::new(AssetId::new(), tt(10, tb), tt(20, tb)).expect("valid clip");
        let mut audio_clip = Clip::new(
            video_clip.media_asset_id().expect("video asset"),
            tt(10, tb),
            tt(20, tb),
        )
        .expect("valid clip");
        let video_clip_id = video_clip.id;
        let audio_clip_id = audio_clip.id;
        let link_group = ClipLinkGroupId::new();
        video_clip.link_group = Some(link_group);
        audio_clip.link_group = Some(link_group);
        sequence.video_tracks[0].add_clip(video_clip).expect("add video");
        sequence.audio_tracks[0].add_clip(audio_clip).expect("add audio");
        state.test_set_sequence(Some(sequence));
        state.selection.selected_clips = vec![SelectedClipRef {
            track_id: video_track_id,
            is_video_track: true,
            clip_id: video_clip_id,
        }];
        state.seek(40).expect("seek");

        state
            .dispatch_action(mondrian_editor_state::Action::Copy)
            .expect("copy linked clip");
        state
            .dispatch_action(mondrian_editor_state::Action::Paste)
            .expect("paste linked clip");

        let sequence = state.active_sequence().expect("sequence");
        let tb = sequence.time_base();
        let pasted_video = sequence.video_tracks[0]
            .clips
            .iter()
            .find(|clip| clip.id != video_clip_id)
            .expect("pasted video");
        let pasted_audio = sequence.audio_tracks[0]
            .clips
            .iter()
            .find(|clip| clip.id != audio_clip_id)
            .expect("pasted audio");
        assert_eq!(pasted_video.position, tt(40, tb));
        assert_eq!(pasted_audio.position, tt(40, tb));
        assert_eq!(pasted_video.link_group, pasted_audio.link_group);
        assert!(pasted_video.link_group.is_some());
        assert_ne!(pasted_video.link_group, Some(link_group));
        assert_eq!(
            state.selection.selected_clips,
            vec![
                SelectedClipRef {
                    track_id: video_track_id,
                    is_video_track: true,
                    clip_id: pasted_video.id,
                },
                SelectedClipRef {
                    track_id: audio_track_id,
                    is_video_track: false,
                    clip_id: pasted_audio.id,
                },
            ]
        );
        assert!(state.can_undo_action());
    }

    #[test]
    fn dispatch_rejects_action_without_an_app_state_product_interface() {
        let mut state = AppState::new();

        let error = state
            .dispatch_action(mondrian_editor_state::Action::NewProject)
            .expect_err("shell-owned action must not report product success");

        assert!(matches!(
            error,
            MondrianError::WorkflowStepFailed { ref step_id, .. }
                if step_id == "dispatch_action"
        ));
        assert!(!state.has_open_project());
    }

    #[test]
    fn dispatch_rejects_unknown_custom_namespace() {
        let mut state = AppState::new();

        let error = state
            .dispatch_action(mondrian_editor_state::Action::Custom {
                namespace: "third-party.unbound".to_owned(),
                name: "pretend-success".to_owned(),
                payload: serde_json::Value::Null,
            })
            .expect_err("unbound namespace must not report product success");

        assert!(matches!(
            error,
            MondrianError::WorkflowStepFailed { ref step_id, .. }
                if step_id == "dispatch_action"
        ));
    }

    mod channel_mixer_reset_tests {
        use super::*;
        use crate::app::product_action::{ProductAction, VisualEffectProductAction};
        use mondrian_core::effect_data::EffectNode;

        fn channel_mixer_state() -> (AppState, ClipId, EffectId) {
            let (mut state, _, clip_id) = state_with_two_video_tracks();
            let effect: mondrian_effects::EffectNode =
                mondrian_effects::EffectNodeExt::with_defaults(EffectType::ChannelMixer);
            let effect_id = effect.id;
            state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].clips[0]
                .add_effect_node(effect);
            (state, clip_id, effect_id)
        }

        fn effect_ref(state: &AppState, clip_id: ClipId, effect_id: EffectId) -> &EffectNode {
            state
                .active_sequence()
                .expect("sequence")
                .find_clip(clip_id)
                .expect("clip")
                .effects
                .iter()
                .find(|effect| effect.id == effect_id)
                .expect("effect")
        }

        fn effect_mut(
            state: &mut AppState,
            clip_id: ClipId,
            effect_id: EffectId,
        ) -> &mut EffectNode {
            state
                .active_sequence_mut_uncommitted()
                .expect("sequence")
                .find_clip_mut(clip_id)
                .expect("clip")
                .effects
                .iter_mut()
                .find(|effect| effect.id == effect_id)
                .expect("effect")
        }

        fn weight_address(effect: &EffectNode, key: &str) -> AnimationParameterAddress {
            let parameter_id = effect.effect_type.parameter_id(key).expect("weight id");
            effect
                .properties
                .unique_address_for_parameter_id(&parameter_id)
                .expect("weight address")
        }

        fn set_weight(
            state: &mut AppState,
            clip_id: ClipId,
            effect_id: EffectId,
            key: &str,
            value: f32,
        ) {
            let effect = effect_mut(state, clip_id, effect_id);
            let parameter = weight_address(effect, key);
            let mutation = effect
                .properties
                .prepare_parameter_write(
                    &ParameterValueWrite::Channels {
                        parameter,
                        channel_values: vec![(0, f64::from(value))],
                    },
                    TimelineTime::ZERO,
                )
                .expect("prepare weight write")
                .expect("weight write would change");
            effect.apply_property_mutation(mutation).expect("apply weight write");
        }

        fn set_switch(
            state: &mut AppState,
            clip_id: ClipId,
            effect_id: EffectId,
            key: &str,
            value: bool,
        ) {
            let effect = effect_mut(state, clip_id, effect_id);
            let parameter = weight_address(effect, key);
            let mutation = effect
                .properties
                .prepare_parameter_write(
                    &ParameterValueWrite::Value { parameter, value: PropertyValue::Bool(value) },
                    TimelineTime::ZERO,
                )
                .expect("prepare switch write")
                .expect("switch write would change");
            effect.apply_property_mutation(mutation).expect("apply switch write");
        }

        fn key_weight(
            state: &mut AppState,
            clip_id: ClipId,
            effect_id: EffectId,
            key: &str,
            time: TimelineTime,
            value: f32,
        ) {
            let effect = effect_mut(state, clip_id, effect_id);
            let parameter = weight_address(effect, key);
            let (path, _) =
                effect.properties.property_by_address(&parameter).expect("weight property");
            let path = path.to_owned();
            effect
                .apply_property_mutation(PropertyMutation::SetKeyframe {
                    path,
                    keyframe: mondrian_core::automation::Keyframe::from_preset(
                        time,
                        PropertyValue::Float(value),
                        mondrian_core::InterpolationType::Linear,
                    ),
                })
                .expect("key weight");
        }

        fn reset_product(clip_id: ClipId, effect_id: EffectId) -> ProductAction {
            ProductAction::VisualEffect(VisualEffectProductAction::ResetChannelMixerMatrix(
                VisualEffectTargetPayload { clip_id, effect_id },
            ))
        }

        #[test]
        fn reset_channel_mixer_matrix_is_atomic_and_undoes_once() {
            let (mut state, clip_id, effect_id) = channel_mixer_state();
            let effect = effect_ref(&state, clip_id, effect_id);
            let keys = crate::app::channel_mixer_matrix::CHANNEL_MIXER_MATRIX_KEYS;
            assert_eq!(effect.properties.iter().count(), 14);
            let mut paths = Vec::new();
            for key in keys {
                let address = weight_address(effect, key);
                let (path, property) =
                    effect.properties.property_by_address(&address).expect("weight row");
                assert_eq!(path.split('.').nth(1), Some(&effect_id.to_string()[..]));
                assert!(path.starts_with(&format!("effect.{effect_id}.")));
                assert_eq!(property.descriptor.parameter_id(), &address.parameter_id);
                paths.push(path.to_owned());
            }
            assert!(
                paths.iter().all(|path| path != &effect.effect_type.property_path("red_red")),
                "placed effects resolve weights only through definition-stable parameter ids"
            );

            set_weight(&mut state, clip_id, effect_id, "red_red", 80.0);
            set_weight(&mut state, clip_id, effect_id, "green_blue", 25.0);
            set_weight(&mut state, clip_id, effect_id, "blue_constant", -12.0);
            set_switch(&mut state, clip_id, effect_id, "monochrome", true);
            set_switch(&mut state, clip_id, effect_id, "inverse", true);
            key_weight(
                &mut state,
                clip_id,
                effect_id,
                "green_blue",
                TimelineTime::ZERO,
                17.0,
            );
            key_weight(
                &mut state,
                clip_id,
                effect_id,
                "green_blue",
                TimelineTime::new(1, 10).expect("time"),
                31.0,
            );
            let animated = effect_ref(&state, clip_id, effect_id);
            let animated_green_blue = weight_address(animated, "green_blue");
            assert!(
                animated
                    .properties
                    .property_by_address(&animated_green_blue)
                    .expect("animated weight")
                    .1
                    .is_animated(),
                "the fixture weights one animated matrix cell"
            );
            let product = reset_product(clip_id, effect_id);
            let action = product.clone().into_external_action();
            let original = state.active_sequence().expect("sequence").clone();
            let history_before = state.authoring_history().expect("history").diagnostics();
            assert!(state.product_action_availability().allows(&product));

            // A locked Track rejects both availability and dispatch without
            // changing author state or history.
            state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].is_locked =
                true;
            assert!(!state.product_action_availability().allows(&product));
            let error = state
                .dispatch_action(action.clone())
                .expect_err("locked Track must reject reset");
            assert!(matches!(error, MondrianError::TrackLocked { .. }));
            assert_eq!(
                state.authoring_history().expect("history").diagnostics(),
                history_before
            );
            state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].is_locked =
                false;
            assert!(state.product_action_availability().allows(&product));

            state
                .dispatch_action(action.clone())
                .expect("atomic channel mixer matrix reset");
            let edited = state.active_sequence().expect("sequence").clone();
            let reset_effect = effect_ref(&state, clip_id, effect_id);
            for key in keys {
                let address = weight_address(reset_effect, key);
                let property =
                    reset_effect.properties.property_by_address(&address).expect("reset weight").1;
                assert_eq!(
                    property.static_value(),
                    &property.descriptor.schema.default_value,
                    "{key} returns to its identity default"
                );
                assert!(property.is_at_default(), "{key} is at default");
                assert!(!property.is_animated(), "{key} keyframes are cleared");
                assert!(property.keyframe_at(TimelineTime::ZERO).is_none());
                assert!(property.keyframe_at(TimelineTime::new(1, 10).expect("time")).is_none());
            }
            assert_eq!(
                reset_effect
                    .properties
                    .property_by_address(&weight_address(reset_effect, "monochrome"))
                    .expect("monochrome")
                    .1
                    .evaluate(TimelineTime::ZERO),
                PropertyValue::Bool(true),
                "reset leaves Monochrome untouched"
            );
            assert_eq!(
                reset_effect
                    .properties
                    .property_by_address(&weight_address(reset_effect, "inverse"))
                    .expect("inverse")
                    .1
                    .evaluate(TimelineTime::ZERO),
                PropertyValue::Bool(true),
                "reset leaves Invert Matrix untouched"
            );
            let history_after = state.authoring_history().expect("history").diagnostics();
            assert_eq!(
                history_after.undo_entries,
                history_before.undo_entries + 1,
                "all twelve weight resets publish as one Undo entry"
            );
            assert!(!state.product_action_availability().allows(&product));
            let error = state
                .dispatch_action(action)
                .expect_err("identity weights must refuse a second reset");
            assert_action_not_executed(error, "visual_effect_reset_channel_mixer_matrix");
            assert_eq!(
                state.authoring_history().expect("history").diagnostics(),
                history_after
            );

            assert!(state.undo_timeline().expect("one Undo restores all weights and keys"));
            assert!(
                state
                    .active_sequence()
                    .expect("sequence")
                    .author_state_eq_ignoring_revision(&original),
                "one Undo restores the exact pre-reset weights, animation, and switches"
            );
            assert!(state.redo_timeline().expect("redo the atomic reset"));
            assert!(state
                .active_sequence()
                .expect("sequence")
                .author_state_eq_ignoring_revision(&edited));
        }

        #[test]
        fn reset_channel_mixer_matrix_rejects_invalid_targets_without_history() {
            // Non-ChannelMixer target.
            let (mut state, _, clip_id) = state_with_two_video_tracks();
            let blur: mondrian_effects::EffectNode =
                mondrian_effects::EffectNodeExt::with_defaults(EffectType::GaussianBlur);
            let blur_id = blur.id;
            state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].clips[0]
                .add_effect_node(blur);
            let blur_product = reset_product(clip_id, blur_id);
            assert!(!state.product_action_availability().allows(&blur_product));
            let history = state.authoring_history().expect("history").diagnostics();
            let error = state
                .dispatch_action(blur_product.into_external_action())
                .expect_err("non-ChannelMixer reset must be refused");
            assert_action_not_executed(error, "visual_effect_reset_channel_mixer_matrix");
            assert_eq!(
                state.authoring_history().expect("history").diagnostics(),
                history
            );

            // Default weights are not an executable reset.
            let (mut default_state, default_clip, default_effect) = channel_mixer_state();
            let default_product = reset_product(default_clip, default_effect);
            assert!(!default_state.product_action_availability().allows(&default_product));
            let default_history = default_state.authoring_history().expect("history").diagnostics();
            let error = default_state
                .dispatch_action(default_product.into_external_action())
                .expect_err("identity matrix must not create history");
            assert_action_not_executed(error, "visual_effect_reset_channel_mixer_matrix");
            assert_eq!(
                default_state.authoring_history().expect("history").diagnostics(),
                default_history
            );

            // Missing one of the twelve weights fails closed: availability is
            // false and dispatch does not partially apply the other eleven.
            let (mut missing_state, missing_clip, missing_effect) = channel_mixer_state();
            set_weight(
                &mut missing_state,
                missing_clip,
                missing_effect,
                "red_red",
                80.0,
            );
            {
                let effect = effect_mut(&mut missing_state, missing_clip, missing_effect);
                let address = weight_address(effect, "green_blue");
                let (path, _) =
                    effect.properties.property_by_address(&address).expect("green_blue");
                let path = path.to_owned();
                assert!(effect.properties.remove_property(&path).is_some());
            }
            let original = missing_state.active_sequence().expect("sequence").clone();
            let history = missing_state.authoring_history().expect("history").diagnostics();
            let missing_product = reset_product(missing_clip, missing_effect);
            assert!(!missing_state.product_action_availability().allows(&missing_product));
            let error = missing_state
                .dispatch_action(missing_product.into_external_action())
                .expect_err("incomplete matrix must fail closed");
            assert!(matches!(
                error,
                MondrianError::WorkflowStepFailed { ref step_id, .. }
                    if step_id == "visual_effect_reset_channel_mixer_matrix"
            ));
            assert_eq!(
                missing_state.authoring_history().expect("history").diagnostics(),
                history
            );
            assert!(missing_state
                .active_sequence()
                .expect("sequence")
                .author_state_eq_ignoring_revision(&original));
            let effect = effect_ref(&missing_state, missing_clip, missing_effect);
            assert_eq!(
                effect
                    .properties
                    .property_by_address(&weight_address(effect, "red_red"))
                    .expect("red_red")
                    .1
                    .evaluate(TimelineTime::ZERO),
                PropertyValue::Float(80.0),
                "no partial reset is applied when a weight is missing"
            );
        }
    }
}
