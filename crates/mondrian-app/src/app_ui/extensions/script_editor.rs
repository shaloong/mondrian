//! The script editor owns the editable source and the exact single-use
//! approval. Computation and the host edit review retain their ordinary owners.
use super::{
    admission::{Pending, FILES},
    artifact::Artifact,
    broker::Field,
    draft,
    manifest::{Input, ScriptTransform},
    provider::{EditorLanguage, Requirement},
    query::{self, Query, Readout, Timing},
    AppState, AppUiLocale, Localizer, Manager, Preview, ReviewSurface, Uuid, NAMESPACE,
};
use anyhow::{ensure, Context, Result};
use mondrian_editor_state::Action;
use mondrian_extension_runtime::script::MAX_SOURCE;
use mondrian_platform::{FileDialogOutcome, FileFilter, PlatformService};
use mondrian_storage::{write_durable_file_atomically_with_mode, FilePublicationMode};
use mondrian_ui_widgets::{
    Button, Checkbox, Dropdown, FlexChild, FlexContainer, Label, MenuItem, MultilineTextInput,
    TextInput,
};
use serde::{Deserialize, Serialize};
use std::{rc::Rc, sync::atomic::Ordering};

const FILE_HEADER: &str = "// mondrian-script ";
const DEFAULT_SOURCE: &str = "function transform(clips) {\n    return clips.map(clip => ({ scale: clip.scale.map(value => value * 0.5) }));\n}\n";
const MAX_FILE: usize = MAX_SOURCE + 4096;
const FIELDS: [Field; 5] = [
    Field::Position,
    Field::Scale,
    Field::Anchor,
    Field::RotationDegrees,
    Field::Opacity,
];
const TIMES: [Timing; 3] = [Timing::TimelineStart, Timing::TimelineEnd, Timing::Duration];

#[derive(Serialize, Deserialize)]
enum Intent {
    Source(String),
    Language(Option<Requirement>),
    Read(Query, bool),
    Write(Field, bool),
    Review,
    Approve,
    Open,
    Save,
    Create,
    Identity(String),
    Title(String),
    Install,
    Back,
}

enum Phase {
    Editing,
    Reading(Pending<Document>),
    Saving(Pending<()>),
    Review(Rc<draft::Run>),
    Working(Rc<draft::Run>),
    Preview(Rc<draft::Run>, Box<Preview>),
    Create,
}

pub(in crate::app_ui) enum Outcome {
    None,
    Task(Box<super::compute::Task>),
    Apply(Vec<Action>),
    Install(Box<Manager>),
}

enum Feedback {
    Notice(String),
    Diagnostic(String),
}

pub struct ScriptEditor {
    labels: Localizer,
    locale: AppUiLocale,
    token: Uuid,
    script: ScriptTransform,
    language: Option<EditorLanguage>,
    identity: String,
    title: String,
    feedback: Option<Feedback>,
    phase: Phase,
    view: ReviewSurface,
}

fn action(token: Uuid, intent: Intent) -> Action {
    Action::Custom {
        namespace: NAMESPACE.into(),
        name: "script-editor".into(),
        payload: serde_json::json!((token, intent)),
    }
}

fn change<T: Copy + PartialEq>(items: &mut Vec<T>, item: T, enabled: bool) {
    if enabled {
        if !items.contains(&item) {
            items.push(item);
        }
    } else {
        items.retain(|value| *value != item);
    }
}

fn valid_source_file(source: &str) -> Result<()> {
    ensure!(
        source.len() <= MAX_SOURCE && !source.contains('\0'),
        "script exceeds the source limit or contains NUL"
    );
    Ok(())
}

struct Document {
    script: ScriptTransform,
    language: Option<EditorLanguage>,
}

