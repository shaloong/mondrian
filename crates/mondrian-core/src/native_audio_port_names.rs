//! Read-only audio-port display labels from a native processor.

use crate::{NativeAudioEditorLocator, NativeAudioEditorTarget};
use std::num::NonZeroU64;

/// Control-side native name independent of a bus's routing identity and layout.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioProcessorPortName {
    /// Exact stable key in the corresponding auxiliary port contract.
    pub bus_key: String,
    /// Native text suitable for one control row.
    pub name: String,
}

impl AudioProcessorPortName {
    /// Capture valid native text; absent or invalid names use the key in the UI.
    pub fn capture(bus_key: impl Into<String>, name: &str) -> Option<Self> {
        Self::normalized_name(name)
            .map(|name| Self { bus_key: bus_key.into(), name: name.to_owned() })
    }

    /// Trim native text and reject empty, multiline or over-limit labels.
    pub fn normalized_name(name: &str) -> Option<&str> {
        let name = name.trim();
        Self::valid_name(name).then_some(name)
    }

    /// Whether this exact untrimmed display text can be retained.
    pub fn valid_name(name: &str) -> bool {
        !name.trim().is_empty()
            && name.len() <= 1024
            && !name.chars().any(|character| {
                character.is_control() || matches!(character, '\u{2028}' | '\u{2029}')
            })
    }
}

/// One complete display snapshot of the current bound processor.
/// Presentation identities follow the installed port contracts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeAudioPortNames {
    /// Monotonic within this native object and installed owner lease.
    pub revision: std::num::NonZeroU64,
    /// Main input label if supplied by the plug-in.
    pub main_input: Option<String>,
    /// Named auxiliary inputs in installed input order.
    pub auxiliary_inputs: Vec<AudioProcessorPortName>,
    /// Main output label if supplied by the plug-in.
    pub main_output: Option<String>,
    /// Named auxiliary outputs in installed output order.
    pub auxiliary_outputs: Vec<AudioProcessorPortName>,
}

/// Query a unique installed processor occurrence on the serial render owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeAudioPortNamesQuery {
    /// Authored occurrence. Resolution may fail when the occurrence is ambiguous.
    pub locator: NativeAudioEditorLocator,
    /// A known revision may be reused only on the exact binding that issued it.
    pub known: Option<(NativeAudioEditorTarget, NonZeroU64)>,
}

/// Read-only result from the current instance, with its full binding identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeAudioPortNamesObservation {
    /// Actual installed identity against which the native read was admitted.
    pub target: NativeAudioEditorTarget,
    /// Complete sparse replacement if the revision has advanced.
    pub update: Option<NativeAudioPortNames>,
}
