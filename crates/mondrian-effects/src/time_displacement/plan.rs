use super::{DisplacementError as Error, Result, TimeDisplacementGrade, MAX_DISPLACEMENT_SAMPLES};
use crate::{
    AuxiliaryFloatFrame, AuxiliaryResolution, EffectColorDomain, EffectFloatFrameView,
    EffectFrameExtent, EffectWorkingPrecision, IDENTITY_AFFINE,
};
use mondrian_core::{ColorFrameAlpha, ImageSampling, TimelineTime, VisualSourceRetime};
use sha2::{Digest, Sha256};

/// A disjoint, non-empty range in the flat list of destination pixel indices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplacementSample {
    owner: TimelineTime,
    time: TimelineTime,
    offset: TimelineTime,
    start: u32,
    count: u32,
}

impl DisplacementSample {
    pub const fn owner_time(self) -> TimelineTime {
        self.owner
    }
    pub const fn time(self) -> TimelineTime {
        self.time
    }
    pub fn retime(self) -> VisualSourceRetime {
        VisualSourceRetime { time_offset: self.offset, ..Default::default() }
    }
    pub const fn first_index(self) -> u32 {
        self.start
    }
    pub const fn pixel_count(self) -> u32 {
        self.count
    }
}

/// Both executors consume the same immutable partition. Every destination
/// belongs to exactly one sample, independent of the order of source loading.
#[derive(Debug)]
pub struct DisplacementPlan {
    extent: EffectFrameExtent,
    sampling: ImageSampling,
    samples: Vec<DisplacementSample>,
    indices: Vec<u32>,
    fingerprint: [u8; 32],
}

struct Bucket {
    tick: i32,
    id: u16,
    count: u32,
}

pub(super) fn length(extent: EffectFrameExtent) -> Result<usize> {
    let (w, h) = (extent.width(), extent.height());
    if w == 0 || h == 0 || w.max(h) > 32768 {
        return Err(Error::InvalidImage);
    }
    let count = w.checked_mul(h).ok_or(Error::Capacity)?;
    if count > 1 << 26 {
        return Err(Error::Capacity);
    }
    Ok(count as usize)
}

pub(super) fn check_image(frame: EffectFloatFrameView<'_>) -> Result<()> {
    let format = frame.format();
    if length(frame.extent())? != frame.pixels().len()
        || format.precision() != EffectWorkingPrecision::Float32
        || format.domain() != EffectColorDomain::SceneLinearRgb
        || !matches!(
            format.alpha(),
            ColorFrameAlpha::StraightCoverage | ColorFrameAlpha::Opaque
        )
    {
        return Err(Error::InvalidImage);
    }
    Ok(())
}

pub(super) fn admit(required: usize, available: usize) -> Result<()> {
    if required > available {
        Err(Error::Budget { required, available })
    } else {
        Ok(())
    }
}

pub(super) fn reserve<T>(capacity: usize) -> Result<Vec<T>> {
    let mut values = Vec::new();
    values.try_reserve_exact(capacity).map_err(|_| Error::Capacity)?;
    if values.capacity() != capacity {
        return Err(Error::Capacity);
    }
    Ok(values)
}

fn spacing(sampling: ImageSampling) -> [f64; 2] {
    let par = sampling.sample_aspect_ratio();
    let [x, y] = sampling.render_scale();
    [
        f64::from(par.numerator()) / f64::from(par.denominator()) * (x.den as f64 / x.num as f64),
        y.den as f64 / y.num as f64,
    ]
}

pub(super) struct Projection<'a> {
    map: AuxiliaryFloatFrame<'a>,
    size: [u32; 2],
    uv_per_pixel: [f64; 2],
    direct: bool,
}

