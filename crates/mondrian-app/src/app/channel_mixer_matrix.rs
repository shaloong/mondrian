//! Definition-stable addressing for the Channel Mixer's twelve color matrix weights.
//!
//! The 3×4 Color Matrix editor is an app-layer view over the existing
//! `builtin.channel_mixer` Float properties. It never owns a second matrix
//! representation: every key below addresses one of the existing twelve
//! weights through its definition-stable parameter identity, so placed Clips
//! with namespaced property paths resolve identically.

use mondrian_core::effect_data::{EffectNode, EffectType};

/// Authored Channel Mixer weight keys in matrix order.
///
/// Rows are outputs (red, green, blue); columns are inputs (red, green, blue,
/// offset/constant). This matches `channel_mixer.rs` and the descriptor order
/// in `effect.rs`.
pub(crate) const CHANNEL_MIXER_MATRIX_KEYS: [&str; 12] = [
    "red_red",
    "red_green",
    "red_blue",
    "red_constant",
    "green_red",
    "green_green",
    "green_blue",
    "green_constant",
    "blue_red",
    "blue_green",
    "blue_blue",
    "blue_constant",
];

/// Whether a Channel Mixer reset would restore at least one weight.
///
/// Fails closed unless all twelve weight identities resolve uniquely in the
/// effect's property bag. A missing or ambiguous weight never reports a
/// partial reset as executable.
pub(crate) fn channel_mixer_matrix_reset_would_change(effect: &EffectNode) -> bool {
    if effect.effect_type != EffectType::ChannelMixer {
        return false;
    }
    let mut would_change = false;
    for key in CHANNEL_MIXER_MATRIX_KEYS {
        let Ok(parameter_id) = effect.effect_type.parameter_id(key) else {
            return false;
        };
        let Some(address) = effect.properties.unique_address_for_parameter_id(&parameter_id) else {
            return false;
        };
        let Some((_, property)) = effect.properties.property_by_address(&address) else {
            return false;
        };
        would_change |= !property.is_at_default();
    }
    would_change
}
