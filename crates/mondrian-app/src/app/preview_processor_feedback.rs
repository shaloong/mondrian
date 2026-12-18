//! Current-work projection of bounded native facts; this owns no processor.

use super::notifications::{AppNotificationFeed, AppNotificationSeverity};
use super::preview_visual_execution_task::VisualExecutionTaskKey;
use super::AppMessage;
#[cfg(any(test, feature = "validation"))]
use mondrian_effects::EffectProcessorFeedbackReceipt;
use mondrian_effects::{
    EffectProcessorNotice, EffectProcessorNoticeKind, EffectProcessorOccurrenceId,
};
use mondrian_playback::PlaybackEpoch;

/// Complete identities issued by the existing heterogeneous/scalar routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewProcessorWorkKey {
    Visual(VisualExecutionTaskKey),
    Scalar {
        sequence_id: mondrian_core::SequenceId,
        width: u32,
        height: u32,
        plan_identity: super::preview_execution::PreviewSemanticIdentity,
    },
}

/// Exact current Viewer attempt selected by the production Preview adapter.
/// Sampling this identity is not successful frame/presentation evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PreviewProcessorFeedbackScope {
    /// None retires a previous view; it is not a fabricated executed frame.
    pub(crate) key: Option<PreviewProcessorWorkKey>,
    pub(crate) generation: u64,
    pub(crate) epoch: PlaybackEpoch,
}

impl PreviewProcessorFeedbackScope {
    pub(crate) fn scalar(
        key: &super::preview_execution::PreviewOutputKey,
        generation: u64,
        epoch: PlaybackEpoch,
    ) -> Self {
        Self {
            key: Some(PreviewProcessorWorkKey::Scalar {
                sequence_id: key.sequence_id,
                width: key.width,
                height: key.height,
                plan_identity: key.plan_identity,
            }),
            generation,
            epoch,
        }
    }
}

/// An atomic bounded metadata handoff from the actual current invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreviewProcessorFeedbackUpdate {
    pub(crate) scope: PreviewProcessorFeedbackScope,
    pub(crate) feedback: mondrian_effects::EffectProcessorFeedbackBatch,
}

/// Progress scoped to an existing Preview attempt, without completion evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreviewProcessorProgressUpdate {
    pub(crate) scope: PreviewProcessorFeedbackScope,
    /// None means this exact native preparation task ended, not that its frame
    /// or GPU suffix was published. A stale task cannot clear current progress.
    pub(crate) receipt: Option<mondrian_effects::EffectProcessorProgressReceipt>,
}

/// Coalesce observations from one serial worker until the UI drains them.
#[derive(Default)]
pub(crate) struct PreviewProgressSlot {
    latest: std::sync::Mutex<Option<PreviewProcessorProgressUpdate>>,
}

impl PreviewProgressSlot {
    pub(crate) fn publish(
        &self,
        scope: PreviewProcessorFeedbackScope,
        receipt: &mondrian_effects::EffectProcessorProgressReceipt,
        notifier: &super::preview_work_notification::PreviewWorkNotifier,
    ) {
        let previous = self
            .latest
            .lock()
            .expect("Preview progress slot")
            .replace(PreviewProcessorProgressUpdate { scope, receipt: Some(receipt.clone()) });
        if previous.is_none() {
            notifier.result_became_pollable();
        }
    }

    pub(crate) fn take(&self) -> Option<PreviewProcessorProgressUpdate> {
        self.latest.lock().expect("Preview progress slot").take()
    }
}

type ProgressPublication = dyn Fn(&mondrian_effects::EffectProcessorProgressReceipt) + Send + Sync;

/// Account for and publish bounded observations from the executing processor.
pub(crate) struct PreviewProcessorProgressPublisher {
    publication: Box<ProgressPublication>,
    capacity_bytes: usize,

    question_service: Option<std::sync::Arc<dyn mondrian_effects::EffectProcessorQuestionService>>,
}
impl std::fmt::Debug for PreviewProcessorProgressPublisher {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreviewProcessorProgressPublisher")
            .field("capacity_bytes", &self.capacity_bytes)
            .finish_non_exhaustive()
    }
}
impl PreviewProcessorProgressPublisher {
    pub(crate) fn new_observer(
        question_service: Option<
            std::sync::Arc<dyn mondrian_effects::EffectProcessorQuestionService>,
        >,
        publication: impl Fn(&mondrian_effects::EffectProcessorProgressReceipt) + Send + Sync + 'static,
    ) -> std::sync::Arc<dyn mondrian_effects::EffectProcessorObserver> {
        // One pending snapshot, one producer snapshot, and one UI observation
        // can coexist. Questions retain their independent service accounting.
        let progress_bytes =
            mondrian_effects::EffectProcessorProgressReceipt::maximum_retained_bytes()
                .saturating_mul(3);
        let question_bytes =
            question_service.as_ref().map_or(0, |service| service.maximum_storage_bytes());
        let capacity_bytes = progress_bytes
            .saturating_add(std::mem::size_of::<Self>())
            .saturating_add(std::mem::size_of_val(&publication))
            .saturating_add(question_bytes);
        std::sync::Arc::new(Self {
            publication: Box::new(publication),
            capacity_bytes,
            question_service,
        })
    }
}

impl mondrian_effects::EffectProcessorObserver for PreviewProcessorProgressPublisher {
    fn maximum_storage_bytes(&self) -> usize {
        self.capacity_bytes
    }
    fn observe(&self, receipt: &mondrian_effects::EffectProcessorProgressReceipt) {
        (self.publication)(receipt);
    }
    fn question_service(&self) -> Option<&dyn mondrian_effects::EffectProcessorQuestionService> {
        self.question_service.as_deref()
    }
}

