//! Permission controls and consent. A temporary decision is scoped to
//! one activation lineage. Only saved decisions can change installation state.
use super::*;

#[derive(Serialize, Deserialize, Clone, Copy)]
pub(super) enum Temporary {
    Grant(Permission),
    Project(Permission),
    Revoke(Option<Permission>),
}

impl Manager {
    pub(super) fn review_temporary(&mut self, id: String, change: Temporary) -> Result<()> {
        let active = super::super::current()
            .filter(|a| a.source == self.inventory.source)
            .context("inventory changed; reopen the extension manager")?;
        let mut inventory = active.inventory.clone();
        let item = inventory
            .packages
            .iter_mut()
            .find(|i| i.package.id == id && i.enabled)
            .context("inactive extension")?;
        match change {
            Temporary::Grant(p) => item.grant_temporary(p, None)?,
            Temporary::Project(p) => {
                item.grant_temporary(p, Some(self.session.context("no active project")?))?
            }
            Temporary::Revoke(p) => item.revoke_temporary(p)?,
        }
        self.stage(
            id,
            active.reproject(inventory)?,
            ReviewKind::Temporary(change, active.token),
            !matches!(change, Temporary::Revoke(_)),
        )
    }

    pub(super) fn network_review(
        &self,
        package: &super::super::manifest::Package,
        items: &mut Vec<FlexChild>,
    ) {
        let endpoints = package
            .network_endpoints()
            .map(|endpoint| {
                format!(
                    "{} · {}",
                    self.labels.text(endpoint.scope.label()),
                    endpoint.display_url()
                )
            })
            .collect::<std::collections::BTreeSet<_>>();
        if !endpoints.is_empty() {
            items.push(review_line(self.labels.text("extension-network-endpoints")));
            for endpoint in endpoints {
                items.push(review_line(endpoint));
            }
        }
    }

    pub(super) fn permission_controls(
        &self,
        id: &str,
        active: Option<&Snapshot>,
        items: &mut Vec<FlexChild>,
    ) {
        let Some(item) = self.inventory.inventory.find(id) else {
            return;
        };
        let live = active.and_then(|s| s.active_package(id));
        let label = |key: &str| FlexChild::fixed(Box::new(Label::new(self.labels.text(key))));
        let button = |key: &str, intent| {
            FlexChild::fixed(Box::new(
                Button::new(self.labels.text(key)).on_click(request(self.token, intent)),
            ))
        };
        let mut any_saved = false;
        for p in item.package.permissions() {
            items.push(review_line(
                self.labels.text(&format!("extension-grant-{}", p.name())),
            ));
            if p == Permission::Network {
                self.network_review(&item.package, items);
            }
            if let Some(summary) =
                active.and_then(|s| super::super::activity::summary(s, id, p, &self.labels))
            {
                items.push(review_line(summary));
            }
            let optional = item.package.optional_permissions.contains(&p);
            if optional {
                items.push(label("extension-optional"));
            }
            if item.has(p) {
                any_saved = true;
                items.push(button("extension-revoke", Intent::Revoke(Some(p))));
            } else if optional {
                if let Some(owner) = live
                    && p != Permission::Language
                {
                    if owner.temporary(p) {
                        items.push(label(if owner.project_access(p) {
                            "extension-project-access-active"
                        } else {
                            "extension-temporary-active"
                        }));
                        items.push(button(
                            "extension-revoke",
                            Intent::Temporary(Temporary::Revoke(Some(p))),
                        ));
                    } else {
                        if self.session.is_some() {
                            items.push(button(
                                "extension-project-access",
                                Intent::Temporary(Temporary::Project(p)),
                            ));
                        }
                        items.push(button(
                            "extension-temporary",
                            Intent::Temporary(Temporary::Grant(p)),
                        ));
                    }
                }
                items.push(button("extension-grant", Intent::Grant(p)));
            } else {
                items.push(label("extension-revoked"));
            }
        }
        if live.is_some_and(Installed::has_temporary) {
            items.push(button(
                "extension-temporary-revoke",
                Intent::Temporary(Temporary::Revoke(None)),
            ));
        }
        if any_saved {
            items.push(button("extension-revoke-all", Intent::Revoke(None)));
        }

        // Use trusted labels and local IDs. External translations cannot
        // rename a command or a permission on the consent surface.
        let effective = active.unwrap_or(&self.inventory);
        let mut blocked = effective.plans.blocked(&item.package).peekable();
        if blocked.peek().is_some() {
            items.push(label("extension-command-missing"));
            for (command, permissions) in blocked {
                items.push(FlexChild::fixed(Box::new(Label::new(command.to_owned()))));
                for permission in permissions {
                    items.push(label(&format!("extension-{}", permission.name())));
                }
            }
        }
    }

    pub(super) fn permission_review(
        &self,
        review: &Review,
        effective: &Snapshot,
        items: &mut Vec<FlexChild>,
    ) {
        let id = &review.id;
        let text = |key: &str| self.labels.text(key);
        let label = |title: String| FlexChild::fixed(Box::new(Label::new(title)));
        let temporary = matches!(review.kind, ReviewKind::Temporary(..));
        let Some(item) = review.next.inventory.find(id) else {
            return;
        };
        match review.kind {
            ReviewKind::Grant(p)
            | ReviewKind::Temporary(Temporary::Grant(p) | Temporary::Project(p), _) => {
                items.push(label(text(if item.project_access(p) {
                    "extension-project-access-confirm"
                } else if temporary {
                    "extension-temporary-confirm"
                } else {
                    "extension-grant-confirm"
                })));
                items.push(label(text(&format!("extension-grant-{}", p.name()))));
                items.push(label(self.details(item)));
                if p == Permission::Network {
                    self.network_review(&item.package, items);
                }
            }
            ReviewKind::Revoke | ReviewKind::Temporary(Temporary::Revoke(_), _) => {
                items.push(label(text("extension-revoke-confirm")));
                let prior = if temporary {
                    effective
                } else {
                    &self.inventory
                };
                if let Some(before) = prior.inventory.find(id) {
                    for permission in Permission::ALL {
                        if before.has(permission) && !item.has(permission) {
                            items.push(label(text(&format!("extension-{}", permission.name()))));
                        }
                    }
                }
                for disabled in review.next.inventory.disabled_since(&prior.inventory) {
                    items.push(label(format!(
                        "{} · {}",
                        disabled.package.id,
                        text("extension-off")
                    )));
                }
            }
            ReviewKind::ClipActions
            | ReviewKind::Package
            | ReviewKind::OfficialWeb
            | ReviewKind::OfficialWebSelect
            | ReviewKind::OfficialWebRemove(_) => return,
        }
        for c in &item.package.commands {
            let key = format!("{id}#{}", c.id);
            let available = review.next.command_configured(&key);
            if available != effective.command_configured(&key) {
                items.push(label(format!(
                    "{} · {key}",
                    text(if available {
                        "extension-on"
                    } else {
                        "extension-off"
                    })
                )));
            }
        }
    }
}
