//! Bounded read-only Viewer work for the original visual execution worker.

use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

pub(crate) use super::preview_execution::PresentedOpenFxFrame;
use crate::openfx_host::{
    OpenFxNativeFrameIdentity, OpenFxOverlayCompletion, OpenFxOverlayFrame, OverlayGeometry,
    OverlayInput, OverlayPen, OverlayResult,
};
use mondrian_effects::EffectProcessorOccurrenceId;
use mondrian_ui_widgets::ViewerPresentationGeometry;

// Cap native work after the Preview worker admits Draw. Queueing and UI
// delivery use the same frame/binding invalidation as ordinary Preview.
pub(crate) const VIEWER_OVERLAY_DRAW_BUDGET: Duration = Duration::from_millis(250);
// Legacy raster Draw may initialize the platform GL context and read back
// the viewport. Both legacy surfaces are drawn while the Viewer is idle.
const LEGACY_GL_DRAW_BUDGET: Duration = Duration::from_secs(2);
const LEGACY_GL_PREPARATION_RETRY: Duration = Duration::from_millis(16);

/// Composition placement of a native effect's sampled source on one Viewer frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OpenFxViewerLayerProjection {
    pub(crate) source_extent: [u32; 2],
    source_to_output: [f32; 6],
    output_extent: [u32; 2],
}

impl OpenFxViewerLayerProjection {
    pub(crate) fn new(
        source_extent: [u32; 2],
        source_to_output: [f32; 6],
        output_extent: [u32; 2],
    ) -> Option<Self> {
        let [a, b, _, c, d, _] = source_to_output.map(f64::from);
        (source_extent.into_iter().chain(output_extent).all(|size| size > 0)
            && source_to_output.iter().all(|value| value.is_finite())
            && a * d != b * c)
            .then_some(Self { source_extent, source_to_output, output_extent })
    }

    /// Map top-left-origin sampled layer coordinates to Viewer layout points.
    /// Native canonical coordinates need their frame's sampling conversion first.
    /// The canvas positions the layer; the visible rectangle is the paint clip.
    pub fn map_sampled_point(
        self,
        [x, y]: [f64; 2],
        presentation: ViewerPresentationGeometry,
    ) -> Option<[f64; 2]> {
        map_point(self.sampled_to_viewer(presentation)?, [x, y])
    }

    fn sampled_to_viewer(self, presentation: ViewerPresentationGeometry) -> Option<[f64; 6]> {
        let canvas = presentation.canvas_rect;
        if !(canvas.width > 0.0 && canvas.height > 0.0) {
            return None;
        }
        let [a, b, tx, c, d, ty] = self.source_to_output.map(f64::from);
        let [width, height] = self.output_extent.map(f64::from);
        let sx = f64::from(canvas.width) / width;
        let sy = f64::from(canvas.height) / height;
        let affine = [
            a * sx,
            b * sx,
            f64::from(canvas.x) + tx * sx,
            c * sy,
            d * sy,
            f64::from(canvas.y) + ty * sy,
        ];
        affine.iter().all(|value| value.is_finite()).then_some(affine)
    }

    pub(crate) fn canonical_projection(
        self,
        native_frame: OpenFxOverlayFrame,
        presentation: ViewerPresentationGeometry,
        pixels_per_point: f32,
    ) -> Option<OpenFxViewerCanonicalProjection> {
        if native_frame.sampled_extent() != self.source_extent
            || !pixels_per_point.is_finite()
            || pixels_per_point <= 0.0
        {
            return None;
        }
        let [a, b, tx, c, d, ty] = self.sampled_to_viewer(presentation)?;
        let sampling = native_frame.sampling();
        let [sx, sy] = sampling.render_scale().map(|axis| axis.to_f64());
        let sx = sx / sampling.sample_aspect_ratio().to_f64();
        let source_height = f64::from(self.source_extent[1]);
        // OFX is Y-up, while the compositor uses the original top-left plane.
        // A cropped Native RoD changes coverage and keeps the same origin here.
        let affine = [
            a * sx,
            -b * sy,
            tx + b * source_height,
            c * sx,
            -d * sy,
            ty + d * source_height,
        ];
        Some(OpenFxViewerCanonicalProjection { affine, presentation, pixels_per_point })
    }
}