/// In-session observational state. Canonical Effects retention is carried as
/// evidence; no UI reference keeps an evicted private instance alive.
#[derive(Debug, Default)]
pub(crate) struct PreviewProcessorFeedbackState {
    scope: Option<PreviewProcessorFeedbackScope>,
    feedback: mondrian_effects::EffectProcessorFeedbackBatch,
    gui_action_serials: [(Option<mondrian_core::EffectProcessorOwnerId>, u64);
        mondrian_effects::EFFECT_PROCESSOR_FEEDBACK_SLOTS],
    live: Option<PreviewProcessorProgressUpdate>,
    ended: Option<(
        PreviewProcessorFeedbackScope,
        mondrian_core::EffectProcessorOwnerId,
        u64,
    )>,
}

impl PreviewProcessorFeedbackState {
    pub(crate) fn presented_parameter_presentation(
        &self,
        occurrence: impl Into<EffectProcessorOccurrenceId>,
        presented_origin: impl FnOnce() -> Option<crate::openfx_host::OpenFxNativeFrameIdentity>,
    ) -> Option<&[mondrian_effects::EffectProcessorParameterPresentation]> {
        let occurrence = occurrence.into();
        let receipt = self.feedback.iter().find(|receipt| {
            receipt.frame_output.contributes_to_frame()
                && receipt.occurrence_id() == occurrence
                && receipt.feedback.snapshot.parameter_presentation().is_some()
        })?;
        let origin =
            crate::openfx_host::OpenFxNativeFrameIdentity::from_feedback(&receipt.feedback);
        if origin.is_some() && origin == presented_origin() {
            receipt.feedback.snapshot.parameter_presentation()
        } else {
            None
        }
    }

    /// Observe the existing current result of the exact original native call.
    /// No raster copy, frame interpretation, alternate task or completion store.
    #[cfg(feature = "validation")]
    pub(crate) fn validation_question_completion(
        &self,
        scope: PreviewProcessorFeedbackScope,
        question: &mondrian_effects::EffectProcessorQuestionReceipt,
        effect: mondrian_core::EffectId,
    ) -> Option<&EffectProcessorFeedbackReceipt> {
        if self.scope != Some(scope) {
            return None;
        }
        self.feedback.iter().find(|receipt| {
            receipt.occurrence_id() == effect.into()
                && receipt.preparation == question.preparation
                && receipt.provider_revision == question.provider_revision
                && receipt.feedback.owner == question.question.owner
                && receipt.feedback.origin == question.question.origin
                && receipt.feedback.snapshot.native_owner() == question.question.id.native_owner()
                && receipt.feedback.snapshot.invocation() == question.question.id.invocation()
        })
    }

    /// Observe a bank-bound idle GUI action only for an already observed exact
    /// parent/native owner, recipe, input format and extent. No old frame scope
    /// is promoted to current execution or presentation evidence.
    pub(crate) fn observe_gui_action(
        &mut self,
        action: mondrian_effects::EffectProcessorGuiActionReceipt,
        feed: &mut AppNotificationFeed,
    ) -> bool {
        let receipt = &action.receipt;
        let Some((index, previous)) = self.feedback.iter().enumerate().find(|(_, old)| {
            old.preparation == receipt.preparation
                && old.provider_revision == receipt.provider_revision
                && old.feedback.owner == receipt.feedback.owner
                && old.feedback.origin == receipt.feedback.origin
        }) else {
            return false;
        };
        if action.action_serial == 0
            || receipt.retention != mondrian_effects::EffectProcessorRetention::Retained
            || previous.retention != mondrian_effects::EffectProcessorRetention::Retained
            || previous.feedback.snapshot.native_owner() != receipt.feedback.snapshot.native_owner()
            || previous.feedback.snapshot.invocation() != receipt.feedback.snapshot.invocation()
            || previous.feedback.snapshot.persistent_revision()
                > receipt.feedback.snapshot.persistent_revision()
            || (self.gui_action_serials[index].0 == Some(receipt.feedback.owner)
                && self.gui_action_serials[index].1 >= action.action_serial)
        {
            return false;
        }
        for notice in receipt.feedback.snapshot.notices() {
            publish_notice(
                feed,
                receipt.occurrence_id(),
                receipt.feedback.owner,
                notice,
                "gui_action",
            );
        }
        if let Some(notice) = receipt.feedback.snapshot.persistent()
            && previous.feedback.snapshot.persistent_revision()
                < receipt.feedback.snapshot.persistent_revision()
        {
            publish_notice(
                feed,
                receipt.occurrence_id(),
                receipt.feedback.owner,
                notice,
                "gui_action_persistent",
            );
        }
        self.gui_action_serials[index] = (Some(receipt.feedback.owner), action.action_serial);
        self.feedback.replace_current(action.receipt)
    }

