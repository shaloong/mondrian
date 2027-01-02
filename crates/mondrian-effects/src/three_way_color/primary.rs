//! Prepare control-dependent arithmetic once per frame. The scalar kernel and
//! the device packet read the same powers, level spans and wheel axes.
use super::*;

struct Wheel {
    turns: f32,
    magnitude: f32,
    gain: f32,
    saturation: f32,
    axis: [f32; 3],
}

impl Wheel {
    fn new(y: [f32; 3], hue: f32, magnitude: f32, gain: f32, angle: f32, saturation: f32) -> Self {
        let axis = if magnitude != 0.0 {
            let pure = crate::hsl_space::from_hue_chroma_lightness(angle / 360.0, 1.0, 0.5);
            let luma = dot(pure, y);
            let axis = pure.map(|v| v - luma);
            let peak = axis[0].abs().max(axis[1].abs()).max(axis[2].abs());
            axis.map(|v| v / peak)
        } else {
            [0.; 3]
        };
        Self {
            turns: hue / 360.,
            magnitude: magnitude / 100.,
            gain: gain / 50.,
            saturation: saturation / 100.,
            axis,
        }
    }

    fn apply(&self, mut v: [f32; 3], y: [f32; 3]) -> [f32; 3] {
        if self.turns != 0.0 {
            let (high, low) = crate::hsl_space::extremes(v);
            let chroma = high - low;
            if chroma > crate::hsl_space::NEUTRAL_CHROMA {
                let hue = crate::hsl_space::hue_turns(v, high, chroma);
                let rotated = (hue + self.turns).rem_euclid(1.0);
                v = crate::hsl_space::from_hue_chroma_lightness(
                    rotated,
                    chroma,
                    (high + low) / 2.0,
                );
            }
        }
        if self.magnitude != 0.0 {
            let scale = dot(v, y).clamp(0., 1.) * self.magnitude * self.gain;
            v = std::array::from_fn(|i| v[i] + scale * self.axis[i]);
        }
        if self.saturation != 1.0 {
            let luma = dot(v, y);
            v = v.map(|c| luma + (c - luma) * self.saturation);
        }
        v
    }
}

pub(super) struct Primary {
    y: [f32; 3],
    balance: bool,
    black: [f32; 3],
    power: [f32; 3],
    white: [f32; 3],
    levels: bool,
    start: [f32; 3],
    span: [f32; 3],
    gamma_inverse: [f32; 3],
    tone: [f32; 4],
    wheels: [Wheel; 4],
    output: bool,
    out_start: f32,
    out_span: f32,
}

impl ThreeWayColorGrade {
    pub(super) fn primary(&self) -> Primary {
        let p = &self.parameters;
        let y = self.luminance;
        let reference_log = THREE_WAY_COLOR_REFERENCE_GRAY.ln();
        let sample_log = |v: f32| v.clamp(MIN_CHANNEL_SAMPLE, MAX_GRAY_SAMPLE).ln();
        let start = p.input_black_picker.map(|v| (p.input_black_level / 255. + v).clamp(0., 1.));
        let end = p
            .input_white_picker
            .map(|v| (p.input_white_level / 255. + v - 1.).clamp(0., 1.));
        let gamma = p.input_gray_picker.map(|v| {
            (p.input_gray_level * sample_log(v) / reference_log)
                .clamp(MIN_INPUT_GAMMA, MAX_INPUT_GAMMA)
        });
        let shadow = p.shadow_threshold / 255.;
        let shadow_soft = p.shadow_softness / 255.;
        let high = p.highlight_threshold / 255.;
        let high_soft = p.highlight_softness / 255.;
        let out_start = p.output_black_level / 255.;
        Primary {
            y,
            balance: !p.reference_balance_is_default(),
            black: p.black_balance,
            power: p.gray_balance.map(|v| {
                (reference_log / sample_log(v))
                    .clamp(MIN_REFERENCE_EXPONENT, MAX_REFERENCE_EXPONENT)
            }),
            white: p.white_balance.map(|v| v.max(MIN_CHANNEL_SAMPLE)),
            levels: start != [0.; 3] || end != [1.; 3] || gamma != [1.; 3],
            start,
            span: std::array::from_fn(|i| end[i] - start[i]),
            gamma_inverse: gamma.map(|v| 1. / v),
            tone: [
                shadow - shadow_soft,
                shadow + shadow_soft,
                high - high_soft,
                high + high_soft,
            ],
            wheels: [
                Wheel::new(
                    y,
                    p.master_hue_angle,
                    p.master_balance_magnitude,
                    p.master_balance_gain,
                    p.master_balance_angle,
                    p.master_saturation,
                ),
                Wheel::new(
                    y,
                    p.shadow_hue_angle,
                    p.shadow_balance_magnitude,
                    p.shadow_balance_gain,
                    p.shadow_balance_angle,
                    p.shadow_saturation,
                ),
                Wheel::new(
                    y,
                    p.midtone_hue_angle,
                    p.midtone_balance_magnitude,
                    p.midtone_balance_gain,
                    p.midtone_balance_angle,
                    p.midtone_saturation,
                ),
                Wheel::new(
                    y,
                    p.highlight_hue_angle,
                    p.highlight_balance_magnitude,
                    p.highlight_balance_gain,
                    p.highlight_balance_angle,
                    p.highlight_saturation,
                ),
            ],
            output: !p.output_levels_are_default(),
            out_start,
            out_span: p.output_white_level / 255. - out_start,
        }
    }