fn map_point([a, b, tx, c, d, ty]: [f64; 6], [x, y]: [f64; 2]) -> Option<[f64; 2]> {
    let point = [a * x + b * y + tx, c * x + d * y + ty];
    point.iter().all(|value| value.is_finite()).then_some(point)
}

/// Projection and clip paired with the exact native commands issued for it.
#[derive(Debug, Clone, Copy)]
pub struct OpenFxViewerCanonicalProjection {
    affine: [f64; 6],
    presentation: ViewerPresentationGeometry,
    pixels_per_point: f32,
}

impl OpenFxViewerCanonicalProjection {
    /// Map the native DrawSuite point to Viewer layout coordinates.
    pub fn map_point(self, point: [f64; 2]) -> Option<[f64; 2]> {
        map_point(self.affine, point)
    }

    /// Map a layout position into the same native coordinate spaces used by Draw.
    /// The event router checks the clip before capture. A captured pointer may
    /// move outside it, so this method preserves signed viewport coordinates.
    pub fn pen_at(self, [x, y]: [f64; 2], pressure: f64) -> Option<OverlayPen> {
        if !(0.0..=1.0).contains(&pressure) {
            return None;
        }
        let [a, b, tx, c, d, ty] = self.affine;
        let determinant = a * d - b * c;
        if !determinant.is_finite() || determinant == 0.0 {
            return None;
        }
        let (dx, dy) = (x - tx, y - ty);
        let canonical = [
            (d * dx - b * dy) / determinant,
            (a * dy - c * dx) / determinant,
        ];
        if !canonical.iter().all(|value| value.is_finite()) {
            return None;
        }

        let clip = self.clip();
        let size = self.presentation.presentation;
        // Use the actual rounded texture extent. OFX viewport pixels are
        // indexed from the bottom left, unlike the layout coordinates.
        let width = f64::from(size.output_width);
        let height = f64::from(size.output_height);
        let column = ((x - f64::from(clip.x)) * width / f64::from(clip.width)).floor();
        let row =
            height - 1.0 - ((y - f64::from(clip.y)) * height / f64::from(clip.height)).floor();
        let index_range = f64::from(i32::MIN)..=f64::from(i32::MAX);
        if !index_range.contains(&column) || !index_range.contains(&row) {
            return None;
        }
        Some(OverlayPen {
            canonical,
            viewport: [column as i32, row as i32],
            pressure,
        })
    }

    /// Painting must clip to this area of the current Viewer.
    pub fn clip(self) -> mondrian_ui_core::types::Rect {
        self.presentation.visible_rect
    }

    pub(crate) fn matches_view(
        self,
        presentation: ViewerPresentationGeometry,
        pixels_per_point: f32,
    ) -> bool {
        self.presentation == presentation && self.pixels_per_point == pixels_per_point
    }

    /// Device pixel density used for this draw, including hairline width.
    pub fn pixels_per_point(self) -> f32 {
        self.pixels_per_point
    }

    pub(crate) fn draw_geometry(self, palette: [[f32; 4]; 7]) -> Option<OverlayGeometry> {
        let [a, b, _, c, d, _] = self.affine;
        let density = f64::from(self.pixels_per_point);
        let dimensions = self.presentation.presentation;
        let result = OverlayGeometry {
            pixel_scale: [
                (density * a.hypot(c)).recip(),
                (density * b.hypot(d)).recip(),
            ],
            viewport_size: [
                f64::from(dimensions.output_width),
                f64::from(dimensions.output_height),
            ],
            palette,
        };
        result.valid().then_some(result)
    }

