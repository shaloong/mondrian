//! Ordered, value-free part of one OpenFX DescribeInContext response.

use std::collections::{BTreeMap, BTreeSet};

use super::super::{
    invalid, valid_control_labels, valid_parameter_name, OpenFxHostError, MAX_PARAMETERS,
};
use serde::{Deserialize, Serialize};

/// One node of the native parameter tree, in native declaration order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenFxParameterLayoutItem {
    /// Native descriptor name. A leaf names a parameter or push button.
    pub name: String,
    /// Native Group name. None denotes the root.
    pub parent: Option<String>,
    /// Presentation metadata present only on Group descriptors.
    pub group: Option<OpenFxParameterGroup>,
}

/// A container descriptor with no parameter value or curve of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenFxParameterGroup {
    pub label: String,
    pub initially_open: bool,
    pub secret: bool,
    pub enabled: bool,
}

fn children(
    items: &[OpenFxParameterLayoutItem],
) -> BTreeMap<Option<&str>, Vec<&OpenFxParameterLayoutItem>> {
    let mut children: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for item in items {
        children.entry(item.parent.as_deref()).or_default().push(item);
    }
    children
}

/// Visit the ordered tree without a stack frame per plugin-declared group.
pub(crate) fn preorder(
    items: &[OpenFxParameterLayoutItem],
) -> Vec<(&OpenFxParameterLayoutItem, usize)> {
    let mut children = children(items);
    let mut pending = Vec::new();
    let mut result = Vec::with_capacity(items.len());
    if let Some(roots) = children.remove(&None) {
        pending.extend(roots.into_iter().rev().map(|item| (item, 0)));
    }
    while let Some((item, depth)) = pending.pop() {
        result.push((item, depth));
        if let Some(nested) = children.remove(&Some(item.name.as_str())) {
            pending.extend(nested.into_iter().rev().map(|child| (child, depth + 1)));
        }
    }
    result
}

pub(in crate::openfx_host) fn validate(
    items: &[OpenFxParameterLayoutItem],
    controls: &BTreeSet<&String>,
) -> Result<(), OpenFxHostError> {
    if items.is_empty() {
        return Ok(());
    }
    if items.len() > MAX_PARAMETERS {
        return Err(invalid("OpenFX Group layout exceeds the parameter limit"));
    }
    let mut names = BTreeSet::new();
    let mut groups = BTreeSet::new();
    let mut leaves = BTreeSet::new();
    for item in items {
        if !valid_parameter_name(&item.name) || !names.insert(&item.name) {
            return Err(invalid(
                "OpenFX Group layout has an invalid or duplicate name",
            ));
        }
        if let Some(group) = &item.group {
            if !valid_control_labels(&group.label, "") {
                return Err(invalid("OpenFX Group label is invalid"));
            }
            groups.insert(&item.name);
        } else {
            leaves.insert(&item.name);
        }
    }
    if &leaves != controls {
        return Err(invalid(
            "OpenFX Group layout does not match its parameter and button inventory",
        ));
    }
    if groups.is_empty()
        || items
            .iter()
            .any(|item| item.parent.as_ref().is_some_and(|parent| !groups.contains(parent)))
    {
        return Err(invalid("OpenFX Group layout names a missing parent Group"));
    }
    if preorder(items).len() != items.len() {
        return Err(invalid("OpenFX Group layout contains a parent cycle"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_hierarchy_checks_ownership_and_keeps_sibling_declaration_order() {
        let leaf = |name: &str, parent: Option<&str>| OpenFxParameterLayoutItem {
            name: name.to_owned(),
            parent: parent.map(str::to_owned),
            group: None,
        };
        let group = |name: &str, parent: Option<&str>| OpenFxParameterLayoutItem {
            group: Some(OpenFxParameterGroup {
                label: "Shared label".to_owned(),
                initially_open: true,
                secret: false,
                enabled: true,
            }),
            ..leaf(name, parent)
        };
        let mut items = vec![
            leaf("first", None),
            group("outer", None),
            leaf("second", None),
            group("inner", Some("outer")),
            leaf("third", Some("outer")),
            leaf("last", Some("inner")),
        ];
        let controls = BTreeSet::from([
            &items[0].name,
            &items[2].name,
            &items[4].name,
            &items[5].name,
        ]);
        validate(&items, &controls).unwrap();
        let ordered = preorder(&items)
            .into_iter()
            .map(|(item, depth)| (item.name.as_str(), depth))
            .collect::<Vec<_>>();
        assert_eq!(
            ordered,
            [
                ("first", 0),
                ("outer", 0),
                ("inner", 1),
                ("last", 2),
                ("third", 1),
                ("second", 0),
            ]
        );
        let controls = controls.into_iter().cloned().collect::<Vec<_>>();
        let controls = controls.iter().collect();
        for wrong_parent in ["outer", "inner", "first", "missing"] {
            items[1].parent = Some(wrong_parent.to_owned());
            assert!(validate(&items, &controls).is_err(), "{wrong_parent}");
        }
        items[1].parent = None;
        items.pop();
        assert!(validate(&items, &controls).is_err());
    }
}