    /// Only exact current Runtime work may expose an executing observation.
    /// Author/epoch/provider/actual-owner/request/revision checks precede UI.
    pub(crate) fn observe_progress(
        &mut self,
        update: PreviewProcessorProgressUpdate,
        active_epoch: PlaybackEpoch,
    ) -> bool {
        if update.scope.epoch != active_epoch
            || update.scope.key.is_none()
            || self.scope.is_some_and(|old| {
                old.epoch == active_epoch && old.generation > update.scope.generation
            })
            || self.live.as_ref().is_some_and(|old| {
                old.scope.epoch == active_epoch && old.scope.generation > update.scope.generation
            })
        {
            return false;
        }
        let Some(receipt) = &update.receipt else {
            if self.live.as_ref().is_some_and(|live| live.scope == update.scope) {
                self.ended =
                    self.live.as_ref().and_then(|live| live.receipt.as_ref()).map(|receipt| {
                        (
                            update.scope,
                            receipt.progress.owner,
                            receipt.progress.invocation,
                        )
                    });
                self.live = None;
                return true;
            }
            return false;
        };
        if receipt.progress.owner.0.is_nil()
            || receipt.progress.native_owner == 0
            || receipt.progress.invocation == 0
            || receipt.progress.revision == 0
            || self.ended.is_some_and(|(scope, owner, invocation)| {
                scope == update.scope
                    && owner == receipt.progress.owner
                    && invocation >= receipt.progress.invocation
            })
            || self.feedback.iter().any(|old| {
                old.occurrence_id() == receipt.preparation.occurrence_id
                    && (old.provider_revision > receipt.provider_revision
                        || (old.provider_revision == receipt.provider_revision
                            && old.feedback.owner == receipt.progress.owner
                            && old.feedback.snapshot.invocation() >= receipt.progress.invocation))
            })
        {
            return false;
        }
        if let Some(old) = self.live.as_ref().and_then(|live| live.receipt.as_ref())
            && old.preparation.occurrence_id == receipt.preparation.occurrence_id
            && (old.provider_revision > receipt.provider_revision
                || (old.progress.owner == receipt.progress.owner
                    && (old.progress.native_owner != receipt.progress.native_owner
                        || old.progress.invocation > receipt.progress.invocation
                        || (old.progress.invocation == receipt.progress.invocation
                            && old.progress.revision >= receipt.progress.revision))))
        {
            return false;
        }
        self.live = Some(update);
        true
    }

    pub(crate) fn active_progress(
        &self,
    ) -> Option<&mondrian_effects::EffectProcessorProgressReceipt> {
        self.live
            .as_ref()?
            .receipt
            .as_ref()
            .filter(|receipt| receipt.progress.progress.active())
    }

    /// Project only the adapter's exact current scope. Stale native generations
    /// never overwrite current state or publish new notifications.
    pub(crate) fn observe(
        &mut self,
        update: PreviewProcessorFeedbackUpdate,
        active_epoch: PlaybackEpoch,
        feed: &mut AppNotificationFeed,
    ) -> bool {
        if update.scope.epoch != active_epoch
            || (update.scope.key.is_none() && !update.feedback.is_empty())
            || self.scope.is_some_and(|old| {
                old.epoch == active_epoch && old.generation > update.scope.generation
            })
            || update.feedback.iter().any(|receipt| {
                self.feedback.iter().any(|old| {
                    old.occurrence_id() == receipt.occurrence_id()
                        && old.provider_revision == receipt.provider_revision
                        && old.feedback.owner == receipt.feedback.owner
                        && (old.feedback.snapshot.invocation()
                            > receipt.feedback.snapshot.invocation()
                            || old.feedback.snapshot.persistent_revision()
                                > receipt.feedback.snapshot.persistent_revision()
                            || old.feedback.snapshot.progress().is_some_and(|old_progress| {
                                receipt.feedback.snapshot.progress().is_some_and(|progress| {
                                    old_progress.generation() > progress.generation()
                                })
                            }))
                })
            })
        {
            return false;
        }
        // A current completion supplies the whole view. Removing receipts
        // can change it without advancing the scope or publishing a notice.
        let same_scope = self.scope == Some(update.scope);
        let changed = self.publish_feedback_notices(&update.feedback, feed)
            || !same_scope
            || self.feedback.len() != update.feedback.len();
        if changed {
            if self.live.as_ref().is_some_and(|live| {
                live.scope != update.scope
                    || live.receipt.as_ref().is_some_and(|progress| {
                        update.feedback.iter().any(|receipt| {
                            receipt.feedback.owner == progress.progress.owner
                                && receipt.feedback.snapshot.invocation()
                                    >= progress.progress.invocation
                        })
                    })
            }) {
                self.live = None;
            }
            self.scope = Some(update.scope);
            let old_actions = self.gui_action_serials;
            self.gui_action_serials = std::array::from_fn(|index| {
                update.feedback.iter().nth(index).map_or((None, 0), |receipt| {
                    old_actions
                        .iter()
                        .find(|(owner, _)| *owner == Some(receipt.feedback.owner))
                        .copied()
                        .unwrap_or((Some(receipt.feedback.owner), 0))
                })
            });
            self.feedback = update.feedback;
        }
        changed
    }

    /// Publish facts from an accepted preparation after its composition handoff.
    /// Current progress, GUI binding and retained receipts still follow current work.
    pub(crate) fn observe_completed_preparation(
        &self,
        update: &PreviewProcessorFeedbackUpdate,
        active_epoch: PlaybackEpoch,
        feed: &mut AppNotificationFeed,
    ) -> bool {
        if update.scope.epoch != active_epoch
            || !matches!(update.scope.key, Some(PreviewProcessorWorkKey::Visual(_)))
            || self.scope.is_some_and(|old| {
                old.epoch == active_epoch && old.generation > update.scope.generation
            })
        {
            return false;
        }
        self.publish_feedback_notices(&update.feedback, feed)
    }

