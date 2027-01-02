//! App UI sequence settings dialog.
//!
//! The dialog owns shell-local draft state. It emits a typed sequence update
//! only on Apply, keeping editor mutations in `AppState`.

use fluent_bundle::FluentArgs;
use mondrian_core::display_labels::color_space_label;
use mondrian_core::{
    AuthoringList, ColorSpace, DisplayToneMapPolicy, Rational, Resolution, SceneLightId,
    SmpteCountingMode, TimelineDisplayFormat, WorkingColorSpace,
};
use mondrian_timeline::{
    scene_light::SceneLight,
    sequence::{
        ColorWorkflow, DeliveryBitDepth, MissingColorMetadataPolicy, StaticHdrMetadataPolicy,
        VideoRange,
    },
    AudioChannelLayout, AudioDisplayFormat, EditingMode, FieldOrder, PixelAspectRatio,
    PreviewRenderFormat, Sequence, SequenceSettings,
};
use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, Widget};
use mondrian_ui_widgets::label::LabelColor;
use mondrian_ui_widgets::menu::{Dropdown, MenuItem};
use mondrian_ui_widgets::{Button, Checkbox, DialogSurface, Label, NumberInput, Slider, TextInput};

use crate::app::ui_actions::{
    app_shell_close_modal_action, app_shell_confirm_sequence_settings_action,
    app_shell_sequence_settings_draft_changed_action,
    app_shell_sequence_settings_tab_changed_action, SceneLightDraftEdit,
    SequenceSettingsDraftUpdatePayload, SequenceSettingsTabPayload, SequenceUpdateSettingsPayload,
};
use crate::app_ui::color_management_controls::color_engine_label_in_locale;
use crate::app_ui::icons::AppIcon;
use crate::app_ui::localization::{AppUiLocale, Localizer};
use crate::app_ui::preview_scale::preview_scale_percent_label;

mod camera;
use camera::{CameraDraft, CameraEditor};
mod lighting;
use lighting::SceneLightEditor;

/// Shell-local sequence settings form state.
#[derive(Debug, Clone)]
pub struct AppUiSequenceSettingsDraft {
    /// Sequence targeted by this modal.
    pub sequence_id: mondrian_core::types::SequenceId,
    /// Editable user-facing sequence name.
    pub name: String,
    /// Editable timeline format and preview settings.
    pub settings: SequenceSettings,
    scene_lights: AuthoringList<SceneLight>,
    selected_light: Option<SceneLightId>,
    scene_lights_changed: bool,
    camera: CameraDraft,
    /// Read-only Project engine used to validate this Sequence draft.
    pub project_color_environment: mondrian_core::ProjectColorEnvironment,
}

impl AppUiSequenceSettingsDraft {
    /// Build a draft from the active sequence snapshot.
    pub fn from_sequence(sequence: &Sequence) -> Self {
        Self::from_sequence_in_environment(
            sequence,
            &mondrian_core::ProjectColorEnvironment::default(),
        )
    }

    /// Build a draft in the owning Project color environment.
    pub fn from_sequence_in_environment(
        sequence: &Sequence,
        project_color_environment: &mondrian_core::ProjectColorEnvironment,
    ) -> Self {
        Self {
            sequence_id: sequence.id,
            name: sequence.name.clone(),
            settings: sequence.settings.clone(),
            scene_lights: sequence.scene_lights.clone(),
            selected_light: sequence.scene_lights.first().map(|light| light.id),
            scene_lights_changed: false,
            camera: CameraDraft::new(sequence),
            project_color_environment: project_color_environment.clone(),
        }
    }

    /// Validate the draft before applying it to editor state.
    pub fn validate(&self) -> mondrian_core::Result<()> {
        if self.name.trim().is_empty() {
            return Err(mondrian_core::MondrianError::WorkflowStepFailed {
                step_id: "sequence_settings_draft_validate".to_owned(),
                reason: "序列名称不能为空".to_owned(),
            });
        }
        self.settings.validate_with_color_environment(&self.project_color_environment)?;
        for light in &self.scene_lights {
            light
                .validate()
                .map_err(|error| mondrian_core::MondrianError::WorkflowStepFailed {
                    step_id: "sequence_scene_light_validate".to_owned(),
                    reason: error.to_string(),
                })?;
        }
        Ok(())
    }

    fn can_edit_working_color_space(&self) -> bool {
        self.project_color_environment.engine().pinned_working_space().is_none()
    }

    /// Apply one shell-local form update to the real sequence settings.
    pub fn apply_update(&mut self, update: SequenceSettingsDraftUpdatePayload) {
        match update {
            SequenceSettingsDraftUpdatePayload::Name(name) => {
                self.name = name;
            }
            SequenceSettingsDraftUpdatePayload::EditingMode(mode) => {
                self.settings.apply_editing_mode_preset(mode);
            }
            SequenceSettingsDraftUpdatePayload::Resolution(resolution) => {
                self.settings.resolution = resolution;
            }
            SequenceSettingsDraftUpdatePayload::ResolutionWidth(width) => {
                self.settings.resolution.width = width;
            }
            SequenceSettingsDraftUpdatePayload::ResolutionHeight(height) => {
                self.settings.resolution.height = height;
            }
            SequenceSettingsDraftUpdatePayload::FrameRate(frame_rate) => {
                if Rational::SEQUENCE_FRAME_RATES.contains(&frame_rate) {
                    self.settings.frame_rate = frame_rate;
                    if self.settings.timeline_display.resolve(frame_rate).is_err() {
                        self.settings.timeline_display.format =
                            TimelineDisplayFormat::Timecode(SmpteCountingMode::NonDropFrame);
                    }
                }
            }
            SequenceSettingsDraftUpdatePayload::PixelAspectRatio(pixel_aspect_ratio) => {
                self.settings.pixel_aspect_ratio = pixel_aspect_ratio;
            }
            SequenceSettingsDraftUpdatePayload::FieldOrder(field_order) => {
                self.settings.field_order = field_order;
            }
            SequenceSettingsDraftUpdatePayload::TimelineDisplayFormat(display_format) => {
                self.settings.timeline_display.format = display_format;
            }
            SequenceSettingsDraftUpdatePayload::StartTimecodeFrame(frame) => {
                self.settings.timeline_display.timecode_start_frame = frame;
            }
            SequenceSettingsDraftUpdatePayload::WorkingColorSpace(color_space) => {
                if self.can_edit_working_color_space() {
                    self.settings.color.working_color_space = color_space;
                }
            }
            SequenceSettingsDraftUpdatePayload::AutoToneMapMedia(enabled) => {
                self.settings.color.input.auto_tone_map_media = enabled;
            }
            SequenceSettingsDraftUpdatePayload::ColorWorkflow(workflow) => {
                self.settings.color.program_output.workflow = workflow;
            }
            SequenceSettingsDraftUpdatePayload::MissingColorMetadataPolicy(policy) => {
                self.settings.color.input.missing_metadata_policy = policy;
            }
            SequenceSettingsDraftUpdatePayload::OutputToneMapPolicy(policy) => {
                self.settings.color.program_output.tone_map_policy = policy;
            }
            SequenceSettingsDraftUpdatePayload::OutputColorSpace(color_space) => {
                self.settings.color.program_output.color_space = color_space;
            }
            SequenceSettingsDraftUpdatePayload::VideoRange(range) => {
                self.settings.delivery.video_range = range;
            }
            SequenceSettingsDraftUpdatePayload::DeliveryBitDepth(bit_depth) => {
                self.settings.delivery.bit_depth = bit_depth;
            }
            SequenceSettingsDraftUpdatePayload::WriteStaticHdrMetadata(enabled) => {
                self.settings.delivery.static_hdr_metadata_policy = if enabled {
                    StaticHdrMetadataPolicy::WriteAuthored
                } else {
                    StaticHdrMetadataPolicy::Omit
                };
            }
            SequenceSettingsDraftUpdatePayload::AudioSampleRate(sample_rate) => {
                if SequenceSettings::AUDIO_SAMPLE_RATES.contains(&sample_rate) {
                    self.settings.audio_sample_rate = sample_rate;
                }
            }
            SequenceSettingsDraftUpdatePayload::AudioChannelLayout(layout) => {
                self.settings.audio_channel_layout = layout;
            }
            SequenceSettingsDraftUpdatePayload::AudioDisplayFormat(display_format) => {
                self.settings.audio_display_format = display_format;
            }
            SequenceSettingsDraftUpdatePayload::PreviewRenderFormat(format) => {
                self.settings.preview.format = format;
            }
            SequenceSettingsDraftUpdatePayload::PreviewResolutionScale(scale) => {
                if scale.is_finite() {
                    self.settings.preview.resolution_scale = scale.clamp(0.125, 1.0);
                }
            }
            SequenceSettingsDraftUpdatePayload::PreviewCacheEnabled(enabled) => {
                self.settings.preview.cache_enabled = enabled;
            }
            SequenceSettingsDraftUpdatePayload::SceneLight(edit) => self.edit_scene_light(edit),
            SequenceSettingsDraftUpdatePayload::SceneCamera(edit) => self.camera.edit(edit),
        }
    }

    /// Convert the current draft into the editor action payload.
    pub fn into_payload(self) -> SequenceUpdateSettingsPayload {
        SequenceUpdateSettingsPayload {
            sequence_id: self.sequence_id,
            name: self.name.trim().to_owned(),
            settings: self.settings,
            scene_lights: self.scene_lights_changed.then_some(self.scene_lights),
            scene_camera: self.camera.into_edit(),
        }
    }
}

const RESOLUTION_PRESETS: [(&str, Resolution); 4] = [
    ("高清 720p", Resolution::HD),
    ("全高清 1080p", Resolution::FHD),
    ("UHD 4K", Resolution::UHD4K),
    ("DCI 4K", Resolution::DCI4K),
];

const FRAME_RATE_PRESETS: [(&str, Rational); 12] = [
    ("10 fps", Rational::FPS_10),
    ("12 fps", Rational::FPS_12),
    ("12.5 fps", Rational::FPS_125),
    ("15 fps", Rational::FPS_15),
    ("23.976 fps", Rational::FPS_23976),
    ("24 fps", Rational::FPS_24),
    ("25 fps", Rational::FPS_25),
    ("29.97 fps", Rational::FPS_2997),
    ("30 fps", Rational::FPS_30),
    ("50 fps", Rational::FPS_50),
    ("59.94 fps", Rational::FPS_5994),
    ("60 fps", Rational::FPS_60),
];

const AUDIO_SAMPLE_RATE_PRESETS: [(&str, u32); 5] = [
    ("32 kHz", 32_000),
    ("44.1 kHz", 44_100),
    ("48 kHz", 48_000),
    ("88.2 kHz", 88_200),
    ("96 kHz", 96_000),
];

const EDITING_MODE_OPTIONS: [EditingMode; 6] = [
    EditingMode::Custom,
    EditingMode::Dslr1080p,
    EditingMode::Dslr720p,
    EditingMode::Avchd1080p,
    EditingMode::DigitalCinema4k,
    EditingMode::SocialVertical1080p,
];

const PIXEL_ASPECT_RATIO_OPTIONS: [PixelAspectRatio; 9] = [
    PixelAspectRatio::Square,
    PixelAspectRatio::D1DvNtsc,
    PixelAspectRatio::D1DvNtscWidescreen,
    PixelAspectRatio::D1DvPal,
    PixelAspectRatio::D1DvPalWidescreen,
    PixelAspectRatio::Anamorphic2x,
    PixelAspectRatio::HdAnamorphic1080,
    PixelAspectRatio::DvcproHd,
    PixelAspectRatio::Unknown,
];

// Program Output qualification currently covers progressive plus 1080i25/
// 1080i29.97 TFF. The settings validator remains the authority when raster or
// cadence does not match that matrix.
const FIELD_ORDER_OPTIONS: [FieldOrder; 2] = [FieldOrder::Progressive, FieldOrder::UpperFirst];

