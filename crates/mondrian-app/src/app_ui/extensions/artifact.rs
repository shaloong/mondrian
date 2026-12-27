//! Only the verified manifest can supply contributions. Preserve the exact
//! signed bytes across inventory writes instead of reserializing them.
use super::manifest::Package;
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize, Serializer};
use std::{ops::Deref, sync::Arc};

const DOMAIN: &[u8] = b"mondrian.extension.v1\0";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    publisher: String,
    ed25519: String,
    manifest: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Input {
    Signed(Envelope),
    Local(Box<Package>),
}

struct Contents {
    package: Package,
    envelope: Option<Envelope>,
}

// Reprojection and permission review can share the immutable verified pair.
// No mutable access to either half, including the retained rollback version.
#[derive(Clone, Deserialize)]
#[serde(try_from = "Input")]
pub(super) struct Artifact(Arc<Contents>);

pub(super) fn publisher_key(publisher: &str) -> Result<VerifyingKey> {
    ensure!(publisher.len() == 44, "invalid signing key length");
    let key = STANDARD.decode(publisher).context("invalid publisher encoding")?;
    VerifyingKey::try_from(key.as_slice()).map_err(|_| anyhow::anyhow!("invalid publisher key"))
}

impl TryFrom<Input> for Artifact {
    type Error = anyhow::Error;

    fn try_from(input: Input) -> Result<Self> {
        let envelope = match input {
            Input::Local(package) => return Ok(Self::local(*package)),
            Input::Signed(envelope) => envelope,
        };
        ensure!(envelope.ed25519.len() == 88, "invalid signature length");
        let key = publisher_key(&envelope.publisher)?;
        let bytes = STANDARD.decode(&envelope.ed25519).context("invalid signature encoding")?;
        let signature = Signature::try_from(bytes.as_slice())
            .map_err(|_| anyhow::anyhow!("invalid signature"))?;
        let message = [DOMAIN, envelope.manifest.as_bytes()].concat();
        ensure!(
            key.verify_strict(&message, &signature).is_ok(),
            "extension signature verification failed"
        );
        let package = serde_json::from_str::<Package>(&envelope.manifest)?;
        Ok(Self(Arc::new(Contents {
            package,
            envelope: Some(envelope),
        })))
    }
}

impl Artifact {
    pub(super) fn local(package: Package) -> Self {
        Self(Arc::new(Contents { package, envelope: None }))
    }

    /// Bind a saved approval to the exact verified publication, even if a
    /// publisher signs two different manifests with the same revision number.
    pub(super) fn signed_publication(&self) -> Option<String> {
        self.0.envelope.as_ref().map(|e| format!("{}.{}", e.publisher, e.ed25519))
    }

    pub(super) fn publisher(&self) -> Option<&str> {
        self.0.envelope.as_ref().map(|p| p.publisher.as_str())
    }
}

impl Deref for Artifact {
    type Target = Package;

    fn deref(&self) -> &Self::Target {
        &self.0.package
    }
}

impl Serialize for Artifact {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.0.envelope {
            Some(envelope) => envelope.serialize(serializer),
            None => self.0.package.serialize(serializer),
        }
    }
}
