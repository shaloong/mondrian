use std::collections::BTreeMap;

use super::super::{PlaneChannel, PlaneKind};
use super::{IdLayer, PlaneCatalog, PlaneError, MAX_RANKS};
use exr::meta::attribute::AttributeValue;

#[derive(Default)]
struct Metadata<'a> {
    name: Option<&'a [u8]>,
    hash: Option<&'a [u8]>,
    conversion: Option<&'a [u8]>,
    manifest: Option<&'a [u8]>,
}

pub(super) fn layers(catalog: &PlaneCatalog) -> Result<Vec<IdLayer<'_>>, PlaneError> {
    let mut directory = BTreeMap::<[u8; 7], Metadata<'_>>::new();
    let primary = catalog.projection(0)?.views.default_name();
    for (part, header) in catalog.0.metadata.headers.iter().enumerate() {
        if catalog.projection(part)?.views.default_name() != primary {
            continue;
        }
        for (attribute, value) in &header.own_attributes.other {
            let Some(key) = attribute.bytes().strip_prefix(b"cryptomatte/") else {
                continue;
            };
            let Some((id, [b'/', field @ ..])) = key.split_at_checked(7) else {
                return Err(PlaneError::Invalid("ID metadata path"));
            };
            if !id.iter().all(u8::is_ascii_hexdigit) {
                return Err(PlaneError::Invalid("ID metadata key"));
            }
            let mut key = [0; 7];
            key.copy_from_slice(id);
            key.make_ascii_lowercase();
            let item = directory.entry(key).or_default();
            let slot = match field {
                b"name" => &mut item.name,
                b"hash" => &mut item.hash,
                b"conversion" => &mut item.conversion,
                b"manifest" => &mut item.manifest,
                // In particular, never resolve or open a manifest file path.
                _ => continue,
            };
            let AttributeValue::Text(text) = value else {
                return Err(PlaneError::Invalid("ID metadata type"));
            };
            if slot.replace(text.bytes()).is_some_and(|prior| prior != text.bytes()) {
                return Err(PlaneError::Invalid("conflicting ID metadata"));
            }
        }
    }
    let mut streams = BTreeMap::new();
    for item in directory.into_values() {
        let name = item
            .name
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .filter(|name| (1..=250).contains(&name.len()) && !name.contains('\0'))
            .ok_or(PlaneError::Invalid("ID stream name"))?;
        if item.hash != Some(b"MurmurHash3_32") || item.conversion != Some(b"uint32_to_float32") {
            return Err(PlaneError::Unsupported("ID hash or conversion"));
        }
        let layer = IdLayer { catalog, name, manifest: item.manifest };
        if streams.insert(name, layer).is_some() {
            return Err(PlaneError::Invalid("ambiguous ID stream"));
        }
    }
    Ok(streams.into_values().collect())
}

fn rank(prefix: &str, stream: &str) -> Option<usize> {
    let digits = prefix.strip_prefix(stream)?.as_bytes();
    if digits.len() != 2 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(usize::from(digits[0] - b'0') * 10 + usize::from(digits[1] - b'0'))
}

// Flat channels use <stream>NN.R, while a named part may own an entire rank
// and use R as its channel. Never combine unrelated view or namespace prefixes.
fn component(channel: &PlaneChannel, name: &str, stream: &str) -> Option<(usize, usize)> {
    let (prefix, leaf) = match name.rsplit_once('.') {
        Some(pair) => pair,
        None => (channel.layer.as_deref()?, name),
    };
    let rank = rank(prefix, stream)?;
    let lane = [("R", "red"), ("G", "green"), ("B", "blue"), ("A", "alpha")].iter().position(
        |(short, long)| leaf.eq_ignore_ascii_case(short) || leaf.eq_ignore_ascii_case(long),
    )?;
    Some((rank, lane))
}

pub(super) fn channels(catalog: &PlaneCatalog, name: &str) -> Result<Vec<usize>, PlaneError> {
    let mut slots = [[None; 4]; MAX_RANKS];
    let mut count = 0;
    let view = catalog.projection(0)?.views.default_name();
    for viewed in catalog.channels_for_view(view)? {
        let channel = viewed.channel;
        let index = viewed.index;
        let Some((rank, lane)) = component(channel, &viewed.name, name) else {
            continue;
        };
        if slots[rank][lane].replace(index).is_some() {
            return Err(PlaneError::Invalid("duplicate ID component"));
        }
        if channel.kind == PlaneKind::U32
            || (lane.is_multiple_of(2) && channel.kind != PlaneKind::F32)
        {
            return Err(PlaneError::Unsupported("ID rank precision"));
        }
        count = count.max(rank + 1);
    }
    let first = slots[0][0].ok_or(PlaneError::Invalid("missing first ID rank"))?;
    let primary = &catalog.channels()[first];
    let mut indices = Vec::with_capacity(count * 4);
    for rank in &slots[..count] {
        let mut part = None;
        for lane in rank {
            let index = lane.ok_or(PlaneError::Invalid("incomplete ID rank"))?;
            let channel = &catalog.channels()[index];
            if part.replace(channel.part).is_some_and(|prior| prior != channel.part)
                || channel.data_window != primary.data_window
                || channel.display_window != primary.display_window
                || channel.pixel_aspect != primary.pixel_aspect
            {
                return Err(PlaneError::GridMismatch);
            }
            indices.push(index);
        }
    }
    Ok(indices)
}