    fn native_geometry(
        self,
        palette: [[f32; 4]; 7],
        legacy: bool,
    ) -> Option<(OverlayGeometry, Option<[f64; 6]>)> {
        let mut geometry = self.draw_geometry(palette)?;
        if !legacy {
            return Some((geometry, None));
        }
        let clip = self.clip();
        let [xx, xy, tx, yx, yy, ty] = self.affine;
        let [width, height] = geometry.viewport_size;
        let sx = width / f64::from(clip.width);
        let sy = height / f64::from(clip.height);
        geometry.pixel_scale = [
            (xx * sx).hypot(yx * sy).recip(),
            (xy * sx).hypot(yy * sy).recip(),
        ];
        let clip_x = 2.0 / f64::from(clip.width);
        let clip_y = -2.0 / f64::from(clip.height);
        // Use the same sample-to-layout affine and physical viewport as
        // pen_at. OpenGL clip coordinates have their origin in the center.
        let projection = [
            xx * clip_x,
            xy * clip_x,
            (tx - f64::from(clip.x)) * clip_x - 1.0,
            yx * clip_y,
            yy * clip_y,
            (ty - f64::from(clip.y)) * clip_y + 1.0,
        ];
        (geometry.valid() && projection.iter().all(|value| value.is_finite()))
            .then_some((geometry, Some(projection)))
    }
}

/// A Draw result and the exact projection used for its plugin-facing metrics.
/// An expired frame can report Stale without a projection.
#[derive(Debug)]
pub struct OpenFxViewerDraw {
    pub completion: OpenFxOverlayCompletion,
    pub projection: Option<OpenFxViewerCanonicalProjection>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ViewerOverlayWorker {
    VisualExecution,
    CpuFallback,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum OpenFxParameterCompletion {
    Viewer(u64),
    PrivateState(u64),
    ReplaceOwner,
}

/// Author acceptance of one proposal, scoped to the replacement Preview work.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ViewerEditConfirmation {
    pub(crate) authoring: super::preview_execution::NativeFrameAuthoring,
    pub(crate) worker: ViewerOverlayWorker,
    pub(crate) occurrence: EffectProcessorOccurrenceId,
    pub(crate) origin: OpenFxNativeFrameIdentity,
    pub(crate) completion: OpenFxParameterCompletion,
}

impl ViewerEditConfirmation {
    pub(crate) fn arm(self, scratch: &mut mondrian_renderer::TimelineCompositeScratch) -> bool {
        let (sequence, private_state) = match self.completion {
            OpenFxParameterCompletion::Viewer(sequence) => (sequence, false),
            OpenFxParameterCompletion::PrivateState(sequence) => (sequence, true),
            OpenFxParameterCompletion::ReplaceOwner => {
                scratch.retire_idle_native_owner(self.occurrence, self.origin.processor_owner());
                return false;
            }
        };
        crate::openfx_effect::invoke_retained_openfx_native_owner(
            scratch,
            self.occurrence,
            self.origin,
            0,
            |session, _| {
                let armed = if private_state {
                    session.confirm_private_state_action(self.origin, sequence)
                } else {
                    session.confirm_viewer_edit(self.origin, sequence)
                };
                Ok(Some(armed))
            },
        )
        .is_ok_and(|armed| armed == Some(true))
    }

