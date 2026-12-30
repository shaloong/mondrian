//! The two chromatic aberration dialects share a raster pipeline. Each draw
//! owns one read-only packet. The CPU prepares axes and taps, never pixels.
use super::{EffectSpatialGpu, EffectSpatialGpuError};
use mondrian_effects::PrismBlurGrade;

const HEADER: u64 = 16;
const AXIS: u64 = 24;

#[derive(Clone, Copy)]
pub(crate) enum PrismPlan {
    Legacy(f32),
    Prism(PrismBlurGrade),
}

impl PrismPlan {
    pub(crate) fn draws(self) -> u32 {
        match self {
            Self::Prism(g) if g.is_blur_active() => 2 + u32::from(g.is_dispersion_active()),
            _ => 1,
        }
    }

    pub(crate) fn scratch_planes(self) -> u32 {
        // Direct stages own an output. Two or three draws ping-pong through
        // the same pair of planes, excluding the source of the stage.
        if self.draws() == 1 {
            0
        } else {
            2
        }
    }

    pub(crate) fn packet_bytes(self, width: u32, height: u32) -> u64 {
        let mut bytes = HEADER * u64::from(self.draws());
        if let Self::Prism(g) = self {
            if g.is_dispersion_active() {
                bytes += AXIS * (u64::from(width) + u64::from(height));
            }
            if g.is_blur_active() {
                bytes += 8 * (2 * g.gaussian_radius() as u64 + 1);
            }
        }
        bytes
    }

    fn packets(self, width: u32, height: u32) -> Vec<Vec<u32>> {
        let g = match self {
            Self::Legacy(amount) => return vec![vec![1, (5. * amount).to_bits(), 0, 0]],
            Self::Prism(g) => g,
        };
        if g.is_identity() {
            return vec![vec![0; 4]];
        }
        let header = |mode| {
            vec![
                mode,
                g.gaussian_radius() as u32,
                g.vignette_size().to_bits(),
                g.vignette_sharpness().to_bits(),
            ]
        };
        let mut packets = Vec::with_capacity(self.draws() as usize);
        if g.is_dispersion_active() {
            let mut packet = header(if g.is_blur_active() { 2 } else { 4 });
            // q - delta * K / max(D, length(delta)). Inside the half-diagonal
            // D each source coordinate depends on just one axis. Outside it,
            // store the squared normalized distance and signed shift in a
            // fixed-point pair each, so large frame centres round only once.
            let d = 0.5 * f64::from(width).hypot(f64::from(height));
            let k = f64::from(g.aberration_strength())
                * f64::from(g.aberration_distance())
                * 0.5
                * f64::from(width.min(height));
            packet.reserve((width as usize + height as usize) * (AXIS / 4) as usize);
            for (length, position) in [width, height].into_iter().zip(g.position()) {
                let centre = f64::from(length) * f64::from(position);
                for i in 0..length {
                    let q = f64::from(i) + 0.5;
                    let delta = (q - centre) / d;
                    let offset = delta * k;
                    let square = (delta * delta * (1u64 << 62) as f64).round() as u64;
                    let shift = (offset.abs() * (1u64 << 48) as f64).round() as u64;
                    packet.extend([
                        ((q - offset) as f32).to_bits(),
                        ((q + offset) as f32).to_bits(),
                        (square >> 32) as u32,
                        square as u32,
                        ((shift >> 32) as u32) | (u32::from(offset < 0.) << 31),
                        shift as u32,
                    ]);
                }
            }
            packets.push(packet);
        }
        if g.is_blur_active() {
            let weights = g.gaussian_weights();
            for mode in [if g.is_dispersion_active() { 6 } else { 5 }, 7] {
                let mut packet = header(mode);
                packet.extend(weights.iter().map(|w| w.to_bits()));
                packets.push(packet);
            }
        } else if !g.is_dispersion_active() {
            packets.push(header(3));
        }
        packets
    }
}

impl EffectSpatialGpu {
    pub(crate) fn record_prism(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        plan: PrismPlan,
        source: &wgpu::Texture,
        scratch: &[wgpu::Texture],
    ) -> Result<wgpu::Texture, EffectSpatialGpuError> {
        let planes = plan.scratch_planes().max(1) as usize;
        let targets = scratch.get(..planes).ok_or(EffectSpatialGpuError::EmptyFrame)?;
        if targets.contains(source) || (planes == 2 && targets[0] == targets[1]) {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "prism_blur_aliased_plane",
            ));
        }
        let packets = plan.packets(source.width(), source.height());
        debug_assert_eq!(packets.len(), plan.draws() as usize);
        let mut current = source;
        for (index, packet) in packets.iter().enumerate() {
            // Count backwards so the final draw always lands on the caller’s output.
            let destination = &targets[(packets.len() - 1 - index) % planes];
            self.prism.record(device, encoder, current, destination, packet)?;
            current = destination;
        }
        Ok(current.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prism_packet_budget_counts_each_draw_and_both_gaussian_uploads() {
        for (plan, draws, bytes) in [
            (PrismPlan::Legacy(0.5), 1, 16),
            (PrismPlan::Prism(PrismBlurGrade::default()), 3, 150_328),
            (
                PrismPlan::Prism(PrismBlurGrade::new([0.1, 0.9], 1., 0., 0., 1., 16.).unwrap()),
                2,
                616,
            ),
            (
                PrismPlan::Prism(PrismBlurGrade::new([0.1, 0.9], 0., 0.25, 1., 0., 0.).unwrap()),
                1,
                150_160,
            ),
        ] {
            let packets = plan.packets(4096, 2160);
            assert_eq!(packets.len(), draws);
            assert_eq!(plan.draws() as usize, draws);
            assert_eq!(plan.packet_bytes(4096, 2160), bytes);
            assert_eq!(
                packets.iter().map(|p| 4 * p.len() as u64).sum::<u64>(),
                bytes
            );
        }
    }
}
