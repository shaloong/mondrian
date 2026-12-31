//! Viewer comparison on the input raster of this grading step.
//! The secondary mask always sees the complete, unsplit source.

use super::{
    check_float, EffectNode, PropertyValue, ThreeWayColorError, TimelineTime, PREVIEW_IDS,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum SplitView {
    Full,
    Left(f32),
    Top(f32),
}

impl SplitView {
    pub(super) fn evaluate(
        effect: &EffectNode,
        time: TimelineTime,
        viewer: bool,
    ) -> Result<Self, ThreeWayColorError> {
        // Dialect admission already proved that the three controls are all
        // present or all absent. Older descriptors have no split controls.
        let [toggle, layout, percentage] = &*PREVIEW_IDS;
        let Some(toggle) = effect.evaluate_parameter(toggle, time) else {
            return Ok(Self::Full);
        };
        let PropertyValue::Bool(enabled) = toggle else {
            return Err(ThreeWayColorError::WrongType { parameter: "split_view" });
        };
        let axis: fn(f32) -> Self = match effect.evaluate_parameter(layout, time) {
            Some(PropertyValue::Enum(key)) => match key.as_str() {
                "vertical" => Self::Left,
                "horizontal" => Self::Top,
                _ => {
                    return Err(ThreeWayColorError::InvalidOption {
                        parameter: "split_layout",
                        value: key,
                    })
                }
            },
            Some(_) => return Err(ThreeWayColorError::WrongType { parameter: "split_layout" }),
            None => return Err(ThreeWayColorError::MissingParameter { parameter: "split_layout" }),
        };
        let percent = match effect.evaluate_parameter(percentage, time) {
            Some(PropertyValue::Float(percent)) => percent,
            Some(_) => return Err(ThreeWayColorError::WrongType { parameter: "split_percent" }),
            None => {
                return Err(ThreeWayColorError::MissingParameter { parameter: "split_percent" })
            }
        };
        check_float("split_percent", percent, 0., 100.)?;
        Ok(if viewer && enabled && percent < 100. {
            axis(percent / 100.)
        } else {
            Self::Full
        })
    }

    pub(super) fn is_empty(self) -> bool {
        matches!(self, Self::Left(0.) | Self::Top(0.))
    }

    /// The two channels are mutually exclusive. A zero percentage elides
    /// the whole grade, leaving both zeroes free for the usual full view.
    pub(super) fn controls(self) -> [f32; 2] {
        match self {
            Self::Full => [0., 0.],
            Self::Left(fraction) => [fraction, 0.],
            Self::Top(fraction) => [0., fraction],
        }
    }

    /// Coverage of a unit cell, including a fractional boundary on odd sizes.
    /// A full view requires no index-to-coordinate conversion.
    pub(super) fn coverage(self, width: usize, height: usize) -> impl Fn(usize) -> f32 {
        let [x, y] = self.controls();
        let right = x * width as f32;
        let bottom = y * height as f32;
        move |index| match self {
            Self::Full => 1.,
            Self::Left(_) => (right - (index % width) as f32).clamp(0., 1.),
            Self::Top(_) => (bottom - (index / width) as f32).clamp(0., 1.),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::three_way_color::{
        apply_three_way_color_rgba_f32_controlled, ThreeWayColorGrade, ThreeWayColorParameters,
    };
    use mondrian_core::WorkingColorSpace;

    #[test]
    fn split_uses_original_hidden_colors_and_the_raster_axis_across_chunk_boundaries() {
        let mut parameters = ThreeWayColorParameters::documented_defaults();
        parameters.output_black_level = 70.;
        parameters.hue_end_threshold = 80.;
        let mut grade =
            ThreeWayColorGrade::new(parameters, WorkingColorSpace::LinearRec709).unwrap();
        let original = [1.5, 0.2, -0.1, 0.0001];
        let hidden = [1.7, 0.1, 0.4, 0.];
        let corrected = grade.apply_pixel(original);
        assert_ne!(original, corrected);
        let [width, height] = [4097, 3];
        for (split, lanes) in [
            (SplitView::Left(0.5), [0.5, 0.]),
            (SplitView::Top(0.5), [0., 0.5]),
        ] {
            grade.split = split;
            let controls = grade.gpu_controls();
            assert_eq!([controls[9][3], controls[11][3]], lanes);
            let mut pixels = vec![original; width * height];
            pixels[0] = hidden;
            apply_three_way_color_rgba_f32_controlled(
                &mut pixels,
                width,
                height,
                &grade,
                &mut || Ok::<_, ()>(()),
            )
            .unwrap();
            assert_eq!(pixels[0], hidden);
            assert_eq!(pixels[1], corrected);
            assert_eq!(pixels[width * height - 1], original);
            assert_eq!(pixels[width + width / 2], grade.apply_pixel(original));
            assert_eq!(
                pixels[width - 1],
                if lanes[0] > 0. { original } else { corrected }
            );
            assert_eq!(
                pixels[width * 2],
                if lanes[0] > 0. { corrected } else { original }
            );
        }
    }
}
