//! Interpret Footage dialog for asset-library media records.

use mondrian_core::display_labels::color_space_label;
use mondrian_core::timeline_data::{
    AssetMediaInterpretation, MediaColorInterpretation, MediaMatrixInterpretation,
    MediaRangeInterpretation, MediaSignalRange, MediaYuvMatrix,
};
use mondrian_core::types::{AssetId, ColorSpace, OcioColorSpaceIdentity};
use mondrian_core::{CameraRawDebayerQuality, CameraRawWhiteBalance};
use mondrian_media::{
    DecodedVideoRange, DetectedColorInterpretation, VideoColorDetectionMethod,
    VideoColorInterpretationConfidence, VideoColorInterpretationEvidence,
    VideoColorInterpretationWarning, VideoColorTag,
};
use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, Widget};
use mondrian_ui_widgets::{Button, DialogSurface, Dropdown, Label, MenuItem};

use crate::app::ui_actions::{
    app_shell_close_modal_action, app_shell_confirm_interpret_asset_dialog_action,
    app_shell_interpret_asset_draft_changed_action, AppShellInputColorPipelineDiagnostics,
    AppShellVideoSignalDiagnostics, AssetsSetInterpretationPayload,
    InterpretAssetDraftUpdatePayload,
};
use crate::app_ui::localization::{AppUiLocale, Localizer};

const CARD_MIN_WIDTH: f32 = 500.0;
const CARD_WIDTH: f32 = 620.0;
const CARD_MIN_HEIGHT: f32 = 548.0;
const CARD_HEIGHT: f32 = 628.0;
const RAW_CARD_MIN_HEIGHT: f32 = 698.0;
const RAW_CARD_HEIGHT: f32 = 768.0;
const CONTENT_PADDING: f32 = 24.0;
const TITLE_FONT_SIZE: f32 = 18.0;
const BODY_FONT_SIZE: f32 = 13.0;
const LABEL_COLUMN_WIDTH: f32 = 112.0;
const ROW_HEIGHT: f32 = 32.0;
const ROW_GAP: f32 = 16.0;
const BUTTON_WIDTH: f32 = 118.0;
const BUTTON_HEIGHT: f32 = 32.0;
const BUTTON_GAP: f32 = 10.0;
const BUTTON_BOTTOM_INSET: f32 = 20.0;

const OVERRIDE_COLOR_SPACES: [ColorSpace; 27] = ColorSpace::ALL;

/// Shell-local draft for the Interpret Footage dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppUiInterpretAssetDraft {
    /// Asset being interpreted.
    pub asset_id: AssetId,
    /// User-facing asset name.
    pub asset_name: String,
    /// Persistent interpretation currently selected in the dialog.
    pub interpretation: AssetMediaInterpretation,
    /// Current structured automatic color interpretation from media metadata.
    pub auto_interpretation: Option<DetectedColorInterpretation>,
    /// Raw signal and effective OCIO identities supplied only when the dialog opens.
    pub video_signal: Option<AppShellVideoSignalDiagnostics>,
    /// Effective project/sequence input pipeline used for processor diagnostics.
    pub input_pipeline: Option<AppShellInputColorPipelineDiagnostics>,
}

impl AppUiInterpretAssetDraft {
    /// Build a draft from the current asset record state.
    pub fn new(
        asset_id: AssetId,
        asset_name: impl Into<String>,
        interpretation: AssetMediaInterpretation,
        auto_interpretation: Option<DetectedColorInterpretation>,
    ) -> Self {
        Self {
            asset_id,
            asset_name: asset_name.into(),
            interpretation,
            auto_interpretation,
            video_signal: None,
            input_pipeline: None,
        }
    }

    /// Attach the raw signal and effective input pipeline captured by the asset action.
    pub fn with_input_diagnostics(
        mut self,
        video_signal: Option<AppShellVideoSignalDiagnostics>,
        input_pipeline: Option<AppShellInputColorPipelineDiagnostics>,
    ) -> Self {
        self.video_signal = video_signal;
        self.input_pipeline = input_pipeline;
        self
    }

    /// Apply one draft update from the dialog controls.
    pub fn apply_update(&mut self, update: InterpretAssetDraftUpdatePayload) {
        self.interpretation = update.interpretation;
    }

    /// Convert this draft into the persistent asset-library action payload.
    pub fn into_payload(self) -> AssetsSetInterpretationPayload {
        AssetsSetInterpretationPayload {
            asset_id: self.asset_id,
            interpretation: self.interpretation,
        }
    }
}

/// Modal for choosing persistent media interpretation for one asset.
pub struct InterpretAssetDialog {
    id: WidgetId,
    surface: DialogSurface,
    bounds: Rect,
    card: Rect,
    draft: AppUiInterpretAssetDraft,
    localizer: Localizer,
    title_label: Label,
    asset_label: Label,
    status_label: Label,
    status_value_label: Label,
    color_space_label: Label,
    color_space_dropdown: Dropdown,
    range_label: Label,
    range_dropdown: Dropdown,
    matrix_label: Label,
    matrix_dropdown: Dropdown,
    raw_exposure_label: Label,
    raw_exposure_dropdown: Dropdown,
    raw_white_balance_label: Label,
    raw_white_balance_dropdown: Dropdown,
    raw_quality_label: Label,
    raw_quality_dropdown: Dropdown,
    diagnostics_label: Label,
    apply_button: Button,
    cancel_button: Button,
}

impl InterpretAssetDialog {
    /// Build an Interpret Footage dialog.
    pub fn new(draft: AppUiInterpretAssetDraft, locale: AppUiLocale) -> Self {
        let localizer = Localizer::new(locale).expect("bundled UI catalogs must be valid");
        let raw_active = draft
            .video_signal
            .as_ref()
            .and_then(|signal| signal.camera_raw.as_ref())
            .is_some();
        let mut dialog = Self {
            id: WidgetId::new(),
            surface: DialogSurface::new(
                Size::new(
                    CARD_MIN_WIDTH,
                    if raw_active {
                        RAW_CARD_MIN_HEIGHT
                    } else {
                        CARD_MIN_HEIGHT
                    },
                ),
                Size::new(
                    CARD_WIDTH,
                    if raw_active {
                        RAW_CARD_HEIGHT
                    } else {
                        CARD_HEIGHT
                    },
                ),
            )
            .with_content_padding(CONTENT_PADDING),
            bounds: Rect::ZERO,
            card: Rect::ZERO,
            title_label: Label::new(localizer.text("interpret-title"))
                .popover_foreground()
                .with_font_size(TITLE_FONT_SIZE)
                .with_padding(0.0, 0.0),
            asset_label: Label::new(String::new())
                .muted()
                .with_font_size(BODY_FONT_SIZE)
                .with_padding(0.0, 0.0)
                .wrapped(),
            status_label: row_label(localizer.text("interpret-current")),
            status_value_label: Label::new(String::new())
                .popover_foreground()
                .with_font_size(BODY_FONT_SIZE)
                .with_padding(0.0, 0.0)
                .wrapped(),
            color_space_label: row_label(localizer.text("interpret-input-color-space")),
            color_space_dropdown: color_space_dropdown_for(
                AssetMediaInterpretation::default(),
                None,
                None,
                &localizer,
            ),
            range_label: row_label(localizer.text("interpret-signal-range")),
            range_dropdown: range_dropdown_for(
                AssetMediaInterpretation::default(),
                None,
                None,
                &localizer,
            ),
            raw_exposure_label: row_label(localizer.text("interpret-raw-exposure")),
            matrix_label: row_label(localizer.text("interpret-yuv-matrix")),
            matrix_dropdown: matrix_dropdown_for(
                AssetMediaInterpretation::default(),
                None,
                &localizer,
            ),
            raw_exposure_dropdown: raw_exposure_dropdown_for(
                AssetMediaInterpretation::default(),
                raw_active,
            ),
            raw_white_balance_label: row_label(localizer.text("interpret-raw-white-balance")),
            raw_white_balance_dropdown: raw_white_balance_dropdown_for(
                AssetMediaInterpretation::default(),
                raw_active,
                &localizer,
            ),
            raw_quality_label: row_label(localizer.text("interpret-debayer")),
            raw_quality_dropdown: raw_quality_dropdown_for(
                AssetMediaInterpretation::default(),
                raw_active,
                &localizer,
            ),
            diagnostics_label: Label::new(String::new())
                .muted()
                .with_font_size(BODY_FONT_SIZE)
                .with_padding(0.0, 0.0)
                .wrapped(),
            apply_button: Button::new(localizer.text("interpret-apply"))
                .primary()
                .on_click(app_shell_confirm_interpret_asset_dialog_action()),
            cancel_button: Button::new(localizer.text("interpret-cancel"))
                .secondary()
                .on_click(app_shell_close_modal_action()),
            draft,
            localizer,
        };
        dialog.refresh_controls();
        dialog
    }

    /// Current shell-local draft.
    pub fn draft(&self) -> &AppUiInterpretAssetDraft {
        &self.draft
    }

