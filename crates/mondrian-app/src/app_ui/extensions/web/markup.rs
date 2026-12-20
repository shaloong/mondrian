//! Compile the package's bounded fragment once. Only the original spelling
//! goes to disk. Only checked nodes cross the browser boundary.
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
                (_, "class") | ("button" | "input", "data-command") => {}
                ("input", "type") if matches!(attr.value(), "range" | "text") => {}
                ("output", "data-selection") if attr.value().is_empty() => {}
                _ => bail!("unsupported panel attribute"),
            }
        }
        if matches!(tag, "button" | "input" | "output" | "br" | "hr") {
            ensure!(!node.has_children(), "panel control must be empty");
        }
        if tag == "output" {
            ensure!(
                node.has_attribute("data-selection"),
                "missing output binding"
            );
        }
        let command = node.attribute("data-command");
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
            children: children(node, depth + 1)?,
        });
    }
    Ok(result)
}

impl Markup {
    pub fn check_commands(
        &self,
        buttons: &[String],
        commands: &[super::super::manifest::Command],
    ) -> Result<()> {
        // A field command has exactly one value owner in each document,
        // and a separate explicit submission button.
        fn check<'a>(
            nodes: &'a [Node],
            buttons: &[String],
            counts: &mut [(Option<&'a str>, usize)],
        ) -> Result<()> {
            for node in nodes {
                if let Node::Element { tag, kind, command, children, .. } = node {
                    if let Some(id) = command {
                        let i = buttons
                            .iter()
                            .position(|x| x == id)
                            .ok_or_else(|| anyhow::anyhow!("unknown panel command"))?;
                        if tag == "input" {
                            ensure!(counts[i].0.is_none(), "duplicate input");
                            counts[i].0 = kind.as_deref();
                        } else {
                            counts[i].1 += 1;
                        }
                    }
                    check(children, buttons, counts)?;
                }
            }
            Ok(())
        }
        let mut counts = vec![(None, 0); buttons.len()];
        check(&self.nodes, buttons, &mut counts)?;
        for (id, (input, submits)) in buttons.iter().zip(counts) {
            let expected = commands.iter().find(|c| &c.id == id).and_then(|c| c.panel_field());
            ensure!(
                input == expected && (expected.is_none() || submits > 0),
                "invalid input binding"
            );
        }
        Ok(())
    }
}
