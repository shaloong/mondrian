//! Native paint blend equations for ordered premultiplied strokes.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum PaintBlend {
    Normal,
    Add,
    Multiply,
    Screen,
}

/// Associate the actual source coverage exactly once before interpolating or blending.
pub fn associate([r, g, b, alpha]: [f32; 4]) -> [f32; 4] {
    let alpha = alpha.clamp(0.0, 1.0);
    if alpha == 0.0 {
        return [0.0; 4];
    }
    [r * alpha, g * alpha, b * alpha, alpha]
}

/// Convert an associated paint sample to straight RGB at its coverage.
pub fn straighten([r, g, b, alpha]: [f32; 4]) -> [f32; 4] {
    if alpha == 0.0 {
        return [0.0; 4];
    }
    [r / alpha, g / alpha, b / alpha, alpha]
}

/// Apply eraser coverage to both the visible energy and geometric coverage.
pub fn erase(pixel: [f32; 4], coverage: f32) -> [f32; 4] {
    if coverage >= 1.0 {
        [0.0; 4]
    } else {
        pixel.map(|channel| channel * (1.0 - coverage))
    }
}

/// Combine a stroke and base sample under the selected paint mode and coverage.
pub fn apply_stroke(base: [f32; 4], ink: [f32; 4], coverage: f32, mode: PaintBlend) -> [f32; 4] {
    let ab = base[3];
    let alpha = ink[3] * coverage;
    if alpha <= 0.0 {
        return base;
    }
    let as_inv = 1.0 - alpha;
    let out_alpha = alpha + ab * as_inv;
    let mut output = [0.0; 4];
    for channel in 0..3 {
        let src = ink[channel] * coverage;
        output[channel] = match mode {
            PaintBlend::Normal => src + base[channel] * as_inv,
            PaintBlend::Add => src + base[channel],
            PaintBlend::Multiply => src * (1.0 - ab) + base[channel] * as_inv + base[channel] * src,
            PaintBlend::Screen => src + base[channel] - base[channel] * src,
        };
    }
    output[3] = out_alpha;
    output
}

/// Bilinear associated-color fetch using raster-index coordinates.
/// Pixels outside the materialized source are transparent.
pub fn sample_clone(raster: &[[f32; 4]], extent: [u32; 2], [x, y]: [f32; 2]) -> [f32; 4] {
    let [width, height] = extent.map(i64::from);
    if !x.is_finite()
        || !y.is_finite()
        || x <= -1.0
        || y <= -1.0
        || x >= width as f32
        || y >= height as f32
    {
        return [0.0; 4];
    }
    let [ix, iy] = [x.floor(), y.floor()];
    let [fx, fy] = [x - ix, y - iy];
    let [ix, iy] = [ix as i64, iy as i64];
    let sample = |u, v| {
        if (0..width).contains(&u) && (0..height).contains(&v) {
            raster.get((v * width + u) as usize).copied().unwrap_or([0.0; 4])
        } else {
            [0.0; 4]
        }
    };
    let [ul, ur, bl, br] = [
        sample(ix, iy),
        sample(ix + 1, iy),
        sample(ix, iy + 1),
        sample(ix + 1, iy + 1),
    ];
    std::array::from_fn(|c| {
        let top = ul[c] + (ur[c] - ul[c]) * fx;
        let bottom = bl[c] + (br[c] - bl[c]) * fx;
        top + (bottom - top) * fy
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_blends_use_touching_samples_and_preserve_scene_linear_hdr() {
        let base = associate([2.0, 0.5, 0.25, 1.0]);
        let ink = associate([3.0, 0.5, 0.25, 1.0]);
        assert_eq!(
            apply_stroke(base, ink, 0.5, PaintBlend::Normal),
            [2.5, 0.5, 0.25, 1.0]
        );
        assert_eq!(
            apply_stroke(base, ink, 0.5, PaintBlend::Add),
            [3.5, 0.75, 0.375, 1.0]
        );
        assert_eq!(
            apply_stroke(base, ink, 0.5, PaintBlend::Multiply),
            [4.0, 0.375, 0.15625, 1.0]
        );
        assert_eq!(
            apply_stroke(base, ink, 0.5, PaintBlend::Screen),
            [0.5, 0.625, 0.34375, 1.0]
        );
    }

    #[test]
    fn paint_on_transparent_background_has_the_same_coverage_in_all_modes() {
        let ink = associate([1.25, 0.25, 0.5, 0.5]);
        for mode in [
            PaintBlend::Normal,
            PaintBlend::Add,
            PaintBlend::Multiply,
            PaintBlend::Screen,
        ] {
            let pixel = apply_stroke([0.0; 4], ink, 0.5, mode);
            assert_eq!(pixel, [0.3125, 0.0625, 0.125, 0.25]);
            assert_eq!(straighten(pixel), [1.25, 0.25, 0.5, 0.25]);
        }
    }

    #[test]
    fn erase_and_paint_do_not_commute() {
        let white = [1.0; 4];
        let empty = [0.0; 4];
        assert_eq!(
            erase(apply_stroke(empty, white, 1.0, PaintBlend::Normal), 1.0),
            empty
        );
        assert_eq!(
            apply_stroke(erase(empty, 1.0), white, 1.0, PaintBlend::Normal),
            white
        );
        assert_eq!(erase(white, 0.5), [0.5; 4]);
    }

    #[test]
    fn clone_interpolates_alpha_once_and_filters_out_hidden_color() {
        let raster = [
            associate([2.0, 0.5, 0.25, 1.0]),
            associate([10.0, 15.0, 9.0, 0.0]),
        ];
        assert_eq!(
            sample_clone(&raster, [2, 1], [0.5, 0.0]),
            [1.0, 0.25, 0.125, 0.5]
        );
        assert_eq!(
            sample_clone(&raster, [2, 1], [-0.5, 0.0]),
            [1.0, 0.25, 0.125, 0.5]
        );
        assert_eq!(sample_clone(&raster, [2, 1], [-1.0, 0.0]), [0.0; 4]);
        assert_eq!(sample_clone(&raster, [2, 1], [0.0, 0.0]), raster[0]);
    }
}