impl<'a> Projection<'a> {
    pub(super) fn new(
        grade: TimeDisplacementGrade,
        extent: EffectFrameExtent,
        sampling: ImageSampling,
        map: AuxiliaryFloatFrame<'a>,
    ) -> Result<Self> {
        check_image(map.frame)?;
        let other = map.frame.extent();
        if map.transform.iter().any(|v| !v.is_finite())
            || map.policy.resolution() == AuxiliaryResolution::MatchPrimary
                && (other != extent || map.frame.sampling() != sampling)
        {
            return Err(Error::InvalidMap);
        }
        let size = [extent.width(), extent.height()];
        let bound = spacing(sampling);
        let source = spacing(map.frame.sampling());
        let grid = [other.width(), other.height()];
        let uv_per_pixel = std::array::from_fn(|axis| {
            if grade.stretch {
                1. / f64::from(size[axis])
            } else {
                bound[axis] / (source[axis] * f64::from(grid[axis]))
            }
        });
        // The shared sampler uses f32 affine coordinates. Reject projections
        // that would otherwise silently overflow into its transparent guard.
        let max_uv = [0, 1].map(|i| 0.5 + 0.5 * f64::from(size[i]) * uv_per_pixel[i]);
        for row in map.transform.chunks_exact(3) {
            let maximum = f64::from(row[0]).abs() * max_uv[0]
                + f64::from(row[1]).abs() * max_uv[1]
                + f64::from(row[2]).abs();
            if maximum > f64::from(f32::MAX) {
                return Err(Error::InvalidMap);
            }
        }
        Ok(Self {
            map,
            size,
            uv_per_pixel,
            direct: other == extent
                && map.transform == IDENTITY_AFFINE
                && (grade.stretch || bound == source),
        })
    }

    fn tick(&self, index: usize, grade: TimeDisplacementGrade) -> Result<i32> {
        let rgba = if self.direct {
            // Multiplying a normalized f32 pixel centre by an odd width can
            // otherwise move the sample by thousands of high-rate time ticks.
            let [r, g, b, a] = self.map.frame.pixels()[index];
            let a = a.clamp(0., 1.);
            [r * a, g * a, b * a, a]
        } else {
            let w = self.size[0] as usize;
            let at = [index % w, index / w];
            let uv = std::array::from_fn(|i| {
                (0.5 + (at[i] as f64 + 0.5 - 0.5 * f64::from(self.size[i])) * self.uv_per_pixel[i])
                    as f32
            });
            crate::auxiliary::sample_auxiliary_associated_f32(self.map, uv, grade.sampling())
        };
        grade.tick(rgba)
    }
}

impl DisplacementPlan {
    /// Upper bound for all private planning allocations. The caller separately
    /// retains the complete map, upstream leases and the enclosing graph.
    pub fn freeze_working_set_bytes(extent: EffectFrameExtent) -> Result<usize> {
        let pixels = length(extent)?;
        let groups = MAX_DISPLACEMENT_SAMPLES.min(pixels);
        Ok(size_of::<Self>()
            + pixels * (size_of::<u16>() + size_of::<u32>())
            + groups * (size_of::<Bucket>() + size_of::<DisplacementSample>() + size_of::<usize>()))
    }

