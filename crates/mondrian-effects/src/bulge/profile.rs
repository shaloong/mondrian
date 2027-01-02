//! Elliptical inverse map. The host shares a one-dimensional response curve
//! and separable distance terms with the shader, never a per-pixel UV image.
use super::BulgeGrade;

// The response lies in [1/16, 16]. Q27 leaves room for both endpoints.
// A second curve normalizes the pin radius on [1, 4] by powers of four.
const STEPS: u32 = 32768;
const PIN_STEPS: u32 = 4096;
const GAIN_UNIT: f64 = (1 << 27) as f64;
const PIN_UNIT: f64 = (1 << 30) as f64;

#[derive(Clone, Copy)]
pub(super) struct Axis {
    delta: f32,
    squared: f32,
}

pub(super) struct Profile {
    centre: [f32; 2],
    radii: [f64; 2],
    gain: f64,
    pinned: bool,
    pub(super) antialias: bool,
}

impl Profile {
    pub(super) fn new(grade: BulgeGrade) -> Self {
        Self {
            centre: grade.centre,
            radii: grade.radius.map(|r| f64::from(r) + f64::from(grade.taper_radius)),
            gain: f64::from(grade.height).exp2() - 1.,
            pinned: grade.pinned,
            antialias: grade.antialias,
        }
    }

    pub(super) fn span(&self, axis: usize, size: usize) -> std::ops::Range<usize> {
        if self.pinned {
            return 0..size;
        }
        let c = f64::from(self.centre[axis]);
        let r = self.radii[axis] + if self.antialias { 0.25 } else { 0. };
        ((c - r).floor() as usize).min(size)..((c + r).ceil() as usize).min(size)
    }

    pub(super) fn axes(&self, axis: usize, index: usize) -> [Axis; 2] {
        let d = index as f64 - f64::from(self.centre[axis]);
        let sample = |delta: f64| {
            let n = delta / self.radii[axis];
            Axis {
                // A centre more than a full grid away is already clamped on
                // this axis. Keep the distance for the other axis's pin.
                delta: delta.clamp(-f64::from(u32::MAX), f64::from(u32::MAX)) as f32,
                squared: (n * n).min(1.0e38) as f32,
            }
        };
        if self.antialias {
            [sample(d - 0.25), sample(d + 0.25)]
        } else {
            [sample(d); 2]
        }
    }

    fn knot(&self, i: u32) -> u32 {
        let falloff = 1. - f64::from(i) / f64::from(STEPS);
        // Knots are positive. Round to nearest with a single truncating cast.
        (GAIN_UNIT / (1. + self.gain * falloff * falloff) + 0.5) as u32
    }

    fn scale(&self, t: f32) -> f32 {
        if t >= 1. {
            return if self.pinned { rim_scale(t) } else { 1. };
        }
        // Evaluate just the two adjacent knots on the CPU. Even a 1x1
        // request needs no auxiliary allocation for the GPU response table.
        let value = interpolate(t * STEPS as f32, |i| self.knot(i)) as f32 / GAIN_UNIT as f32;
        if self.pinned && t > 1. / 256. {
            value.min(rim_scale(t))
        } else {
            value
        }
    }

    /// None leaves the original pixel untouched, including hidden colour.
    pub(super) fn position(&self, x: Axis, y: Axis) -> Option<[f32; 2]> {
        let t = x.squared + y.squared;
        if !self.pinned && t >= 1. {
            return None;
        }
        let scale = self.scale(t);
        Some([x.delta * scale, y.delta * scale])
    }
}

// Independent of frame geometry and grade. Share one immutable table
// between all pinned CPU samples and GPU uploads.
static RIM: std::sync::LazyLock<Box<[u32]>> =
    std::sync::LazyLock::new(|| (0..=3 * PIN_STEPS).map(pin_knot).collect());

fn pin_knot(i: u32) -> u32 {
    (PIN_UNIT / (1. + f64::from(i) / f64::from(PIN_STEPS)).sqrt()).round() as u32
}

fn rim_scale(t: f32) -> f32 {
    let bits = t.to_bits() as i32;
    let k = ((bits >> 23) - 127) >> 1;
    let m = f32::from_bits((bits - (k << 24)) as u32);
    let scale = f32::from_bits(((127 - k) << 23) as u32);
    let rim = &*RIM;
    let value = interpolate((m - 1.) * PIN_STEPS as f32, |i| rim[i as usize]);
    (value as f32 / PIN_UNIT as f32) * scale
}

fn interpolate(x: f32, sample: impl Fn(u32) -> u32) -> u32 {
    let i = x as u32;
    let a = sample(i);
    let b = sample(i + 1);
    // Match the shader's high word of delta * Q32(fraction).
    let fraction = ((x - i as f32) * 4294967296.) as u32;
    let step = ((u64::from(a.abs_diff(b)) * u64::from(fraction)) >> 32) as u32;
    if b >= a {
        a + step
    } else {
        a - step
    }
}

impl BulgeGrade {
    /// One header, two response tables and at most two samples per axis.
    pub const fn gpu_upload_bytes(width: u32, height: u32) -> u64 {
        let tables = STEPS + 1 + 3 * PIN_STEPS + 1;
        (4 + tables as u64 + 4 * (width as u64 + height as u64)) * 4
    }

    /// Share the scalar geometry with the GPU, including quadrant offsets.
    pub fn gpu_words(&self, width: u32, height: u32) -> Vec<u32> {
        let mut words = Vec::with_capacity(Self::gpu_upload_bytes(width, height) as usize / 4);
        let count = if self.is_identity() {
            0
        } else if self.antialias {
            2
        } else {
            1
        };
        words.extend([
            self.centre[0].to_bits(),
            self.centre[1].to_bits(),
            count,
            u32::from(self.pinned),
        ]);
        if count == 0 {
            words.resize(Self::gpu_upload_bytes(width, height) as usize / 4, 0);
            return words;
        }
        let profile = Profile::new(*self);
        words.extend((0..=STEPS).map(|i| profile.knot(i)));
        words.extend_from_slice(&RIM);
        for (axis, extent) in [width, height].into_iter().enumerate() {
            for index in 0..extent {
                for component in profile.axes(axis, index as usize) {
                    words.extend([component.delta.to_bits(), component.squared.to_bits()]);
                }
            }
        }
        words
    }
}
