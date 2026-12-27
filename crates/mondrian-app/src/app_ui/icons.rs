//! Product icon assets for the app UI shell.
//!
//! This module is the app-layer registry for bundled designer-authored SVG
//! assets. Reusable widgets stay asset-agnostic; panels ask this registry for
//! vector geometry or icon buttons when they need Mondrian product icons.

use mondrian_ui_widgets::{Button, IconButton, VectorIcon, VectorIconError};

/// Built-in product icons available to the app UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppIcon {
    /// Lucide play outline.
    Play,
    /// Lucide pause outline.
    Pause,
    /// Lucide step-back outline.
    StepBack,
    /// Lucide step-forward outline.
    StepForward,
    /// Lucide skip-back outline.
    JumpStart,
    /// Lucide skip-forward outline.
    JumpEnd,
    /// Lucide mouse-pointer-2 outline.
    Pointer,
    /// Lucide folder-open outline.
    Browse,
    /// Lucide sliders-horizontal outline.
    Settings,
    /// Lucide x outline.
    Close,
    /// Add item outline icon.
    Add,
    /// Title alignment left.
    AlignLeft,
    /// Title alignment center.
    AlignCenter,
    /// Title alignment right.
    AlignRight,
    /// Title alignment top.
    AlignTop,
    /// Title alignment middle.
    AlignMiddle,
    /// Title alignment bottom.
    AlignBottom,
    /// Anchor point icon.
    Anchor,
    /// Left bracket in/out range icon.
    BracketsLeft,
    /// Right bracket in/out range icon.
    BracketsRight,
    /// Down caret icon.
    CaretDown,
    /// Left caret icon.
    CaretLeft,
    /// Right caret icon.
    CaretRight,
    /// Up caret icon.
    CaretUp,
    /// Circle shape icon.
    Circle,
    /// Clipboard text icon.
    ClipboardText,
    /// Clock icon.
    Clock,
    /// Copy icon.
    Copy,
    /// Cursor outline icon.
    Cursor,
    /// Filled cursor icon.
    CursorFilled,
    /// Cut/scissors icon.
    Cut,
    /// Eyedropper color sampler icon.
    Eyedropper,
    /// Jump to sequence end icon.
    EndFrameFilled,
    /// Effect browser icon.
    Effect,
    /// Export icon.
    Export,
    /// Hidden eye icon.
    EyeHidden,
    /// Visible eye icon.
    EyeVisible,
    /// Film/video icon.
    Film,
    /// Folder outline icon.
    Folder,
    /// Filled open-folder icon.
    FolderOpenFilled,
    /// Full-screen icon.
    FullScreen,
    /// Grid icon.
    Grid,
    /// Jump to sequence start icon.
    HomeFrameFilled,
    /// Import icon.
    Import,
    /// Info icon.
    Info,
    /// Previous frame icon.
    LeftFrameFilled,
    /// List icon.
    List,
    /// Static keyframe marker.
    KeyframeStatic,
    /// Animated property with no key at the current time.
    KeyframeEmpty,
    /// Key at the current author time.
    KeyframeFilled,
    /// Linked scale axes.
    Link,
    /// Independently editable scale axes.
    UnlinkAxes,
    /// Lock icon.
    Lock,
    /// Magnet/snap icon.
    Magnet,
    /// Music/audio icon.
    Music,
    /// Filled pause icon.
    PauseFilled,
    /// Pen icon.
    Pen,
    /// Filled play icon.
    PlayFilled,
    /// Filled plus icon.
    PlusFilled,
    /// Rectangle shape icon.
    Rectangle,
    /// Redo icon.
    Redo,
    /// Next frame icon.
    RightFrameFilled,
    /// Search icon.
    Search,
    /// Save/floppy icon.
    Save,
    /// Speaker icon.
    Speaker,
    /// Muted speaker icon.
    SpeakerMuted,
    /// Stopwatch/timer icon.
    Stopwatch,
    /// Trash/delete icon.
    Trash,
    /// Undo icon.
    Undo,
    /// Unlock icon.
    Unlock,
    /// Warning triangle icon.
    Warning,
    /// Zoom in icon.
    ZoomIn,
    /// Zoom out icon.
    ZoomOut,
}

