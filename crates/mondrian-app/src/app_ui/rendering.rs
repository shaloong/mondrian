//! Shared frame rendering helpers for app UI winit windows.
//!
//! Product shells and developer galleries should share the same text-atlas
//! upload and surface-present path so renderer behavior does not drift between
//! test windows and the real app shell.

use mondrian_core::ColorSpace;
use mondrian_ui_renderer::{
    DrawCommand, ExternalTextureKey, ExternalTextureRegistrationError, ExternalTextureTransfer,
    GlyphUpload, UiRenderer, UiSurfacePresentation, UiSurfacePresentationError,
};
use mondrian_ui_text::{resolve_text_commands, TextRenderer};
use std::time::Instant;

const SLOW_FRAME_CPU_MICROS: u64 = 16_000;
const HIGH_GPU_UPLOAD_BYTES: u64 = 4 * 1024 * 1024;
const HIGH_ATLAS_OCCUPANCY_BPS: u16 = 8_500;
const LOW_LARGEST_FREE_RECT_PIXELS: u64 = 64 * 64;

/// Resource diagnostics observed while rendering an app UI frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AppUiFrameDiagnostics {
    /// Text glyphs that failed rasterization or atlas allocation.
    pub text_missing_glyphs: u32,
    /// Raster images that failed upload or image-atlas allocation.
    pub raster_image_failures: u32,
    /// Raster images rejected because their declared color space is unsupported.
    pub unsupported_raster_color_spaces: u32,
    /// External texture draw commands whose key was missing from the renderer registry.
    pub external_texture_failures: u32,
}

impl AppUiFrameDiagnostics {
    /// Whether the frame rendered with any missing UI resource.
    pub fn has_failures(self) -> bool {
        self.text_missing_glyphs > 0
            || self.raster_image_failures > 0
            || self.unsupported_raster_color_spaces > 0
            || self.external_texture_failures > 0
    }
}

/// Structured frame-cost and resource-pressure metrics for a presented app UI frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AppUiFrameMetrics {
    /// Draw commands after text resolution and raster-image fallback resolution.
    pub command_count: usize,
    /// Low-level render batches produced before render-pass filtering.
    pub batch_count: usize,
    /// Vertices produced before render-pass filtering.
    pub vertex_count: usize,
    /// CPU time spent in the full app UI frame path, including text resolution,
    /// glyph uploads, raster image resolution, batching, and surface present.
    pub frame_cpu_time_micros: u64,
    /// CPU time spent inside the low-level renderer entry point.
    pub renderer_cpu_time_micros: u64,
    /// Bytes uploaded to the glyph atlas this frame.
    pub glyph_upload_bytes: u64,
    /// Bytes uploaded to the renderer-owned raster-image atlas this frame.
    pub raster_image_upload_bytes: u64,
    /// Bytes uploaded by the low-level renderer entry point.
    pub renderer_upload_bytes: u64,
    /// Total UI upload bytes observed by this app UI frame path.
    pub total_upload_bytes: u64,
    /// Renderer-owned raster image atlas entries after this frame.
    pub image_atlas_entries: usize,
    /// Renderer-owned raster image atlas occupancy in basis points.
    pub image_atlas_occupancy_bps: u16,
    /// Largest reusable raster image atlas free rectangle area.
    pub image_atlas_largest_free_rect_pixels: u64,
    /// Raster image atlas page resets triggered by this frame.
    pub image_atlas_page_resets_this_frame: u32,
    /// Raster image atlas allocation failures accumulated by the renderer.
    pub image_atlas_failed_allocations: u64,
    /// External GPU textures registered with the UI renderer.
    pub external_texture_entries: usize,
    /// External texture draw commands whose key was missing from the renderer registry.
    pub external_texture_failures: u32,
    /// Render batches that sampled an external GPU texture.
    pub external_texture_batches: usize,
    /// Viewer batches decoded from target surface code values.
    pub surface_code_value_batches: usize,
    /// ICC/device-code batches carried through direct sRGB.
    pub device_code_value_batches: usize,
    /// Whether presentation used the wide-gamut/HDR linear carrier pass.
    pub surface_carrier_active: bool,
    /// Whether carrier attachments were rebuilt for this frame size.
    pub surface_carrier_target_rebuilt: bool,
}

impl AppUiFrameMetrics {
    fn from_stats(
        frame_cpu_time_micros: u64,
        glyph_upload_bytes: u64,
        render_stats: mondrian_ui_renderer::UiRenderFrameStats,
    ) -> Self {
        let image_atlas_occupancy_bps = render_stats
            .image_atlas_used_pixels
            .saturating_mul(10_000)
            .checked_div(render_stats.image_atlas_total_pixels)
            .unwrap_or(0)
            .min(10_000) as u16;
        Self {
            command_count: render_stats.command_count,
            batch_count: render_stats.batch_count,
            vertex_count: render_stats.vertex_count,
            frame_cpu_time_micros,
            renderer_cpu_time_micros: render_stats.frame_cpu_time_micros,
            glyph_upload_bytes,
            raster_image_upload_bytes: render_stats.raster_image_upload_bytes,
            renderer_upload_bytes: render_stats.gpu_upload_bytes,
            total_upload_bytes: glyph_upload_bytes.saturating_add(render_stats.gpu_upload_bytes),
            image_atlas_entries: render_stats.image_atlas_entries,
            image_atlas_occupancy_bps,
            image_atlas_largest_free_rect_pixels: render_stats.image_atlas_largest_free_rect_pixels,
            image_atlas_page_resets_this_frame: render_stats.image_atlas_page_resets_this_frame,
            image_atlas_failed_allocations: render_stats.image_atlas_failed_allocations,
            external_texture_entries: render_stats.external_texture_entries,
            external_texture_failures: render_stats.failed_external_textures,
            external_texture_batches: render_stats.submitted_external_texture_batches,
            surface_code_value_batches: render_stats.submitted_surface_code_value_batches,
            device_code_value_batches: render_stats.submitted_device_code_value_batches,
            surface_carrier_active: render_stats.surface_carrier_active,
            surface_carrier_target_rebuilt: render_stats.surface_carrier_target_rebuilt,
        }
    }