    /// Mutate the shell-local draft.
    pub fn apply_update(&mut self, update: InterpretAssetDraftUpdatePayload) {
        self.draft.apply_update(update);
        self.refresh_controls();
    }

    fn refresh_controls(&mut self) {
        let raw_active = self.raw_active();
        let raw_controls_enabled = raw_active && self.can_apply();
        self.asset_label.set_text(self.draft.asset_name.clone());
        self.status_value_label
            .set_text(interpretation_status(&self.draft, &self.localizer));
        self.color_space_dropdown = color_space_dropdown_for(
            self.draft.interpretation,
            self.draft.auto_interpretation.as_ref(),
            self.draft.video_signal.as_ref(),
            &self.localizer,
        )
        .enabled(!raw_active);
        self.range_dropdown = range_dropdown_for(
            self.draft.interpretation,
            self.draft.video_signal.as_ref(),
            self.draft.auto_interpretation.as_ref(),
            &self.localizer,
        )
        .enabled(!raw_active);
        self.raw_exposure_dropdown =
            raw_exposure_dropdown_for(self.draft.interpretation, raw_controls_enabled);
        self.matrix_dropdown = matrix_dropdown_for(
            self.draft.interpretation,
            self.draft.video_signal.as_ref(),
            &self.localizer,
        )
        .enabled(
            !raw_active
                && !self
                    .draft
                    .video_signal
                    .as_ref()
                    .and_then(|signal| signal.sampling)
                    .is_some_and(|sampling| sampling.pixel_format.is_rgb()),
        );
        self.raw_white_balance_dropdown = raw_white_balance_dropdown_for(
            self.draft.interpretation,
            raw_controls_enabled,
            &self.localizer,
        );
        self.raw_quality_dropdown = raw_quality_dropdown_for(
            self.draft.interpretation,
            raw_controls_enabled,
            &self.localizer,
        );
        self.apply_button = Button::new(self.localizer.text("interpret-apply"))
            .primary()
            .enabled(self.can_apply())
            .on_click(app_shell_confirm_interpret_asset_dialog_action());
        self.diagnostics_label
            .set_text(input_color_diagnostics_text(&self.draft, &self.localizer));
    }

    fn raw_active(&self) -> bool {
        self.draft
            .video_signal
            .as_ref()
            .and_then(|signal| signal.camera_raw.as_ref())
            .is_some()
    }

    fn can_apply(&self) -> bool {
        self.draft
            .video_signal
            .as_ref()
            .and_then(|signal| signal.camera_raw.as_ref())
            .is_none_or(|raw| raw.has_color_matrix && raw.has_as_shot_neutral)
    }
}

fn row_label(text: impl Into<String>) -> Label {
    Label::new(text)
        .secondary()
        .with_font_size(BODY_FONT_SIZE)
        .with_padding(0.0, 0.0)
}

fn color_space_dropdown_for(
    interpretation: AssetMediaInterpretation,
    auto_interpretation: Option<&DetectedColorInterpretation>,
    signal: Option<&AppShellVideoSignalDiagnostics>,
    localizer: &Localizer,
) -> Dropdown {
    let selected = selected_override_color_space(
        interpretation,
        auto_executable_color_space(auto_interpretation, signal),
    );
    let mut items = vec![MenuItem::new(
        auto_option_label(auto_interpretation, signal, localizer),
        draft_update_action(interpretation, MediaColorInterpretation::Auto),
    )
    .checked(matches!(
        interpretation.color,
        MediaColorInterpretation::Auto
    ))];
    items.extend(OVERRIDE_COLOR_SPACES.iter().map(|&color_space| {
        MenuItem::new(
            color_space_label(color_space),
            draft_update_action(
                interpretation,
                MediaColorInterpretation::Override { color_space },
            ),
        )
        .checked(
            matches!(
                interpretation.color,
                MediaColorInterpretation::Override { .. }
            ) && color_space == selected,
        )
    }));

    let label = match interpretation.color {
        MediaColorInterpretation::Auto => auto_option_label(auto_interpretation, signal, localizer),
        MediaColorInterpretation::Override { color_space } => {
            color_space_label(color_space).to_owned()
        }
    };
    Dropdown::new(label, items).with_max_visible_items(8)
}

fn draft_update_action(
    interpretation: AssetMediaInterpretation,
    color: MediaColorInterpretation,
) -> mondrian_editor_state::Action {
    app_shell_interpret_asset_draft_changed_action(InterpretAssetDraftUpdatePayload {
        interpretation: AssetMediaInterpretation { color, ..interpretation },
    })
}

fn range_dropdown_for(
    interpretation: AssetMediaInterpretation,
    signal: Option<&AppShellVideoSignalDiagnostics>,
    auto_interpretation: Option<&DetectedColorInterpretation>,
    localizer: &Localizer,
) -> Dropdown {
    let auto_label = range_auto_option_label(signal, auto_interpretation, localizer);
    let items = vec![
        MenuItem::new(
            auto_label.clone(),
            range_draft_update_action(interpretation, MediaRangeInterpretation::Auto),
        )
        .checked(matches!(
            interpretation.range,
            MediaRangeInterpretation::Auto
        )),
        MenuItem::new(
            localizer.text("interpret-range-full"),
            range_draft_update_action(
                interpretation,
                MediaRangeInterpretation::Override { range: MediaSignalRange::Full },
            ),
        )
        .checked(matches!(
            interpretation.range,
            MediaRangeInterpretation::Override { range: MediaSignalRange::Full }
        )),
        MenuItem::new(
            localizer.text("interpret-range-limited"),
            range_draft_update_action(
                interpretation,
                MediaRangeInterpretation::Override { range: MediaSignalRange::Limited },
            ),
        )
        .checked(matches!(
            interpretation.range,
            MediaRangeInterpretation::Override { range: MediaSignalRange::Limited }
        )),
    ];
    let label = match interpretation.range {
        MediaRangeInterpretation::Auto => auto_label,
        MediaRangeInterpretation::Override { range: MediaSignalRange::Full } => {
            localizer.text("interpret-range-full")
        }
        MediaRangeInterpretation::Override { range: MediaSignalRange::Limited } => {
            localizer.text("interpret-range-limited")
        }
    };
    Dropdown::new(label, items)
}

fn range_draft_update_action(
    interpretation: AssetMediaInterpretation,
    range: MediaRangeInterpretation,
) -> mondrian_editor_state::Action {
    app_shell_interpret_asset_draft_changed_action(InterpretAssetDraftUpdatePayload {
        interpretation: AssetMediaInterpretation { range, ..interpretation },
    })
}

fn matrix_draft_update_action(
    interpretation: AssetMediaInterpretation,
    matrix: MediaMatrixInterpretation,
) -> mondrian_editor_state::Action {
    app_shell_interpret_asset_draft_changed_action(InterpretAssetDraftUpdatePayload {
        interpretation: AssetMediaInterpretation { matrix, ..interpretation },
    })
}

fn matrix_dropdown_for(
    interpretation: AssetMediaInterpretation,
    signal: Option<&AppShellVideoSignalDiagnostics>,
    localizer: &Localizer,
) -> Dropdown {
    let detected = signal
        .and_then(|signal| signal.color_metadata.as_ref())
        .map(|metadata| video_color_tag_summary(&metadata.matrix))
        .unwrap_or_else(|| localizer.text("interpret-matrix-unknown"));
    let auto = localizer.format_text("interpret-matrix-auto", "detected", &detected);
    let choices = [
        (MediaYuvMatrix::Bt709, "BT.709"),
        (MediaYuvMatrix::Bt2020NonConstant, "BT.2020 NCL"),
        (MediaYuvMatrix::Bt470Bg, "BT.601 / BT.470BG"),
        (MediaYuvMatrix::Smpte170M, "BT.601 / SMPTE 170M"),
        (MediaYuvMatrix::Smpte240M, "SMPTE 240M"),
        (MediaYuvMatrix::Fcc, "FCC"),
    ];
    let mut items = vec![MenuItem::new(
        auto.clone(),
        matrix_draft_update_action(interpretation, MediaMatrixInterpretation::Auto),
    )
    .checked(interpretation.matrix == MediaMatrixInterpretation::Auto)];
    let mut label = auto;
    for (matrix, name) in choices {
        let mode = MediaMatrixInterpretation::Override { matrix };
        let selected = interpretation.matrix == mode;
        if selected {
            label = name.to_owned();
        }
        items.push(
            MenuItem::new(name, matrix_draft_update_action(interpretation, mode)).checked(selected),
        );
    }
    Dropdown::new(label, items)
}

fn raw_exposure_dropdown_for(interpretation: AssetMediaInterpretation, enabled: bool) -> Dropdown {
    let current = interpretation.camera_raw.exposure_millistops;
    let presets = [-2_000_i16, -1_000, 0, 1_000, 2_000];
    let items = presets
        .into_iter()
        .map(|exposure_millistops| {
            let mut updated = interpretation;
            updated.camera_raw.exposure_millistops = exposure_millistops;
            MenuItem::new(
                raw_exposure_label(exposure_millistops),
                raw_draft_update_action(updated),
            )
            .checked(current == exposure_millistops)
        })
        .collect();
    Dropdown::new(raw_exposure_label(current), items).enabled(enabled)
}