const TIMELINE_DISPLAY_FORMAT_OPTIONS: [TimelineDisplayFormat; 3] = [
    TimelineDisplayFormat::Timecode(SmpteCountingMode::NonDropFrame),
    TimelineDisplayFormat::Timecode(SmpteCountingMode::DropFrame),
    TimelineDisplayFormat::Frames,
];

const AUDIO_CHANNEL_LAYOUT_OPTIONS: [AudioChannelLayout; 5] = [
    AudioChannelLayout::Mono,
    AudioChannelLayout::Stereo,
    AudioChannelLayout::Front30,
    AudioChannelLayout::Front31,
    AudioChannelLayout::Surround51Side,
];

const AUDIO_DISPLAY_FORMAT_OPTIONS: [AudioDisplayFormat; 2] = [
    AudioDisplayFormat::AudioSamples,
    AudioDisplayFormat::Milliseconds,
];

const PREVIEW_RENDER_FORMAT_OPTIONS: [PreviewRenderFormat; 4] = [
    PreviewRenderFormat::IFrameOnly,
    PreviewRenderFormat::ProResProxy,
    PreviewRenderFormat::DnxHrLb,
    PreviewRenderFormat::LosslessRgba,
];

const PROGRAM_OUTPUT_COLOR_SPACE_OPTIONS: [ColorSpace; 6] = [
    ColorSpace::Rec709,
    ColorSpace::Rec2100Hlg,
    ColorSpace::Rec2100Pq,
    ColorSpace::Srgb,
    ColorSpace::Rec2020,
    ColorSpace::DisplayP3,
];

const WORKING_COLOR_SPACE_OPTIONS: [WorkingColorSpace; 4] = [
    WorkingColorSpace::LinearRec709,
    WorkingColorSpace::LinearRec2020,
    WorkingColorSpace::LinearP3D65,
    WorkingColorSpace::AcesCg,
];

const COLOR_WORKFLOW_OPTIONS: [ColorWorkflow; 2] =
    [ColorWorkflow::SceneReferred, ColorWorkflow::DisplayReferred];

const MISSING_COLOR_METADATA_OPTIONS: [MissingColorMetadataPolicy; 2] = [
    MissingColorMetadataPolicy::AssumeRec709,
    MissingColorMetadataPolicy::RejectMedia,
];

const VIDEO_RANGE_OPTIONS: [VideoRange; 2] = [VideoRange::Full, VideoRange::Legal];

const DELIVERY_BIT_DEPTH_OPTIONS: [DeliveryBitDepth; 3] = [
    DeliveryBitDepth::Eight,
    DeliveryBitDepth::Ten,
    DeliveryBitDepth::Twelve,
];

impl SequenceSettingsTabPayload {
    const ALL: [Self; 5] = [
        Self::Format,
        Self::Color,
        Self::Preview,
        Self::Lighting,
        Self::Camera,
    ];

    fn label(self, localizer: Option<&Localizer>) -> String {
        let (id, fallback) = match self {
            Self::Format => ("sequence-tab-format", "格式"),
            Self::Color => ("sequence-tab-color", "色彩"),
            Self::Preview => ("sequence-tab-preview", "预览"),
            Self::Lighting => ("sequence-tab-lighting", "灯光"),
            Self::Camera => ("sequence-tab-camera", "相机"),
        };
        sequence_text(localizer, id, fallback)
    }
}

fn sequence_text(localizer: Option<&Localizer>, id: &str, fallback: &str) -> String {
    localizer.map_or_else(|| fallback.to_owned(), |localizer| localizer.text(id))
}

fn editing_mode_label(value: EditingMode, localizer: Option<&Localizer>) -> String {
    let fallback = match value {
        EditingMode::Custom => "自定义",
        EditingMode::Dslr1080p => "DSLR 1080p",
        EditingMode::Dslr720p => "DSLR 720p",
        EditingMode::Avchd1080p => "AVCHD 1080p",
        EditingMode::DigitalCinema4k => "Digital Cinema 4K",
        EditingMode::SocialVertical1080p => "Social Vertical 1080p",
    };
    if value == EditingMode::Custom {
        sequence_text(localizer, "sequence-edit-custom", fallback)
    } else {
        fallback.to_owned()
    }
}

fn resolution_label(resolution: Resolution, localizer: Option<&Localizer>) -> String {
    RESOLUTION_PRESETS
        .iter()
        .find_map(|(label, preset)| {
            (*preset == resolution).then(|| match resolution {
                Resolution::HD => sequence_text(localizer, "sequence-resolution-hd", label),
                Resolution::FHD => sequence_text(localizer, "sequence-resolution-fhd", label),
                _ => (*label).to_owned(),
            })
        })
        .unwrap_or_else(|| resolution.to_string())
}

fn frame_rate_label(frame_rate: Rational) -> String {
    FRAME_RATE_PRESETS
        .iter()
        .find_map(|(label, preset)| (*preset == frame_rate).then_some((*label).to_owned()))
        .unwrap_or_else(|| format!("{frame_rate} fps"))
}

fn audio_sample_rate_label(sample_rate: u32) -> String {
    AUDIO_SAMPLE_RATE_PRESETS
        .iter()
        .find_map(|(label, preset)| (*preset == sample_rate).then_some((*label).to_owned()))
        .unwrap_or_else(|| format!("{sample_rate} Hz"))
}

fn pixel_aspect_ratio_label(value: PixelAspectRatio, localizer: Option<&Localizer>) -> String {
    match value {
        PixelAspectRatio::Square => {
            sequence_text(localizer, "sequence-pixel-square", "方形像素 (1.0)")
        }
        PixelAspectRatio::D1DvNtsc => "D1/DV NTSC".to_owned(),
        PixelAspectRatio::D1DvNtscWidescreen => "D1/DV NTSC 16:9".to_owned(),
        PixelAspectRatio::D1DvPal => "D1/DV PAL".to_owned(),
        PixelAspectRatio::D1DvPalWidescreen => "D1/DV PAL 16:9".to_owned(),
        PixelAspectRatio::Anamorphic2x => "Anamorphic 2:1".to_owned(),
        PixelAspectRatio::HdAnamorphic1080 => "HD Anamorphic 1080".to_owned(),
        PixelAspectRatio::DvcproHd => "DVCPRO HD".to_owned(),
        PixelAspectRatio::Unknown => {
            sequence_text(localizer, "sequence-pixel-unknown", "未知像素长宽比")
        }
    }
}

fn field_order_label(value: FieldOrder, localizer: Option<&Localizer>) -> String {
    match value {
        FieldOrder::Progressive => sequence_text(localizer, "sequence-field-progressive", "逐行"),
        FieldOrder::UpperFirst => sequence_text(localizer, "sequence-field-upper", "上场优先"),
        FieldOrder::LowerFirst => sequence_text(localizer, "sequence-field-lower", "下场优先"),
    }
}

fn timeline_display_format_label(
    value: TimelineDisplayFormat,
    localizer: Option<&Localizer>,
) -> String {
    match value {
        TimelineDisplayFormat::Timecode(SmpteCountingMode::DropFrame) => {
            "SMPTE drop-frame".to_owned()
        }
        TimelineDisplayFormat::Timecode(SmpteCountingMode::NonDropFrame) => {
            "SMPTE non-drop-frame".to_owned()
        }
        TimelineDisplayFormat::Frames => {
            sequence_text(localizer, "sequence-display-frames", "序列帧")
        }
    }
}

fn audio_channel_layout_label(value: AudioChannelLayout, localizer: Option<&Localizer>) -> String {
    match value {
        AudioChannelLayout::Mono => sequence_text(localizer, "sequence-audio-mono", "单声道"),
        AudioChannelLayout::Stereo => sequence_text(localizer, "sequence-audio-stereo", "立体声"),
        AudioChannelLayout::Front30 => {
            sequence_text(localizer, "sequence-audio-front-30", "3.0 前置扬声器")
        }
        AudioChannelLayout::Front31 => {
            sequence_text(localizer, "sequence-audio-front-31", "3.1 前置扬声器与低频")
        }
        AudioChannelLayout::Surround51Side => "5.1 Surround (Side)".to_owned(),
        AudioChannelLayout::Speakers(_) => {
            sequence_text(localizer, "sequence-audio-speakers", "自定义扬声器布局")
        }
        AudioChannelLayout::Discrete(_) => {
            sequence_text(localizer, "sequence-audio-discrete", "离散通道")
        }
    }
}

fn audio_display_format_label(value: AudioDisplayFormat, localizer: Option<&Localizer>) -> String {
    match value {
        AudioDisplayFormat::AudioSamples => {
            sequence_text(localizer, "sequence-audio-samples", "音频采样")
        }
        AudioDisplayFormat::Milliseconds => {
            sequence_text(localizer, "sequence-audio-milliseconds", "毫秒")
        }
    }
}

fn preview_render_format_label(value: PreviewRenderFormat) -> &'static str {
    match value {
        PreviewRenderFormat::IFrameOnly => "I-frame Only",
        PreviewRenderFormat::ProResProxy => "ProRes Proxy",
        PreviewRenderFormat::DnxHrLb => "DNxHR LB",
        PreviewRenderFormat::LosslessRgba => "Lossless RGBA",
    }
}

fn working_color_space_label(value: WorkingColorSpace) -> &'static str {
    match value {
        WorkingColorSpace::LinearRec709 => "Linear Rec. 709",
        WorkingColorSpace::LinearRec2020 => "Linear Rec. 2020",
        WorkingColorSpace::LinearP3D65 => "Linear P3-D65",
        WorkingColorSpace::AcesCg => "ACEScg",
    }
}

fn color_workflow_label(value: ColorWorkflow, localizer: Option<&Localizer>) -> String {
    match value {
        ColorWorkflow::DisplayReferred => {
            sequence_text(localizer, "sequence-color-display-referred", "显示参考")
        }
        ColorWorkflow::SceneReferred => {
            sequence_text(localizer, "sequence-color-scene-referred", "场景参考")
        }
    }
}

fn missing_color_metadata_policy_label(
    value: MissingColorMetadataPolicy,
    localizer: Option<&Localizer>,
) -> String {
    match value {
        MissingColorMetadataPolicy::AssumeRec709 => {
            sequence_text(localizer, "sequence-metadata-assume-709", "假定 Rec. 709")
        }
        MissingColorMetadataPolicy::RejectMedia => {
            sequence_text(localizer, "sequence-metadata-reject", "拒绝媒体")
        }
    }
}

fn video_range_label(value: VideoRange, localizer: Option<&Localizer>) -> String {
    match value {
        VideoRange::Full => sequence_text(localizer, "sequence-range-full", "全范围"),
        VideoRange::Legal => sequence_text(localizer, "sequence-range-legal", "合法范围"),
    }
}

fn delivery_bit_depth_label(value: DeliveryBitDepth) -> &'static str {
    match value {
        DeliveryBitDepth::Eight => "8-bit",
        DeliveryBitDepth::Ten => "10-bit",
        DeliveryBitDepth::Twelve => "12-bit",
    }
}

fn preview_scale_label(scale: f32) -> String {
    preview_scale_percent_label(scale)
}

fn preview_scale_description(scale: f32, localizer: Option<&Localizer>) -> String {
    let percent = preview_scale_label(scale);
    let mut args = FluentArgs::new();
    args.set("percent", percent.clone());
    localizer.map_or_else(
        || format!("预览分辨率 {percent}"),
        |localizer| localizer.format("sequence-preview-resolution", Some(&args)),
    )
}

fn resolution_items(localizer: Option<&Localizer>) -> Vec<MenuItem> {
    RESOLUTION_PRESETS
        .into_iter()
        .map(|(_, resolution)| {
            MenuItem::new(
                resolution_label(resolution, localizer),
                app_shell_sequence_settings_draft_changed_action(
                    SequenceSettingsDraftUpdatePayload::Resolution(resolution),
                ),
            )
        })
        .collect()
}

