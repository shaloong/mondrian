//! Batch v1 is shared by the host, interpreter and no_std SDK.
//! Unselected lanes are zero, never an implicit copy of the selection.
pub const WIDTH: usize = 8;
pub const MAX_ROWS: usize = 32;
pub const POSITION: u8 = 1;
pub const SCALE: u8 = 2;
pub const ANCHOR: u8 = 4;
pub const ROTATION: u8 = 8;
pub const OPACITY: u8 = 16;
pub const ALL: u8 = POSITION | SCALE | ANCHOR | ROTATION | OPACITY;

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Clip {
    /// Exact sequence times are input only. Undeclared fields stay absent.
    pub timing: Timing,
    pub position: Option<[f32; 2]>,
    pub scale: Option<[f32; 2]>,
    pub anchor: Option<[f32; 2]>,
    pub rotation_degrees: Option<f32>,
    pub opacity: Option<f32>,
}

impl Clip {
    pub fn mask(&self) -> u8 {
        self.timing.mask()
            | (u8::from(self.position.is_some()) * POSITION)
            | (u8::from(self.scale.is_some()) * SCALE)
            | (u8::from(self.anchor.is_some()) * ANCHOR)
            | (u8::from(self.rotation_degrees.is_some()) * ROTATION)
            | (u8::from(self.opacity.is_some()) * OPACITY)
    }

    pub fn pack(&self) -> [f32; WIDTH] {
        let [x, y] = self.position.unwrap_or_default();
        let [sx, sy] = self.scale.unwrap_or_default();
        let [ax, ay] = self.anchor.unwrap_or_default();
        [
            x,
            y,
            sx,
            sy,
            ax,
            ay,
            self.rotation_degrees.unwrap_or_default(),
            self.opacity.unwrap_or_default(),
        ]
    }

    pub fn checked(row: [f32; WIDTH], mask: u8) -> Option<Self> {
        let clip = Self::unpack(row, mask);
        (mask == clip.mask()
            && row.iter().all(|n| n.is_finite())
            && clip.pack().map(f32::to_bits) == row.map(f32::to_bits))
        .then_some(clip)
    }

    pub fn unpack(row: [f32; WIDTH], mask: u8) -> Self {
        Self {
            timing: Timing::default(),
            position: (mask & POSITION != 0).then_some([row[0], row[1]]),
            scale: (mask & SCALE != 0).then_some([row[2], row[3]]),
            anchor: (mask & ANCHOR != 0).then_some([row[4], row[5]]),
            rotation_degrees: (mask & ROTATION != 0).then_some(row[6]),
            opacity: (mask & OPACITY != 0).then_some(row[7]),
        }
    }
}

/// Read-only fields occupy the high bits of the batch read mask.
pub const START: u8 = 1 << 5;
/// Exclusive end on the sequence timeline.
pub const END: u8 = 1 << 6;
/// Clip duration, independent of the display timecode origin.
pub const DURATION: u8 = 1 << 7;
/// Mask of all exact time queries.
pub const TIMES: u8 = START | END | DURATION;
/// Three signed numerator and positive denominator pairs, in seconds.
pub const TIME_WORDS: usize = 6;

/// A transport value copied from the timeline. Never used to schedule edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Time {
    numerator: i64,
    denominator: core::num::NonZeroI64,
}

impl Time {
    /// Preserve the timeline owner's reduced fraction without rounding.
    pub fn new(numerator: i64, denominator: i64) -> Option<Self> {
        if denominator <= 0 {
            return None;
        }
        Some(Self {
            numerator,
            denominator: core::num::NonZeroI64::new(denominator)?,
        })
    }

    /// Compare two sequence times exactly. Both denominators are positive,
    /// and the product of any two i64 values fits into i128.
    pub fn is_before(self, other: Self) -> bool {
        i128::from(self.numerator()) * i128::from(other.denominator())
            < i128::from(other.numerator()) * i128::from(self.denominator())
    }

    /// Signed numerator of the time in seconds.
    pub fn numerator(self) -> i64 {
        self.numerator
    }

    /// Positive denominator of the time in seconds.
    pub fn denominator(self) -> i64 {
        self.denominator.get()
    }
}

/// Optional, selection-ordered clip timing. No identity, labels or source path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timing {
    /// Sequence position of the first instant of the clip.
    pub timeline_start: Option<Time>,
    /// Exclusive sequence end of the clip.
    pub timeline_end: Option<Time>,
    /// Span in seconds.
    pub duration: Option<Time>,
}

impl Timing {
    /// Fields actually present on this row.
    pub fn mask(self) -> u8 {
        (u8::from(self.timeline_start.is_some()) * START)
            | (u8::from(self.timeline_end.is_some()) * END)
            | (u8::from(self.duration.is_some()) * DURATION)
    }

    /// Undeclared pairs use (0, 0), distinct from timeline zero (0, 1).
    pub fn pack(self) -> [i64; TIME_WORDS] {
        let mut row = [0; TIME_WORDS];
        for (pair, value) in
            row.chunks_exact_mut(2)
                .zip([self.timeline_start, self.timeline_end, self.duration])
        {
            if let Some(t) = value {
                pair.copy_from_slice(&[t.numerator(), t.denominator()]);
            }
        }
        row
    }

    /// Reject invalid fractions, omitted fields and nonzero hidden data.
    pub fn checked(words: [i64; TIME_WORDS], mask: u8) -> Option<Self> {
        let [a, b, c, d, e, f] = words;
        let row = Self {
            timeline_start: Time::new(a, b),
            timeline_end: Time::new(c, d),
            duration: Time::new(e, f),
        };
        (row.mask() == mask && row.pack() == words).then_some(row)
    }
}
