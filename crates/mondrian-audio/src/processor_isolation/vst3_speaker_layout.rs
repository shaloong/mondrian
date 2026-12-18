//! Exact layouts whose native buffer order agrees with the Audio DAG.

use mondrian_core::AudioChannelLayout;
use vst3_host::audio::SpeakerArrangement;

pub(super) const MAX_CHANNELS: usize = AudioChannelLayout::Surround71.channel_count();

// k51 follows ITU System B. In k71Music, Ls/Rs are the rear surround
// pair and Sl/Sr the side pair, in increasing native speaker-bit order.
// Tagging k51 as 5.1(back) too would lose project speaker identity.
const LAYOUTS: [(AudioChannelLayout, SpeakerArrangement); 6] = [
    (AudioChannelLayout::Mono, SpeakerArrangement::MONO),
    (AudioChannelLayout::Stereo, SpeakerArrangement::STEREO),
    (AudioChannelLayout::Front30, SpeakerArrangement::FRONT_3_0),
    (AudioChannelLayout::Front31, SpeakerArrangement::FRONT_3_1),
    (
        AudioChannelLayout::Surround51Side,
        SpeakerArrangement::SURROUND_5_1,
    ),
    (
        AudioChannelLayout::Surround71,
        SpeakerArrangement::SURROUND_7_1_MUSIC,
    ),
];

pub(super) fn arrangement(layout: AudioChannelLayout) -> Option<SpeakerArrangement> {
    LAYOUTS
        .iter()
        .find(|(candidate, _)| *candidate == layout)
        .map(|(_, mask)| *mask)
}

pub(super) fn layout(arrangement: SpeakerArrangement) -> Option<AudioChannelLayout> {
    LAYOUTS.iter().find(|(_, mask)| *mask == arrangement).map(|(layout, _)| *layout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::audio_layout::AudioChannelPosition::*;
    use vst3::Steinberg::Vst::{
        kSpeakerC, kSpeakerL, kSpeakerLfe, kSpeakerLs, kSpeakerR, kSpeakerRs, kSpeakerSl,
        kSpeakerSr,
    };

    #[test]
    fn canonical_order_matches_native_speaker_indices() {
        for (layout, speakers) in [
            (
                AudioChannelLayout::Front30,
                &[
                    (FrontLeft, kSpeakerL),
                    (FrontRight, kSpeakerR),
                    (FrontCenter, kSpeakerC),
                ][..],
            ),
            (
                AudioChannelLayout::Front31,
                &[
                    (FrontLeft, kSpeakerL),
                    (FrontRight, kSpeakerR),
                    (FrontCenter, kSpeakerC),
                    (LowFrequencyEffects, kSpeakerLfe),
                ][..],
            ),
            (
                AudioChannelLayout::Surround51Side,
                &[
                    (FrontLeft, kSpeakerL),
                    (FrontRight, kSpeakerR),
                    (FrontCenter, kSpeakerC),
                    (LowFrequencyEffects, kSpeakerLfe),
                    (SideLeft, kSpeakerLs),
                    (SideRight, kSpeakerRs),
                ][..],
            ),
            (
                AudioChannelLayout::Surround71,
                &[
                    (FrontLeft, kSpeakerL),
                    (FrontRight, kSpeakerR),
                    (FrontCenter, kSpeakerC),
                    (LowFrequencyEffects, kSpeakerLfe),
                    (BackLeft, kSpeakerLs),
                    (BackRight, kSpeakerRs),
                    (SideLeft, kSpeakerSl),
                    (SideRight, kSpeakerSr),
                ][..],
            ),
        ] {
            let AudioChannelLayout::Speakers(positions) = layout else {
                unreachable!()
            };
            let mask = arrangement(layout).unwrap();
            assert_eq!(super::layout(mask), Some(layout));
            assert_eq!(mask.channel_count(), speakers.len());
            for (index, (position, &(expected_position, bit))) in
                positions.positions().zip(speakers).enumerate()
            {
                assert_eq!(position, expected_position);
                assert_eq!(mask.raw() & bit, bit);
                assert_eq!((mask.raw() & (bit - 1)).count_ones() as usize, index);
            }
        }
        assert_eq!(arrangement(AudioChannelLayout::Surround51Back), None);
        assert_eq!(layout(SpeakerArrangement::STEREO_SURROUND), None);
    }
}