fn editing_mode_items(localizer: Option<&Localizer>) -> Vec<MenuItem> {
    EDITING_MODE_OPTIONS
        .into_iter()
        .map(|mode| {
            MenuItem::new(
                editing_mode_label(mode, localizer),
                app_shell_sequence_settings_draft_changed_action(
                    SequenceSettingsDraftUpdatePayload::EditingMode(mode),
                ),
            )
        })
        .collect()
}

fn frame_rate_items() -> Vec<MenuItem> {
    FRAME_RATE_PRESETS
        .into_iter()
        .map(|(label, frame_rate)| {
            MenuItem::new(
                label,
                app_shell_sequence_settings_draft_changed_action(
                    SequenceSettingsDraftUpdatePayload::FrameRate(frame_rate),
                ),
            )
        })
        .collect()
}

fn pixel_aspect_ratio_items(localizer: Option<&Localizer>) -> Vec<MenuItem> {
    PIXEL_ASPECT_RATIO_OPTIONS
        .into_iter()
        .map(|pixel_aspect_ratio| {
            MenuItem::new(
                pixel_aspect_ratio_label(pixel_aspect_ratio, localizer),
                app_shell_sequence_settings_draft_changed_action(
                    SequenceSettingsDraftUpdatePayload::PixelAspectRatio(pixel_aspect_ratio),
                ),
            )
        })
        .collect()
}

fn field_order_items(localizer: Option<&Localizer>) -> Vec<MenuItem> {
    FIELD_ORDER_OPTIONS
        .into_iter()
        .map(|field_order| {
            MenuItem::new(
                field_order_label(field_order, localizer),
                app_shell_sequence_settings_draft_changed_action(
                    SequenceSettingsDraftUpdatePayload::FieldOrder(field_order),
                ),
            )
        })
        .collect()
}

fn timeline_display_format_items(
    frame_rate: Rational,
    localizer: Option<&Localizer>,
) -> Vec<MenuItem> {
    TIMELINE_DISPLAY_FORMAT_OPTIONS
        .into_iter()
        .filter(|format| {
            !matches!(
                format,
                TimelineDisplayFormat::Timecode(SmpteCountingMode::DropFrame)
            ) || matches!(frame_rate, Rational::FPS_2997 | Rational::FPS_5994)
        })
        .map(|display_format| {
            MenuItem::new(
                timeline_display_format_label(display_format, localizer),
                app_shell_sequence_settings_draft_changed_action(
                    SequenceSettingsDraftUpdatePayload::TimelineDisplayFormat(display_format),
                ),
            )
        })
        .collect()
}

fn audio_sample_rate_items() -> Vec<MenuItem> {
    AUDIO_SAMPLE_RATE_PRESETS
        .into_iter()
        .map(|(label, sample_rate)| {
            MenuItem::new(
                label,
                app_shell_sequence_settings_draft_changed_action(
                    SequenceSettingsDraftUpdatePayload::AudioSampleRate(sample_rate),
                ),
            )
        })
        .collect()
}

fn audio_channel_layout_items(localizer: Option<&Localizer>) -> Vec<MenuItem> {
    AUDIO_CHANNEL_LAYOUT_OPTIONS
        .into_iter()
        .map(|layout| {
            MenuItem::new(
                audio_channel_layout_label(layout, localizer),
                app_shell_sequence_settings_draft_changed_action(
                    SequenceSettingsDraftUpdatePayload::AudioChannelLayout(layout),
                ),
            )
        })
        .collect()
}

fn audio_display_format_items(localizer: Option<&Localizer>) -> Vec<MenuItem> {
    AUDIO_DISPLAY_FORMAT_OPTIONS
        .into_iter()
        .map(|display_format| {
            MenuItem::new(
                audio_display_format_label(display_format, localizer),
                app_shell_sequence_settings_draft_changed_action(
                    SequenceSettingsDraftUpdatePayload::AudioDisplayFormat(display_format),
                ),
            )
        })
        .collect()
}

fn preview_render_format_items() -> Vec<MenuItem> {
    PREVIEW_RENDER_FORMAT_OPTIONS
        .into_iter()
        .map(|format| {
            MenuItem::new(
                preview_render_format_label(format),
                app_shell_sequence_settings_draft_changed_action(
                    SequenceSettingsDraftUpdatePayload::PreviewRenderFormat(format),
                ),
            )
        })
        .collect()
}

fn color_space_items(
    update: fn(ColorSpace) -> SequenceSettingsDraftUpdatePayload,
) -> Vec<MenuItem> {
    PROGRAM_OUTPUT_COLOR_SPACE_OPTIONS
        .into_iter()
        .map(|color_space| {
            MenuItem::new(
                color_space_label(color_space),
                app_shell_sequence_settings_draft_changed_action(update(color_space)),
            )
        })
        .collect()
}

fn working_color_space_items(
    update: fn(WorkingColorSpace) -> SequenceSettingsDraftUpdatePayload,
) -> Vec<MenuItem> {
    WORKING_COLOR_SPACE_OPTIONS
        .into_iter()
        .map(|color_space| {
            MenuItem::new(
                working_color_space_label(color_space),
                app_shell_sequence_settings_draft_changed_action(update(color_space)),
            )
        })
        .collect()
}

fn color_workflow_items(localizer: Option<&Localizer>) -> Vec<MenuItem> {
    COLOR_WORKFLOW_OPTIONS
        .into_iter()
        .map(|workflow| {
            MenuItem::new(
                color_workflow_label(workflow, localizer),
                app_shell_sequence_settings_draft_changed_action(
                    SequenceSettingsDraftUpdatePayload::ColorWorkflow(workflow),
                ),
            )
        })
        .collect()
}

fn missing_color_metadata_items(localizer: Option<&Localizer>) -> Vec<MenuItem> {
    MISSING_COLOR_METADATA_OPTIONS
        .into_iter()
        .map(|policy| {
            MenuItem::new(
                missing_color_metadata_policy_label(policy, localizer),
                app_shell_sequence_settings_draft_changed_action(
                    SequenceSettingsDraftUpdatePayload::MissingColorMetadataPolicy(policy),
                ),
            )
        })
        .collect()
}

fn video_range_items(localizer: Option<&Localizer>) -> Vec<MenuItem> {
    VIDEO_RANGE_OPTIONS
        .into_iter()
        .map(|range| {
            MenuItem::new(
                video_range_label(range, localizer),
                app_shell_sequence_settings_draft_changed_action(
                    SequenceSettingsDraftUpdatePayload::VideoRange(range),
                ),
            )
        })
        .collect()
}

fn delivery_bit_depth_items() -> Vec<MenuItem> {
    DELIVERY_BIT_DEPTH_OPTIONS
        .into_iter()
        .map(|bit_depth| {
            MenuItem::new(
                delivery_bit_depth_label(bit_depth),
                app_shell_sequence_settings_draft_changed_action(
                    SequenceSettingsDraftUpdatePayload::DeliveryBitDepth(bit_depth),
                ),
            )
        })
        .collect()
}

fn output_tone_map_policy_label(
    policy: DisplayToneMapPolicy,
    localizer: Option<&Localizer>,
) -> String {
    match policy {
        DisplayToneMapPolicy::Automatic => {
            sequence_text(localizer, "sequence-tone-map-auto", "输出映射：自动")
        }
        DisplayToneMapPolicy::Always => {
            sequence_text(localizer, "sequence-tone-map-always", "输出映射：始终应用")
        }
        DisplayToneMapPolicy::Never => {
            sequence_text(localizer, "sequence-tone-map-never", "输出映射：技术旁路")
        }
    }
}

fn output_tone_map_policy_items(localizer: Option<&Localizer>) -> Vec<MenuItem> {
    [
        DisplayToneMapPolicy::Automatic,
        DisplayToneMapPolicy::Always,
        DisplayToneMapPolicy::Never,
    ]
    .into_iter()
    .map(|policy| {
        MenuItem::new(
            output_tone_map_policy_label(policy, localizer),
            app_shell_sequence_settings_draft_changed_action(
                SequenceSettingsDraftUpdatePayload::OutputToneMapPolicy(policy),
            ),
        )
    })
    .collect()
}

fn editing_mode_dropdown_for(
    draft: &AppUiSequenceSettingsDraft,
    localizer: Option<&Localizer>,
) -> Dropdown {
    Dropdown::new(
        editing_mode_label(draft.settings.editing_mode, localizer),
        editing_mode_items(localizer),
    )
    .with_max_visible_items(6)
}

fn resolution_dropdown_for(
    draft: &AppUiSequenceSettingsDraft,
    localizer: Option<&Localizer>,
) -> Dropdown {
    Dropdown::new(
        resolution_label(draft.settings.resolution, localizer),
        resolution_items(localizer),
    )
    .with_max_visible_items(4)
}

fn resolution_width_input_for(
    draft: &AppUiSequenceSettingsDraft,
    localizer: Option<&Localizer>,
) -> NumberInput<i64> {
    NumberInput::new(
        draft.settings.resolution.width as i64,
        SequenceSettings::MIN_WIDTH as i64,
        SequenceSettings::MAX_WIDTH as i64,
    )
    .with_placeholder(sequence_text(localizer, "sequence-width", "宽度"))
    .with_step(1)
    .on_change(|value| {
        app_shell_sequence_settings_draft_changed_action(
            SequenceSettingsDraftUpdatePayload::ResolutionWidth(value as u32),
        )
    })
}

fn resolution_height_input_for(
    draft: &AppUiSequenceSettingsDraft,
    localizer: Option<&Localizer>,
) -> NumberInput<i64> {
    NumberInput::new(
        draft.settings.resolution.height as i64,
        SequenceSettings::MIN_HEIGHT as i64,
        SequenceSettings::MAX_HEIGHT as i64,
    )
    .with_placeholder(sequence_text(localizer, "sequence-height", "高度"))
    .with_step(1)
    .on_change(|value| {
        app_shell_sequence_settings_draft_changed_action(
            SequenceSettingsDraftUpdatePayload::ResolutionHeight(value as u32),
        )
    })
}

fn frame_rate_dropdown_for(draft: &AppUiSequenceSettingsDraft) -> Dropdown {
    Dropdown::new(
        frame_rate_label(draft.settings.frame_rate),
        frame_rate_items(),
    )
    .with_max_visible_items(7)
}

fn start_timecode_input_for(
    draft: &AppUiSequenceSettingsDraft,
    localizer: Option<&Localizer>,
) -> NumberInput<i64> {
    NumberInput::new(
        draft.settings.timeline_display.timecode_start_frame,
        -(24 * 60 * 60 * 240) as i64,
        (24 * 60 * 60 * 240) as i64,
    )
    .with_placeholder(sequence_text(localizer, "sequence-start-frame", "起始帧"))
    .with_step(1)
    .on_change(|value| {
        app_shell_sequence_settings_draft_changed_action(
            SequenceSettingsDraftUpdatePayload::StartTimecodeFrame(value),
        )
    })
}

fn pixel_aspect_ratio_dropdown_for(
    draft: &AppUiSequenceSettingsDraft,
    localizer: Option<&Localizer>,
) -> Dropdown {
    Dropdown::new(
        pixel_aspect_ratio_label(draft.settings.pixel_aspect_ratio, localizer),
        pixel_aspect_ratio_items(localizer),
    )
    .with_max_visible_items(6)
}

fn field_order_dropdown_for(
    draft: &AppUiSequenceSettingsDraft,
    localizer: Option<&Localizer>,
) -> Dropdown {
    Dropdown::new(
        field_order_label(draft.settings.field_order, localizer),
        field_order_items(localizer),
    )
    .with_max_visible_items(3)
}

