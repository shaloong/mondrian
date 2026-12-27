//! Inspector-only state for a definition's ordered parameter tree.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use mondrian_core::{ClipId, EffectId, VideoTransitionId};
use mondrian_editor_state::Action;
use mondrian_effects::effect::{
    EffectButtonDescription, EffectInspectorEntry, EffectInspectorGroup, EffectInspectorItem,
};
use mondrian_effects::{EffectProcessorParameterPresentation, EffectProcessorPresentationTarget};
use serde::{Deserialize, Serialize};

use super::InspectorEffectPropertyModel;
use crate::app::ui_actions::APP_SHELL_NAMESPACE;

pub(in crate::app_ui) const TOGGLE_EFFECT_GROUP: &str = "toggle-effect-group";

#[derive(Serialize, Deserialize)]
pub(in crate::app_ui) struct ToggleEffectGroup {
    pub owner: InspectorEffectOwner,
    pub group_id: String,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(in crate::app_ui) enum InspectorEffectOwner {
    Effect {
        clip_id: ClipId,
        effect_id: EffectId,
    },
    VideoTransition(VideoTransitionId),
}

impl ToggleEffectGroup {
    pub(in crate::app_ui) fn action(self) -> Action {
        Action::Custom {
            namespace: APP_SHELL_NAMESPACE.to_owned(),
            name: TOGGLE_EFFECT_GROUP.to_owned(),
            payload: serde_json::to_value(self)
                .expect("effect group action has serializable fields"),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Item {
    Group(usize),
    Property(usize),
    Button { index: usize, enabled: bool },
}

#[derive(Debug, Clone, Copy)]
struct Row {
    depth: usize,
    item: Item,
}

#[derive(Debug, Clone)]
pub(in crate::app_ui) struct InspectorEffectGroups {
    definition: Arc<[EffectInspectorEntry]>,
    rows: Vec<Row>,
    toggled: BTreeSet<usize>,
    observed_groups: Option<BTreeMap<String, GroupPresentation>>,
}

pub(super) enum VisibleEffectRow<'a> {
    Group {
        index: usize,
        group: &'a EffectInspectorGroup,
        expanded: bool,
    },
    Property(usize),
    Button {
        index: usize,
        enabled: bool,
    },
}

/// Each active ancestor knows the row to remove if its subtree has no controls.
struct GroupScope {
    heading: Option<usize>,
    enabled: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct GroupPresentation {
    enabled: Option<bool>,
    secret: Option<bool>,
}

impl GroupPresentation {
    fn is_secret(self, group: &EffectInspectorGroup) -> bool {
        self.secret.unwrap_or(group.secret)
    }

    fn allows_edit(self, group: &EffectInspectorGroup) -> bool {
        !self.is_secret(group) && self.enabled.unwrap_or(group.enabled)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GroupPresentationChange {
    Unchanged,
    Editability,
    Visibility,
}

/// Resolve the same enclosing Groups for an edit addressed independently of
/// the current Inspector view, for example a queued action during a refresh.
pub(in crate::app_ui) fn enclosing_groups_allow_edit(
    layout: Option<&[EffectInspectorEntry]>,
    presentation: &[EffectProcessorParameterPresentation],
    is_target: impl FnMut(&EffectInspectorItem) -> bool,
) -> bool {
    let Some(layout) = layout else {
        return true;
    };
    layout_allows_edit(layout, is_target, |id| {
        presentation.iter().find_map(|row| match &row.target {
            EffectProcessorPresentationTarget::Group(group) if group == id => {
                Some(GroupPresentation { enabled: row.enabled, secret: row.group_secret })
            }
            _ => None,
        })
    })
}

fn layout_allows_edit(
    layout: &[EffectInspectorEntry],
    mut is_target: impl FnMut(&EffectInspectorItem) -> bool,
    presentation: impl Fn(&str) -> Option<GroupPresentation>,
) -> bool {
    let Some(index) = layout.iter().position(|entry| is_target(&entry.item)) else {
        return true;
    };
    let mut depth = layout[index].depth;
    for entry in layout[..index].iter().rev() {
        if depth == 0 {
            break;
        }
        if entry.depth < depth
            && let EffectInspectorItem::Group(group) = &entry.item
        {
            if !presentation(&group.id).unwrap_or_default().allows_edit(group) {
                return false;
            }
            depth = entry.depth;
        }
    }
    true
}

impl GroupScope {
    fn finish(self, rows: &mut Vec<Row>) {
        if self.heading.is_some_and(|heading| rows.len() == heading + 1) {
            rows.pop();
        }
    }
}

impl InspectorEffectGroups {
    pub(super) fn project(
        definition: Arc<[EffectInspectorEntry]>,
        properties: &mut [InspectorEffectPropertyModel],
        buttons: &[EffectButtonDescription],
    ) -> Self {
        let mut projection = Self {
            definition,
            rows: Vec::new(),
            toggled: BTreeSet::new(),
            observed_groups: None,
        };
        projection.rebuild_rows(properties, buttons);
        projection
    }

    pub(super) fn rebuild_rows(
        &mut self,
        properties: &mut [InspectorEffectPropertyModel],
        buttons: &[EffectButtonDescription],
    ) {
        let mut property_indexes: BTreeMap<_, _> = properties
            .iter()
            .enumerate()
            .map(|(index, property)| (property.address.parameter_id.clone(), index))
            .collect();
        let mut button_indexes: BTreeMap<_, _> = buttons
            .iter()
            .enumerate()
            .map(|(index, button)| (button.name.as_str(), index))
            .collect();
        let mut groups: Vec<GroupScope> = Vec::new();
        let mut rows = Vec::new();

        for (entry, node) in self.definition.iter().enumerate() {
            while groups.len() > node.depth {
                groups.pop().unwrap().finish(&mut rows);
            }
            let parent_visible = groups.last().is_none_or(|group| group.heading.is_some());
            let parent_enabled = groups.last().is_none_or(|group| group.enabled);
            let depth = groups.len();
            let item = match &node.item {
                EffectInspectorItem::Group(group) => {
                    let current = self.group_presentation(&group.id);
                    let heading =
                        (parent_visible && !current.is_secret(group)).then_some(rows.len());
                    groups.push(GroupScope {
                        heading,
                        enabled: parent_enabled && current.allows_edit(group),
                    });
                    heading.map(|_| Item::Group(entry))
                }
                EffectInspectorItem::Parameter(id) => {
                    property_indexes.remove(id).and_then(|index| {
                        // Independent of the live enabled flag for the leaf itself.
                        properties[index].group_disabled = !parent_visible || !parent_enabled;
                        parent_visible.then_some(Item::Property(index))
                    })
                }
                EffectInspectorItem::Button(name) => {
                    button_indexes.remove(name.as_str()).and_then(|index| {
                        parent_visible.then_some(Item::Button { index, enabled: parent_enabled })
                    })
                }
            };
            if let Some(item) = item {
                rows.push(Row { depth, item });
            }
        }
        while let Some(group) = groups.pop() {
            group.finish(&mut rows);
        }
        // Host-authored controls, such as Retimer time mapping, remain available.
        let mut unmatched_buttons: Vec<_> = button_indexes.into_values().collect();
        unmatched_buttons.sort_unstable();
        rows.extend(unmatched_buttons.into_iter().map(|index| Row {
            depth: 0,
            item: Item::Button { index, enabled: true },
        }));
        let mut unmatched_properties: Vec<_> = property_indexes.into_values().collect();
        unmatched_properties.sort_unstable();
        rows.extend(
            unmatched_properties
                .into_iter()
                .map(|index| Row { depth: 0, item: Item::Property(index) }),
        );

        self.rows = rows;
    }

    fn group_presentation(&self, id: &str) -> GroupPresentation {
        self.observed_groups
            .as_ref()
            .and_then(|rows| rows.get(id))
            .copied()
            .unwrap_or_default()
    }

    /// Complete receipts replace the previous deltas. In particular, an
    /// empty receipt restores both flags to their descriptor defaults.
    pub(super) fn observe_presentation(
        &mut self,
        rows: &[EffectProcessorParameterPresentation],
    ) -> GroupPresentationChange {
        let observed = rows.iter().filter_map(|row| {
            let EffectProcessorPresentationTarget::Group(id) = &row.target else {
                return None;
            };
            Some((
                id,
                GroupPresentation { enabled: row.enabled, secret: row.group_secret },
            ))
        });
        let count = observed.clone().count();
        if let Some(old) = &self.observed_groups
            && old.len() == count
            && observed.clone().all(|(id, value)| old.get(id) == Some(&value))
        {
            return GroupPresentationChange::Unchanged;
        }
        let secret_count = observed.clone().filter(|(_, flags)| flags.secret.is_some()).count();
        let old_secret_count = self
            .observed_groups
            .iter()
            .flat_map(|old| old.values())
            .filter(|flags| flags.secret.is_some())
            .count();
        let visibility_changed = secret_count != old_secret_count
            || observed.clone().any(|(id, flags)| {
                flags.secret.is_some() && self.group_presentation(id).secret != flags.secret
            });
        let editability_changed =
            count != 0 || self.observed_groups.as_ref().is_some_and(|old| !old.is_empty());
        self.observed_groups = Some(observed.map(|(id, flags)| (id.clone(), flags)).collect());
        if visibility_changed {
            GroupPresentationChange::Visibility
        } else if editability_changed {
            GroupPresentationChange::Editability
        } else {
            GroupPresentationChange::Unchanged
        }
    }

    pub(super) fn apply_enabled(
        &mut self,
        properties: &mut [InspectorEffectPropertyModel],
        mut button_changed: impl FnMut(usize, bool),
    ) {
        let mut ancestors: Vec<bool> = Vec::new();
        for row in &mut self.rows {
            ancestors.truncate(row.depth);
            let parent_enabled = ancestors.last().copied().unwrap_or(true);
            match &mut row.item {
                Item::Group(index) => {
                    let EffectInspectorItem::Group(group) = &self.definition[*index].item else {
                        unreachable!("Inspector Group rows reference Group entries");
                    };
                    let current = self
                        .observed_groups
                        .as_ref()
                        .and_then(|rows| rows.get(&group.id))
                        .copied()
                        .unwrap_or_default();
                    ancestors.push(parent_enabled && current.allows_edit(group));
                }
                Item::Property(index) => properties[*index].group_disabled = !parent_enabled,
                Item::Button { index, enabled } if *enabled != parent_enabled => {
                    *enabled = parent_enabled;
                    button_changed(*index, parent_enabled);
                }
                Item::Button { .. } => {}
            }
        }
    }

    pub(super) fn retain_presentation(
        &mut self,
        previous: &Self,
        properties: &mut [InspectorEffectPropertyModel],
        buttons: &[EffectButtonDescription],
    ) {
        if self.observed_groups.is_none() && Arc::ptr_eq(&self.definition, &previous.definition) {
            self.observed_groups.clone_from(&previous.observed_groups);
            if self.observed_groups.is_some() {
                self.rebuild_rows(properties, buttons);
            }
        }
    }

    fn group(&self, index: usize) -> &EffectInspectorGroup {
        let EffectInspectorItem::Group(group) = &self.definition[index].item else {
            unreachable!("Inspector Group rows only reference Group entries");
        };
        group
    }

    pub(in crate::app_ui) fn toggle(&mut self, id: &str) -> bool {
        let Some(index) = self.visible_rows().find_map(|(_, row)| match row {
            VisibleEffectRow::Group { index, group, .. } if group.id == id => Some(index),
            _ => None,
        }) else {
            return false;
        };
        if !self.toggled.remove(&index) {
            self.toggled.insert(index);
        }
        true
    }

    pub(super) fn retain_expansion(&mut self, previous: &Self) {
        if Arc::ptr_eq(&self.definition, &previous.definition) {
            self.toggled.clone_from(&previous.toggled);
        }
    }

    pub(super) fn visible_rows(&self) -> impl Iterator<Item = (usize, VisibleEffectRow<'_>)> {
        let mut collapsed_depth = None;
        self.rows.iter().filter_map(move |row| {
            if collapsed_depth.is_some_and(|depth| row.depth > depth) {
                return None;
            }
            collapsed_depth = None;
            let item = match row.item {
                Item::Group(index) => {
                    let group = self.group(index);
                    let expanded = group.initially_open ^ self.toggled.contains(&index);
                    if !expanded {
                        collapsed_depth = Some(row.depth);
                    }
                    VisibleEffectRow::Group { index, group, expanded }
                }
                Item::Property(index) => VisibleEffectRow::Property(index),
                Item::Button { index, enabled } => VisibleEffectRow::Button { index, enabled },
            };
            Some((row.depth, item))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_ui::localization::{AppUiLocale, Localizer};
    use mondrian_core::automation::{AnimatedProperty, PropertyDescriptor, PropertyValue};
    use mondrian_core::{ParameterId, TimelineTime};

    #[test]
    fn preserves_order_expansion_and_editability_through_reprojection() {
        let localizer = Localizer::new(AppUiLocale::EnUs).unwrap();
        let property = |name: &str| {
            let id = ParameterId::new(format!("test.{name}")).unwrap();
            let descriptor = PropertyDescriptor::try_new(name, name, PropertyValue::Double(1.0))
                .unwrap()
                .with_parameter_id(id);
            super::super::inspector_property_model(
                name,
                &AnimatedProperty::from_descriptor(descriptor),
                TimelineTime::ZERO,
                &localizer,
            )
        };
        let mut properties = [
            property("second"),
            property("first"),
            property("hidden"),
            property("host"),
        ];
        let parameter = |name: &str, depth| EffectInspectorEntry {
            depth,
            item: EffectInspectorItem::Parameter(ParameterId::new(format!("test.{name}")).unwrap()),
        };
        let group = |id: &str, depth, initially_open, secret, enabled| EffectInspectorEntry {
            depth,
            item: EffectInspectorItem::Group(EffectInspectorGroup {
                id: id.into(),
                label: "Same label".into(),
                initially_open,
                secret,
                enabled,
            }),
        };
        let buttons = [EffectButtonDescription {
            name: "command".into(),
            label: "Command".into(),
            enabled: true,
        }];
        let layout: Arc<[_]> = vec![
            parameter("first", 0),
            group("parent", 0, true, false, false),
            group("nested", 1, false, false, true),
            parameter("second", 2),
            EffectInspectorEntry {
                depth: 1,
                item: EffectInspectorItem::Button("command".into()),
            },
            group("secret", 0, true, true, true),
            parameter("hidden", 1),
            group("empty", 0, true, false, true),
        ]
        .into();
        let mut projected =
            InspectorEffectGroups::project(layout.clone(), &mut properties, &buttons);
        let rows = |groups: &InspectorEffectGroups| {
            groups
                .visible_rows()
                .map(|(depth, row)| match row {
                    VisibleEffectRow::Group { group, expanded, .. } => {
                        format!("{depth}:{}:{expanded}", group.id)
                    }
                    VisibleEffectRow::Property(index) => format!("{depth}:property:{index}"),
                    VisibleEffectRow::Button { index, enabled } => {
                        format!("{depth}:button:{index}:{enabled}")
                    }
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            rows(&projected),
            [
                "0:property:1",
                "0:parent:true",
                "1:nested:false",
                "1:button:0:false",
                "0:property:3",
            ]
        );
        properties[0].native_enabled = Some(true);
        assert!(!properties[0].is_enabled());
        for (property, allowed) in [
            (&properties[0], false),
            (&properties[1], true),
            (&properties[2], false),
            (&properties[3], true),
        ] {
            let parameter = &property.address.parameter_id;
            assert_eq!(
                layout_allows_edit(
                    &layout,
                    |entry| {
                        matches!(entry, EffectInspectorItem::Parameter(id) if id == parameter)
                    },
                    |_| None
                ),
                allowed
            );
        }
        assert!(!layout_allows_edit(
            &layout,
            |entry| { matches!(entry, EffectInspectorItem::Button(name) if name == "command") },
            |_| None
        ));
        assert!(!properties[2].is_enabled());
        assert!(properties[1].is_enabled());
        assert!(projected.toggle("nested"));
        assert_eq!(rows(&projected)[3], "2:property:0");
        assert!(projected.toggle("parent"));
        assert!(
            !projected.toggle("nested"),
            "a hidden group has no current control"
        );
        assert!(!projected.toggle("secret"));
        assert!(!projected.toggle("empty"));

        let mut refreshed = InspectorEffectGroups::project(layout, &mut properties, &buttons);
        refreshed.retain_expansion(&projected);
        assert_eq!(
            rows(&refreshed),
            ["0:property:1", "0:parent:false", "0:property:3"]
        );
        assert!(refreshed.toggle("parent"));
        assert_eq!(rows(&refreshed)[3], "2:property:0");

        let changed_group = EffectProcessorParameterPresentation {
            target: EffectProcessorPresentationTarget::Group("parent".to_owned()),
            enabled: Some(true),
            group_secret: None,
            show_time_marker: None,
            options: Box::default(),
        };
        assert_eq!(
            refreshed.observe_presentation(std::slice::from_ref(&changed_group)),
            GroupPresentationChange::Editability
        );
        let mut button_events = Vec::new();
        refreshed.apply_enabled(&mut properties, |index, enabled| {
            button_events.push((index, enabled))
        });
        assert!(properties[0].is_enabled());
        assert!(!properties[2].is_enabled(), "secret Group stays hidden");
        assert_eq!(button_events, [(0, true)]);
        assert_eq!(
            refreshed.observe_presentation(std::slice::from_ref(&changed_group)),
            GroupPresentationChange::Unchanged
        );

        let mut pending =
            InspectorEffectGroups::project(refreshed.definition.clone(), &mut properties, &buttons);
        pending.retain_presentation(&refreshed, &mut properties, &buttons);
        assert!(properties[0].is_enabled(), "no exact receipt yet");
        assert_eq!(
            pending.observe_presentation(&[]),
            GroupPresentationChange::Editability,
            "complete empty receipt restores defaults"
        );
        pending.apply_enabled(&mut properties, |index, enabled| {
            button_events.push((index, enabled))
        });
        assert!(!properties[0].is_enabled());
        assert_eq!(button_events, [(0, true), (0, false)]);

        pending.retain_expansion(&refreshed);
        let visibility = [
            EffectProcessorParameterPresentation {
                target: EffectProcessorPresentationTarget::Group("parent".into()),
                enabled: Some(true),
                group_secret: Some(true),
                show_time_marker: None,
                options: Box::default(),
            },
            EffectProcessorParameterPresentation {
                target: EffectProcessorPresentationTarget::Group("secret".into()),
                enabled: None,
                group_secret: Some(false),
                show_time_marker: None,
                options: Box::default(),
            },
        ];
        assert_eq!(
            pending.observe_presentation(&visibility),
            GroupPresentationChange::Visibility
        );
        pending.rebuild_rows(&mut properties, &buttons);
        assert_eq!(
            rows(&pending),
            [
                "0:property:1",
                "0:secret:true",
                "1:property:2",
                "0:property:3"
            ]
        );
        assert!(!properties[0].is_enabled());
        assert!(properties[2].is_enabled());
        for (property, allowed) in [(&properties[0], false), (&properties[2], true)] {
            assert_eq!(
                enclosing_groups_allow_edit(Some(&pending.definition), &visibility, |entry| {
                    matches!(entry, EffectInspectorItem::Parameter(id) if id == &property.address.parameter_id)
                }),
                allowed,
            );
        }
        assert_eq!(
            pending.observe_presentation(&[]),
            GroupPresentationChange::Visibility
        );
        pending.rebuild_rows(&mut properties, &buttons);
        assert_eq!(rows(&pending)[3], "2:property:0");
        assert!(!properties[2].is_enabled());
    }
}