    /// Whether this frame crossed a slow CPU-frame threshold.
    pub fn is_slow_frame(self) -> bool {
        self.frame_cpu_time_micros >= SLOW_FRAME_CPU_MICROS
    }

    /// Whether this frame uploaded enough data to be worth surfacing.
    pub fn has_high_upload_pressure(self) -> bool {
        self.total_upload_bytes >= HIGH_GPU_UPLOAD_BYTES
    }

    /// Whether the raster image atlas is near pressure or has churned.
    pub fn has_image_atlas_pressure(self) -> bool {
        self.image_atlas_page_resets_this_frame > 0
            || self.image_atlas_failed_allocations > 0
            || self.image_atlas_occupancy_bps >= HIGH_ATLAS_OCCUPANCY_BPS
            || (self.image_atlas_entries > 0
                && self.image_atlas_largest_free_rect_pixels <= LOW_LARGEST_FREE_RECT_PIXELS)
    }
}

/// App UI frame pressure event suitable for structured logs and future overlays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppUiFramePressure {
    /// Whether the full app UI frame crossed the slow CPU-frame threshold.
    pub slow_frame: bool,
    /// Whether the frame uploaded enough data to indicate resource churn.
    pub high_upload: bool,
    /// Whether the renderer-owned raster image atlas is under pressure.
    pub image_atlas_pressure: bool,
    /// Metrics that caused this pressure event.
    pub metrics: AppUiFrameMetrics,
}

impl AppUiFramePressure {
    fn from_metrics(metrics: AppUiFrameMetrics) -> Option<Self> {
        let pressure = Self {
            slow_frame: metrics.is_slow_frame(),
            high_upload: metrics.has_high_upload_pressure(),
            image_atlas_pressure: metrics.has_image_atlas_pressure(),
            metrics,
        };
        (pressure.slow_frame || pressure.high_upload || pressure.image_atlas_pressure)
            .then_some(pressure)
    }

    fn signature(self) -> AppUiFramePressureSignature {
        AppUiFramePressureSignature {
            slow_frame: self.slow_frame,
            high_upload: self.high_upload,
            image_atlas_pressure: self.image_atlas_pressure,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AppUiFramePressureSignature {
    slow_frame: bool,
    high_upload: bool,
    image_atlas_pressure: bool,
}

/// Backend-level surface event observed while acquiring or presenting a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppUiBackendEvent {
    /// The surface produced a suboptimal texture that can be presented, but the
    /// backend recommends reconfiguration soon.
    SurfaceSuboptimal,
    /// The backend timed out while acquiring the next surface texture.
    SurfaceTimeout,
    /// The surface is occluded and skipped this frame.
    SurfaceOccluded,
    /// The surface became outdated and was reconfigured.
    SurfaceOutdated,
    /// The surface was lost and was reconfigured.
    SurfaceLost,
    /// A non-exhaustive backend surface state was reported by wgpu.
    SurfaceUnavailable,
}

/// Result of submitting one app UI frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppUiFrameResult {
    /// The frame rendered and was presented to the surface.
    Presented {
        /// The frame uploaded atlas resources that should be visible on a
        /// deterministic follow-up frame across all backends.
        uploaded_resources: bool,
        /// Resource diagnostics for this frame.
        diagnostics: AppUiFrameDiagnostics,
        /// Structured frame-cost and resource-pressure metrics.
        metrics: AppUiFrameMetrics,
        /// Optional backend event for presented frames.
        backend_event: Option<AppUiBackendEvent>,
    },
    /// The surface was temporarily unavailable and the frame was skipped.
    Skipped {
        /// Backend event that caused the skip.
        backend_event: AppUiBackendEvent,
    },
    /// The surface was lost/outdated and was reconfigured for the next frame.
    Reconfigured {
        /// Backend event that caused the reconfigure.
        backend_event: AppUiBackendEvent,
    },
}

impl AppUiFrameResult {
    /// Whether the window should request another redraw immediately.
    pub fn needs_follow_up_redraw(self) -> bool {
        match self {
            AppUiFrameResult::Presented { uploaded_resources, .. } => uploaded_resources,
            AppUiFrameResult::Reconfigured { .. } => true,
            AppUiFrameResult::Skipped { .. } => false,
        }
    }