fn timeline_display_format_dropdown_for(
    draft: &AppUiSequenceSettingsDraft,
    localizer: Option<&Localizer>,
) -> Dropdown {
    Dropdown::new(
        timeline_display_format_label(draft.settings.timeline_display.format, localizer),
        timeline_display_format_items(draft.settings.frame_rate, localizer),
    )
    .with_max_visible_items(5)
}

fn color_space_dropdown_for(draft: &AppUiSequenceSettingsDraft) -> Dropdown {
    maybe_disable_dropdown(
        Dropdown::new(
            working_color_space_label(draft.settings.color.working_color_space),
            working_color_space_items(SequenceSettingsDraftUpdatePayload::WorkingColorSpace),
        )
        .with_max_visible_items(6),
        !draft.can_edit_working_color_space(),
    )
}

fn maybe_disable_dropdown(dropdown: Dropdown, disabled: bool) -> Dropdown {
    if disabled {
        dropdown.disabled()
    } else {
        dropdown
    }
}

fn project_color_engine_label_for(
    draft: &AppUiSequenceSettingsDraft,
    localizer: Option<&Localizer>,
) -> Label {
    let engine = color_engine_label_in_locale(draft.project_color_environment.engine(), localizer);
    let mut args = FluentArgs::new();
    args.set("engine", engine.clone());
    Label::new(localizer.map_or_else(
        || format!("项目色彩引擎：{engine}"),
        |localizer| localizer.format("sequence-project-color-engine", Some(&args)),
    ))
    .muted()
    .with_font_size(LABEL_FONT_SIZE)
    .with_padding(0.0, 0.0)
}

fn output_tone_map_policy_dropdown_for(
    draft: &AppUiSequenceSettingsDraft,
    localizer: Option<&Localizer>,
) -> Dropdown {
    Dropdown::new(
        output_tone_map_policy_label(
            draft.settings.color.program_output.tone_map_policy,
            localizer,
        ),
        output_tone_map_policy_items(localizer),
    )
    .with_max_visible_items(3)
}

fn output_color_space_dropdown_for(draft: &AppUiSequenceSettingsDraft) -> Dropdown {
    Dropdown::new(
        color_space_label(draft.settings.color.program_output.color_space),
        color_space_items(SequenceSettingsDraftUpdatePayload::OutputColorSpace),
    )
    .with_max_visible_items(6)
}

fn color_workflow_dropdown_for(
    draft: &AppUiSequenceSettingsDraft,
    localizer: Option<&Localizer>,
) -> Dropdown {
    Dropdown::new(
        color_workflow_label(draft.settings.color.program_output.workflow, localizer),
        color_workflow_items(localizer),
    )
    .with_max_visible_items(3)
}

fn missing_color_metadata_dropdown_for(
    draft: &AppUiSequenceSettingsDraft,
    localizer: Option<&Localizer>,
) -> Dropdown {
    Dropdown::new(
        missing_color_metadata_policy_label(
            draft.settings.color.input.missing_metadata_policy,
            localizer,
        ),
        missing_color_metadata_items(localizer),
    )
    .with_max_visible_items(3)
}

fn video_range_dropdown_for(
    draft: &AppUiSequenceSettingsDraft,
    localizer: Option<&Localizer>,
) -> Dropdown {
    Dropdown::new(
        video_range_label(draft.settings.delivery.video_range, localizer),
        video_range_items(localizer),
    )
    .with_max_visible_items(2)
}

fn delivery_bit_depth_dropdown_for(draft: &AppUiSequenceSettingsDraft) -> Dropdown {
    Dropdown::new(
        delivery_bit_depth_label(draft.settings.delivery.bit_depth),
        delivery_bit_depth_items(),
    )
    .with_max_visible_items(3)
}

fn audio_sample_rate_dropdown_for(draft: &AppUiSequenceSettingsDraft) -> Dropdown {
    Dropdown::new(
        audio_sample_rate_label(draft.settings.audio_sample_rate),
        audio_sample_rate_items(),
    )
    .with_max_visible_items(5)
}

fn audio_channel_layout_dropdown_for(
    draft: &AppUiSequenceSettingsDraft,
    localizer: Option<&Localizer>,
) -> Dropdown {
    Dropdown::new(
        audio_channel_layout_label(draft.settings.audio_channel_layout, localizer),
        audio_channel_layout_items(localizer),
    )
    .with_max_visible_items(AUDIO_CHANNEL_LAYOUT_OPTIONS.len())
}

fn audio_display_format_dropdown_for(
    draft: &AppUiSequenceSettingsDraft,
    localizer: Option<&Localizer>,
) -> Dropdown {
    Dropdown::new(
        audio_display_format_label(draft.settings.audio_display_format, localizer),
        audio_display_format_items(localizer),
    )
    .with_max_visible_items(2)
}

fn preview_render_format_dropdown_for(draft: &AppUiSequenceSettingsDraft) -> Dropdown {
    Dropdown::new(
        preview_render_format_label(draft.settings.preview.format),
        preview_render_format_items(),
    )
    .with_max_visible_items(4)
}

fn preview_scale_slider_for(draft: &AppUiSequenceSettingsDraft) -> Slider {
    Slider::new(draft.settings.preview.resolution_scale, 0.125, 1.0)
        .with_step(0.125)
        .on_change(|scale| {
            app_shell_sequence_settings_draft_changed_action(
                SequenceSettingsDraftUpdatePayload::PreviewResolutionScale(scale),
            )
        })
}

fn preview_cache_checkbox_for(
    draft: &AppUiSequenceSettingsDraft,
    localizer: Option<&Localizer>,
) -> Checkbox {
    Checkbox::new(
        sequence_text(localizer, "sequence-preview-cache", "预览缓存"),
        draft.settings.preview.cache_enabled,
    )
    .on_change(|enabled| {
        app_shell_sequence_settings_draft_changed_action(
            SequenceSettingsDraftUpdatePayload::PreviewCacheEnabled(enabled),
        )
    })
}

fn auto_tone_map_checkbox_for(
    draft: &AppUiSequenceSettingsDraft,
    localizer: Option<&Localizer>,
) -> Checkbox {
    Checkbox::new(
        sequence_text(localizer, "sequence-auto-tone-map", "自动色调映射媒体"),
        draft.settings.color.input.auto_tone_map_media,
    )
    .on_change(|enabled| {
        app_shell_sequence_settings_draft_changed_action(
            SequenceSettingsDraftUpdatePayload::AutoToneMapMedia(enabled),
        )
    })
}

fn static_hdr_metadata_policy_checkbox_for(
    draft: &AppUiSequenceSettingsDraft,
    localizer: Option<&Localizer>,
) -> Checkbox {
    Checkbox::new(
        sequence_text(localizer, "sequence-static-hdr", "写入静态 HDR 元数据"),
        draft.settings.delivery.static_hdr_metadata_policy.writes_authored_metadata(),
    )
    .on_change(|enabled| {
        app_shell_sequence_settings_draft_changed_action(
            SequenceSettingsDraftUpdatePayload::WriteStaticHdrMetadata(enabled),
        )
    })
}

const CARD_MIN_WIDTH: f32 = 420.0;
const CARD_WIDTH: f32 = 680.0;
const CARD_MIN_HEIGHT: f32 = 500.0;
const CARD_HEIGHT: f32 = 660.0;
const CONTENT_PADDING: f32 = 20.0;
const FIELD_HEIGHT: f32 = 34.0;
const DROPDOWN_HEIGHT: f32 = 32.0;
const ROW_GAP: f32 = 12.0;
const TAB_Y: f32 = 62.0;
const TAB_BUTTON_WIDTH: f32 = 88.0;
const TAB_BUTTON_HEIGHT: f32 = 32.0;
const NAME_Y: f32 = 138.0;
const FORMAT_LABEL_BASELINE_Y: f32 = 182.0;
const FORMAT_ROW_1_Y: f32 = 204.0;
const FORMAT_ROW_2_Y: f32 = 264.0;
const FORMAT_ROW_3_Y: f32 = 312.0;
const FORMAT_ROW_4_Y: f32 = 360.0;
const PREVIEW_LABEL_BASELINE_Y: f32 = 116.0;
const PREVIEW_ROW_Y: f32 = 142.0;
const PREVIEW_SCALE_LABEL_Y: f32 = 188.0;
const PREVIEW_SCALE_ROW_Y: f32 = 210.0;
const BUTTON_WIDTH: f32 = 88.0;
const BUTTON_HEIGHT: f32 = 32.0;
const BUTTON_GAP: f32 = 8.0;
const BUTTON_BOTTOM_INSET: f32 = 20.0;
const TITLE_FONT_SIZE: f32 = 18.0;
const LABEL_FONT_SIZE: f32 = 12.0;
const TITLE_BASELINE_Y: f32 = 0.0;
const DESCRIPTION_BASELINE_Y: f32 = 28.0;
const NAME_LABEL_BASELINE_Y: f32 = 112.0;

/// Sequence settings modal for the app UI product shell.
pub struct SequenceSettingsDialog {
    id: WidgetId,
    draft: AppUiSequenceSettingsDraft,
    localizer: Option<Localizer>,
    active_tab: SequenceSettingsTabPayload,
    surface: DialogSurface,
    bounds: Rect,
    card: Rect,
    title_label: Label,
    description_label: Label,
    tab_buttons: Vec<Button>,
    name_label: Label,
    format_label: Label,
    frame_size_label: Label,
    start_timecode_label: Label,
    audio_label: Label,
    preview_label: Label,
    color_label: Label,
    preview_scale_label: Label,
    name_input: TextInput,
    editing_mode_dropdown: Dropdown,
    resolution_dropdown: Dropdown,
    resolution_width_input: NumberInput<i64>,
    resolution_height_input: NumberInput<i64>,
    frame_rate_dropdown: Dropdown,
    pixel_aspect_ratio_dropdown: Dropdown,
    field_order_dropdown: Dropdown,
    timeline_display_format_dropdown: Dropdown,
    start_timecode_input: NumberInput<i64>,
    color_space_dropdown: Dropdown,
    output_color_space_dropdown: Dropdown,
    project_color_engine_label: Label,
    output_tone_map_policy_dropdown: Dropdown,
    color_workflow_dropdown: Dropdown,
    missing_color_metadata_dropdown: Dropdown,
    video_range_dropdown: Dropdown,
    delivery_bit_depth_dropdown: Dropdown,
    auto_tone_map_checkbox: Checkbox,
    static_hdr_metadata_policy_checkbox: Checkbox,
    audio_sample_rate_dropdown: Dropdown,
    audio_channel_layout_dropdown: Dropdown,
    audio_display_format_dropdown: Dropdown,
    preview_render_format_dropdown: Dropdown,
    preview_scale_slider: Slider,
    preview_cache_checkbox: Checkbox,
    lighting: SceneLightEditor,
    camera: CameraEditor,
    error_label: Label,
    cancel_button: Button,
    apply_button: Button,
}

impl SequenceSettingsDialog {
    /// Build the sequence settings dialog from an explicit draft.
    pub fn new(draft: AppUiSequenceSettingsDraft) -> Self {
        Self::with_locale(draft, AppUiLocale::ZhCn)
    }

