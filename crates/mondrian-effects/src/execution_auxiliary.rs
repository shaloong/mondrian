//! Admission is shared by metadata-only queries, uncached borrowed
//! execution and cached execution. Only the cache owner hashes samples.

use super::{
    scalar_checkpoint, CompiledEffectGraph, EffectExecutionError, EffectFloatExecutionError,
    EffectInputContentFingerprint,
};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

fn visit<T: Copy + Into<crate::AuxiliaryFloatLayout>>(
    compiled: &CompiledEffectGraph,
    inputs: &[T],
    primary_extent: crate::EffectFrameExtent,
    mut accept: impl FnMut(T) -> Result<(), EffectFloatExecutionError>,
) -> Result<(), EffectFloatExecutionError> {
    let invalid = |slot, reason| {
        EffectFloatExecutionError::AuxiliaryInput(EffectExecutionError::InvalidAuxiliaryFrame {
            slot,
            reason,
        })
    };
    for &input in inputs {
        let binding = input.into();
        if !compiled.auxiliary_inputs().iter().any(|spec| spec.slot() == binding.slot) {
            return Err(invalid(binding.slot, "undeclared_slot"));
        }
    }
    for spec in compiled.auxiliary_inputs() {
        let mut matches =
            inputs.iter().copied().filter(|&binding| binding.into().slot == spec.slot());
        let binding = matches.next().ok_or_else(|| {
            EffectFloatExecutionError::AuxiliaryInput(EffectExecutionError::AuxiliaryFrameMissing {
                slot: spec.slot(),
            })
        })?;
        if matches.next().is_some() {
            return Err(invalid(spec.slot(), "duplicate_slot"));
        }
        let raster = binding.into();
        if raster.format != spec.format() {
            return Err(invalid(spec.slot(), "format_mismatch"));
        }
        if raster.extent.is_empty() {
            return Err(invalid(spec.slot(), "empty_extent"));
        }
        if raster.policy.resolution() == crate::AuxiliaryResolution::MatchPrimary
            && raster.extent != primary_extent
        {
            return Err(invalid(spec.slot(), "resolution_mismatch"));
        }
        if raster.transform.iter().any(|value| !value.is_finite()) {
            return Err(invalid(spec.slot(), "nonfinite_transform"));
        }
        accept(binding)?;
    }
    Ok(())
}

pub(super) fn validate_layouts(
    compiled: &CompiledEffectGraph,
    inputs: &[crate::AuxiliaryFloatLayout],
    primary_extent: crate::EffectFrameExtent,
) -> Result<(), EffectFloatExecutionError> {
    visit(compiled, inputs, primary_extent, |_| Ok(()))
}

pub(super) fn validate_pixels(
    compiled: &CompiledEffectGraph,
    inputs: &[crate::AuxiliaryFloatInput<'_>],
    primary_extent: crate::EffectFrameExtent,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<(), EffectFloatExecutionError> {
    visit(compiled, inputs, primary_extent, |binding| {
        binding.raster.frame.validate_controlled(&mut || scalar_checkpoint(control))
    })
}

pub(super) fn fingerprint(
    compiled: &CompiledEffectGraph,
    inputs: &[crate::AuxiliaryFloatInput<'_>],
    primary_extent: crate::EffectFrameExtent,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<Option<EffectInputContentFingerprint>, EffectFloatExecutionError> {
    if inputs.is_empty() && compiled.auxiliary_inputs().is_empty() {
        return Ok(None);
    }
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.effect-auxiliary.f32.v2");
    let mut planes = HashMap::new();
    visit(compiled, inputs, primary_extent, |binding| {
        let raster = binding.raster;
        hasher.update(binding.slot.to_le_bytes());
        hasher.update(raster.frame.extent().width().to_le_bytes());
        hasher.update(raster.frame.extent().height().to_le_bytes());
        hasher.update([raster.policy.resolution().identity_code()]);
        for value in raster.transform {
            hasher.update(value.to_bits().to_le_bytes());
        }
        let sampling = raster.frame.sampling();
        let aspect = sampling.sample_aspect_ratio();
        hasher.update(aspect.numerator().to_le_bytes());
        hasher.update(aspect.denominator().to_le_bytes());
        for scale in sampling.render_scale() {
            hasher.update(scale.num.to_le_bytes());
            hasher.update(scale.den.to_le_bytes());
        }
        let pixels = raster.frame.pixels();
        let key = (
            pixels.as_ptr(),
            pixels.len(),
            raster.frame.extent(),
            raster.frame.format(),
        );
        let digest = match planes.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                raster.frame.validate_controlled(&mut || scalar_checkpoint(control))?;
                let mut plane = Sha256::new();
                for chunk in pixels.chunks(4096) {
                    scalar_checkpoint(control)?;
                    for pixel in chunk {
                        for value in pixel {
                            plane.update(value.to_bits().to_le_bytes());
                        }
                    }
                }
                *entry.insert(EffectInputContentFingerprint::from(plane.finalize()))
            }
        };
        hasher.update(digest);
        Ok(())
    })?;
    Ok(Some(hasher.finalize().into()))
}