    pub(crate) fn clear(self, scratch: &mut mondrian_renderer::TimelineCompositeScratch) {
        let _ = crate::openfx_effect::invoke_retained_openfx_native_owner(
            scratch,
            self.occurrence,
            self.origin,
            0,
            |session, _| {
                session.clear_viewer_edit_confirmation();
                Ok(Some(()))
            },
        );
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ViewerOverlayBinding {
    pub(crate) occurrence: EffectProcessorOccurrenceId,
    pub(crate) frame: PresentedOpenFxFrame,
    pub(crate) texture_key: String,
    pub(crate) presentation: ViewerPresentationGeometry,
    pub(crate) pixels_per_point: f32,
    pub(crate) palette: [[f32; 4]; 7],
}

#[derive(Debug)]
struct ViewerOverlayRequest {
    serial: u64,
    generation: u64,
    binding: ViewerOverlayBinding,
    retry_at: Option<Instant>,
    preparation_deadline: Option<Instant>,
}

#[derive(Default)]
enum OverlayWork {
    #[default]
    Idle,
    Queued(ViewerOverlayRequest),
    Drawing {
        generation: u64,
        serial: u64,
    },
    Ready {
        request: ViewerOverlayRequest,
        draw: Box<OpenFxViewerDraw>,
    },
    Closed,
}

pub(crate) type ViewerOverlayInputReply =
    mpsc::Receiver<mondrian_core::Result<OpenFxOverlayCompletion>>;

struct ViewerOverlayInputRequest {
    generation: u64,
    binding: ViewerOverlayBinding,
    input: OverlayInput,
    reply: mpsc::SyncSender<mondrian_core::Result<OpenFxOverlayCompletion>>,
}

pub(crate) type PrivateStateReply =
    mpsc::Receiver<mondrian_core::Result<Option<crate::openfx_host::OpenFxPrivateStateProposal>>>;

#[derive(Clone, PartialEq)]
pub(crate) struct ParametricBackgroundBinding {
    pub(crate) occurrence: EffectProcessorOccurrenceId,
    pub(crate) frame: PresentedOpenFxFrame,
    pub(crate) name: String,
    pub(crate) view: crate::openfx_host::OpenFxParametricBackgroundView,
}

pub(crate) type ParametricBackgroundReply =
    mpsc::Receiver<Option<crate::openfx_host::OpenFxParametricRaster>>;

struct ParametricBackgroundRequest {
    generation: u64,
    binding: ParametricBackgroundBinding,
    reply: mpsc::SyncSender<Option<crate::openfx_host::OpenFxParametricRaster>>,
}

#[expect(
    clippy::large_enum_variant,
    reason = "The mailbox holds only one control. Keep it inline to avoid allocating on every pointer motion."
)]
enum OrderedControl {
    Input(ViewerOverlayInputRequest),
    PrivateState {
        generation: u64,
        occurrence: EffectProcessorOccurrenceId,
        frame: PresentedOpenFxFrame,
        deadline: Instant,
        button: Option<String>,
        reply: mpsc::SyncSender<
            mondrian_core::Result<Option<crate::openfx_host::OpenFxPrivateStateProposal>>,
        >,
    },
}

#[derive(Default)]
struct Pending {
    next: u64,
    work: OverlayWork,
    control: Option<OrderedControl>,
    background: Option<ParametricBackgroundRequest>,
}

/// Draw coalesces independently of the single waiting input. Each accepted
/// input owns its reply, even when a Draw is replaced. Native callbacks run
/// serially on the original worker, outside the mutex.
#[derive(Default)]
pub(crate) struct ViewerOverlaySlot(Mutex<Pending>);

impl ViewerOverlaySlot {
    pub(crate) fn replace(&self, generation: u64, binding: ViewerOverlayBinding) -> bool {
        let Ok(mut state) = self.0.lock() else {
            return false;
        };
        let Some(serial) = state.next.checked_add(1) else {
            return false;
        };
        if matches!(state.work, OverlayWork::Closed) {
            return false;
        }
        state.next = serial;
        state.work = OverlayWork::Queued(ViewerOverlayRequest {
            serial,
            generation,
            binding,
            retry_at: None,
            preparation_deadline: None,
        });
        true
    }

    pub(crate) fn submit_input(
        &self,
        generation: u64,
        binding: ViewerOverlayBinding,
        input: OverlayInput,
    ) -> Option<ViewerOverlayInputReply> {
        let mut state = self.0.lock().ok()?;
        if matches!(state.work, OverlayWork::Closed) || state.control.is_some() {
            return None;
        }
        let (reply, receiver) = mpsc::sync_channel(1);
        state.control = Some(OrderedControl::Input(ViewerOverlayInputRequest {
            generation,
            binding,
            input,
            reply,
        }));
        Some(receiver)
    }