    pub fn freeze(
        grade: &TimeDisplacementGrade,
        extent: EffectFrameExtent,
        sampling: ImageSampling,
        map: AuxiliaryFloatFrame<'_>,
        budget_bytes: usize,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Self> {
        admit(Self::freeze_working_set_bytes(extent)?, budget_bytes)?;
        let check = &mut || {
            if cancelled() {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };
        check()?;
        let projection = Projection::new(*grade, extent, sampling, map)?;
        let pixels = length(extent)?;
        let mut groups = reserve::<Bucket>(MAX_DISPLACEMENT_SAMPLES.min(pixels))?;
        let mut owners = reserve::<u16>(pixels)?;
        for start in (0..pixels).step_by(4096) {
            check()?;
            for i in start..(start + 4096).min(pixels) {
                let tick = projection.tick(i, *grade)?;
                let bucket = match groups.binary_search_by_key(&tick, |g| g.tick) {
                    Ok(slot) => slot,
                    Err(slot) => {
                        if groups.len() == MAX_DISPLACEMENT_SAMPLES {
                            return Err(Error::SampleLimit);
                        }
                        let id = groups.len() as u16;
                        groups.insert(slot, Bucket { tick, id, count: 0 });
                        slot
                    }
                };
                groups[bucket].count += 1;
                owners.push(groups[bucket].id);
            }
        }
        let mut samples = reserve(groups.len())?;
        let mut cursor = reserve(groups.len())?;
        cursor.resize(groups.len(), 0);
        let mut start = 0;
        for g in groups {
            let offset = grade.offset(g.tick);
            let time = grade.time.checked_add(offset).map_err(|_| Error::Time)?;
            cursor[g.id as usize] = start as usize;
            samples.push(DisplacementSample {
                owner: grade.time,
                time,
                offset,
                start,
                count: g.count,
            });
            start += g.count;
        }
        let mut indices = reserve(pixels)?;
        indices.resize(pixels, 0);
        for (index, &group) in owners.iter().enumerate() {
            if index.is_multiple_of(4096) {
                check()?;
            }
            let next = &mut cursor[group as usize];
            indices[*next] = index as u32;
            *next += 1;
        }
        drop(owners);
        let fingerprint = fingerprint(*grade, extent, sampling, map, check)?;
        check()?;
        Ok(Self { extent, sampling, samples, indices, fingerprint })
    }

    pub const fn extent(&self) -> EffectFrameExtent {
        self.extent
    }
    pub const fn sampling(&self) -> ImageSampling {
        self.sampling
    }
    pub fn samples(&self) -> &[DisplacementSample] {
        &self.samples
    }
    pub fn indices(&self) -> &[u32] {
        &self.indices
    }
    pub fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            + self.samples.capacity() * size_of::<DisplacementSample>()
            + self.indices.capacity() * size_of::<u32>()
    }

    /// This identifies map evidence and sampling, not the owner's input
    /// pictures. A result cache must also bind the owner and upstream evidence.
    pub const fn fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }
}

fn fingerprint(
    grade: TimeDisplacementGrade,
    extent: EffectFrameExtent,
    sampling: ImageSampling,
    map: AuxiliaryFloatFrame<'_>,
    check: &mut impl FnMut() -> Result<()>,
) -> Result<[u8; 32]> {
    let mut h = Sha256::new();
    h.update(b"mondrian.time-displacement.map.v1");
    for value in [
        grade.time.numerator(),
        grade.time.denominator(),
        grade.fps.num,
        grade.fps.den,
    ] {
        h.update(value.to_le_bytes());
    }
    h.update(grade.scale.to_le_bytes());
    h.update(grade.first.to_le_bytes());
    h.update(grade.last.to_le_bytes());
    h.update([
        u8::from(grade.stretch),
        map.policy.resolution().identity_code(),
        u8::from(map.frame.format().alpha() == ColorFrameAlpha::Opaque),
    ]);
    for f in grade.luma.into_iter().chain(map.transform) {
        h.update(f.to_le_bytes());
    }
    for (size, grid) in [
        (extent, sampling),
        (map.frame.extent(), map.frame.sampling()),
    ] {
        h.update(size.width().to_le_bytes());
        h.update(size.height().to_le_bytes());
        let par = grid.sample_aspect_ratio();
        h.update(par.numerator().to_le_bytes());
        h.update(par.denominator().to_le_bytes());
        for rate in grid.render_scale() {
            h.update(rate.num.to_le_bytes());
            h.update(rate.den.to_le_bytes());
        }
    }
    let mut bytes = [0u8; 4096];
    for chunk in map.frame.pixels().chunks(bytes.len() / 16) {
        check()?;
        if map.frame.format().alpha() == ColorFrameAlpha::Opaque
            && chunk.iter().any(|pixel| pixel[3] != 1.)
        {
            return Err(Error::InvalidImage);
        }
        for (out, component) in bytes.chunks_exact_mut(4).zip(chunk.iter().flatten()) {
            out.copy_from_slice(&component.to_le_bytes());
        }
        h.update(&bytes[..size_of_val(chunk)]);
    }
    Ok(h.finalize().into())
}
