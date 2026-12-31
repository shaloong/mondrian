use super::{
    EffectFrameExtent, EffectRasterBounds, Geometry, ImageSampling, PlasmaCircleType, PlasmaGrade,
    PlasmaGrid, PlasmaOperation,
};

/// Immutable spatial-stage data. Keep distance geometry in f64 until the
/// input grid is known. The shader consumes weights and phases as f32.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlasmaGpuControls {
    geometry: Geometry,
    stage: Option<(EffectFrameExtent, EffectRasterBounds)>,
    phases: [f32; 4],
    weights: [f32; 4],
    profiles: [PlasmaCircleType; 4],
    depth: u8,
    operation: PlasmaOperation,
}

impl PlasmaGrade {
    /// Prepare the resolution-independent part of the GPU pass.
    pub fn gpu_controls(&self) -> PlasmaGpuControls {
        PlasmaGpuControls {
            geometry: self.geometry(),
            stage: None,
            // Measure from the zero of the squared sine to retain very low alpha.
            phases: self.channel_phases().map(|p| (p - 0.5) as f32),
            weights: self.circles.map(|c| c.weight as f32),
            profiles: self.circles.map(|c| c.profile),
            depth: self.depth,
            operation: self.operation,
        }
    }
}

impl PlasmaGpuControls {
    /// Bind the same authoring aperture and signed stage origin used by the scalar kernel.
    pub fn with_stage(mut self, primary: EffectFrameExtent, stage: EffectRasterBounds) -> Self {
        self.stage = Some((primary, stage));
        self
    }

    /// Extra profile evaluations after folding periodic echoes.
    pub fn echo_taps(&self) -> u32 {
        let count = self
            .profiles
            .iter()
            .filter(|p| matches!(p, PlasmaCircleType::Core | PlasmaCircleType::Ripple))
            .count();
        count as u32 * u32::from(self.depth)
    }

    /// Six header vectors and three four-lane vectors per column and row.
    pub const fn gpu_upload_bytes(width: u32, height: u32) -> u64 {
        96 + 48 * (width as u64 + height as u64)
    }

    /// Pack radial distance terms, independent of input colour and coverage.
    /// Refuse unsupported extents before allocating the axis table.
    pub fn gpu_words(&self, width: u32, height: u32, sampling: ImageSampling) -> Option<Vec<u32>> {
        if width == 0 || height == 0 {
            return None;
        }
        width.checked_mul(height)?;
        let actual = EffectFrameExtent::new(width, height);
        let (primary, stage) =
            self.stage.unwrap_or_else(|| (actual, EffectRasterBounds::from_extent(actual)));
        if primary.is_empty() || stage.extent() != actual {
            return None;
        }
        let field = PlasmaGrid::new(primary, stage, sampling).project(self.geometry);
        // A binding length is expressed in bytes as a u32 by the GPU API.
        let count = u32::try_from(Self::gpu_upload_bytes(width, height)).ok()? as usize / 4;
        let mut words = Vec::new();
        words.try_reserve_exact(count).ok()?;
        words.extend(self.phases.map(f32::to_bits));
        words.extend(self.weights.map(f32::to_bits));
        words.extend(self.profiles.map(|kind| u32::from(kind.code())));
        words.extend([
            u32::from(self.depth),
            u32::from(self.operation.code()),
            width,
            height,
        ]);
        let [x, y] = field.axes;
        words.extend([x.start as u32, y.start as u32, x.end as u32, y.end as u32]);
        words.extend([x.first, y.first, x.last, y.last].map(f32::to_bits));
        for (axis, extent) in [width, height].into_iter().enumerate() {
            for index in 0..extent {
                if field.axes[axis].coverage(index as usize) == 0. {
                    words.extend([0u32; 12]);
                    continue;
                }
                let terms = field.squared(axis, index as usize);
                if terms.iter().any(|&t| t >= (1u64 << 52) as f64) {
                    return None;
                }
                let integer = terms.map(|t| t as u64);
                words.extend(integer.map(|n| n as u32));
                words.extend(integer.map(|n| (n >> 32) as u32));
                words.extend(terms.map(|t| (t.fract() as f32).to_bits()));
            }
        }
        debug_assert_eq!(words.len(), count);
        Some(words)
    }
}
