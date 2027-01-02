//! Current-frame picture mapped onto birth-ordered physical ellipses.
use super::*;
use crate::{picture_sampling, AuxiliaryFloatFrame, EffectFloatFrameError, EffectFloatFrameView};
use glam::Vec2;
use std::sync::Arc;

/// A picture can supply either particle ink or the contour of a wave.
#[derive(Clone, Debug, PartialEq)]
pub struct TexturedParticles {
    pub(crate) paths: Option<Arc<WavePaths>>,
    pub(crate) particles: Arc<[Particle]>,
    pub(crate) blend: ParticleBlend,
}

impl TexturedParticles {
    pub(crate) fn scratch_bytes(&self, extent: EffectFrameExtent) -> usize {
        // Index construction keeps a mutable header and a packed copy plus candidates.
        let records = projected_record_capacity(&self.particles);
        let tiles = (extent.width().div_ceil(PARTICLE_TILE_SIZE) as usize)
            .saturating_mul(extent.height().div_ceil(PARTICLE_TILE_SIZE) as usize);
        let header = tiles.saturating_add(1);
        let working_words = header.saturating_add(tiles.saturating_mul(records));
        let word_cap = PARTICLE_BRUSH_INDEX_BYTES as usize / size_of::<u32>();
        records
            .saturating_mul(size_of::<RasterParticle>())
            .saturating_add(self.paths.as_ref().map_or(0, |p| {
                p.retained_bytes().saturating_add(wave_image::CPU_WORK_BYTES)
            }))
            .saturating_add((working_words.min(word_cap) + header.min(word_cap)) * size_of::<u32>())
    }

    pub(crate) fn apply<E: From<ParticleError> + From<EffectFloatFrameError>>(
        &self,
        primary: EffectFloatFrameView<'_>,
        sources: &[Option<AuxiliaryFloatFrame<'_>>],
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Vec<[f32; 4]>, E> {
        let [Some(texture)] = sources else {
            return Err(ParticleError::InvalidRaster.into());
        };
        primary.validate()?;
        texture.frame.validate()?;
        if texture.frame.extent().is_empty()
            || !texture.frame.format().alpha().is_straight_compatible()
            || !texture.transform.into_iter().all(f32::is_finite)
        {
            return Err(ParticleError::InvalidRaster.into());
        }
        checkpoint()?;
        let extent = primary.extent();
        if let Some(paths) = &self.paths {
            let mut pixels = Vec::new();
            pixels
                .try_reserve_exact(primary.pixels().len())
                .map_err(|_| ParticleError::Allocation)?;
            pixels.resize(primary.pixels().len(), [0.; 4]);
            let settings = paths.image.ok_or(ParticleError::InvalidRaster)?;
            if self.particles.is_empty() {
                return Ok(pixels);
            }
            if let Some(segments) = settings.trace(*texture, checkpoint)? {
                let mut resolved = (**paths).clone();
                resolved.segments = segments;
                let raster = ParticleRaster::prepare_with_paths(
                    &self.particles,
                    extent,
                    primary.sampling(),
                    Some(Arc::new(resolved)),
                )?;
                raster
                    .apply_region_f32(
                        &mut pixels,
                        EffectPixelRoi::new(0, 0, extent.width(), extent.height()),
                        self.blend,
                        checkpoint,
                    )
                    .map_err(|error| match error {
                        ControlledParticleError::Particle(error) => E::from(error),
                        ControlledParticleError::Caller(error) => error,
                    })?;
            }
            return Ok(pixels);
        }
        let raster = ParticleRaster::prepare(&self.particles, extent, primary.sampling())?;
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(primary.pixels().len())
            .map_err(|_| ParticleError::Allocation)?;
        for chunk in primary.pixels().chunks(4096) {
            checkpoint()?;
            pixels.extend_from_slice(chunk);
        }
        if !raster.particles.is_empty() {
            raster
                .apply_tiled_region(
                    &mut pixels,
                    EffectPixelRoi::new(0, 0, extent.width(), extent.height()),
                    self.blend,
                    Some(*texture),
                    checkpoint,
                )
                .map_err(|error| match error {
                    ControlledParticleError::Particle(error) => E::from(error),
                    ControlledParticleError::Caller(error) => error,
                })?;
        }
        Ok(pixels)
    }
}

impl RasterParticle {
    /// Packed alongside the orientation. Both backends use identical reciprocals.
    pub fn texture_scale(&self) -> [f32; 2] {
        [
            0.5 / self.radius,
            0.5 / (self.radius * PARTICLE_ELLIPSE_ASPECT),
        ]
    }
}

impl ParticleRaster {
    pub(super) fn textured_ink(
        &self,
        p: &RasterParticle,
        center: [f32; 2],
        texture: AuxiliaryFloatFrame<'_>,
    ) -> [f32; 4] {
        let [x, y] = (Vec2::from_array(center) - Vec2::from_array(p.center)).to_array();
        let x = x * self.physical_per_sample[0];
        let y = y * self.physical_per_sample[1];
        let [c, s] = p.orientation;
        let local = Vec2::new(c * x + s * y, c * y - s * x);
        let uv = local * Vec2::from_array(p.texture_scale()) + Vec2::splat(0.5);
        let texel = picture_sampling::sample(
            texture.frame,
            picture_sampling::affine(texture.transform, uv),
            true,
        );
        if texel.w <= 0.0 {
            return [0.; 4];
        }
        let rgb = texel.truncate() / texel.w;
        [
            rgb.x * p.color[0],
            rgb.y * p.color[1],
            rgb.z * p.color[2],
            texel.w * p.color[3],
        ]
    }
}

#[cfg(test)]
mod tests;
