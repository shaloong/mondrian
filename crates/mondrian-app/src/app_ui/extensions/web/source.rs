//! Only bounded view data crosses into a browser. Actions, addresses and
//! project identity remain in the native dock projection.
use super::super::{
    layout::Content,
    manifest::Step,
    query::{self, Readout},
    AppState, Localizer,
};
use super::markup::{Markup, Node};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::app_ui::extensions) struct Web {
    html: Markup,
    #[serde(default)]
    css: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    script: Option<String>,
    #[serde(default)]
    reads: Vec<Readout>,
    #[serde(default)]
    command_search: bool,
}

#[derive(Debug, PartialEq)]
pub(super) struct Input {
    pub nodes: std::sync::Arc<[Node]>,
    pub css: String,
    pub script: Option<std::sync::Arc<str>>,
    pub commands: Vec<Command>,
    pub fields: Vec<Binding>,
    pub selection: String,
    pub locale: String,
}

#[derive(Debug, PartialEq, Serialize)]
pub(super) struct Command {
    pub id: String,
    pub title: String,
    pub enabled: bool,
}

// One stable slot per native input, in manifest order. A form may own
// several slots, but every slot belongs to just one command.
#[derive(Debug, PartialEq, Serialize)]
pub(super) struct Binding {
    pub command: usize,
    pub label: String,
    pub range: Option<super::super::range::Range>,
}