fn raw_exposure_label(exposure_millistops: i16) -> String {
    format!("{:+.1} EV", f32::from(exposure_millistops) / 1_000.0)
}

fn raw_white_balance_dropdown_for(
    interpretation: AssetMediaInterpretation,
    enabled: bool,
    localizer: &Localizer,
) -> Dropdown {
    let current = interpretation.camera_raw.white_balance;
    let mut items = vec![MenuItem::new(
        localizer.text("interpret-raw-as-shot"),
        raw_white_balance_action(interpretation, CameraRawWhiteBalance::CameraMetadata),
    )
    .checked(current == CameraRawWhiteBalance::CameraMetadata)];
    items.extend(
        [3_200_u16, 4_300, 5_600, 6_500].into_iter().map(|temperature_kelvin| {
            let white_balance =
                CameraRawWhiteBalance::TemperatureTint { temperature_kelvin, tint_milli: 0 };
            MenuItem::new(
                format!("{temperature_kelvin} K · Tint 0"),
                raw_white_balance_action(interpretation, white_balance),
            )
            .checked(current == white_balance)
        }),
    );
    let label = match current {
        CameraRawWhiteBalance::CameraMetadata => localizer.text("interpret-raw-as-shot"),
        CameraRawWhiteBalance::TemperatureTint { temperature_kelvin, tint_milli } => {
            format!("{temperature_kelvin} K · Tint {tint_milli:+}")
        }
    };
    Dropdown::new(label, items).enabled(enabled)
}

fn raw_white_balance_action(
    mut interpretation: AssetMediaInterpretation,
    white_balance: CameraRawWhiteBalance,
) -> mondrian_editor_state::Action {
    interpretation.camera_raw.white_balance = white_balance;
    raw_draft_update_action(interpretation)
}

fn raw_quality_dropdown_for(
    interpretation: AssetMediaInterpretation,
    enabled: bool,
    localizer: &Localizer,
) -> Dropdown {
    let current = interpretation.camera_raw.debayer_quality;
    let items = [
        (
            CameraRawDebayerQuality::Bilinear,
            "interpret-debayer-bilinear",
        ),
        (
            CameraRawDebayerQuality::EdgeAware,
            "interpret-debayer-edge-aware",
        ),
    ]
    .into_iter()
    .map(|(quality, message_id)| {
        let mut updated = interpretation;
        updated.camera_raw.debayer_quality = quality;
        MenuItem::new(localizer.text(message_id), raw_draft_update_action(updated))
            .checked(current == quality)
    })
    .collect();
    let message_id = match current {
        CameraRawDebayerQuality::Bilinear => "interpret-debayer-bilinear",
        CameraRawDebayerQuality::EdgeAware => "interpret-debayer-edge-aware",
    };
    Dropdown::new(localizer.text(message_id), items).enabled(enabled)
}

fn raw_draft_update_action(
    interpretation: AssetMediaInterpretation,
) -> mondrian_editor_state::Action {
    app_shell_interpret_asset_draft_changed_action(InterpretAssetDraftUpdatePayload {
        interpretation,
    })
}

fn range_auto_option_label(
    signal: Option<&AppShellVideoSignalDiagnostics>,
    interpretation: Option<&DetectedColorInterpretation>,
    localizer: &Localizer,
) -> String {
    if signal.is_some_and(|signal| signal.range == DecodedVideoRange::Unknown)
        && let Some(convention) = interpretation.and_then(|value| {
            value.evidence.iter().find_map(|entry| match entry {
                VideoColorInterpretationEvidence::SamplingConvention { convention, .. } => {
                    Some(convention)
                }
                _ => None,
            })
        })
    {
        return localizer.text(match convention {
            mondrian_core::VideoSamplingConvention::SdDv => "interpret-range-auto-dv",
            mondrian_core::VideoSamplingConvention::DnxColorVolume => "interpret-range-auto-dnx",
            mondrian_core::VideoSamplingConvention::LegacyVideoLevels => {
                "interpret-range-auto-assumed"
            }
        });
    }
    let detected = signal.map(|signal| range_label_text(signal.range)).unwrap_or("Unknown");
    localizer.format_text("interpret-range-auto", "range", detected)
}

fn range_label_text(range: DecodedVideoRange) -> &'static str {
    match range {
        DecodedVideoRange::Full => "Full",
        DecodedVideoRange::Limited => "Limited",
        DecodedVideoRange::Unknown => "Unknown",
    }
}

fn selected_override_color_space(
    interpretation: AssetMediaInterpretation,
    executable_color_space: Option<ColorSpace>,
) -> ColorSpace {
    interpretation
        .color
        .override_color_space()
        .or(executable_color_space)
        .unwrap_or(ColorSpace::Rec709)
}

fn auto_executable_color_space(
    auto_interpretation: Option<&DetectedColorInterpretation>,
    signal: Option<&AppShellVideoSignalDiagnostics>,
) -> Option<ColorSpace> {
    let signal = signal?;
    if let Some(raw) = signal.camera_raw.as_ref() {
        return (raw.has_color_matrix && raw.has_as_shot_neutral)
            .then_some(ColorSpace::LinearRec709);
    }
    auto_interpretation.and_then(|interpretation| {
        interpretation.executable_color_space_from_probe(
            signal.sampling,
            signal.color_metadata.as_ref(),
            &signal.color_metadata_hints,
        )
    })
}

fn auto_option_label(
    auto_interpretation: Option<&DetectedColorInterpretation>,
    signal: Option<&AppShellVideoSignalDiagnostics>,
    localizer: &Localizer,
) -> String {
    let Some(interpretation) = auto_interpretation else {
        return localizer.text("interpret-auto-unmarked");
    };
    let base = match (
        interpretation.candidate_color_space,
        auto_executable_color_space(Some(interpretation), signal),
    ) {
        (Some(color_space), Some(_)) => localizer.format_text(
            "interpret-auto-identified",
            "space",
            color_space_label(color_space),
        ),
        (Some(color_space), None) => localizer.format_text(
            "interpret-auto-suggested",
            "space",
            color_space_label(color_space),
        ),
        (None, _) => localizer.text("interpret-auto-unmarked"),
    };
    let mut details = vec![
        confidence_label(interpretation.confidence, localizer),
        method_label(interpretation.method, localizer),
    ];
    if !interpretation.warnings.is_empty() {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("count", interpretation.warnings.len() as i64);
        details.push(localizer.format("interpret-warning-count", Some(&args)));
    }
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("base", base);
    args.set(
        "details",
        details.join(localizer.text("interpret-detail-separator").as_str()),
    );
    localizer.format("interpret-auto-details", Some(&args))
}

fn confidence_label(
    confidence: VideoColorInterpretationConfidence,
    localizer: &Localizer,
) -> String {
    localizer.text(match confidence {
        VideoColorInterpretationConfidence::None => "interpret-confidence-none",
        VideoColorInterpretationConfidence::Low => "interpret-confidence-low",
        VideoColorInterpretationConfidence::Medium => "interpret-confidence-medium",
        VideoColorInterpretationConfidence::High => "interpret-confidence-high",
    })
}

fn method_label(method: VideoColorDetectionMethod, localizer: &Localizer) -> String {
    localizer.text(match method {
        VideoColorDetectionMethod::MetadataHint => "interpret-method-metadata-hint",
        VideoColorDetectionMethod::IccProfile => "interpret-method-icc-profile",
        VideoColorDetectionMethod::CicpTags => "interpret-method-cicp-tags",
        VideoColorDetectionMethod::OpenExrHeader => "interpret-method-openexr-header",
        VideoColorDetectionMethod::MissingMetadata => "interpret-method-missing-metadata",
        VideoColorDetectionMethod::UnsupportedCicpTags => "interpret-method-unsupported-cicp",
        VideoColorDetectionMethod::DecoderUnavailable => "interpret-method-decoder-unavailable",
    })
}

fn interpretation_status(draft: &AppUiInterpretAssetDraft, localizer: &Localizer) -> String {
    match draft.interpretation.color {
        MediaColorInterpretation::Auto => auto_option_label(
            draft.auto_interpretation.as_ref(),
            draft.video_signal.as_ref(),
            localizer,
        ),
        MediaColorInterpretation::Override { color_space } => localizer.format_text(
            "interpret-manual-color-space",
            "space",
            color_space_label(color_space),
        ),
    }
}

fn button_y_for_card(card: Rect) -> f32 {
    card.y + card.height - BUTTON_BOTTOM_INSET - BUTTON_HEIGHT
}