    /// Resource diagnostics for presented frames.
    pub fn diagnostics(self) -> AppUiFrameDiagnostics {
        match self {
            AppUiFrameResult::Presented { diagnostics, .. } => diagnostics,
            AppUiFrameResult::Skipped { .. } | AppUiFrameResult::Reconfigured { .. } => {
                AppUiFrameDiagnostics::default()
            }
        }
    }

    /// Structured metrics for presented frames.
    pub fn metrics(self) -> AppUiFrameMetrics {
        match self {
            AppUiFrameResult::Presented { metrics, .. } => metrics,
            AppUiFrameResult::Skipped { .. } | AppUiFrameResult::Reconfigured { .. } => {
                AppUiFrameMetrics::default()
            }
        }
    }

    /// Backend surface event associated with this frame, if any.
    pub fn backend_event(self) -> Option<AppUiBackendEvent> {
        match self {
            AppUiFrameResult::Presented { backend_event, .. } => backend_event,
            AppUiFrameResult::Skipped { backend_event }
            | AppUiFrameResult::Reconfigured { backend_event } => Some(backend_event),
        }
    }
}

/// Emits render resource diagnostics once per changed failure count.
#[derive(Debug, Default)]
pub struct AppUiRenderDiagnosticReporter {
    last_reported: Option<AppUiFrameDiagnostics>,
    last_backend_event: Option<AppUiBackendEvent>,
    last_pressure: Option<AppUiFramePressureSignature>,
}

impl AppUiRenderDiagnosticReporter {
    /// Return diagnostics that should be logged for this frame, if any.
    pub fn changed_failure(&mut self, result: AppUiFrameResult) -> Option<AppUiFrameDiagnostics> {
        let diagnostics = result.diagnostics();
        if !diagnostics.has_failures() {
            self.last_reported = None;
            return None;
        }
        if self.last_reported == Some(diagnostics) {
            return None;
        }
        self.last_reported = Some(diagnostics);
        Some(diagnostics)
    }

    /// Return backend diagnostics that should be logged for this frame, if any.
    pub fn changed_backend_event(&mut self, result: AppUiFrameResult) -> Option<AppUiBackendEvent> {
        let event = result.backend_event();
        if event.is_none() {
            self.last_backend_event = None;
            return None;
        }
        if self.last_backend_event == event {
            return None;
        }
        self.last_backend_event = event;
        event
    }

    /// Return frame pressure that should be logged for this frame, if any.
    pub fn changed_pressure(&mut self, result: AppUiFrameResult) -> Option<AppUiFramePressure> {
        let pressure = AppUiFramePressure::from_metrics(result.metrics());
        let Some(pressure) = pressure else {
            self.last_pressure = None;
            return None;
        };
        let signature = pressure.signature();
        if self.last_pressure == Some(signature) {
            return None;
        }
        self.last_pressure = Some(signature);
        Some(pressure)
    }
}

/// GPU frame renderer shared by app UI and demo windows.
pub struct AppUiFrameRenderer {
    ui_renderer: UiRenderer,
    text_renderer: TextRenderer,
    openfx_overlay_texture: Option<(u64, wgpu::Texture)>,
    web_textures: std::collections::HashMap<String, (uuid::Uuid, wgpu::Texture)>,
}

impl AppUiFrameRenderer {
    /// Create a renderer for a configured wgpu surface format.
    pub fn new(device: &wgpu::Device, surface_format: wgpu::TextureFormat) -> Self {
        Self {
            ui_renderer: UiRenderer::new(device, surface_format),
            text_renderer: TextRenderer::new(),
            openfx_overlay_texture: None,
            web_textures: Default::default(),
        }
    }

    /// Create a renderer bound to the configured native surface carrier.
    pub fn new_for_surface(
        device: &wgpu::Device,
        surface_format: wgpu::TextureFormat,
        surface_color_space: wgpu::SurfaceColorSpace,
        output_color_space: ColorSpace,
        transparency: Option<(wgpu::CompositeAlphaMode, u32)>,
    ) -> Result<Self, UiSurfacePresentationError> {
        let mut presentation = UiSurfacePresentation::for_surface(
            surface_format,
            surface_color_space,
            output_color_space,
        )?;
        if let Some((alpha_mode, radius)) = transparency {
            presentation = presentation.with_transparency(alpha_mode, radius)?;
        }
        Ok(Self {
            ui_renderer: UiRenderer::from_presentation(device, presentation),
            text_renderer: TextRenderer::new(),
            openfx_overlay_texture: None,
            web_textures: Default::default(),
        })
    }

    /// Register or replace a GPU texture view for viewer/UI external texture draws.
    ///
    /// Callers keep ownership of the texture allocation. The renderer owns only
    /// a bind-group reference keyed by a stable frame/content identifier.
    pub fn register_external_texture_view(
        &mut self,
        device: &wgpu::Device,
        key: ExternalTextureKey,
        texture_view: &wgpu::TextureView,
        transfer: ExternalTextureTransfer,
    ) -> Result<(), ExternalTextureRegistrationError> {
        self.ui_renderer
            .register_external_texture_view(device, key, texture_view, transfer)
    }

    /// Remove a previously registered external GPU texture view.
    pub fn unregister_external_texture(&mut self, key: &ExternalTextureKey) -> bool {
        self.ui_renderer.unregister_external_texture(key)
    }

    /// Number of external GPU texture views currently registered with the UI renderer.
    pub fn external_texture_count(&self) -> usize {
        self.ui_renderer.external_texture_count()
    }

