use super::*;

pub(super) fn app_ui_display_output_contract(
    window: &winit::window::Window,
    surface: &wgpu::Surface<'static>,
    adapter: &wgpu::Adapter,
    intent: AppUiSurfacePresentationIntent,
) -> Result<AppUiDisplayOutputContract, AppUiSurfaceColorContractError> {
    let capabilities = surface.get_capabilities(adapter);
    let display_target = app_ui_display_target_for_window(window);
    let display_hdr_info = surface.display_hdr_info(adapter);
    let qualified_intent = match intent {
        AppUiSurfacePresentationIntent::DisplayOutput(output_color_space)
            if output_color_space.is_hdr()
                && !super::super::display_probe_impl::active_display_hdr_presentation_ready(
                    display_target.position,
                    display_target.physical_size,
                    display_target.native_display_id,
                    display_hdr_info.clone(),
                ) =>
        {
            tracing::warn!(
                ?intent,
                display_target = ?display_target,
                "HDR format/color-space enumeration is not backed by an active HDR compositor and monitor; retaining fail-closed SDR UI carrier"
            );
            AppUiSurfacePresentationIntent::SdrSrgb
        }
        _ => intent,
    };
    let surface_color = choose_app_ui_surface_color_contract(&capabilities, qualified_intent).or_else(
        |requested_error| {
            tracing::warn!(
                ?intent,
                "requested display surface contract is unavailable; retaining fail-closed SDR UI carrier: {requested_error}"
            );
            choose_app_ui_surface_format(&capabilities)
        },
    )?;
    Ok(AppUiDisplayOutputContract {
        surface_color,
        display_target,
        display_hdr_info,
        available_formats: capabilities.formats.clone(),
        format_color_spaces: app_ui_surface_format_color_spaces(&capabilities),
        present_modes: capabilities.present_modes,
        alpha_modes: capabilities.alpha_modes,
    })
}

pub(super) fn app_ui_surface_presentation_intent_for_role(
    role: AppUiWindowRole,
    host: &AppUiHost,
) -> AppUiSurfacePresentationIntent {
    if role == AppUiWindowRole::Startup {
        return AppUiSurfacePresentationIntent::SdrSrgb;
    }
    let (engine, policy) = host.resolved_display_color_management();
    match policy.resolve_output_color_space(&engine, host.active_program_output_color_space()) {
        Ok(output_color_space) => {
            app_ui_surface_presentation_intent(output_color_space, policy.calibration())
        }
        Err(error) => {
            tracing::warn!(
                "display policy cannot resolve a monitor target; retaining fail-closed SDR UI carrier: {error}"
            );
            AppUiSurfacePresentationIntent::SdrSrgb
        }
    }
}