    /// Build a sequence-settings dialog in the selected machine-local language.
    pub fn with_locale(draft: AppUiSequenceSettingsDraft, locale: AppUiLocale) -> Self {
        let localizer = Localizer::new(locale).ok();
        let text = |id, fallback| sequence_text(localizer.as_ref(), id, fallback);
        let title_label = Label::new(text("sequence-settings-title", "序列设置"))
            .popover_foreground()
            .with_font_size(TITLE_FONT_SIZE)
            .with_padding(0.0, 0.0);
        let description_label = Label::new(text(
            "sequence-settings-description",
            "调整活动序列的格式、色彩、预览、灯光和相机。",
        ))
        .muted()
        .with_font_size(LABEL_FONT_SIZE)
        .with_padding(0.0, 0.0)
        .wrapped();
        let tab_buttons = SequenceSettingsTabPayload::ALL
            .into_iter()
            .map(|tab| {
                Button::new(tab.label(localizer.as_ref()))
                    .minimal()
                    .active(tab == SequenceSettingsTabPayload::Format)
                    .on_click(app_shell_sequence_settings_tab_changed_action(tab))
            })
            .collect();
        let name_label = Label::new(text("sequence-name", "名称"))
            .muted()
            .with_font_size(LABEL_FONT_SIZE)
            .with_padding(0.0, 0.0);
        let format_label = Label::new(text("sequence-format", "格式"))
            .muted()
            .with_font_size(LABEL_FONT_SIZE)
            .with_padding(0.0, 0.0);
        let frame_size_label = Label::new(text("sequence-custom-frame-size", "自定义画面尺寸"))
            .muted()
            .with_font_size(LABEL_FONT_SIZE)
            .with_padding(0.0, 0.0);
        let start_timecode_label =
            Label::new(text("sequence-timecode-start", "时间码起点（实际帧）"))
                .muted()
                .with_font_size(LABEL_FONT_SIZE)
                .with_padding(0.0, 0.0);
        let audio_label = Label::new(text("sequence-audio", "音频"))
            .muted()
            .with_font_size(LABEL_FONT_SIZE)
            .with_padding(0.0, 0.0);
        let preview_label = Label::new(text("sequence-preview", "预览"))
            .muted()
            .with_font_size(LABEL_FONT_SIZE)
            .with_padding(0.0, 0.0);
        let color_label = Label::new(text("sequence-color-management", "色彩管理"))
            .muted()
            .with_font_size(LABEL_FONT_SIZE)
            .with_padding(0.0, 0.0);
        let preview_scale_label = Label::new(preview_scale_description(
            draft.settings.preview.resolution_scale,
            localizer.as_ref(),
        ))
        .muted()
        .with_font_size(LABEL_FONT_SIZE)
        .with_padding(0.0, 0.0);
        let name_input = TextInput::new(text("sequence-name-placeholder", "序列名称"))
            .with_text(&draft.name)
            .on_change(|name| {
                app_shell_sequence_settings_draft_changed_action(
                    SequenceSettingsDraftUpdatePayload::Name(name.into()),
                )
            });
        let editing_mode_dropdown = editing_mode_dropdown_for(&draft, localizer.as_ref());
        let resolution_dropdown = resolution_dropdown_for(&draft, localizer.as_ref());
        let resolution_width_input = resolution_width_input_for(&draft, localizer.as_ref());
        let resolution_height_input = resolution_height_input_for(&draft, localizer.as_ref());
        let frame_rate_dropdown = frame_rate_dropdown_for(&draft);
        let pixel_aspect_ratio_dropdown =
            pixel_aspect_ratio_dropdown_for(&draft, localizer.as_ref());
        let field_order_dropdown = field_order_dropdown_for(&draft, localizer.as_ref());
        let timeline_display_format_dropdown =
            timeline_display_format_dropdown_for(&draft, localizer.as_ref());
        let start_timecode_input = start_timecode_input_for(&draft, localizer.as_ref());
        let color_space_dropdown = color_space_dropdown_for(&draft);
        let output_color_space_dropdown = output_color_space_dropdown_for(&draft);
        let project_color_engine_label = project_color_engine_label_for(&draft, localizer.as_ref());
        let output_tone_map_policy_dropdown =
            output_tone_map_policy_dropdown_for(&draft, localizer.as_ref());
        let color_workflow_dropdown = color_workflow_dropdown_for(&draft, localizer.as_ref());
        let missing_color_metadata_dropdown =
            missing_color_metadata_dropdown_for(&draft, localizer.as_ref());
        let video_range_dropdown = video_range_dropdown_for(&draft, localizer.as_ref());
        let delivery_bit_depth_dropdown = delivery_bit_depth_dropdown_for(&draft);
        let auto_tone_map_checkbox = auto_tone_map_checkbox_for(&draft, localizer.as_ref());
        let static_hdr_metadata_policy_checkbox =
            static_hdr_metadata_policy_checkbox_for(&draft, localizer.as_ref());
        let audio_sample_rate_dropdown = audio_sample_rate_dropdown_for(&draft);
        let audio_channel_layout_dropdown =
            audio_channel_layout_dropdown_for(&draft, localizer.as_ref());
        let audio_display_format_dropdown =
            audio_display_format_dropdown_for(&draft, localizer.as_ref());
        let preview_render_format_dropdown = preview_render_format_dropdown_for(&draft);
        let preview_scale_slider = preview_scale_slider_for(&draft);
        let preview_cache_checkbox = preview_cache_checkbox_for(&draft, localizer.as_ref());
        let lighting = SceneLightEditor::new(&draft, localizer.as_ref());
        let camera = CameraEditor::new(&draft.camera, localizer.as_ref());
        let cancel_text = text("sequence-cancel", "取消");
        let apply_text = text("sequence-apply", "应用");
        Self {
            id: WidgetId::new(),
            draft,
            localizer,
            active_tab: SequenceSettingsTabPayload::Format,
            surface: DialogSurface::new(
                Size::new(CARD_MIN_WIDTH, CARD_MIN_HEIGHT),
                Size::new(CARD_WIDTH, CARD_HEIGHT),
            )
            .with_content_padding(CONTENT_PADDING),
            bounds: Rect::ZERO,
            card: Rect::ZERO,
            title_label,
            description_label,
            tab_buttons,
            name_label,
            format_label,
            frame_size_label,
            start_timecode_label,
            audio_label,
            preview_label,
            color_label,
            preview_scale_label,
            name_input,
            editing_mode_dropdown,
            resolution_dropdown,
            resolution_width_input,
            resolution_height_input,
            frame_rate_dropdown,
            pixel_aspect_ratio_dropdown,
            field_order_dropdown,
            timeline_display_format_dropdown,
            start_timecode_input,
            color_space_dropdown,
            output_color_space_dropdown,
            project_color_engine_label,
            output_tone_map_policy_dropdown,
            color_workflow_dropdown,
            missing_color_metadata_dropdown,
            video_range_dropdown,
            delivery_bit_depth_dropdown,
            auto_tone_map_checkbox,
            static_hdr_metadata_policy_checkbox,
            audio_sample_rate_dropdown,
            audio_channel_layout_dropdown,
            audio_display_format_dropdown,
            preview_render_format_dropdown,
            preview_scale_slider,
            preview_cache_checkbox,
            lighting,
            camera,
            error_label: Label::new("")
                .with_semantic_color(LabelColor::Destructive)
                .with_font_size(LABEL_FONT_SIZE)
                .with_padding(0.0, 0.0)
                .wrapped(),
            cancel_button: Button::new(cancel_text)
                .secondary()
                .on_click(app_shell_close_modal_action()),
            apply_button: AppIcon::Save
                .text_button_or_label(&apply_text)
                .primary()
                .on_click(app_shell_confirm_sequence_settings_action()),
        }
    }

    /// Apply one shell-local update and rebuild controls whose labels changed.
    pub fn apply_update(&mut self, update: SequenceSettingsDraftUpdatePayload) {
        if let SequenceSettingsDraftUpdatePayload::SceneCamera(edit) = update {
            use crate::app::ui_actions::SceneCameraDraftEdit;
            self.draft.camera.edit(edit);
            self.error_label.set_text(String::new());
            if matches!(
                edit,
                SceneCameraDraftEdit::ToggleKey | SceneCameraDraftEdit::Reset
            ) {
                self.camera = CameraEditor::new(&self.draft.camera, self.localizer.as_ref());
                if self.bounds.width > 0. && self.bounds.height > 0. {
                    self.layout(self.bounds);
                }
            }
            return;
        }
        if let SequenceSettingsDraftUpdatePayload::SceneLight(edit) = update {
            let rename = matches!(edit, SceneLightDraftEdit::Name(..));
            let rebuild = matches!(
                edit,
                SceneLightDraftEdit::Select(_)
                    | SceneLightDraftEdit::Add { .. }
                    | SceneLightDraftEdit::Remove(_)
                    | SceneLightDraftEdit::Falloff(..)
            );
            self.draft.edit_scene_light(edit);
            self.error_label.set_text(String::new());
            if rebuild {
                self.lighting = SceneLightEditor::new(&self.draft, self.localizer.as_ref());
                if self.bounds.width > 0.0 && self.bounds.height > 0.0 {
                    self.layout(self.bounds);
                }
            } else if rename {
                self.lighting.update_selected_name(&self.draft, self.localizer.as_ref());
            }
            return;
        }
        let rebuild_controls = !matches!(update, SequenceSettingsDraftUpdatePayload::Name(_));
        self.draft.apply_update(update);
        self.error_label.set_text(String::new());
        if rebuild_controls {
            self.editing_mode_dropdown =
                editing_mode_dropdown_for(&self.draft, self.localizer.as_ref());
            self.resolution_dropdown =
                resolution_dropdown_for(&self.draft, self.localizer.as_ref());
            self.resolution_width_input =
                resolution_width_input_for(&self.draft, self.localizer.as_ref());
            self.resolution_height_input =
                resolution_height_input_for(&self.draft, self.localizer.as_ref());
            self.frame_rate_dropdown = frame_rate_dropdown_for(&self.draft);
            self.pixel_aspect_ratio_dropdown =
                pixel_aspect_ratio_dropdown_for(&self.draft, self.localizer.as_ref());
            self.field_order_dropdown =
                field_order_dropdown_for(&self.draft, self.localizer.as_ref());
            self.timeline_display_format_dropdown =
                timeline_display_format_dropdown_for(&self.draft, self.localizer.as_ref());
            self.start_timecode_input =
                start_timecode_input_for(&self.draft, self.localizer.as_ref());
            self.color_space_dropdown = color_space_dropdown_for(&self.draft);
            self.output_color_space_dropdown = output_color_space_dropdown_for(&self.draft);
            self.project_color_engine_label =
                project_color_engine_label_for(&self.draft, self.localizer.as_ref());
            self.output_tone_map_policy_dropdown =
                output_tone_map_policy_dropdown_for(&self.draft, self.localizer.as_ref());
            self.color_workflow_dropdown =
                color_workflow_dropdown_for(&self.draft, self.localizer.as_ref());
            self.missing_color_metadata_dropdown =
                missing_color_metadata_dropdown_for(&self.draft, self.localizer.as_ref());
            self.video_range_dropdown =
                video_range_dropdown_for(&self.draft, self.localizer.as_ref());
            self.delivery_bit_depth_dropdown = delivery_bit_depth_dropdown_for(&self.draft);
            self.auto_tone_map_checkbox =
                auto_tone_map_checkbox_for(&self.draft, self.localizer.as_ref());
            self.static_hdr_metadata_policy_checkbox =
                static_hdr_metadata_policy_checkbox_for(&self.draft, self.localizer.as_ref());
            self.audio_sample_rate_dropdown = audio_sample_rate_dropdown_for(&self.draft);
            self.audio_channel_layout_dropdown =
                audio_channel_layout_dropdown_for(&self.draft, self.localizer.as_ref());
            self.audio_display_format_dropdown =
                audio_display_format_dropdown_for(&self.draft, self.localizer.as_ref());
            self.preview_render_format_dropdown = preview_render_format_dropdown_for(&self.draft);
            self.preview_scale_slider = preview_scale_slider_for(&self.draft);
            self.preview_scale_label = Label::new(preview_scale_description(
                self.draft.settings.preview.resolution_scale,
                self.localizer.as_ref(),
            ))
            .muted()
            .with_font_size(LABEL_FONT_SIZE)
            .with_padding(0.0, 0.0);
            self.preview_cache_checkbox =
                preview_cache_checkbox_for(&self.draft, self.localizer.as_ref());
            self.lighting = SceneLightEditor::new(&self.draft, self.localizer.as_ref());
            if self.bounds.width > 0.0 && self.bounds.height > 0.0 {
                self.layout(self.bounds);
            }
        }
    }