fn encode_file(script: &ScriptTransform, language: Option<&EditorLanguage>) -> Result<String> {
    valid_source_file(&script.source)?;
    ensure!(
        script.input.is_selection(),
        "editor source requires selection input"
    );
    let mut claims =
        serde_json::json!({"api":script.api,"reads":script.reads,"fields":script.fields});
    let header = if let Some(language) = language {
        language.validate()?;
        claims["language"] = serde_json::to_value(language)?;
        language.language.header()
    } else {
        FILE_HEADER
    };
    let text = format!("{header}{claims}\n{}", script.source);
    ensure!(text.len() <= MAX_FILE, "script file exceeds the size limit");
    Ok(text)
}

fn decode_file(text: String, mut document: Document) -> Result<Document> {
    let header = [FILE_HEADER, "# mondrian-script "]
        .into_iter()
        .find_map(|prefix| text.strip_prefix(prefix).map(|rest| (prefix, rest)));
    if let Some((prefix, rest)) = header {
        let (header, source) = rest.split_once('\n').context("invalid script header")?;
        let mut claims: serde_json::Map<String, serde_json::Value> = serde_json::from_str(header)?;
        ensure!(
            !claims.contains_key("source"),
            "invalid script header source"
        );
        document.language = claims.remove("language").map(serde_json::from_value).transpose()?;
        let expected = if let Some(language) = &document.language {
            language.validate()?;
            language.language.header()
        } else {
            FILE_HEADER
        };
        ensure!(
            prefix == expected,
            "script header does not match the declared language"
        );
        claims.insert("source".into(), source.into());
        document.script = serde_json::from_value(serde_json::Value::Object(claims))?;
    } else {
        document.script.source = text;
    }
    ensure!(
        document.script.api == 1,
        "unsupported script header version"
    );
    ensure!(
        document.script.input.is_selection(),
        "editor source requires selection input"
    );
    valid_source_file(&document.script.source)?;
    Ok(document)
}

impl ScriptEditor {
    pub(in crate::app_ui) fn open_action() -> Action {
        Action::Custom {
            namespace: NAMESPACE.into(),
            name: "script-editor-open".into(),
            payload: serde_json::Value::Null,
        }
    }

    pub(in crate::app_ui) fn is_open_request(action: &Action) -> bool {
        matches!(action,Action::Custom{namespace,name,payload} if namespace==NAMESPACE && name=="script-editor-open" && payload.is_null())
    }

    pub(in crate::app_ui) fn open(locale: AppUiLocale) -> Result<Self> {
        let labels = super::review::labels(locale)?;
        let title = labels.text("extension-script-default-title");
        let mut editor = Self {
            labels,
            locale,
            token: Uuid::new_v4(),
            script: ScriptTransform {
                api: 1,
                input: Input::Selection,
                reads: vec![Query::Transform(Field::Scale)],
                fields: vec![Field::Scale],
                source: DEFAULT_SOURCE.into(),
            },
            language: None,
            identity: format!("local.script-{}", Uuid::new_v4().simple()),
            title,
            feedback: None,
            phase: Phase::Editing,
            view: ReviewSurface::new(),
        };
        editor.rebuild();
        Ok(editor)
    }

    pub(in crate::app_ui) fn from_recording(
        locale: AppUiLocale,
        recorder: super::macro_recording::Recorder,
        state: &AppState,
    ) -> Result<Self> {
        let (script, skipped) = recorder.finish(state)?;
        let mut editor = Self::open(locale)?;
        editor.script = script;
        editor.title = editor.labels.text("extension-macro-title");
        if skipped > 0 {
            editor.feedback = Some(Feedback::Notice(format!(
                "{} ({skipped})",
                editor.labels.text("extension-macro-skipped")
            )));
        }
        editor.rebuild();
        Ok(editor)
    }

    pub(in crate::app_ui) fn view(&self) -> &ReviewSurface {
        match &self.phase {
            Phase::Preview(_, preview) => &preview.view,
            _ => &self.view,
        }
    }