impl AppIcon {
    /// Every bundled product icon that should remain parseable by the custom UI.
    pub const ALL: [Self; 73] = [
        Self::Play,
        Self::Pause,
        Self::StepBack,
        Self::StepForward,
        Self::JumpStart,
        Self::JumpEnd,
        Self::Pointer,
        Self::Browse,
        Self::Settings,
        Self::Close,
        Self::Add,
        Self::AlignLeft,
        Self::AlignCenter,
        Self::AlignRight,
        Self::AlignTop,
        Self::AlignMiddle,
        Self::AlignBottom,
        Self::Anchor,
        Self::BracketsLeft,
        Self::BracketsRight,
        Self::CaretDown,
        Self::CaretLeft,
        Self::CaretRight,
        Self::CaretUp,
        Self::Circle,
        Self::ClipboardText,
        Self::Clock,
        Self::Copy,
        Self::Cursor,
        Self::CursorFilled,
        Self::Cut,
        Self::Eyedropper,
        Self::EndFrameFilled,
        Self::Effect,
        Self::Export,
        Self::EyeHidden,
        Self::EyeVisible,
        Self::Film,
        Self::Folder,
        Self::FolderOpenFilled,
        Self::FullScreen,
        Self::Grid,
        Self::HomeFrameFilled,
        Self::Import,
        Self::Info,
        Self::LeftFrameFilled,
        Self::List,
        Self::KeyframeStatic,
        Self::KeyframeEmpty,
        Self::KeyframeFilled,
        Self::Link,
        Self::UnlinkAxes,
        Self::Lock,
        Self::Magnet,
        Self::Music,
        Self::PauseFilled,
        Self::Pen,
        Self::PlayFilled,
        Self::PlusFilled,
        Self::Rectangle,
        Self::Redo,
        Self::RightFrameFilled,
        Self::Search,
        Self::Save,
        Self::Speaker,
        Self::SpeakerMuted,
        Self::Stopwatch,
        Self::Trash,
        Self::Undo,
        Self::Unlock,
        Self::Warning,
        Self::ZoomIn,
        Self::ZoomOut,
    ];