    /// Select the visible settings section.
    pub fn set_active_tab(&mut self, tab: SequenceSettingsTabPayload) {
        self.active_tab = tab;
        for (button, page) in self.tab_buttons.iter_mut().zip(SequenceSettingsTabPayload::ALL) {
            button.set_active(tab == page);
        }
        if self.bounds.width > 0.0 && self.bounds.height > 0.0 {
            self.layout(self.bounds);
        }
    }

    // Inactive tab controls must not capture clicks or remain in the Tab order.
    fn child_visible(&self, index: usize) -> bool {
        match index {
            5..=9 | 13..=22 | 32..=34 => self.active_tab == SequenceSettingsTabPayload::Format,
            10 | 12 | 35..=37 => self.active_tab == SequenceSettingsTabPayload::Preview,
            11 | 23..=31 | 40 => self.active_tab == SequenceSettingsTabPayload::Color,
            _ => true,
        }
    }

    /// Current shell-local draft.
    pub fn draft(&self) -> &AppUiSequenceSettingsDraft {
        &self.draft
    }

    /// Show a failed validation while retaining the uncommitted draft.
    pub fn set_validation_error(&mut self, error: &mondrian_core::MondrianError) {
        let message = match error {
            mondrian_core::MondrianError::WorkflowStepFailed { step_id, .. }
                if step_id == "sequence_settings_draft_validate" =>
            {
                sequence_text(
                    self.localizer.as_ref(),
                    "sequence-name-required",
                    "序列名称不能为空",
                )
            }
            _ => error.to_string(),
        };
        self.error_label.set_text(message);
    }

    #[cfg(test)]
    pub fn error_text(&self) -> &str {
        self.error_label.text()
    }
}