    fn publish_feedback_notices(
        &self,
        feedback: &mondrian_effects::EffectProcessorFeedbackBatch,
        feed: &mut AppNotificationFeed,
    ) -> bool {
        let mut changed = false;
        for receipt in feedback.iter() {
            let previous = self.feedback.iter().find(|old| {
                old.occurrence_id() == receipt.occurrence_id()
                    && old.provider_revision == receipt.provider_revision
                    && old.feedback.owner == receipt.feedback.owner
            });
            if previous.is_some_and(|old| {
                old.feedback.snapshot.invocation() >= receipt.feedback.snapshot.invocation()
            }) {
                continue;
            }
            changed = true;
            for notice in receipt.feedback.snapshot.notices() {
                publish_notice(
                    feed,
                    receipt.occurrence_id(),
                    receipt.feedback.owner,
                    notice,
                    "transient",
                );
            }
            // Persistent errors remain a typed Viewer-unavailable state. Their
            // informational toast is secondary and never retires the owner.
            if let Some(notice) = receipt.feedback.snapshot.persistent()
                && previous.is_none_or(|old| {
                    old.feedback.snapshot.persistent_revision()
                        < receipt.feedback.snapshot.persistent_revision()
                })
            {
                publish_notice(
                    feed,
                    receipt.occurrence_id(),
                    receipt.feedback.owner,
                    notice,
                    "persistent",
                );
            }
        }
        changed
    }
}

fn publish_notice(
    feed: &mut AppNotificationFeed,
    occurrence: mondrian_effects::EffectProcessorOccurrenceId,
    owner: mondrian_core::EffectProcessorOwnerId,
    notice: &EffectProcessorNotice,
    source: &str,
) {
    let severity = match notice.kind() {
        EffectProcessorNoticeKind::Information => AppNotificationSeverity::Information,
        EffectProcessorNoticeKind::Warning => AppNotificationSeverity::Warning,
        EffectProcessorNoticeKind::Error => AppNotificationSeverity::Error,
        EffectProcessorNoticeKind::Log | EffectProcessorNoticeKind::Fatal => return,
    };
    // Stable occurrence/owner/notice identity coalesces repeated plugin text;
    // these diagnostic IDs are never shown to the user or authoring authority.
    let key = format!(
        "processor:{occurrence}:{owner}:{source}:{:?}:{}",
        notice.kind(),
        notice.id()
    );
    feed.publish(
        key,
        severity,
        AppMessage::new("notification-native-processor").with_text("message", notice.text()),
    );
}