    pub(crate) fn submit_private_state(
        &self,
        generation: u64,
        occurrence: EffectProcessorOccurrenceId,
        frame: PresentedOpenFxFrame,
        deadline: Instant,
        button: Option<String>,
    ) -> Option<PrivateStateReply> {
        let mut state = self.0.lock().ok()?;
        if matches!(state.work, OverlayWork::Closed) || state.control.is_some() {
            return None;
        }
        let (reply, receiver) = mpsc::sync_channel(1);
        state.control = Some(OrderedControl::PrivateState {
            generation,
            occurrence,
            frame,
            deadline,
            button,
            reply,
        });
        Some(receiver)
    }

    pub(crate) fn dispatch_delay(&self, now: Instant) -> Option<Duration> {
        let state = self.0.lock().ok()?;
        if state.control.is_some() || state.background.is_some() {
            return Some(Duration::ZERO);
        }
        match &state.work {
            OverlayWork::Queued(request) => Some(
                request
                    .retry_at
                    .map_or(Duration::ZERO, |retry| retry.saturating_duration_since(now)),
            ),
            _ => None,
        }
    }

    pub(crate) fn has_completed(&self, generation: u64) -> bool {
        self.0.lock().is_ok_and(|state| {
            matches!(
                &state.work,
                OverlayWork::Ready { request, .. }
                    if request.generation == generation
            )
        })
    }

    pub(crate) fn take_completed(
        &self,
        generation: u64,
        binding: &ViewerOverlayBinding,
    ) -> Option<OpenFxViewerDraw> {
        let mut state = self.0.lock().ok()?;
        if !matches!(&state.work, OverlayWork::Ready { request, .. }
            if request.generation == generation && request.binding == *binding)
        {
            return None;
        }
        let OverlayWork::Ready { draw, .. } = std::mem::take(&mut state.work) else {
            unreachable!("validated overlay completion")
        };
        Some(*draw)
    }

