//! Four chroma/exposure controls on a shared scene-linear luminance axis.
//!
//! A neutral wheel is a grey swatch at any brightness. The picker starts at
//! full white, so dragging from its centre drives hue and chroma immediately.
//! Its alpha is not picture coverage. Exposure is a separate scalar in EV.
use super::{
    check_color, check_float, integrated_color_parameter_id, IntegratedColorError,
    INTEGRATED_COLOR_MAX_HDR_WHITE, INTEGRATED_COLOR_MIN_HDR_WHITE,
};
use crate::hdr_grading::{HdrCorrection, PreparedHdrGrading};
use mondrian_core::{ParameterId, WorkingColorSpace};
use std::sync::LazyLock;

pub(crate) const WHEEL_KEYS: [(&str, &str); 4] = [
    ("shadow_wheel", "shadow_exposure"),
    ("midtone_wheel", "midtone_exposure"),
    ("highlight_wheel", "highlight_exposure"),
    ("specular_wheel", "specular_exposure"),
];
pub(crate) const MAX_RANGE_NITS: f32 = 10_000.;
pub(crate) const MAX_WHEEL_EV: f32 = 4.;

/// Match definition identities, independent of the Clip or grade instance.
pub fn is_hdr_wheel_color(id: &ParameterId) -> bool {
    static IDS: LazyLock<[ParameterId; 4]> =
        LazyLock::new(|| WHEEL_KEYS.map(|(color, _)| integrated_color_parameter_id(color)));
    IDS.contains(id)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Wheels {
    white: f32,
    span: f32,
    zones: [HdrCorrection; 4],
}

impl Wheels {
    /// Validate even inactive controls. Elide the table for every neutral
    /// palette, including a white-point change with no creative correction.
    pub(super) fn read(
        enabled: bool,
        number: impl Fn(&'static str) -> Result<f32, IntegratedColorError>,
        color: impl Fn(&'static str) -> Result<[f32; 4], IntegratedColorError>,
    ) -> Result<Option<Self>, IntegratedColorError> {
        let white = number("wheels_hdr_white")?;
        check_float(
            "wheels_hdr_white",
            white,
            INTEGRATED_COLOR_MIN_HDR_WHITE,
            INTEGRATED_COLOR_MAX_HDR_WHITE,
        )?;
        let span = number("hdr_range")?;
        check_float(
            "hdr_range",
            span,
            INTEGRATED_COLOR_MIN_HDR_WHITE,
            MAX_RANGE_NITS,
        )?;
        let mut zones = [HdrCorrection {
            exposure_stops: 0.,
            saturation: 1.,
            balance: [0.; 3],
        }; 4];
        let mut active = false;
        for ((key, ev), zone) in WHEEL_KEYS.into_iter().zip(&mut zones) {
            let swatch = color(key)?;
            check_color(key, swatch)?;
            let [r, g, b, _] = swatch;
            // Drop the achromatic component exactly. The remaining axis is
            // bounded to [-1,1] for the shared HDR balance gain law.
            let low = r.min(g).min(b);
            let high = r.max(g).max(b);
            zone.balance = [r, g, b].map(|channel| (channel - low) - (high - channel));
            zone.exposure_stops = number(ev)?;
            check_float(ev, zone.exposure_stops, -MAX_WHEEL_EV, MAX_WHEEL_EV)?;
            active |= zone.balance != [0.; 3] || zone.exposure_stops != 0.;
        }
        Ok((enabled && active).then_some(Self { white, span, zones }))
    }

    pub(super) fn prepare(self, space: WorkingColorSpace) -> PreparedHdrGrading {
        // Unit scene-linear white represents 100 nits, as in basic_tone.
        // Middle grey is 18% of the independently authored wheel white.
        let white = self.white / 100.;
        let mid = white * super::INTEGRATED_COLOR_PIVOT;
        let knots = [mid / 8., mid, white, (self.white + self.span) / 100.];
        PreparedHdrGrading::from_wheels(space, knots, self.zones)
    }
}

#[cfg(test)]
mod tests;