    /// Integer radius of either secondary mask axis in raster pixels.
    pub fn soften_radius(&self) -> u32 {
        self.parameters.soften_radius() as u32
    }

    /// The 3×3 edge filter reads one further sample after the two axes.
    pub fn required_input_halo_pixels(&self) -> u32 {
        self.soften_radius() + u32::from(self.parameters.edge_thinning != 0.)
    }

    /// Twenty packed uniform vectors, in the order consumed by the spatial kernel.
    pub fn gpu_controls(&self) -> [[f32; 4]; 20] {
        let primary = self.primary();
        let p = &self.parameters;
        let pack = |[r, g, b]: [f32; 3], w| [r, g, b, w];
        let mut data = [[0.; 4]; 20];
        data[0] = pack(primary.y, f32::from(!self.is_identity()));
        data[1] = pack(primary.black, f32::from(primary.balance));
        data[2] = pack(primary.power, f32::from(primary.levels));
        data[3] = pack(primary.white, f32::from(primary.output));
        data[4] = pack(primary.start, primary.out_start);
        data[5] = pack(primary.span, primary.out_span);
        data[6] = pack(primary.gamma_inverse, p.edge_thinning / 100.);
        data[7] = primary.tone;
        for (i, wheel) in primary.wheels.iter().enumerate() {
            data[8 + 2 * i] = [wheel.turns, wheel.magnitude, wheel.gain, wheel.saturation];
            data[9 + 2 * i] = pack(wheel.axis, 0.);
        }
        // Axis colors use only xyz. Reuse two spare lanes so every draw
        // keeps its existing 320-byte layout and memory budget.
        [data[9][3], data[11][3]] = self.split.controls();
        data[16] = [
            p.hue_start_threshold,
            p.hue_start_softness,
            p.hue_end_threshold,
            p.hue_end_softness,
        ]
        .map(|v| v / 100.);
        data[17] = [
            p.saturation_start_threshold,
            p.saturation_start_softness,
            p.saturation_end_threshold,
            p.saturation_end_softness,
        ]
        .map(|v| v / 100.);
        data[18] = [
            p.luminance_start_threshold,
            p.luminance_start_softness,
            p.luminance_end_threshold,
            p.luminance_end_softness,
        ]
        .map(|v| v / 100.);
        data[19] = [
            self.soften_radius() as f32,
            f32::from(p.invert.as_u8()),
            f32::from(!p.stage_b_is_neutral()),
            crate::hsl_space::NEUTRAL_CHROMA,
        ];
        data
    }
}

impl Primary {
    pub(super) fn input_levels(&self, x: [f32; 3]) -> [f32; 3] {
        if !self.levels {
            return x;
        }
        std::array::from_fn(|i| {
            let t = if self.span[i] == 0. {
                f32::from(x[i] > self.start[i])
            } else {
                (x[i] - self.start[i]) / self.span[i]
            };
            t.max(0.).powf(self.gamma_inverse[i])
        })
    }

    pub(super) fn tone_weights(&self, y: f32) -> (f32, f32, f32) {
        let shadow = 1. - crate::hsl_space::smoothstep(self.tone[0], self.tone[1], y);
        let high = crate::hsl_space::smoothstep(self.tone[2], self.tone[3], y);
        (shadow, (1. - shadow - high).clamp(0., 1.), high)
    }

    pub(super) fn apply(&self, mut x: [f32; 3]) -> [f32; 3] {
        if self.balance {
            x = std::array::from_fn(|i| {
                signed_pow(x[i] - self.black[i], self.power[i]) / self.white[i]
            });
        }
        x = self.input_levels(x);
        let (shadow, mid, high) = self.tone_weights(dot(x, self.y).clamp(0., 1.));
        let [master, shadows, midtones, highlights] = &self.wheels;
        x = master.apply(x, self.y);
        x = mix(x, shadows.apply(x, self.y), shadow);
        x = mix(x, midtones.apply(x, self.y), mid);
        x = mix(x, highlights.apply(x, self.y), high);
        if self.output {
            x = x.map(|v| self.out_start + v * self.out_span);
        }
        x
    }
}
