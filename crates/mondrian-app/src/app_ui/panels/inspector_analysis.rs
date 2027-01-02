//! Shared clip-analysis controls. A destination is an explicit bake command,
//! never a live link or a default target inferred from the current selection.
use super::*;
use crate::app::clip_analysis::ClipAnalysisStatus;
use crate::app::product_action::{VisualEffectBakeTrackPayload, VisualEffectProductAction};

#[cfg(test)]
mod tests;

#[derive(Debug, Clone)]
enum Analysis {
    Stabilization,
    Camera {
        warning: bool,
        replace: bool,
        ready: bool,
    },
    Points {
        destinations: Option<Vec<Destination>>,
    },
    Motion {
        planar_targets: Option<Vec<Destination>>,
        baked: bool,
    },
}

#[derive(Debug, Clone)]
struct Destination {
    id: ClipId,
    label: String,
}

#[derive(Debug, Clone)]
pub(super) struct InspectorAnalysis {
    target: VisualEffectTargetPayload,
    analysis: Analysis,
    status: ClipAnalysisStatus,
    can_start: bool,
}

impl InspectorAnalysis {
    pub(super) fn project(
        state: &AppState,
        sequence: &Sequence,
        clip: &Clip,
        effect: &EffectNode,
    ) -> Option<Self> {
        let target = VisualEffectTargetPayload { clip_id: clip.id, effect_id: effect.id };
        match effect.effect_type {
            EffectType::Stabilizer => Some(Self {
                target,
                status: state.clip_stabilization_status(
                    clip.id,
                    effect.id,
                    mondrian_effects::stabilization::StabilizationRecord::has_saved_analysis(
                        effect,
                    ),
                ),
                can_start: clip.media_asset_id().is_some()
                    && state.can_analyze_clip_stabilization(),
                analysis: Analysis::Stabilization,
            }),
            EffectType::PointTracker => {
                let saved = mondrian_renderer::point_tracking::PointTrackRecord::has_record(effect);
                let can_start =
                    clip.media_asset_id().is_some() && state.can_analyze_point_tracking();
                let destinations = (saved && can_start).then(|| {
                    destinations(sequence, clip, |id| {
                        state.can_bake_point_track(clip.id, effect.id, id)
                    })
                });
                Some(Self {
                    target,
                    status: state.point_tracking_status(clip.id, effect.id, saved),
                    can_start,
                    analysis: Analysis::Points { destinations },
                })
            }
            EffectType::CameraTracker => Some(Self {
                target,
                status: state.motion_analysis_status(clip.id, effect)?,
                can_start: state.can_analyze_motion(clip.id, effect.id),
                analysis: Analysis::Camera {
                    warning: mondrian_effects::tracking::camera::CameraRequest::show_warning(
                        effect,
                    )
                    .unwrap_or(true),
                    replace: !sequence.scene_camera.is_default(),
                    ready: state.can_bake_camera(clip.id, effect.id),
                },
            }),
            EffectType::PlanarTracker
            | EffectType::RollingShutterRepair
            | EffectType::SphericalStabilizer
            | EffectType::AutoReframe => {
                let status = state.motion_analysis_status(clip.id, effect)?;
                let baked = mondrian_effects::tracking::baked_mesh::BakedMesh::is_baked(effect);
                let planar_targets = (!baked
                    && effect.effect_type == EffectType::PlanarTracker
                    && state.can_start_clip_analysis()
                    && mondrian_renderer::clip_motion::ClipAnalysisRecord::has_record(effect))
                .then(|| {
                    destinations(sequence, clip, |id| {
                        state.can_bake_planar_track(clip.id, effect.id, id)
                    })
                });
                Some(Self {
                    target,
                    status,
                    can_start: state.can_analyze_motion(clip.id, effect.id),
                    analysis: Analysis::Motion { planar_targets, baked },
                })
            }
            _ => None,
        }
    }