impl Widget for SequenceSettingsDialog {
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
            content.y + TITLE_BASELINE_Y,
            content.width,
            LABEL_FONT_SIZE * 2.0,
        ));
        self.description_label.layout(Rect::new(
            content.x,
            content.y + DESCRIPTION_BASELINE_Y,
            content.width,
            LABEL_FONT_SIZE * 3.0,
        ));
        let tabs = self.tab_buttons.len() as f32;
        let tab_width =
            ((content.width - (tabs - 1.) * ROW_GAP) / tabs).clamp(0., TAB_BUTTON_WIDTH);
        for (index, button) in self.tab_buttons.iter_mut().enumerate() {
            button.layout(Rect::new(
                content.x + index as f32 * (tab_width + ROW_GAP),
                content.y + TAB_Y,
                tab_width,
                TAB_BUTTON_HEIGHT,
            ));
        }

        let half = (content.width - ROW_GAP) * 0.5;
        let right_x = content.x + half + ROW_GAP;
        // Keep the primary controls full height and compress the space between
        // groups first. The bottom line is reserved for validation feedback.
        let tight = ((586.0 - self.card.height) / 76.0).clamp(0.0, 1.0);
        let field_y = |y: f32| content.y + y - (y - TAB_Y - TAB_BUTTON_HEIGHT) * tight * 0.14;
        match self.active_tab {
            SequenceSettingsTabPayload::Format => {
                for (label, input, x) in [
                    (
                        &mut self.name_label,
                        &mut self.name_input as &mut dyn Widget,
                        content.x,
                    ),
                    (
                        &mut self.start_timecode_label,
                        &mut self.start_timecode_input as &mut dyn Widget,
                        right_x,
                    ),
                ] {
                    label.layout(Rect::new(
                        x,
                        field_y(NAME_LABEL_BASELINE_Y),
                        half,
                        LABEL_FONT_SIZE * 1.5,
                    ));
                    input.layout(Rect::new(x, field_y(NAME_Y), half, FIELD_HEIGHT));
                }
                self.format_label.layout(Rect::new(
                    content.x,
                    field_y(FORMAT_LABEL_BASELINE_Y),
                    content.width,
                    LABEL_FONT_SIZE * 1.5,
                ));
                self.editing_mode_dropdown.layout(Rect::new(
                    content.x,
                    field_y(FORMAT_ROW_1_Y),
                    half,
                    DROPDOWN_HEIGHT,
                ));
                self.resolution_dropdown.layout(Rect::new(
                    right_x,
                    field_y(FORMAT_ROW_1_Y),
                    half,
                    DROPDOWN_HEIGHT,
                ));
                self.frame_size_label.layout(Rect::new(
                    content.x,
                    field_y(FORMAT_ROW_2_Y) - 21.0,
                    content.width,
                    LABEL_FONT_SIZE * 1.5,
                ));
                let dimension_width = half
                    .min(self.resolution_width_input.max_layout_width())
                    .min(self.resolution_height_input.max_layout_width());
                for (index, field) in [
                    &mut self.resolution_width_input,
                    &mut self.resolution_height_input,
                ]
                .into_iter()
                .enumerate()
                {
                    field.layout(Rect::new(
                        content.x + index as f32 * (dimension_width + ROW_GAP),
                        field_y(FORMAT_ROW_2_Y),
                        dimension_width,
                        FIELD_HEIGHT,
                    ));
                }
                self.frame_rate_dropdown.layout(Rect::new(
                    content.x,
                    field_y(FORMAT_ROW_3_Y),
                    half,
                    DROPDOWN_HEIGHT,
                ));
                self.pixel_aspect_ratio_dropdown.layout(Rect::new(
                    right_x,
                    field_y(FORMAT_ROW_3_Y),
                    half,
                    DROPDOWN_HEIGHT,
                ));
                self.field_order_dropdown.layout(Rect::new(
                    content.x,
                    field_y(FORMAT_ROW_4_Y),
                    half,
                    DROPDOWN_HEIGHT,
                ));
                self.timeline_display_format_dropdown.layout(Rect::new(
                    right_x,
                    field_y(FORMAT_ROW_4_Y),
                    half,
                    DROPDOWN_HEIGHT,
                ));
                self.audio_label.layout(Rect::new(
                    content.x,
                    field_y(410.0),
                    content.width,
                    LABEL_FONT_SIZE * 1.5,
                ));
                let third = (content.width - 2.0 * ROW_GAP) / 3.0;
                for (index, dropdown) in [
                    &mut self.audio_sample_rate_dropdown,
                    &mut self.audio_channel_layout_dropdown,
                    &mut self.audio_display_format_dropdown,
                ]
                .into_iter()
                .enumerate()
                {
                    dropdown.layout(Rect::new(
                        content.x + index as f32 * (third + ROW_GAP),
                        field_y(436.0),
                        third,
                        DROPDOWN_HEIGHT,
                    ));
                }
            }
            SequenceSettingsTabPayload::Color => {
                self.color_label.layout(Rect::new(
                    content.x,
                    field_y(NAME_LABEL_BASELINE_Y),
                    content.width,
                    LABEL_FONT_SIZE * 1.5,
                ));
                let mut row_y = field_y(NAME_Y);
                self.project_color_engine_label.layout(Rect::new(
                    content.x,
                    row_y,
                    half,
                    DROPDOWN_HEIGHT,
                ));
                self.output_tone_map_policy_dropdown.layout(Rect::new(
                    right_x,
                    row_y,
                    half,
                    DROPDOWN_HEIGHT,
                ));
                row_y += 48.0;
                self.color_space_dropdown.layout(Rect::new(
                    content.x,
                    row_y,
                    half,
                    DROPDOWN_HEIGHT,
                ));
                self.output_color_space_dropdown.layout(Rect::new(
                    right_x,
                    row_y,
                    half,
                    DROPDOWN_HEIGHT,
                ));
                row_y += 48.0;
                self.color_workflow_dropdown.layout(Rect::new(
                    content.x,
                    row_y,
                    half,
                    DROPDOWN_HEIGHT,
                ));
                self.missing_color_metadata_dropdown.layout(Rect::new(
                    right_x,
                    row_y,
                    half,
                    DROPDOWN_HEIGHT,
                ));
                row_y += 48.0;
                self.video_range_dropdown.layout(Rect::new(
                    content.x,
                    row_y,
                    half,
                    DROPDOWN_HEIGHT,
                ));
                row_y += 48.0;
                self.delivery_bit_depth_dropdown.layout(Rect::new(
                    content.x,
                    row_y,
                    half,
                    DROPDOWN_HEIGHT,
                ));
                self.auto_tone_map_checkbox.layout(Rect::new(
                    right_x,
                    row_y,
                    half,
                    DROPDOWN_HEIGHT,
                ));
                row_y += 48.0;
                self.static_hdr_metadata_policy_checkbox.layout(Rect::new(
                    content.x,
                    row_y,
                    half,
                    DROPDOWN_HEIGHT,
                ));
            }
            SequenceSettingsTabPayload::Preview => {
                self.preview_label.layout(Rect::new(
                    content.x,
                    content.y + PREVIEW_LABEL_BASELINE_Y,
                    content.width,
                    LABEL_FONT_SIZE * 1.5,
                ));
                self.preview_render_format_dropdown.layout(Rect::new(
                    content.x,
                    content.y + PREVIEW_ROW_Y,
                    half,
                    DROPDOWN_HEIGHT,
                ));
                self.preview_cache_checkbox.layout(Rect::new(
                    right_x,
                    content.y + PREVIEW_ROW_Y,
                    half,
                    DROPDOWN_HEIGHT,
                ));
                self.preview_scale_label.layout(Rect::new(
                    content.x,
                    content.y + PREVIEW_SCALE_LABEL_Y,
                    content.width,
                    LABEL_FONT_SIZE * 1.5,
                ));
                self.preview_scale_slider.layout(Rect::new(
                    content.x,
                    content.y + PREVIEW_SCALE_ROW_Y,
                    content.width,
                    DROPDOWN_HEIGHT,
                ));
            }
            SequenceSettingsTabPayload::Camera => self.camera.layout(Rect::new(
                content.x,
                content.y + 122.,
                content.width,
                (content.height - 210.).max(0.),
            )),
            SequenceSettingsTabPayload::Lighting => self.lighting.layout(Rect::new(
                content.x,
                content.y + 122.0,
                content.width,
                (content.height - 210.0).max(0.0),
            )),
        }

        let button_y = self.card.y + self.card.height - BUTTON_BOTTOM_INSET - BUTTON_HEIGHT;
        let error_rect = if self.card.height < 590.0 {
            Rect::new(
                content.x,
                button_y,
                (content.width - 2.0 * (BUTTON_WIDTH + BUTTON_GAP)).max(0.0),
                BUTTON_HEIGHT,
            )
        } else {
            Rect::new(content.x, button_y - 42.0, content.width, 36.0)
        };
        self.error_label.layout(error_rect);
        self.cancel_button.layout(Rect::new(
            self.card.x + self.card.width - CONTENT_PADDING - BUTTON_WIDTH * 2.0 - BUTTON_GAP,
            button_y,
            BUTTON_WIDTH,
            BUTTON_HEIGHT,
        ));
        self.apply_button.layout(Rect::new(
            self.card.x + self.card.width - CONTENT_PADDING - BUTTON_WIDTH,
            button_y,
            BUTTON_WIDTH,
            BUTTON_HEIGHT,
        ));
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if matches!(event, UiEvent::MouseUp { position, .. } if self.apply_button.hit_test(*position))
        {
            self.commit_pending_input(ctx);
        }
        match event {
            UiEvent::KeyDown { key: KeyCode::Escape, .. } => {
                (ctx.dispatch)(app_shell_close_modal_action());
                return EventResult::Handled;
            }
            UiEvent::KeyDown { key: KeyCode::Enter, .. } => {
                self.commit_pending_input(ctx);
                (ctx.dispatch)(app_shell_confirm_sequence_settings_action());
                return EventResult::Handled;
            }
            UiEvent::MouseDown { position, .. }
                if self.surface.is_outside_card(self.card, *position) =>
            {
                return EventResult::Handled;
            }
            _ => {}
        }

        if self.apply_button.event(event, ctx) == EventResult::Handled {
            return EventResult::Handled;
        }
        if self.cancel_button.event(event, ctx) == EventResult::Handled {
            return EventResult::Handled;
        }
        for button in &mut self.tab_buttons {
            if button.event(event, ctx) == EventResult::Handled {
                return EventResult::Handled;
            }
        }
        match self.active_tab {
            SequenceSettingsTabPayload::Format => {
                if self.name_input.event(event, ctx) == EventResult::Handled
                    || self.editing_mode_dropdown.event(event, ctx) == EventResult::Handled
                    || self.resolution_dropdown.event(event, ctx) == EventResult::Handled
                    || self.resolution_width_input.event(event, ctx) == EventResult::Handled
                    || self.resolution_height_input.event(event, ctx) == EventResult::Handled
                    || self.frame_rate_dropdown.event(event, ctx) == EventResult::Handled
                    || self.pixel_aspect_ratio_dropdown.event(event, ctx) == EventResult::Handled
                    || self.field_order_dropdown.event(event, ctx) == EventResult::Handled
                    || self.timeline_display_format_dropdown.event(event, ctx)
                        == EventResult::Handled
                    || self.start_timecode_input.event(event, ctx) == EventResult::Handled
                    || self.audio_sample_rate_dropdown.event(event, ctx) == EventResult::Handled
                    || self.audio_channel_layout_dropdown.event(event, ctx) == EventResult::Handled
                    || self.audio_display_format_dropdown.event(event, ctx) == EventResult::Handled
                {
                    return EventResult::Handled;
                }
            }
            SequenceSettingsTabPayload::Color => {
                if self.output_tone_map_policy_dropdown.event(event, ctx) == EventResult::Handled
                    || self.color_space_dropdown.event(event, ctx) == EventResult::Handled
                    || self.output_color_space_dropdown.event(event, ctx) == EventResult::Handled
                    || self.color_workflow_dropdown.event(event, ctx) == EventResult::Handled
                    || self.missing_color_metadata_dropdown.event(event, ctx)
                        == EventResult::Handled
                    || self.video_range_dropdown.event(event, ctx) == EventResult::Handled
                    || self.delivery_bit_depth_dropdown.event(event, ctx) == EventResult::Handled
                    || self.auto_tone_map_checkbox.event(event, ctx) == EventResult::Handled
                    || self.static_hdr_metadata_policy_checkbox.event(event, ctx)
                        == EventResult::Handled
                {
                    return EventResult::Handled;
                }
            }
            SequenceSettingsTabPayload::Preview => {
                if self.preview_render_format_dropdown.event(event, ctx) == EventResult::Handled
                    || self.preview_scale_slider.event(event, ctx) == EventResult::Handled
                    || self.preview_cache_checkbox.event(event, ctx) == EventResult::Handled
                {
                    return EventResult::Handled;
                }
            }
            SequenceSettingsTabPayload::Lighting => return self.lighting.event(event, ctx),
            SequenceSettingsTabPayload::Camera => return self.camera.event(event, ctx),
        }
        EventResult::Ignored
    }

    fn paint(&self, ctx: &mut PaintContext) {
        self.surface.paint(self.bounds, self.card, ctx);
        self.surface.paint_action_divider(
            self.card,
            self.card.y + self.card.height - BUTTON_BOTTOM_INSET - BUTTON_HEIGHT,
            ctx,
        );
        self.title_label.paint(ctx);
        self.description_label.paint(ctx);
        for button in &self.tab_buttons {
            button.paint(ctx);
        }
        match self.active_tab {
            SequenceSettingsTabPayload::Format => {
                self.name_label.paint(ctx);
                self.name_input.paint(ctx);
                self.format_label.paint(ctx);
                self.editing_mode_dropdown.paint(ctx);
                self.resolution_dropdown.paint(ctx);
                self.frame_size_label.paint(ctx);
                self.resolution_width_input.paint(ctx);
                self.resolution_height_input.paint(ctx);
                self.frame_rate_dropdown.paint(ctx);
                self.pixel_aspect_ratio_dropdown.paint(ctx);
                self.field_order_dropdown.paint(ctx);
                self.timeline_display_format_dropdown.paint(ctx);
                self.start_timecode_label.paint(ctx);
                self.start_timecode_input.paint(ctx);
                self.audio_label.paint(ctx);
                self.audio_sample_rate_dropdown.paint(ctx);
                self.audio_channel_layout_dropdown.paint(ctx);
                self.audio_display_format_dropdown.paint(ctx);
            }
            SequenceSettingsTabPayload::Color => {
                self.color_label.paint(ctx);
                self.project_color_engine_label.paint(ctx);
                self.output_tone_map_policy_dropdown.paint(ctx);
                self.color_space_dropdown.paint(ctx);
                self.output_color_space_dropdown.paint(ctx);
                self.color_workflow_dropdown.paint(ctx);
                self.missing_color_metadata_dropdown.paint(ctx);
                self.video_range_dropdown.paint(ctx);
                self.delivery_bit_depth_dropdown.paint(ctx);
                self.auto_tone_map_checkbox.paint(ctx);
                self.static_hdr_metadata_policy_checkbox.paint(ctx);
            }
            SequenceSettingsTabPayload::Preview => {
                self.preview_label.paint(ctx);
                self.preview_render_format_dropdown.paint(ctx);
                self.preview_cache_checkbox.paint(ctx);
                self.preview_scale_label.paint(ctx);
                self.preview_scale_slider.paint(ctx);
            }
            SequenceSettingsTabPayload::Lighting => self.lighting.paint(ctx),
            SequenceSettingsTabPayload::Camera => self.camera.paint(ctx),
        }
        self.error_label.paint(ctx);
        self.cancel_button.paint(ctx);
        self.apply_button.paint(ctx);
    }

    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }

    fn child_count(&self) -> usize {
        46
    }

    fn child(&self, index: usize) -> Option<&dyn Widget> {
        if !self.child_visible(index) {
            return None;
        }
        match index {
            0 => Some(&self.title_label),
            1 => Some(&self.description_label),
            2..=4 => self.tab_buttons.get(index - 2).map(|button| button as &dyn Widget),
            5 => Some(&self.name_label),
            6 => Some(&self.format_label),
            7 => Some(&self.frame_size_label),
            8 => Some(&self.start_timecode_label),
            9 => Some(&self.audio_label),
            10 => Some(&self.preview_label),
            11 => Some(&self.color_label),
            12 => Some(&self.preview_scale_label),
            13 => Some(&self.name_input),
            14 => Some(&self.editing_mode_dropdown),
            15 => Some(&self.resolution_dropdown),
            16 => Some(&self.resolution_width_input),
            17 => Some(&self.resolution_height_input),
            18 => Some(&self.frame_rate_dropdown),
            19 => Some(&self.pixel_aspect_ratio_dropdown),
            20 => Some(&self.field_order_dropdown),
            21 => Some(&self.timeline_display_format_dropdown),
            22 => Some(&self.start_timecode_input),
            23 => Some(&self.color_space_dropdown),
            24 => Some(&self.output_color_space_dropdown),
            25 => Some(&self.project_color_engine_label),
            26 => Some(&self.color_workflow_dropdown),
            27 => Some(&self.missing_color_metadata_dropdown),
            28 => Some(&self.video_range_dropdown),
            29 => Some(&self.delivery_bit_depth_dropdown),
            30 => Some(&self.auto_tone_map_checkbox),
            31 => Some(&self.static_hdr_metadata_policy_checkbox),
            32 => Some(&self.audio_sample_rate_dropdown),
            33 => Some(&self.audio_channel_layout_dropdown),
            34 => Some(&self.audio_display_format_dropdown),
            35 => Some(&self.preview_render_format_dropdown),
            36 => Some(&self.preview_cache_checkbox),
            37 => Some(&self.preview_scale_slider),
            38 => Some(&self.cancel_button),
            39 => Some(&self.apply_button),
            40 => Some(&self.output_tone_map_policy_dropdown),
            41 => Some(&self.error_label),
            42 => self.tab_buttons.get(3).map(|button| button as &dyn Widget),
            44 => self.tab_buttons.get(4).map(|button| button as &dyn Widget),
            45 if self.active_tab == SequenceSettingsTabPayload::Camera => Some(&self.camera),
            43 if self.active_tab == SequenceSettingsTabPayload::Lighting => Some(&self.lighting),
            _ => None,
        }
    }

    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        if !self.child_visible(index) {
            return None;
        }
        match index {
            0 => Some(&mut self.title_label),
            1 => Some(&mut self.description_label),
            2..=4 => self.tab_buttons.get_mut(index - 2).map(|button| button as &mut dyn Widget),
            5 => Some(&mut self.name_label),
            6 => Some(&mut self.format_label),
            7 => Some(&mut self.frame_size_label),
            8 => Some(&mut self.start_timecode_label),
            9 => Some(&mut self.audio_label),
            10 => Some(&mut self.preview_label),
            11 => Some(&mut self.color_label),
            12 => Some(&mut self.preview_scale_label),
            13 => Some(&mut self.name_input),
            14 => Some(&mut self.editing_mode_dropdown),
            15 => Some(&mut self.resolution_dropdown),
            16 => Some(&mut self.resolution_width_input),
            17 => Some(&mut self.resolution_height_input),
            18 => Some(&mut self.frame_rate_dropdown),
            19 => Some(&mut self.pixel_aspect_ratio_dropdown),
            20 => Some(&mut self.field_order_dropdown),
            21 => Some(&mut self.timeline_display_format_dropdown),
            22 => Some(&mut self.start_timecode_input),
            23 => Some(&mut self.color_space_dropdown),
            24 => Some(&mut self.output_color_space_dropdown),
            25 => Some(&mut self.project_color_engine_label),
            26 => Some(&mut self.color_workflow_dropdown),
            27 => Some(&mut self.missing_color_metadata_dropdown),
            28 => Some(&mut self.video_range_dropdown),
            29 => Some(&mut self.delivery_bit_depth_dropdown),
            30 => Some(&mut self.auto_tone_map_checkbox),
            31 => Some(&mut self.static_hdr_metadata_policy_checkbox),
            32 => Some(&mut self.audio_sample_rate_dropdown),
            33 => Some(&mut self.audio_channel_layout_dropdown),
            34 => Some(&mut self.audio_display_format_dropdown),
            35 => Some(&mut self.preview_render_format_dropdown),
            36 => Some(&mut self.preview_cache_checkbox),
            37 => Some(&mut self.preview_scale_slider),
            38 => Some(&mut self.cancel_button),
            39 => Some(&mut self.apply_button),
            40 => Some(&mut self.output_tone_map_policy_dropdown),
            41 => Some(&mut self.error_label),
            42 => self.tab_buttons.get_mut(3).map(|button| button as &mut dyn Widget),
            44 => self.tab_buttons.get_mut(4).map(|button| button as &mut dyn Widget),
            45 if self.active_tab == SequenceSettingsTabPayload::Camera => Some(&mut self.camera),
            43 if self.active_tab == SequenceSettingsTabPayload::Lighting => {
                Some(&mut self.lighting)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_lighting_tab_edits_only_its_draft_and_preserves_automation() {
        use mondrian_core::{
            ExactAutomationCurve, SceneLightFalloff, SceneLightSample, SceneLightSource,
        };
        use mondrian_timeline::scene_light::SceneLightParameter;

        let mut sequence = Sequence::new("Composition");
        let mut ambient = SceneLight::new("Ambient", SceneLightSample::default());
        let intensity = SceneLightParameter::Intensity;
        ambient.automation.insert(
            intensity,
            ExactAutomationCurve::new(intensity.parameter_id(), 20.0).unwrap(),
        );
        sequence.scene_lights.push(ambient.clone());
        let draft = AppUiSequenceSettingsDraft::from_sequence(&sequence);
        assert!(draft.clone().into_payload().scene_lights.is_none());
        let mut dialog = SequenceSettingsDialog::with_locale(draft, AppUiLocale::EnUs);
        dialog.set_active_tab(SequenceSettingsTabPayload::Lighting);
        let mut edit =
            |edit| dialog.apply_update(SequenceSettingsDraftUpdatePayload::SceneLight(edit));
        edit(SceneLightDraftEdit::Parameter(ambient.id, intensity, 5.0));
        edit(SceneLightDraftEdit::Add {
            name: "Key".to_owned(),
            source: SceneLightSource::Point {
                position: [20.0, 15.0, 30.0],
                falloff: SceneLightFalloff::None,
            },
        });
        let key = dialog.draft.selected_light.unwrap();
        dialog.apply_update(SequenceSettingsDraftUpdatePayload::SceneLight(
            SceneLightDraftEdit::Parameter(key, intensity, -25.0),
        ));
        dialog.draft.validate().unwrap();
        let lights = dialog.draft.clone().into_payload().scene_lights.unwrap();
        assert_eq!(lights[0], ambient);
        assert_eq!(lights[1].values.intensity_percent, -25.0);
        assert_eq!(sequence.scene_lights.as_slice(), &[ambient]);
    }

    #[test]
    fn front_audio_options_update_the_exact_program_layout() {
        let draft = AppUiSequenceSettingsDraft::from_sequence(&Sequence::new("Front speakers"));
        let mut dialog = SequenceSettingsDialog::with_locale(draft, AppUiLocale::EnUs);
        for (layout, label) in [
            (AudioChannelLayout::Front30, "3.0 Front"),
            (AudioChannelLayout::Front31, "3.1 Front + LFE"),
        ] {
            assert!(dialog
                .audio_channel_layout_dropdown
                .items()
                .iter()
                .any(|item| item.label == label));
            dialog.apply_update(SequenceSettingsDraftUpdatePayload::AudioChannelLayout(
                layout,
            ));
            assert_eq!(dialog.draft().settings.audio_channel_layout, layout);
            assert_eq!(dialog.audio_channel_layout_dropdown.label(), label);
        }
    }

    #[test]
    fn compact_sequence_settings_leave_room_for_errors_and_skip_hidden_fields() {
        let draft = AppUiSequenceSettingsDraft::from_sequence(&Sequence::new("Compact"));
        let mut dialog = SequenceSettingsDialog::with_locale(draft, AppUiLocale::EnUs);
        for height in [540.0, 600.0, 720.0, 900.0] {
            dialog.layout(Rect::new(0.0, 0.0, 960.0, height));
            let width = dialog.resolution_width_input.accessibility_bounds().expect("width");
            let height_field =
                dialog.resolution_height_input.accessibility_bounds().expect("height");
            assert_eq!(width.width, height_field.width);
            assert_eq!(height_field.x - width.x - width.width, ROW_GAP);
            assert!(width.width <= 200.0);
            let audio = dialog.audio_display_format_dropdown.accessibility_bounds().expect("audio");
            let apply = dialog.apply_button.accessibility_bounds().expect("apply");
            assert!(
                audio.y + audio.height
                    <= apply.y
                        - if dialog.card.height < 590.0 {
                            10.0
                        } else {
                            42.0
                        }
            );
            assert!(apply.y + apply.height < height);
        }
        assert!(dialog.child(13).is_some());
        assert!(dialog.child(35).is_none());
        dialog.set_active_tab(SequenceSettingsTabPayload::Preview);
        assert!(dialog.child_mut(13).is_none());
        assert!(dialog.child_mut(35).is_some());
    }

    #[test]
    fn english_sequence_settings_reprojects_values_and_keeps_draft() {
        let sequence = Sequence::new("Travel film");
        let draft = AppUiSequenceSettingsDraft::from_sequence(&sequence);
        let mut dialog = SequenceSettingsDialog::with_locale(draft, AppUiLocale::EnUs);
        assert_eq!(dialog.title_label.text(), "Sequence settings");
        assert_eq!(dialog.name_label.text(), "Name");
        assert_eq!(dialog.field_order_dropdown.label(), "Progressive");
        assert_eq!(
            dialog.field_order_dropdown.items()[1].label,
            "Upper field first"
        );
        assert_eq!(dialog.audio_channel_layout_dropdown.label(), "Stereo");
        assert_eq!(
            dialog.audio_channel_layout_dropdown.items()[0].label,
            "Mono"
        );
        assert_eq!(dialog.color_workflow_dropdown.label(), "Scene-referred");
        assert!(dialog.preview_scale_label.text().starts_with("Preview resolution "));
        assert!(dialog.preview_scale_label.text().contains("50%"));

        dialog.set_active_tab(SequenceSettingsTabPayload::Color);
        dialog.apply_update(SequenceSettingsDraftUpdatePayload::ColorWorkflow(
            ColorWorkflow::DisplayReferred,
        ));
        dialog.apply_update(SequenceSettingsDraftUpdatePayload::VideoRange(
            VideoRange::Legal,
        ));
        dialog.apply_update(SequenceSettingsDraftUpdatePayload::PreviewResolutionScale(
            0.25,
        ));
        assert_eq!(dialog.active_tab, SequenceSettingsTabPayload::Color);
        assert_eq!(
            dialog.draft().settings.color.program_output.workflow,
            ColorWorkflow::DisplayReferred
        );
        assert_eq!(dialog.color_workflow_dropdown.label(), "Display-referred");
        assert_eq!(
            dialog.color_workflow_dropdown.items()[0].label,
            "Scene-referred"
        );
        assert_eq!(dialog.video_range_dropdown.label(), "Legal range");
        assert!(dialog.preview_scale_label.text().starts_with("Preview resolution "));
        assert!(dialog.preview_scale_label.text().contains("25%"));

        dialog.apply_update(SequenceSettingsDraftUpdatePayload::Name(String::new()));
        let error = dialog.draft().validate().expect_err("empty name must be rejected");
        dialog.set_validation_error(&error);
        assert_eq!(dialog.error_text(), "Sequence name cannot be empty");
        dialog.apply_update(SequenceSettingsDraftUpdatePayload::Name(
            "Travel film".to_owned(),
        ));
        assert_eq!(dialog.error_text(), "");
        assert_eq!(dialog.draft().name, "Travel film");
    }

    #[test]
    fn workflow_picker_exposes_rendering_domain_without_duplicating_project_color_modes() {
        assert_eq!(ColorWorkflow::default(), ColorWorkflow::SceneReferred);
        assert_eq!(
            COLOR_WORKFLOW_OPTIONS,
            [ColorWorkflow::SceneReferred, ColorWorkflow::DisplayReferred]
        );
        assert!(COLOR_WORKFLOW_OPTIONS
            .iter()
            .map(|workflow| color_workflow_label(*workflow, None))
            .all(|label| !label.contains("ACES") && !label.contains("OpenColorIO")));
    }

    #[test]
    fn program_output_picker_only_offers_versioned_standard_targets() {
        assert_eq!(
            PROGRAM_OUTPUT_COLOR_SPACE_OPTIONS,
            [
                ColorSpace::Rec709,
                ColorSpace::Rec2100Hlg,
                ColorSpace::Rec2100Pq,
                ColorSpace::Srgb,
                ColorSpace::Rec2020,
                ColorSpace::DisplayP3,
            ]
        );
    }

    #[test]
    fn working_space_control_respects_the_project_engine_contract() {
        let standard_sequence = Sequence::new("Standard");
        let mut standard = AppUiSequenceSettingsDraft::from_sequence(&standard_sequence);

        assert!(!color_space_dropdown_for(&standard).is_enabled());
        standard.apply_update(SequenceSettingsDraftUpdatePayload::WorkingColorSpace(
            WorkingColorSpace::LinearP3D65,
        ));
        assert_eq!(
            standard.settings.color.working_color_space,
            WorkingColorSpace::LinearRec2020
        );

        let aces_sequence = Sequence::new("ACES");
        let aces_environment =
            mondrian_core::ProjectColorEnvironment::new(mondrian_core::ColorEngine::Aces {
                preset: mondrian_core::AcesConfigPreset::StudioV4Aces2Ocio25,
            });
        let mut aces = AppUiSequenceSettingsDraft::from_sequence_in_environment(
            &aces_sequence,
            &aces_environment,
        );

        assert!(color_space_dropdown_for(&aces).is_enabled());
        aces.apply_update(SequenceSettingsDraftUpdatePayload::WorkingColorSpace(
            WorkingColorSpace::AcesCg,
        ));
        assert_eq!(
            aces.settings.color.working_color_space,
            WorkingColorSpace::AcesCg
        );
    }

    #[test]
    fn sequence_color_controls_exclude_project_engine_mutation() {
        let sequence = Sequence::new("Project engine");
        let draft = AppUiSequenceSettingsDraft::from_sequence(&sequence);

        assert_eq!(
            draft.project_color_environment.engine(),
            &mondrian_core::ColorEngine::mondrian_standard()
        );
        assert!(output_color_space_dropdown_for(&draft).is_enabled());
        assert!(color_workflow_dropdown_for(&draft, None).is_enabled());
        assert!(missing_color_metadata_dropdown_for(&draft, None).is_enabled());
        assert!(video_range_dropdown_for(&draft, None).is_enabled());
        assert!(delivery_bit_depth_dropdown_for(&draft).is_enabled());
        assert!(auto_tone_map_checkbox_for(&draft, None).is_enabled());
        assert!(static_hdr_metadata_policy_checkbox_for(&draft, None).is_enabled());
    }

    #[test]
    fn frame_rate_picker_exposes_every_validated_sequence_rate() {
        let picker_rates = FRAME_RATE_PRESETS.map(|(_, rate)| rate);

        assert_eq!(picker_rates, Rational::SEQUENCE_FRAME_RATES);
    }

    #[test]
    fn timeline_display_draft_keeps_a_signed_origin_and_repairs_invalid_drop_frame_rate() {
        let mut sequence = Sequence::new("Drop frame");
        sequence.settings.frame_rate = Rational::FPS_2997;
        sequence.settings.timeline_display.format =
            TimelineDisplayFormat::Timecode(SmpteCountingMode::DropFrame);
        let mut draft = AppUiSequenceSettingsDraft::from_sequence(&sequence);

        draft.apply_update(SequenceSettingsDraftUpdatePayload::StartTimecodeFrame(
            -1_800,
        ));
        assert_eq!(draft.settings.timeline_display.timecode_start_frame, -1_800);

        draft.apply_update(SequenceSettingsDraftUpdatePayload::FrameRate(
            Rational::FPS_25,
        ));
        assert_eq!(draft.settings.frame_rate, Rational::FPS_25);
        assert_eq!(
            draft.settings.timeline_display.format,
            TimelineDisplayFormat::Timecode(SmpteCountingMode::NonDropFrame)
        );
        draft.settings.validate().expect("repaired draft must remain valid");
    }

    #[test]
    fn drop_frame_menu_is_available_only_for_exact_supported_rates() {
        let has_drop_frame = |rate| {
            timeline_display_format_items(rate, None)
                .iter()
                .any(|item| item.label == "SMPTE drop-frame")
        };

        assert!(has_drop_frame(Rational::FPS_2997));
        assert!(has_drop_frame(Rational::FPS_5994));
        assert!(!has_drop_frame(Rational::FPS_25));
        assert!(!has_drop_frame(Rational::FPS_30));
    }
}
