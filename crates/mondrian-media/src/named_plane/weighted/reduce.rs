use exr::{block::UncompressedBlock, meta::header::Header, prelude::f16};

use super::{PlaneError, MAX_RANKS};

// Only the current row's slices are retained. Channel order is lexical in a
// file, so an A weight can precede its B identifier, even across edge tiles.
pub(super) fn block(
    header: &Header,
    block: UncompressedBlock,
    routes: &[Option<usize>],
    selected: &[u32],
    output: &mut [f32],
    cancelled: &mut impl FnMut() -> bool,
) -> Result<(), PlaneError> {
    let mut ranks = [0; MAX_RANKS];
    let mut count = 0;
    for &route in routes.iter().flatten() {
        if route.is_multiple_of(4) {
            ranks[count] = route;
            count += 1;
        }
    }
    ranks[..count].sort_unstable();
    let mut slices = [&[][..]; MAX_RANKS * 4];
    for line in block.lines(&header.channels) {
        if let Some(route) = routes[line.location.channel] {
            slices[route] = line.value;
        }
        if line.location.channel + 1 != routes.len() {
            continue;
        }
        if cancelled() {
            return Err(PlaneError::Cancelled);
        }
        let origin = line.location.position;
        let start = origin.1 * header.layer_size.0 + origin.0;
        let row = &mut output[start..start + line.location.sample_count];
        for &base in &ranks[..count] {
            for i in [base, base + 2] {
                let ids = slices[i].as_chunks::<4>().0;
                let amounts = slices[i + 1];
                if amounts.len() == row.len() * 4 {
                    accumulate(
                        row,
                        ids,
                        amounts.as_chunks::<4>().0.iter().copied().map(f32::from_ne_bytes),
                        selected,
                    )?;
                } else {
                    accumulate(
                        row,
                        ids,
                        amounts.as_chunks::<2>().0.iter().map(|&a| f16::from_ne_bytes(a).to_f32()),
                        selected,
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn accumulate(
    output: &mut [f32],
    ids: &[[u8; 4]],
    weights: impl ExactSizeIterator<Item = f32>,
    selected: &[u32],
) -> Result<(), PlaneError> {
    if ids.len() != output.len() || weights.len() != output.len() {
        return Err(PlaneError::Invalid("ID row width"));
    }
    for ((coverage, &bytes), weight) in output.iter_mut().zip(ids).zip(weights) {
        if !(0.0..=1.0).contains(&weight) {
            return Err(PlaneError::Invalid("ID weight"));
        }
        if weight == 0. {
            continue;
        }
        let bits = u32::from_ne_bytes(bytes);
        // Zero denotes background. Nonzero contributions must use the
        // declared conversion, with a finite, non-subnormal encoded ID.
        if bits == 0 {
            continue;
        }
        if matches!((bits >> 23) & 0xff, 0 | 255) {
            return Err(PlaneError::Invalid("ID encoding"));
        }
        if selected.binary_search(&bits).is_ok() {
            *coverage = (*coverage + weight).min(1.);
        }
    }
    Ok(())
}
