use super::{
    matching::Node, Direction, FlowPair, Guide, Level, Motion, Pixel, Unavailable, FRACTIONS,
};

impl FlowPair<'_> {
    pub fn motion(&self, direction: Direction, origin: [u32; 2]) -> Result<Motion, Unavailable> {
        self.warp(direction, origin).map(|(motion, _)| motion)
    }

    /// Evaluate the full-resolution field and fetch its opposite-frame sample
    /// once. Reject out-of-frame endpoints instead of stretching a border.
    pub fn warp(
        &self,
        direction: Direction,
        origin: [u32; 2],
    ) -> Result<(Motion, Pixel), Unavailable> {
        self.warp_with_tolerance(direction, origin, 1.)
    }

    pub(crate) fn warp_with_tolerance(
        &self,
        direction: Direction,
        origin: [u32; 2],
        tolerance_squared: f32,
    ) -> Result<(Motion, Pixel), Unavailable> {
        if self.cut {
            return Err(Unavailable::Cut);
        }
        let k = usize::from(direction == Direction::Backward);
        let [x, y] = origin.map(|v| v as usize);
        if x >= self.level.width || y >= self.level.height {
            return Err(Unavailable::Outside);
        }
        let src = self.frames[k][y * self.level.width + x];
        let start = Guide::from_pixel(src, self.luma);
        if start.0[3] < 4 {
            return Err(Unavailable::Ambiguous);
        }
        let [px, py] = origin.map(|v| v as f32);
        let (d, first) = interpolate(self.level, &self.fields[k], [px, py], start)?;
        let endpoint = [px + d[0], py + d[1]];
        let pixel = self.sample(direction, endpoint)?;
        let end = Guide::from_pixel(pixel, self.luma);
        let residual = start.residual(end);
        if residual >= 64 || end.0[3] < 4 {
            return Err(Unavailable::Occluded);
        }
        let (reverse, last) = interpolate(self.level, &self.fields[k ^ 1], endpoint, end)
            .map_err(|_| Unavailable::Occluded)?;
        let ex = d[0] + reverse[0];
        let ey = d[1] + reverse[1];
        let error2 = ex * ex + ey * ey;
        let limit = tolerance_squared + 0.0009 * (d[0] * d[0] + d[1] * d[1]);
        if error2 >= limit {
            return Err(Unavailable::Occluded);
        }
        let confidence = first.min(last) * (1. - error2 / limit) * (1. - residual as f32 / 64.);
        if confidence < 0.025 {
            return Err(Unavailable::Occluded);
        }
        Ok((Motion { displacement: d, confidence }, pixel))
    }

    /// Filter a point in the opposite frame in associated coverage. No edge
    /// extension, color clamp or assumption that hidden RGB is black.
    pub fn sample(&self, direction: Direction, position: [f32; 2]) -> Result<Pixel, Unavailable> {
        let frame = self.frames[usize::from(direction == Direction::Forward)];
        self.sample_picture(frame, position)
    }

    /// The caller has checked all lanes of the motion window for equal extents.
    pub(crate) fn sample_picture(
        &self,
        frame: &[Pixel],
        position: [f32; 2],
    ) -> Result<Pixel, Unavailable> {
        debug_assert_eq!(frame.len(), self.frames[0].len());
        bilinear(self.level, frame, position)
    }
}

