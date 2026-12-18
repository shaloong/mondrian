//! Match a background raster to the actual visible curve plot and presented effect frame.

use super::AppUiHost;
use crate::app::preview_viewer_overlay::{ParametricBackgroundBinding, ParametricBackgroundReply};
use crate::app_ui::panels::parametric_editor::GraphKey;
use crate::app_ui::resource_dialog::InspectorPropertyTarget;
use crate::openfx_host::{OpenFxParametricBackgroundView, OpenFxParametricRaster};
use mondrian_core::automation::ParameterNumericRange;
use mondrian_ui_core::{types::Rect, RasterImageColorSpace, Widget, WidgetId};
use mondrian_ui_widgets::{CurveEditor, RasterImage};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::TryRecvError;

struct Plot {
    widget: WidgetId,
    key: String,
    binding: ParametricBackgroundBinding,
}

struct Reply {
    key: String,
    binding: ParametricBackgroundBinding,
    receiver: ParametricBackgroundReply,
    result: Option<Option<OpenFxParametricRaster>>,
}

struct Cached {
    binding: ParametricBackgroundBinding,
    image: Option<RasterImage>,
    redraw: bool,
    revision: u64,
}

#[derive(Default)]
pub(super) struct ParametricBackgrounds {
    cached: HashMap<String, Cached>,
    pending: Option<Reply>,
}

impl ParametricBackgrounds {
    pub(super) fn poll(&mut self) -> bool {
        let Some(reply) = &mut self.pending else {
            return false;
        };
        if reply.result.is_some() {
            return false;
        }
        reply.result = match reply.receiver.try_recv() {
            Ok(raster) => Some(raster),
            Err(TryRecvError::Disconnected) => Some(None),
            Err(TryRecvError::Empty) => return false,
        };
        true
    }

    fn accept(&mut self, plots: &[Plot]) {
        self.cached.retain(|key, cached| {
            plots.iter().any(|plot| key == &plot.key && cached.binding == plot.binding)
        });
        self.poll();
        let Some(raster) = self.pending.as_mut().and_then(|reply| reply.result.take()) else {
            return;
        };
        let reply = self.pending.take().expect("completed background request");
        if !plots.iter().any(|plot| plot.key == reply.key && plot.binding == reply.binding) {
            return;
        }
        let (image, redraw, revision) = match raster {
            Some(OpenFxParametricRaster::Drawn { rgba, redraw }) => {
                static NEXT_IMAGE: AtomicU64 = AtomicU64::new(1);
                let id = NEXT_IMAGE.fetch_add(1, Ordering::Relaxed);
                let view = reply.binding.view;
                let image = RasterImage::new(
                    format!("openfx-parametric-background-{id}"),
                    view.width,
                    view.height,
                    RasterImageColorSpace::Srgb,
                    rgba,
                );
                let redraw = redraw && image.is_some();
                (image, redraw, id)
            }
            _ => (None, false, 0),
        };
        self.cached.insert(
            reply.key,
            Cached { binding: reply.binding, image, redraw, revision },
        );
    }
}