    // Browser bitmaps change independently of the static icon atlas. A new
    // renderer after device/display recreation can repopulate from CPU frames.
    pub(super) fn sync_web_panels(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        panels: &super::extensions::web::Panels,
    ) -> usize {
        let mut uploaded_bytes = 0;
        let renderer = &mut self.ui_renderer;
        self.web_textures.retain(|name, _| {
            if panels.frames().any(|frame| frame.key == *name) {
                return true;
            }
            renderer.unregister_external_texture(&ExternalTextureKey::new(name.clone()).unwrap());
            false
        });
        for frame in panels.frames() {
            if self
                .web_textures
                .get(&frame.key)
                .is_some_and(|(serial, _)| *serial == frame.serial)
            {
                continue;
            }
            let [width, height] = frame.size;
            let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
            let resident = self
                .web_textures
                .get(&frame.key)
                .filter(|(_, texture)| texture.size() == size)
                .map(|(serial, _)| *serial);
            if resident.is_none() {
                let texture = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("Web panel"),
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: if cfg!(target_os = "linux") {
                        wgpu::TextureFormat::Rgba8UnormSrgb
                    } else {
                        wgpu::TextureFormat::Bgra8UnormSrgb
                    },
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                self.register_external_texture_view(
                    device,
                    ExternalTextureKey::new(frame.key.clone()).unwrap(),
                    &texture.create_view(&Default::default()),
                    ExternalTextureTransfer::Linear,
                )
                .expect("sRGB texture samples are linear");
                self.web_textures.insert(frame.key.clone(), (frame.serial, texture));
            }
            let (serial, texture) =
                self.web_textures.get_mut(&frame.key).expect("registered panel texture");
            let rows = frame.upload_rows(resident);
            if !rows.is_empty() {
                let mut target = texture.as_image_copy();
                target.origin.y = rows.start;
                let stride = width as usize * 4;
                let data = &frame.pixels[rows.start as usize * stride..rows.end as usize * stride];
                queue.write_texture(
                    target,
                    data,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(width * 4),
                        rows_per_image: None,
                    },
                    wgpu::Extent3d { height: rows.end - rows.start, ..size },
                );
                uploaded_bytes += data.len();
            }
            // A layout-only change still advances the base for the next bitmap.
            *serial = frame.serial;
        }
        uploaded_bytes
    }

    /// Reuse one renderer-owned texture for the currently selected legacy overlay.
    pub(super) fn sync_openfx_overlay_texture(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        upload: Option<&super::openfx_overlay_paint::OverlayTextureUpload>,
    ) -> bool {
        let key = ExternalTextureKey::new(super::openfx_overlay_paint::RASTER_TEXTURE_KEY)
            .expect("valid OpenFX overlay texture key");
        let Some(upload) = upload else {
            if self.openfx_overlay_texture.take().is_some() {
                self.unregister_external_texture(&key);
            }
            return true;
        };
        if self
            .openfx_overlay_texture
            .as_ref()
            .is_some_and(|(serial, _)| *serial == upload.serial)
        {
            return true;
        }
        let [width, height] = upload.raster.extent;
        let limit = device.limits().max_texture_dimension_2d;
        if width > limit || height > limit {
            if self.openfx_overlay_texture.take().is_some() {
                self.unregister_external_texture(&key);
            }
            return false;
        }
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        if self
            .openfx_overlay_texture
            .as_ref()
            .is_none_or(|(_, texture)| texture.size() != size)
        {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("OpenFX legacy Viewer overlay"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&Default::default());
            self.register_external_texture_view(
                device,
                key,
                &view,
                ExternalTextureTransfer::Linear,
            )
            .expect("sRGB texture samples are linear");
            self.openfx_overlay_texture = Some((upload.serial, texture));
        }
        let (serial, texture) =
            self.openfx_overlay_texture.as_mut().expect("allocated overlay texture");
        queue.write_texture(
            texture.as_image_copy(),
            &upload.raster.rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            size,
        );
        *serial = upload.serial;
        true
    }

    /// Resolve text draw commands, upload pending glyphs, and present a frame.
    /// The acquired texture owns the physical attachment extent; a newer native
    /// window-size observation cannot resize attachments for an older surface frame.
    pub fn render_draw_commands(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        surface: &wgpu::Surface<'_>,
        config: &wgpu::SurfaceConfiguration,
        commands: Vec<DrawCommand>,
    ) -> AppUiFrameResult {
        let acquired = observe_ui_frame_stage("acquire_surface", || surface.get_current_texture());
        let result = self.render_acquired_draw_commands(device, queue, acquired, config, commands);
        if matches!(result, AppUiFrameResult::Reconfigured { .. }) {
            surface.configure(device, config);
        }
        result
    }