    fn status_text(&self, localizer: &Localizer) -> String {
        let points = matches!(self.analysis, Analysis::Points { .. });
        match &self.status {
            ClipAnalysisStatus::Required => localizer.text(if points {
                "point-tracking-required"
            } else {
                "stabilization-required"
            }),
            ClipAnalysisStatus::Saved => localizer.text(if points {
                "point-tracking-saved"
            } else {
                "stabilization-saved"
            }),
            ClipAnalysisStatus::Analyzing { completed, total } => {
                let mut args = fluent_bundle::FluentArgs::new();
                args.set("completed", *completed as i64);
                args.set("total", *total as i64);
                localizer.format("stabilization-analyzing", Some(&args))
            }
            ClipAnalysisStatus::Canceling => localizer.text("stabilization-canceling"),
            ClipAnalysisStatus::Canceled => localizer.text("stabilization-canceled"),
            ClipAnalysisStatus::Failed(detail) => {
                localizer.format_text("stabilization-failed", "detail", detail)
            }
        }
    }

    fn command(&self, can_edit: bool) -> (&'static str, Option<Action>) {
        use VisualEffectProductAction as Effect;
        let active = matches!(
            self.status,
            ClipAnalysisStatus::Analyzing { .. } | ClipAnalysisStatus::Canceling
        );
        let (label, command) = match (&self.analysis, active) {
            (Analysis::Stabilization, false) => (
                "stabilization-analyze",
                Effect::AnalyzeStabilization(self.target),
            ),
            (Analysis::Stabilization, true) => (
                "stabilization-cancel",
                Effect::CancelStabilization(self.target),
            ),
            (Analysis::Points { .. }, false) => (
                "point-tracking-analyze",
                Effect::AnalyzePointTracking(self.target),
            ),
            (Analysis::Points { .. }, true) => (
                "stabilization-cancel",
                Effect::CancelPointTracking(self.target),
            ),
            (Analysis::Camera { .. } | Analysis::Motion { .. }, false) => {
                ("stabilization-analyze", Effect::AnalyzeMotion(self.target))
            }
            (Analysis::Camera { .. } | Analysis::Motion { .. }, true) => {
                ("stabilization-cancel", Effect::CancelMotion(self.target))
            }
        };
        // The user must still be able to stop a worker after the track locks.
        let enabled = if active {
            matches!(self.status, ClipAnalysisStatus::Analyzing { .. })
        } else {
            can_edit && self.can_start
        };
        (
            label,
            enabled.then(|| ProductAction::VisualEffect(command).into_external_action()),
        )
    }

    fn destination_menu(&self, localizer: &Localizer) -> Option<Dropdown> {
        let (destinations, planar) = match &self.analysis {
            Analysis::Points { destinations: Some(targets) } => (targets, false),
            Analysis::Motion { planar_targets: Some(targets), baked: false } => (targets, true),
            _ => return None,
        };
        let items = destinations
            .iter()
            .map(|destination| {
                let payload = VisualEffectBakeTrackPayload {
                    clip_id: self.target.clip_id,
                    effect_id: self.target.effect_id,
                    target_clip_id: destination.id,
                };
                let action = ProductAction::VisualEffect(if planar {
                    VisualEffectProductAction::BakePlanarTrack(payload)
                } else {
                    VisualEffectProductAction::BakePointTrack(payload)
                });
                MenuItem::new(destination.label.clone(), action.into_external_action())
            })
            .collect();
        let label = match (destinations.is_empty(), planar) {
            (true, _) => "point-tracking-empty",
            (false, true) => "planar-track-target",
            (false, false) => "point-tracking-target",
        };
        Some(Dropdown::new(localizer.text(label), items).enabled(!destinations.is_empty()))
    }

