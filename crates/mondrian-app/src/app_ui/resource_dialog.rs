//! Typed, cancellable Inspector resource drafts. Only confirmation emits an author action.

use crate::app::ui_actions::{
    clip_write_parameter_values_action, video_transition_set_parameter_value_action,
    visual_effect_set_parameter_value_action, visual_mask_set_parameter_value_action,
    ClipWriteParameterValuesPayload, ParameterValueWrite, VideoTransitionSetParameterValuePayload,
    VisualEffectSetParameterValuePayload, VisualMaskSetParameterValuePayload, APP_SHELL_NAMESPACE,
};
use crate::app_ui::localization::{AppUiLocale, Localizer};
use crate::app_ui::panels::{InspectorEffectPropertyModel, InspectorPanelModel};
use mondrian_core::{
    AnimationParameterAddress, AssetId, ClipId, EffectId, MaskId, ParameterResourceKind,
    ParameterResourceReference, ParameterSchema, PropertyValue, ResourcePathKind,
    ResourcePathSelection, SequenceId, VideoTransitionId, VisualSourceReference,
};
use mondrian_editor_state::{Action, AuthoringSessionId};
use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, UiEvent, Widget};
use mondrian_ui_widgets::{Button, DialogSurface, Dropdown, Label, MenuItem, TextInput};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Weak;

mod visual_layers;

/// Connection identity and revision of the chooser's last library projection.
#[derive(Clone)]
pub(crate) struct ResourceAssetCatalogRevision {
    pub(crate) library: Weak<mondrian_assets::AssetLibrary>,
    pub(crate) revision: u64,
}
impl PartialEq for ResourceAssetCatalogRevision {
    fn eq(&self, other: &Self) -> bool {
        self.library.ptr_eq(&other.library) && self.revision == other.revision
    }
}
impl Eq for ResourceAssetCatalogRevision {}

/// Outcome of routing a shell-local resource editor event.
pub(crate) enum ResourceActionOutcome {
    Unhandled,
    Handled(Option<Action>),
    Inspect(ResourceInspectionRequest),
}

pub(crate) struct ResourceInspectionRequest {
    pub(crate) ticket: crate::resource_inspection::InspectionTicket,
    pub(crate) path: PathBuf,
}

pub(crate) const RESOURCE_EDITOR: &str = "resource_editor";

/// Stable owner address shared by Inspector widgets and resource drafts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum InspectorPropertyTarget {
    Clip {
        clip_id: ClipId,
        parameter: AnimationParameterAddress,
    },
    Effect {
        clip_id: ClipId,
        effect_id: EffectId,
        parameter: AnimationParameterAddress,
    },
    Mask {
        clip_id: ClipId,
        mask_id: MaskId,
        parameter: AnimationParameterAddress,
    },
    VideoTransition {
        transition_id: VideoTransitionId,
        parameter: AnimationParameterAddress,
    },
}
impl InspectorPropertyTarget {
    pub(crate) fn write_action(
        &self,
        write: impl FnOnce(AnimationParameterAddress) -> ParameterValueWrite,
    ) -> Action {
        match self {
            Self::Clip { clip_id, parameter } => {
                clip_write_parameter_values_action(ClipWriteParameterValuesPayload {
                    clip_id: *clip_id,
                    writes: vec![write(parameter.clone())],
                })
            }
            Self::Effect { clip_id, effect_id, parameter } => {
                visual_effect_set_parameter_value_action(VisualEffectSetParameterValuePayload {
                    clip_id: *clip_id,
                    effect_id: *effect_id,
                    write: write(parameter.clone()),
                })
            }
            Self::Mask { clip_id, mask_id, parameter } => {
                visual_mask_set_parameter_value_action(VisualMaskSetParameterValuePayload {
                    clip_id: *clip_id,
                    mask_id: *mask_id,
                    write: write(parameter.clone()),
                })
            }
            Self::VideoTransition { transition_id, parameter } => {
                video_transition_set_parameter_value_action(
                    VideoTransitionSetParameterValuePayload {
                        transition_id: *transition_id,
                        write: write(parameter.clone()),
                    },
                )
            }
        }
    }
    fn clip_id(&self) -> Option<ClipId> {
        match self {
            Self::Clip { clip_id, .. }
            | Self::Effect { clip_id, .. }
            | Self::Mask { clip_id, .. } => Some(*clip_id),
            Self::VideoTransition { .. } => None,
        }
    }
    pub(crate) fn property<'a>(
        &self,
        model: &'a InspectorPanelModel,
    ) -> Option<&'a InspectorEffectPropertyModel> {
        if !model.is_editable {
            return None;
        }
        if let Some(clip_id) = self.clip_id()
            && model.selected_clip?.clip_id != clip_id
        {
            return None;
        }
        let (parameter, properties) = match self {
            Self::Clip { parameter, .. } => (parameter, &model.clip_properties),
            Self::Effect { effect_id, parameter, .. } => (
                parameter,
                &model.effects.iter().find(|effect| effect.effect_id == *effect_id)?.properties,
            ),
            Self::Mask { mask_id, parameter, .. } => (
                parameter,
                &model
                    .masks
                    .iter()
                    .find(|mask| mask.mask_id == *mask_id && !mask.locked)?
                    .properties,
            ),
            Self::VideoTransition { transition_id, parameter } => {
                let transition = model.video_transition.as_ref()?;
                if transition.transition_id != *transition_id {
                    return None;
                }
                (parameter, &transition.properties)
            }
        };
        properties.iter().find(|property| property.address == *parameter)
    }

    pub(super) fn property_mut<'a>(
        &self,
        model: &'a mut InspectorPanelModel,
    ) -> Option<&'a mut InspectorEffectPropertyModel> {
        if !model.is_editable
            || self.clip_id().is_some_and(|clip_id| {
                model.selected_clip.is_none_or(|selection| selection.clip_id != clip_id)
            })
        {
            return None;
        }
        let (parameter, properties) = match self {
            Self::Clip { parameter, .. } => (parameter, &mut model.clip_properties),
            Self::Effect { effect_id, parameter, .. } => (
                parameter,
                &mut model
                    .effects
                    .iter_mut()
                    .find(|effect| effect.effect_id == *effect_id)?
                    .properties,
            ),
            Self::Mask { mask_id, parameter, .. } => (
                parameter,
                &mut model
                    .masks
                    .iter_mut()
                    .find(|mask| mask.mask_id == *mask_id && !mask.locked)?
                    .properties,
            ),
            Self::VideoTransition { transition_id, parameter } => (
                parameter,
                &mut model
                    .video_transition
                    .as_mut()
                    .filter(|transition| transition.transition_id == *transition_id)?
                    .properties,
            ),
        };
        properties.iter_mut().find(|property| property.address == *parameter)
    }
}

