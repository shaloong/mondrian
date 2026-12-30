//! Shared finite support, device scheduling and control packing for the keyer.
use super::{
    morph, PreparedQualifierKeyer, QualifierMode, QualifierMorphOperation, GAUSSIAN_BOX_PASS_COUNT,
    POST_FILTER_GUIDE_SIGMA,
};
use crate::adjustment::{gaussian_fractional_box_kernel, FractionalBoxKernel};
use mondrian_core::automation::{QualifierSampleOperation, MAX_QUALIFIER_SAMPLES};

/// Twelve control vectors, sixteen sample vectors and four packed rows of
/// discrete half-widths. Keep the sample limit explicit at the ABI boundary.
pub type KeyerGpuControls = [[f32; 4]; 32];
const _: () = assert!(MAX_QUALIFIER_SAMPLES == 16 && morph::MAX_RADIUS == 32);

/// Ordered operations on the input and up to three scalar Float32 planes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KeyerGpuStage {
    /// No intermediate plane. Selection, tone, garbage gate and output.
    Direct,
    /// Pre-filter, selection, invert, clipping and any pointwise refinements.
    Select,
    /// One repeat-edge box axis. Only the final vertical blur applies the ratio.
    BoxAxis {
        /// Integer portion of the filter radius.
        radius: u32,
        /// Weight at either outer tap.
        edge: f32,
        /// Vertical lines when true, horizontal lines otherwise.
        vertical: bool,
        /// Apply in/out immediately after writing the last blur result.
        ratio: bool,
    },
    /// Accumulate a band of rows with horizontal reach in [base, 2*base).
    Morph {
        /// Current horizontal half-width. Zero initializes the accumulator.
        base: u32,
        /// First absolute row distance, inclusive. Zero ends this reduction.
        start: u32,
        /// Last absolute row distance, exclusive.
        end: u32,
        /// Choose maximum instead of minimum.
        grow: bool,
    },
    /// Tone before a guided result, when selection could not include it.
    Tone,
    /// Tone or guided post-filter followed by the garbage gate and output.
    Finish,
}

impl QualifierMorphOperation {
    pub(super) fn operations(self) -> &'static [bool] {
        match self {
            Self::Shrink => &[false],
            Self::Grow => &[true],
            Self::Opening => &[false, true],
            Self::Closing => &[true, false],
        }
    }
}

impl PreparedQualifierKeyer {
    pub(super) fn effective_morph_radius(&self) -> usize {
        self.morph_radius.round() as usize * self.morph_iterations as usize
    }

    fn blur_kernel(&self) -> Option<FractionalBoxKernel> {
        let kernel = gaussian_fractional_box_kernel(self.blur_radius);
        (kernel.whole_radius > 0 || kernel.edge_weight > f32::EPSILON).then_some(kernel)
    }

    /// Combined support of all active stages in either dimension.
    pub fn input_halo(&self) -> u32 {
        let blur = self.blur_kernel().map_or(0, |k| {
            (k.whole_radius + usize::from(k.edge_weight > 0.0)) * GAUSSIAN_BOX_PASS_COUNT
        });
        let morph = self.effective_morph_radius() * self.morph_operation.operations().len();
        (blur + morph) as u32
            + self.denoise_radius
            + u32::from(self.pre_filter > 0.)
            + u32::from(self.post_filter > 0.)
    }

    /// Number of live scalar planes. Morphology reads a horizontal level,
    /// builds the next one and updates the accumulator at the same time.
    pub fn gpu_planes(&self) -> usize {
        if self.effective_morph_radius() != 0 {
            3
        } else if self.blur_kernel().is_some() || self.denoise_radius != 0 {
            2
        } else {
            usize::from(self.post_filter > 0.)
        }
    }

    /// Used both to encode the job and to compute exact dispatch counts.
    pub fn visit_gpu_stages(&self, mut visit: impl FnMut(KeyerGpuStage)) {
        let planes = self.gpu_planes();
        if planes == 0 {
            visit(KeyerGpuStage::Direct);
            return;
        }
        visit(KeyerGpuStage::Select);
        if let Some(kernel) = self.blur_kernel() {
            for iteration in 1..=GAUSSIAN_BOX_PASS_COUNT {
                for vertical in [false, true] {
                    visit(KeyerGpuStage::BoxAxis {
                        radius: kernel.whole_radius as u32,
                        edge: kernel.edge_weight,
                        vertical,
                        ratio: vertical && iteration == GAUSSIAN_BOX_PASS_COUNT,
                    });
                }
            }
        }
        if planes == 3 {
            let profile = morph::profile(self.morph_shape, self.effective_morph_radius());
            for &grow in self.morph_operation.operations() {
                morph::levels(&profile, |base, start, end| {
                    visit(KeyerGpuStage::Morph {
                        base: base as u32,
                        start: start as u32,
                        end: end as u32,
                        grow,
                    })
                });
            }
        }
        if self.denoise_radius > 0 {
            for vertical in [false, true] {
                visit(KeyerGpuStage::BoxAxis {
                    radius: self.denoise_radius,
                    edge: 0.,
                    vertical,
                    ratio: false,
                });
            }
        }
        if self.post_filter > 0. && planes > 1 {
            visit(KeyerGpuStage::Tone);
        }
        visit(KeyerGpuStage::Finish);
    }

