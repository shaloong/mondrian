use std::{
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
};

use exr::{
    block::{
        chunk::{Chunk, CompressedBlock, CompressedScanLineBlock, CompressedTileBlock},
        UncompressedBlock,
    },
    compression::Compression,
    math::Vec2,
    meta::{attribute::SampleType, header::Header, BlockDescription},
    prelude::f16,
};

use super::{header::MAX_CHANNELS, Catalog, PlaneError, PlaneKind, PlaneSamples};

const IO_BUFFER: usize = 64 << 10;
const MAX_WORKING_SET: usize = 512 << 20;
const MAX_EXPANDED_BYTES: u64 = 4 << 30;
type Offset = (u64, usize);

pub(super) fn working_set_bytes(catalog: &Catalog, indices: &[usize]) -> Result<usize, PlaneError> {
    if indices.is_empty() || indices.len() > catalog.channels.len() {
        return Err(PlaneError::Selection);
    }
    let mut selected = [false; MAX_CHANNELS];
    let mut output = 0usize;
    for &index in indices {
        let channel = catalog.channels.get(index).ok_or(PlaneError::Selection)?;
        if std::mem::replace(&mut selected[index], true) {
            return Err(PlaneError::Selection);
        }
        let size = catalog.metadata.headers[channel.part].layer_size;
        output = output.checked_add(size.area() * 4).ok_or(PlaneError::Limit("output size"))?;
    }

    block_working_set(catalog, indices, output)
}

// The regular reader retains all requested samples. Streaming reductions
// account for just their accumulated output but decode the same native blocks.
pub(super) fn block_working_set(
    catalog: &Catalog,
    indices: &[usize],
    output: usize,
) -> Result<usize, PlaneError> {
    let mut scratch = 0;
    let mut expanded = 0u64;
    for (part, header) in catalog.metadata.headers.iter().enumerate() {
        if !indices.iter().any(|&i| catalog.channels[i].part == part) {
            continue;
        }
        // Decoding one channel still decompresses whole blocks of that part.
        expanded += header.layer_size.area() as u64 * header.channels.bytes_per_pixel as u64;
        if expanded > MAX_EXPANDED_BYTES {
            return Err(PlaneError::Limit("decompression workload"));
        }
        // One compressed block, native bytes, predictor/reordering scratch,
        // and (for PIZ only) the fixed symbol, decoding and lookup tables.
        let tables = if header.compression == Compression::PIZ {
            4 << 20
        } else {
            0
        };
        scratch = scratch.max(
            header.chunk_count * size_of::<Offset>() + 4 * header.max_block_byte_size() + tables,
        );
    }
    // Include small decoder state, output descriptors, channel routing and
    // local line indices even for a single-row/single-channel request.
    let overhead = IO_BUFFER + (128 << 10);
    output
        .checked_add(scratch + overhead)
        .filter(|&bytes| bytes <= MAX_WORKING_SET)
        .ok_or(PlaneError::Limit("working set"))
}

pub(super) fn read(
    file: &mut File,
    catalog: &Catalog,
    indices: &[usize],
    cancelled: &mut impl FnMut() -> bool,
) -> Result<Vec<PlaneSamples>, PlaneError> {
    let mut outputs = Vec::with_capacity(indices.len());
    for &index in indices {
        if cancelled() {
            return Err(PlaneError::Cancelled);
        }
        let channel = &catalog.channels[index];
        let len = catalog.metadata.headers[channel.part].layer_size.area();
        outputs.push(match channel.kind {
            PlaneKind::F16 | PlaneKind::F32 => PlaneSamples::Float(allocate(len)?),
            PlaneKind::U32 => PlaneSamples::Uint(allocate(len)?),
        });
    }
    read_blocks(
        file,
        catalog,
        indices,
        cancelled,
        |header, block, destinations, _| copy_channels(header, block, destinations, &mut outputs),
    )?;
    Ok(outputs)
}

pub(super) fn read_blocks<C: FnMut() -> bool>(
    file: &mut File,
    catalog: &Catalog,
    indices: &[usize],
    cancelled: &mut C,
    mut visit: impl FnMut(
        &Header,
        UncompressedBlock,
        &[Option<usize>],
        &mut C,
    ) -> Result<(), PlaneError>,
) -> Result<(), PlaneError> {
    let mut routes = vec![None; catalog.channels.len()];
    for (output, &index) in indices.iter().enumerate() {
        routes[index] = Some(output);
    }

    let mut reader = BufReader::with_capacity(IO_BUFFER, file);
    let headers = &catalog.metadata.headers;
    let mut table = catalog.offset_tables_start;
    let first_chunk = table + headers.iter().map(|h| h.chunk_count as u64 * 8).sum::<u64>();
    let mut first_channel = 0;
    for (part, header) in headers.iter().enumerate() {
        let next_channel = first_channel + header.channels.list.len();
        let destinations = &routes[first_channel..next_channel];
        first_channel = next_channel;
        let current_table = table;
        table += header.chunk_count as u64 * 8;
        if destinations.iter().all(Option::is_none) {
            continue;
        }
        reader.seek(SeekFrom::Start(current_table))?;
        let offsets = offsets(
            &mut reader,
            header.chunk_count,
            first_chunk,
            catalog.revision.len.unwrap_or_default(),
            cancelled,
        )?;
        let mut end = 0;
        for (start, ordinal) in offsets {
            if cancelled() {
                return Err(PlaneError::Cancelled);
            }
            if start < end {
                return Err(PlaneError::Invalid("overlapping blocks"));
            }
            if start != end {
                reader.seek(SeekFrom::Start(start))?;
            }
            let (chunk, bytes) = read_chunk(&mut reader, catalog, part, ordinal)?;
            end = start.checked_add(bytes).ok_or(PlaneError::Invalid("block end"))?;
            let block = UncompressedBlock::decompress_chunk(chunk, &catalog.metadata, true)?;
            visit(header, block, destinations, cancelled)?;
        }
    }
    if cancelled() {
        return Err(PlaneError::Cancelled);
    }
    Ok(())
}