    /// Called only by the worker that owns the composited frame, after trying
    /// to dequeue ordinary frame work. Returns true when the UI can take a reply.
    pub(crate) fn dispatch_next(
        &self,
        scratch: &mut mondrian_renderer::TimelineCompositeScratch,
    ) -> bool {
        let control = self.0.lock().ok().and_then(|mut state| state.control.take());
        if let Some(OrderedControl::PrivateState {
            occurrence,
            frame,
            deadline,
            button,
            reply,
            ..
        }) = control
        {
            let origin = frame.origin();
            let result = if Instant::now() >= deadline {
                Err(private_state_unavailable())
            } else {
                crate::openfx_effect::invoke_retained_openfx_native_owner(
                    scratch,
                    occurrence,
                    origin,
                    crate::openfx_host::OpenFxPrivateStateProposal::temporary_bytes(),
                    |session, remaining| {
                        if !session.admit_presented_frame(origin) {
                            return Ok(None);
                        }
                        match button {
                            Some(name) => session.press_button(origin, deadline, remaining, name),
                            None => session.capture_private_state(origin, deadline, remaining),
                        }
                        .map(Some)
                    },
                )
                .and_then(|value| value.ok_or_else(private_state_unavailable))
            };
            return reply.try_send(result).is_ok();
        }
        if let Some(OrderedControl::Input(request)) = control {
            let binding = &request.binding;
            let deadline = Instant::now() + VIEWER_OVERLAY_DRAW_BUDGET;
            let result = crate::openfx_effect::invoke_retained_openfx_overlay_owner(
                scratch,
                binding.occurrence,
                binding.frame.origin(),
                if request.input.allows_bytes_edits() {
                    OpenFxOverlayCompletion::temporary_input_bytes()
                } else {
                    0
                },
                |session, remaining| {
                    let exact_view = session
                        .overlay_for_presentation(binding.frame.origin())
                        .and_then(|frame| {
                            let projection = binding.frame.projection()?.canonical_projection(
                                frame,
                                binding.presentation,
                                binding.pixels_per_point,
                            )?;
                            let (geometry, _) = projection
                                .native_geometry(binding.palette, frame.uses_legacy_raster())?;
                            Some((frame, geometry))
                        });
                    if let Some((frame, geometry)) = exact_view {
                        return session
                            .input_overlay_before(
                                frame,
                                geometry,
                                request.input,
                                deadline,
                                Some(remaining),
                            )
                            .map(Some);
                    }
                    if matches!(request.input, OverlayInput::LoseFocus) {
                        // Old geometry cannot authorize input. Close retires
                        // the old Interact (including focus) on the same owner.
                        return session.close_overlay_before(deadline, Some(remaining)).map(Some);
                    }
                    Ok(None)
                },
            )
            .map(|reply| {
                reply.unwrap_or_else(|| {
                    OpenFxOverlayCompletion::without_payload(OverlayResult::Stale)
                })
            });
            return request.reply.try_send(result).is_ok();
        }
        let started = Instant::now();
        let Some(mut request) = self.take_request(started) else {
            return self.dispatch_background(scratch);
        };
        if request.preparation_deadline.is_some_and(|deadline| deadline <= started) {
            return self.complete(
                request,
                Some(OpenFxViewerDraw {
                    completion: OpenFxOverlayCompletion::without_payload(OverlayResult::Stale),
                    projection: None,
                }),
                started,
            );
        }
        let binding = &request.binding;
        let reply = crate::openfx_effect::draw_retained_openfx_overlay(
            scratch,
            binding.occurrence,
            binding.frame,
            |native_frame| {
                let projection = binding.frame.projection()?.canonical_projection(
                    native_frame,
                    binding.presentation,
                    binding.pixels_per_point,
                )?;
                let legacy = native_frame.uses_legacy_raster();
                let (geometry, clip_projection) =
                    projection.native_geometry(binding.palette, legacy)?;
                let budget = if legacy {
                    request.preparation_deadline.get_or_insert(started + LEGACY_GL_DRAW_BUDGET);
                    LEGACY_GL_DRAW_BUDGET
                } else {
                    VIEWER_OVERLAY_DRAW_BUDGET
                };
                Some((geometry, clip_projection, started + budget, projection))
            },
        );
        let draw = match reply {
            Ok(Some((completion, projection))) => {
                OpenFxViewerDraw { completion, projection: Some(projection) }
            }
            Ok(None) => OpenFxViewerDraw {
                completion: OpenFxOverlayCompletion::without_payload(OverlayResult::Stale),
                projection: None,
            },
            Err(error) => {
                tracing::warn!(%error, "OpenFX Viewer draw stopped");
                self.complete(request, None, Instant::now());
                return false;
            }
        };
        self.complete(request, Some(draw), Instant::now())
    }

    pub(crate) fn submit_parametric_background(
        &self,
        generation: u64,
        binding: ParametricBackgroundBinding,
    ) -> Option<ParametricBackgroundReply> {
        let mut state = self.0.lock().ok()?;
        if matches!(state.work, OverlayWork::Closed) || state.background.is_some() {
            return None;
        }
        let (reply, receiver) = mpsc::sync_channel(1);
        state.background = Some(ParametricBackgroundRequest { generation, binding, reply });
        Some(receiver)
    }