fn input_color_diagnostics_text(draft: &AppUiInterpretAssetDraft, localizer: &Localizer) -> String {
    let Some(pipeline) = draft.input_pipeline.as_ref() else {
        return localizer.text("interpret-diagnostics-no-context");
    };
    let interpretation = draft.auto_interpretation.as_ref();
    let source = match draft.interpretation.color {
        MediaColorInterpretation::Override { color_space } => Some(color_space),
        MediaColorInterpretation::Auto => {
            auto_executable_color_space(interpretation, draft.video_signal.as_ref())
        }
    };
    let decision = match draft.interpretation.color {
        MediaColorInterpretation::Override { .. } => localizer.text("interpret-decision-explicit"),
        MediaColorInterpretation::Auto => interpretation
            .map(|value| {
                let inference = if value.confidence == VideoColorInterpretationConfidence::High {
                    localizer.text("interpret-inference-declared")
                } else if value.candidate_color_space.is_some() {
                    localizer.text("interpret-inference-suggested")
                } else {
                    localizer.text("interpret-inference-unknown")
                };
                format_values(
                    localizer,
                    "interpret-decision-auto",
                    [
                        ("method", method_label(value.method, localizer)),
                        ("confidence", confidence_label(value.confidence, localizer)),
                        ("inference", inference),
                    ],
                )
            })
            .unwrap_or_else(|| localizer.text("interpret-decision-unprobed")),
    };
    let signal = video_signal_summary(draft, localizer);
    let evidence = interpretation
        .map(|value| {
            summarize_entries(
                &value.evidence,
                |entry| evidence_summary(entry, localizer),
                3,
                localizer,
            )
        })
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| localizer.text("interpret-none"));
    let warnings = interpretation
        .map(|value| {
            summarize_entries(
                &value.warnings,
                |entry| warning_summary(entry, localizer),
                3,
                localizer,
            )
        })
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| localizer.text("interpret-none"));
    let working = working_color_space_label(pipeline.working_color_space);
    let processor = source.map_or_else(
        || localizer.text("interpret-processor-unresolved"),
        |source| {
            mondrian_core::ocio_identity_processor_cache_id(
                &pipeline.engine,
                OcioColorSpaceIdentity::Color(source),
                OcioColorSpaceIdentity::Working(pipeline.working_color_space),
            )
            .unwrap_or_else(|error| {
                localizer.format_text("interpret-processor-error", "error", &error.to_string())
            })
        },
    );
    let path = source
        .map(|source| color_space_label(source).to_owned())
        .unwrap_or_else(|| "Unknown".to_owned());
    format_values(
        localizer,
        "interpret-diagnostics",
        [
            ("decision", decision),
            ("signal", signal),
            ("evidence", evidence),
            ("warnings", warnings),
            ("path", path),
            ("working", working.to_owned()),
            ("engine", pipeline.engine.name().to_owned()),
            ("processor", processor),
        ],
    )
}

fn format_values<const N: usize>(
    localizer: &Localizer,
    message_id: &str,
    values: [(&str, String); N],
) -> String {
    let mut args = fluent_bundle::FluentArgs::new();
    for (name, value) in values {
        args.set(name, value);
    }
    localizer.format(message_id, Some(&args))
}

fn video_signal_summary(draft: &AppUiInterpretAssetDraft, localizer: &Localizer) -> String {
    let Some(signal) = draft.video_signal.as_ref() else {
        return localizer.text("interpret-signal-missing");
    };
    let detected_range = range_label_text(signal.range);
    if let Some(raw) = signal.camera_raw.as_ref() {
        let camera = match (&raw.camera_make, &raw.camera_model) {
            (Some(make), Some(model)) => format!("{make} {model}"),
            (Some(make), None) => make.clone(),
            (None, Some(model)) => model.clone(),
            (None, None) => localizer.text("interpret-camera-untagged"),
        };
        return format_values(
            localizer,
            "interpret-signal-camera-raw",
            [
                ("adapter", format!("{:?}", raw.adapter)),
                ("width", raw.width.to_string()),
                ("height", raw.height.to_string()),
                ("bits", raw.bit_depth.to_string()),
                ("cfa", format!("{:?}", raw.cfa_pattern)),
                ("compression", raw.compression.to_string()),
                ("camera", camera),
                ("matrix", raw.has_color_matrix.to_string()),
                ("neutral", raw.has_as_shot_neutral.to_string()),
            ],
        );
    }
    let range = match draft.interpretation.range {
        MediaRangeInterpretation::Auto => {
            localizer.format_text("interpret-signal-range-auto", "detected", detected_range)
        }
        MediaRangeInterpretation::Override { range: MediaSignalRange::Full } => {
            localizer.format_text("interpret-signal-range-full", "detected", detected_range)
        }
        MediaRangeInterpretation::Override { range: MediaSignalRange::Limited } => {
            localizer.format_text("interpret-signal-range-limited", "detected", detected_range)
        }
    };
    signal.color_metadata.as_ref().map_or_else(
        || localizer.format_text("interpret-signal-no-metadata", "range", &range),
        |metadata| {
            format_values(
                localizer,
                "interpret-signal-metadata",
                [
                    ("range", range.clone()),
                    ("primaries", video_color_tag_summary(&metadata.primaries)),
                    ("transfer", video_color_tag_summary(&metadata.transfer)),
                    ("matrix", video_color_tag_summary(&metadata.matrix)),
                ],
            )
        },
    )
}

fn video_color_tag_summary(tag: &VideoColorTag) -> String {
    if !tag.specified {
        return format!("unspecified({})", tag.code);
    }
    tag.name
        .as_ref()
        .map(|name| format!("{name}({})", tag.code))
        .unwrap_or_else(|| tag.code.to_string())
}

fn evidence_summary(evidence: &VideoColorInterpretationEvidence, localizer: &Localizer) -> String {
    match evidence {
        VideoColorInterpretationEvidence::SamplingConvention { codec, convention } => {
            format_values(
                localizer,
                "interpret-evidence-range-convention",
                [
                    ("codec", format!("{codec:?}")),
                    (
                        "rule",
                        localizer.text(match convention {
                            mondrian_core::VideoSamplingConvention::SdDv => "interpret-range-sd-dv",
                            mondrian_core::VideoSamplingConvention::DnxColorVolume => {
                                "interpret-range-dnx-clv"
                            }
                            mondrian_core::VideoSamplingConvention::LegacyVideoLevels => {
                                "interpret-range-legacy-assumption"
                            }
                        }),
                    ),
                ],
            )
        }
        VideoColorInterpretationEvidence::CodecDefinedRange { codec, range } => format_values(
            localizer,
            "interpret-evidence-codec-range",
            [
                ("codec", format!("{codec:?}")),
                ("range", format!("{range:?}")),
            ],
        ),
        VideoColorInterpretationEvidence::H264SequenceRange { range, defaulted } => format_values(
            localizer,
            "interpret-evidence-h264-range",
            [
                ("range", format!("{range:?}")),
                (
                    "source",
                    localizer.text(if *defaulted {
                        "interpret-range-codec-default"
                    } else {
                        "interpret-range-coded"
                    }),
                ),
            ],
        ),
        VideoColorInterpretationEvidence::MetadataHint {
            scope,
            key,
            value,
            detected_color_space,
            authority,
        } => format_values(
            localizer,
            "interpret-evidence-metadata-hint",
            [
                ("scope", format!("{scope:?}")),
                ("authority", format!("{authority:?}")),
                ("key", key.clone()),
                ("value", value.clone()),
                ("space", color_space_label(*detected_color_space).to_owned()),
            ],
        ),
        VideoColorInterpretationEvidence::OpenExrChromaticities { value } => match value {
            Some(value) => value.scene_linear_color_space().map_or_else(
                || localizer.text("interpret-evidence-openexr-unknown"),
                |space| {
                    localizer.format_text(
                        "interpret-evidence-openexr",
                        "space",
                        color_space_label(space),
                    )
                },
            ),
            None => localizer.format_text(
                "interpret-evidence-openexr-default",
                "space",
                color_space_label(ColorSpace::LinearRec709),
            ),
        },
        VideoColorInterpretationEvidence::ExactCicpTags {
            primaries,
            transfer,
            matrix,
            detected_color_space,
        } => format_values(
            localizer,
            "interpret-evidence-exact-cicp",
            [
                (
                    "tags",
                    format!(
                        "{}/{}/{}",
                        video_color_tag_summary(primaries),
                        video_color_tag_summary(transfer),
                        video_color_tag_summary(matrix)
                    ),
                ),
                ("space", color_space_label(*detected_color_space).to_owned()),
            ],
        ),
        VideoColorInterpretationEvidence::PartialCicpTags {
            primaries,
            transfer,
            matrix,
            detected_color_space,
        } => format_values(
            localizer,
            "interpret-evidence-partial-cicp",
            [
                (
                    "tags",
                    format!(
                        "{}/{}/{}",
                        video_color_tag_summary(primaries),
                        video_color_tag_summary(transfer),
                        video_color_tag_summary(matrix)
                    ),
                ),
                ("space", color_space_label(*detected_color_space).to_owned()),
            ],
        ),
        VideoColorInterpretationEvidence::UnsupportedCicpTags { primaries, transfer, matrix } => {
            localizer.format_text(
                "interpret-evidence-unsupported-cicp",
                "tags",
                &format!(
                    "{}/{}/{}",
                    video_color_tag_summary(primaries),
                    video_color_tag_summary(transfer),
                    video_color_tag_summary(matrix)
                ),
            )
        }
        VideoColorInterpretationEvidence::DecoderUnavailable => {
            localizer.text("interpret-method-decoder-unavailable")
        }
        VideoColorInterpretationEvidence::IccProfile { mapped_color_space, profile_name } => {
            format_values(
                localizer,
                "interpret-evidence-icc",
                [
                    (
                        "profile",
                        profile_name.clone().unwrap_or_else(|| localizer.text("interpret-unnamed")),
                    ),
                    (
                        "space",
                        mapped_color_space
                            .map(color_space_label)
                            .map(str::to_owned)
                            .unwrap_or_else(|| localizer.text("interpret-unmapped")),
                    ),
                ],
            )
        }
    }
}

