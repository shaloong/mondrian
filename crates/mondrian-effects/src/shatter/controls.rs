use super::*;

#[derive(Debug, Clone, Copy)]
pub struct ShatterControls {
    pub(super) words: [[u32; 4]; 32],
    heads: u32,
}

impl ShatterControls {
    pub fn uniform(&self) -> &[[u32; 4]; 32] {
        &self.words
    }
    pub fn head_count(self) -> u32 {
        self.heads
    }
    pub(super) fn row(&self, i: usize) -> [f32; 4] {
        self.words[i].map(f32::from_bits)
    }
    pub(super) fn vector(&self, i: usize) -> Vec3 {
        Vec3::from_slice(&self.row(i))
    }
    pub fn direct(&self) -> bool {
        self.words[31][0] != 0
    }
}

impl ShatterGrade {
    pub fn controls(
        &self,
        extent: EffectFrameExtent,
        sampling: ImageSampling,
        transforms: [Option<[f32; 6]>; 5],
    ) -> Result<ShatterControls, ShatterError> {
        let [w, h] = [extent.width(), extent.height()];
        if w == 0 || h == 0 || w.max(h) > 1 << 20 {
            return Err(ShatterError::Budget);
        }
        let p = self.settings;
        if self.custom() && transforms[0].is_none()
            || p.surfaces
                .iter()
                .enumerate()
                .any(|(i, m)| m.uses_layer() && transforms[i + 2].is_none())
        {
            return Err(ShatterError::Sources);
        }
        let [sx, sy] = sampling.render_scale();
        let par = sampling.sample_aspect_ratio();
        let aspect = (f64::from(w) / f64::from(h) * f64::from(par.numerator())
            / f64::from(par.denominator())
            * sy.to_f64()
            / sx.to_f64()) as f32;
        if !(1e-6..=1e6).contains(&aspect) {
            return Err(ShatterError::Sources);
        }
        let mut words = [[0u32; 4]; 32];
        let n = if self.custom() && self.frozen_releases().is_none() {
            self.partition.resolution
        } else {
            0
        };
        words[0] = [w, h, self.partition.len(), n];
        words[1] = [
            p.render as u32,
            self.events.len() as u32,
            p.tumble as u32,
            p.lighting.kind as u32,
        ];
        words[2] = [1. / w as f32, 1. / h as f32, aspect, p.extrusion].map(f32::to_bits);
        words[3] = p.tint.map(f32::to_bits);
        words[4] = [p.luminance[0], p.luminance[1], p.luminance[2], 0.].map(f32::to_bits);
        let [f, s, b] = p.surfaces;
        words[5] = [f as u32, s as u32, b as u32, p.fixed_white as u32];
        words[6] = [
            p.rotation_speed,
            p.jitter,
            p.mass_variance / 100.,
            p.opacity,
        ]
        .map(f32::to_bits);
        let (sin, cos) = f64::from(p.direction).rem_euclid(360.).to_radians().sin_cos();
        let (z, xy) = f64::from(p.inclination).to_radians().sin_cos();
        words[7] = [
            (sin * xy) as f32 * p.gravity,
            (-cos * xy) as f32 * p.gravity,
            z as f32 * p.gravity,
            0.,
        ]
        .map(f32::to_bits);
        let (s, c) = f64::from(self.partition.degrees).rem_euclid(360.).to_radians().sin_cos();
        let [x, y] = self.partition.origin;
        words[8] = [x / 256., y / 256., c as f32, s as f32].map(f32::to_bits);
        scene::pack_scene(&mut words, p.camera, p.lighting, aspect);
        // Screen [u,v] sends the ray O + tD through camera space.
        // Orthographic rays vary in origin. Perspective rays vary in direction.
        let ortho = p.camera.projection == CardProjection::Orthographic;
        let rows = [13, 14, if ortho { 16 } else { 15 }]
            .map(|i| Vec4::from_array(words[i].map(f32::from_bits)).as_dvec4());
        let m = glam::DMat3::from_cols(rows[0].truncate(), rows[1].truncate(), rows[2].truncate())
            .transpose();
        if m.determinant().abs() < 1e-24 || !m.is_finite() {
            return Err(ShatterError::Scene);
        }
        let inverse = m.inverse();
        let base = -inverse * glam::DVec3::from_array(rows.map(|r| r.w));
        let scale = if ortho { 2. } else { 1. };
        for (row, v) in words[9..13].iter_mut().zip([
            base,
            inverse.x_axis * scale,
            inverse.y_axis * scale,
            inverse.z_axis,
        ]) {
            let v = v.as_vec3();
            if !v.is_finite() {
                return Err(ShatterError::Scene);
            }
            *row = v.extend(0.).to_array().map(f32::to_bits);
        }
        words[9][3] = ortho as u32;
        for (i, t) in transforms.into_iter().enumerate() {
            if let Some([a, b, c, d, e, f]) = t {
                if ![a, b, c, d, e, f].iter().all(|v| v.is_finite() && v.abs() < 1e15) {
                    return Err(ShatterError::Sources);
                }
                words[4][3] |= 1 << i;
                words[20 + i * 2] = [a, b, c, 0.].map(f32::to_bits);
                words[21 + i * 2] = [d, e, f, 0.].map(f32::to_bits);
            }
        }
        let stationary = if let Some(releases) = self.frozen_releases() {
            words[31][2] = 1;
            releases.iter().all(|row| row[0][3] == 0. || row[3][0] == 0.)
        } else {
            self.events
                .iter()
                .all(|e| e[3][0] == 0. || (0..2).all(|i| e[i][3] == 0. || e[2][i] == 0.))
        };
        words[31][1] = stationary as u32;
        words[31][0] = u32::from(
            stationary
                && p.render == RenderMode::All
                && p.camera == CardCamera::default()
                && (p.lighting == CardLighting::default()
                    || p.lighting.kind == crate::card_field::CardLight::Unlit)
                && p.surfaces[0] == Surface::Original
                && p.opacity == 1.,
        );
        Ok(ShatterControls {
            words,
            heads: scene::head_count([w, h]).ok_or(ShatterError::Budget)?,
        })
    }
}
