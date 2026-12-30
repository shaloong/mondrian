//! Bounds for persisted motion measurements. Validate collection lengths as
//! the decoder walks the input, independently of later cross-field checks.

use serde::{
    de::{Error, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use std::{fmt, ops::RangeInclusive};

/// Maximum number of measurements retained per analysis.
pub const MAX_TRACK_FRAMES: usize = 10_000;
/// Decoder and replay use one maximum analysis raster dimension.
pub const MAX_TRACK_RASTER_DIMENSION: u32 = 2048;
pub(super) const MAX_POINTS: usize = 10;
pub(super) const MIN_EDGE: u32 = 16;

pub(super) fn valid_raster(raster: [u32; 2]) -> bool {
    raster.iter().all(|n| (MIN_EDGE..=MAX_TRACK_RASTER_DIMENSION).contains(n))
}

pub(super) fn frames<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Box<[T]>, D::Error> {
    slice(d, 1..=MAX_TRACK_FRAMES)
}

pub(super) fn points<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Box<[T]>, D::Error> {
    slice(d, 1..=MAX_POINTS)
}

pub(super) fn segments<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Box<[T]>, D::Error> {
    // The first frame has no predecessor.
    slice(d, 0..=MAX_TRACK_FRAMES - 1)
}

pub(super) fn slice<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
    count: RangeInclusive<usize>,
) -> Result<Box<[T]>, D::Error> {
    mapped(d, count, Ok).map(Vec::into_boxed_slice)
}

/// Decode directly into the final row type, including compact mesh keys whose
/// times require canonicality checks before conversion to TimelineTime.
pub(super) fn mapped<'de, D: Deserializer<'de>, T: Deserialize<'de>, U>(
    d: D,
    count: RangeInclusive<usize>,
    convert: fn(T) -> Result<U, &'static str>,
) -> Result<Vec<U>, D::Error> {
    d.deserialize_seq(Rows { count, convert })
}

struct Rows<T, U> {
    count: RangeInclusive<usize>,
    convert: fn(T) -> Result<U, &'static str>,
}

impl<'de, T: Deserialize<'de>, U> Visitor<'de> for Rows<T, U> {
    type Value = Vec<U>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} to {} motion entries",
            self.count.start(),
            self.count.end()
        )
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let limit = *self.count.end();
        let hint = seq.size_hint().unwrap_or(0);
        if hint > limit {
            return Err(A::Error::invalid_length(hint, &self));
        }
        let mut rows = Vec::with_capacity(hint);
        while rows.len() < limit {
            let Some(row) = seq.next_element()? else {
                if !self.count.contains(&rows.len()) {
                    return Err(A::Error::invalid_length(rows.len(), &self));
                }
                return Ok(rows);
            };
            // Lengthless streams grow geometrically, capped at the wire limit.
            if rows.len() == rows.capacity() {
                rows.reserve_exact(rows.len().max(4).min(limit - rows.len()));
            }
            rows.push((self.convert)(row).map_err(A::Error::custom)?);
        }
        // Probe for the terminator without decoding an extra (possibly nested)
        // row or walking the rest of an overlong stream.
        seq.next_element::<Overflow>()?;
        Ok(rows)
    }
}

enum Overflow {}
impl<'de> Deserialize<'de> for Overflow {
    fn deserialize<D: Deserializer<'de>>(_: D) -> Result<Self, D::Error> {
        Err(D::Error::custom("motion entry count exceeds its limit"))
    }
}

#[cfg(test)]
mod tests;