// Resource-free subset for panel packages. Screen the source before it
// reaches any renderer. Don't try to recognise individual URL schemes:
// strings can also mean images, escapes change token names and at-rules
// can fetch a second stylesheet. Leave layout syntax to the CSS engine.
fn check_style(css: &str) -> Result<()> {
    ensure!(
        !css.contains(['@', '\\', '\'', '"', '\0']) && !css.contains("/*"),
        "panel styles cannot contain at-rules, escapes, strings, NUL or comments"
    );
    for (start, _) in css.match_indices('(') {
        let function = css[..start]
            .rsplit(|c: char| c.is_ascii() && !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'))
            .next()
            .unwrap_or_default();
        ensure!(
            matches!(
                function.to_ascii_lowercase().as_str(),
                "not"
                    | "is"
                    | "where"
                    | "nth-child"
                    | "nth-of-type"
                    | "var"
                    | "rgb"
                    | "rgba"
                    | "hsl"
                    | "hsla"
                    | "min"
                    | "max"
                    | "clamp"
                    | "calc"
                    | "repeat"
                    | "minmax"
                    | "fit-content"
                    | "linear-gradient"
                    | "radial-gradient"
            ),
            "unsupported panel style function"
        );
    }
    Ok(())
}

impl Web {
    pub fn validate(
        &self,
        buttons: &[String],
        commands: &[super::super::manifest::Command],
    ) -> Result<()> {
        ensure!(self.css.len() <= 8192, "invalid web document size");
        ensure!(
            self.script.as_ref().is_none_or(|script| {
                !script.trim().is_empty() && script.len() <= 65_536 && !script.contains('\0')
            }),
            "invalid web script"
        );
        self.html.check_commands(buttons, commands)?;
        check_style(&self.css)?;
        ensure!(
            self.reads.iter().enumerate().all(|(i, f)| !self.reads[..i].contains(f)),
            "duplicate web read"
        );
        Ok(())
    }

    // Review reads only the declaration, never a projected selection.
    pub fn selection_fields(&self) -> &[Readout] {
        &self.reads
    }

    pub fn has_script(&self) -> bool {
        self.script.is_some()
    }

    pub fn reads_selection(&self) -> bool {
        !self.reads.is_empty()
    }

    pub fn project(
        &self,
        state: &AppState,
        l: &Localizer,
        content: &Content,
        owner: &super::super::manifest::Installed,
        activation: uuid::Uuid,
        provider: super::super::provider::WebProvider,
    ) -> super::Projection {
        let mut commands = Vec::new();
        let mut fields = Vec::new();
        if let Content::Column(items) = content {
            for item in items {
                if let Content::Button(control) = item {
                    let (title, _, enabled) = &control.row;
                    let spec = owner.package.commands.iter().find(|c| c.id == control.id);
                    if let Some(spec) = spec {
                        let command = commands.len();
                        for step in &spec.steps {
                            let (label, range) = match step {
                                Step::Title { .. } => (title.clone(), None),
                                Step::Range { range } => {
                                    (query::field_label(l, range.field), Some(*range))
                                }
                                _ => continue,
                            };
                            fields.push(Binding { command, label, range });
                        }
                    }
                    commands.push(Command {
                        id: control.id.clone(),
                        title: title.clone(),
                        enabled: *enabled,
                    });
                }
            }
        }
        let mut rows = Vec::new();
        if owner.may_read_selection(state)
            && self.reads_selection()
            && let Some(selection) = query::rows(state, query::MAX_ROWS)
        {
            for (i, row) in selection.iter().enumerate() {
                let values =
                    self.reads.iter().map(|field| field.display(l, Some(row))).collect::<Vec<_>>();
                rows.push(format!("{}. {}", i + 1, values.join(" · ")));
            }
        }
        super::Projection {
            activation,
            project: state.authoring_session_id(),
            provider,
            command_search: self.command_search,
            input: std::sync::Arc::new(Input {
                nodes: self.html.nodes.clone(),
                css: self.css.clone(),
                script: self.script.as_deref().map(std::sync::Arc::from),
                commands,
                fields,
                selection: rows.join("\n"),
                locale: l.locale().language_tag().to_owned(),
            }),
        }
    }
}

// One document per (panel, activation). Never send markup on an update,
// even if the first render was superseded before the UI consumed its bitmap.
impl Input {
    pub(super) fn text_field(&self, command: usize) -> Option<usize> {
        self.fields.iter().position(|b| b.command == command && b.range.is_none())
    }

    pub(super) fn render(
        &self,
        size: [u32; 2],
        style: &str,
        visible: Option<&[bool]>,
        ticks: super::Ticks,
        first: bool,
    ) -> serde_json::Value {
        let values = ticks.map(|t| {
            self.fields
                .iter()
                .enumerate()
                .map(|(i, c)| c.range.and_then(|r| r.value(t[i])).map(|v| v.to_string()))
                .collect::<Vec<_>>()
        });
        let state = serde_json::json!({
            "values":values, "fields":self.fields,
            "commands": self.commands, "selection": self.selection,
            "locale": self.locale, "style": style, "visible": visible, "ticks": ticks,
        });
        if first {
            let data = serde_json::json!({"nodes":&*self.nodes,"css":self.css,"state":state,"dynamic":self.script.is_some()})
                .to_string()
                .replace('<', "\\u003c");
            let bridge = format!("{}({data});void 0", include_str!("panel.js"));
            let mut request = serde_json::json!({"size":size,"document":DOCUMENT,"bridge":bridge});
            if let Some(script) = self.script.as_deref() {
                request["guest"] = serde_json::Value::String(script.into());
            }
            request
        } else {
            // A string on the wire lets every bridge pass the same inert JSON
            // argument without interpolating localized text into script source.
            serde_json::json!({"size":size,"update":state.to_string()})
        }
    }
}

pub(super) fn style(theme: &mondrian_ui_theme::Theme, density: f32) -> String {
    let rgb = |color: mondrian_core::Color| {
        format!(
            "rgb({:.2}%,{:.2}%,{:.2}%)",
            color.r * 100.,
            color.g * 100.,
            color.b * 100.
        )
    };
    let fg = rgb(theme.colors.foreground);
    let bg = rgb(theme.colors.background);
    let control = rgb(theme.colors.surface);
    format!(":root{{--background:{bg};--foreground:{fg};--control:{control};background:{bg};color:{fg};font:14px system-ui;overflow:hidden;zoom:{density}}} button{{font:inherit;color:inherit;background:var(--control)}} output{{white-space:pre-wrap}}")
}

const DOCUMENT: &str = r#"<!doctype html><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
<style id="host"></style><body></body>"#;
