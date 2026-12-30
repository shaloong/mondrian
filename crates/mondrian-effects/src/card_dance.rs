//! Project a source grid as independently animated, two-sided planar cards.
mod camera;
mod project;
mod raster;
#[cfg(test)]
mod tests;

use crate::{AuxiliaryFloatFrame, EffectFloatFrameError, EffectFloatFrameView, EffectFrameExtent};
use mondrian_core::ImageSampling;
use std::hash::{Hash, Hasher};

/// Stable roles shared by authoring, source discovery and frame execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum CardDanceSource {
    Back,
    Gradient1,
    Gradient2,
}
impl CardDanceSource {
    pub const ALL: [Self; 3] = [Self::Back, Self::Gradient1, Self::Gradient2];
    pub const fn key(self) -> &'static str {
        match self {
            Self::Back => "back_layer",
            Self::Gradient1 => "gradient_1",
            Self::Gradient2 => "gradient_2",
        }
    }
}

/// The two sets of five scalar channels intentionally have contiguous codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u32)]
pub enum CardDriver {
    #[default]
    None,
    Luminance1,
    Red1,
    Green1,
    Blue1,
    Alpha1,
    Luminance2,
    Red2,
    Green2,
    Blue2,
    Alpha2,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CardAxis {
    pub driver: CardDriver,
    pub multiplier: f32,
    pub offset: f32,
}
impl CardAxis {
    const fn fixed(multiplier: f32, offset: f32) -> Self {
        Self { driver: CardDriver::None, multiplier, offset }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum CardProjection {
    Perspective,
    Orthographic,
    CornerPin,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum CardLight {
    Parallel,
    Point,
    Unlit,
}
/// Permutations over XYZ axes or the operations scale, rotate and translate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CardOrder {
    Abc,
    Acb,
    Bac,
    Bca,
    Cab,
    Cba,
}
impl CardOrder {
    fn indices(self) -> [u32; 3] {
        match self {
            Self::Abc => [0, 1, 2],
            Self::Acb => [0, 2, 1],
            Self::Bac => [1, 0, 2],
            Self::Bca => [1, 2, 0],
            Self::Cab => [2, 0, 1],
            Self::Cba => [2, 1, 0],
        }
    }
    fn code(self) -> u32 {
        let [a, b, c] = self.indices();
        a | (b << 2) | (c << 4)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CardCamera {
    pub projection: CardProjection,
    pub rotation: [f32; 3],
    pub position: [f32; 2],
    pub distance: f32,
    pub focal_length: f32,
    pub order: CardOrder,
    pub translate_first: bool,
    pub corners: [[f32; 2]; 4],
    pub auto_focal: bool,
    pub corner_focal: f32,
}
impl Default for CardCamera {
    fn default() -> Self {
        Self {
            projection: CardProjection::Perspective,
            rotation: [0.; 3],
            position: [128.; 2],
            distance: 2.,
            focal_length: 70.,
            order: CardOrder::Abc,
            translate_first: false,
            corners: [[0., 0.], [256., 0.], [0., 256.], [256., 256.]],
            auto_focal: false,
            corner_focal: 70.,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CardLighting {
    pub kind: CardLight,
    pub intensity: f32,
    pub color: [f32; 4],
    pub position: [f32; 2],
    pub depth: f32,
    pub ambient: f32,
    pub diffuse: f32,
    pub specular: f32,
    pub sharpness: f32,
}
impl Default for CardLighting {
    fn default() -> Self {
        Self {
            kind: CardLight::Parallel,
            intensity: 1.,
            color: [1.; 4],
            position: [128.; 2],
            depth: 1.,
            ambient: 0.25,
            diffuse: 0.75,
            specular: 0.,
            sharpness: 10.,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CardDanceParameters {
    pub rows: u32,
    pub columns: u32,
    pub square_cards: bool,
    pub rotation_order: CardOrder,
    pub transform_order: CardOrder,
    /// Translation XYZ, rotation XYZ and scale XY, in that order.
    pub axes: [CardAxis; 8],
    pub camera: CardCamera,
    pub lighting: CardLighting,
    pub luminance: [f32; 3],
}
impl Default for CardDanceParameters {
    fn default() -> Self {
        let mut axes = [CardAxis::fixed(1., 0.); 8];
        axes[3..6].fill(CardAxis::fixed(90., 0.));
        axes[6..].fill(CardAxis::fixed(1., 1.));
        Self {
            rows: 9,
            columns: 12,
            square_cards: false,
            rotation_order: CardOrder::Abc,
            transform_order: CardOrder::Abc,
            axes,
            camera: Default::default(),
            lighting: Default::default(),
            luminance: mondrian_core::WorkingColorSpace::LinearRec709.luminance_coefficients(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CardDanceError {
    #[error("card grid dimensions must be in 1..=1000")]
    Grid,
    #[error("invalid card animation parameter")]
    Parameter,
    #[error("invalid card camera or light")]
    Scene,
    #[error("invalid card source count, map transform or sampling grid")]
    Sources,
    #[error("card projection workspace exceeds the supported range")]
    Budget,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CardDanceGrade(CardDanceParameters);

impl CardDanceGrade {
    pub fn new(p: CardDanceParameters) -> Result<Self, CardDanceError> {
        if !(1..=1000).contains(&p.rows) || !(1..=1000).contains(&p.columns) {
            return Err(CardDanceError::Grid);
        }
        for (i, a) in p.axes.iter().enumerate() {
            let limit = if (3..6).contains(&i) { 1800. } else { 1000. };
            if !(-limit..=limit).contains(&a.multiplier) || !(-limit..=limit).contains(&a.offset) {
                return Err(CardDanceError::Parameter);
            }
        }
        let c = p.camera;
        let l = p.lighting;
        if !(-1000.0..=1000.).contains(&c.distance)
            || ![c.focal_length, c.corner_focal]
                .into_iter()
                .all(|v| (10.0..=1000.).contains(&v))
            || !(0.0..=50.).contains(&l.intensity)
            || !(-100.0..=100.).contains(&l.depth)
            || !(0.0..=100.).contains(&l.sharpness)
            || ![l.ambient, l.diffuse, l.specular].into_iter().all(|v| (0.0..=2.).contains(&v))
            || !c
                .position
                .into_iter()
                .chain(c.rotation)
                .chain(c.corners.into_iter().flatten())
                .chain(l.position)
                .chain(l.color)
                .chain(p.luminance)
                .all(f32::is_finite)
        {
            return Err(CardDanceError::Scene);
        }
        Ok(Self(p))
    }

    pub fn parameters(&self) -> &CardDanceParameters {
        &self.0
    }

    /// Four visibility probes per output pixel, plus the variable cost of
    /// preparing a projected material and following overlapping sheets.
    pub fn estimated_cost(&self) -> u32 {
        let p = &self.0;
        let cells = p.rows * if p.square_cards { 1000 } else { p.columns };
        let mut drivers = 0;
        let mut span = 1.;
        for (i, a) in p.axes.iter().enumerate() {
            let driven = a.driver != CardDriver::None && a.multiplier != 0.;
            drivers += u32::from(driven);
            if i >= 6 {
                span *= a.offset.abs() + if driven { a.multiplier.abs() } else { 0. };
            }
        }
        48 + 4 * drivers
            + cells.div_ceil(1024)
            + 16 * span.clamp(1., 64.).ceil() as u32
            + 8 * u32::from(p.camera.projection == CardProjection::CornerPin)
            + 12 * u32::from(p.lighting.specular > 0. || p.lighting.kind == CardLight::Point)
    }

    pub fn hash_state<H: Hasher>(&self, state: &mut H) {
        let p = self.0;
        let c = p.camera;
        let l = p.lighting;
        (
            p.rows,
            p.columns,
            p.square_cards,
            p.rotation_order,
            p.transform_order,
            c.projection,
            c.order,
            c.translate_first,
            c.auto_focal,
            l.kind,
        )
            .hash(state);
        for axis in p.axes {
            axis.driver.hash(state);
        }
        for v in p
            .axes
            .into_iter()
            .flat_map(|a| [a.multiplier, a.offset])
            .chain(c.rotation)
            .chain(c.position)
            .chain([c.distance, c.focal_length, c.corner_focal])
            .chain(c.corners.into_iter().flatten())
            .chain(l.position)
            .chain(l.color)
            .chain([
                l.depth,
                l.intensity,
                l.ambient,
                l.diffuse,
                l.specular,
                l.sharpness,
            ])
            .chain(p.luminance)
        {
            (if v == 0. { 0 } else { v.to_bits() }).hash(state);
        }
    }

    pub fn scratch_bytes(&self, extent: EffectFrameExtent) -> Option<usize> {
        let count = self.0.rows
            * if self.0.square_cards {
                1000
            } else {
                self.0.columns
            };
        let heads = head_count([extent.width(), extent.height()])?;
        usize::try_from(u64::from(count) * CARD_BYTES + u64::from(heads) * 4).ok()
    }

    /// Normalized role transforms operate on each independent complete grid.
    /// The primary pixel aspect and render scale determine physical card geometry.
    pub fn controls(
        &self,
        extent: EffectFrameExtent,
        sampling: ImageSampling,
        transforms: [Option<[f32; 6]>; 3],
    ) -> Result<CardDanceControls, CardDanceError> {
        CardDanceControls::new(self.0, extent, sampling, transforms)
    }
}

/// Four inverse projection rows, shading and four links into the hierarchy.
pub const CARD_BYTES: u64 = 96;
const BASE_SHIFT: u32 = 3;
fn head_count(mut size: [u32; 2]) -> Option<u32> {
    let mut total = 0u32;
    size = size.map(|n| n.div_ceil(1 << BASE_SHIFT));
    while !size.contains(&0) {
        total = total.checked_add(size[0].checked_mul(size[1])?)?;
        if size == [1, 1] {
            break;
        }
        size = size.map(|n| n.div_ceil(2));
    }
    Some(total)
}

#[derive(Debug, Clone, Copy)]
pub struct CardDanceControls {
    words: [[u32; 4]; 32],
    heads: u32,
}

impl CardDanceControls {
    fn new(
        p: CardDanceParameters,
        extent: EffectFrameExtent,
        sampling: ImageSampling,
        transforms: [Option<[f32; 6]>; 3],
    ) -> Result<Self, CardDanceError> {
        let size = [extent.width(), extent.height()];
        if size.contains(&0) || size.into_iter().max().unwrap() > 1 << 20 {
            return Err(CardDanceError::Budget);
        }
        let [sx, sy] = sampling.render_scale();
        let par = sampling.sample_aspect_ratio();
        let aspect = (f64::from(size[0]) / f64::from(size[1]) * f64::from(par.numerator())
            / f64::from(par.denominator())
            * sy.to_f64()
            / sx.to_f64()) as f32;
        if !(1e-6..=1e6).contains(&aspect) {
            return Err(CardDanceError::Sources);
        }
        let cols = if p.square_cards {
            (aspect * p.rows as f32).round().clamp(1., 1000.) as u32
        } else {
            p.columns
        };
        let dx = 1. / cols as f32;
        let dy = 1. / p.rows as f32;
        let mut words = [[0; 4]; 32];
        words[0] = [size[0], size[1], cols, p.rows];
        words[1] = [
            p.camera.projection as u32,
            p.rotation_order.code(),
            p.transform_order.code(),
            p.lighting.kind as u32,
        ];
        words[2] = [dx, dy, aspect, dx * aspect].map(f32::to_bits);
        words[3] = [1. / size[0] as f32, 1. / size[1] as f32, 0., 0.].map(f32::to_bits);
        words[4] = [p.luminance[0], p.luminance[1], p.luminance[2], 0.].map(f32::to_bits);
        for (slot, axis) in words[5..13].iter_mut().zip(p.axes) {
            *slot = [
                axis.multiplier.to_bits(),
                axis.offset.to_bits(),
                axis.driver as u32,
                0,
            ];
        }
        for (slot, row) in words[13..17].iter_mut().zip(camera::matrix(p.camera, aspect)) {
            *slot = row.map(f32::to_bits);
        }
        let l = p.lighting;
        words[17] = [
            (l.position[0] / 256. - 0.5) * aspect,
            l.position[1] / 256. - 0.5,
            -l.depth,
            l.intensity * l.color[3],
        ]
        .map(f32::to_bits);
        words[18] = [l.color[0], l.color[1], l.color[2], l.sharpness].map(f32::to_bits);
        words[19] = [l.ambient, l.diffuse, l.specular, 0.].map(f32::to_bits);
        for (i, t) in transforms.into_iter().enumerate() {
            if let Some([a, b, c, d, e, f]) = t {
                if ![a, b, c, d, e, f].into_iter().all(f32::is_finite) {
                    return Err(CardDanceError::Sources);
                }
                words[4][3] |= 1 << i;
                words[20 + 2 * i] = [a, b, c, 0.].map(f32::to_bits);
                words[21 + 2 * i] = [d, e, f, 0.].map(f32::to_bits);
            }
        }
        let identity = p.camera == CardCamera::default()
            && (p.lighting == CardLighting::default() || p.lighting.kind == CardLight::Unlit)
            && p.axes.iter().enumerate().all(|(i, axis)| {
                let source = axis.driver as usize;
                let stationary = source == 0
                    || axis.multiplier == 0.
                    || transforms[1 + (source - 1) / 5].is_none();
                stationary && axis.offset == if i < 6 { 0. } else { 1. }
            });
        words[3][2] = identity as u32;
        let heads = head_count(size).ok_or(CardDanceError::Budget)?;
        Ok(Self { words, heads })
    }

    fn row(&self, i: usize) -> [f32; 4] {
        self.words[i].map(f32::from_bits)
    }
    pub fn identity(&self) -> bool {
        self.words[3][2] != 0
    }
    pub fn cells(&self) -> u32 {
        self.words[0][2] * self.words[0][3]
    }
    pub fn grid(&self) -> [u32; 2] {
        [self.words[0][2], self.words[0][3]]
    }
    pub fn head_count(&self) -> u32 {
        self.heads
    }
    pub fn uniform(&self) -> &[[u32; 4]; 32] {
        &self.words
    }
}

pub fn card_dance_frame_f32(
    primary: EffectFloatFrameView<'_>,
    sources: &[Option<AuxiliaryFloatFrame<'_>>],
    grade: &CardDanceGrade,
) -> Result<Vec<[f32; 4]>, crate::EffectFloatExecutionError> {
    primary.validate()?;
    for source in sources.iter().flatten() {
        source.frame.validate()?
    }
    apply_card_dance_controlled(primary, sources, grade, &mut || Ok(()))
}

pub(crate) fn apply_card_dance_controlled<E: From<CardDanceError> + From<EffectFloatFrameError>>(
    primary: EffectFloatFrameView<'_>,
    sources: &[Option<AuxiliaryFloatFrame<'_>>],
    grade: &CardDanceGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    let sources: &[_; 3] = sources.try_into().map_err(|_| CardDanceError::Sources)?;
    if primary.extent().is_empty() {
        return Ok(Vec::new());
    }
    let controls = grade.controls(
        primary.extent(),
        primary.sampling(),
        sources.map(|s| s.map(|r| r.transform)),
    )?;
    raster::render(primary, *sources, controls, checkpoint)
}