fn warning_summary(warning: &VideoColorInterpretationWarning, localizer: &Localizer) -> String {
    localizer.text(match warning {
        VideoColorInterpretationWarning::MultipleMetadataHints { .. } => {
            "interpret-warning-conflicting-hints"
        }
        VideoColorInterpretationWarning::MetadataHintOverridesCicpTags { .. } => {
            "interpret-warning-hint-overrides-cicp"
        }
        VideoColorInterpretationWarning::DescriptiveMetadataHintInference { .. } => {
            "interpret-warning-descriptive-hint"
        }
        VideoColorInterpretationWarning::LowerPriorityMetadataHints { .. } => {
            "interpret-warning-lower-priority-hints"
        }
        VideoColorInterpretationWarning::PartialCicpTags { .. } => "interpret-warning-partial-cicp",
        VideoColorInterpretationWarning::MissingCicpTags => "interpret-warning-missing-cicp",
        VideoColorInterpretationWarning::UnsupportedCicpTags => {
            "interpret-warning-unsupported-cicp"
        }
        VideoColorInterpretationWarning::DecoderUnavailable => {
            "interpret-method-decoder-unavailable"
        }
        VideoColorInterpretationWarning::IccProfileUnmapped { .. } => {
            "interpret-warning-icc-unmapped"
        }
        VideoColorInterpretationWarning::IccCicpMismatch { .. } => {
            "interpret-warning-icc-cicp-mismatch"
        }
    })
}

fn summarize_entries<T>(
    entries: &[T],
    summarize: impl Fn(&T) -> String,
    maximum: usize,
    localizer: &Localizer,
) -> String {
    let mut summaries = entries.iter().take(maximum).map(summarize).collect::<Vec<_>>();
    if entries.len() > maximum {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("count", (entries.len() - maximum) as i64);
        summaries.push(localizer.format("interpret-more-items", Some(&args)));
    }
    summaries.join(&localizer.text("interpret-entry-separator"))
}

fn working_color_space_label(working: mondrian_core::WorkingColorSpace) -> &'static str {
    match working {
        mondrian_core::WorkingColorSpace::LinearRec709 => "Mondrian Working Linear Rec.709",
        mondrian_core::WorkingColorSpace::LinearRec2020 => "Mondrian Working Linear Rec.2020",
        mondrian_core::WorkingColorSpace::LinearP3D65 => "Mondrian Working Linear P3-D65",
        mondrian_core::WorkingColorSpace::AcesCg => "ACEScg/AP1 Linear",
    }
}

impl Widget for InterpretAssetDialog {
    fn id(&self) -> WidgetId {
        self.id
    }

    fn measure(&self, _constraint: LayoutConstraint) -> Size {
        self.surface.preferred_size()
    }

    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
        self.card = self.surface.card_rect(bounds.inset(10.0, 10.0));
        let content = self.surface.content_rect(self.card);
        self.title_label.layout(Rect::new(
            content.x,
            content.y,
            content.width,
            TITLE_FONT_SIZE * 1.4,
        ));
        self.asset_label.layout(Rect::new(
            content.x,
            content.y + 28.0,
            content.width,
            BODY_FONT_SIZE * 1.6,
        ));

        let control_x = content.x + LABEL_COLUMN_WIDTH;
        let control_width = (content.width - LABEL_COLUMN_WIDTH).max(0.0);
        let rows = if self.raw_active() { 7.0 } else { 4.0 };
        let available = button_y_for_card(self.card) - content.y - 76.0;
        let row_gap = ((available - 112.0) / rows - ROW_HEIGHT).clamp(4.0, ROW_GAP);
        let mut row_y = content.y + 76.0;
        self.status_label
            .layout(Rect::new(content.x, row_y, LABEL_COLUMN_WIDTH, ROW_HEIGHT));
        self.status_value_label
            .layout(Rect::new(control_x, row_y, control_width, ROW_HEIGHT));

        row_y += ROW_HEIGHT + row_gap;
        self.color_space_label
            .layout(Rect::new(content.x, row_y, LABEL_COLUMN_WIDTH, ROW_HEIGHT));
        self.color_space_dropdown.layout(Rect::new(
            control_x,
            row_y,
            control_width.min(360.0),
            ROW_HEIGHT,
        ));

        row_y += ROW_HEIGHT + row_gap;
        self.range_label
            .layout(Rect::new(content.x, row_y, LABEL_COLUMN_WIDTH, ROW_HEIGHT));
        self.range_dropdown.layout(Rect::new(
            control_x,
            row_y,
            control_width.min(360.0),
            ROW_HEIGHT,
        ));

        row_y += ROW_HEIGHT + row_gap;
        self.matrix_label
            .layout(Rect::new(content.x, row_y, LABEL_COLUMN_WIDTH, ROW_HEIGHT));
        self.matrix_dropdown.layout(Rect::new(
            control_x,
            row_y,
            control_width.min(360.0),
            ROW_HEIGHT,
        ));

        if self.raw_active() {
            row_y += ROW_HEIGHT + row_gap;
            self.raw_exposure_label.layout(Rect::new(
                content.x,
                row_y,
                LABEL_COLUMN_WIDTH,
                ROW_HEIGHT,
            ));
            self.raw_exposure_dropdown.layout(Rect::new(
                control_x,
                row_y,
                control_width.min(360.0),
                ROW_HEIGHT,
            ));
            row_y += ROW_HEIGHT + row_gap;
            self.raw_white_balance_label.layout(Rect::new(
                content.x,
                row_y,
                LABEL_COLUMN_WIDTH,
                ROW_HEIGHT,
            ));
            self.raw_white_balance_dropdown.layout(Rect::new(
                control_x,
                row_y,
                control_width.min(360.0),
                ROW_HEIGHT,
            ));
            row_y += ROW_HEIGHT + row_gap;
            self.raw_quality_label.layout(Rect::new(
                content.x,
                row_y,
                LABEL_COLUMN_WIDTH,
                ROW_HEIGHT,
            ));
            self.raw_quality_dropdown.layout(Rect::new(
                control_x,
                row_y,
                control_width.min(360.0),
                ROW_HEIGHT,
            ));
        }

        row_y += ROW_HEIGHT + row_gap;
        self.diagnostics_label.layout(Rect::new(
            content.x,
            row_y,
            content.width,
            (button_y_for_card(self.card) - row_y - ROW_GAP).max(0.0),
        ));