pub(super) fn app_ui_surface_presentation_intent(
    output_color_space: ColorSpace,
    calibration: &mondrian_core::color_models::DisplayCalibrationPolicy,
) -> AppUiSurfacePresentationIntent {
    // ICC produces opaque device code values, not standard target-primary RGB.
    // Preserve the existing direct sRGB carrier without relabelling the payload.
    if !matches!(
        calibration,
        mondrian_core::color_models::DisplayCalibrationPolicy::Disabled
    ) {
        AppUiSurfacePresentationIntent::SdrSrgb
    } else {
        AppUiSurfacePresentationIntent::DisplayOutput(output_color_space)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AppUiSurfaceColorContract {
    pub(super) format: wgpu::TextureFormat,
    pub(super) color_space: wgpu::SurfaceColorSpace,
    pub(super) encoding: AppUiSurfaceEncoding,
    pub(super) hdr_mode: AppUiSurfaceHdrMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AppUiSurfaceEncoding {
    Srgb,
    ExtendedLinear,
    Pq,
    Hlg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(super) enum AppUiSurfaceHdrMode {
    SdrOnly,
    HdrPq,
    HdrHlg,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct AppUiDisplayOutputContract {
    pub(super) surface_color: AppUiSurfaceColorContract,
    pub(super) display_target: AppUiDisplayTarget,
    pub(super) display_hdr_info: wgpu::DisplayHdrInfo,
    pub(super) available_formats: Vec<wgpu::TextureFormat>,
    pub(super) format_color_spaces: Vec<AppUiSurfaceFormatColorSpaces>,
    pub(super) present_modes: Vec<wgpu::PresentMode>,
    pub(super) alpha_modes: Vec<wgpu::CompositeAlphaMode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AppUiSurfaceFormatColorSpaces {
    pub(super) format: wgpu::TextureFormat,
    pub(super) srgb: bool,
    pub(super) extended_srgb_linear: bool,
    pub(super) display_p3: bool,
    pub(super) bt2100_pq: bool,
    pub(super) bt2100_hlg: bool,
    pub(super) extended_srgb: bool,
    pub(super) extended_display_p3: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(super) struct AppUiDisplayTarget {
    pub(super) name: Option<String>,
    pub(super) position: (i32, i32),
    pub(super) physical_size: (u32, u32),
    pub(super) native_display_id: Option<u64>,
    pub(super) native_display_path_id: Option<String>,
    pub(super) scale_factor_ppm: u32,
    pub(super) refresh_rate_millihertz: Option<u32>,
}

impl AppUiDisplayOutputContract {
    pub(super) fn presentation_readiness_for_intent(
        &self,
        output_color_space: ColorSpace,
        intent: AppUiSurfacePresentationIntent,
    ) -> AppUiDisplayPresentationReadinessDiagnostics {
        if app_ui_surface_color_space_matches_intent(self.surface_color, intent) {
            return self.display_presentation_readiness_current(output_color_space);
        }

        let desired =
            choose_app_ui_surface_color_contract(&self.surface_capabilities_snapshot(), intent);
        match desired {
            Ok(desired_surface) => AppUiDisplayPresentationReadinessDiagnostics {
                status: AppUiDisplayPresentationReadinessStatus::ReconfigurationRequired,
                output_color_space,
                current_surface_format: app_ui_surface_format_diagnostic(self.surface_color.format),
                current_surface_color_space: app_ui_surface_color_space_diagnostic(
                    self.surface_color.color_space,
                ),
                current_surface_encoding: app_ui_surface_encoding_diagnostic(
                    self.surface_color.encoding,
                ),
                current_surface_hdr_mode: self.surface_color.hdr_mode,
                desired_surface_format: Some(app_ui_surface_format_diagnostic(
                    desired_surface.format,
                )),
                desired_surface_color_space: Some(app_ui_surface_color_space_diagnostic(
                    desired_surface.color_space,
                )),
                desired_surface_encoding: Some(app_ui_surface_encoding_diagnostic(
                    desired_surface.encoding,
                )),
                desired_surface_hdr_mode: Some(desired_surface.hdr_mode),
                payload_blocker: None,
            },
            Err(err) if err.required_color_space.is_none() => self
                .display_presentation_readiness_unsupported(
                    output_color_space,
                    AppUiDisplayPresentationReadinessStatus::UnsupportedPresentationIntent,
                    None,
                ),
            Err(err) => self.display_presentation_readiness_unsupported(
                output_color_space,
                AppUiDisplayPresentationReadinessStatus::UnsupportedSurfaceContract,
                err.required_color_space,
            ),
        }
    }

    #[cfg(test)]
    pub(super) fn presentation_readiness_for_boundary(
        &self,
        boundary: &ProgramOutputBoundary,
    ) -> AppUiDisplayPresentationReadinessDiagnostics {
        if boundary.target() != ProgramOutputRole::Display {
            return self.display_presentation_readiness_current(boundary.output_color_space());
        }
        self.presentation_readiness_for_intent(
            boundary.output_color_space(),
            AppUiSurfacePresentationIntent::DisplayOutput(boundary.output_color_space()),
        )
    }

    pub(super) fn display_presentation_readiness_current(
        &self,
        output_color_space: ColorSpace,
    ) -> AppUiDisplayPresentationReadinessDiagnostics {
        AppUiDisplayPresentationReadinessDiagnostics {
            status: AppUiDisplayPresentationReadinessStatus::Current,
            output_color_space,
            current_surface_format: app_ui_surface_format_diagnostic(self.surface_color.format),
            current_surface_color_space: app_ui_surface_color_space_diagnostic(
                self.surface_color.color_space,
            ),
            current_surface_encoding: app_ui_surface_encoding_diagnostic(
                self.surface_color.encoding,
            ),
            current_surface_hdr_mode: self.surface_color.hdr_mode,
            desired_surface_format: Some(app_ui_surface_format_diagnostic(
                self.surface_color.format,
            )),
            desired_surface_color_space: Some(app_ui_surface_color_space_diagnostic(
                self.surface_color.color_space,
            )),
            desired_surface_encoding: Some(app_ui_surface_encoding_diagnostic(
                self.surface_color.encoding,
            )),
            desired_surface_hdr_mode: Some(self.surface_color.hdr_mode),
            payload_blocker: None,
        }
    }

    pub(super) fn display_presentation_readiness_unsupported(
        &self,
        output_color_space: ColorSpace,
        status: AppUiDisplayPresentationReadinessStatus,
        desired_color_space: Option<wgpu::SurfaceColorSpace>,
    ) -> AppUiDisplayPresentationReadinessDiagnostics {
        AppUiDisplayPresentationReadinessDiagnostics {
            status,
            output_color_space,
            current_surface_format: app_ui_surface_format_diagnostic(self.surface_color.format),
            current_surface_color_space: app_ui_surface_color_space_diagnostic(
                self.surface_color.color_space,
            ),
            current_surface_encoding: app_ui_surface_encoding_diagnostic(
                self.surface_color.encoding,
            ),
            current_surface_hdr_mode: self.surface_color.hdr_mode,
            desired_surface_format: None,
            desired_surface_color_space: desired_color_space
                .map(app_ui_surface_color_space_diagnostic),
            desired_surface_encoding: desired_color_space
                .map(|_| {
                    app_ui_surface_encoding_for_intent(
                        AppUiSurfacePresentationIntent::DisplayOutput(output_color_space),
                    )
                })
                .map(app_ui_surface_encoding_diagnostic),
            desired_surface_hdr_mode: desired_color_space
                .map(|_| app_ui_surface_hdr_mode_for_output(output_color_space)),
            payload_blocker: None,
        }
    }

    #[cfg(test)]
    pub(super) fn boundary_blocker(
        &self,
        boundary: &ProgramOutputBoundary,
    ) -> Option<AppUiDisplayBoundaryBlocker> {
        if boundary.target() != ProgramOutputRole::Display {
            return None;
        }
        self.boundary_blocker_for_intent(
            boundary.output_color_space(),
            AppUiSurfacePresentationIntent::DisplayOutput(boundary.output_color_space()),
        )
    }

    pub(super) fn boundary_blocker_for_intent(
        &self,
        output_color_space: ColorSpace,
        intent: AppUiSurfacePresentationIntent,
    ) -> Option<AppUiDisplayBoundaryBlocker> {
        let supported_surface_color_spaces =
            self.supported_surface_color_spaces_for_selected_format();
        if app_ui_surface_hdr_mode_for_intent(intent) != AppUiSurfaceHdrMode::SdrOnly
            && self.surface_color.hdr_mode == AppUiSurfaceHdrMode::SdrOnly
        {
            return Some(AppUiDisplayBoundaryBlocker::HdrOutputRequiresHdrSurface {
                output_color_space,
                selected_surface_format: self.surface_color.format,
                selected_surface_color_space: self.surface_color.color_space,
                selected_surface_encoding: self.surface_color.encoding,
                surface_hdr_mode: self.surface_color.hdr_mode,
                supported_surface_color_spaces,
            });
        }

        if app_ui_surface_color_space_matches_intent(self.surface_color, intent) {
            return None;
        }

        Some(
            AppUiDisplayBoundaryBlocker::OutputColorSpaceRequiresSurfaceColorSpace {
                output_color_space,
                selected_surface_format: self.surface_color.format,
                selected_surface_color_space: self.surface_color.color_space,
                selected_surface_encoding: self.surface_color.encoding,
                surface_hdr_mode: self.surface_color.hdr_mode,
                supported_surface_color_spaces,
            },
        )
    }

    pub(super) fn supported_surface_color_spaces_for_selected_format(
        &self,
    ) -> Vec<wgpu::SurfaceColorSpace> {
        self.format_color_spaces
            .iter()
            .find(|format_color_spaces| format_color_spaces.format == self.surface_color.format)
            .map(AppUiSurfaceFormatColorSpaces::supported_surface_color_spaces)
            .unwrap_or_default()
    }

    pub(super) fn surface_capabilities_snapshot(&self) -> wgpu::SurfaceCapabilities {
        wgpu::SurfaceCapabilities {
            formats: self.available_formats.clone(),
            format_capabilities: self
                .format_color_spaces
                .iter()
                .map(AppUiSurfaceFormatColorSpaces::surface_format_capabilities)
                .collect(),
            present_modes: self.present_modes.clone(),
            alpha_modes: self.alpha_modes.clone(),
            usages: wgpu::TextureUsages::RENDER_ATTACHMENT,
        }
    }
}

pub(super) fn display_output_contract_requires_gpu_preview_invalidation(
    previous: &AppUiDisplayOutputContract,
    next: &AppUiDisplayOutputContract,
) -> bool {
    previous != next
}

pub(super) fn display_output_contract_requires_renderer_rebuild(
    previous: &AppUiDisplayOutputContract,
    next: &AppUiDisplayOutputContract,
) -> bool {
    previous.surface_color.format != next.surface_color.format
        || previous.surface_color.color_space != next.surface_color.color_space
        || previous.surface_color.encoding != next.surface_color.encoding
        || previous.surface_color.hdr_mode != next.surface_color.hdr_mode
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AppUiDisplayBoundaryBlocker {
    HdrOutputRequiresHdrSurface {
        output_color_space: ColorSpace,
        selected_surface_format: wgpu::TextureFormat,
        selected_surface_color_space: wgpu::SurfaceColorSpace,
        selected_surface_encoding: AppUiSurfaceEncoding,
        surface_hdr_mode: AppUiSurfaceHdrMode,
        supported_surface_color_spaces: Vec<wgpu::SurfaceColorSpace>,
    },
    OutputColorSpaceRequiresSurfaceColorSpace {
        output_color_space: ColorSpace,
        selected_surface_format: wgpu::TextureFormat,
        selected_surface_color_space: wgpu::SurfaceColorSpace,
        selected_surface_encoding: AppUiSurfaceEncoding,
        surface_hdr_mode: AppUiSurfaceHdrMode,
        supported_surface_color_spaces: Vec<wgpu::SurfaceColorSpace>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(super) enum AppUiDisplayBoundaryBlockerKind {
    HdrOutputRequiresHdrSurface,
    OutputColorSpaceRequiresSurfaceColorSpace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(super) enum AppUiSurfaceColorSpaceDiagnostic {
    Srgb,
    DisplayP3,
    ExtendedSrgbLinear,
    ExtendedSrgb,
    ExtendedDisplayP3,
    Bt2100Pq,
    Bt2100Hlg,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(super) enum AppUiSurfaceFormatDiagnostic {
    Bgra8UnormSrgb,
    Rgba8UnormSrgb,
    Rgba16Float,
    Rgb10a2Unorm,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(super) enum AppUiSurfaceEncodingDiagnostic {
    Srgb,
    ExtendedLinear,
    Pq,
    Hlg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(super) enum AppUiDisplayPresentationReadinessStatus {
    Current,
    ReconfigurationRequired,
    UnsupportedPresentationIntent,
    UnsupportedSurfaceContract,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(super) enum AppUiDisplayPresentationPayloadBlocker {
    /// Legacy diagnostic retained so persisted qualification evidence remains
    /// readable; the production carrier no longer emits this blocker.
    #[allow(dead_code)]
    UiExternalTextureCompositingRequiresSdrSrgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(super) struct AppUiDisplayPresentationReadinessDiagnostics {
    pub(super) status: AppUiDisplayPresentationReadinessStatus,
    pub(super) output_color_space: ColorSpace,
    pub(super) current_surface_format: AppUiSurfaceFormatDiagnostic,
    pub(super) current_surface_color_space: AppUiSurfaceColorSpaceDiagnostic,
    pub(super) current_surface_encoding: AppUiSurfaceEncodingDiagnostic,
    pub(super) current_surface_hdr_mode: AppUiSurfaceHdrMode,
    pub(super) desired_surface_format: Option<AppUiSurfaceFormatDiagnostic>,
    pub(super) desired_surface_color_space: Option<AppUiSurfaceColorSpaceDiagnostic>,
    pub(super) desired_surface_encoding: Option<AppUiSurfaceEncodingDiagnostic>,
    pub(super) desired_surface_hdr_mode: Option<AppUiSurfaceHdrMode>,
    pub(super) payload_blocker: Option<AppUiDisplayPresentationPayloadBlocker>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(super) struct AppUiDisplayBoundaryBlockerDiagnostics {
    pub(super) kind: AppUiDisplayBoundaryBlockerKind,
    pub(super) output_color_space: ColorSpace,
    pub(super) selected_surface_format: AppUiSurfaceFormatDiagnostic,
    pub(super) selected_surface_color_space: AppUiSurfaceColorSpaceDiagnostic,
    pub(super) selected_surface_encoding: AppUiSurfaceEncodingDiagnostic,
    pub(super) surface_hdr_mode: AppUiSurfaceHdrMode,
    pub(super) supported_surface_color_space_count: u8,
    pub(super) supports_srgb: bool,
    pub(super) supports_display_p3: bool,
    pub(super) supports_extended_srgb_linear: bool,
    pub(super) supports_extended_srgb: bool,
    pub(super) supports_extended_display_p3: bool,
    pub(super) supports_bt2100_pq: bool,
    pub(super) supports_bt2100_hlg: bool,
}

impl AppUiDisplayBoundaryBlocker {
    pub(super) fn diagnostics(&self) -> AppUiDisplayBoundaryBlockerDiagnostics {
        match self {
            Self::HdrOutputRequiresHdrSurface {
                output_color_space,
                selected_surface_format,
                selected_surface_color_space,
                selected_surface_encoding,
                surface_hdr_mode,
                supported_surface_color_spaces,
            } => AppUiDisplayBoundaryBlockerDiagnostics::new(
                AppUiDisplayBoundaryBlockerKind::HdrOutputRequiresHdrSurface,
                *output_color_space,
                *selected_surface_format,
                *selected_surface_color_space,
                *selected_surface_encoding,
                *surface_hdr_mode,
                supported_surface_color_spaces,
            ),
            Self::OutputColorSpaceRequiresSurfaceColorSpace {
                output_color_space,
                selected_surface_format,
                selected_surface_color_space,
                selected_surface_encoding,
                surface_hdr_mode,
                supported_surface_color_spaces,
            } => AppUiDisplayBoundaryBlockerDiagnostics::new(
                AppUiDisplayBoundaryBlockerKind::OutputColorSpaceRequiresSurfaceColorSpace,
                *output_color_space,
                *selected_surface_format,
                *selected_surface_color_space,
                *selected_surface_encoding,
                *surface_hdr_mode,
                supported_surface_color_spaces,
            ),
        }
    }
}

impl AppUiDisplayBoundaryBlockerDiagnostics {
    pub(super) fn new(
        kind: AppUiDisplayBoundaryBlockerKind,
        output_color_space: ColorSpace,
        selected_surface_format: wgpu::TextureFormat,
        selected_surface_color_space: wgpu::SurfaceColorSpace,
        selected_surface_encoding: AppUiSurfaceEncoding,
        surface_hdr_mode: AppUiSurfaceHdrMode,
        supported_surface_color_spaces: &[wgpu::SurfaceColorSpace],
    ) -> Self {
        Self {
            kind,
            output_color_space,
            selected_surface_format: app_ui_surface_format_diagnostic(selected_surface_format),
            selected_surface_color_space: app_ui_surface_color_space_diagnostic(
                selected_surface_color_space,
            ),
            selected_surface_encoding: app_ui_surface_encoding_diagnostic(
                selected_surface_encoding,
            ),
            surface_hdr_mode,
            supported_surface_color_space_count: supported_surface_color_spaces
                .len()
                .min(u8::MAX as usize) as u8,
            supports_srgb: supported_surface_color_spaces.contains(&wgpu::SurfaceColorSpace::Srgb),
            supports_display_p3: supported_surface_color_spaces
                .contains(&wgpu::SurfaceColorSpace::DisplayP3),
            supports_extended_srgb_linear: supported_surface_color_spaces
                .contains(&wgpu::SurfaceColorSpace::ExtendedSrgbLinear),
            supports_extended_srgb: supported_surface_color_spaces
                .contains(&wgpu::SurfaceColorSpace::ExtendedSrgb),
            supports_extended_display_p3: supported_surface_color_spaces
                .contains(&wgpu::SurfaceColorSpace::ExtendedDisplayP3),
            supports_bt2100_pq: supported_surface_color_spaces
                .contains(&wgpu::SurfaceColorSpace::Bt2100Pq),
            supports_bt2100_hlg: supported_surface_color_spaces
                .contains(&wgpu::SurfaceColorSpace::Bt2100Hlg),
        }
    }
}

pub(super) fn app_ui_surface_color_space_diagnostic(
    color_space: wgpu::SurfaceColorSpace,
) -> AppUiSurfaceColorSpaceDiagnostic {
    match color_space {
        wgpu::SurfaceColorSpace::Srgb => AppUiSurfaceColorSpaceDiagnostic::Srgb,
        wgpu::SurfaceColorSpace::DisplayP3 => AppUiSurfaceColorSpaceDiagnostic::DisplayP3,
        wgpu::SurfaceColorSpace::ExtendedSrgbLinear => {
            AppUiSurfaceColorSpaceDiagnostic::ExtendedSrgbLinear
        }
        wgpu::SurfaceColorSpace::ExtendedSrgb => AppUiSurfaceColorSpaceDiagnostic::ExtendedSrgb,
        wgpu::SurfaceColorSpace::ExtendedDisplayP3 => {
            AppUiSurfaceColorSpaceDiagnostic::ExtendedDisplayP3
        }
        wgpu::SurfaceColorSpace::Bt2100Pq => AppUiSurfaceColorSpaceDiagnostic::Bt2100Pq,
        wgpu::SurfaceColorSpace::Bt2100Hlg => AppUiSurfaceColorSpaceDiagnostic::Bt2100Hlg,
        _ => AppUiSurfaceColorSpaceDiagnostic::Other,
    }
}

impl AppUiSurfaceFormatColorSpaces {
    pub(super) fn surface_format_capabilities(&self) -> wgpu::SurfaceFormatCapabilities {
        let mut color_spaces = wgpu::SurfaceColorSpaces::empty();
        if self.srgb {
            color_spaces |= wgpu::SurfaceColorSpaces::SRGB;
        }
        if self.extended_srgb_linear {
            color_spaces |= wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR;
        }
        if self.display_p3 {
            color_spaces |= wgpu::SurfaceColorSpaces::DISPLAY_P3;
        }
        if self.bt2100_pq {
            color_spaces |= wgpu::SurfaceColorSpaces::BT2100_PQ;
        }
        if self.bt2100_hlg {
            color_spaces |= wgpu::SurfaceColorSpaces::BT2100_HLG;
        }
        if self.extended_srgb {
            color_spaces |= wgpu::SurfaceColorSpaces::EXTENDED_SRGB;
        }
        if self.extended_display_p3 {
            color_spaces |= wgpu::SurfaceColorSpaces::EXTENDED_DISPLAY_P3;
        }
        wgpu::SurfaceFormatCapabilities { format: self.format, color_spaces }
    }

    pub(super) fn supported_surface_color_spaces(&self) -> Vec<wgpu::SurfaceColorSpace> {
        let mut color_spaces = Vec::with_capacity(7);
        if self.srgb {
            color_spaces.push(wgpu::SurfaceColorSpace::Srgb);
        }
        if self.display_p3 {
            color_spaces.push(wgpu::SurfaceColorSpace::DisplayP3);
        }
        if self.extended_srgb_linear {
            color_spaces.push(wgpu::SurfaceColorSpace::ExtendedSrgbLinear);
        }
        if self.extended_srgb {
            color_spaces.push(wgpu::SurfaceColorSpace::ExtendedSrgb);
        }
        if self.extended_display_p3 {
            color_spaces.push(wgpu::SurfaceColorSpace::ExtendedDisplayP3);
        }
        if self.bt2100_pq {
            color_spaces.push(wgpu::SurfaceColorSpace::Bt2100Pq);
        }
        if self.bt2100_hlg {
            color_spaces.push(wgpu::SurfaceColorSpace::Bt2100Hlg);
        }
        color_spaces
    }
}

pub(super) fn app_ui_surface_format_diagnostic(
    format: wgpu::TextureFormat,
) -> AppUiSurfaceFormatDiagnostic {
    match format {
        wgpu::TextureFormat::Bgra8UnormSrgb => AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb,
        wgpu::TextureFormat::Rgba8UnormSrgb => AppUiSurfaceFormatDiagnostic::Rgba8UnormSrgb,
        wgpu::TextureFormat::Rgba16Float => AppUiSurfaceFormatDiagnostic::Rgba16Float,
        wgpu::TextureFormat::Rgb10a2Unorm => AppUiSurfaceFormatDiagnostic::Rgb10a2Unorm,
        _ => AppUiSurfaceFormatDiagnostic::Other,
    }
}

pub(super) fn app_ui_surface_encoding_diagnostic(
    encoding: AppUiSurfaceEncoding,
) -> AppUiSurfaceEncodingDiagnostic {
    match encoding {
        AppUiSurfaceEncoding::Srgb => AppUiSurfaceEncodingDiagnostic::Srgb,
        AppUiSurfaceEncoding::ExtendedLinear => AppUiSurfaceEncodingDiagnostic::ExtendedLinear,
        AppUiSurfaceEncoding::Pq => AppUiSurfaceEncodingDiagnostic::Pq,
        AppUiSurfaceEncoding::Hlg => AppUiSurfaceEncodingDiagnostic::Hlg,
    }
}

pub(super) fn app_ui_present_mode_diagnostic(
    mode: wgpu::PresentMode,
) -> AppUiPresentModeDiagnostic {
    match mode {
        wgpu::PresentMode::Fifo => AppUiPresentModeDiagnostic::Fifo,
        wgpu::PresentMode::FifoRelaxed => AppUiPresentModeDiagnostic::FifoRelaxed,
        wgpu::PresentMode::Immediate => AppUiPresentModeDiagnostic::Immediate,
        wgpu::PresentMode::Mailbox => AppUiPresentModeDiagnostic::Mailbox,
        wgpu::PresentMode::AutoVsync => AppUiPresentModeDiagnostic::AutoVsync,
        wgpu::PresentMode::AutoNoVsync => AppUiPresentModeDiagnostic::AutoNoVsync,
    }
}

pub(super) fn app_ui_composite_alpha_mode_diagnostic(
    mode: wgpu::CompositeAlphaMode,
) -> AppUiCompositeAlphaModeDiagnostic {
    match mode {
        wgpu::CompositeAlphaMode::Auto => AppUiCompositeAlphaModeDiagnostic::Auto,
        wgpu::CompositeAlphaMode::Opaque => AppUiCompositeAlphaModeDiagnostic::Opaque,
        wgpu::CompositeAlphaMode::PreMultiplied => AppUiCompositeAlphaModeDiagnostic::PreMultiplied,
        wgpu::CompositeAlphaMode::PostMultiplied => {
            AppUiCompositeAlphaModeDiagnostic::PostMultiplied
        }
        wgpu::CompositeAlphaMode::Inherit => AppUiCompositeAlphaModeDiagnostic::Inherit,
    }
}

pub(super) fn app_ui_display_tone_map_headroom_ppm(
    display_hdr_info: &wgpu::DisplayHdrInfo,
) -> Option<u32> {
    display_hdr_info.tone_map_headroom().map(|headroom| {
        ((headroom as f64) * 1_000_000.0).round().clamp(0.0, u32::MAX as f64) as u32
    })
}

fn app_ui_surface_color_space_matches_intent(
    surface_color: AppUiSurfaceColorContract,
    intent: AppUiSurfacePresentationIntent,
) -> bool {
    app_ui_surface_color_space_for_intent(intent) == Some(surface_color.color_space)
        && surface_color.hdr_mode == app_ui_surface_hdr_mode_for_intent(intent)
        && surface_color.encoding == app_ui_surface_encoding_for_intent(intent)
}

#[cfg(all(test, target_os = "macos"))]
pub(super) fn app_ui_surface_color_space_matches_display_output(
    surface_color: AppUiSurfaceColorContract,
    output_color_space: ColorSpace,
) -> bool {
    app_ui_surface_color_space_matches_intent(
        surface_color,
        AppUiSurfacePresentationIntent::DisplayOutput(output_color_space),
    )
}

pub(super) fn target_display_surface_color_space(
    output_color_space: ColorSpace,
) -> Option<AppUiSurfaceColorSpaceDiagnostic> {
    app_ui_surface_color_space_for_intent(AppUiSurfacePresentationIntent::DisplayOutput(
        output_color_space,
    ))
    .map(app_ui_surface_color_space_diagnostic)
}

fn app_ui_surface_encoding_for_output(output: ColorSpace) -> AppUiSurfaceEncoding {
    match output {
        ColorSpace::Rec2100Pq => AppUiSurfaceEncoding::Pq,
        ColorSpace::Rec2100Hlg => AppUiSurfaceEncoding::Hlg,
        _ => AppUiSurfaceEncoding::Srgb,
    }
}

pub(super) fn app_ui_surface_hdr_mode_for_output(output: ColorSpace) -> AppUiSurfaceHdrMode {
    match output {
        ColorSpace::Rec2100Pq => AppUiSurfaceHdrMode::HdrPq,
        ColorSpace::Rec2100Hlg => AppUiSurfaceHdrMode::HdrHlg,
        _ => AppUiSurfaceHdrMode::SdrOnly,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AppUiSurfaceColorContractError {
    pub(super) intent: AppUiSurfacePresentationIntent,
    pub(super) required_color_space: Option<wgpu::SurfaceColorSpace>,
    pub(super) available_formats: Vec<wgpu::TextureFormat>,
}

impl std::fmt::Display for AppUiSurfaceColorContractError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "app UI surface cannot satisfy {:?} presentation; required color space: {:?}; available formats: {:?}",
            self.intent, self.required_color_space, self.available_formats
        )
    }
}

impl std::error::Error for AppUiSurfaceColorContractError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AppUiSurfacePresentationIntent {
    SdrSrgb,
    DisplayOutput(ColorSpace),
}

pub(super) fn choose_app_ui_surface_format(
    capabilities: &wgpu::SurfaceCapabilities,
) -> Result<AppUiSurfaceColorContract, AppUiSurfaceColorContractError> {
    choose_app_ui_surface_color_contract(capabilities, AppUiSurfacePresentationIntent::SdrSrgb)
}

pub(super) fn choose_app_ui_surface_color_contract(
    capabilities: &wgpu::SurfaceCapabilities,
    intent: AppUiSurfacePresentationIntent,
) -> Result<AppUiSurfaceColorContract, AppUiSurfaceColorContractError> {
    let required_color_space = app_ui_surface_color_space_for_intent(intent).ok_or_else(|| {
        AppUiSurfaceColorContractError {
            intent,
            required_color_space: None,
            available_formats: capabilities.formats.clone(),
        }
    })?;
    if let Some(format) =
        choose_app_ui_surface_format_for_color_space(capabilities, required_color_space)
    {
        return Ok(AppUiSurfaceColorContract {
            format,
            color_space: required_color_space,
            encoding: app_ui_surface_encoding_for_intent(intent),
            hdr_mode: app_ui_surface_hdr_mode_for_intent(intent),
        });
    }

    Err(AppUiSurfaceColorContractError {
        intent,
        required_color_space: Some(required_color_space),
        available_formats: capabilities.formats.clone(),
    })
}

pub(super) fn app_ui_surface_color_space_for_intent(
    intent: AppUiSurfacePresentationIntent,
) -> Option<wgpu::SurfaceColorSpace> {
    match intent {
        AppUiSurfacePresentationIntent::SdrSrgb => Some(wgpu::SurfaceColorSpace::Srgb),
        AppUiSurfacePresentationIntent::DisplayOutput(ColorSpace::Rec709 | ColorSpace::Srgb) => {
            Some(wgpu::SurfaceColorSpace::Srgb)
        }
        AppUiSurfacePresentationIntent::DisplayOutput(ColorSpace::DisplayP3) => {
            Some(wgpu::SurfaceColorSpace::DisplayP3)
        }
        AppUiSurfacePresentationIntent::DisplayOutput(
            ColorSpace::Rec2100Pq | ColorSpace::Rec2100Hlg,
        ) if cfg!(target_os = "macos") => Some(wgpu::SurfaceColorSpace::ExtendedSrgbLinear),
        AppUiSurfacePresentationIntent::DisplayOutput(ColorSpace::Rec2100Pq) => {
            Some(wgpu::SurfaceColorSpace::Bt2100Pq)
        }
        AppUiSurfacePresentationIntent::DisplayOutput(ColorSpace::Rec2100Hlg) => {
            Some(wgpu::SurfaceColorSpace::Bt2100Hlg)
        }
        AppUiSurfacePresentationIntent::DisplayOutput(
            ColorSpace::Rec601Pal
            | ColorSpace::Rec601Ntsc
            | ColorSpace::Rec2020
            | ColorSpace::LinearRec709
            | ColorSpace::LinearRec2020
            | ColorSpace::LinearP3D65
            | ColorSpace::Aces2065_1
            | ColorSpace::AcesCg
            | ColorSpace::AcesCct
            | ColorSpace::AppleLogBt2020
            | ColorSpace::SonySLog2SGamut
            | ColorSpace::SonySLog3SGamut3
            | ColorSpace::SonySLog3SGamut3Cine
            | ColorSpace::ArriLogC3WideGamut3
            | ColorSpace::ArriLogC4WideGamut4
            | ColorSpace::CanonLog2CinemaGamutD55
            | ColorSpace::CanonLog3CinemaGamutD55
            | ColorSpace::PanasonicVLogVGamut
            | ColorSpace::RedLog3G10WideGamutRgb
            | ColorSpace::BlackmagicFilmWideGamutGen5
            | ColorSpace::DjiDLogDGamut
            | ColorSpace::DavinciIntermediateWideGamut,
        ) => None,
    }
}

fn choose_app_ui_surface_format_for_color_space(
    capabilities: &wgpu::SurfaceCapabilities,
    color_space: wgpu::SurfaceColorSpace,
) -> Option<wgpu::TextureFormat> {
    if matches!(
        color_space,
        wgpu::SurfaceColorSpace::Srgb | wgpu::SurfaceColorSpace::DisplayP3
    ) {
        return capabilities.formats.iter().copied().find(|format| {
            is_srgb_surface_format(*format)
                && app_ui_surface_format_supports_color_space(capabilities, *format, color_space)
        });
    }

    let preferred_formats = match color_space {
        wgpu::SurfaceColorSpace::Bt2100Pq | wgpu::SurfaceColorSpace::Bt2100Hlg => &[
            wgpu::TextureFormat::Rgba16Float,
            wgpu::TextureFormat::Rgb10a2Unorm,
        ][..],
        _ => &[wgpu::TextureFormat::Rgba16Float][..],
    };
    preferred_formats
        .iter()
        .copied()
        .find(|format| {
            app_ui_surface_format_supports_color_space(capabilities, *format, color_space)
        })
        .or_else(|| {
            capabilities
                .format_capabilities
                .iter()
                .map(|format_capabilities| format_capabilities.format)
                .find(|format| {
                    app_ui_surface_format_supports_color_space(capabilities, *format, color_space)
                        && app_ui_surface_format_matches_color_space_encoding(*format, color_space)
                })
        })
}

fn app_ui_surface_format_supports_color_space(
    capabilities: &wgpu::SurfaceCapabilities,
    format: wgpu::TextureFormat,
    color_space: wgpu::SurfaceColorSpace,
) -> bool {
    color_space
        .to_color_spaces()
        .is_some_and(|required| capabilities.color_spaces(format).contains(required))
}

fn app_ui_surface_format_matches_color_space_encoding(
    format: wgpu::TextureFormat,
    color_space: wgpu::SurfaceColorSpace,
) -> bool {
    match color_space {
        wgpu::SurfaceColorSpace::Srgb | wgpu::SurfaceColorSpace::DisplayP3 => {
            is_srgb_surface_format(format)
        }
        wgpu::SurfaceColorSpace::Bt2100Pq | wgpu::SurfaceColorSpace::Bt2100Hlg => {
            is_hdr_surface_format(format)
        }
        _ => format == wgpu::TextureFormat::Rgba16Float,
    }
}

pub(super) fn app_ui_surface_encoding_for_intent(
    intent: AppUiSurfacePresentationIntent,
) -> AppUiSurfaceEncoding {
    match intent {
        AppUiSurfacePresentationIntent::SdrSrgb => AppUiSurfaceEncoding::Srgb,
        AppUiSurfacePresentationIntent::DisplayOutput(
            ColorSpace::Rec2100Pq | ColorSpace::Rec2100Hlg,
        ) if cfg!(target_os = "macos") => AppUiSurfaceEncoding::ExtendedLinear,
        AppUiSurfacePresentationIntent::DisplayOutput(output) => {
            app_ui_surface_encoding_for_output(output)
        }
    }
}

fn app_ui_surface_hdr_mode_for_intent(
    intent: AppUiSurfacePresentationIntent,
) -> AppUiSurfaceHdrMode {
    match intent {
        AppUiSurfacePresentationIntent::SdrSrgb => AppUiSurfaceHdrMode::SdrOnly,
        AppUiSurfacePresentationIntent::DisplayOutput(output) => {
            app_ui_surface_hdr_mode_for_output(output)
        }
    }
}

pub(super) fn app_ui_surface_output_color_space(surface: AppUiSurfaceColorContract) -> ColorSpace {
    match surface.hdr_mode {
        AppUiSurfaceHdrMode::HdrPq => ColorSpace::Rec2100Pq,
        AppUiSurfaceHdrMode::HdrHlg => ColorSpace::Rec2100Hlg,
        AppUiSurfaceHdrMode::SdrOnly
            if surface.color_space == wgpu::SurfaceColorSpace::DisplayP3 =>
        {
            ColorSpace::DisplayP3
        }
        AppUiSurfaceHdrMode::SdrOnly => ColorSpace::Srgb,
    }
}

pub(super) fn is_srgb_surface_format(format: wgpu::TextureFormat) -> bool {
    matches!(
        format,
        wgpu::TextureFormat::Bgra8UnormSrgb | wgpu::TextureFormat::Rgba8UnormSrgb
    )
}

fn is_hdr_surface_format(format: wgpu::TextureFormat) -> bool {
    matches!(
        format,
        wgpu::TextureFormat::Rgba16Float | wgpu::TextureFormat::Rgb10a2Unorm
    )
}

fn app_ui_surface_format_color_spaces(
    capabilities: &wgpu::SurfaceCapabilities,
) -> Vec<AppUiSurfaceFormatColorSpaces> {
    capabilities
        .format_capabilities
        .iter()
        .map(|capability| {
            let color_spaces = capability.color_spaces;
            AppUiSurfaceFormatColorSpaces {
                format: capability.format,
                srgb: color_spaces.contains(wgpu::SurfaceColorSpaces::SRGB),
                extended_srgb_linear: color_spaces
                    .contains(wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR),
                display_p3: color_spaces.contains(wgpu::SurfaceColorSpaces::DISPLAY_P3),
                bt2100_pq: color_spaces.contains(wgpu::SurfaceColorSpaces::BT2100_PQ),
                bt2100_hlg: color_spaces.contains(wgpu::SurfaceColorSpaces::BT2100_HLG),
                extended_srgb: color_spaces.contains(wgpu::SurfaceColorSpaces::EXTENDED_SRGB),
                extended_display_p3: color_spaces
                    .contains(wgpu::SurfaceColorSpaces::EXTENDED_DISPLAY_P3),
            }
        })
        .collect()
}

fn app_ui_display_target_for_window(window: &winit::window::Window) -> AppUiDisplayTarget {
    let Some(monitor) = window.current_monitor() else {
        return AppUiDisplayTarget {
            name: None,
            position: (0, 0),
            physical_size: (0, 0),
            native_display_id: None,
            native_display_path_id: None,
            scale_factor_ppm: 0,
            refresh_rate_millihertz: None,
        };
    };
    let position = monitor.position();
    let size = monitor.size();
    let scale_factor_ppm =
        (monitor.scale_factor() * 1_000_000.0).round().clamp(0.0, u32::MAX as f64) as u32;
    AppUiDisplayTarget {
        name: monitor.name(),
        position: (position.x, position.y),
        physical_size: (size.width, size.height),
        native_display_id: app_ui_monitor_native_display_id(&monitor),
        native_display_path_id: app_ui_monitor_native_display_path_id(&monitor),
        scale_factor_ppm,
        refresh_rate_millihertz: monitor.refresh_rate_millihertz(),
    }
}

#[cfg(target_os = "macos")]
fn app_ui_monitor_native_display_id(monitor: &winit::monitor::MonitorHandle) -> Option<u64> {
    use winit::platform::macos::MonitorHandleExtMacOS as _;
    Some(u64::from(monitor.native_id()))
}

#[cfg(not(target_os = "macos"))]
fn app_ui_monitor_native_display_id(_monitor: &winit::monitor::MonitorHandle) -> Option<u64> {
    None
}

#[cfg(target_os = "windows")]
fn app_ui_monitor_native_display_path_id(
    monitor: &winit::monitor::MonitorHandle,
) -> Option<String> {
    use winit::platform::windows::MonitorHandleExtWindows as _;
    let value = monitor.native_id();
    (!value.trim().is_empty()).then_some(value)
}

#[cfg(target_os = "macos")]
fn app_ui_monitor_native_display_path_id(
    monitor: &winit::monitor::MonitorHandle,
) -> Option<String> {
    use winit::platform::macos::MonitorHandleExtMacOS as _;
    Some(monitor.native_id().to_string())
}

#[cfg(target_os = "linux")]
fn app_ui_monitor_native_display_path_id(
    monitor: &winit::monitor::MonitorHandle,
) -> Option<String> {
    use winit::platform::x11::MonitorHandleExtX11 as _;
    Some(monitor.native_id().to_string())
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn app_ui_monitor_native_display_path_id(
    _monitor: &winit::monitor::MonitorHandle,
) -> Option<String> {
    None
}
