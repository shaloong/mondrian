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
    pub position: Option<[f32; 2]>,
    pub scale: Option<[f32; 2]>,
    pub anchor: Option<[f32; 2]>,
    pub rotation_degrees: Option<f32>,
    pub opacity: Option<f32>,
}

impl Clip {
    pub fn mask(&self) -> u8 {
        (u8::from(self.position.is_some()) * POSITION)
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
            position: (mask & POSITION != 0).then_some([row[0], row[1]]),
            scale: (mask & SCALE != 0).then_some([row[2], row[3]]),
            anchor: (mask & ANCHOR != 0).then_some([row[4], row[5]]),
            rotation_degrees: (mask & ROTATION != 0).then_some(row[6]),
            opacity: (mask & OPACITY != 0).then_some(row[7]),
        }
    }
}
