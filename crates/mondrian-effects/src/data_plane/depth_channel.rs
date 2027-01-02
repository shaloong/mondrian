//! Stable source selection for a default-view depth channel.
//! EXR part names and channel prefixes are independent namespaces.
//! The graph carries a bounded selector. The host still requires exactly
//! one match, before inspecting its grid, numeric type, or payload.

use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DepthChannel {
    part_required: bool,
    identity: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("expected an optional EXR part and a default-view depth channel (Z or layer.Z)")]
pub struct InvalidDepthChannel;

impl DepthChannel {
    /// An empty part accepts a unique match across all parts. Channel is
    /// the full name after view selection, e.g. Z or foreground.Z.
    pub fn new(part: &str, channel: &str) -> Result<Self, InvalidDepthChannel> {
        if !valid_name(part) || !valid_name(channel) || !Self::is_depth_name(channel) {
            return Err(InvalidDepthChannel);
        }
        let mut digest = Sha256::new();
        digest.update(b"mondrian.depth.channel.v1\0");
        for text in [part, channel] {
            digest.update((text.len() as u32).to_le_bytes());
            digest.update(text.as_bytes());
        }
        Ok(Self {
            part_required: !part.is_empty(),
            identity: digest.finalize().into(),
        })
    }

    /// Do not treat a surface normal's Z component as camera distance.
    pub fn is_depth_name(name: &str) -> bool {
        if name.eq_ignore_ascii_case("Z") {
            return true;
        }
        let Some((layer, last)) = name.rsplit_once('.') else {
            return false;
        };
        !layer.is_empty()
            && last.eq_ignore_ascii_case("Z")
            && !layer.rsplit('.').next().is_some_and(|s| s.eq_ignore_ascii_case("N"))
    }

    /// Both names are case-sensitive, even where several suffix spellings
    /// would qualify for automatic depth discovery.
    pub fn matches(self, part: Option<&str>, channel: &str) -> bool {
        let part = if self.part_required {
            part.unwrap_or_default()
        } else {
            ""
        };
        Self::new(part, channel) == Ok(self)
    }

    pub(super) const fn identity(self) -> [u8; 32] {
        self.identity
    }
}

fn valid_name(name: &str) -> bool {
    name.len() <= 255 && !name.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_plane::PlaneKind;

    #[test]
    fn depth_channel_distinguishes_part_and_layer_and_rejects_vector_components() {
        let channel = DepthChannel::new("main", "near.Z").unwrap();
        assert!(channel.matches(Some("main"), "near.Z"));
        assert!(!channel.matches(Some("main.near"), "Z"));
        assert!(!channel.matches(Some("Main"), "near.Z"));
        assert!(!channel.matches(None, "near.Z"));
        let unqualified = DepthChannel::new("", "near.Z").unwrap();
        assert!(unqualified.matches(Some("main"), "near.Z"));
        assert!(unqualified.matches(None, "near.Z"));
        for invalid in ["", "Z.X", "N.Z", "world.n.z", ".Z", "\0.Z"] {
            assert_eq!(DepthChannel::new("", invalid), Err(InvalidDepthChannel));
        }
        let identity = |kind: PlaneKind| kind.identity_bytes().collect::<Vec<_>>();
        assert_ne!(
            identity(PlaneKind::NamedDepth(channel)),
            identity(PlaneKind::NamedDepth(unqualified))
        );
        assert_ne!(
            identity(PlaneKind::NamedDepth(channel)),
            identity(PlaneKind::Depth)
        );
    }
}