    /// Record and present through the same renderer with a caller-owned drawable.
    /// The caller keeps configure/acquire excluded until this operation returns.
    pub(crate) fn render_acquired_draw_commands(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        acquired: wgpu::CurrentSurfaceTexture,
        config: &wgpu::SurfaceConfiguration,
        commands: Vec<DrawCommand>,
    ) -> AppUiFrameResult {
        let frame_started = Instant::now();
        let resolved_text = observe_ui_frame_stage("resolve_text", || {
            resolve_text_commands(commands, &mut self.text_renderer)
        });
        let text_stats = resolved_text.stats;
        let commands = resolved_text.commands;
        let pending = renderer_glyph_uploads(self.text_renderer.take_pending_uploads());
        let uploaded_glyphs = !pending.is_empty();
        let glyph_upload_stats = if uploaded_glyphs {
            observe_ui_frame_stage("upload_glyphs", || {
                self.ui_renderer.upload_glyphs(queue, &pending)
            })
        } else {
            mondrian_ui_renderer::GlyphUploadStats::default()
        };

        let (output, backend_event) = match acquired {
            wgpu::CurrentSurfaceTexture::Success(output) => (output, None),
            wgpu::CurrentSurfaceTexture::Suboptimal(output) => {
                (output, Some(AppUiBackendEvent::SurfaceSuboptimal))
            }
            wgpu::CurrentSurfaceTexture::Timeout => {
                return AppUiFrameResult::Skipped {
                    backend_event: AppUiBackendEvent::SurfaceTimeout,
                };
            }
            wgpu::CurrentSurfaceTexture::Occluded => {
                return AppUiFrameResult::Skipped {
                    backend_event: AppUiBackendEvent::SurfaceOccluded,
                };
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                return AppUiFrameResult::Reconfigured {
                    backend_event: AppUiBackendEvent::SurfaceOutdated,
                };
            }
            wgpu::CurrentSurfaceTexture::Lost => {
                return AppUiFrameResult::Reconfigured {
                    backend_event: AppUiBackendEvent::SurfaceLost,
                };
            }
            _ => {
                return AppUiFrameResult::Skipped {
                    backend_event: AppUiBackendEvent::SurfaceUnavailable,
                }
            }
        };
        let extent = output.texture.size();
        if (extent.width, extent.height) != (config.width, config.height) {
            tracing::debug!(
                acquired_width = extent.width,
                acquired_height = extent.height,
                configured_width = config.width,
                configured_height = config.height,
                "discarding an outdated surface extent before recording UI attachments"
            );
            drop(output);
            return AppUiFrameResult::Reconfigured {
                backend_event: AppUiBackendEvent::SurfaceOutdated,
            };
        }
        let view = output.texture.create_view(&Default::default());
        let render_stats = observe_ui_frame_stage("record_ui", || {
            self.ui_renderer.render_resolved_commands(
                device,
                queue,
                &view,
                &commands,
                (extent.width, extent.height),
            )
        });
        observe_ui_frame_stage("present_surface", || queue.present(output));
        presented_result(
            frame_started,
            glyph_upload_stats.upload_bytes,
            uploaded_glyphs,
            text_stats.missing_glyphs,
            render_stats,
            backend_event,
        )
    }
}

fn observe_ui_frame_stage<T>(stage: &'static str, operation: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let result = operation();
    let elapsed_us = started.elapsed().as_micros();
    if elapsed_us >= 5_000 {
        tracing::debug!(stage, elapsed_us, "slow app UI frame stage");
    }
    result
}

fn presented_result(
    frame_started: Instant,
    glyph_upload_bytes: u64,
    uploaded_glyphs: bool,
    text_missing_glyphs: u32,
    render_stats: mondrian_ui_renderer::UiRenderFrameStats,
    backend_event: Option<AppUiBackendEvent>,
) -> AppUiFrameResult {
    let frame_cpu_time_micros =
        frame_started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
    AppUiFrameResult::Presented {
        uploaded_resources: uploaded_glyphs || render_stats.uploaded_raster_images,
        diagnostics: AppUiFrameDiagnostics {
            text_missing_glyphs,
            raster_image_failures: render_stats.failed_raster_images,
            unsupported_raster_color_spaces: render_stats.unsupported_raster_color_spaces,
            external_texture_failures: render_stats.failed_external_textures,
        },
        metrics: AppUiFrameMetrics::from_stats(
            frame_cpu_time_micros,
            glyph_upload_bytes,
            render_stats,
        ),
        backend_event,
    }
}

fn renderer_glyph_uploads(uploads: Vec<mondrian_ui_text::atlas::GlyphUpload>) -> Vec<GlyphUpload> {
    uploads
        .into_iter()
        .map(|upload| GlyphUpload {
            x: upload.x,
            y: upload.y,
            width: upload.width,
            height: upload.height,
            data: upload.data,
        })
        .collect()
}

/// Offscreen RGBA8 target for tests that must inspect actual UI renderer pixels.
#[cfg(test)]
pub(super) struct TestUiFramebuffer {
    renderer: AppUiFrameRenderer,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    texture: wgpu::Texture,
    extent: wgpu::Extent3d,
}

#[cfg(test)]
impl TestUiFramebuffer {
    pub(super) fn new(size: (u32, u32)) -> Self {
        Self::create(size, false)
    }

    pub(super) fn new_with_viewer_gpu(size: (u32, u32)) -> Self {
        Self::create(size, true)
    }