    fn dispatch_background(
        &self,
        scratch: &mut mondrian_renderer::TimelineCompositeScratch,
    ) -> bool {
        let Some(request) = self.0.lock().ok().and_then(|mut state| state.background.take()) else {
            return false;
        };
        let binding = request.binding;
        let origin = binding.frame.origin();
        let budget = crate::openfx_host::OpenFxFilterSession::parametric_background_working_bytes(
            binding.view,
        );
        let raster = budget.ok().and_then(|bytes| {
            let deadline = Instant::now() + LEGACY_GL_DRAW_BUDGET;
            crate::openfx_effect::invoke_retained_openfx_overlay_owner(
                scratch,
                binding.occurrence,
                origin,
                bytes,
                |session, _remaining| {
                    let Some(frame) = session.overlay_for_presentation(origin) else {
                        return Ok(None);
                    };
                    // The renderer already reserved this transfer's full peak.
                    session
                        .draw_parametric_background(
                            frame,
                            &binding.name,
                            binding.view,
                            deadline,
                            bytes,
                        )
                        .map(Some)
                },
            )
            .map_err(|error| tracing::warn!(%error, "OpenFX parameter background stopped"))
            .ok()
            .flatten()
        });
        request.reply.try_send(raster).is_ok()
    }

    fn take_request(&self, now: Instant) -> Option<ViewerOverlayRequest> {
        let mut state = self.0.lock().ok()?;
        if !matches!(&state.work, OverlayWork::Queued(request)
            if request.retry_at.is_none_or(|retry| retry <= now))
        {
            return None;
        }
        let OverlayWork::Queued(request) = std::mem::take(&mut state.work) else {
            unreachable!("validated queued overlay")
        };
        state.work = OverlayWork::Drawing {
            generation: request.generation,
            serial: request.serial,
        };
        Some(request)
    }

    fn complete(
        &self,
        mut request: ViewerOverlayRequest,
        mut draw: Option<OpenFxViewerDraw>,
        now: Instant,
    ) -> bool {
        let Ok(mut state) = self.0.lock() else {
            return false;
        };
        if !matches!(state.work, OverlayWork::Drawing { generation, serial }
            if (generation, serial) == (request.generation, request.serial))
        {
            return false;
        }
        if let Some(draw) = &mut draw
            && matches!(
                draw.completion.result,
                OverlayResult::LegacyPreparation { ready: false }
            )
        {
            if let Some(deadline) = request.preparation_deadline.filter(|deadline| *deadline > now)
            {
                request.retry_at = Some((now + LEGACY_GL_PREPARATION_RETRY).min(deadline));
                state.work = OverlayWork::Queued(request);
                return false;
            }
            draw.completion = OpenFxOverlayCompletion::without_payload(OverlayResult::Stale);
            draw.projection = None;
        }
        state.work = match draw {
            Some(draw) => OverlayWork::Ready { request, draw: Box::new(draw) },
            None => OverlayWork::Idle,
        };
        matches!(state.work, OverlayWork::Ready { .. })
    }

    /// Revoke the pending draw, an in-flight delivery, or its completed reply.
    pub(crate) fn cancel(&self) {
        if let Ok(mut state) = self.0.lock()
            && !matches!(state.work, OverlayWork::Closed)
        {
            state.work = OverlayWork::Idle;
        }
    }

    pub(crate) fn prune_before(&self, generation: u64) {
        if let Ok(mut state) = self.0.lock() {
            if state.background.as_ref().is_some_and(|request| request.generation < generation) {
                state.background = None;
            }
            if state.control.as_ref().is_some_and(|control| match control {
                OrderedControl::Input(input) => {
                    input.generation < generation && !matches!(input.input, OverlayInput::LoseFocus)
                }
                OrderedControl::PrivateState { generation: queued, .. } => *queued < generation,
            }) {
                // The dropped sender resolves the waiting ticket as cancelled.
                state.control = None;
            }
            let work_generation = match &state.work {
                OverlayWork::Queued(request) | OverlayWork::Ready { request, .. } => {
                    request.generation
                }
                OverlayWork::Drawing { generation, .. } => *generation,
                OverlayWork::Idle | OverlayWork::Closed => return,
            };
            if work_generation < generation {
                state.work = OverlayWork::Idle;
            }
        }
    }

