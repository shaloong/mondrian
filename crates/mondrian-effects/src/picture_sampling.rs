//! Normalized visual-source sampling shared by multi-source effects.
use crate::EffectFloatFrameView;
use glam::{Vec2, Vec4};

pub(crate) fn sample(frame: EffectFloatFrameView<'_>, uv: Vec2, associated: bool) -> Vec4 {
    let width = frame.extent().width();
    let height = frame.extent().height();
    if width == 0 || height == 0 {
        return Vec4::ZERO;
    }
    let size = Vec2::new(width as f32, height as f32);
    let p = (uv * size - Vec2::splat(0.5)).clamp(Vec2::ZERO, size - Vec2::ONE);
    let f = p - p.floor();
    let tap = |x: u32, y: u32| {
        let px = Vec4::from_array(frame.pixels()[y as usize * width as usize + x as usize]);
        if !px.is_finite() {
            return Vec4::ZERO;
        }
        if !associated {
            return px;
        }
        let a = px.w.clamp(0., 1.);
        (px.truncate() * a).extend(a)
    };
    let x = p.x as u32;
    let y = p.y as u32;
    let line = |j| tap(x, j) * (1. - f.x) + tap((x + 1).min(width - 1), j) * f.x;
    line(y) * (1. - f.y) + line((y + 1).min(height - 1)) * f.y
}

pub(crate) fn affine(t: [f32; 6], p: Vec2) -> Vec2 {
    let [a, b, c, d, e, f] = t;
    Vec2::new((a * p.x + b * p.y) + c, (d * p.x + e * p.y) + f)
}
