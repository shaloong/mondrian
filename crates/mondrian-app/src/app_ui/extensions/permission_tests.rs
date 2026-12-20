use super::*;
use crate::app_ui::extensions::{layout, manifest::Permission};

fn manage(path: &Path, args: &[&str]) -> Result<String> {
    cli::manage(path, &args.iter().map(OsString::from).collect::<Vec<_>>())
}

#[test]
fn permissions_have_trusted_review_and_short_labels() {
    for locale in [AppUiLocale::ZhCn, AppUiLocale::EnUs] {
        let l = review::labels(locale).unwrap();
        assert_ne!(
            l.text("extension-command-missing"),
            "extension-command-missing"
        );
        for p in Permission::ALL {
            for prefix in ["extension-", "extension-grant-"] {
                let key = format!("{prefix}{}", p.name());
                assert_ne!(l.text(&key), key);
            }
        }
    }
}

#[test]
fn optional_access_filters_expanded_calls_and_retains_unrelated_dependants() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let package = json!({"id":"studio.optional","revision":1,"api":1,"optional_permissions":["edit","selection"],
        "commands":[
            {"id":"safe","title":"Focus","steps":["panel.timeline"]},
            {"id":"delete","title":"Delete","steps":["edit.delete_selection"]},
            {"id":"nested","title":"Nested","menus":["edit"],"steps":[{"command":"delete"}]},
            {"id":"adjust","title":"Scale","steps":[{"adjust":{"scale":[2,2]}}]}
        ],
        "windows":[{"id":"tools","title":"Tools","dock":true,"menus":["window"],"layout":{"value":"scale"}}],
        "clip_actions":["adjust"]});
    for optional in [json!(["edit", "edit"]), json!(["copy"]), json!(["unknown"])] {
        let mut invalid = package.clone();
        invalid["optional_permissions"] = optional;
        assert!(install(
            &path,
            &invalid.to_string(),
            &["--allow-edit", "--allow-selection"]
        )
        .is_err());
    }
    install(&path, &package.to_string(), &[]).unwrap();
    let dependent = json!({"id":"studio.child","api":1,"revision":1,
        "requires":[{"id":"studio.optional","minimum":1}],
        "commands":[{"id":"go","title":"Go","steps":["panel.timeline"]}]});
    install(&path, &dependent.to_string(), &[]).unwrap();
    let (state, _) = selected_clip_state();
    let l = Localizer::new(AppUiLocale::EnUs).unwrap();
    let check = |edit: bool, selection: bool| {
        let s = snapshot(&path);
        let p = &s.inventory.find("studio.optional").unwrap().package;
        let layout::Content::Value(text) = layout::project(&s, p, &p.windows[0], &state, &l) else {
            panic!()
        };
        assert_eq!(!text.ends_with('—'), selection);
        for (key, expected) in [
            ("studio.child#go", true),
            ("studio.optional#safe", true),
            ("studio.optional#delete", edit),
            ("studio.optional#nested", edit),
            ("studio.optional#adjust", edit && selection),
        ] {
            assert_eq!(s.plans.contains_key(key), expected, "{key}");
        }
        activate(s);
        let key = "studio.optional#nested";
        assert!(shortcuts::installed(key));
        assert_eq!(shortcuts::action(key).is_some(), edit);
        assert_eq!(shortcuts::entries().iter().any(|(id, _)| id == key), edit);
    };
    check(false, false);
    let action =
        |id: &str| current().unwrap().action(&state, format!("studio.optional#{id}"), None);
    let run = |action: &Action| resolve(action, &state, AppUiLocale::EnUs, None);
    let denied = |id: &str, expected: &[Permission]| {
        let error = run(&action(id)).err().expect("blocked command must fail");
        assert!(matches!(error.downcast_ref::<AccessError>(),
            Some(AccessError::Denied { command, missing })
                if command == &format!("studio.optional#{id}") && missing == expected));
    };
    denied("nested", &[Permission::Edit]);
    denied("adjust", &[Permission::Edit, Permission::Selection]);
    let grant = |permission: &str| manage(&path, &["grant", "studio.optional", permission]);
    let select = || manage(&path, &["clip-actions", "studio.optional"]);
    assert!(select().is_err());
    grant("edit").unwrap();
    check(true, false);
    assert!(grant("edit").is_err());
    assert!(grant("compute").is_err());
    grant("selection").unwrap();
    select().unwrap();
    check(true, true);
    let stale = action("adjust");
    assert!(matches!(run(&stale), Ok(Some(Request::Run(_)))));
    manage(&path, &["revoke", "studio.optional", "selection"]).unwrap();
    check(true, false);
    let expired = run(&stale).err().expect("revocation retires old invocation");
    assert!(matches!(
        expired.downcast_ref::<AccessError>(),
        Some(AccessError::Stale)
    ));
    denied("adjust", &[Permission::Selection]);
    assert!(storage::load(&path).unwrap().clip_actions.is_none());
    grant("selection").unwrap();
    assert!(storage::load(&path).unwrap().clip_actions.is_none());
    manage(&path, &["revoke", "studio.optional"]).unwrap();
    check(false, false);
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn optional_language_gates_external_labels_and_catalogs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, TOOLS, &[]).unwrap();
    for src in [FRENCH, TRANSLATOR] {
        let mut p: Value = serde_json::from_str(src).unwrap();
        p["optional_permissions"] = json!(["language"]);
        install(&path, &p.to_string(), &[]).unwrap();
    }
    let visible = |yes: bool| {
        let s = snapshot(&path);
        assert_eq!(s.labels.contains_key("fr-FR"), yes);
        assert_eq!(s.catalogs.keys().any(|tag| tag.as_str() == "fr-FR"), yes);
    };
    visible(false);
    for op in ["grant", "revoke"] {
        for name in ["studio.review-fr", "studio.language-fr"] {
            manage(&path, &[op, name, "language"]).unwrap();
        }
        visible(op == "grant");
    }
}

#[test]
fn missing_optional_grants_do_not_skip_validation_or_survive_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut p: Value = serde_json::from_str(include_str!(
        "../../../../../docs/extensions/examples/web-shots.json"
    ))
    .unwrap();
    let required = &["--allow-edit", "--allow-selection"];
    assert!(install(&path, &p.to_string(), &["--allow-edit"]).is_err());
    install(&path, &p.to_string(), required).unwrap();
    let allowed = || snapshot(&path).plans.contains_key("studio.web-shots#apply");
    assert!(!allowed());
    assert!(manage(&path, &["grant", "studio.web-shots", "edit"]).is_err());
    manage(&path, &["grant", "studio.web-shots", "metadata"]).unwrap();
    assert!(allowed());
    p["revision"] = json!(p["revision"].as_u64().unwrap() + 1);
    let mut bad = p.clone();
    bad["commands"][1]["steps"] = json!([{"import":["scale","scale"]}]);
    assert!(install(&path, &bad.to_string(), required).is_err());
    assert!(allowed());
    install(&path, &p.to_string(), required).unwrap();
    assert!(!allowed());
    manage(&path, &["grant", "studio.web-shots", "metadata"]).unwrap();
    manage(&path, &["disable", "studio.web-shots"]).unwrap();
    manage(&path, &["enable", "studio.web-shots"]).unwrap();
    assert!(allowed());
    manage(
        &path,
        &["rollback", "studio.web-shots", required[0], required[1]],
    )
    .unwrap();
    assert!(!allowed());
}
