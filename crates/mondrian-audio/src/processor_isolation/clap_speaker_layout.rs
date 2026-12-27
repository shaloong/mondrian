//! Native CLAP speaker identities and the local mapping to canonical PCM lanes.
use super::native_audio_port_proposal::MAX_PORTS;
use clack_extensions::{
    audio_ports::AudioPortType,
    surround::{PluginSurround, SurroundChannel, SurroundConfig},
};
use clack_host::prelude::PluginMainThreadHandle;
use mondrian_core::{audio_layout::AudioChannelPosition, AudioChannelLayout};

// The Surround ABI defines twenty positions, none of which share an identity.
pub(super) const MAX_SURROUND_CHANNELS: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LaneOrder([u8; MAX_SURROUND_CHANNELS]);

impl LaneOrder {
    pub(super) fn canonical(&self, native_index: usize) -> usize {
        usize::from(self.0[native_index])
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PortLaneOrders {
    pub(super) inputs: [Option<LaneOrder>; MAX_PORTS],
    pub(super) outputs: [Option<LaneOrder>; MAX_PORTS],
}

pub(super) fn layout_port_type(layout: AudioChannelLayout) -> Option<AudioPortType<'static>> {
    match layout {
        AudioChannelLayout::Mono => Some(AudioPortType::MONO),
        AudioChannelLayout::Stereo => Some(AudioPortType::STEREO),
        AudioChannelLayout::Speakers(speakers)
            if speakers.positions().all(|p| SPEAKERS.contains(&p)) =>
        {
            Some(AudioPortType::SURROUND)
        }
        _ => None,
    }
}

pub(super) fn read_surround_order(
    handle: &PluginMainThreadHandle<'_>,
    is_input: bool,
    index: u32,
    channels: usize,
) -> Option<(AudioChannelLayout, LaneOrder)> {
    if !(1..=MAX_SURROUND_CHANNELS).contains(&channels) {
        return None;
    }
    let mut raw = [u8::MAX; MAX_SURROUND_CHANNELS];
    let extension = handle.get_extension::<PluginSurround>()?;
    let map = extension.get_channel_map(handle, is_input, index, &mut raw[..channels]);
    (map.channel_count() == channels).then_some(())?;
    decode_channel_map(map.as_raw())
}

pub(super) fn encode_surround_order(
    layout: AudioChannelLayout,
    raw: &mut [u8; MAX_SURROUND_CHANNELS],
) -> Option<SurroundConfig<'_>> {
    let positions = layout.speaker_set()?;
    let raw = raw.get_mut(..positions.channel_count())?;
    for (out, position) in raw.iter_mut().zip(positions.positions()) {
        *out = SPEAKERS.iter().position(|&speaker| speaker == position)? as u8;
    }
    Some(SurroundConfig::from_raw(raw))
}

fn decode_channel_map(map: &[u8]) -> Option<(AudioChannelLayout, LaneOrder)> {
    // Official CLAP values follow this array's order. Independently validate
    // every entry before building a named speaker set in canonical order.
    let position = |id| {
        let id = SurroundChannel::from_raw(id)?.to_raw();
        SPEAKERS.get(usize::from(id)).copied()
    };
    let mut positions = [AudioChannelPosition::Mono; MAX_SURROUND_CHANNELS];
    let positions = positions.get_mut(..map.len())?;
    for (out, &id) in positions.iter_mut().zip(map) {
        *out = position(id)?;
    }
    let layout = AudioChannelLayout::speakers(positions.iter().copied()).ok()?;
    let mut order = LaneOrder([0; MAX_SURROUND_CHANNELS]);
    for (index, &position) in positions.iter().enumerate() {
        order.0[index] = (0..positions.len())
            .find(|&channel| layout.channel_position(channel) == Some(position))?
            as u8;
    }
    Some((layout, order))
}

const SPEAKERS: [AudioChannelPosition; MAX_SURROUND_CHANNELS] = {
    use AudioChannelPosition::*;
    [
        FrontLeft,
        FrontRight,
        FrontCenter,
        LowFrequencyEffects,
        BackLeft,
        BackRight,
        FrontLeftOfCenter,
        FrontRightOfCenter,
        BackCenter,
        SideLeft,
        SideRight,
        TopCenter,
        TopFrontLeft,
        TopFrontCenter,
        TopFrontRight,
        TopBackLeft,
        TopBackCenter,
        TopBackRight,
        TopSideLeft,
        TopSideRight,
    ]
};

#[cfg(test)]
mod tests {
    use super::*;
    use SurroundChannel::*;

    #[test]
    fn side_and_back_speakers_remain_distinct_in_a_reordered_map() {
        let map = |left, right| {
            [
                right,
                FrontRight,
                LowFrequency,
                FrontCenter,
                FrontLeft,
                left,
            ]
            .map(SurroundChannel::to_raw)
        };
        let (side, order) = decode_channel_map(&map(SideLeft, SideRight)).unwrap();
        let (back, _) = decode_channel_map(&map(BackLeft, BackRight)).unwrap();
        assert_eq!(side, AudioChannelLayout::Surround51Side);
        assert_eq!(back, AudioChannelLayout::Surround51Back);
        assert_eq!(
            [0, 1, 2, 3, 4, 5].map(|lane| order.canonical(lane)),
            [5, 1, 3, 2, 0, 4]
        );
        assert_eq!(decode_channel_map(&map(SideLeft, SideLeft)), None);
        assert_eq!(decode_channel_map(&[FrontLeft.to_raw(), u8::MAX]), None);
    }
}