    pub(super) fn push_rows(
        &self,
        section: &mut PropertySection,
        localizer: &Localizer,
        selected: Option<SelectedClipRef>,
        can_edit: bool,
    ) {
        if selected.is_none_or(|s| s.clip_id != self.target.clip_id || !s.is_video_track) {
            return;
        }
        if matches!(self.analysis, Analysis::Motion { baked: true, .. }) {
            section.push_row(
                PropertyRow::full_width(Box::new(
                    Label::new(localizer.text("planar-track-baked-mesh")).muted().wrapped(),
                ))
                .with_content_height(),
            );
            return;
        }
        let text = self.status_text(localizer);
        let (label, command) = self.command(can_edit);
        section.push_row(
            PropertyRow::new(
                localizer.text("stabilization-analysis"),
                Box::new(
                    FlexContainer::row(vec![
                        FlexChild::flex(Box::new(Label::new(text.clone()).muted()), 1.0),
                        FlexChild::fixed(Box::new(
                            Button::new(localizer.text(label))
                                .enabled(command.is_some())
                                .on_click(command),
                        )),
                    ])
                    .with_gap(8.0),
                ),
            )
            .with_tooltip(text),
        );
        if let Analysis::Camera { warning, replace, ready } = self.analysis {
            if warning {
                section.push_row(
                    PropertyRow::full_width(Box::new(
                        Label::new(localizer.text("camera-tracker-guide")).muted().wrapped(),
                    ))
                    .with_content_height(),
                );
            }
            let label = if replace {
                "camera-tracker-replace"
            } else {
                "camera-tracker-bake"
            };
            let action = ready.then(|| {
                ProductAction::VisualEffect(VisualEffectProductAction::BakeCamera(self.target))
                    .into_external_action()
            });
            section.push_row(PropertyRow::full_width(Box::new(
                Button::new(localizer.text(label)).enabled(ready).on_click(action),
            )));
        }
        // Baking edits only the chosen target. A locked source can still
        // supply measured trajectories, subject to the app's admission check.
        if let Some(menu) = self.destination_menu(localizer) {
            let help = localizer.text(match (&self.analysis, menu.is_enabled()) {
                (Analysis::Motion { .. }, true) => "planar-track-help",
                (Analysis::Motion { .. }, false) => "planar-track-no-target",
                (_, true) => "point-tracking-help",
                (_, false) => "point-tracking-no-target",
            });
            section.push_row(
                PropertyRow::new(localizer.text("point-tracking-bake"), Box::new(menu))
                    .with_tooltip(help.clone()),
            );
            section.push_row(
                PropertyRow::full_width(Box::new(Label::new(help).muted().wrapped()))
                    .with_content_height(),
            );
        }
    }
}

fn destinations(
    sequence: &Sequence,
    source: &Clip,
    mut admitted: impl FnMut(ClipId) -> bool,
) -> Vec<Destination> {
    let Ok(end) = source.end_position() else {
        return Vec::new();
    };
    let display = sequence.settings.timeline_display_contract().ok();
    let mut targets = Vec::new();
    for (index, track) in sequence.video_tracks.iter().enumerate() {
        // Track placements are sorted by in-point. Only overlapping clips
        // need the authoritative availability query and user-facing label.
        for (ordinal, clip) in
            track.clips.iter().enumerate().take_while(|(_, clip)| clip.position < end)
        {
            if clip.id == source.id
                || !clip.end_position().is_ok_and(|t| t > source.position)
                || !admitted(clip.id)
            {
                continue;
            }
            let mut label = format!("V{} · #{}", index + 1, ordinal + 1);
            if let Some(start) = display.and_then(|display| {
                clip.position
                    .to_frame_position(sequence.settings.frame_rate, FrameRounding::Nearest)
                    .ok()
                    .map(|frame| timeline_position_label(display, frame.frame))
            }) {
                label.push_str(" · ");
                label.push_str(&start);
            }
            if !track.name.is_empty() && track.name != format!("V{}", index + 1) {
                label.push_str(" · ");
                label.push_str(&track.name);
            }
            label.push_str(" · ");
            label.push_str(&clip.label.clone().unwrap_or_else(|| default_clip_label(clip)));
            targets.push(Destination { id: clip.id, label });
        }
    }
    targets
}
