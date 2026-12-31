//! Fail closed before any allocation scales with image dimensions or chunk count.

use std::{
    collections::HashSet,
    fs::File,
    io::{BufRead, BufReader, Read},
};

use exr::{
    compression::Compression,
    meta::{
        attribute::{IntegerBounds, LevelMode, SampleType, Text},
        magic_number, BlockDescription, MetaData, Requirements,
    },
};

use super::{Catalog, MediaFileFingerprint, PlaneChannel, PlaneError, PlaneKind, PlaneWindow};

const MAX_HEADER: usize = 4 * 1024 * 1024;
const MAX_PARTS: usize = 64;
const MAX_ATTRIBUTES: usize = 4096;
pub(super) const MAX_CHANNELS: usize = 1024;
const MAX_CHUNKS: usize = 1 << 18;
const MAX_EDGE: usize = 32768;
const MAX_PIXELS: usize = 1 << 26;
const MAX_BLOCK_BYTES: usize = 16 << 20;

pub(super) fn read(file: &mut File, revision: MediaFileFingerprint) -> Result<Catalog, PlaneError> {
    let bytes = bounded_header(file)?;
    let offset_tables_start = bytes.len() as u64;
    let metadata = MetaData::read_from_buffered(bytes.as_slice(), true)?;
    drop(bytes);

    let mut channels = Vec::new();
    let mut chunks = 0;
    for (part, header) in metadata.headers.iter().enumerate() {
        let data_window = window(header.data_window())?;
        let display_window = window(header.shared_attributes.display_window)?;
        let layer = header.own_attributes.layer_name.as_ref().map(name).transpose()?;
        if metadata.requirements.has_multiple_layers && layer.is_none() {
            return Err(PlaneError::Invalid("missing part name"));
        }
        if header.deep {
            return Err(PlaneError::Unsupported("deep samples"));
        }
        if !matches!(
            header.compression,
            Compression::Uncompressed
                | Compression::RLE
                | Compression::ZIP1
                | Compression::ZIP16
                | Compression::PIZ
        ) {
            return Err(PlaneError::Unsupported(
                "expected lossless flat compression",
            ));
        }
        if let BlockDescription::Tiles(tiles) = header.blocks {
            if tiles.level_mode != LevelMode::Singular {
                return Err(PlaneError::Unsupported("multiple resolution levels"));
            }
            if tiles.tile_size.0 > MAX_EDGE || tiles.tile_size.1 > MAX_EDGE {
                return Err(PlaneError::Limit("tile size"));
            }
        }
        chunks += header.chunk_count;
        if chunks > MAX_CHUNKS || channels.len() + header.channels.list.len() > MAX_CHANNELS {
            return Err(PlaneError::Limit("chunk or channel count"));
        }
        if header
            .max_block_pixel_size()
            .area()
            .checked_mul(header.channels.bytes_per_pixel)
            .is_none_or(|size| size > MAX_BLOCK_BYTES)
        {
            return Err(PlaneError::Limit("block size"));
        }
        for channel in &header.channels.list {
            channels.push(PlaneChannel {
                part,
                layer: layer.clone(),
                name: name(&channel.name)?,
                kind: match channel.sample_type {
                    SampleType::F16 => PlaneKind::F16,
                    SampleType::F32 => PlaneKind::F32,
                    SampleType::U32 => PlaneKind::U32,
                },
                data_window,
                display_window,
                pixel_aspect: header.shared_attributes.pixel_aspect,
            });
        }
    }
    MetaData::validate(&metadata.headers, true)?;
    if offset_tables_start + (chunks as u64) * 8 >= revision.len.unwrap_or_default() {
        return Err(PlaneError::Invalid("truncated offset table"));
    }
    Ok(Catalog { revision, metadata, offset_tables_start, channels })
}

fn name(text: &Text) -> Result<String, PlaneError> {
    if !(1..=255).contains(&text.bytes().len()) || text.bytes().contains(&0) {
        return Err(PlaneError::Invalid("channel or layer name"));
    }
    std::str::from_utf8(text.bytes())
        .map(str::to_owned)
        .map_err(|_| PlaneError::Unsupported("non-UTF-8 identifier"))
}

fn window(bounds: IntegerBounds) -> Result<PlaneWindow, PlaneError> {
    let (width, height) = (bounds.size.0, bounds.size.1);
    if !(1..=MAX_EDGE).contains(&width)
        || !(1..=MAX_EDGE).contains(&height)
        || width * height > MAX_PIXELS
    {
        return Err(PlaneError::Limit("window dimensions"));
    }
    Ok(PlaneWindow {
        origin: [bounds.position.0, bounds.position.1],
        size: [width as u32, height as u32],
    })
}