    /// Device draws, including the final materialization.
    pub fn gpu_pass_count(&self) -> u32 {
        let mut count = 0;
        self.visit_gpu_stages(|_| count += 1);
        count
    }

    /// Shared control block and per-dispatch 16-byte stage descriptions.
    pub fn gpu_controls_size(&self) -> u64 {
        size_of::<KeyerGpuControls>() as u64
            + if self.gpu_planes() == 0 {
                0
            } else {
                16 * u64::from(self.gpu_pass_count())
            }
    }

    /// The multi-stage layout needs distinct bindings. Unused bindings hold
    /// one scalar, never a full plane. Direct jobs have no storage buffers.
    pub fn gpu_plane_bytes(&self, pixels: u64) -> [u64; 3] {
        let planes = self.gpu_planes();
        std::array::from_fn(|i| {
            if planes == 0 {
                0
            } else if i < planes {
                pixels.saturating_mul(4)
            } else {
                4
            }
        })
    }

    /// `None` exposes the raw graph value. A closed branch uses the authored
    /// consumer and its final inversion, separate from pre-refinement invert.
    pub fn gpu_controls(&self, apply_inverted: Option<bool>) -> KeyerGpuControls {
        let mut controls = [[0.; 4]; 32];
        let mode = match self.mode {
            QualifierMode::Hsl => 0.,
            QualifierMode::ThreeDimensional => 1.,
            QualifierMode::ColorMatch => 2.,
        };
        let [r, g, b] = self.luminance_coefficients;
        let (sin, cos) = self.garbage_matte_rotation_degrees.to_radians().sin_cos();
        controls[0] = [
            self.hue_center,
            self.hue_half_width,
            self.hue_softness,
            f32::from(self.use_hue),
        ];
        controls[1] = [
            self.saturation_low,
            self.saturation_high,
            self.saturation_softness,
            f32::from(self.use_saturation),
        ];
        controls[2] = [
            self.luminance_low,
            self.luminance_high,
            self.luminance_softness,
            f32::from(self.use_luminance),
        ];
        controls[3] = [r, g, b, mode];
        controls[4] = [
            self.three_d_tolerance,
            self.three_d_softness,
            self.samples.len() as f32,
            f32::from(self.invert),
        ];
        controls[5] = [
            self.clean_black,
            self.clean_white,
            self.black_clip / 100.,
            self.white_clip / 100.,
        ];
        controls[6] = [
            self.pre_filter,
            self.in_out_ratio / 100.,
            self.post_filter,
            2. * POST_FILTER_GUIDE_SIGMA * POST_FILTER_GUIDE_SIGMA,
        ];
        controls[7] = [
            self.shadow,
            self.midtone,
            self.highlight,
            f32::from(self.blur_kernel().is_some()),
        ];
        controls[8] = [
            self.garbage_matte_center[0],
            self.garbage_matte_center[1],
            self.garbage_matte_width / 2.,
            self.garbage_matte_height / 2.,
        ];
        controls[9] = [
            sin,
            cos,
            self.garbage_matte_softness,
            f32::from(self.garbage_matte_invert),
        ];
        controls[10] = [
            f32::from(self.garbage_matte_shape.code()),
            f32::from(self.matte_preview),
            f32::from(apply_inverted.is_some()),
            f32::from(apply_inverted.unwrap_or(false)),
        ];
        controls[11] = [
            self.gpu_planes() as f32,
            self.effective_morph_radius() as f32,
            0.,
            0.,
        ];
        for (i, (rgb, op)) in self.samples().enumerate() {
            controls[12 + i] = [
                rgb[0],
                rgb[1],
                rgb[2],
                f32::from(op == QualifierSampleOperation::Exclude),
            ];
        }
        // dy=0 is the radius itself. Pack two small integers exactly per lane.
        let profile = morph::profile(self.morph_shape, self.effective_morph_radius());
        for (i, pair) in profile[1..].chunks_exact(2).enumerate() {
            controls[28 + i / 4][i % 4] = (pair[0] + 256 * pair[1]) as f32;
        }
        controls
    }
}
