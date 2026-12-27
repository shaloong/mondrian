//! Compile the package's bounded fragment once. Only the original spelling
//! goes to disk. Only checked nodes cross the browser boundary.
use super::super::{
    broker::Field,
    manifest::{Command, Step},
};
use anyhow::{bail, ensure, Result};
use roxmltree::{Document, ParsingOptions};
use serde::{Deserialize, Serialize, Serializer};
use std::sync::Arc;

#[derive(Clone, Deserialize)]
#[serde(try_from = "String")]
pub(super) struct Markup {
    source: Arc<str>,
    pub nodes: Arc<[Node]>,
}

impl Serialize for Markup {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.source)
    }
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub(super) enum Node {
    Text(String),
    Element {
        tag: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        class: Option<String>,
        command: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        field: Option<Field>,
        children: Vec<Node>,
    },
}

impl TryFrom<String> for Markup {
    type Error = anyhow::Error;

    fn try_from(source: String) -> Result<Self> {
        ensure!(
            source.len() <= 16 * 1024 && !source.trim().is_empty(),
            "invalid panel markup size"
        );
        let fragment = format!("<fragment>{source}</fragment>");
        // The document node and synthetic root do not consume the author's budget.
        let options = ParsingOptions { allow_dtd: false, nodes_limit: 256 + 2 };
        let document = Document::parse_with_options(&fragment, options)?;
        let nodes = children(document.root_element(), 0)?;
        Ok(Self { source: source.into(), nodes: nodes.into() })
    }
}

fn children(parent: roxmltree::Node<'_, '_>, depth: usize) -> Result<Vec<Node>> {
    let mut result = Vec::new();
    for node in parent.children() {
        ensure!(depth <= 16, "panel markup too deep");
        if node.is_text() {
            result.push(Node::Text(node.text().unwrap_or_default().into()));
            continue;
        }
        let tag = node.tag_name().name();
        ensure!(
            node.is_element()
                && node.namespaces().next().is_none()
                && matches!(
                    tag,
                    "main"
                        | "section"
                        | "div"
                        | "span"
                        | "p"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "strong"
                        | "small"
                        | "em"
                        | "ul"
                        | "ol"
                        | "li"
                        | "button"
                        | "input"
                        | "output"
                        | "br"
                        | "hr"
                ),
            "unsupported panel element"
        );
        for attr in node.attributes() {
            ensure!(attr.namespace().is_none(), "namespaced panel attribute");
            match (tag, attr.name()) {
                (_, "class")
                | ("button" | "input" | "output", "data-command")
                | ("input" | "output", "data-field") => {}
                ("input", "type") if matches!(attr.value(), "range" | "text") => {}
                ("output", "data-selection") if attr.value().is_empty() => {}
                _ => bail!("unsupported panel attribute"),
            }
        }
        if matches!(tag, "button" | "input" | "output" | "br" | "hr") {
            ensure!(!node.has_children(), "panel control must be empty");
        }
        let command = node.attribute("data-command");
        let field = node
            .attribute("data-field")
            .map(|name| serde_json::from_value::<Field>(serde_json::Value::String(name.into())))
            .transpose()?;
        if tag == "output" {
            let selection = node.has_attribute("data-selection");
            ensure!(
                (selection && command.is_none() && field.is_none())
                    || (!selection && command.is_some() && field.is_some()),
                "invalid output binding"
            );
        }
        ensure!(
            tag != "input" || (node.has_attribute("type") && command.is_some()),
            "missing input binding"
        );
        ensure!(
            tag != "button" || command.is_some(),
            "missing button command"
        );
        result.push(Node::Element {
            tag: tag.into(),
            kind: node.attribute("type").map(String::from),
            class: node.attribute("class").map(String::from),
            command: command.map(String::from),
            field,
            children: children(node, depth + 1)?,
        });
    }
    Ok(result)
}

// The DOM can order controls freely. It cannot declare, omit or duplicate
// an input. Outputs refer to the same fields without owning values.
struct Binding<'a> {
    spec: &'a Command,
    inputs: Vec<Option<Field>>,
    submits: usize,
}

impl Binding<'_> {
    fn register(&mut self, tag: &str, kind: Option<&str>, field: Option<Field>) -> Result<()> {
        if tag == "button" {
            self.submits += 1;
            return Ok(());
        }
        let key = match (kind, field) {
            (Some("text"), None)
                if self.spec.steps.iter().any(|s| matches!(s, Step::Title { .. })) =>
            {
                None
            }
            (Some("range") | None, Some(key))
                if self
                    .spec
                    .steps
                    .iter()
                    .any(|s| matches!(s, Step::Range { range } if range.field == key)) =>
            {
                Some(key)
            }
            (Some("range"), None) => {
                let [Step::Range { range }] = self.spec.steps.as_slice() else {
                    bail!("missing panel field name");
                };
                Some(range.field)
            }
            _ => bail!("unexpected field binding"),
        };
        if tag == "input" {
            ensure!(!self.inputs.contains(&key), "duplicate input");
            self.inputs.push(key);
        }
        Ok(())
    }
}

fn check(nodes: &[Node], bindings: &mut [Binding<'_>]) -> Result<()> {
    for node in nodes {
        let Node::Element { tag, kind, command, field, children, .. } = node else {
            continue;
        };
        if let Some(id) = command {
            bindings
                .iter_mut()
                .find(|b| &b.spec.id == id)
                .ok_or_else(|| anyhow::anyhow!("unknown panel command"))?
                .register(tag, kind.as_deref(), *field)?;
        }
        check(children, bindings)?;
    }
    Ok(())
}

impl Markup {
    pub fn check_commands(&self, buttons: &[String], commands: &[Command]) -> Result<()> {
        let mut bindings = Vec::new();
        for (i, id) in buttons.iter().enumerate() {
            ensure!(!buttons[..i].contains(id), "duplicate Web command slot");
            let spec = commands
                .iter()
                .find(|c| &c.id == id)
                .ok_or_else(|| anyhow::anyhow!("unknown Web command"))?;
            bindings.push(Binding { spec, inputs: Vec::new(), submits: 0 });
        }
        check(&self.nodes, &mut bindings)?;
        let mut fields = 0;
        for binding in bindings {
            if binding.spec.is_panel_form() {
                ensure!(
                    binding.inputs.len() == binding.spec.steps.len() && binding.submits > 0,
                    "incomplete panel form"
                );
                fields += binding.inputs.len();
            }
        }
        ensure!(fields <= super::MAX_FIELDS, "too many panel inputs");
        Ok(())
    }
}