        let button_y = button_y_for_card(self.card);
        let apply_x = self.card.x + self.card.width - CONTENT_PADDING - BUTTON_WIDTH;
        let cancel_x = apply_x - BUTTON_GAP - BUTTON_WIDTH;
        self.apply_button
            .layout(Rect::new(apply_x, button_y, BUTTON_WIDTH, BUTTON_HEIGHT));
        self.cancel_button
            .layout(Rect::new(cancel_x, button_y, BUTTON_WIDTH, BUTTON_HEIGHT));
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        match event {
            UiEvent::KeyDown { key: KeyCode::Escape, .. } => {
                (ctx.dispatch)(app_shell_close_modal_action());
                EventResult::Handled
            }
            UiEvent::KeyDown { key: KeyCode::Enter, .. } if self.can_apply() => {
                (ctx.dispatch)(app_shell_confirm_interpret_asset_dialog_action());
                EventResult::Handled
            }
            UiEvent::KeyDown { key: KeyCode::Enter, .. } => EventResult::Handled,
            UiEvent::MouseDown { position, .. }
                if self.surface.is_outside_card(self.card, *position) =>
            {
                EventResult::Handled
            }
            _ => {
                if self.color_space_dropdown.event(event, ctx) == EventResult::Handled {
                    return EventResult::Handled;
                }
                if self.range_dropdown.event(event, ctx) == EventResult::Handled {
                    return EventResult::Handled;
                }
                if self.matrix_dropdown.event(event, ctx) == EventResult::Handled {
                    return EventResult::Handled;
                }
                if self.raw_active() {
                    for dropdown in [
                        &mut self.raw_exposure_dropdown,
                        &mut self.raw_white_balance_dropdown,
                        &mut self.raw_quality_dropdown,
                    ] {
                        if dropdown.event(event, ctx) == EventResult::Handled {
                            return EventResult::Handled;
                        }
                    }
                }
                for button in [&mut self.apply_button, &mut self.cancel_button] {
                    if button.event(event, ctx) == EventResult::Handled {
                        return EventResult::Handled;
                    }
                }
                EventResult::Ignored
            }
        }
    }

    fn paint(&self, ctx: &mut PaintContext) {
        self.surface.paint(self.bounds, self.card, ctx);
        self.surface.paint_action_divider(
            self.card,
            self.card.y + self.card.height - BUTTON_BOTTOM_INSET - BUTTON_HEIGHT,
            ctx,
        );
        self.title_label.paint(ctx);
        self.asset_label.paint(ctx);
        self.status_label.paint(ctx);
        self.status_value_label.paint(ctx);
        self.color_space_label.paint(ctx);
        self.range_label.paint(ctx);
        self.matrix_label.paint(ctx);
        self.diagnostics_label.paint(ctx);
        self.apply_button.paint(ctx);
        self.cancel_button.paint(ctx);
        self.color_space_dropdown.paint(ctx);
        self.range_dropdown.paint(ctx);
        self.matrix_dropdown.paint(ctx);
        if self.raw_active() {
            self.raw_exposure_label.paint(ctx);
            self.raw_exposure_dropdown.paint(ctx);
            self.raw_white_balance_label.paint(ctx);
            self.raw_white_balance_dropdown.paint(ctx);
            self.raw_quality_label.paint(ctx);
            self.raw_quality_dropdown.paint(ctx);
        }
    }

    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }

    fn child_count(&self) -> usize {
        if self.raw_active() {
            19
        } else {
            13
        }
    }

    fn child(&self, index: usize) -> Option<&dyn Widget> {
        if !self.raw_active() {
            return match index {
                0 => Some(&self.title_label),
                1 => Some(&self.asset_label),
                2 => Some(&self.status_label),
                3 => Some(&self.status_value_label),
                4 => Some(&self.color_space_label),
                5 => Some(&self.color_space_dropdown),
                6 => Some(&self.range_label),
                7 => Some(&self.range_dropdown),
                8 => Some(&self.matrix_label),
                9 => Some(&self.matrix_dropdown),
                10 => Some(&self.diagnostics_label),
                11 => Some(&self.apply_button),
                12 => Some(&self.cancel_button),
                _ => None,
            };
        }
        match index {
            0 => Some(&self.title_label),
            1 => Some(&self.asset_label),
            2 => Some(&self.status_label),
            3 => Some(&self.status_value_label),
            4 => Some(&self.color_space_label),
            5 => Some(&self.color_space_dropdown),
            6 => Some(&self.range_label),
            7 => Some(&self.range_dropdown),
            8 => Some(&self.matrix_label),
            9 => Some(&self.matrix_dropdown),
            10 => Some(&self.diagnostics_label),
            11 => Some(&self.raw_exposure_label),
            12 => Some(&self.raw_exposure_dropdown),
            13 => Some(&self.raw_white_balance_label),
            14 => Some(&self.raw_white_balance_dropdown),
            15 => Some(&self.raw_quality_label),
            16 => Some(&self.raw_quality_dropdown),
            17 => Some(&self.apply_button),
            18 => Some(&self.cancel_button),
            _ => None,
        }
    }

    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        if !self.raw_active() {
            return match index {
                0 => Some(&mut self.title_label),
                1 => Some(&mut self.asset_label),
                2 => Some(&mut self.status_label),
                3 => Some(&mut self.status_value_label),
                4 => Some(&mut self.color_space_label),
                5 => Some(&mut self.color_space_dropdown),
                6 => Some(&mut self.range_label),
                7 => Some(&mut self.range_dropdown),
                8 => Some(&mut self.matrix_label),
                9 => Some(&mut self.matrix_dropdown),
                10 => Some(&mut self.diagnostics_label),
                11 => Some(&mut self.apply_button),
                12 => Some(&mut self.cancel_button),
                _ => None,
            };
        }
        match index {
            0 => Some(&mut self.title_label),
            1 => Some(&mut self.asset_label),
            2 => Some(&mut self.status_label),
            3 => Some(&mut self.status_value_label),
            4 => Some(&mut self.color_space_label),
            5 => Some(&mut self.color_space_dropdown),
            6 => Some(&mut self.range_label),
            7 => Some(&mut self.range_dropdown),
            8 => Some(&mut self.matrix_label),
            9 => Some(&mut self.matrix_dropdown),
            10 => Some(&mut self.diagnostics_label),
            11 => Some(&mut self.raw_exposure_label),
            12 => Some(&mut self.raw_exposure_dropdown),
            13 => Some(&mut self.raw_white_balance_label),
            14 => Some(&mut self.raw_white_balance_dropdown),
            15 => Some(&mut self.raw_quality_label),
            16 => Some(&mut self.raw_quality_dropdown),
            17 => Some(&mut self.apply_button),
            18 => Some(&mut self.cancel_button),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::ui_actions::{APP_SHELL_INTERPRET_ASSET_DRAFT_CHANGED, APP_SHELL_NAMESPACE};
    use mondrian_core::timeline_data::AssetColorPayload;
    use mondrian_editor_state::Action;
    use mondrian_media::{VideoColorInterpretationWarning, VideoColorSpaceSource};

    fn chinese_localizer() -> Localizer {
        Localizer::new(AppUiLocale::ZhCn).expect("bundled Chinese catalog")
    }

    fn chinese_dialog(draft: AppUiInterpretAssetDraft) -> InterpretAssetDialog {
        InterpretAssetDialog::new(draft, AppUiLocale::ZhCn)
    }

    #[test]
    fn draft_converts_to_asset_payload() {
        let asset_id = AssetId::new();
        let draft = AppUiInterpretAssetDraft::new(
            asset_id,
            "Shot",
            AssetMediaInterpretation {
                color: MediaColorInterpretation::Override {
                    color_space: ColorSpace::SonySLog3SGamut3Cine,
                },
                ..AssetMediaInterpretation::default()
            },
            Some(detected_interpretation(ColorSpace::Rec2020)),
        );

        let payload = draft.into_payload();

        assert_eq!(payload.asset_id, asset_id);
        assert_eq!(
            payload.interpretation.color.override_color_space(),
            Some(ColorSpace::SonySLog3SGamut3Cine)
        );
    }

    #[test]
    fn status_reports_auto_detection_without_explainer_copy() {
        let (interpretation, signal) = exact_cicp_fixture(ColorSpace::Rec2020);
        let draft = AppUiInterpretAssetDraft::new(
            AssetId::new(),
            "Shot",
            AssetMediaInterpretation::default(),
            Some(interpretation),
        )
        .with_input_diagnostics(Some(signal), None);

        let status = interpretation_status(&draft, &chinese_localizer());

        assert!(status.contains("自动"));
        assert!(status.contains("已识别为"));
        assert!(status.contains("Rec. 2020"));
        assert!(status.contains("高置信度"));
        assert!(status.contains("CICP"));
        assert!(!status.contains("预览/导出"));
    }

    #[test]
    fn english_dialog_localizes_controls_and_color_diagnostics() {
        let (interpretation, signal) = exact_cicp_fixture(ColorSpace::Rec709);
        let draft = AppUiInterpretAssetDraft::new(
            AssetId::new(),
            "Camera A.mov",
            AssetMediaInterpretation::default(),
            Some(interpretation),
        )
        .with_input_diagnostics(
            Some(signal),
            Some(AppShellInputColorPipelineDiagnostics {
                engine: mondrian_core::ColorEngine::mondrian_standard(),
                working_color_space: mondrian_core::WorkingColorSpace::LinearRec2020,
            }),
        );
        let dialog = InterpretAssetDialog::new(draft, AppUiLocale::EnUs);

        assert_eq!(dialog.title_label.text(), "Interpret Footage");
        assert_eq!(dialog.color_space_label.text(), "Input color space");
        assert_eq!(dialog.range_label.text(), "Signal range");
        assert!(dialog.status_value_label.text().contains("Auto"));
        assert!(dialog.range_dropdown.label().contains("Auto"));
        let diagnostics = dialog.diagnostics_label.text();
        assert!(diagnostics.contains("Detection:"));
        assert!(diagnostics.contains("Exact CICP"));
        assert!(diagnostics.contains("OCIO processor cache ID:"));
        assert!(!diagnostics
            .chars()
            .any(|character| ('\u{4e00}'..='\u{9fff}').contains(&character)));

        let raw_dialog = InterpretAssetDialog::new(
            AppUiInterpretAssetDraft::new(
                AssetId::new(),
                "Frame.dng",
                AssetMediaInterpretation::default(),
                None,
            )
            .with_input_diagnostics(
                Some(camera_raw_signal()),
                Some(AppShellInputColorPipelineDiagnostics {
                    engine: mondrian_core::ColorEngine::mondrian_standard(),
                    working_color_space: mondrian_core::WorkingColorSpace::LinearRec2020,
                }),
            ),
            AppUiLocale::EnUs,
        );
        assert_eq!(
            raw_dialog.raw_white_balance_dropdown.label(),
            "As Shot (camera metadata)"
        );
        assert_eq!(
            raw_dialog.raw_quality_dropdown.label(),
            "Edge Aware (high quality)"
        );
        assert!(raw_dialog.diagnostics_label.text().contains("Camera RAW:"));
        assert!(!raw_dialog
            .diagnostics_label
            .text()
            .chars()
            .any(|character| ('\u{4e00}'..='\u{9fff}').contains(&character)));
    }

    #[test]
    fn diagnostic_candidate_is_visible_without_becoming_auto_execution() {
        let mut interpretation = detected_interpretation(ColorSpace::SonySLog3SGamut3Cine);
        interpretation.confidence = VideoColorInterpretationConfidence::Low;
        interpretation.evidence = vec![VideoColorInterpretationEvidence::MetadataHint {
            scope: mondrian_media::VideoColorMetadataHintScope::FileName,
            key: "filename".to_owned(),
            value: "camera-S-Log3_S-Gamut3.Cine.mov".to_owned(),
            detected_color_space: ColorSpace::SonySLog3SGamut3Cine,
            authority: mondrian_media::VideoColorMetadataHintAuthority::DiagnosticSuggestion,
        }];
        let draft = AppUiInterpretAssetDraft::new(
            AssetId::new(),
            "Shot",
            AssetMediaInterpretation::default(),
            Some(interpretation.clone()),
        );

        let status = interpretation_status(&draft, &chinese_localizer());
        assert!(status.contains("建议"));
        assert!(status.contains("仅诊断，不应用"));
        assert_eq!(
            auto_executable_color_space(Some(&interpretation), None),
            None
        );
    }

    #[test]
    fn auto_mode_uses_enabled_color_space_dropdown() {
        let dialog = chinese_dialog(AppUiInterpretAssetDraft::new(
            AssetId::new(),
            "Shot",
            AssetMediaInterpretation::default(),
            Some(detected_interpretation(ColorSpace::Rec2020)),
        ));

        assert!(dialog.color_space_dropdown.is_enabled());
        assert_eq!(
            dialog.color_space_dropdown.checked_for_action(&draft_update_action(
                AssetMediaInterpretation::default(),
                MediaColorInterpretation::Auto,
            )),
            Some(true)
        );
    }

    #[test]
    fn camera_raw_dialog_exposes_only_raw_development_controls() {
        let draft = AppUiInterpretAssetDraft::new(
            AssetId::new(),
            "Frame.dng",
            AssetMediaInterpretation::default(),
            None,
        )
        .with_input_diagnostics(
            Some(camera_raw_signal()),
            Some(AppShellInputColorPipelineDiagnostics {
                engine: mondrian_core::ColorEngine::mondrian_standard(),
                working_color_space: mondrian_core::WorkingColorSpace::LinearRec2020,
            }),
        );
        let dialog = chinese_dialog(draft);

        assert!(dialog.raw_active());
        assert_eq!(dialog.child_count(), 19);
        assert!(!dialog.color_space_dropdown.is_enabled());
        assert!(!dialog.range_dropdown.is_enabled());
        assert!(dialog.raw_exposure_dropdown.is_enabled());
        assert!(dialog.raw_white_balance_dropdown.is_enabled());
        assert!(dialog.raw_quality_dropdown.is_enabled());
        assert!(dialog.diagnostics_label.text().contains("相机 RAW："));
        assert!(dialog.diagnostics_label.text().contains("Synthetic DNG"));
    }

    #[test]
    fn incomplete_camera_raw_metadata_disables_development_commit() {
        let mut signal = camera_raw_signal();
        signal.camera_raw.as_mut().expect("RAW metadata").has_color_matrix = false;
        let dialog = chinese_dialog(
            AppUiInterpretAssetDraft::new(
                AssetId::new(),
                "Incomplete.dng",
                AssetMediaInterpretation::default(),
                None,
            )
            .with_input_diagnostics(Some(signal), None),
        );

        assert!(dialog.raw_active());
        assert!(!dialog.can_apply());
        assert!(!dialog.apply_button.is_enabled());
        assert!(!dialog.raw_exposure_dropdown.is_enabled());
        assert!(!dialog.raw_white_balance_dropdown.is_enabled());
        assert!(!dialog.raw_quality_dropdown.is_enabled());
    }

    #[test]
    fn non_raw_dialog_keeps_raw_controls_out_of_the_widget_tree() {
        let dialog = chinese_dialog(AppUiInterpretAssetDraft::new(
            AssetId::new(),
            "Shot.mov",
            AssetMediaInterpretation::default(),
            Some(detected_interpretation(ColorSpace::Rec709)),
        ));

        assert!(!dialog.raw_active());
        assert_eq!(dialog.child_count(), 13);
        assert!(dialog.child(12).is_some());
        assert!(dialog.child(13).is_none());
    }

    #[test]
    fn camera_raw_dropdown_actions_replace_one_complete_draft() {
        let interpretation = AssetMediaInterpretation {
            color: MediaColorInterpretation::Override { color_space: ColorSpace::Rec2020 },
            payload: AssetColorPayload::NonColorData,
            ..AssetMediaInterpretation::default()
        };
        let dialog = chinese_dialog(
            AppUiInterpretAssetDraft::new(AssetId::new(), "Frame.dng", interpretation, None)
                .with_input_diagnostics(Some(camera_raw_signal()), None),
        );
        let mut expected = interpretation;
        expected.camera_raw.exposure_millistops = 1_000;
        let action = raw_draft_update_action(expected);
        let payload = draft_update_payload_from_action(&action);

        assert_eq!(
            dialog.raw_exposure_dropdown.checked_for_action(&action),
            Some(false)
        );
        assert_eq!(payload.interpretation, expected);
        assert_eq!(payload.interpretation.color, interpretation.color);
        assert_eq!(payload.interpretation.payload, interpretation.payload);
    }

    #[test]
    fn override_is_a_color_space_dropdown_option() {
        let dialog = chinese_dialog(AppUiInterpretAssetDraft::new(
            AssetId::new(),
            "Shot",
            AssetMediaInterpretation {
                color: MediaColorInterpretation::Override { color_space: ColorSpace::Rec2100Pq },
                ..AssetMediaInterpretation::default()
            },
            Some(detected_interpretation(ColorSpace::Rec2020)),
        ));

        assert!(dialog.color_space_dropdown.is_enabled());
        assert_eq!(
            dialog.color_space_dropdown.checked_for_action(&draft_update_action(
                AssetMediaInterpretation {
                    color: MediaColorInterpretation::Override {
                        color_space: ColorSpace::Rec2100Pq
                    },
                    ..AssetMediaInterpretation::default()
                },
                MediaColorInterpretation::Override { color_space: ColorSpace::Rec2100Pq },
            )),
            Some(true)
        );
    }

    #[test]
    fn color_space_dropdown_preserves_payload_classification() {
        let interpretation = AssetMediaInterpretation {
            payload: AssetColorPayload::NonColorData,
            ..AssetMediaInterpretation::default()
        };
        let dialog = chinese_dialog(AppUiInterpretAssetDraft::new(
            AssetId::new(),
            "Matte",
            interpretation,
            Some(detected_interpretation(ColorSpace::Rec2020)),
        ));

        assert_eq!(
            dialog.color_space_dropdown.checked_for_action(&draft_update_action(
                interpretation,
                MediaColorInterpretation::Auto,
            )),
            Some(true)
        );
        assert_eq!(
            dialog.color_space_dropdown.checked_for_action(&draft_update_action(
                interpretation,
                MediaColorInterpretation::Override { color_space: ColorSpace::Rec2100Hlg },
            )),
            Some(false)
        );
        assert_eq!(interpretation.payload, AssetColorPayload::NonColorData);
    }

    #[test]
    fn range_dropdown_preserves_color_and_payload_interpretation() {
        let interpretation = AssetMediaInterpretation {
            color: MediaColorInterpretation::Override { color_space: ColorSpace::Rec2100Pq },
            payload: AssetColorPayload::NonColorData,
            ..AssetMediaInterpretation::default()
        };
        let dialog = chinese_dialog(AppUiInterpretAssetDraft::new(
            AssetId::new(),
            "Tagged incorrectly",
            interpretation,
            Some(detected_interpretation(ColorSpace::Rec709)),
        ));
        let action = range_draft_update_action(
            interpretation,
            MediaRangeInterpretation::Override { range: MediaSignalRange::Full },
        );
        let payload = draft_update_payload_from_action(&action);

        assert_eq!(
            dialog.range_dropdown.checked_for_action(&action),
            Some(false)
        );
        assert_eq!(payload.interpretation.color, interpretation.color);
        assert_eq!(
            payload.interpretation.payload,
            AssetColorPayload::NonColorData
        );
        assert_eq!(
            payload.interpretation.range.override_range(),
            Some(MediaSignalRange::Full)
        );
    }

    #[test]
    fn matrix_dropdown_changes_only_the_persistent_coefficient_intent() {
        let interpretation = AssetMediaInterpretation {
            color: MediaColorInterpretation::Override { color_space: ColorSpace::Rec2100Pq },
            range: MediaRangeInterpretation::Override { range: MediaSignalRange::Limited },
            ..Default::default()
        };
        let mut dialog = chinese_dialog(AppUiInterpretAssetDraft::new(
            AssetId::new(),
            "Unspecified matrix",
            interpretation,
            None,
        ));
        let mode =
            MediaMatrixInterpretation::Override { matrix: MediaYuvMatrix::Bt2020NonConstant };
        let action = matrix_draft_update_action(interpretation, mode);
        let payload = draft_update_payload_from_action(&action);
        assert_eq!(payload.interpretation.color, interpretation.color);
        assert_eq!(payload.interpretation.range, interpretation.range);
        assert_eq!(payload.interpretation.matrix, mode);
        dialog.apply_update(payload);
        assert_eq!(
            dialog.matrix_dropdown.checked_for_action(&matrix_draft_update_action(
                dialog.draft.interpretation,
                mode
            )),
            Some(true)
        );
        assert_eq!(
            dialog.draft.clone().into_payload().interpretation.matrix,
            mode
        );
    }

    #[test]
    fn color_space_dropdown_does_not_offer_data_as_color_interpretation() {
        let interpretation = AssetMediaInterpretation {
            payload: AssetColorPayload::NonColorData,
            ..AssetMediaInterpretation::default()
        };
        let dialog = chinese_dialog(AppUiInterpretAssetDraft::new(
            AssetId::new(),
            "Matte",
            interpretation,
            Some(detected_interpretation(ColorSpace::Rec2020)),
        ));

        let items = dialog.color_space_dropdown.items();
        assert_eq!(items.len(), OVERRIDE_COLOR_SPACES.len() + 1);

        for item in items {
            let label = item.label.to_ascii_lowercase();
            assert!(!label.contains("data"), "{label}");
            assert!(!label.contains("non-color"), "{label}");
            assert!(!label.contains("非颜色"), "{label}");

            let payload = draft_update_payload_from_action(
                item.action().expect("color-space rows dispatch draft updates"),
            );
            assert_eq!(
                payload.interpretation.payload,
                AssetColorPayload::NonColorData
            );
            assert!(matches!(
                payload.interpretation.color,
                MediaColorInterpretation::Auto | MediaColorInterpretation::Override { .. }
            ));
        }
    }

    #[test]
    fn auto_status_surfaces_detection_warnings() {
        let mut interpretation = detected_interpretation(ColorSpace::Rec2020);
        interpretation.warnings.push(VideoColorInterpretationWarning::PartialCicpTags {
            detected_color_space: ColorSpace::Rec2020,
        });
        let draft = AppUiInterpretAssetDraft::new(
            AssetId::new(),
            "Shot",
            AssetMediaInterpretation::default(),
            Some(interpretation),
        );

        let status = interpretation_status(&draft, &chinese_localizer());

        assert!(
            status.contains('1') && status.contains("个警告"),
            "{status}"
        );
    }

    #[test]
    fn input_diagnostics_preserve_signal_evidence_and_processor_identity() {
        mondrian_core::ensure_mondrian_default_ocio_loaded().expect("default OCIO config");
        let (interpretation, signal) = exact_cicp_fixture(ColorSpace::Rec709);
        let draft = AppUiInterpretAssetDraft::new(
            AssetId::new(),
            "Camera A.mov",
            AssetMediaInterpretation::default(),
            Some(interpretation),
        )
        .with_input_diagnostics(
            Some(signal),
            Some(AppShellInputColorPipelineDiagnostics {
                engine: mondrian_core::ColorEngine::mondrian_standard(),
                working_color_space: mondrian_core::WorkingColorSpace::LinearRec2020,
            }),
        );

        let diagnostics = input_color_diagnostics_text(&draft, &chinese_localizer());
        assert!(diagnostics.contains("Limited"));
        assert!(diagnostics.contains("Primaries：") && diagnostics.contains("bt709(1)"));
        assert!(diagnostics.contains("完整 CICP"));
        assert!(
            diagnostics.contains("Rec. 709")
                && diagnostics.contains("Mondrian Working Linear Rec.2020")
        );
        assert!(diagnostics.contains("OCIO processor cache-id："));
        assert!(!diagnostics.contains("processor cache-id：不可用"));
    }

    #[test]
    fn input_diagnostics_fail_closed_without_effective_pipeline_identity() {
        let draft = AppUiInterpretAssetDraft::new(
            AssetId::new(),
            "Detached.mov",
            AssetMediaInterpretation::default(),
            Some(detected_interpretation(ColorSpace::Rec709)),
        );

        assert_eq!(
            input_color_diagnostics_text(&draft, &chinese_localizer()),
            "输入诊断：未提供项目色彩上下文"
        );
    }

    fn detected_interpretation(color_space: ColorSpace) -> DetectedColorInterpretation {
        DetectedColorInterpretation {
            candidate_color_space: Some(color_space),
            confidence: VideoColorInterpretationConfidence::High,
            source: VideoColorSpaceSource::Metadata,
            method: VideoColorDetectionMethod::MetadataHint,
            evidence: vec![VideoColorInterpretationEvidence::MetadataHint {
                scope: mondrian_media::VideoColorMetadataHintScope::Stream,
                key: "source_color_space".to_owned(),
                value: format!("{color_space:?}"),
                detected_color_space: color_space,
                authority: mondrian_media::VideoColorMetadataHintAuthority::SourceDeclaration(
                    mondrian_media::VideoColorMetadataDeclaration::SourceColorSpace,
                ),
            }],
            warnings: Vec::new(),
            user_overridable: true,
        }
    }

    fn exact_cicp_fixture(
        color_space: ColorSpace,
    ) -> (DetectedColorInterpretation, AppShellVideoSignalDiagnostics) {
        let (primaries, transfer, matrix) = match color_space {
            ColorSpace::Rec709 => ((1, "bt709"), (1, "bt709"), (1, "bt709")),
            ColorSpace::Rec2020 => ((9, "bt2020"), (1, "bt709"), (9, "bt2020nc")),
            other => panic!("no exact CICP fixture for {other:?}"),
        };
        let sampling = mondrian_media::ProvenVideoSampling {
            pixel_format: mondrian_core::PixelFormat::Yuv420p,
            bit_depth: 8,
            has_alpha: false,
        };
        let metadata = mondrian_media::VideoColorMetadata {
            primaries: VideoColorTag {
                code: primaries.0,
                name: Some(primaries.1.to_owned()),
                specified: true,
            },
            transfer: VideoColorTag {
                code: transfer.0,
                name: Some(transfer.1.to_owned()),
                specified: true,
            },
            matrix: VideoColorTag {
                code: matrix.0,
                name: Some(matrix.1.to_owned()),
                specified: true,
            },
        };
        let interpretation =
            mondrian_media::interpret_video_color_metadata(&metadata, Some(sampling), &[]);
        assert_eq!(interpretation.candidate_color_space, Some(color_space));
        (
            interpretation,
            AppShellVideoSignalDiagnostics {
                range: DecodedVideoRange::Limited,
                sampling: Some(sampling),
                color_metadata: Some(metadata),
                color_metadata_hints: Vec::new(),
                camera_raw: None,
            },
        )
    }

    fn camera_raw_signal() -> AppShellVideoSignalDiagnostics {
        AppShellVideoSignalDiagnostics {
            range: DecodedVideoRange::Full,
            sampling: Some(mondrian_media::ProvenVideoSampling {
                pixel_format: mondrian_core::PixelFormat::BayerRggb16le,
                bit_depth: 16,
                has_alpha: false,
            }),
            color_metadata: None,
            color_metadata_hints: Vec::new(),
            camera_raw: Some(mondrian_core::CameraRawMetadata {
                adapter: mondrian_core::CameraRawAdapter::Dng,
                cfa_pattern: mondrian_core::CameraRawCfaPattern::Rggb,
                width: 8,
                height: 8,
                bit_depth: 16,
                compression: 1,
                camera_make: Some("Mondrian".to_owned()),
                camera_model: Some("Synthetic DNG".to_owned()),
                has_color_matrix: true,
                has_as_shot_neutral: true,
            }),
        }
    }

    fn draft_update_payload_from_action(action: &Action) -> InterpretAssetDraftUpdatePayload {
        match action {
            Action::Custom { namespace, name, payload } => {
                assert_eq!(namespace, APP_SHELL_NAMESPACE);
                assert_eq!(name, APP_SHELL_INTERPRET_ASSET_DRAFT_CHANGED);
                serde_json::from_value(payload.clone()).expect("draft update payload")
            }
            other => panic!("expected app-shell custom action, got {other:?}"),
        }
    }
}
