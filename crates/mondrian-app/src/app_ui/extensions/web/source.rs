//! Only bounded view data crosses into a browser. Actions, addresses and
//! project identity remain in the native dock projection.
use super::super::{
    broker::{EditTarget, Field},
    layout::{self, Content},
    AppState, Localizer,
};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::app_ui::extensions) struct Web {
    html: String,
    #[serde(default)]
    css: String,
    #[serde(default)]
    reads: Vec<Field>,
}

#[derive(Debug, Serialize)]
pub(super) struct Command {
    pub id: String,
    pub title: String,
    pub enabled: bool,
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
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.html.trim().is_empty() && self.html.len() <= 16384 && self.css.len() <= 8192,
            "invalid web document size"
        );
        check_style(&self.css)?;
        ensure!(
            self.reads.iter().enumerate().all(|(i, f)| !self.reads[..i].contains(f)),
            "duplicate web read"
        );
        Ok(())
    }

    pub fn reads_selection(&self) -> bool {
        !self.reads.is_empty()
    }

    pub fn project(
        &self,
        state: &AppState,
        l: &Localizer,
        content: &Content,
        activation: uuid::Uuid,
    ) -> super::Projection {
        let mut commands = Vec::new();
        if let Content::Column(items) = content {
            for item in items {
                if let Content::Button(control) = item {
                    let (title, _, enabled) = &control.row;
                    commands.push(Command {
                        id: control.id.clone(),
                        title: title.clone(),
                        enabled: *enabled,
                    });
                }
            }
        }
        let mut rows = Vec::new();
        if self.reads_selection() {
            if let Some(target) =
                EditTarget::capture_up_to(state, mondrian_extension_runtime::batch::MAX_ROWS)
            {
                for (i, row) in target.rows(state, &self.reads).enumerate() {
                    let values = self
                        .reads
                        .iter()
                        .zip(row)
                        .map(|(field, value)| layout::display_value(l, *field, value))
                        .collect::<Vec<_>>();
                    rows.push(format!("{}. {}", i + 1, values.join(" · ")));
                }
            }
        }
        // JSON is embedded inside a trusted script element. Escape the HTML
        // token delimiter even for labels originating in a translation pack.
        let input = serde_json::json!({"html":self.html,"css":self.css,"commands":commands,
            "selection":rows.join("\n"),"locale":l.locale().language_tag()})
        .to_string()
        .replace('<', "\\u003c");
        super::Projection {
            activation,
            input: input.into(),
            commands: commands.into(),
        }
    }
}

pub(super) fn document(data: &str, density: f32) -> String {
    let theme = mondrian_ui_theme::current_theme();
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
    let nonce = uuid::Uuid::new_v4().simple();
    let script = include_str!("panel.js");
    format!(
        r#"<!doctype html><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'nonce-{nonce}'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
<style>:root{{--background:{bg};--foreground:{fg};--control:{control};background:{bg};color:{fg};font:14px system-ui;overflow:hidden;zoom:{density}}} button{{font:inherit;color:inherit;background:var(--control)}} output{{white-space:pre-wrap}}</style>
<body><script nonce="{nonce}">{script}({data})</script>"#
    )
}
