//! Only user bindings to published top-level commands and windows. The
//! router holds a contribution key and generation, never an editing target.
use super::{current, Action, AppState, Slot, Snapshot, Uuid, NAMESPACE};

fn global(slots: &[Slot]) -> bool {
    slots.iter().any(|s| matches!(s, Slot::Edit | Slot::View | Slot::Window))
}

fn commands(p: &super::manifest::Package) -> impl Iterator<Item = &super::manifest::Command> {
    p.commands.iter().filter(|c| global(&c.menus))
}

fn windows(p: &super::manifest::Package) -> impl Iterator<Item = &super::manifest::Window> {
    p.windows.iter().filter(|w| global(&w.menus))
}

impl Snapshot {
    fn shortcut_enabled(&self, key: &str) -> Option<bool> {
        let (owner, local) = key.split_once('#')?;
        let item = self.inventory.find(owner)?;
        if commands(&item.package).any(|c| c.id == local) {
            return Some(item.enabled && self.command_available(key));
        }
        windows(&item.package)
            .find(|w| w.id == local)
            .map(|w| item.enabled && self.window_available(&item.package, w))
    }
}

pub(in crate::app_ui) fn token() -> Option<Uuid> {
    current().map(|s| s.token)
}

// Keep user preferences across disable/re-enable without registering a key.
pub(in crate::app_ui) fn installed(key: &str) -> bool {
    current().is_some_and(|s| s.shortcut_enabled(key).is_some())
}

pub(in crate::app_ui) fn entries() -> Vec<(String, String)> {
    let Some(snapshot) = current() else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for item in snapshot.inventory.packages.iter().filter(|i| i.enabled) {
        let p = &item.package;
        for command in commands(p) {
            let key = format!("{}#{}", p.id, command.id);
            if snapshot.command_available(&key) {
                rows.push((key, command.title.clone()));
            }
        }
        rows.extend(
            windows(p)
                .filter(|w| snapshot.window_available(p, w))
                .map(|w| (format!("{}#{}", p.id, w.id), w.title.clone())),
        );
    }
    rows
}

pub(in crate::app_ui) fn action(key: &str) -> Option<Action> {
    let snapshot = current()?;
    snapshot.shortcut_enabled(key)?.then(|| Action::Custom {
        namespace: NAMESPACE.into(),
        name: "shortcut".into(),
        payload: serde_json::json!([snapshot.token, key]),
    })
}

// Resolve keys before dispatch begins. A prior edit in the same batch
// must invalidate the target rather than retargeting the command.
pub(in crate::app_ui) fn bind(action: &mut Action, state: &AppState) -> bool {
    let Action::Custom { namespace, name, payload } = action else {
        return true;
    };
    if namespace != NAMESPACE || name != "shortcut" {
        return true;
    }
    let Ok((token, key)) = serde_json::from_value::<(Uuid, String)>(payload.take()) else {
        return false;
    };
    let Some(snapshot) = current() else {
        return false;
    };
    if token != snapshot.token || snapshot.shortcut_enabled(&key) != Some(true) {
        return false;
    }
    *action = snapshot.action(state, key, None);
    true
}

pub(in crate::app_ui) fn menu_key(action: &Action) -> Option<&str> {
    match action {
        Action::Custom { namespace, name, payload }
            if namespace == NAMESPACE && name == "invoke" =>
        {
            payload.get("key")?.as_str()
        }
        _ => None,
    }
}