    fn create((width, height): (u32, u32), with_viewer_gpu: bool) -> Self {
        assert_eq!((width * 4) % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT, 0);
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            ..Default::default()
        }))
        .expect("offscreen Viewer requires a wgpu adapter");
        let (device, queue) = if with_viewer_gpu {
            let context =
                super::window::request_app_ui_device(&adapter).expect("product Viewer GPU device");
            ((*context.device).clone(), (*context.queue).clone())
        } else {
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .expect("offscreen UI device")
        };
        let format = if with_viewer_gpu {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };
        let renderer = if with_viewer_gpu {
            AppUiFrameRenderer::new_for_surface(
                &device,
                format,
                wgpu::SurfaceColorSpace::Srgb,
                ColorSpace::Rec709,
                None,
            )
            .expect("offscreen SDR presentation contract")
        } else {
            AppUiFrameRenderer::new(&device, format)
        };
        let extent = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen Viewer"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        Self { renderer, adapter, device, queue, texture, extent }
    }

    pub(super) fn register_viewer_frame(
        &mut self,
        frame: &crate::app::preview_execution::PreviewGpuFrame,
        presentation: mondrian_ui_widgets::ViewerExternalTexturePresentation,
        key: ExternalTextureKey,
    ) -> mondrian_renderer::ViewerGpuPresentationOutputLease {
        assert!(!frame.has_heterogeneous_gpu_execution());
        let (output, completed) = self.complete_viewer_frame(frame, presentation, Vec::new());
        assert!(completed.is_empty());
        self.register_viewer_output(key, &output);
        output
    }

    pub(super) fn register_heterogeneous_viewer_frame(
        &mut self,
        host: &super::host::AppUiHost,
        frame: &mut crate::app::preview_execution::PreviewGpuFrame,
        presentation: mondrian_ui_widgets::ViewerExternalTexturePresentation,
        key: ExternalTextureKey,
    ) -> mondrian_renderer::ViewerGpuPresentationOutputLease {
        use crate::app::preview_runtime::PreviewVisualGpuCompletionDisposition;
        let inputs = frame.take_heterogeneous_gpu_inputs();
        assert!(!inputs.is_empty());
        let (output, completed) = self.complete_viewer_frame(frame, presentation, inputs);
        let execution = frame
            .take_heterogeneous_gpu_execution()
            .expect("the candidate retains its Broker lease");
        let disposition =
            host.finalize_heterogeneous_viewer_gpu(execution, &completed, false).unwrap();
        assert!(matches!(
            disposition,
            PreviewVisualGpuCompletionDisposition::PublishCurrent
        ));
        self.register_viewer_output(key, &output);
        output
    }

    fn complete_viewer_frame(
        &mut self,
        frame: &crate::app::preview_execution::PreviewGpuFrame,
        presentation: mondrian_ui_widgets::ViewerExternalTexturePresentation,
        heterogeneous_inputs: Vec<mondrian_renderer::ViewerHeterogeneousGpuInput>,
    ) -> (
        mondrian_renderer::ViewerGpuPresentationOutputLease,
        mondrian_renderer::ViewerHeterogeneousGpuCompletedBatch,
    ) {
        use crate::app::preview_execution::PreviewGpuWorkingInput;
        use mondrian_renderer::{
            ViewerGpuExecutionRequest, ViewerGpuExecutionRuntime, ViewerGpuOutputPrecision,
            ViewerSourceRect,
        };

        let mut viewer = ViewerGpuExecutionRuntime::new(&self.adapter, &self.device, &self.queue)
            .expect("offscreen Viewer GPU runtime");
        let output_precision = ViewerGpuOutputPrecision::minimum_for_display(
            frame.monitor_adaptation.monitor_color_space(),
            false,
        );
        viewer
            .prepare_program_output_backend(
                &self.device,
                &self.queue,
                frame.working_color_space,
                &frame.program_output_boundary,
                &frame.monitor_adaptation,
                output_precision,
                false,
            )
            .expect("prepare the Program Output backend");
        let PreviewGpuWorkingInput::GpuComposite { layers } = &frame.working_input;
        let source = presentation.normalized_source_rect();
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let mut record = viewer
            .record(
                &self.device,
                &self.queue,
                &mut encoder,
                ViewerGpuExecutionRequest {
                    sequence_id: frame.sequence_id,
                    timeline_frame: frame.frame,
                    width: frame.width,
                    height: frame.height,
                    working_color_space: frame.working_color_space,
                    layers,
                    heterogeneous_inputs,
                    program_output_boundary: &frame.program_output_boundary,
                    monitor_adaptation: &frame.monitor_adaptation,
                    source_rect: ViewerSourceRect {
                        x: source.x,
                        y: source.y,
                        width: source.width,
                        height: source.height,
                    },
                    output_width: presentation.output_width,
                    output_height: presentation.output_height,
                    output_precision,
                    display_calibration: None,
                    presentation_backdrop: None,
                    program_scopes: None,
                    signal_monitoring: None,
                },
            )
            .expect("record the ordinary GPU Viewer graph");
        let output = viewer.take_presentation_output(&mut record).expect("detach exact GPU output");
        let submission = record
            .submit_commands(&self.queue, encoder.finish())
            .expect("submit the Viewer frame and its native acquisitions");
        let submitted = record.assert_adapter_submission(submission.clone());
        let timeout = std::time::Duration::from_secs(5);
        let completed = if submitted.is_empty() {
            self.device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(submission),
                    timeout: Some(timeout),
                })
                .expect("complete the GPU Viewer output");
            mondrian_renderer::ViewerHeterogeneousGpuCompletedBatch::default()
        } else {
            submitted
                .wait_until(&self.device, Instant::now() + timeout)
                .expect("complete the exact heterogeneous Viewer submission")
        };
        (output, completed)
    }

    fn register_viewer_output(
        &mut self,
        key: ExternalTextureKey,
        output: &mondrian_renderer::ViewerGpuPresentationOutputLease,
    ) {
        self.renderer
            .register_external_texture_view(
                &self.device,
                key,
                output.texture_view(),
                ExternalTextureTransfer::SurfaceCodeValues,
            )
            .expect("register the completed Viewer texture");
    }

    pub(super) fn unregister_viewer_frame(&mut self, key: &ExternalTextureKey) -> bool {
        self.renderer.unregister_external_texture(key)
    }

    pub(super) fn sync_openfx_overlay_texture(
        &mut self,
        upload: Option<&super::openfx_overlay_paint::OverlayTextureUpload>,
    ) {
        assert!(self.renderer.sync_openfx_overlay_texture(&self.device, &self.queue, upload));
    }

    pub(super) fn sync_web_panels(&mut self, panels: &super::extensions::web::Panels) -> usize {
        self.renderer.sync_web_panels(&self.device, &self.queue, panels);
        self.renderer.external_texture_count()
    }

    pub(super) fn web_upload_bytes(&mut self, panels: &super::extensions::web::Panels) -> usize {
        self.renderer.sync_web_panels(&self.device, &self.queue, panels)
    }

    // Playback submits the workbench without imposing a synchronous GPU
    // readback on every frame. Pixel tests below share exactly this draw.
    pub(super) fn submit(&mut self, commands: Vec<DrawCommand>) {
        let renderer = &mut self.renderer;
        let commands = resolve_text_commands(commands, &mut renderer.text_renderer).commands;
        let glyphs = renderer_glyph_uploads(renderer.text_renderer.take_pending_uploads());
        if !glyphs.is_empty() {
            renderer.ui_renderer.upload_glyphs(&self.queue, &glyphs);
        }
        let view = self.texture.create_view(&Default::default());
        let size = (self.extent.width, self.extent.height);
        let stats = renderer.ui_renderer.render_resolved_commands(
            &self.device,
            &self.queue,
            &view,
            &commands,
            size,
        );
        assert_eq!(stats.failed_raster_images, 0);
        assert_eq!(stats.failed_external_textures, 0);
    }

    pub(super) fn render(&mut self, commands: Vec<DrawCommand>) -> Vec<u8> {
        use std::time::Duration;
        self.submit(commands);
        let size = (self.extent.width, self.extent.height);
        let row_bytes = size.0 * 4;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("offscreen Viewer readback"),
            size: u64::from(row_bytes) * u64::from(size.1),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            self.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_bytes),
                    rows_per_image: Some(size.1),
                },
            },
            self.extent,
        );
        let submission = self.queue.submit([encoder.finish()]);
        let slice = readback.slice(..);
        let (send, recv) = std::sync::mpsc::sync_channel(1);
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = send.send(result);
        });
        let timeout = Duration::from_secs(5);
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(timeout),
            })
            .expect("finish offscreen Viewer frame");
        recv.recv_timeout(timeout)
            .expect("offscreen map callback")
            .expect("map offscreen Viewer pixels");
        let pixels = slice.get_mapped_range().expect("read offscreen Viewer pixels").to_vec();
        readback.unmap();
        pixels
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn presented(
        uploaded_resources: bool,
        diagnostics: AppUiFrameDiagnostics,
        metrics: AppUiFrameMetrics,
        backend_event: Option<AppUiBackendEvent>,
    ) -> AppUiFrameResult {
        AppUiFrameResult::Presented {
            uploaded_resources,
            diagnostics,
            metrics,
            backend_event,
        }
    }

    fn failures(text_missing_glyphs: u32, raster_image_failures: u32) -> AppUiFrameDiagnostics {
        AppUiFrameDiagnostics {
            text_missing_glyphs,
            raster_image_failures,
            unsupported_raster_color_spaces: 0,
            external_texture_failures: 0,
        }
    }

    #[test]
    fn frame_result_requests_follow_up_after_resource_upload_or_reconfigure() {
        assert!(
            !presented(false, failures(2, 1), AppUiFrameMetrics::default(), None,)
                .needs_follow_up_redraw()
        );
        assert!(presented(
            true,
            AppUiFrameDiagnostics::default(),
            AppUiFrameMetrics::default(),
            None,
        )
        .needs_follow_up_redraw());
        assert!(
            AppUiFrameResult::Reconfigured { backend_event: AppUiBackendEvent::SurfaceLost }
                .needs_follow_up_redraw()
        );
        assert!(
            !AppUiFrameResult::Skipped { backend_event: AppUiBackendEvent::SurfaceTimeout }
                .needs_follow_up_redraw()
        );
    }

    #[test]
    fn render_diagnostic_reporter_only_reports_changed_failures() {
        let mut reporter = AppUiRenderDiagnosticReporter::default();
        let failed = presented(false, failures(2, 1), AppUiFrameMetrics::default(), None);
        let changed = presented(
            false,
            AppUiFrameDiagnostics {
                text_missing_glyphs: 3,
                raster_image_failures: 1,
                unsupported_raster_color_spaces: 1,
                external_texture_failures: 1,
            },
            AppUiFrameMetrics::default(),
            None,
        );
        let healthy = presented(
            false,
            AppUiFrameDiagnostics::default(),
            AppUiFrameMetrics::default(),
            None,
        );

        assert_eq!(reporter.changed_failure(failed), Some(failures(2, 1)));
        assert_eq!(reporter.changed_failure(failed), None);
        assert_eq!(
            reporter.changed_failure(changed),
            Some(AppUiFrameDiagnostics {
                text_missing_glyphs: 3,
                raster_image_failures: 1,
                unsupported_raster_color_spaces: 1,
                external_texture_failures: 1,
            })
        );
        assert_eq!(reporter.changed_failure(healthy), None);
        assert_eq!(reporter.changed_failure(failed), Some(failures(2, 1)));
    }

    #[test]
    fn render_diagnostic_reporter_only_reports_changed_backend_events() {
        let mut reporter = AppUiRenderDiagnosticReporter::default();
        let timeout =
            AppUiFrameResult::Skipped { backend_event: AppUiBackendEvent::SurfaceTimeout };
        let lost = AppUiFrameResult::Reconfigured { backend_event: AppUiBackendEvent::SurfaceLost };
        let healthy = presented(
            false,
            AppUiFrameDiagnostics::default(),
            AppUiFrameMetrics::default(),
            None,
        );

        assert_eq!(
            reporter.changed_backend_event(timeout),
            Some(AppUiBackendEvent::SurfaceTimeout)
        );
        assert_eq!(reporter.changed_backend_event(timeout), None);
        assert_eq!(
            reporter.changed_backend_event(lost),
            Some(AppUiBackendEvent::SurfaceLost)
        );
        assert_eq!(reporter.changed_backend_event(healthy), None);
        assert_eq!(
            reporter.changed_backend_event(timeout),
            Some(AppUiBackendEvent::SurfaceTimeout)
        );
    }

    #[test]
    fn frame_metrics_detect_slow_upload_and_atlas_pressure() {
        let metrics = AppUiFrameMetrics {
            frame_cpu_time_micros: SLOW_FRAME_CPU_MICROS,
            total_upload_bytes: HIGH_GPU_UPLOAD_BYTES,
            image_atlas_entries: 4,
            image_atlas_occupancy_bps: HIGH_ATLAS_OCCUPANCY_BPS,
            image_atlas_largest_free_rect_pixels: LOW_LARGEST_FREE_RECT_PIXELS,
            ..AppUiFrameMetrics::default()
        };

        assert!(metrics.is_slow_frame());
        assert!(metrics.has_high_upload_pressure());
        assert!(metrics.has_image_atlas_pressure());
        let pressure = AppUiFramePressure::from_metrics(metrics).expect("pressure event");
        assert!(pressure.slow_frame);
        assert!(pressure.high_upload);
        assert!(pressure.image_atlas_pressure);
    }

    #[test]
    fn render_diagnostic_reporter_only_reports_changed_pressure_signatures() {
        let mut reporter = AppUiRenderDiagnosticReporter::default();
        let slow = presented(
            false,
            AppUiFrameDiagnostics::default(),
            AppUiFrameMetrics {
                frame_cpu_time_micros: SLOW_FRAME_CPU_MICROS,
                ..AppUiFrameMetrics::default()
            },
            None,
        );
        let same_slow = presented(
            false,
            AppUiFrameDiagnostics::default(),
            AppUiFrameMetrics {
                frame_cpu_time_micros: SLOW_FRAME_CPU_MICROS + 5_000,
                ..AppUiFrameMetrics::default()
            },
            None,
        );
        let upload_and_slow = presented(
            false,
            AppUiFrameDiagnostics::default(),
            AppUiFrameMetrics {
                frame_cpu_time_micros: SLOW_FRAME_CPU_MICROS + 1,
                total_upload_bytes: HIGH_GPU_UPLOAD_BYTES,
                ..AppUiFrameMetrics::default()
            },
            None,
        );
        let healthy = presented(
            false,
            AppUiFrameDiagnostics::default(),
            AppUiFrameMetrics::default(),
            None,
        );

        assert_eq!(
            reporter.changed_pressure(slow).map(|event| event.slow_frame),
            Some(true)
        );
        assert_eq!(reporter.changed_pressure(same_slow), None);
        let pressure = reporter.changed_pressure(upload_and_slow).expect("new pressure signature");
        assert!(pressure.slow_frame);
        assert!(pressure.high_upload);
        assert_eq!(reporter.changed_pressure(healthy), None);
        assert_eq!(
            reporter.changed_pressure(slow).map(|event| event.slow_frame),
            Some(true)
        );
    }

    #[test]
    fn renderer_glyph_uploads_preserve_atlas_coordinates_and_alpha_data() {
        let uploads = renderer_glyph_uploads(vec![mondrian_ui_text::atlas::GlyphUpload {
            x: 11,
            y: 17,
            width: 3,
            height: 2,
            data: vec![0, 64, 128, 192, 255, 32],
        }]);

        assert_eq!(uploads.len(), 1);
        assert_eq!(uploads[0].x, 11);
        assert_eq!(uploads[0].y, 17);
        assert_eq!(uploads[0].width, 3);
        assert_eq!(uploads[0].height, 2);
        assert_eq!(uploads[0].data, vec![0, 64, 128, 192, 255, 32]);
    }
}