impl AppUiHost {
    pub(crate) fn update_parametric_backgrounds(&mut self, window: Rect, pixels_per_point: f32) {
        let has_backgrounds = self.mode == super::AppUiMode::Workspace
            && self.root.inspector_has_parametric_backgrounds();
        if !has_backgrounds
            && self.parametric_backgrounds.cached.is_empty()
            && self.parametric_backgrounds.pending.is_none()
        {
            return;
        }
        let mut plots = Vec::new();
        if has_backgrounds
            && !self.app_state.borrow().is_playing()
            && pixels_per_point.is_finite()
            && pixels_per_point > 0.0
        {
            let mut frames = HashMap::new();
            collect_plots(self.active_root(), window, &mut |curve| {
                let Some(key) = curve.view_key() else { return };
                let Some(graph) = GraphKey::from_curve(curve) else {
                    return;
                };
                let Some(name) = graph.background else { return };
                let occurrence = match graph.target {
                    InspectorPropertyTarget::Effect { effect_id, .. } => effect_id.into(),
                    InspectorPropertyTarget::VideoTransition { transition_id, .. } => {
                        transition_id.into()
                    }
                    _ => return,
                };
                let frame = frames
                    .entry(occurrence)
                    .or_insert_with(|| self.presented_openfx_frame(occurrence));
                let Some(frame) = *frame else { return };
                let Some(view) = plot_view(curve, graph.input, pixels_per_point) else {
                    return;
                };
                plots.push(Plot {
                    widget: curve.id(),
                    key: key.to_owned(),
                    binding: ParametricBackgroundBinding { occurrence, frame, name, view },
                });
            });
        }
        let mut state = std::mem::take(&mut self.parametric_backgrounds);
        state.accept(&plots);
        if state.pending.is_none() {
            // Draw new plots before servicing a plugin's redraw of an already
            // visible one. A continuously invalidating background cannot starve its neighbors.
            let next =
                plots.iter().find(|plot| !state.cached.contains_key(&plot.key)).or_else(|| {
                    plots
                        .iter()
                        .filter(|plot| state.cached[&plot.key].redraw)
                        .min_by_key(|plot| state.cached[&plot.key].revision)
                });
            if let Some(plot) = next
                && let Some(receiver) =
                    self.preview_service.submit_parametric_background(plot.binding.clone())
            {
                state.pending = Some(Reply {
                    key: plot.key.clone(),
                    binding: plot.binding.clone(),
                    receiver,
                    result: None,
                });
            }
        }
        let images = plots
            .into_iter()
            .filter_map(|plot| {
                let image = state.cached.get(&plot.key)?.image.clone()?;
                Some((plot.widget, image))
            })
            .collect();
        install_rasters(self.active_root_mut(), &images);
        self.parametric_backgrounds = state;
    }
}

fn plot_view(
    curve: &CurveEditor,
    input: [f64; 2],
    pixels_per_point: f32,
) -> Option<OpenFxParametricBackgroundView> {
    let [x0, y0, x1, y1] = curve.plot_model_bounds();
    let range = ParameterNumericRange { min: input[0], max: input[1] };
    let x0 = range.value_at_normalized_position(x0)?;
    let x1 = range.value_at_normalized_position(x1.min(1.0))?;
    if x0 >= x1 || y0 >= y1 || !(x1 - x0).is_finite() || !(y1 - y0).is_finite() {
        return None;
    }
    let plot = curve.plot_bounds();
    let width = plot.width * pixels_per_point;
    let height = plot.height * pixels_per_point;
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return None;
    }
    let scale = (OpenFxParametricBackgroundView::MAX_EXTENT as f32 / width.max(height)).min(1.0);
    Some(OpenFxParametricBackgroundView {
        bounds: [x0, y0, x1, y1],
        width: (width * scale).round().max(1.0) as u32,
        height: (height * scale).round().max(1.0) as u32,
    })
}

fn collect_plots(widget: &dyn Widget, clip: Rect, visit: &mut impl FnMut(&CurveEditor)) {
    if clip.width <= 0.0 || clip.height <= 0.0 {
        return;
    }
    if let Some(curve) = widget.as_any().and_then(|value| value.downcast_ref::<CurveEditor>()) {
        let visible = clip.intersection(&curve.plot_bounds());
        if visible.width > 0.0 && visible.height > 0.0 {
            visit(curve);
        }
    }
    let clip = widget.child_hit_test_clip().map_or(clip, |bounds| clip.intersection(&bounds));
    for index in 0..widget.child_count() {
        if let Some(child) = widget.child(index) {
            collect_plots(child, clip, visit);
        }
    }
}

fn install_rasters(widget: &mut dyn Widget, images: &HashMap<WidgetId, RasterImage>) {
    if let Some(curve) = widget.as_any_mut().and_then(|value| value.downcast_mut::<CurveEditor>()) {
        curve.set_plot_background(images.get(&curve.id()).cloned());
    }
    for index in 0..widget.child_count() {
        if let Some(child) = widget.child_mut(index) {
            install_rasters(child, images);
        }
    }
}
