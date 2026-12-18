//! FFmpeg native speaker masks and source-channel mapping.

pub use mondrian_core::AudioSourceSelection;
use mondrian_core::{AudioChannelLayout, AudioChannelPosition};

// AVChannel native-mask positions are ABI-stable bit indexes. Keep this
// translation explicit: core signal-layout bits are deliberately private
// and must never be treated as FFmpeg masks.
const FFMPEG_POSITIONS: &[(u32, AudioChannelPosition)] = &[
    (0, AudioChannelPosition::FrontLeft),
    (1, AudioChannelPosition::FrontRight),
    (2, AudioChannelPosition::FrontCenter),
    (3, AudioChannelPosition::LowFrequencyEffects),
    (4, AudioChannelPosition::BackLeft),
    (5, AudioChannelPosition::BackRight),
    (6, AudioChannelPosition::FrontLeftOfCenter),
    (7, AudioChannelPosition::FrontRightOfCenter),
    (8, AudioChannelPosition::BackCenter),
    (9, AudioChannelPosition::SideLeft),
    (10, AudioChannelPosition::SideRight),
    (11, AudioChannelPosition::TopCenter),
    (12, AudioChannelPosition::TopFrontLeft),
    (13, AudioChannelPosition::TopFrontCenter),
    (14, AudioChannelPosition::TopFrontRight),
    (15, AudioChannelPosition::TopBackLeft),
    (16, AudioChannelPosition::TopBackCenter),
    (17, AudioChannelPosition::TopBackRight),
    (31, AudioChannelPosition::WideLeft),
    (32, AudioChannelPosition::WideRight),
    (35, AudioChannelPosition::LowFrequencyEffects2),
    (36, AudioChannelPosition::TopSideLeft),
    (37, AudioChannelPosition::TopSideRight),
];

pub(crate) fn exact_signal_layout_from_ffmpeg_mask(
    mask: u64,
    reported_channels: u8,
) -> Option<AudioChannelLayout> {
    if reported_channels == 0 || u32::from(reported_channels) != mask.count_ones() {
        return None;
    }
    // A single FC channel is FFmpeg's native representation of Mono. It is
    // intentionally not a one-speaker set in Mondrian's signal contract.
    if mask == (1_u64 << 2) {
        return Some(AudioChannelLayout::Mono);
    }
    let supported_mask =
        FFMPEG_POSITIONS.iter().fold(0_u64, |bits, (index, _)| bits | (1_u64 << index));
    if mask == 0 || mask & !supported_mask != 0 {
        return None;
    }
    AudioChannelLayout::speakers(
        FFMPEG_POSITIONS
            .iter()
            .filter_map(|(index, position)| (mask & (1_u64 << index) != 0).then_some(*position)),
    )
    .ok()
}

fn ffmpeg_speaker_bit(position: AudioChannelPosition) -> Option<u64> {
    FFMPEG_POSITIONS
        .iter()
        .find(|(_, candidate)| *candidate == position)
        .map(|&(index, _)| 1_u64 << index)
}

/// Preserve the exact speaker layout through FFmpeg negotiation, emitting raw
/// PCM in Mondrian order. An ordinal source gives FFmpeg only a channel count.
/// A count with lower-case "c" would select FFmpeg's default speaker layout.
pub(super) fn source_pan_filter(layout: AudioChannelLayout) -> Option<String> {
    let mut filter = match layout {
        AudioChannelLayout::Mono => return Some("pan=mono|c0=c0".to_owned()),
        AudioChannelLayout::Discrete(channels) => format!("pan={}C", channels.get()),
        AudioChannelLayout::Speakers(speakers) => {
            let mask = speakers.positions().try_fold(0_u64, |mask, position| {
                ffmpeg_speaker_bit(position).map(|bit| mask | bit)
            })?;
            let mut filter = format!("pan={mask:#x}");
            for (canonical, position) in speakers.positions().enumerate() {
                let bit = ffmpeg_speaker_bit(position)?;
                let native = (mask & (bit - 1)).count_ones();
                filter.push_str(&format!("|c{canonical}=c{native}"));
            }
            return Some(filter);
        }
    };
    for channel in 0..layout.channel_count() {
        filter.push_str(&format!("|c{channel}=c{channel}"));
    }
    Some(filter)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_pan_preserves_exact_speakers_instead_of_selecting_a_default() {
        for (layout, expected) in [
            (AudioChannelLayout::Mono, "pan=mono|c0=c0"),
            (AudioChannelLayout::Front30, "pan=0x7|c0=c0|c1=c1|c2=c2"),
            (
                AudioChannelLayout::Front31,
                "pan=0xf|c0=c0|c1=c1|c2=c2|c3=c3",
            ),
            (
                AudioChannelLayout::Surround51Side,
                "pan=0x60f|c0=c0|c1=c1|c2=c2|c3=c3|c4=c4|c5=c5",
            ),
        ] {
            assert_eq!(source_pan_filter(layout).as_deref(), Some(expected));
        }
    }

    #[test]
    fn source_pan_uses_ffmpeg_input_order_and_mondrian_output_order() {
        let layout = AudioChannelLayout::speakers([
            AudioChannelPosition::FrontLeft,
            AudioChannelPosition::TopSideLeft,
            AudioChannelPosition::LowFrequencyEffects2,
        ])
        .expect("named layout");
        let native = (1 << 0) | (1 << 35) | (1 << 36);
        assert_eq!(
            exact_signal_layout_from_ffmpeg_mask(native, 3),
            Some(layout)
        );
        assert_eq!(
            source_pan_filter(layout).as_deref(),
            Some("pan=0x1800000001|c0=c0|c1=c2|c2=c1")
        );
    }

    #[test]
    fn source_pan_preserves_wide_discrete_lanes_without_a_speaker_assignment() {
        let layout = AudioChannelLayout::discrete(9).expect("discrete layout");
        assert_eq!(
            source_pan_filter(layout).as_deref(),
            Some("pan=9C|c0=c0|c1=c1|c2=c2|c3=c3|c4=c4|c5=c5|c6=c6|c7=c7|c8=c8")
        );
    }
}