    pub(in crate::app_ui) fn view_mut(&mut self) -> &mut ReviewSurface {
        match &mut self.phase {
            Phase::Preview(_, preview) => &mut preview.view,
            _ => &mut self.view,
        }
    }

    pub(in crate::app_ui) fn busy(&self) -> bool {
        matches!(self.phase, Phase::Reading(_) | Phase::Saving(_))
    }

    pub(in crate::app_ui) fn running(&self) -> bool {
        matches!(self.phase, Phase::Working(_))
    }

    fn revoke(&self) {
        match &self.phase {
            Phase::Review(run) | Phase::Working(run) | Phase::Preview(run, _) => run.revoke(),
            _ => {}
        }
    }

    pub(in crate::app_ui) fn cancel_phase(&mut self) -> bool {
        if matches!(self.phase, Phase::Editing) {
            return false;
        }
        self.revoke();
        self.phase = Phase::Editing;
        self.feedback = None;
        self.rebuild();
        true
    }

    pub(in crate::app_ui) fn retire_run(&mut self) {
        if matches!(
            self.phase,
            Phase::Review(_) | Phase::Working(_) | Phase::Preview(..)
        ) {
            self.cancel_phase();
        }
    }

    pub(in crate::app_ui) fn failed(&mut self, error: &anyhow::Error) {
        self.revoke();
        self.phase = Phase::Editing;
        self.feedback = Some(Feedback::Diagnostic(error.to_string()));
        self.rebuild();
    }

    pub(in crate::app_ui) fn working_view(&mut self, view: ReviewSurface) {
        self.view = view;
    }

    pub(in crate::app_ui) fn completed(&mut self, preview: Preview) -> Result<()> {
        let Phase::Working(run) = std::mem::replace(&mut self.phase, Phase::Editing) else {
            anyhow::bail!("script is no longer running");
        };
        self.phase = Phase::Preview(run, Box::new(preview));
        Ok(())
    }

    #[cfg(test)]
    pub(in crate::app_ui) fn preview_action(&self) -> Option<Action> {
        match &self.phase {
            Phase::Preview(_, preview) => Some(preview.approval()),
            _ => None,
        }
    }

    pub(in crate::app_ui) fn poll_io(&mut self) -> bool {
        let result = match &mut self.phase {
            Phase::Reading(pending) => pending.poll().map(|r| r.map(Some)),
            Phase::Saving(pending) => pending.poll().map(|r| r.map(|()| None)),
            _ => None,
        };
        let Some(result) = result else { return false };
        self.phase = Phase::Editing;
        match result {
            Ok(Some(document)) => {
                self.script = document.script;
                self.language = document.language;
                self.feedback = Some(Feedback::Notice(
                    self.labels.text("extension-script-loaded"),
                ));
            }
            Ok(None) => {
                self.feedback = Some(Feedback::Notice(self.labels.text("extension-script-saved")))
            }
            Err(error) => self.feedback = Some(Feedback::Diagnostic(error.to_string())),
        }
        self.rebuild();
        true
    }

