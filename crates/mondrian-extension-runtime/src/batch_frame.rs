//! Shared wire validation for the built-in and external batch workers.
//! Transport framing belongs to the respective protocol adapter.
use crate::{batch, Layout};
use std::io::{self, Read};

pub struct Batch {
    pub rows: u8,
    pub reads: u8,
    pub writes: u8,
    pub values: Vec<u8>,
}

impl Batch {
    pub fn read(input: &mut impl Read, rows: u8, reads: u8, writes: u8) -> io::Result<Self> {
        let invalid = |message| io::Error::new(io::ErrorKind::InvalidData, message);
        let layout = Layout::BatchV1 { reads, writes };
        let count = layout.count(rows).ok_or_else(|| invalid("invalid batch shape"))?;
        let mut values = vec![0u8; count * 4];
        input.read_exact(&mut values)?;
        for row in values.as_chunks::<{ batch::WIDTH * 4 }>().0 {
            let lanes = row.as_chunks::<4>().0;
            let floats = std::array::from_fn(|i| f32::from_le_bytes(lanes[i]));
            batch::Clip::checked(floats, reads & batch::ALL)
                .ok_or_else(|| invalid("invalid visual row"))?;
        }
        let mask = layout.time_mask();
        if mask != 0 {
            let start = values.len();
            const BYTES: usize = batch::TIME_WORDS * 8;
            values.resize(start + usize::from(rows) * BYTES, 0);
            input.read_exact(&mut values[start..])?;
            for row in values[start..].as_chunks::<BYTES>().0 {
                let lanes = row.as_chunks::<8>().0;
                let words = std::array::from_fn(|i| i64::from_le_bytes(lanes[i]));
                batch::Timing::checked(words, mask).ok_or_else(|| invalid("invalid timing row"))?;
            }
        }
        Ok(Self { rows, reads, writes, values })
    }
}
