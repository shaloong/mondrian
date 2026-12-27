//! Immutable binary values authored through parameter transactions.

use std::fmt;

use base64::{display::Base64Display, engine::general_purpose::STANDARD, Engine as _};
use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use crate::{
    AuthoringFootprint, AuthoringFootprintCollector, AuthoringFootprintError, AuthoringSnapshot,
};

/// Maximum decoded size of one archived binary parameter value.
pub const MAX_PARAMETER_BYTES: usize = 64 * 1024 * 1024;
const MAX_ENCODED_BYTES: usize = MAX_PARAMETER_BYTES.div_ceil(3) * 4;

/// One immutable binary parameter payload. Project and history snapshots share
/// the allocation, and the content identity is computed only on admission.
#[derive(Clone, PartialEq, Eq)]
pub struct ParameterBytes(AuthoringSnapshot<BinaryPayload>);

#[derive(Clone, PartialEq, Eq)]
struct BinaryPayload {
    sha256: [u8; 32],
    bytes: Vec<u8>,
}

impl ParameterBytes {
    /// Take ownership of the exact payload, including a valid empty value.
    pub fn new(bytes: Vec<u8>) -> Result<Self, ParameterBytesTooLarge> {
        if bytes.len() > MAX_PARAMETER_BYTES {
            return Err(ParameterBytesTooLarge);
        }
        let sha256 = Sha256::digest(&bytes).into();
        Ok(Self(AuthoringSnapshot::new(BinaryPayload {
            sha256,
            bytes,
        })))
    }

    /// Opaque plugin-defined data.
    pub fn as_slice(&self) -> &[u8] {
        self.0.bytes.as_slice()
    }

    /// Content identity independent of the allocation and the Project archive.
    pub fn sha256(&self) -> [u8; 32] {
        self.0.sha256
    }
}

/// The decoded payload exceeded the per-value admission limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("binary parameter exceeds the {MAX_PARAMETER_BYTES}-byte value limit")]
pub struct ParameterBytesTooLarge;

impl fmt::Debug for ParameterBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ParameterBytes").field("len", &self.0.bytes.len()).finish()
    }
}

impl Serialize for ParameterBytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&Base64Display::new(self.as_slice(), &STANDARD))
    }
}

impl<'de> Deserialize<'de> for ParameterBytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct BytesVisitor;

        impl de::Visitor<'_> for BytesVisitor {
            type Value = ParameterBytes;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a bounded Base64 binary parameter")
            }

            fn visit_str<E: de::Error>(self, encoded: &str) -> Result<Self::Value, E> {
                if encoded.len() > MAX_ENCODED_BYTES {
                    return Err(E::custom(ParameterBytesTooLarge));
                }
                let bytes = STANDARD.decode(encoded).map_err(E::custom)?;
                ParameterBytes::new(bytes).map_err(E::custom)
            }
        }

        deserializer.deserialize_str(BytesVisitor)
    }
}

impl AuthoringFootprint for ParameterBytes {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        collector.collect(&self.0)
    }
}

impl AuthoringFootprint for BinaryPayload {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        collector.collect(&self.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::{
        AnimationChannelValue, AutomationQueryTime, InterpolationType, PreparedPropertyQuery,
    };
    use crate::{ParameterId, ParameterSchema, PropertyValue, TimelineTime};

    #[test]
    fn binary_value_has_no_numeric_components_and_is_static_by_default() {
        let bytes = ParameterBytes::new(vec![0, 0x80, 0xff]).unwrap();
        let value = PropertyValue::Bytes(bytes.clone());
        let schema = ParameterSchema::v1(ParameterId::new_static("test.binary"), value.clone());
        assert!(schema.validate().is_ok());
        assert!(!schema.is_animatable);
        assert!(value.to_channel_values().is_empty());

        let property = crate::AnimatedProperty::from_descriptor(crate::PropertyDescriptor::new(
            "binary",
            "Binary",
            value.clone(),
        ));
        assert_eq!(property.channel_count(), 0);
        let sampled = property.evaluate(TimelineTime::ZERO);
        let PropertyValue::Bytes(sampled) = sampled else {
            panic!("binary value expected")
        };
        assert!(sampled.0.shares_root_with(&bytes.0));
    }

    #[test]
    fn enabled_binary_animation_keeps_exact_held_payloads_and_rejects_numeric_edits() {
        let first = ParameterBytes::new(vec![0, 0x80, 0xff]).unwrap();
        let second = ParameterBytes::new(Vec::new()).unwrap();
        let descriptor =
            crate::PropertyDescriptor::new("binary", "Binary", PropertyValue::Bytes(first.clone()))
                .with_animatable(true);
        let mut property = crate::AnimatedProperty::from_descriptor(descriptor);
        let start = TimelineTime::ZERO;
        let end = TimelineTime::ONE;
        property.enable_animation(start).unwrap();
        property
            .write_value(
                end,
                PropertyValue::Bytes(second.clone()),
                InterpolationType::Hold,
            )
            .unwrap();
        let original = property.clone();
        assert!(property.write_channels(end, &[(0, 0.0)], InterpolationType::Hold).is_err());
        assert!(property.update_channel_keyframe_value(end, 0, 0.25).is_err());
        assert!(property
            .write_value(
                end,
                PropertyValue::Bytes(first.clone()),
                InterpolationType::Linear
            )
            .is_err());
        assert_eq!(property, original);

        let archived = serde_json::to_vec(&property).unwrap();
        let restored: crate::AnimatedProperty = serde_json::from_slice(&archived).unwrap();
        restored.validate().unwrap();
        assert_eq!(restored, property);
        let before = restored.keyframe_at(start).unwrap();
        assert_eq!(before.value, PropertyValue::Bytes(first.clone()));
        assert_eq!(
            restored.channel(0).unwrap().keyframes()[1].value,
            AnimationChannelValue::Bytes(second.clone())
        );
        let sample = TimelineTime::new(1, 2).unwrap();
        assert_eq!(
            restored.evaluate(sample),
            PropertyValue::Bytes(first.clone())
        );
        let query = PreparedPropertyQuery::prepare(&restored, crate::TimeScale::ONE).unwrap();
        for (time, expected) in [(sample, first), (end, second)] {
            assert_eq!(
                query.evaluate(AutomationQueryTime::new(time.to_f64()).unwrap()).unwrap(),
                PropertyValue::Bytes(expected)
            );
        }
    }

    #[test]
    fn binary_value_codec_rejects_malformed_and_oversized_payloads() {
        for invalid in [r#""?===""#, r#""Zg""#, r#"[0, 128, 255]"#] {
            assert!(serde_json::from_str::<ParameterBytes>(invalid).is_err());
        }
        let oversized = vec![0; MAX_PARAMETER_BYTES + 1];
        assert_eq!(ParameterBytes::new(oversized), Err(ParameterBytesTooLarge));
        let oversized_encoding = "A".repeat(MAX_ENCODED_BYTES + 4);
        let input = de::value::StrDeserializer::<de::value::Error>::new(&oversized_encoding);
        assert!(ParameterBytes::deserialize(input).is_err());
        assert!(serde_json::from_str::<ParameterBytes>(r#""""#).unwrap().as_slice().is_empty());
    }
}
