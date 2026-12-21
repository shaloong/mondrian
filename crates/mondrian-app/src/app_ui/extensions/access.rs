//! Admission belongs to an activation. Keep the missing permissions for a
//! rejected command, never its executable plan or a second copy of grants.
use super::{
    manifest::{Installed, Package, Permission},
    plan::Plan,
};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, thiserror::Error)]
pub(super) enum AccessError {
    #[error("stale extension request")]
    Stale,
    #[error("inactive extension")]
    Inactive,
    #[error("{command} requires {missing:?}")]
    Denied {
        command: String,
        missing: Vec<Permission>,
    },
}

#[derive(Default)]
pub(super) struct Plans {
    admitted: BTreeMap<String, Result<Plan, Vec<Permission>>>,
    // Retain only declarative provider requirements for review even when a
    // package is disabled or lacks user grants. No executable denied plan.
    runtimes: BTreeMap<String, Arc<super::manifest::RuntimeTransform>>,
}

impl Plans {
    pub(super) fn admit(&mut self, key: String, item: &Installed, plan: Plan) {
        if let Some(super::plan::Program::Provider(runtime)) = &plan.program {
            self.runtimes.insert(key.clone(), runtime.clone());
        }
        if !item.enabled {
            return;
        }
        let missing: Vec<_> = plan.permissions.iter().copied().filter(|p| !item.has(*p)).collect();
        self.admitted.insert(
            key,
            if missing.is_empty() {
                Ok(plan)
            } else {
                Err(missing)
            },
        );
    }

    // UI projections need only executable entries. A missing key may also be
    // a window, so dispatch must distinguish denial from absence.
    pub(super) fn get(&self, key: &str) -> Option<&Plan> {
        self.admitted.get(key)?.as_ref().ok()
    }

    pub(super) fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub(super) fn runtime(&self, key: &str) -> Option<&super::manifest::RuntimeTransform> {
        self.runtimes.get(key).map(Arc::as_ref)
    }

    pub(super) fn resolve(&self, key: &str) -> Result<Option<&Plan>, AccessError> {
        self.admitted.get(key).map(Result::as_ref).transpose().map_err(|missing| {
            AccessError::Denied { command: key.to_owned(), missing: missing.clone() }
        })
    }

    pub(super) fn blocked<'a>(
        &'a self,
        package: &'a Package,
    ) -> impl Iterator<Item = (&'a str, &'a [Permission])> {
        package.commands.iter().filter_map(move |command| {
            let key = format!("{}#{}", package.id, command.id);
            let missing = self.admitted.get(&key)?.as_ref().err()?;
            Some((command.id.as_str(), missing.as_slice()))
        })
    }

    #[cfg(test)]
    pub(super) fn keys(&self) -> impl Iterator<Item = &String> {
        self.admitted.iter().filter_map(|(key, entry)| entry.is_ok().then_some(key))
    }
}