    pub(crate) fn close(&self) {
        if let Ok(mut state) = self.0.lock() {
            state.work = OverlayWork::Closed;
            state.control = None;
            state.background = None;
        }
    }
}

fn private_state_unavailable() -> mondrian_core::MondrianError {
    mondrian_core::MondrianError::WorkflowStepFailed {
        step_id: "openfx_native_control".into(),
        reason: "the published native owner is no longer available".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_effects::{
        EffectProcessorExecutionOrigin, EffectProcessorFeedback, EffectProcessorFeedbackSnapshot,
    };
    use mondrian_ui_core::types::Rect;
    use mondrian_ui_widgets::ViewerExternalTexturePresentation;

    fn binding() -> ViewerOverlayBinding {
        let origin = OpenFxNativeFrameIdentity::from_feedback(&EffectProcessorFeedback {
            owner: mondrian_core::EffectProcessorOwnerId::new(),
            origin: EffectProcessorExecutionOrigin::SupervisedChild {
                process_id: std::process::id().try_into().unwrap(),
            },
            snapshot: EffectProcessorFeedbackSnapshot::new(1, 1, 0, None, None, Vec::new())
                .unwrap(),
        })
        .unwrap();
        let projection =
            OpenFxViewerLayerProjection::new([1; 2], [1.0, 0.0, 0.0, 0.0, 1.0, 0.0], [1; 2])
                .unwrap();
        let rect = Rect::new(0.0, 0.0, 1.0, 1.0);
        ViewerOverlayBinding {
            occurrence: mondrian_core::EffectId::new().into(),
            frame: PresentedOpenFxFrame::for_test(
                ViewerOverlayWorker::VisualExecution,
                origin,
                projection,
            ),
            texture_key: "viewed-frame".into(),
            presentation: ViewerPresentationGeometry {
                canvas_rect: rect,
                visible_rect: rect,
                presentation: ViewerExternalTexturePresentation::full_frame(1, 1).unwrap(),
            },
            pixels_per_point: 1.0,
            palette: [[0.0; 4]; 7],
        }
    }

    fn preparing() -> OpenFxViewerDraw {
        OpenFxViewerDraw {
            completion: OpenFxOverlayCompletion::without_payload(
                OverlayResult::LegacyPreparation { ready: false },
            ),
            projection: None,
        }
    }

    #[test]
    fn legacy_preparation_waits_and_loses_authority_on_replacement() {
        let slot = ViewerOverlaySlot::default();
        let now = Instant::now();
        assert!(slot.replace(1, binding()));
        let mut draw = slot.take_request(now).unwrap();
        let deadline = now + LEGACY_GL_DRAW_BUDGET;
        draw.preparation_deadline = Some(deadline);
        let serial = draw.serial;
        assert!(!slot.complete(draw, Some(preparing()), now));
        assert!(!slot.has_completed(1));
        let delay = LEGACY_GL_PREPARATION_RETRY.min(LEGACY_GL_DRAW_BUDGET);
        assert_eq!(slot.dispatch_delay(now), Some(delay));
        assert!(slot.take_request(now).is_none());

        let admitted = now + delay;
        let retry = slot.take_request(admitted).unwrap();
        assert_eq!(retry.serial, serial);
        assert_eq!(retry.preparation_deadline, Some(deadline));
        assert!(slot.replace(2, binding()));
        assert!(!slot.complete(retry, Some(preparing()), admitted));
        assert_eq!(slot.dispatch_delay(admitted), Some(Duration::ZERO));
        assert_eq!(slot.take_request(admitted).unwrap().generation, 2);
    }

    #[test]
    fn expired_legacy_preparation_completes_without_another_attempt() {
        let slot = ViewerOverlaySlot::default();
        let binding = binding();
        let now = Instant::now();
        assert!(slot.replace(1, binding.clone()));
        let mut draw = slot.take_request(now).unwrap();
        draw.preparation_deadline = Some(now);
        assert!(slot.complete(draw, Some(preparing()), now));
        assert_eq!(slot.dispatch_delay(now), None);
        assert_eq!(
            slot.take_completed(1, &binding).unwrap().completion.result,
            OverlayResult::Stale,
        );
    }
}
