//! Select original weighted ID ranks before filtering the resulting coverage.
//! Names and raw IDs travel with the compiled op, never with the device kernel.

mod filter;
#[cfg(test)]
mod tests;

use super::{AuxiliaryFloatFrame, AuxiliarySampling, EffectRasterRegion, NativeGrid, PlaneKind};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    hash::{Hash, Hasher},
};

const MAX_LIST_BYTES: usize = 64 * 1024;
const MAX_IDS: usize = 1024;
const MAX_NAME: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdMode {
    Object,
    Material,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum IdChannel {
    Rgba,
    Red,
    Green,
    Blue,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum IdEntry {
    Name(Box<str>),
    Hash(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultiIdList {
    entries: Box<[IdEntry]>,
    digest: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MultiIdError {
    #[error(
        "ID list requires names or eight-digit hexadecimal hashes separated by commas or newlines"
    )]
    InvalidList,
    #[error("ID list exceeds 64 KiB, 1024 entries or 1024 UTF-8 bytes per name")]
    ListLimit,
    #[error("edge expansion must be finite and in -20..=20 pixels")]
    InvalidRadius,
}

impl MultiIdList {
    /// Quoted names use JSON string escapes. An empty editor means bypass.
    pub fn parse(text: &str) -> Result<Option<Self>, MultiIdError> {
        if text.len() > MAX_LIST_BYTES {
            return Err(MultiIdError::ListLimit);
        }
        let mut remaining = text.trim();
        if remaining.is_empty() {
            return Ok(None);
        }
        let mut entries = BTreeSet::new();
        while !remaining.is_empty() {
            if entries.len() >= MAX_IDS {
                return Err(MultiIdError::ListLimit);
            }
            let value = if remaining.starts_with('"') {
                let mut stream =
                    serde_json::Deserializer::from_str(remaining).into_iter::<String>();
                let name = stream.next().and_then(Result::ok).ok_or(MultiIdError::InvalidList)?;
                remaining = &remaining[stream.byte_offset()..];
                IdEntry::Name(name.into_boxed_str())
            } else {
                let end = remaining.find([',', '\n', '\r']).unwrap_or(remaining.len());
                let token = remaining[..end].trim();
                remaining = &remaining[end..];
                let prefixed = token.strip_prefix("0x").or_else(|| token.strip_prefix("0X"));
                let digits = prefixed.unwrap_or(token);
                if digits.len() == 8 && digits.bytes().all(|b| b.is_ascii_hexdigit()) {
                    IdEntry::Hash(
                        u32::from_str_radix(digits, 16).map_err(|_| MultiIdError::InvalidList)?,
                    )
                } else if prefixed.is_some() || token.contains('"') {
                    return Err(MultiIdError::InvalidList);
                } else {
                    IdEntry::Name(token.into())
                }
            };
            if let IdEntry::Name(name) = &value {
                if name.is_empty() || name.contains('\0') {
                    return Err(MultiIdError::InvalidList);
                }
                if name.len() > MAX_NAME {
                    return Err(MultiIdError::ListLimit);
                }
            }
            entries.insert(value);
            remaining = remaining.trim_start_matches([' ', '\t']);
            if !remaining.is_empty() {
                remaining = remaining
                    .strip_prefix([',', '\n', '\r'])
                    .ok_or(MultiIdError::InvalidList)?
                    .trim_start();
                if remaining.is_empty() {
                    return Err(MultiIdError::InvalidList);
                }
            }
        }
        let mut hash = Sha256::new();
        hash.update(b"mondrian.native.weighted-ids.v1");
        let entries = entries.into_iter().collect::<Box<[_]>>();
        for entry in &entries {
            match entry {
                IdEntry::Hash(id) => {
                    hash.update([0]);
                    hash.update(id.to_le_bytes());
                }
                IdEntry::Name(name) => {
                    hash.update([1]);
                    hash.update((name.len() as u32).to_le_bytes());
                    hash.update(name.as_bytes());
                }
            }
        }
        Ok(Some(Self { entries, digest: hash.finalize().into() }))
    }
    pub fn entries(&self) -> &[IdEntry] {
        &self.entries
    }
    pub fn fingerprint(&self) -> [u8; 32] {
        self.digest
    }
    pub(crate) fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            + size_of::<usize>() * 2
            + size_of_val(&*self.entries)
            + self
                .entries
                .iter()
                .map(|x| match x {
                    IdEntry::Name(name) => name.len(),
                    IdEntry::Hash(_) => 0,
                })
                .sum::<usize>()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MultiIdMatteGrade {
    mode: IdMode,
    selection: [u8; 32],
    channel: IdChannel,
    preserve: bool,
    show: bool,
    expansion: f32,
}

impl Hash for MultiIdMatteGrade {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.plane().hash(state);
        self.gpu_controls().hash(state);
    }
}

impl MultiIdMatteGrade {
    pub fn new(
        mode: IdMode,
        list: &MultiIdList,
        channel: IdChannel,
        preserve: bool,
        show: bool,
        expansion: f32,
    ) -> Result<Self, MultiIdError> {
        if !(-20.0..=20.0).contains(&expansion) {
            return Err(MultiIdError::InvalidRadius);
        }
        Ok(Self {
            mode,
            selection: list.fingerprint(),
            channel,
            preserve,
            show,
            expansion: if expansion == 0. { 0. } else { expansion },
        })
    }
    pub const fn plane(self) -> PlaneKind {
        PlaneKind::MultiId { mode: self.mode, selection: self.selection }
    }
    pub fn matches(self, list: &MultiIdList) -> bool {
        self.selection == list.fingerprint()
    }
    pub const fn sampling(self) -> AuxiliarySampling {
        AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP
    }
    pub fn required_input_halo_pixels(self) -> u32 {
        self.expansion.abs().ceil() as u32
    }
    pub fn estimated_cost(self) -> u32 {
        4 + 4 * self.required_input_halo_pixels()
    }
    pub(crate) fn scratch_bytes(self, width: u32, height: u32) -> usize {
        filter::scratch_bytes(width, height, self.required_input_halo_pixels())
    }
    pub fn gpu_controls(self) -> [[u32; 4]; 2] {
        let radius = self.expansion.abs();
        [
            [
                self.channel as u32,
                self.preserve as u32,
                self.show as u32,
                (self.expansion < 0.) as u32,
            ],
            [
                radius as u32,
                radius.fract().to_bits(),
                self.required_input_halo_pixels(),
                0,
            ],
        ]
    }

    fn mask(self, pixel: [f32; 4]) -> f32 {
        let [weight, y, z, valid] = pixel;
        if valid != 1. || y != 0. || z != 0. || !(0.0..=1.).contains(&weight) {
            return 0.;
        }
        if self.preserve {
            weight
        } else {
            f32::from(weight >= 0.5)
        }
    }
    fn write(self, pixel: &mut [f32; 4], mask: f32) {
        if self.show {
            *pixel = [mask, mask, mask, 1.];
            return;
        }
        match self.channel {
            // The selected weights already include geometric coverage. At an
            // antialiased edge the original alpha is an upper bound, not a gain.
            IdChannel::Rgba => pixel[3] = pixel[3].clamp(0., 1.).min(mask),
            IdChannel::Red => pixel[0] = mask,
            IdChannel::Green => pixel[1] = mask,
            IdChannel::Blue => pixel[2] = mask,
        }
    }
}

pub fn multi_id_matte_frame_f32(
    primary: &mut [[f32; 4]],
    width: u32,
    height: u32,
    plane: AuxiliaryFloatFrame<'_>,
    grade: MultiIdMatteGrade,
) -> bool {
    apply(
        primary,
        EffectRasterRegion::full_frame(width, height),
        plane,
        grade,
        &mut || Ok::<_, std::convert::Infallible>(()),
    )
    .unwrap_or(false)
}

pub(crate) fn apply<E>(
    primary: &mut [[f32; 4]],
    region: EffectRasterRegion,
    plane: AuxiliaryFloatFrame<'_>,
    grade: MultiIdMatteGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let Some(grid) = NativeGrid::new(primary.len(), region, plane) else {
        return Ok(false);
    };
    checkpoint()?;
    if grade.expansion != 0. {
        return filter::expand(primary, region, grid, grade, checkpoint);
    }
    for (dy, row) in primary.chunks_mut(region.row_width()).enumerate() {
        checkpoint()?;
        for (dx, pixel) in row.iter_mut().enumerate() {
            if dx > 0 && dx.is_multiple_of(4096) {
                checkpoint()?;
            }
            grade.write(
                pixel,
                grade.mask(
                    grid.sample(region.x() as u32 + dx as u32, region.y() as u32 + dy as u32),
                ),
            );
        }
    }
    Ok(true)
}