// Bound attribute envelopes before the library expands variable-length lists.
// A byte cap alone does not bound the number of parts, or catch duplicate
// attributes that would otherwise silently replace a channel or window.
fn bounded_header(file: &mut File) -> Result<Vec<u8>, PlaneError> {
    let mut source = BufReader::new(file).take(MAX_HEADER as u64);
    let mut bytes = vec![0; 8];
    source.read_exact(&mut bytes)?;
    let mut prefix = bytes.as_slice();
    magic_number::validate_exr(&mut prefix)?;
    let requirements = Requirements::read(&mut prefix)?;
    requirements.validate()?;
    if requirements.has_deep_data {
        return Err(PlaneError::Unsupported("deep samples"));
    }
    let mut attributes = 0;
    let mut structured_bytes = 0;
    for _ in 0..MAX_PARTS {
        let mut names = HashSet::new();
        while let Some(key) = field(&mut source, &mut bytes)? {
            attributes += 1;
            if attributes > MAX_ATTRIBUTES {
                return Err(PlaneError::Limit("attribute count"));
            }
            let kind = field(&mut source, &mut bytes)?
                .ok_or(PlaneError::Invalid("empty attribute type"))?;
            let mut length = [0; 4];
            source.read_exact(&mut length)?;
            bytes.extend(length);
            let size = u32::from_le_bytes(length) as usize;
            if size > source.limit() as usize {
                return Err(PlaneError::Limit("header size"));
            }
            if !valid_layout_attribute(&key, &kind, size) {
                return Err(PlaneError::Invalid("attribute type or size"));
            }
            if !names.insert(key) {
                return Err(PlaneError::Invalid("duplicate header attribute"));
            }
            if matches!(kind.as_slice(), b"chlist" | b"stringvector") {
                structured_bytes += size;
                if structured_bytes > 256 * 1024 {
                    return Err(PlaneError::Limit("variable-length attribute lists"));
                }
            }
            let start = bytes.len();
            bytes.resize(start + size, 0);
            source.read_exact(&mut bytes[start..])?;
            if kind == b"chlist" {
                validate_channel_list(&bytes[start..])?;
            }
            if kind == b"box2i" {
                // The library normalizes reversed bounds. They are not a
                // valid source coordinate transform for the primary decoder.
                let corners = bytes[start..].as_chunks::<4>().0;
                if size != 16
                    || i32::from_le_bytes(corners[0]) > i32::from_le_bytes(corners[2])
                    || i32::from_le_bytes(corners[1]) > i32::from_le_bytes(corners[3])
                {
                    return Err(PlaneError::Invalid("reversed or malformed window"));
                }
            }
        }
        if !names.contains(b"pixelAspectRatio".as_slice()) {
            return Err(PlaneError::Invalid("missing pixel aspect ratio"));
        }
        if !requirements.has_multiple_layers {
            return Ok(bytes);
        }
        if source.fill_buf()?.first() == Some(&0) {
            bytes.push(0);
            return Ok(bytes);
        }
    }
    Err(PlaneError::Limit("part count"))
}

// Optional attributes with the wrong type would be ignored and replaced
// by defaults. Do not silently change the part identity or sampling grid.
fn valid_layout_attribute(key: &[u8], kind: &[u8], size: usize) -> bool {
    match key {
        b"channels" => kind == b"chlist",
        b"view" => kind == b"string" && (1..=255).contains(&size),
        b"multiView" => kind == b"stringvector" && (5..=16576).contains(&size),
        b"worldToCamera" | b"worldToNDC" => kind == b"m44f" && size == 64,
        b"dataWindow" | b"displayWindow" => kind == b"box2i" && size == 16,
        b"pixelAspectRatio" => kind == b"float" && size == 4,
        b"name" | b"type" => kind == b"string" && size <= 255,
        b"tiles" => kind == b"tiledesc" && size == 9,
        b"chunkCount" => kind == b"int" && size == 4,
        b"compression" => kind == b"compression" && size == 1,
        b"lineOrder" => kind == b"lineOrder" && size == 1,
        _ => true,
    }
}

// Require exactly one terminator after the final channel. A second list
// hidden after an early NUL must not be interpreted differently by decoders.
fn validate_channel_list(mut bytes: &[u8]) -> Result<(), PlaneError> {
    for _ in 0..MAX_CHANNELS {
        let len = bytes
            .iter()
            .position(|&b| b == 0)
            .filter(|len| (1..=255).contains(len))
            .ok_or(PlaneError::Invalid("channel name"))?;
        // name plus NUL, type, linearity/reserved and two sampling factors
        bytes = bytes.get(len + 17..).ok_or(PlaneError::Invalid("channel descriptor"))?;
        if bytes == [0] {
            return Ok(());
        }
    }
    Err(PlaneError::Limit("channel count"))
}

fn field(source: &mut impl BufRead, bytes: &mut Vec<u8>) -> Result<Option<Vec<u8>>, PlaneError> {
    let start = bytes.len();
    let len = source.take(256).read_until(0, bytes)?;
    if len == 0 || bytes.last() != Some(&0) {
        return Err(PlaneError::Invalid("unterminated attribute"));
    }
    Ok((len > 1).then(|| bytes[start..start + len - 1].to_vec()))
}