    /// Stable cache id for the icon.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Add => "app.add",
            Self::AlignLeft => "app.align-left",
            Self::AlignCenter => "app.align-center",
            Self::AlignRight => "app.align-right",
            Self::AlignTop => "app.align-top",
            Self::AlignMiddle => "app.align-middle",
            Self::AlignBottom => "app.align-bottom",
            Self::Anchor => "app.anchor",
            Self::BracketsLeft => "app.brackets-left",
            Self::BracketsRight => "app.brackets-right",
            Self::CaretDown => "app.caret-down",
            Self::CaretLeft => "app.caret-left",
            Self::CaretRight => "app.caret-right",
            Self::CaretUp => "app.caret-up",
            Self::Circle => "app.circle",
            Self::ClipboardText => "app.clipboard-text",
            Self::Clock => "app.clock",
            Self::Copy => "app.copy",
            Self::Cursor => "app.cursor",
            Self::CursorFilled => "app.cursor-filled",
            Self::Cut => "app.cut",
            Self::Eyedropper => "app.eyedropper",
            Self::EndFrameFilled => "app.end-frame-filled",
            Self::Effect => "app.effect",
            Self::Export => "app.export",
            Self::EyeHidden => "app.eye-hidden",
            Self::EyeVisible => "app.eye-visible",
            Self::Film => "app.film",
            Self::Play => "app.play",
            Self::Pause => "app.pause",
            Self::StepBack => "app.step-back",
            Self::StepForward => "app.step-forward",
            Self::JumpStart => "app.skip-back",
            Self::JumpEnd => "app.skip-forward",
            Self::Pointer => "app.mouse-pointer-2",
            Self::Folder => "app.folder",
            Self::Browse => "app.folder-open",
            Self::Settings => "app.sliders-horizontal",
            Self::Close => "app.x",
            Self::FolderOpenFilled => "app.folder-open-filled",
            Self::FullScreen => "app.full-screen",
            Self::Grid => "app.grid",
            Self::HomeFrameFilled => "app.home-frame-filled",
            Self::Import => "app.import",
            Self::Info => "app.info",
            Self::LeftFrameFilled => "app.left-frame-filled",
            Self::List => "app.list",
            Self::KeyframeStatic => "app.keyframe-static",
            Self::KeyframeEmpty => "app.keyframe-empty",
            Self::KeyframeFilled => "app.keyframe-filled",
            Self::Link => "app.link",
            Self::UnlinkAxes => "app.unlink-axes",
            Self::Lock => "app.lock",
            Self::Magnet => "app.magnet",
            Self::Music => "app.music",
            Self::PauseFilled => "app.pause-filled",
            Self::Pen => "app.pen",
            Self::PlayFilled => "app.play-filled",
            Self::PlusFilled => "app.plus-filled",
            Self::Rectangle => "app.rectangle",
            Self::Redo => "app.redo",
            Self::RightFrameFilled => "app.right-frame-filled",
            Self::Search => "app.search",
            Self::Save => "app.save",
            Self::Speaker => "app.speaker",
            Self::SpeakerMuted => "app.speaker-muted",
            Self::Stopwatch => "app.stopwatch",
            Self::Trash => "app.trash",
            Self::Undo => "app.undo",
            Self::Unlock => "app.unlock",
            Self::Warning => "app.warning",
            Self::ZoomIn => "app.zoom-in",
            Self::ZoomOut => "app.zoom-out",
        }
    }

    /// Raw bundled SVG source.
    pub const fn svg(self) -> &'static str {
        match self {
            Self::Add => include_str!("../../assets/icons/lucide-plus.svg"),
            Self::AlignLeft => include_str!("../../assets/icons/align_left.svg"),
            Self::AlignCenter => include_str!("../../assets/icons/align_center.svg"),
            Self::AlignRight => include_str!("../../assets/icons/align_right.svg"),
            Self::AlignTop => include_str!("../../assets/icons/align_top.svg"),
            Self::AlignMiddle => include_str!("../../assets/icons/align_middle.svg"),
            Self::AlignBottom => include_str!("../../assets/icons/align_bottom.svg"),
            Self::Anchor => include_str!("../../assets/icons/anchor.svg"),
            Self::BracketsLeft => include_str!("../../assets/icons/brackets_left.svg"),
            Self::BracketsRight => include_str!("../../assets/icons/brackets_right.svg"),
            Self::CaretDown => include_str!("../../assets/icons/lucide-chevron-down.svg"),
            Self::CaretLeft => include_str!("../../assets/icons/caret_left.svg"),
            Self::CaretRight => include_str!("../../assets/icons/lucide-chevron-right.svg"),
            Self::CaretUp => include_str!("../../assets/icons/caret_up.svg"),
            Self::Circle => include_str!("../../assets/icons/circle.svg"),
            Self::ClipboardText => include_str!("../../assets/icons/clipboard_text.svg"),
            Self::Clock => include_str!("../../assets/icons/clock.svg"),
            Self::Copy => include_str!("../../assets/icons/copy.svg"),
            Self::Cursor => include_str!("../../assets/icons/cursor.svg"),
            Self::CursorFilled => include_str!("../../assets/icons/cursor_fill.svg"),
            Self::Cut => include_str!("../../assets/icons/lucide-scissors.svg"),
            Self::Eyedropper => include_str!("../../assets/icons/eyedropper.svg"),
            Self::EndFrameFilled => include_str!("../../assets/icons/end_frame_fill.svg"),
            Self::Effect => include_str!("../../assets/icons/lucide-sparkles.svg"),
            Self::Export => include_str!("../../assets/icons/export.svg"),
            Self::EyeHidden => include_str!("../../assets/icons/lucide-eye-off.svg"),
            Self::EyeVisible => include_str!("../../assets/icons/lucide-eye.svg"),
            Self::Film => include_str!("../../assets/icons/film.svg"),
            Self::Play => include_str!("../../assets/icons/lucide-play.svg"),
            Self::Pause => include_str!("../../assets/icons/lucide-pause.svg"),
            Self::StepBack => include_str!("../../assets/icons/lucide-step-back.svg"),
            Self::StepForward => include_str!("../../assets/icons/lucide-step-forward.svg"),
            Self::JumpStart => include_str!("../../assets/icons/lucide-skip-back.svg"),
            Self::JumpEnd => include_str!("../../assets/icons/lucide-skip-forward.svg"),
            Self::Pointer => include_str!("../../assets/icons/lucide-mouse-pointer-2.svg"),
            Self::Folder => include_str!("../../assets/icons/folder.svg"),
            Self::Browse => include_str!("../../assets/icons/lucide-folder-open.svg"),
            Self::Settings => include_str!("../../assets/icons/lucide-sliders-horizontal.svg"),
            Self::Close => include_str!("../../assets/icons/lucide-x.svg"),
            Self::FolderOpenFilled => include_str!("../../assets/icons/folder_open_fill.svg"),
            Self::FullScreen => include_str!("../../assets/icons/full_Screen.svg"),
            Self::Grid => include_str!("../../assets/icons/grid.svg"),
            Self::HomeFrameFilled => include_str!("../../assets/icons/home_frame_fill.svg"),
            Self::Import => include_str!("../../assets/icons/lucide-upload.svg"),
            Self::Info => include_str!("../../assets/icons/lucide-info.svg"),
            Self::LeftFrameFilled => include_str!("../../assets/icons/left_frame_fill.svg"),
            Self::List => include_str!("../../assets/icons/list.svg"),
            Self::KeyframeStatic => include_str!("../../assets/icons/keyframe_static.svg"),
            Self::KeyframeEmpty => include_str!("../../assets/icons/keyframe_empty.svg"),
            Self::KeyframeFilled => include_str!("../../assets/icons/keyframe_filled.svg"),
            Self::Link => include_str!("../../assets/icons/link.svg"),
            Self::UnlinkAxes => include_str!("../../assets/icons/unlink_axes.svg"),
            Self::Lock => include_str!("../../assets/icons/lucide-lock-keyhole.svg"),
            Self::Magnet => include_str!("../../assets/icons/lucide-magnet.svg"),
            Self::Music => include_str!("../../assets/icons/music.svg"),
            Self::PauseFilled => include_str!("../../assets/icons/pause_fill.svg"),
            Self::Pen => include_str!("../../assets/icons/pen.svg"),
            Self::PlayFilled => include_str!("../../assets/icons/play_fill.svg"),
            Self::PlusFilled => include_str!("../../assets/icons/plus_fill.svg"),
            Self::Rectangle => include_str!("../../assets/icons/rectangle.svg"),
            Self::Redo => include_str!("../../assets/icons/lucide-redo-2.svg"),
            Self::RightFrameFilled => include_str!("../../assets/icons/right_frame_fill.svg"),
            Self::Search => include_str!("../../assets/icons/lucide-search.svg"),
            Self::Save => include_str!("../../assets/icons/save.svg"),
            Self::Speaker => include_str!("../../assets/icons/lucide-volume-2.svg"),
            Self::SpeakerMuted => include_str!("../../assets/icons/lucide-volume-x.svg"),
            Self::Stopwatch => include_str!("../../assets/icons/stopwatch.svg"),
            Self::Trash => include_str!("../../assets/icons/lucide-trash.svg"),
            Self::Undo => include_str!("../../assets/icons/lucide-undo-2.svg"),
            Self::Unlock => include_str!("../../assets/icons/lucide-lock-keyhole-open.svg"),
            Self::Warning => include_str!("../../assets/icons/warning.svg"),
            Self::ZoomIn => include_str!("../../assets/icons/zoom_in.svg"),
            Self::ZoomOut => include_str!("../../assets/icons/zoom_out.svg"),
        }
    }

    /// Parse the icon into cached vector geometry for custom UI painting.
    pub fn vector_icon(self) -> Result<VectorIcon, VectorIconError> {
        VectorIcon::from_static_svg(self.id(), self.svg())
    }

    /// Build a theme-tinted icon button for this asset.
    pub fn icon_button(self) -> Result<IconButton, VectorIconError> {
        Ok(IconButton::from_vector_icon(self.vector_icon()?))
    }

    /// Build a text button with this asset painted before the label.
    pub fn text_button(self, label: impl Into<String>) -> Result<Button, VectorIconError> {
        Ok(Button::new(label).with_leading_icon(self.vector_icon()?))
    }

    /// Build a text button and omit the icon if the bundled SVG cannot parse.
    pub fn text_button_or_label(self, label: impl Into<String>) -> Button {
        let label = label.into();
        match self.text_button(label.clone()) {
            Ok(button) => button,
            Err(_) => Button::new(label),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_ui_core::Widget;
    use std::collections::HashSet;

    #[test]
    fn all_app_ui_icon_assets_parse_as_vector_icons() {
        for icon in AppIcon::ALL {
            let vector = icon
                .vector_icon()
                .unwrap_or_else(|err| panic!("{icon:?} failed to parse: {err}"));

            assert!(vector.triangle_count() > 0, "{icon:?} has no triangles");
        }
    }

    #[test]
    fn app_ui_icon_ids_are_unique() {
        let mut ids = HashSet::new();

        for icon in AppIcon::ALL {
            assert!(ids.insert(icon.id()), "duplicate icon id {}", icon.id());
        }
    }

    #[test]
    fn eyedropper_uses_canonical_bundled_svg_filename() {
        let icons_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets").join("icons");
        let mut eyedropper_files = std::fs::read_dir(&icons_dir)
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", icons_dir.display()))
            .map(|entry| {
                entry
                    .unwrap_or_else(|err| panic!("failed to read icon entry: {err}"))
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .filter(|name| name.starts_with("eyedropper"))
            .collect::<Vec<_>>();
        eyedropper_files.sort();

        assert_eq!(eyedropper_files, ["eyedropper.svg"]);
        assert!(AppIcon::Eyedropper.vector_icon().is_ok());
    }

    #[test]
    fn app_ui_icons_build_text_buttons() {
        let button = AppIcon::Trash.text_button("Remove").expect("trash text button");

        assert!(button.measure(mondrian_ui_core::types::LayoutConstraint::LOOSE).width > 0.0);
    }

    #[test]
    fn app_ui_icons_build_lossy_text_buttons() {
        let button = AppIcon::Trash.text_button_or_label("Remove");

        assert!(button.measure(mondrian_ui_core::types::LayoutConstraint::LOOSE).width > 0.0);
    }
}