    pub(in crate::app_ui) fn handle(
        &mut self,
        request: &Action,
        state: &AppState,
        platform: &dyn PlatformService,
    ) -> Result<Outcome> {
        if let Phase::Preview(_, preview) = &mut self.phase {
            let steps = preview.confirm(request, state)?;
            self.cancel_phase();
            return Ok(Outcome::Apply(steps));
        }
        let Action::Custom { namespace, name, payload } = request else {
            anyhow::bail!("invalid script action")
        };
        ensure!(
            namespace == NAMESPACE && name == "script-editor",
            "invalid script action"
        );
        let (token, intent): (Uuid, Intent) = serde_json::from_value(payload.clone())?;
        ensure!(token == self.token, "expired script editor action");
        match (&self.phase, intent) {
            (Phase::Editing, Intent::Source(source)) => {
                self.script.source = source;
                return Ok(Outcome::None);
            }
            (Phase::Editing, Intent::Language(provider)) => {
                let language = provider
                    .map(|pin| {
                        super::current()
                            .context("inactive workbench")?
                            .editor_languages()
                            .into_iter()
                            .find(|choice| choice.provider == pin)
                            .context("script runtime unavailable")
                    })
                    .transpose()?;
                self.language = language;
                self.feedback = None;
            }
            (Phase::Editing, Intent::Read(field, enabled)) => {
                change(&mut self.script.reads, field, enabled);
                return Ok(Outcome::None);
            }
            (Phase::Editing, Intent::Write(field, enabled)) => {
                change(&mut self.script.fields, field, enabled);
                return Ok(Outcome::None);
            }
            (Phase::Editing, Intent::Review) => {
                self.phase = Phase::Review(draft::Run::review(
                    &self.script,
                    self.language.as_ref(),
                    state,
                )?);
                self.feedback = None;
            }
            (Phase::Review(run), Intent::Approve) => {
                let run = run.clone();
                let result = run.approve(state).and_then(|()| run.task(state));
                match result {
                    Ok(task) => {
                        self.phase = Phase::Working(run);
                        return Ok(Outcome::Task(task));
                    }
                    Err(error) => {
                        self.failed(&error);
                        return Ok(Outcome::None);
                    }
                }
            }
            (Phase::Editing, Intent::Open) => {
                let (name, extension) = self.file_type();
                let FileDialogOutcome::Selected(paths) = platform.open_file_dialog(
                    &self.labels.text("extension-script-open"),
                    &[FileFilter::new(name, vec![extension])],
                )?
                else {
                    return Ok(Outcome::None);
                };
                let [path] = paths.as_slice() else {
                    anyhow::bail!("select one script file")
                };
                ensure!(path.is_absolute(), "expected a local script path");
                let path = path.clone();
                let fallback = Document {
                    script: self.script.clone(),
                    language: self.language.clone(),
                };
                self.phase = Phase::Reading(Pending::start(&FILES, move |_| {
                    let bytes = super::storage::read(&path, MAX_FILE as u64)?;
                    decode_file(String::from_utf8(bytes)?, fallback)
                })?);
            }
            (Phase::Editing, Intent::Save) => {
                let text = encode_file(&self.script, self.language.as_ref())?;
                let (name, extension) = self.file_type();
                let FileDialogOutcome::Selected(path) = platform.save_file_dialog(
                    &self.labels.text("extension-script-save"),
                    &format!("script.{extension}"),
                    &[FileFilter::new(name, vec![extension])],
                )?
                else {
                    return Ok(Outcome::None);
                };
                super::save::validate_target(&path, extension)?;
                self.phase = Phase::Saving(Pending::start(&FILES, move |stop| {
                    ensure!(!stop.load(Ordering::Acquire), "cancelled script save");
                    write_durable_file_atomically_with_mode(
                        &path,
                        text.as_bytes(),
                        FilePublicationMode::ReplaceExisting,
                    )?;
                    Ok(())
                })?);
            }
            (Phase::Editing, Intent::Create) => self.phase = Phase::Create,
            (Phase::Create, Intent::Identity(identity)) => {
                self.identity = identity;
                return Ok(Outcome::None);
            }
            (Phase::Create, Intent::Title(title)) => {
                self.title = title;
                return Ok(Outcome::None);
            }
            (Phase::Create, Intent::Install) => {
                let package = Artifact::local(draft::package(
                    &self.script,
                    self.language.as_ref(),
                    &self.identity,
                    &self.title,
                )?);
                return Ok(Outcome::Install(Box::new(Manager::review_generated(
                    self.locale,
                    state,
                    package,
                )?)));
            }
            (_, Intent::Back) => {
                self.cancel_phase();
                return Ok(Outcome::None);
            }
            _ => anyhow::bail!("script action not available in this phase"),
        }
        self.rebuild();
        Ok(Outcome::None)
    }

