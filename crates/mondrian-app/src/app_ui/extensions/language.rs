use anyhow::{ensure, Result};
use fluent_bundle::FluentResource;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use unic_langid::LanguageIdentifier;

use super::manifest::{valid_text, Label};

/// Canonical language identifier persisted by value. No allocation-order IDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Tag([u8; 48]);

impl TryFrom<String> for Tag {
    type Error = String;
    fn try_from(input: String) -> Result<Self, String> {
        let value = input.parse::<LanguageIdentifier>().map_err(|_| "invalid locale")?.to_string();
        if value.len() > 48 || value != input {
            return Err("expected canonical locale tag up to 48 bytes".into());
        }
        let mut bytes = [0; 48];
        bytes[..value.len()].copy_from_slice(value.as_bytes());
        Ok(Self(bytes))
    }
}
impl Tag {
    pub(crate) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("validated tag").trim_end_matches('\0')
    }
}
impl From<Tag> for String {
    fn from(t: Tag) -> Self {
        t.as_str().into()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Language {
    pub locale: Tag,
    pub name: String,
    pub messages: Vec<Label>,
}

pub(super) struct Catalog {
    pub name: String,
    pub source: String,
    pub resource: Arc<FluentResource>,
}
pub(super) type Catalogs = BTreeMap<Tag, Catalog>;

impl Language {
    pub fn compile(&self) -> Result<Catalog> {
        ensure!(
            !matches!(self.locale.as_str(), "en-US" | "zh-CN")
                && valid_text(&self.name, 96)
                && !self.messages.is_empty(),
            "invalid or reserved product language"
        );
        let mut source = String::new();
        let mut ids = std::collections::BTreeSet::new();
        for message in &self.messages {
            let id = &message.key;
            ensure!(
                id.len() <= 128
                    && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    && ids.insert(id)
                    && valid_text(&message.text, 2048),
                "invalid UI message {id}"
            );
            // Only literal text and simple named parameters. No references,
            // selectors, functions, markup or recursive expansion in external data.
            let mut rest = message.text.as_str();
            while let Some((_, after)) = rest.split_once('{') {
                let Some((variable, tail)) = after.split_once('}') else {
                    anyhow::bail!("unterminated variable")
                };
                let Some(name) = variable.trim().strip_prefix('$') else {
                    anyhow::bail!("expected named variable")
                };
                ensure!(
                    !name.is_empty()
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
                    "invalid variable"
                );
                rest = tail;
            }
            source.push_str(&format!("{id} = {}\n", message.text));
        }
        let resource = Arc::new(
            FluentResource::try_new(source.clone())
                .map_err(|_| anyhow::anyhow!("invalid language resource"))?,
        );
        Ok(Catalog { name: self.name.clone(), source, resource })
    }
}