pub(super) fn allocate<T: Default + Copy>(len: usize) -> Result<Vec<T>, PlaneError> {
    let mut data = Vec::new();
    data.try_reserve_exact(len).map_err(|_| PlaneError::Limit("plane allocation"))?;
    data.resize(len, T::default());
    Ok(data)
}

// Retain table ordinals when sorting by file position. This both allows
// decreasing-y files and proves each expected block is present exactly once.
fn offsets(
    reader: &mut impl Read,
    count: usize,
    first_chunk: u64,
    file_size: u64,
    cancelled: &mut impl FnMut() -> bool,
) -> Result<Vec<Offset>, PlaneError> {
    let mut offsets = Vec::with_capacity(count);
    for ordinal in 0..count {
        if ordinal % 4096 == 0 && cancelled() {
            return Err(PlaneError::Cancelled);
        }
        let mut raw = [0; 8];
        reader.read_exact(&mut raw)?;
        let offset = u64::from_le_bytes(raw);
        if !(first_chunk..file_size).contains(&offset) {
            return Err(PlaneError::Invalid("block offset"));
        }
        offsets.push((offset, ordinal));
    }
    offsets.sort_unstable();
    Ok(offsets)
}

// Check the part before allocating the payload. A damaged table may otherwise
// redirect a small request to a part whose blocks exceed the admitted budget.
fn read_chunk(
    reader: &mut impl Read,
    catalog: &Catalog,
    part: usize,
    ordinal: usize,
) -> Result<(Chunk, u64), PlaneError> {
    let mut prefix = 0;
    if catalog.metadata.requirements.has_multiple_layers {
        let mut raw = [0; 4];
        reader.read_exact(&mut raw)?;
        if u32::from_le_bytes(raw) as usize != part {
            return Err(PlaneError::Invalid("block part"));
        }
        prefix = 4;
    }
    let header = &catalog.metadata.headers[part];
    // The final block of each row or column may be smaller. Bound even
    // malformed payloads by the exact expanded size of the expected slot.
    let Vec2(width, height) = header.max_block_pixel_size();
    let columns = header.layer_size.0.div_ceil(width);
    let tile = Vec2(ordinal % columns, ordinal / columns);
    let limit = width.min(header.layer_size.0 - tile.0 * width)
        * height.min(header.layer_size.1 - tile.1 * height)
        * header.channels.bytes_per_pixel;
    let (compressed_block, bytes) = match header.blocks {
        BlockDescription::ScanLines => {
            let block = CompressedScanLineBlock::read(reader, limit)?;
            let expected_y = header.own_attributes.layer_position.1 as i64
                + (ordinal * header.compression.scan_lines_per_block()) as i64;
            if i64::from(block.y_coordinate) != expected_y {
                return Err(PlaneError::Invalid("scanline position"));
            }
            let bytes = 8 + block.compressed_pixels_le.len() as u64;
            (CompressedBlock::ScanLine(block), bytes)
        }
        BlockDescription::Tiles(_) => {
            let block = CompressedTileBlock::read(reader, limit)?;
            if block.coordinates.level_index != Vec2(0, 0) || block.coordinates.tile_index != tile {
                return Err(PlaneError::Invalid("tile position"));
            }
            let bytes = 20 + block.compressed_pixels_le.len() as u64;
            (CompressedBlock::Tile(block), bytes)
        }
    };
    Ok((
        Chunk { layer_index: part, compressed_block },
        prefix + bytes,
    ))
}

fn copy_channels(
    header: &Header,
    block: UncompressedBlock,
    destinations: &[Option<usize>],
    outputs: &mut [PlaneSamples],
) -> Result<(), PlaneError> {
    let width = header.layer_size.0;
    for line in block.lines(&header.channels) {
        let Some(index) = destinations[line.location.channel] else {
            continue;
        };
        let Vec2(x, y) = line.location.position;
        let start = y * width + x;
        let range = start..start + line.location.sample_count;
        let kind = header.channels.list[line.location.channel].sample_type;
        match (&mut outputs[index], kind) {
            (PlaneSamples::Uint(samples), SampleType::U32) => {
                for (dst, &bytes) in samples[range].iter_mut().zip(line.value.as_chunks::<4>().0) {
                    *dst = u32::from_ne_bytes(bytes);
                }
            }
            (PlaneSamples::Float(samples), SampleType::F32) => {
                for (dst, &bytes) in samples[range].iter_mut().zip(line.value.as_chunks::<4>().0) {
                    *dst = f32::from_ne_bytes(bytes);
                }
            }
            (PlaneSamples::Float(samples), SampleType::F16) => {
                for (dst, &bytes) in samples[range].iter_mut().zip(line.value.as_chunks::<2>().0) {
                    *dst = f16::from_ne_bytes(bytes).to_f32();
                }
            }
            _ => return Err(PlaneError::Invalid("sample type")),
        }
    }
    Ok(())
}