    fn file_type(&self) -> (&str, &str) {
        self.language.as_ref().map_or(("JavaScript", "js"), |choice| {
            (
                choice.language.name.as_str(),
                choice.language.extension.as_str(),
            )
        })
    }

    fn language_label(&self) -> String {
        self.language
            .as_ref()
            .map_or_else(|| "JavaScript".into(), EditorLanguage::label)
    }

    fn rebuild(&mut self) {
        self.token = Uuid::new_v4();
        let token = self.token;
        let text = |key| self.labels.text(key);
        let label = |s| FlexChild::fixed(Box::new(Label::new(s).wrapped()));
        let button = |key, intent| {
            FlexChild::fixed(Box::new(
                if matches!(intent, Intent::Review) {
                    Button::new(text(key)).primary()
                } else {
                    Button::new(text(key)).secondary()
                }
                .on_click(action(token, intent)),
            ))
        };
        let header = vec![super::review::heading(text("extension-script-editor"))];
        let mut items = Vec::new();
        let mut footer = Vec::new();
        match &self.phase {
            Phase::Editing => {
                let mut languages = vec![MenuItem::new(
                    "JavaScript",
                    action(token, Intent::Language(None)),
                )];
                if let Some(snapshot) = super::current() {
                    languages.extend(snapshot.editor_languages().into_iter().map(|choice| {
                        MenuItem::new(
                            choice.label(),
                            action(token, Intent::Language(Some(choice.provider))),
                        )
                    }));
                }
                items.push(label(text("extension-script-language")));
                items.push(FlexChild::fixed(Box::new(
                    Dropdown::new(self.language_label(), languages).with_max_visible_items(8),
                )));
                if self.language.as_ref().is_some_and(|choice| {
                    super::current().is_none_or(|snapshot| snapshot.draft_binding(choice).is_none())
                }) {
                    items.push(label(text("extension-script-runtime-unavailable")));
                }
                items.push(FlexChild::fixed(Box::new(
                    MultilineTextInput::new(self.file_type().0)
                        .min_lines(10)
                        .with_text(self.script.source.clone())
                        .on_change(move |source| action(token, Intent::Source(source.to_owned()))),
                )));
                items.push(label(text("extension-script-reads")));
                let read_fields =
                    FIELDS.map(Query::Transform).into_iter().chain(TIMES.map(Query::Timing));
                for field in read_fields {
                    items.push(FlexChild::fixed(Box::new(
                        Checkbox::new(
                            Readout::Value(field).label(&self.labels),
                            self.script.reads.contains(&field),
                        )
                        .on_change(move |enabled| action(token, Intent::Read(field, enabled))),
                    )));
                }
                items.push(label(text("extension-script-writes")));
                for field in FIELDS {
                    items.push(FlexChild::fixed(Box::new(
                        Checkbox::new(
                            query::field_label(&self.labels, field),
                            self.script.fields.contains(&field),
                        )
                        .on_change(move |enabled| action(token, Intent::Write(field, enabled))),
                    )));
                }
                footer.extend([
                    button("extension-script-open", Intent::Open),
                    button("extension-script-save", Intent::Save),
                    button("extension-script-create", Intent::Create),
                    button("extension-script-review", Intent::Review),
                ]);
                footer.push(FlexChild::fixed(Box::new(
                    Button::new(text("pending-close-cancel"))
                        .on_click(crate::app::ui_actions::app_shell_close_modal_action()),
                )));
            }
            Phase::Review(run) => {
                items.push(label(text("extension-script-review-description")));
                items.push(label(self.language_label()));
                items.push(label(format!(
                    "{} · {}",
                    text("extension-script-selection"),
                    run.selection_count()
                )));
                let reads = self
                    .script
                    .reads
                    .iter()
                    .map(|field| Readout::Value(*field).label(&self.labels))
                    .collect::<Vec<_>>()
                    .join(", ");
                let writes = self
                    .script
                    .fields
                    .iter()
                    .map(|field| query::field_label(&self.labels, *field))
                    .collect::<Vec<_>>()
                    .join(", ");
                items.push(label(format!(
                    "{} · {reads}",
                    text("extension-script-reads")
                )));
                items.push(label(format!(
                    "{} · {writes}",
                    text("extension-script-writes")
                )));
                items.push(FlexChild::fixed(Box::new(
                    MultilineTextInput::new(self.file_type().0)
                        .min_lines(8)
                        .with_text(self.script.source.clone())
                        .read_only(true),
                )));
                footer.extend([
                    button("pending-close-cancel", Intent::Back),
                    button("extension-script-run-once", Intent::Approve),
                ]);
            }
            Phase::Create => {
                items.push(label(text("extension-script-id")));
                items.push(FlexChild::fixed(Box::new(
                    TextInput::new("")
                        .with_text(self.identity.clone())
                        .on_change(move |value| action(token, Intent::Identity(value.to_owned()))),
                )));
                items.push(label(text("extension-script-title")));
                items.push(FlexChild::fixed(Box::new(
                    TextInput::new("")
                        .with_text(self.title.clone())
                        .on_change(move |value| action(token, Intent::Title(value.to_owned()))),
                )));
                footer.extend([
                    button("pending-close-cancel", Intent::Back),
                    button("extension-script-create-review", Intent::Install),
                ]);
            }
            Phase::Reading(_) | Phase::Saving(_) => {
                items.push(label(text("extension-working")));
                footer.push(button("pending-close-cancel", Intent::Back));
            }
            Phase::Working(_) | Phase::Preview(..) => return,
        }
        match &self.feedback {
            Some(Feedback::Notice(message)) => items.insert(0, label(message.clone())),
            Some(Feedback::Diagnostic(message)) => {
                let title = text("extension-script-diagnostic");
                items.insert(0, label(title.clone()));
                items.insert(
                    1,
                    FlexChild::fixed(Box::new(
                        MultilineTextInput::new(title)
                            .with_text(message.clone())
                            .min_lines(2)
                            .read_only(true),
                    )),
                );
            }
            None => {}
        }
        self.view.set(
            header,
            items,
            FlexChild::fixed(Box::new(FlexContainer::row(footer).with_gap(8.0))),
        );
    }
}