/// A unique draft identity prevents delayed events from changing a newer dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ResourceDialogId(uuid::Uuid);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ResourceKind {
    Unbound,
    ExternalFile,
    ProjectAsset,
    Uri,
    VisualLayer,
}
impl ResourceKind {
    fn message(self) -> &'static str {
        match self {
            Self::Unbound => "resource-unbound",
            Self::ExternalFile => "resource-file",
            Self::ProjectAsset => "resource-project-asset",
            Self::Uri => "resource-uri",
            Self::VisualLayer => "visual-source-layer-kind",
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum ResourceUpdate {
    Kind(ResourceKind),
    Text(String),
    Asset(AssetId),
    VisualLayer(VisualLayerAddress),
    Search(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum VisualLayerAddress {
    Clip(ClipId),
    Sequence(SequenceId),
}

impl VisualLayerAddress {
    fn from_reference(source: VisualSourceReference) -> Option<Self> {
        match source {
            VisualSourceReference::Clip { clip_id, .. } => Some(Self::Clip(clip_id)),
            VisualSourceReference::Sequence { sequence_id, .. } => {
                Some(Self::Sequence(sequence_id))
            }
            VisualSourceReference::Unbound | VisualSourceReference::Asset { .. } => None,
        }
    }

    fn reference(self, retime: mondrian_core::VisualSourceRetime) -> VisualSourceReference {
        match self {
            Self::Clip(clip_id) => VisualSourceReference::Clip { clip_id, retime },
            Self::Sequence(sequence_id) => VisualSourceReference::Sequence { sequence_id, retime },
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum ResourceEditorAction {
    Open {
        target: InspectorPropertyTarget,
    },
    Update {
        id: ResourceDialogId,
        update: ResourceUpdate,
    },
    Browse {
        id: ResourceDialogId,
        folder: bool,
    },
    Confirm {
        id: ResourceDialogId,
    },
    Cancel {
        id: ResourceDialogId,
    },
}
impl ResourceEditorAction {
    pub(crate) fn action(self) -> Action {
        // These owned fields always have a serializable representation.
        Action::Custom {
            namespace: APP_SHELL_NAMESPACE.to_owned(),
            name: RESOURCE_EDITOR.to_owned(),
            payload: serde_json::to_value(self).expect("resource UI action is serializable"),
        }
    }
    pub(crate) fn id(&self) -> Option<ResourceDialogId> {
        match self {
            Self::Open { .. } => None,
            Self::Update { id, .. }
            | Self::Browse { id, .. }
            | Self::Confirm { id }
            | Self::Cancel { id } => Some(*id),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ResourceAssetChoice {
    pub(crate) id: AssetId,
    pub(crate) label: String,
}

#[derive(Clone)]
pub(crate) struct ResourceDraft {
    pub(crate) id: ResourceDialogId,
    pub(crate) session: Option<AuthoringSessionId>,
    pub(crate) sequence: Option<SequenceId>,
    project_file: Option<PathBuf>,
    pub(crate) target: InspectorPropertyTarget,
    pub(crate) original: ParameterResourceReference,
    visual_original: Option<VisualSourceReference>,
    visual_layer: Option<VisualLayerAddress>,
    pub(crate) schema: ParameterSchema,
    kind: ResourceKind,
    file: Option<mondrian_core::NativePath>,
    uri: String,
    asset: Option<AssetId>,
    search: String,
}
impl ResourceDraft {
    pub(crate) fn new(
        target: InspectorPropertyTarget,
        original: ParameterResourceReference,
        schema: ParameterSchema,
        session: Option<AuthoringSessionId>,
        sequence: Option<SequenceId>,
        project_file: Option<PathBuf>,
    ) -> Self {
        let (kind, file, uri, asset) = match &original {
            ParameterResourceReference::Unbound => {
                (ResourceKind::Unbound, None, String::new(), None)
            }
            ParameterResourceReference::ExternalFile { path } => (
                ResourceKind::ExternalFile,
                Some(path.clone()),
                String::new(),
                None,
            ),
            ParameterResourceReference::Uri { uri } => (ResourceKind::Uri, None, uri.clone(), None),
            ParameterResourceReference::ProjectAsset { asset_id } => (
                ResourceKind::ProjectAsset,
                None,
                String::new(),
                Some(*asset_id),
            ),
        };
        Self {
            id: ResourceDialogId(uuid::Uuid::new_v4()),
            session,
            sequence,
            project_file,
            target,
            original,
            visual_original: None,
            visual_layer: None,
            schema,
            kind,
            file,
            uri,
            asset,
            search: String::new(),
        }
    }

    /// Reuse the cancellable Project Asset picker without turning visual inputs
    /// into file-path resources or permitting arbitrary URI addresses.
    pub(crate) fn for_visual_source(
        target: InspectorPropertyTarget,
        original: VisualSourceReference,
        schema: ParameterSchema,
        session: Option<AuthoringSessionId>,
        sequence: Option<SequenceId>,
        project_file: Option<PathBuf>,
    ) -> Self {
        let address = match original {
            VisualSourceReference::Asset { asset_id, .. } => {
                ParameterResourceReference::ProjectAsset { asset_id }
            }
            VisualSourceReference::Unbound
            | VisualSourceReference::Clip { .. }
            | VisualSourceReference::Sequence { .. } => ParameterResourceReference::Unbound,
        };
        let mut draft = Self::new(
            target,
            address,
            schema,
            session,
            sequence,
            project_file,
        );
        draft.visual_original = Some(original);
        draft.visual_layer = VisualLayerAddress::from_reference(original);
        if draft.visual_layer.is_some() || draft.is_timecode_media_clip() {
            draft.kind = ResourceKind::VisualLayer;
        }
        draft
    }

    pub(crate) fn is_visual_source(&self) -> bool {
        self.visual_original.is_some()
    }

    fn is_timecode_media_clip(&self) -> bool {
        self.schema.parameter_id.as_str() == mondrian_core::BasicTitle::TIMECODE_MEDIA_CLIP_ID
    }

    pub(crate) fn is_visual_layer_mode(&self) -> bool {
        self.kind == ResourceKind::VisualLayer
    }

    pub(crate) fn confirmed_visual_layer(
        &self,
    ) -> Result<Option<VisualLayerAddress>, &'static str> {
        let address = self.visual_layer.ok_or("visual-source-select-layer")?;
        let original = self.visual_original.and_then(VisualLayerAddress::from_reference);
        Ok((original != Some(address)).then_some(address))
    }

    pub(crate) fn author_visual_layer_action(&self, address: VisualLayerAddress) -> Option<Action> {
        let retime = self.visual_original?.retime().unwrap_or_default();
        self.write_property_action(PropertyValue::VisualSource(address.reference(retime)))
    }

    fn original_property_value(&self) -> PropertyValue {
        self.visual_original.map_or_else(
            || PropertyValue::Resource(self.original.clone()),
            PropertyValue::VisualSource,
        )
    }

    fn property_value(&self, reference: ParameterResourceReference) -> Option<PropertyValue> {
        let Some(original) = self.visual_original else {
            return Some(PropertyValue::Resource(reference));
        };
        let source = match reference {
            ParameterResourceReference::Unbound => VisualSourceReference::Unbound,
            ParameterResourceReference::ProjectAsset { asset_id } => VisualSourceReference::Asset {
                asset_id,
                retime: original.retime().unwrap_or_default(),
            },
            ParameterResourceReference::ExternalFile { .. }
            | ParameterResourceReference::Uri { .. } => return None,
        };
        Some(PropertyValue::VisualSource(source))
    }

    /// Whether the provider admits this reference kind in its authoring schema.
    pub(crate) fn allows_kind(&self, kind: ResourceKind) -> bool {
        if self.is_timecode_media_clip() {
            return matches!(kind, ResourceKind::Unbound | ResourceKind::VisualLayer);
        }
        if self.is_visual_source() {
            return match kind {
                ResourceKind::Unbound | ResourceKind::ProjectAsset | ResourceKind::VisualLayer => {
                    true
                }
                ResourceKind::ExternalFile | ResourceKind::Uri => false,
            };
        }
        let binding = match kind {
            ResourceKind::Unbound => return true,
            ResourceKind::ExternalFile => ParameterResourceKind::ExternalFile,
            ResourceKind::ProjectAsset => ParameterResourceKind::ProjectAsset,
            ResourceKind::Uri => ParameterResourceKind::Uri,
            ResourceKind::VisualLayer => return false,
        };
        self.schema
            .resource
            .as_ref()
            .is_some_and(|contract| contract.allowed_kinds.contains(&binding))
    }

    fn kind_message(&self, kind: ResourceKind) -> &'static str {
        if kind == ResourceKind::ExternalFile {
            match self
                .schema
                .resource
                .as_ref()
                .and_then(|contract| contract.path.map(|path| path.kind))
            {
                Some(ResourcePathKind::File) => return "resource-file-only",
                Some(ResourcePathKind::Directory) => return "resource-folder-only",
                Some(ResourcePathKind::FileOrDirectory) | None => {}
            }
        }
        kind.message()
    }

    pub(crate) fn confirmed_value(
        &self,
    ) -> Result<Option<ParameterResourceReference>, &'static str> {
        let unchanged = match (self.kind, &self.original) {
            (ResourceKind::Unbound, ParameterResourceReference::Unbound) => {
                self.visual_original.and_then(VisualLayerAddress::from_reference).is_none()
            }
            (ResourceKind::ExternalFile, ParameterResourceReference::ExternalFile { path }) => {
                self.file.as_ref() == Some(path)
            }
            (ResourceKind::ProjectAsset, ParameterResourceReference::ProjectAsset { asset_id }) => {
                self.asset == Some(*asset_id)
            }
            (ResourceKind::Uri, ParameterResourceReference::Uri { uri }) => &self.uri == uri,
            _ => false,
        };
        if unchanged {
            // No new author intent exists to validate, resolve or allocate.
            return Ok(None);
        }
        let mut value = self.value()?;
        if matches!(&value, ParameterResourceReference::ExternalFile { path } if !path.is_absolute())
        {
            let owner = self
                .project_file
                .as_deref()
                .and_then(std::path::Path::parent)
                .ok_or("resource-path-owner-required")?;
            value.resolve_external_path(owner).map_err(|_| "resource-path-ambiguous")?;
            if self.schema.resource.as_ref().is_none_or(|contract| !contract.admits(&value)) {
                return Err("resource-not-admitted");
            }
        }
        Ok(
            (self.property_value(value.clone()).as_ref() != Some(&self.original_property_value()))
                .then_some(value),
        )
    }
    pub(crate) fn allows_browse(&self, folder: bool) -> bool {
        self.kind == ResourceKind::ExternalFile
            && self
                .schema
                .resource
                .as_ref()
                .and_then(|contract| contract.path.map(|path| path.kind))
                .is_some_and(|kind| match kind {
                    ResourcePathKind::File => !folder,
                    ResourcePathKind::Directory => folder,
                    ResourcePathKind::FileOrDirectory => true,
                })
    }
    fn path_selection(&self) -> Option<ResourcePathSelection> {
        self.schema
            .resource
            .as_ref()
            .and_then(|contract| contract.path)
            .map(|path| path.selection)
    }
    pub(crate) fn file_browse_message(&self) -> &'static str {
        if self.path_selection() == Some(ResourcePathSelection::ExistingOrNew) {
            "resource-browse-existing-file"
        } else {
            "resource-browse-file"
        }
    }
    fn input_message(&self) -> &'static str {
        match self.kind {
            ResourceKind::ProjectAsset => "resource-search-assets",
            ResourceKind::VisualLayer => "visual-source-search-layers",
            ResourceKind::ExternalFile => match self.path_selection() {
                Some(ResourcePathSelection::Existing) => "resource-path-existing",
                Some(ResourcePathSelection::ExistingOrNew) => "resource-path-existing-or-new",
                _ => "resource-value",
            },
            _ => "resource-value",
        }
    }
    fn text(&self) -> String {
        match self.kind {
            ResourceKind::ExternalFile => {
                self.file.as_ref().map_or_else(String::new, |path| path.display().to_string())
            }
            ResourceKind::Uri => self.uri.clone(),
            ResourceKind::ProjectAsset | ResourceKind::VisualLayer => self.search.clone(),
            ResourceKind::Unbound => String::new(),
        }
    }
    fn input_enabled(&self) -> bool {
        self.kind != ResourceKind::Unbound
    }
    fn update(&mut self, update: ResourceUpdate) {
        match update {
            ResourceUpdate::Kind(kind) if self.allows_kind(kind) => self.kind = kind,
            ResourceUpdate::Kind(_) => {}
            ResourceUpdate::Text(text) => match self.kind {
                ResourceKind::ExternalFile => {
                    self.file = (!text.is_empty()).then(|| PathBuf::from(text).into())
                }
                ResourceKind::Uri => self.uri = text,
                _ => {}
            },
            ResourceUpdate::Asset(asset) => self.asset = Some(asset),
            ResourceUpdate::VisualLayer(address) if self.is_visual_layer_mode() => {
                self.visual_layer = Some(address);
            }
            ResourceUpdate::VisualLayer(_) => {}
            ResourceUpdate::Search(search) => self.search = search,
        }
    }
    pub(crate) fn value(&self) -> Result<ParameterResourceReference, &'static str> {
        let value = match self.kind {
            ResourceKind::Unbound => Ok(ParameterResourceReference::Unbound),
            ResourceKind::VisualLayer => Err("resource-not-admitted"),
            ResourceKind::ExternalFile => self
                .file
                .as_ref()
                .filter(|path| !path.is_empty())
                .map(|path| ParameterResourceReference::ExternalFile { path: path.clone() })
                .ok_or("resource-path-required"),
            ResourceKind::ProjectAsset => self
                .asset
                .map(|asset_id| ParameterResourceReference::ProjectAsset { asset_id })
                .ok_or("resource-asset-required"),
            ResourceKind::Uri => {
                if self.uri.is_empty()
                    || self.uri.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\')
                    || self.uri.as_bytes().iter().enumerate().any(|(index, byte)| {
                        *byte == b'%'
                            && (self
                                .uri
                                .as_bytes()
                                .get(index + 1)
                                .is_none_or(|b| !b.is_ascii_hexdigit())
                                || self
                                    .uri
                                    .as_bytes()
                                    .get(index + 2)
                                    .is_none_or(|b| !b.is_ascii_hexdigit()))
                    })
                    || url::Url::parse(&self.uri).is_err()
                {
                    return Err("resource-uri-invalid");
                }
                Ok(ParameterResourceReference::Uri { uri: self.uri.clone() })
            }
        }?;
        let admitted = if self.is_visual_source() {
            self.schema.value_type == mondrian_core::PropertyValueType::VisualSource
                && self.schema.validate().is_ok()
                && self.property_value(value.clone()).is_some()
        } else {
            self.schema.resource.as_ref().is_some_and(|contract| contract.admits(&value))
        };
        if !admitted {
            return Err("resource-not-admitted");
        }
        Ok(value)
    }
    /// Validate against author authority without rebuilding Inspector curves.
    pub(crate) fn matches_state(&self, state: &crate::app::AppState) -> bool {
        if self.project_file.as_deref() != state.current_project_path() {
            return false;
        }
        if self.session != state.authoring_session_id()
            || self.sequence != state.active_sequence_id()
        {
            return false;
        }
        let Some(sequence) = state.active_sequence() else {
            return false;
        };
        let matches = |bag: &mondrian_core::automation::PropertyBag, parameter| {
            bag.property_by_address(parameter).is_some_and(|(_, property)| {
                property.descriptor.schema == self.schema
                    && &self.original_property_value() == property.static_value()
            })
        };
        if let InspectorPropertyTarget::VideoTransition { transition_id, parameter } = &self.target
        {
            return state
                .selected_video_transition()
                .is_some_and(|selection| selection.transition_id == *transition_id)
                && state.video_transition_edit_available(*transition_id)
                && sequence
                    .video_transitions
                    .iter()
                    .find(|transition| transition.id == *transition_id)
                    .is_some_and(|transition| matches(&transition.properties, parameter));
        }
        let Some(clip_id) = self.target.clip_id() else {
            return false;
        };
        if state
            .primary_selected_clip()
            .is_none_or(|selection| selection.clip_id != clip_id)
            || sequence.clip_track_location(clip_id).is_none_or(|location| location.is_locked)
        {
            return false;
        }
        let Some(clip) = sequence.find_clip(clip_id) else {
            return false;
        };
        match &self.target {
            InspectorPropertyTarget::Clip { parameter, .. } => clip
                .content
                .basic_title()
                .is_some_and(|title| matches(&title.property_bag(), parameter)),
            InspectorPropertyTarget::Effect { effect_id, parameter, .. } => clip
                .effects
                .iter()
                .find(|effect| effect.id == *effect_id)
                .is_some_and(|effect| matches(&effect.properties, parameter)),
            InspectorPropertyTarget::Mask { mask_id, parameter, .. } => clip
                .mask(*mask_id)
                .is_some_and(|mask| !mask.locked && matches(&mask.properties, parameter)),
            InspectorPropertyTarget::VideoTransition { .. } => unreachable!("handled above"),
        }
    }

    pub(crate) fn matches_model(&self, model: &InspectorPanelModel) -> bool {
        self.target.property(model).is_some_and(|property| {
            property.schema == self.schema && self.original_property_value() == property.value
        })
    }
    pub(crate) fn author_action(&self, value: ParameterResourceReference) -> Option<Action> {
        self.write_property_action(self.property_value(value)?)
    }

    fn write_property_action(&self, value: PropertyValue) -> Option<Action> {
        if value == self.original_property_value() {
            return None;
        }
        Some(
            self.target.write_action(|parameter| ParameterValueWrite::Value {
                parameter,
                value,
            }),
        )
    }
}

/// The auxiliary color contract currently accepts file-backed, color-managed
/// pictures. Generated, audio-only and data-texture Assets need other resolvers.
pub(crate) fn visual_source_asset_is_admitted(asset: &mondrian_assets::AssetRecord) -> bool {
    matches!(
        asset.kind,
        mondrian_assets::AssetKind::Video | mondrian_assets::AssetKind::StillImage
    ) && !asset.interpretation.payload.is_non_color_data()
        && !asset.membership.is_retired()
        && asset.file_path().is_some()
}

/// Modal editing a resource reference without altering project or library state.
pub struct ResourceDialog {
    id: WidgetId,
    pub(crate) draft: ResourceDraft,
    pub(crate) pending_inspection: Option<crate::resource_inspection::InspectionTicket>,
    pub(crate) asset_catalog_revision: Option<ResourceAssetCatalogRevision>,
    assets: Vec<ResourceAssetChoice>,
    asset_search_keys: Vec<String>,
    visual_layers: Vec<visual_layers::VisualLayerChoice>,
    visual_author_generation: Option<u64>,
    error_key: Option<String>,
    localizer: Localizer,
    surface: DialogSurface,
    bounds: Rect,
    card: Rect,
    title: Label,
    kind: Dropdown,
    input: TextInput,
    choices: Dropdown,
    file: Button,
    folder: Button,
    error: Label,
    apply: Button,
    cancel: Button,
}
impl ResourceDialog {
    pub(crate) fn new(
        draft: ResourceDraft,
        label: String,
        assets: Vec<ResourceAssetChoice>,
        asset_catalog_revision: Option<ResourceAssetCatalogRevision>,
        locale: AppUiLocale,
    ) -> Self {
        let localizer = Localizer::new(locale).expect("bundled UI catalogs must be valid");
        let id = draft.id;
        let file_browse_message = draft.file_browse_message();
        let theme = mondrian_ui_theme::current_theme();
        let asset_search_keys = assets.iter().map(|asset| asset.label.to_lowercase()).collect();
        let mut dialog = Self {
            id: WidgetId::new(),
            draft,
            pending_inspection: None,
            asset_catalog_revision,
            assets,
            asset_search_keys,
            visual_layers: Vec::new(),
            visual_author_generation: None,
            error_key: None,
            surface: DialogSurface::new(Size::new(320.0, 340.0), Size::new(560.0, 340.0))
                .with_content_padding(2.0 * theme.spacing.md),
            bounds: Rect::ZERO,
            card: Rect::ZERO,
            title: Label::new(label)
                .popover_foreground()
                .with_font_size(theme.typography.heading_h3.font_size)
                .with_padding(0.0, 0.0),
            kind: Dropdown::new("", Vec::new()),
            input: TextInput::new(""),
            choices: Dropdown::new("", Vec::new()).with_max_visible_items(8),
            file: Button::new(localizer.text(file_browse_message)).on_click(Some(
                ResourceEditorAction::Browse { id, folder: false }.action(),
            )),
            folder: Button::new(localizer.text("resource-browse-folder")).on_click(Some(
                ResourceEditorAction::Browse { id, folder: true }.action(),
            )),
            error: Label::new("").wrapped().muted(),
            apply: Button::new(localizer.text("resource-apply"))
                .primary()
                .on_click(Some(ResourceEditorAction::Confirm { id }.action())),
            cancel: Button::new(localizer.text("resource-cancel"))
                .secondary()
                .on_click(Some(ResourceEditorAction::Cancel { id }.action())),
            localizer,
        };
        drop(theme);
        dialog.rebuild_controls(true);
        dialog
    }
    fn rebuild_controls(&mut self, replace_input: bool) {
        let id = self.draft.id;
        let items = [
            ResourceKind::Unbound,
            ResourceKind::ExternalFile,
            ResourceKind::ProjectAsset,
            ResourceKind::VisualLayer,
            ResourceKind::Uri,
        ]
        .into_iter()
        .filter(|kind| self.draft.allows_kind(*kind))
        .map(|kind| {
            MenuItem::new(
                self.localizer.text(self.draft.kind_message(kind)),
                ResourceEditorAction::Update { id, update: ResourceUpdate::Kind(kind) }.action(),
            )
            .checked(self.draft.kind == kind)
        })
        .collect();
        self.kind.set_model(
            self.localizer.text(self.draft.kind_message(self.draft.kind)),
            items,
        );
        if replace_input {
            let search = self.uses_choices();
            self.input = TextInput::new(self.localizer.text(self.draft.input_message()))
                .with_text(self.draft.text())
                .enabled(self.draft.input_enabled())
                .on_change(move |text| {
                    ResourceEditorAction::Update {
                        id,
                        update: if search {
                            ResourceUpdate::Search(text.to_owned())
                        } else {
                            ResourceUpdate::Text(text.to_owned())
                        },
                    }
                    .action()
                });
        }
        self.rebuild_choices();
        self.layout(self.bounds);
    }

    pub(crate) fn refresh_visual_layers(
        &mut self,
        state: &crate::app::AppState,
    ) -> mondrian_core::Result<()> {
        let generation = state.project_author_generation();
        if self.draft.is_visual_source() && self.visual_author_generation != Some(generation) {
            let clip_id = self.draft.target.clip_id().unwrap_or_else(ClipId::new);
            self.visual_layers = match state.active_sequence() {
                Some(sequence) if self.draft.is_timecode_media_clip() => {
                    let clock = sequence
                        .find_clip(clip_id)
                        .and_then(|clip| clip.content.basic_title())
                        .map(|title| title.timecode())
                        .transpose()?
                        .flatten();
                    let needs_timecode = clock.is_some_and(|clock| {
                        matches!(
                            clock.source,
                            mondrian_core::TitleTimecodeSource::Media { .. }
                        )
                    });
                    visual_layers::timecode_media_clip_choices(
                        sequence,
                        clip_id,
                        needs_timecode,
                    )
                }
                Some(sequence) => visual_layers::visual_layer_choices(
                    sequence,
                    state.sequences(),
                    clip_id,
                )?,
                None => Vec::new(),
            };
            self.visual_author_generation = Some(generation);
            self.rebuild_choices();
        }
        Ok(())
    }

    pub(crate) fn admits_visual_layer(&self, address: VisualLayerAddress) -> bool {
        self.visual_layers.iter().any(|choice| choice.address == address)
    }

    fn rebuild_choices(&mut self) {
        if self.draft.is_visual_layer_mode() {
            self.rebuild_visual_layer_choices();
        } else {
            self.rebuild_asset_choices();
        }
    }

    fn rebuild_visual_layer_choices(&mut self) {
        let id = self.draft.id;
        let query = self.draft.search.to_lowercase();
        let mut selected_label = None;
        let mut items = Vec::new();
        for choice in &self.visual_layers {
            let label = choice.label(&self.localizer);
            let selected = self.draft.visual_layer == Some(choice.address);
            if selected {
                selected_label = Some(label.clone());
            }
            if label.to_lowercase().contains(&query) {
                items.push(
                    MenuItem::new(
                        label,
                        ResourceEditorAction::Update {
                            id,
                            update: ResourceUpdate::VisualLayer(choice.address),
                        }
                        .action(),
                    )
                    .checked(selected),
                );
            }
        }
        if !query.is_empty() && items.is_empty() {
            self.set_error("visual-source-no-layers-match");
        } else if self.error_key.as_deref() == Some("visual-source-no-layers-match") {
            self.error_key = None;
            self.error.set_text(String::new());
        }
        let label = selected_label.unwrap_or_else(|| {
            self.localizer.text(if self.draft.visual_layer.is_some() {
                "visual-source-unavailable-layer"
            } else {
                "visual-source-select-layer"
            })
        });
        self.choices.set_model(label, items);
    }
    fn rebuild_asset_choices(&mut self) {
        let id = self.draft.id;
        let query = self.draft.search.to_lowercase();
        let items: Vec<_> = self
            .assets
            .iter()
            .enumerate()
            .filter(|(index, _)| self.asset_search_keys[*index].contains(&query))
            .map(|(_, asset)| {
                MenuItem::new(
                    asset.label.clone(),
                    ResourceEditorAction::Update { id, update: ResourceUpdate::Asset(asset.id) }
                        .action(),
                )
                .checked(self.draft.asset == Some(asset.id))
            })
            .collect();
        if self.draft.kind == ResourceKind::ProjectAsset && !query.is_empty() && items.is_empty() {
            self.set_error("resource-no-assets-match");
        } else if self.error_key.as_deref() == Some("resource-no-assets-match") {
            self.error_key = None;
            self.error.set_text(String::new());
        }
        let label =
            self.assets.iter().find(|asset| Some(asset.id) == self.draft.asset).map_or_else(
                || {
                    self.localizer.text(if self.draft.asset.is_some() {
                        "resource-unavailable-asset"
                    } else {
                        "resource-select-asset"
                    })
                },
                |asset| asset.label.clone(),
            );
        self.choices.set_model(label, items);
    }
    /// Refresh only library presentation, retaining the draft and input interaction.
    pub(crate) fn replace_asset_catalog(
        &mut self,
        revision: Option<ResourceAssetCatalogRevision>,
        assets: Vec<ResourceAssetChoice>,
    ) {
        self.asset_search_keys = assets.iter().map(|asset| asset.label.to_lowercase()).collect();
        self.assets = assets;
        self.asset_catalog_revision = revision;
        self.rebuild_choices();
    }
    pub(crate) fn apply_update(&mut self, update: ResourceUpdate) {
        self.clear_inspection();
        let replace_input = matches!(update, ResourceUpdate::Kind(_));
        let search = matches!(
            update,
            ResourceUpdate::Search(_) | ResourceUpdate::Asset(_) | ResourceUpdate::VisualLayer(_)
        );
        self.draft.update(update);
        self.error_key = None;
        self.error.set_text(String::new());
        if replace_input || search {
            self.rebuild_controls(replace_input);
        }
    }
    pub(crate) fn selected_path(&mut self, path: PathBuf) {
        self.clear_inspection();
        self.draft.file = Some(path.into());
        self.error_key = None;
        self.rebuild_controls(true);
        self.error.set_text(String::new());
    }
    pub(crate) fn begin_inspection(
        &mut self,
        ticket: crate::resource_inspection::InspectionTicket,
    ) {
        self.pending_inspection = Some(ticket);
        self.apply.set_enabled(false);
        self.set_error("resource-path-checking");
    }
    pub(crate) fn clear_inspection(&mut self) {
        self.pending_inspection = None;
        self.apply.set_enabled(true);
        if self.error_key.as_deref() == Some("resource-path-checking") {
            self.error_key = None;
            self.error.set_text(String::new());
        }
    }
    pub(crate) fn set_error(&mut self, key: &str) {
        self.error_key = Some(key.to_owned());
        let label = Label::new(self.localizer.text(key)).wrapped().with_padding(0.0, 0.0);
        self.error = if key == "resource-path-checking" {
            label.muted()
        } else {
            label.with_semantic_color(mondrian_ui_widgets::label::LabelColor::Destructive)
        };
    }

    pub(crate) fn set_locale(&mut self, locale: AppUiLocale, label: String) {
        self.title.set_text(label);
        if self.localizer.locale() == locale {
            return;
        }
        self.localizer = Localizer::new(locale).expect("bundled UI catalogs must be valid");
        self.file.set_label(self.localizer.text(self.draft.file_browse_message()));
        self.folder.set_label(self.localizer.text("resource-browse-folder"));
        self.apply.set_label(self.localizer.text("resource-apply"));
        self.cancel.set_label(self.localizer.text("resource-cancel"));
        self.input.set_placeholder(self.localizer.text(self.draft.input_message()));
        self.rebuild_controls(false);
        self.error.set_text(
            self.error_key
                .as_deref()
                .map_or_else(String::new, |key| self.localizer.text(key)),
        );
    }
    pub(crate) fn is_composing(&self) -> bool {
        self.input.is_composing()
    }
    fn uses_choices(&self) -> bool {
        self.draft.kind == ResourceKind::ProjectAsset || self.draft.is_visual_layer_mode()
    }
}
impl Widget for ResourceDialog {
    fn id(&self) -> WidgetId {
        self.id
    }
    fn measure(&self, _: LayoutConstraint) -> Size {
        self.surface.preferred_size()
    }
    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
        self.card = self.surface.card_rect(bounds);
        let area = self.surface.content_rect(self.card);
        let theme = mondrian_ui_theme::current_theme();
        let height = theme
            .spacing
            .interact_height
            .min(((area.height - 6.0 * theme.spacing.md) / 7.0).max(0.0));
        let gap = theme.spacing.md;
        let step = height + gap;
        self.title.layout(Rect::new(area.x, area.y, area.width, height));
        self.kind.layout(Rect::new(area.x, area.y + step, area.width, height));
        self.input.layout(Rect::new(area.x, area.y + 2.0 * step, area.width, height));
        self.choices.layout(Rect::new(area.x, area.y + 3.0 * step, area.width, height));
        let half = (area.width - gap) * 0.5;
        self.file.layout(Rect::new(area.x, area.y + 3.0 * step, half, height));
        self.folder.layout(Rect::new(
            area.x + half + gap,
            area.y + 3.0 * step,
            half,
            height,
        ));
        self.error.layout(Rect::new(
            area.x,
            area.y + 4.0 * step,
            area.width,
            2.0 * height,
        ));
        let bottom = area.y + area.height - height;
        let button_width = (3.0 * theme.spacing.inspector_field_height).min(half);
        self.apply.layout(Rect::new(
            area.x + area.width - button_width,
            bottom,
            button_width,
            height,
        ));
        self.cancel.layout(Rect::new(
            area.x + area.width - 2.0 * button_width - gap,
            bottom,
            button_width,
            height,
        ));
    }
    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        // Open popup hit targets win over fields beneath the popup.
        if self.kind.is_open() && self.kind.event(event, ctx) == EventResult::Handled {
            return EventResult::Handled;
        }
        if self.uses_choices()
            && self.choices.is_open()
            && self.choices.event(event, ctx) == EventResult::Handled
        {
            return EventResult::Handled;
        }
        if self.input.is_composing()
            && matches!(
                event,
                UiEvent::KeyDown { key: KeyCode::Enter | KeyCode::Escape, .. }
            )
        {
            self.input.event(event, ctx);
            return EventResult::Handled;
        }
        match event {
            UiEvent::KeyDown { key: KeyCode::Escape, .. } => {
                (ctx.dispatch)(ResourceEditorAction::Cancel { id: self.draft.id }.action());
                return EventResult::Handled;
            }
            UiEvent::KeyDown { key: KeyCode::Enter, .. } => {
                if self.pending_inspection.is_none() {
                    (ctx.dispatch)(ResourceEditorAction::Confirm { id: self.draft.id }.action());
                }
                return EventResult::Handled;
            }
            _ => {}
        }

        for index in 0..self.child_count() {
            if self
                .child_mut(index)
                .is_some_and(|child| child.event(event, ctx) == EventResult::Handled)
            {
                return EventResult::Handled;
            }
        }
        match event {
            UiEvent::MouseDown { position, .. }
                if self.surface.is_outside_card(self.card, *position) =>
            {
                EventResult::Handled
            }
            _ => EventResult::Ignored,
        }
    }
    fn paint(&self, ctx: &mut PaintContext) {
        self.surface.paint(self.bounds, self.card, ctx);
        if let Some(rect) = self.apply.accessibility_bounds() {
            self.surface.paint_action_divider(self.card, rect.y, ctx);
        }
        for index in 0..self.child_count() {
            if let Some(child) = self.child(index) {
                child.paint(ctx);
            }
        }
    }
    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }
    fn overlay_hit_test(&self, point: Point) -> bool {
        self.hit_test(point)
    }
    fn child_count(&self) -> usize {
        9
    }
    fn child(&self, index: usize) -> Option<&dyn Widget> {
        match index {
            0 => Some(&self.title),
            1 => Some(&self.kind),
            2 if self.draft.input_enabled() => Some(&self.input),
            3 if self.uses_choices() => Some(&self.choices),
            4 if self.draft.allows_browse(false) => Some(&self.file),
            5 if self.draft.allows_browse(true) => Some(&self.folder),
            6 => Some(&self.error),
            7 => Some(&self.cancel),
            8 => Some(&self.apply),
            _ => None,
        }
    }
    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        match index {
            0 => Some(&mut self.title),
            1 => Some(&mut self.kind),
            2 if self.draft.input_enabled() => Some(&mut self.input),
            3 if self.uses_choices() => Some(&mut self.choices),
            4 if self.draft.allows_browse(false) => Some(&mut self.file),
            5 if self.draft.allows_browse(true) => Some(&mut self.folder),
            6 => Some(&mut self.error),
            7 => Some(&mut self.cancel),
            8 => Some(&mut self.apply),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{AnimationTrackId, ParameterId, ParameterResourceContract};
    fn draft(reference: ParameterResourceReference) -> ResourceDraft {
        let schema = ParameterSchema::v1(
            ParameterId::new_static("test.resource"),
            PropertyValue::Resource(reference.clone()),
        )
        .with_cache_impact(mondrian_core::ParameterCacheImpact::Resource);
        ResourceDraft::new(
            InspectorPropertyTarget::Clip {
                clip_id: ClipId::new(),
                parameter: AnimationParameterAddress {
                    animation_track_id: AnimationTrackId::new(),
                    parameter_id: schema.parameter_id.clone(),
                },
            },
            reference,
            schema,
            None,
            None,
            Some(std::env::temp_dir().join("resource-unit.mdp")),
        )
    }

    fn visual_draft(reference: mondrian_core::VisualSourceReference) -> ResourceDraft {
        let schema = ParameterSchema::v1(
            ParameterId::new_static("test.visual_source"),
            PropertyValue::VisualSource(reference),
        );
        ResourceDraft::for_visual_source(
            InspectorPropertyTarget::Clip {
                clip_id: ClipId::new(),
                parameter: AnimationParameterAddress {
                    animation_track_id: AnimationTrackId::new(),
                    parameter_id: schema.parameter_id.clone(),
                },
            },
            reference,
            schema,
            None,
            None,
            None,
        )
    }

    #[test]
    fn an_existing_clip_or_sequence_reference_requires_an_explicit_clear() {
        for reference in [
            VisualSourceReference::Clip { clip_id: ClipId::new(), retime: Default::default() },
            VisualSourceReference::Sequence {
                sequence_id: SequenceId::new(),
                retime: Default::default(),
            },
        ] {
            let mut draft = visual_draft(reference);
            assert_eq!(draft.confirmed_visual_layer(), Ok(None));
            assert_eq!(
                draft.original_property_value(),
                PropertyValue::VisualSource(reference)
            );
            draft.update(ResourceUpdate::Kind(ResourceKind::Unbound));
            let clear = draft.confirmed_value().unwrap().unwrap();
            assert_eq!(
                draft.property_value(clear.clone()),
                Some(PropertyValue::VisualSource(VisualSourceReference::Unbound))
            );
            assert!(draft.author_action(clear).is_some());
        }
    }

    #[test]
    fn visual_source_picker_admits_typed_addresses_and_keeps_retime() {
        use mondrian_core::{VisualSourceBoundary, VisualSourceReference, VisualSourceRetime};
        let retime = VisualSourceRetime {
            time_offset: mondrian_core::TimelineTime::new(-1001, 24000).unwrap(),
            mode: VisualSourceBoundary::Transparent,
        };
        let original = AssetId::new();
        let mut input = visual_draft(VisualSourceReference::Asset { asset_id: original, retime });
        assert!(input.is_visual_source());
        assert!(input.allows_kind(ResourceKind::Unbound));
        assert!(input.allows_kind(ResourceKind::ProjectAsset));
        assert!(input.allows_kind(ResourceKind::VisualLayer));
        assert!(!input.allows_kind(ResourceKind::ExternalFile));
        assert!(!input.allows_kind(ResourceKind::Uri));
        assert!(!input.allows_browse(false));
        assert!(!input.allows_browse(true));
        assert_eq!(input.confirmed_value(), Ok(None));
        input.update(ResourceUpdate::Kind(ResourceKind::Uri));
        assert_eq!(input.kind, ResourceKind::ProjectAsset);
        let selected = AssetId::new();
        input.update(ResourceUpdate::Asset(selected));
        let value = input.confirmed_value().unwrap().unwrap();
        let Action::Custom { payload, .. } =
            input.author_action(value).expect("typed author write")
        else {
            panic!("canonical action");
        };
        let write: ClipWriteParameterValuesPayload = serde_json::from_value(payload).unwrap();
        let InspectorPropertyTarget::Clip { clip_id, .. } = input.target else {
            panic!("visual source target is Clip-scoped");
        };
        assert_eq!(write.clip_id, clip_id);
        assert_eq!(write.writes.len(), 1);
        let ParameterValueWrite::Value { value, .. } = &write.writes[0] else {
            panic!("value write");
        };
        assert_eq!(
            *value,
            PropertyValue::VisualSource(VisualSourceReference::Asset {
                asset_id: selected,
                retime,
            })
        );
        input.update(ResourceUpdate::Kind(ResourceKind::Unbound));
        let value = input.confirmed_value().unwrap().unwrap();
        assert_eq!(
            input.property_value(value),
            Some(PropertyValue::VisualSource(VisualSourceReference::Unbound))
        );
        input.update(ResourceUpdate::Kind(ResourceKind::ProjectAsset));
        assert_eq!(
            input.property_value(input.value().unwrap()),
            Some(PropertyValue::VisualSource(VisualSourceReference::Asset {
                asset_id: selected,
                retime
            }))
        );
    }

    #[test]
    fn visual_source_picker_defaults_new_sources_without_coercing_path_resources() {
        use mondrian_core::{VisualSourceReference, VisualSourceRetime};
        let mut input = visual_draft(VisualSourceReference::Unbound);
        input.update(ResourceUpdate::Kind(ResourceKind::ProjectAsset));
        assert_eq!(input.confirmed_value(), Err("resource-asset-required"));
        let selected = AssetId::new();
        input.update(ResourceUpdate::Asset(selected));
        assert_eq!(
            input.property_value(input.value().unwrap()),
            Some(PropertyValue::VisualSource(VisualSourceReference::Asset {
                asset_id: selected,
                retime: VisualSourceRetime::default()
            }))
        );
        assert!(input
            .author_action(ParameterResourceReference::ExternalFile {
                path: PathBuf::from("unexpected.png").into(),
            })
            .is_none());
        assert!(input
            .author_action(ParameterResourceReference::Uri {
                uri: "https://example.test/unexpected.png".into(),
            })
            .is_none());
        // Wrong schema families must not be accepted just because the selector
        // happens to hold an Asset ID.
        input.schema.value_type = mondrian_core::PropertyValueType::Resource;
        assert_eq!(input.value(), Err("resource-not-admitted"));
    }

    #[test]
    fn visual_source_picker_filters_audio_generated_and_data_assets() {
        use mondrian_assets::{AssetKind, AssetLibrary, AssetLibraryMembership};
        let root = tempfile::tempdir().unwrap();
        let library = AssetLibrary::open(root.path().join("library")).unwrap();
        let id = library.create_solid_color_asset(Some("classification fixture")).unwrap();
        let mut asset = library.get_asset(id).unwrap().unwrap();
        assert!(!visual_source_asset_is_admitted(&asset));
        asset.kind = AssetKind::Video;
        assert!(
            !visual_source_asset_is_admitted(&asset),
            "generated source is not file-backed"
        );
        asset.source = mondrian_core::AssetSource::File(root.path().join("picture.mov"));
        assert!(visual_source_asset_is_admitted(&asset));
        asset.kind = AssetKind::StillImage;
        assert!(visual_source_asset_is_admitted(&asset));
        asset.interpretation.payload =
            mondrian_core::timeline_data::AssetColorPayload::NonColorData;
        assert!(!visual_source_asset_is_admitted(&asset));
        asset.interpretation.payload =
            mondrian_core::timeline_data::AssetColorPayload::ColorManaged;
        asset.kind = AssetKind::Audio;
        assert!(!visual_source_asset_is_admitted(&asset));
        asset.kind = AssetKind::Video;
        asset.membership = AssetLibraryMembership::Retired { at: "fixture".into() };
        assert!(!visual_source_asset_is_admitted(&asset));
    }

    #[test]
    fn relative_confirmation_checks_resolved_limits_and_equivalent_noops() {
        let owner = std::env::temp_dir();
        let original =
            ParameterResourceReference::ExternalFile { path: owner.join("same.cube").into() };
        let mut input = draft(original);
        input.update(ResourceUpdate::Text("same.cube".into()));
        assert_eq!(
            input.confirmed_value(),
            Ok(None),
            "equivalent input adds no history or inspection"
        );
        let mut input = draft(ParameterResourceReference::Unbound);
        input.update(ResourceUpdate::Kind(ResourceKind::ExternalFile));
        input.update(ResourceUpdate::Text("short.cube".into()));
        input
            .schema
            .resource
            .as_mut()
            .expect("resource contract")
            .path
            .as_mut()
            .expect("path contract")
            .max_utf8_bytes = Some(11);
        assert!(input.value().is_ok(), "raw input fits the contract");
        assert_eq!(
            input.confirmed_value(),
            Err("resource-not-admitted"),
            "resolved path must also fit"
        );
        input
            .schema
            .resource
            .as_mut()
            .expect("resource contract")
            .path
            .as_mut()
            .expect("path contract")
            .max_utf8_bytes = None;
        input.project_file = None;
        assert_eq!(input.confirmed_value(), Err("resource-path-owner-required"));
    }

    #[test]
    fn external_path_selection_checks_new_intent_and_preserves_missing_original() {
        let checked = |draft: &ResourceDraft| {
            let value = draft.confirmed_value()?;
            if let Some(ParameterResourceReference::ExternalFile { path }) = &value {
                let contract =
                    draft.schema.resource.as_ref().expect("resource").path.expect("path");
                crate::resource_inspection::inspect_local_path(
                    path.native_path().expect("local draft"),
                )
                .validate(contract)?;
            }
            Ok(value)
        };
        let temp = tempfile::tempdir().expect("paths");
        let file = temp.path().join("输入🙂.cube");
        std::fs::write(&file, b"fixture").expect("file");
        let directory = temp.path().join("目录");
        std::fs::create_dir(&directory).expect("directory");
        let missing = temp.path().join("新目录").join("输出.cube");
        let mut input = draft(ParameterResourceReference::Unbound);
        input.schema.resource = Some(mondrian_core::ParameterResourceContract::external_path(
            ResourcePathKind::File,
            ResourcePathSelection::Existing,
        ));
        input.update(ResourceUpdate::Kind(ResourceKind::ExternalFile));
        assert_eq!(input.input_message(), "resource-path-existing");
        input.update(ResourceUpdate::Text(
            missing.to_str().expect("UTF-8").to_owned(),
        ));
        assert!(
            input.confirmed_value().is_ok(),
            "draft confirmation performs no filesystem check"
        );
        assert_eq!(checked(&input), Err("resource-path-missing"));
        input.update(ResourceUpdate::Text(
            directory.to_str().expect("UTF-8").to_owned(),
        ));
        assert_eq!(checked(&input), Err("resource-path-wrong-kind"));
        input.update(ResourceUpdate::Text(
            file.to_str().expect("UTF-8").to_owned(),
        ));
        assert_eq!(
            checked(&input),
            Ok(Some(ParameterResourceReference::ExternalFile {
                path: file.clone().into()
            }))
        );
        input
            .schema
            .resource
            .as_mut()
            .expect("contract")
            .path
            .as_mut()
            .expect("path")
            .selection = ResourcePathSelection::ExistingOrNew;
        input.update(ResourceUpdate::Text(
            missing.to_str().expect("UTF-8").to_owned(),
        ));
        assert_eq!(input.file_browse_message(), "resource-browse-existing-file");
        assert_eq!(input.input_message(), "resource-path-existing-or-new");
        assert!(checked(&input).is_ok());
        assert!(!missing.exists());
        assert!(!missing.parent().expect("parent").exists());
        input
            .schema
            .resource
            .as_mut()
            .expect("contract")
            .path
            .as_mut()
            .expect("path")
            .kind = ResourcePathKind::Directory;
        input.update(ResourceUpdate::Text(
            file.to_str().expect("UTF-8").to_owned(),
        ));
        assert_eq!(checked(&input), Err("resource-path-wrong-kind"));
        input.update(ResourceUpdate::Text(
            directory.to_str().expect("UTF-8").to_owned(),
        ));
        assert!(checked(&input).is_ok());
        let mut original = draft(ParameterResourceReference::ExternalFile { path: missing.into() });
        original.schema.resource = Some(mondrian_core::ParameterResourceContract::external_path(
            ResourcePathKind::File,
            ResourcePathSelection::Existing,
        ));
        assert_eq!(original.confirmed_value(), Ok(None));
    }

    #[test]
    fn resource_dialog_router_establishes_text_focus_and_respects_ime_shortcuts() {
        use mondrian_ui_core::tree::WidgetTreeView;
        use mondrian_ui_core::FocusManager;
        use mondrian_ui_events::EventRouter;
        use std::cell::RefCell;
        let _guard = crate::app_ui::test_utils::theme_test_guard();
        let draft = draft(ParameterResourceReference::Uri {
            uri: "https://example.test/original".to_owned(),
        });
        let draft_id = draft.id;
        let mut dialog = ResourceDialog::new(
            draft,
            "Resource".to_owned(),
            Vec::new(),
            None,
            AppUiLocale::EnUs,
        );
        dialog.layout(Rect::new(0.0, 0.0, 800.0, 600.0));
        let input_id = dialog.input.id();
        let area = dialog.surface.content_rect(dialog.card);
        let point = {
            let theme = mondrian_ui_theme::current_theme();
            Point::new(
                area.x + 12.0,
                area.y
                    + 2.0 * (theme.spacing.interact_height + theme.spacing.md)
                    + theme.spacing.interact_height * 0.5,
            )
        };
        let actions = RefCell::new(Vec::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut router = EventRouter::new(dialog.id());
        {
            let mut tree = WidgetTreeView::new(&mut dialog);
            for event in [
                UiEvent::MouseDown {
                    position: point,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                UiEvent::MouseUp {
                    position: point,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
            ] {
                router.route(event, &mut tree, &dispatch);
            }
            assert_eq!(
                router.focus_manager().focused_widget(),
                Some(input_id),
                "modal click must establish real keyboard focus on the editable leaf"
            );
            router.route(
                UiEvent::MouseDown {
                    position: point,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut tree,
                &dispatch,
            );
            assert_eq!(router.captured(), Some(input_id));
            router.route(
                UiEvent::MouseMove {
                    position: Point::new(area.x + area.width - 160.0, area.y + 270.0),
                    modifiers: Modifiers::none(),
                },
                &mut tree,
                &dispatch,
            );
            assert_eq!(
                router.captured(),
                Some(input_id),
                "normal siblings in the same overlay must not preempt text selection capture"
            );
            router.route(
                UiEvent::MouseUp {
                    position: point,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut tree,
                &dispatch,
            );
            assert_eq!(router.captured(), None);
            assert_eq!(router.take_diagnostics().overlay_capture_preemptions, 0);
            router.route(UiEvent::ImePreedit("候选".to_owned()), &mut tree, &dispatch);
            for modifiers in [Modifiers::none(), Modifiers::shift()] {
                router.route(
                    UiEvent::KeyDown { key: KeyCode::Tab, modifiers },
                    &mut tree,
                    &dispatch,
                );
                assert_eq!(
                    router.focus_manager().focused_widget(),
                    Some(input_id),
                    "IME Tab must retain the composing input"
                );
            }
            router.route(
                UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
                &mut tree,
                &dispatch,
            );
            assert!(
                actions.borrow().is_empty(),
                "IME Enter must not apply a resource"
            );
            router.route(
                UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
                &mut tree,
                &dispatch,
            );
            assert!(
                actions.borrow().is_empty(),
                "IME Escape must not cancel the dialog"
            );
            router.route(
                UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
                &mut tree,
                &dispatch,
            );
        }
        let actions = actions.borrow();
        assert_eq!(actions.len(), 1);
        let Action::Custom { payload, .. } = &actions[0] else {
            panic!("shell event");
        };
        let ResourceEditorAction::Confirm { id } =
            serde_json::from_value(payload.clone()).expect("confirm event")
        else {
            panic!("confirm");
        };
        assert_eq!(id, draft_id);
    }

    #[test]
    fn resource_draft_preserves_types_and_values_across_mode_changes() {
        for reference in [
            ParameterResourceReference::Unbound,
            ParameterResourceReference::ExternalFile {
                path: PathBuf::from("Unicode 文件 path with spaces.cube").into(),
            },
            ParameterResourceReference::Uri {
                uri: "https://example.test/文件?x=%20".to_owned()
            },
            ParameterResourceReference::ProjectAsset { asset_id: AssetId::new() },
        ] {
            let mut draft = draft(reference.clone());
            assert_eq!(draft.value().expect("original"), reference);
            assert!(draft.author_action(reference.clone()).is_none());
            let original_kind = draft.kind;
            draft.update(ResourceUpdate::Kind(ResourceKind::Unbound));
            assert_eq!(
                draft.value().expect("clear"),
                ParameterResourceReference::Unbound
            );
            draft.update(ResourceUpdate::Kind(original_kind));
            assert_eq!(draft.value().expect("restored draft"), reference);
        }
        assert_ne!(
            draft(ParameterResourceReference::Unbound).id,
            draft(ParameterResourceReference::Unbound).id
        );
    }

    #[test]
    fn foreign_resource_draft_retains_native_units_and_unchanged_confirmation_is_noop() {
        #[cfg(windows)]
        let path = mondrian_core::NativePath::from_unix_bytes(vec![47, 0xff, 46, 99, 117, 98, 101]);
        #[cfg(not(windows))]
        let path = mondrian_core::NativePath::from_windows_units(vec![
            67, 58, 92, 0xd800, 46, 99, 117, 98, 101,
        ]);
        assert!(path.native_path().is_err());
        let reference = ParameterResourceReference::ExternalFile { path };
        let mut input = draft(reference.clone());
        assert_eq!(input.value().expect("exact intent"), reference);
        assert_eq!(input.confirmed_value(), Ok(None));
        input.update(ResourceUpdate::Kind(ResourceKind::Unbound));
        input.update(ResourceUpdate::Kind(ResourceKind::ExternalFile));
        assert_eq!(input.value().expect("restored exact intent"), reference);
        assert_eq!(input.confirmed_value(), Ok(None));
    }

    #[test]
    fn unchanged_provider_reference_is_not_subject_to_new_input_validation() {
        let mut draft =
            draft(ParameterResourceReference::Uri { uri: "provider-owned-token".to_owned() });
        assert_eq!(draft.value(), Err("resource-uri-invalid"));
        assert_eq!(draft.confirmed_value(), Ok(None));
        draft.update(ResourceUpdate::Text("new invalid token".to_owned()));
        assert_eq!(draft.confirmed_value(), Err("resource-uri-invalid"));
        draft.update(ResourceUpdate::Kind(ResourceKind::Unbound));
        assert_eq!(
            draft.confirmed_value(),
            Ok(Some(ParameterResourceReference::Unbound))
        );
    }

    #[test]
    fn unavailable_original_asset_remains_visible_and_confirming_it_is_a_noop() {
        let _guard = crate::app_ui::test_utils::theme_test_guard();
        let reference = ParameterResourceReference::ProjectAsset { asset_id: AssetId::new() };
        let dialog = ResourceDialog::new(
            draft(reference),
            "Asset".to_owned(),
            Vec::new(),
            None,
            AppUiLocale::EnUs,
        );
        assert_eq!(dialog.choices.label(), "Unavailable asset");
        assert_eq!(dialog.draft.confirmed_value(), Ok(None));
    }

    #[test]
    fn resource_locale_refresh_preserves_draft_input_and_composition() {
        use mondrian_ui_core::tree::WidgetTreeView;
        use mondrian_ui_events::EventRouter;
        let _guard = crate::app_ui::test_utils::theme_test_guard();
        let reference =
            ParameterResourceReference::Uri { uri: "https://example.test/原始".to_owned() };
        let mut dialog = ResourceDialog::new(
            draft(reference.clone()),
            "Resource".to_owned(),
            Vec::new(),
            None,
            AppUiLocale::EnUs,
        );
        dialog.layout(Rect::new(0.0, 0.0, 800.0, 600.0));
        let input_id = dialog.input.id();
        let id = dialog.draft.id;
        let theme = mondrian_ui_theme::current_theme();
        let area = dialog.surface.content_rect(dialog.card);
        let point = Point::new(
            area.x + 12.0,
            area.y
                + 2.0 * (theme.spacing.interact_height + theme.spacing.md)
                + theme.spacing.interact_height * 0.5,
        );
        drop(theme);
        let mut router = EventRouter::new(dialog.id());
        {
            let mut tree = WidgetTreeView::new(&mut dialog);
            router.route(
                UiEvent::MouseDown {
                    position: point,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut tree,
                &|_| {},
            );
            router.route(
                UiEvent::MouseUp {
                    position: point,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut tree,
                &|_| {},
            );
            router.route(UiEvent::ImePreedit("输入中".to_owned()), &mut tree, &|_| {});
        }
        dialog.set_error("resource-uri-invalid");
        dialog.set_locale(AppUiLocale::ZhCn, "资源".to_owned());
        assert_eq!(dialog.input.id(), input_id);
        assert_eq!(dialog.draft.id, id);
        assert!(dialog.is_composing());
        assert_eq!(
            dialog.draft.value().expect("unchanged reference"),
            reference
        );
        assert_eq!(
            dialog.error.text(),
            Localizer::new(AppUiLocale::ZhCn).expect("catalog").text("resource-uri-invalid")
        );
        assert_eq!(dialog.title.text(), "资源");
        let ticket = crate::resource_inspection::InspectionTicket::new();
        dialog.begin_inspection(ticket);
        dialog.set_locale(AppUiLocale::EnUs, "Resource".to_owned());
        assert_eq!(dialog.pending_inspection, Some(ticket));
        assert_eq!(
            dialog.error.text(),
            dialog.localizer.text("resource-path-checking")
        );
        assert!(!dialog.apply.can_focus());
        dialog.clear_inspection();
        dialog.set_locale(AppUiLocale::ZhCn, "资源".to_owned());
        assert!(
            dialog.error.text().is_empty(),
            "withdrawn progress must not reappear after localization"
        );
        assert!(dialog.pending_inspection.is_none());
        assert!(dialog.apply.can_focus());
        assert!(dialog.is_composing());
        assert_eq!(dialog.input.id(), input_id);
    }
    #[test]
    fn resource_uri_validation_keeps_the_authored_spelling() {
        let mut draft = draft(ParameterResourceReference::Unbound);
        draft.update(ResourceUpdate::Kind(ResourceKind::Uri));
        for uri in [
            "https://example.test/path?x=%20",
            "urn:example:résumé",
            "mailto:user@example.test",
            "plugin://vendor/resource",
        ] {
            draft.update(ResourceUpdate::Text(uri.to_owned()));
            assert_eq!(
                draft.value().expect("absolute URI"),
                ParameterResourceReference::Uri { uri: uri.to_owned() }
            );
        }
        for uri in [
            "",
            "relative/path",
            "https://example.test/a b",
            "https://example.test/\npath",
            "https://example.test/%",
            "https://example.test/%ZZ",
            "https:\\example.test/path",
        ] {
            draft.update(ResourceUpdate::Text(uri.to_owned()));
            assert_eq!(draft.value(), Err("resource-uri-invalid"));
            assert_eq!(draft.uri, uri, "validation must retain editable draft");
        }
    }
    #[test]
    fn resource_dialog_obeys_provider_kinds_and_preserves_input_identity() {
        let mut draft = draft(ParameterResourceReference::Unbound);
        draft.schema.resource = Some(ParameterResourceContract::external_file(vec![
            "cube".to_owned()
        ]));
        for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn, AppUiLocale::Pseudo] {
            let _guard = crate::app_ui::test_utils::theme_test_guard();
            let mut dialog =
                ResourceDialog::new(draft.clone(), "LUT".to_owned(), Vec::new(), None, locale);
            assert_eq!(dialog.kind.items().len(), 2);
            dialog.apply_update(ResourceUpdate::Kind(ResourceKind::Uri));
            assert_eq!(dialog.draft.kind, ResourceKind::Unbound);
            dialog.apply_update(ResourceUpdate::Kind(ResourceKind::ExternalFile));
            assert!(dialog.child(4).is_some());
            assert!(dialog.child(5).is_none());
            let input_id = dialog.input.id();
            dialog.apply_update(ResourceUpdate::Text("Unicode.cube".to_owned()));
            assert_eq!(
                dialog.input.id(),
                input_id,
                "text updates must not replace focused input"
            );
            assert!(dialog.draft.value().is_ok());
            dialog.apply_update(ResourceUpdate::Text("wrong.txt".to_owned()));
            assert_eq!(dialog.draft.value(), Err("resource-not-admitted"));
        }
    }

    #[test]
    fn resource_asset_catalog_reconciles_search_and_retired_selection_in_place() {
        let _guard = crate::app_ui::test_utils::theme_test_guard();
        let selected = AssetId::new();
        let original = ParameterResourceReference::ProjectAsset { asset_id: selected };
        let mut dialog = ResourceDialog::new(
            draft(original.clone()),
            "Asset".to_owned(),
            vec![ResourceAssetChoice { id: selected, label: "Old name".to_owned() }],
            None,
            AppUiLocale::EnUs,
        );
        dialog.input.set_text("FILM".to_owned());
        dialog.apply_update(ResourceUpdate::Search("FILM".to_owned()));
        assert_eq!(
            dialog.error_key.as_deref(),
            Some("resource-no-assets-match")
        );
        let input = dialog.input.id();
        let choices = dialog.choices.id();
        let added = AssetId::new();
        dialog.replace_asset_catalog(
            None,
            vec![
                ResourceAssetChoice { id: selected, label: "Film renamed".to_owned() },
                ResourceAssetChoice { id: added, label: "Film new".to_owned() },
            ],
        );
        assert_eq!(dialog.input.id(), input);
        assert_eq!(dialog.choices.id(), choices);
        assert_eq!(dialog.input.text(), "FILM");
        assert_eq!(dialog.choices.items().len(), 2);
        assert_eq!(dialog.choices.label(), "Film renamed");
        assert!(dialog.error_key.is_none());
        assert_eq!(dialog.draft.value().expect("retained value"), original);
        dialog.replace_asset_catalog(
            None,
            vec![ResourceAssetChoice { id: added, label: "Film new".to_owned() }],
        );
        assert_eq!(dialog.choices.items().len(), 1);
        assert_eq!(dialog.choices.label(), "Unavailable asset");
        assert_eq!(
            dialog.draft.confirmed_value(),
            Ok(None),
            "unchanged original stays a no-op"
        );
        let action = dialog.choices.items()[0].action().expect("new asset choice");
        let Action::Custom { payload, .. } = action else {
            panic!("resource action")
        };
        let ResourceEditorAction::Update { update: ResourceUpdate::Asset(asset), .. } =
            serde_json::from_value(payload.clone()).expect("typed new asset action")
        else {
            panic!("asset selection")
        };
        assert_eq!(asset, added);
        dialog.apply_update(ResourceUpdate::Asset(added));
        assert_eq!(
            dialog.draft.confirmed_value(),
            Ok(Some(ParameterResourceReference::ProjectAsset {
                asset_id: added
            },))
        );
        assert_eq!(dialog.input.id(), input);
        assert_eq!(dialog.choices.id(), choices);
    }

    #[test]
    fn resource_asset_search_has_localized_empty_results_without_losing_selection() {
        let _guard = crate::app_ui::test_utils::theme_test_guard();
        let selected = AssetId::new();
        let original = ParameterResourceReference::ProjectAsset { asset_id: selected };
        let mut dialog = ResourceDialog::new(
            draft(original.clone()),
            "Asset".to_owned(),
            vec![
                ResourceAssetChoice {
                    id: selected,
                    label: "Film · folder A/Shared.mov".to_owned(),
                },
                ResourceAssetChoice {
                    id: AssetId::new(),
                    label: "Film · folder B/Shared.mov".to_owned(),
                },
            ],
            None,
            AppUiLocale::EnUs,
        );
        assert_eq!(dialog.choices.items().len(), 2);
        let input = dialog.input.id();
        dialog.apply_update(ResourceUpdate::Search("FOLDER B".to_owned()));
        assert_eq!(dialog.choices.items().len(), 1);
        assert_eq!(dialog.input.id(), input);
        dialog.apply_update(ResourceUpdate::Search("missing".to_owned()));
        assert!(dialog.choices.items().is_empty());
        assert_eq!(dialog.error.text(), "No assets match this search.");
        assert_eq!(dialog.draft.value().expect("retained selection"), original);
        dialog.set_locale(AppUiLocale::ZhCn, "素材".to_owned());
        assert_eq!(dialog.error.text(), "没有匹配的素材。");
        dialog.apply_update(ResourceUpdate::Search(String::new()));
        assert_eq!(dialog.choices.items().len(), 2);
        assert!(dialog.error.text().is_empty());
    }
}