fn interpolate(
    level: Level,
    field: &[Node],
    [x, y]: [f32; 2],
    guide: Guide,
) -> Result<([f32; 2], f32), Unavailable> {
    let axis = |v: f32, end: usize| {
        let n = v as usize / level.step;
        let start = n * level.step;
        let width = level.step.min(end - 1 - start).max(1);
        (n, (v - start as f32) / width as f32)
    };
    let (ix, u) = axis(x, level.width);
    let (iy, v) = axis(y, level.height);
    let i = iy * level.columns + ix;
    let j = i + usize::from(ix + 1 < level.columns);
    let step = if iy + 1 < level.rows {
        level.columns
    } else {
        0
    };
    let indices = [i, j, i + step, j + step];
    // A coherent, well-supported cell needs no layer selection. Confidence
    // still varies continuously across the cell.
    let anchor = field[i].delta;
    if indices.iter().all(|&k| field[k].delta == anchor && field[k].quality >= 32) {
        let [a, b, c, d] = indices.map(|k| field[k].quality as f32);
        let quality = (a + (b - a) * u) * (1. - v) + (c + (d - c) * u) * v;
        return Ok((anchor.map(|q| q as f32 / FRACTIONS as f32), quality / 255.));
    }
    let [l, c, a] = guide.compact();
    let mut weights = [0.; 4];
    let mut best = 0;
    for slot in 0..4 {
        let node = field[indices[slot]];
        if node.quality < 8 {
            continue;
        }
        let [ll, cc, aa] = node.guide;
        let distance =
            l.abs_diff(ll) as f32 + 1.5 * c.abs_diff(cc) as f32 + 2. * a.abs_diff(aa) as f32;
        let similarity = 1. / (1. + distance * distance / 1600.);
        let wx = if slot & 1 == 0 { 1. - u } else { u };
        let wy = if slot & 2 == 0 { 1. - v } else { v };
        let spatial = wx * wy;
        weights[slot] = spatial * similarity * (node.quality as f32 / 255.);
        if weights[slot] > weights[best] {
            best = slot
        }
    }
    if weights[best] < 0.006 {
        return Err(Unavailable::Ambiguous);
    }
    let reference = field[indices[best]].delta;
    let mut sum = 0.;
    let mut dx = 0.;
    let mut dy = 0.;
    let mut confidence = 0.;
    for (slot, w) in weights.iter().copied().enumerate() {
        let node = field[indices[slot]];
        let [nx, ny] = node.delta;
        // Do not average two unrelated motions into a non-existent layer.
        if (nx - reference[0]).abs().max((ny - reference[1]).abs()) > 2 * FRACTIONS as i16 {
            continue;
        }
        dx += w * nx as f32;
        dy += w * ny as f32;
        confidence += w * node.quality as f32;
        sum += w;
    }
    let displacement = [dx, dy].map(|v| (v / sum).round() / FRACTIONS as f32);
    Ok((displacement, confidence / (255. * sum)))
}

fn bilinear(level: Level, frame: &[Pixel], [x, y]: [f32; 2]) -> Result<Pixel, Unavailable> {
    if !(0.0..=(level.width - 1) as f32).contains(&x)
        || !(0.0..=(level.height - 1) as f32).contains(&y)
    {
        return Err(Unavailable::Outside);
    }
    let ix = x as usize;
    let iy = y as usize;
    let i = iy * level.width + ix;
    let u = x - ix as f32;
    let v = y - iy as f32;
    if u == 0. && v == 0. {
        return Ok(if frame[i][3] > 0. { frame[i] } else { [0.; 4] });
    }
    let j = i + usize::from(ix + 1 < level.width);
    let step = if iy + 1 < level.height {
        level.width
    } else {
        0
    };
    let pixels = [frame[i], frame[j], frame[i + step], frame[j + step]];
    let mut weights = [(1. - u) * (1. - v), u * (1. - v), (1. - u) * v, u * v];
    let mut alpha = 0.;
    for (w, p) in weights.iter_mut().zip(&pixels) {
        *w *= p[3].max(0.);
        alpha += *w;
    }
    if alpha <= 0. {
        return Ok([0.; 4]);
    }
    let mut out = [0., 0., 0., alpha];
    for (w, p) in weights.into_iter().zip(&pixels) {
        let contribution = w / alpha;
        for k in 0..3 {
            out[k] += p[k] * contribution;
        }
    }
    if out.iter().any(|v| !v.is_finite()) {
        return Err(Unavailable::Ambiguous);
    }
    Ok(out)
}