impl super::AppState {
    /// Publish the completed read-only action without replacing render feedback.
    pub(crate) fn publish_openfx_overlay_feedback(
        &mut self,
        occurrence: mondrian_effects::EffectProcessorOccurrenceId,
        report: crate::openfx_host::OpenFxOverlayFeedback,
        publish_persistent: bool,
    ) -> bool {
        let owner = report.feedback.owner;
        let snapshot = report.feedback.snapshot;
        let previous = self.notifications.iter().last().map(|notice| notice.id);
        for notice in snapshot.notices() {
            publish_notice(
                &mut self.notifications,
                occurrence,
                owner,
                notice,
                "overlay",
            );
        }
        if publish_persistent && let Some(notice) = snapshot.persistent() {
            publish_notice(
                &mut self.notifications,
                occurrence,
                owner,
                notice,
                "overlay-persistent",
            );
        }
        self.notifications.iter().last().map(|notice| notice.id) != previous
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use mondrian_core::{EffectId, EffectProcessorOwnerId};
    use mondrian_effects::{
        EffectFloatProcessorPreparation, EffectProcessorExecutionOrigin, EffectProcessorFeedback,
        EffectProcessorFeedbackBatch, EffectProcessorFeedbackSnapshot, EffectProcessorRetention,
    };

    fn epochs() -> (PlaybackEpoch, PlaybackEpoch) {
        let sequence = mondrian_timeline::Sequence::new("native feedback observation");
        let mut engine =
            mondrian_playback::PlaybackEngine::new(sequence.time_base(), Default::default())
                .expect("actual transport owner");
        let first = engine.snapshot().epoch;
        let binding = mondrian_playback::PlaybackTimelineBinding::new(
            Some(sequence.id),
            1,
            sequence.time_base(),
            100,
        )
        .expect("canonical timeline binding");
        let next = engine
            .seek_timeline(
                binding,
                mondrian_core::FramePosition::new(0, sequence.time_base()),
                mondrian_playback::MonotonicTimestamp::ZERO,
            )
            .expect("actual epoch transition")
            .epoch;
        assert_ne!(first, next);
        (first, next)
    }
    fn scope(epoch: PlaybackEpoch, generation: u64) -> PreviewProcessorFeedbackScope {
        PreviewProcessorFeedbackScope {
            key: Some(PreviewProcessorWorkKey::Visual(
                VisualExecutionTaskKey::from_complete_semantic_fingerprint([7; 32]),
            )),
            generation,
            epoch,
        }
    }
    fn receipt(
        effect_id: EffectId,
        owner: EffectProcessorOwnerId,
        invocation: u64,
        revision: u64,
        persistent: Option<EffectProcessorNotice>,
        notices: Vec<EffectProcessorNotice>,
        retention: EffectProcessorRetention,
    ) -> EffectProcessorFeedbackReceipt {
        EffectProcessorFeedbackReceipt {
            preparation: EffectFloatProcessorPreparation {
                input_role: mondrian_effects::EffectFloatProcessorInputRole::SingleImage,
                occurrence_id: effect_id.into(),
                width: 1,
                height: 1,
                format: mondrian_effects::EffectValueFormat::new(
                    mondrian_effects::EffectWorkingPrecision::Float32,
                    mondrian_effects::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),

                project_geometry: None,
            },
            provider_revision: 3,
            retention,
            frame_output: mondrian_effects::EffectProcessorFrameOutput::Raster,
            feedback: EffectProcessorFeedback {
                owner,
                origin: EffectProcessorExecutionOrigin::InProcess,
                snapshot: EffectProcessorFeedbackSnapshot::new(
                    1, invocation, revision, persistent, None, notices,
                )
                .expect("actual bounded lifecycle"),
            },
        }
    }
    fn update(
        scope: PreviewProcessorFeedbackScope,
        receipt: EffectProcessorFeedbackReceipt,
    ) -> PreviewProcessorFeedbackUpdate {
        let mut feedback = EffectProcessorFeedbackBatch::new();
        feedback.push(receipt).expect("admitted slot");
        PreviewProcessorFeedbackUpdate { scope, feedback }
    }
    fn notice(kind: EffectProcessorNoticeKind, text: &str) -> EffectProcessorNotice {
        EffectProcessorNotice::new(kind, text.to_owned(), "native-operation".to_owned())
            .expect("complete authored UTF-8")
    }

    #[test]
    fn presented_choice_feedback_requires_the_exact_native_frame() {
        use mondrian_effects::{EffectProcessorChoiceOption, EffectProcessorParameterPresentation};
        let (epoch, _) = epochs();
        let effect = EffectId::new();
        let mut current = receipt(
            effect,
            EffectProcessorOwnerId::new(),
            1,
            0,
            None,
            vec![],
            EffectProcessorRetention::Retained,
        );
        current.frame_output = mondrian_effects::EffectProcessorFrameOutput::Raster;
        current.feedback.origin =
            mondrian_effects::EffectProcessorExecutionOrigin::SupervisedChild {
                process_id: std::num::NonZeroU32::new(1).unwrap(),
            };
        current
            .feedback
            .snapshot
            .set_parameter_presentation(Box::new([EffectProcessorParameterPresentation {
                enabled: None,
                group_secret: None,
                show_time_marker: None,
                target: mondrian_effects::EffectProcessorPresentationTarget::Parameter(
                    "mode".into(),
                ),
                options: Box::new([EffectProcessorChoiceOption {
                    key: "stable".into(),
                    label: "Live caption".into(),
                    display_rank: None,
                }]),
            }]))
            .unwrap();
        let origin =
            crate::openfx_host::OpenFxNativeFrameIdentity::from_feedback(&current.feedback)
                .unwrap();
        let mut other = current.feedback.clone();
        other.owner = EffectProcessorOwnerId::new();
        let other_origin =
            crate::openfx_host::OpenFxNativeFrameIdentity::from_feedback(&other).unwrap();
        let mut state = PreviewProcessorFeedbackState::default();
        let mut feed = AppNotificationFeed::default();
        let current_scope = scope(epoch, 10);
        assert!(state.observe(update(current_scope, current), epoch, &mut feed));
        assert_eq!(
            state.presented_parameter_presentation(effect, || Some(origin)).unwrap()[0].options[0]
                .label,
            "Live caption"
        );
        assert!(state.presented_parameter_presentation(effect, || Some(other_origin)).is_none());
        assert!(state
            .presented_parameter_presentation(EffectId::new(), || Some(origin))
            .is_none());
        assert!(state.observe(
            PreviewProcessorFeedbackUpdate {
                scope: current_scope,
                feedback: EffectProcessorFeedbackBatch::new(),
            },
            epoch,
            &mut feed,
        ));
        assert!(state.presented_parameter_presentation(effect, || Some(origin)).is_none());
    }

    #[test]
    fn same_scope_completion_retires_removed_processor_receipts() {
        let (epoch, _) = epochs();
        let current_scope = scope(epoch, 10);
        let mut state = PreviewProcessorFeedbackState::default();
        let mut feed = AppNotificationFeed::default();
        let retained = || {
            receipt(
                EffectId::new(),
                EffectProcessorOwnerId::new(),
                1,
                0,
                None,
                vec![],
                EffectProcessorRetention::Retained,
            )
        };
        let survivor = retained();
        let removed = retained();
        let mut initial = update(current_scope, survivor.clone());
        initial.feedback.push(removed.clone()).unwrap();
        assert!(state.observe(initial, epoch, &mut feed));

        let completion = update(current_scope, survivor.clone());
        assert!(state.observe(completion.clone(), epoch, &mut feed));
        assert_eq!(state.feedback.iter().collect::<Vec<_>>(), [&survivor]);
        assert!(!state.observe(completion, epoch, &mut feed));
        assert!(!state.observe_gui_action(
            mondrian_effects::EffectProcessorGuiActionReceipt {
                action_serial: 1,
                receipt: removed,
            },
            &mut feed,
        ));

        let empty = PreviewProcessorFeedbackUpdate {
            scope: current_scope,
            feedback: EffectProcessorFeedbackBatch::new(),
        };
        assert!(state.observe(empty, epoch, &mut feed));
        assert_eq!(state.scope, Some(current_scope));
        assert!(state.feedback.is_empty());
        assert!(!state.observe_gui_action(
            mondrian_effects::EffectProcessorGuiActionReceipt {
                action_serial: 1,
                receipt: survivor,
            },
            &mut feed,
        ));
        assert_eq!(feed.iter().count(), 0);
    }

    #[test]
    fn completed_preparation_publishes_notice_without_rebinding_current_work() {
        let (epoch, later_epoch) = epochs();
        let generation = 10;
        let prepared_scope = scope(epoch, generation);
        let current_scope = PreviewProcessorFeedbackScope {
            key: Some(PreviewProcessorWorkKey::Visual(
                VisualExecutionTaskKey::from_complete_semantic_fingerprint([8; 32]),
            )),
            ..prepared_scope
        };
        let mut state = PreviewProcessorFeedbackState::default();
        let mut feed = AppNotificationFeed::default();
        let owner = EffectProcessorOwnerId::new();
        let current = receipt(
            EffectId::new(),
            owner,
            1,
            0,
            None,
            vec![],
            EffectProcessorRetention::Retained,
        );
        assert!(state.observe(update(current_scope, current), epoch, &mut feed));
        let prepared = update(
            prepared_scope,
            receipt(
                EffectId::new(),
                EffectProcessorOwnerId::new(),
                1,
                0,
                None,
                vec![notice(
                    EffectProcessorNoticeKind::Warning,
                    "Child preparation notice",
                )],
                EffectProcessorRetention::Retained,
            ),
        );
        assert!(!state.observe_completed_preparation(&prepared, later_epoch, &mut feed));
        assert_eq!(feed.iter().count(), 0);
        assert!(state.observe_completed_preparation(&prepared, epoch, &mut feed));
        assert_eq!(feed.iter().count(), 1);
        assert_eq!(state.scope, Some(current_scope));
        assert_eq!(state.feedback.iter().next().unwrap().feedback.owner, owner);
    }

    #[test]
    fn feedback_namespaces_do_not_reject_or_coalesce_equal_uuid_occurrences() {
        let (epoch, _) = epochs();
        let current_scope = scope(epoch, 10);
        let effect = EffectId::new();
        let owner = EffectProcessorOwnerId::new();
        let mut state = PreviewProcessorFeedbackState::default();
        let mut feed = AppNotificationFeed::default();
        let effect_receipt = receipt(
            effect,
            owner,
            2,
            0,
            None,
            vec![notice(EffectProcessorNoticeKind::Warning, "Effect notice")],
            EffectProcessorRetention::Retained,
        );
        assert!(state.observe(update(current_scope, effect_receipt), epoch, &mut feed));
        let mut transition_receipt = receipt(
            effect,
            owner,
            1,
            0,
            None,
            vec![notice(
                EffectProcessorNoticeKind::Warning,
                "Transition notice",
            )],
            EffectProcessorRetention::Retained,
        );
        transition_receipt.preparation.occurrence_id =
            mondrian_core::VideoTransitionId(effect.0).into();
        let transition = transition_receipt.occurrence_id();
        assert!(state.observe(update(current_scope, transition_receipt), epoch, &mut feed));
        assert_eq!(
            state.feedback.iter().next().unwrap().occurrence_id(),
            transition
        );
        assert_eq!(feed.iter().count(), 2, "distinct typed notice keys");
    }

    #[test]
    fn idle_action_notices_require_current_retained_owner_and_cannot_be_replayed_as_frames() {
        let (epoch, _) = epochs();
        let effect = EffectId::new();
        let owner = EffectProcessorOwnerId::new();
        let mut state = PreviewProcessorFeedbackState::default();
        let mut feed = AppNotificationFeed::default();
        let current_scope = scope(epoch, 10);
        let original = receipt(
            effect,
            owner,
            1,
            0,
            None,
            vec![],
            EffectProcessorRetention::Retained,
        );
        assert!(state.observe(update(current_scope, original.clone()), epoch, &mut feed));
        let ended = receipt(
            effect,
            owner,
            1,
            0,
            None,
            vec![notice(EffectProcessorNoticeKind::Warning, "Actual End 1")],
            EffectProcessorRetention::Retained,
        );
        let action =
            mondrian_effects::EffectProcessorGuiActionReceipt { action_serial: 2, receipt: ended };
        assert!(state.observe_gui_action(action.clone(), &mut feed));
        assert_eq!(
            state.scope,
            Some(current_scope),
            "no new frame scope was manufactured"
        );
        assert_eq!(
            state
                .feedback
                .iter()
                .next()
                .expect("same actual owner")
                .feedback
                .snapshot
                .invocation(),
            1
        );
        assert_eq!(feed.iter().count(), 1);
        assert!(
            !state.observe_gui_action(action.clone(), &mut feed),
            "duplicate action cannot notify twice"
        );
        let mut invalid = action.clone();
        invalid.receipt.feedback.owner = EffectProcessorOwnerId::new();
        assert!(!state.observe_gui_action(invalid, &mut feed));
        let mut invalid = action.clone();
        invalid.action_serial = 3;
        invalid.receipt.provider_revision += 1;
        assert!(!state.observe_gui_action(invalid, &mut feed));
        let mut invalid = action.clone();
        invalid.action_serial = 3;
        invalid.receipt.retention = EffectProcessorRetention::Evicted;
        assert!(!state.observe_gui_action(invalid, &mut feed));
        assert!(state.observe(
            update(
                scope(epoch, 11),
                receipt(
                    effect,
                    owner,
                    2,
                    0,
                    None,
                    vec![],
                    EffectProcessorRetention::Retained
                )
            ),
            epoch,
            &mut feed
        ));
        let mut late = action;
        late.action_serial = 4;
        assert!(
            !state.observe_gui_action(late, &mut feed),
            "old native Render cannot overwrite current native state"
        );
        assert_eq!(feed.iter().count(), 1);
    }

    #[test]
    fn stale_native_revision_or_author_generation_publishes_nothing() {
        let (epoch, other_epoch) = epochs();
        let effect = EffectId::new();
        let owner = EffectProcessorOwnerId::new();
        let mut state = PreviewProcessorFeedbackState::default();
        let mut feed = AppNotificationFeed::default();
        assert!(state.observe(
            update(
                scope(epoch, 10),
                receipt(
                    effect,
                    owner,
                    4,
                    4,
                    Some(notice(EffectProcessorNoticeKind::Error, "当前错误 α")),
                    vec![],
                    EffectProcessorRetention::Retained
                )
            ),
            epoch,
            &mut feed
        ));
        let count = feed.iter().count();
        for (generation, invocation, revision) in [(9, 5, 5), (10, 3, 5), (10, 5, 3)] {
            assert!(!state.observe(
                update(
                    scope(epoch, generation),
                    receipt(
                        effect,
                        owner,
                        invocation,
                        revision,
                        Some(notice(EffectProcessorNoticeKind::Error, "stale error")),
                        vec![],
                        EffectProcessorRetention::Retained
                    )
                ),
                epoch,
                &mut feed
            ));
            assert_eq!(
                feed.iter().count(),
                count,
                "stale facts have no notification side effects"
            );
            assert_eq!(
                state
                    .feedback
                    .iter()
                    .next()
                    .expect("current state")
                    .feedback
                    .snapshot
                    .invocation(),
                4
            );
        }
        assert!(!state.observe(
            update(
                scope(other_epoch, 11),
                receipt(
                    effect,
                    owner,
                    5,
                    5,
                    None,
                    vec![],
                    EffectProcessorRetention::Retained
                )
            ),
            epoch,
            &mut feed
        ));
        assert_eq!(feed.iter().count(), count);
    }

    #[test]
    fn newer_clear_replaces_blocked_state_without_fabricating_private_retention() {
        let (epoch, _) = epochs();
        let effect = EffectId::new();
        let old_owner = EffectProcessorOwnerId::new();
        let mut state = PreviewProcessorFeedbackState::default();
        let mut feed = AppNotificationFeed::default();
        state.observe(
            update(
                scope(epoch, 1),
                receipt(
                    effect,
                    old_owner,
                    1,
                    1,
                    Some(notice(EffectProcessorNoticeKind::Error, "repair")),
                    vec![],
                    EffectProcessorRetention::Retained,
                ),
            ),
            epoch,
            &mut feed,
        );
        assert!(state.observe(
            update(
                scope(epoch, 2),
                receipt(
                    effect,
                    old_owner,
                    2,
                    2,
                    None,
                    vec![],
                    EffectProcessorRetention::Retained
                )
            ),
            epoch,
            &mut feed
        ));
        assert!(!state
            .feedback
            .iter()
            .next()
            .expect("clear receipt")
            .feedback
            .snapshot
            .is_blocked());
        let new_owner = EffectProcessorOwnerId::new();
        assert!(state.observe(
            update(
                scope(epoch, 3),
                receipt(
                    effect,
                    new_owner,
                    1,
                    0,
                    None,
                    vec![],
                    EffectProcessorRetention::Evicted
                )
            ),
            epoch,
            &mut feed
        ));
        let actual = state.feedback.iter().next().expect("new lifetime fact");
        assert_eq!(actual.feedback.owner, new_owner);
        assert_eq!(actual.retention, EffectProcessorRetention::Evicted);
        assert!(!state.observe(
            update(
                scope(epoch, 2),
                receipt(
                    effect,
                    old_owner,
                    3,
                    3,
                    Some(notice(EffectProcessorNoticeKind::Error, "stale old owner")),
                    vec![],
                    EffectProcessorRetention::Retained
                )
            ),
            epoch,
            &mut feed
        ));
        assert_eq!(
            state.feedback.iter().next().expect("current lifetime").feedback.owner,
            new_owner
        );
    }

    #[test]
    fn information_is_neutral_and_log_fatal_are_not_popup_success() {
        let (epoch, _) = epochs();
        let mut state = PreviewProcessorFeedbackState::default();
        let mut feed = AppNotificationFeed::default();
        assert!(state.observe(
            update(
                scope(epoch, 1),
                receipt(
                    EffectId::new(),
                    EffectProcessorOwnerId::new(),
                    1,
                    0,
                    None,
                    vec![
                        notice(EffectProcessorNoticeKind::Information, "插件完整消息 α"),
                        notice(EffectProcessorNoticeKind::Log, "diagnostic"),
                        notice(EffectProcessorNoticeKind::Fatal, "not a success popup")
                    ],
                    EffectProcessorRetention::Evicted
                )
            ),
            epoch,
            &mut feed
        ));
        let entries: Vec<_> = feed.iter().collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].severity, AppNotificationSeverity::Information);
        assert_eq!(
            entries[0].message,
            AppMessage::new("notification-native-processor").with_text("message", "插件完整消息 α")
        );
    }

    #[test]
    fn scope_retirement_requires_empty_facts_and_clears_removed_effects() {
        let (epoch, _) = epochs();
        let mut state = PreviewProcessorFeedbackState::default();
        let mut feed = AppNotificationFeed::default();
        let actual = receipt(
            EffectId::new(),
            EffectProcessorOwnerId::new(),
            1,
            0,
            None,
            vec![],
            EffectProcessorRetention::Retained,
        );
        state.observe(update(scope(epoch, 1), actual.clone()), epoch, &mut feed);
        let retirement = PreviewProcessorFeedbackScope { key: None, generation: 2, epoch };
        assert!(!state.observe(update(retirement, actual), epoch, &mut feed));
        assert_eq!(state.feedback.len(), 1);
        assert!(state.observe(
            PreviewProcessorFeedbackUpdate {
                scope: retirement,
                feedback: EffectProcessorFeedbackBatch::new()
            },
            epoch,
            &mut feed
        ));
        assert!(state.feedback.is_empty());
        assert_eq!(feed.iter().count(), 0);
    }
    pub(crate) fn live_update(
        scope: PreviewProcessorFeedbackScope,
        effect: EffectId,
        owner: EffectProcessorOwnerId,
        invocation: u64,
        revision: u64,
    ) -> PreviewProcessorProgressUpdate {
        let terminal = receipt(
            effect,
            owner,
            invocation,
            0,
            None,
            vec![],
            EffectProcessorRetention::Retained,
        );
        PreviewProcessorProgressUpdate {
            scope,
            receipt: Some(mondrian_effects::EffectProcessorProgressReceipt {
                preparation: terminal.preparation,
                provider_revision: terminal.provider_revision,
                progress: mondrian_effects::EffectProcessorLiveProgress {
                    owner,
                    origin: terminal.feedback.origin,
                    native_owner: 1,
                    invocation,
                    revision,
                    progress: mondrian_effects::EffectProcessorProgress::new(
                        1,
                        true,
                        0.375,
                        notice(EffectProcessorNoticeKind::Information, "Live native render"),
                    )
                    .expect("bounded live fact"),
                },
            }),
        }
    }

    #[test]
    fn executing_progress_refuses_stale_epoch_generation_owner_and_revision() {
        let (epoch, other_epoch) = epochs();
        let effect = EffectId::new();
        let owner = EffectProcessorOwnerId::new();
        let mut state = PreviewProcessorFeedbackState::default();
        let current = live_update(scope(epoch, 10), effect, owner, 3, 4);
        assert!(state.observe_progress(current.clone(), epoch));
        for stale in [
            live_update(scope(other_epoch, 10), effect, owner, 3, 5),
            live_update(scope(epoch, 9), effect, owner, 4, 5),
            live_update(scope(epoch, 10), effect, owner, 2, 5),
            live_update(scope(epoch, 10), effect, owner, 3, 4),
        ] {
            assert!(!state.observe_progress(stale, epoch));
            assert_eq!(state.active_progress(), current.receipt.as_ref());
        }
        let mut foreign_native = live_update(scope(epoch, 10), effect, owner, 3, 5);
        foreign_native.receipt.as_mut().expect("receipt").progress.native_owner = 2;
        assert!(!state.observe_progress(foreign_native, epoch));
        assert_eq!(state.active_progress(), current.receipt.as_ref());
    }

    #[test]
    fn worker_progress_keeps_the_newest_observation_until_the_viewer_polls() {
        let (epoch, _) = epochs();
        let effect = EffectId::new();
        let owner = EffectProcessorOwnerId::new();
        let current_scope = scope(epoch, 10);
        let start = live_update(current_scope, effect, owner, 3, 1);
        let newer = live_update(current_scope, effect, owner, 3, 2);
        let (notifier, watch) =
            super::super::preview_work_notification::preview_work_notification_channel();
        let slot = std::sync::Arc::new(PreviewProgressSlot::default());
        let producer = std::sync::Arc::clone(&slot);
        let sink = PreviewProcessorProgressPublisher::new_observer(None, move |receipt| {
            producer.publish(current_scope, receipt, &notifier);
        });
        assert!(
            sink.maximum_storage_bytes()
                >= 3 * mondrian_effects::EffectProcessorProgressReceipt::maximum_retained_bytes()
        );

        let before = watch.revision();
        sink.observe(start.receipt.as_ref().unwrap());
        let pending = watch.revision();
        assert!(pending > before);
        sink.observe(newer.receipt.as_ref().unwrap());
        assert_eq!(watch.revision(), pending);
        assert_eq!(slot.take(), Some(newer));
        assert!(slot.take().is_none());

        sink.observe(start.receipt.as_ref().unwrap());
        assert!(watch.revision() > pending);
        assert_eq!(slot.take(), Some(start));
    }

    #[test]
    fn live_progress_has_no_popup_or_retention_and_exact_end_prevents_resurrection() {
        let (epoch, other_epoch) = epochs();
        let effect = EffectId::new();
        let owner = EffectProcessorOwnerId::new();
        let mut state = PreviewProcessorFeedbackState::default();
        let feed = AppNotificationFeed::default();
        let current_scope = scope(epoch, 10);
        assert!(state.observe_progress(live_update(current_scope, effect, owner, 3, 4), epoch));
        assert_eq!(feed.iter().count(), 0);
        assert!(
            state.feedback.is_empty(),
            "executing metadata owns no terminal retention fact"
        );
        assert!(!state.observe_progress(
            PreviewProcessorProgressUpdate { scope: scope(other_epoch, 10), receipt: None },
            epoch
        ));
        assert!(
            state.active_progress().is_some(),
            "stale end cannot clear current work"
        );
        assert!(state.observe_progress(
            PreviewProcessorProgressUpdate { scope: current_scope, receipt: None },
            epoch
        ));
        assert!(state.active_progress().is_none());
        assert!(!state.observe_progress(live_update(current_scope, effect, owner, 3, 99), epoch));
        assert!(state.observe_progress(live_update(current_scope, effect, owner, 4, 1), epoch));
        assert_eq!(
            state.active_progress().expect("new actual invocation").progress.invocation,
            4
        );
        assert_eq!(feed.iter().count(), 0);
    }

    #[test]
    fn terminal_user_blocked_clears_live_observation_without_fake_frame_success() {
        let (epoch, _) = epochs();
        let effect = EffectId::new();
        let owner = EffectProcessorOwnerId::new();
        let mut state = PreviewProcessorFeedbackState::default();
        let mut feed = AppNotificationFeed::default();
        let current = scope(epoch, 10);
        assert!(state.observe_progress(live_update(current, effect, owner, 3, 4), epoch));
        assert!(state.observe(
            update(
                current,
                receipt(
                    effect,
                    owner,
                    3,
                    1,
                    Some(notice(
                        EffectProcessorNoticeKind::Error,
                        "Repair current parameters"
                    )),
                    vec![],
                    EffectProcessorRetention::Retained
                )
            ),
            epoch,
            &mut feed
        ));
        assert!(state.active_progress().is_none());
        assert!(state
            .feedback
            .iter()
            .next()
            .expect("real terminal fact")
            .feedback
            .snapshot
            .is_blocked());
        assert!(!state.observe_progress(live_update(current, effect, owner, 3, 99), epoch));
        assert_eq!(
            state.feedback.iter().next().expect("canonical fact").retention,
            EffectProcessorRetention::Retained
        );
    }
}