impl Drop for ScriptEditor {
    fn drop(&mut self) {
        self.revoke();
    }
}

#[cfg(test)]
mod tests {
    use super::super::provider::{LineComment, ScriptLanguage};
    use super::*;

    #[test]
    fn script_file_preserves_language_and_rejects_header_confusion() {
        let script = ScriptTransform {
            api: 1,
            input: Input::Selection,
            reads: vec![Query::Transform(Field::Scale)],
            fields: vec![Field::Scale],
            source: "def transform(clips): return []".into(),
        };
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let publisher = STANDARD
            .encode(ed25519_dalek::SigningKey::from_bytes(&[14; 32]).verifying_key().to_bytes());
        let language = EditorLanguage {
            provider: Requirement { id: "studio.python".into(), minimum: 3, publisher },
            language: ScriptLanguage {
                name: "Python".into(),
                extension: "py".into(),
                comment: LineComment::Hash,
            },
        };
        let encoded = encode_file(&script, Some(&language)).unwrap();
        let fallback = || Document { script: script.clone(), language: None };
        let restored = decode_file(encoded.clone(), fallback()).unwrap();
        assert_eq!(restored.language, Some(language.clone()));
        assert_eq!(restored.script.source, script.source);
        assert!(decode_file(encoded.replacen("#", "//", 1), fallback()).is_err());
        let mut malformed = language;
        malformed.language.extension = "../py".into();
        assert!(encode_file(&script, Some(&malformed)).is_err());
        let mut fallback = fallback();
        fallback.language = restored.language;
        let js = encode_file(&script, None).unwrap();
        assert!(decode_file(js, fallback).unwrap().language.is_none());
    }
}
