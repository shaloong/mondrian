//! Immutable author-time payload shared by graph, Float32 and GPU execution.

use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};

use mondrian_core::{ExecutionCancellationToken, ImageSampling};

use crate::{
    mask::MaskShape,
    mask_path_stroke::{
        flatten_token_error, token_checkpoint, ControlledMaskPathStrokeError,
        MaskPathStrokeControls, MaskPathStrokeError, MaskPathStrokeLayout, ScribbleHatch,
        SCRIBBLE_EXTRA_PREPARE_BYTES,
    },
    EffectFrameExtent, StrokeGrade,
};

/// Resolved paths in Clip author order, with no dependency on host IDs or matte properties.
#[derive(Clone, Debug, PartialEq)]
pub struct MaskPathStrokeGeometry {
    shapes: Arc<[MaskShape]>,
    grade: StrokeGrade,
    controls: MaskPathStrokeControls,
    hatch: Option<ScribbleHatch>,
}

impl MaskPathStrokeGeometry {
    pub(crate) fn new(
        shapes: Vec<MaskShape>,
        grade: StrokeGrade,
        controls: MaskPathStrokeControls,
    ) -> Self {
        Self {
            shapes: shapes.into(),
            grade,
            controls,
            hatch: None,
        }
    }

    pub(crate) fn scribble(
        shapes: Vec<MaskShape>,
        grade: StrokeGrade,
        controls: MaskPathStrokeControls,
        hatch: ScribbleHatch,
    ) -> Self {
        Self {
            shapes: shapes.into(),
            grade,
            controls,
            hatch: Some(hatch),
        }
    }

    pub(crate) fn extra_prepare_bytes(&self) -> usize {
        if self.hatch.is_some() {
            SCRIBBLE_EXTRA_PREPARE_BYTES
        } else {
            0
        }
    }

    /// Prepare analytic brush geometry on the actual input pixel grid.
    pub fn prepare(
        &self,
        extent: EffectFrameExtent,
        sampling: ImageSampling,
        cancellation: &ExecutionCancellationToken,
    ) -> Result<MaskPathStrokeLayout, MaskPathStrokeError> {
        self.prepare_controlled(extent, sampling, &mut || token_checkpoint(cancellation))
            .map_err(flatten_token_error)
    }

    pub(crate) fn prepare_controlled<E>(
        &self,
        extent: EffectFrameExtent,
        sampling: ImageSampling,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<MaskPathStrokeLayout, ControlledMaskPathStrokeError<E>> {
        MaskPathStrokeLayout::prepare_with_hatch(
            &self.shapes,
            extent,
            sampling,
            self.grade,
            self.controls,
            self.hatch,
            checkpoint,
        )
    }

    pub(crate) fn is_identity(&self) -> bool {
        if self.hatch.is_some() && self.grade.paint_style() != crate::StrokePaintStyle::OnOriginal {
            return false;
        }
        self.shapes.is_empty()
            || self.grade.is_identity()
            || self.controls.end_percent() <= self.controls.start_percent()
    }

    pub(crate) fn hash_signature(&self, state: &mut impl Hasher) {
        self.shapes.len().hash(state);
        for shape in &*self.shapes {
            crate::graph::shape_variant_hash(shape, state);
        }
        for channel in self.grade.color() {
            channel.to_bits().hash(state);
        }
        self.grade.brush_size().to_bits().hash(state);
        self.grade.brush_hardness().to_bits().hash(state);
        self.grade.opacity().to_bits().hash(state);
        self.grade.paint_style().hash(state);
        self.controls.sequential().hash(state);
        self.controls.start_percent().to_bits().hash(state);
        self.controls.end_percent().to_bits().hash(state);
        self.controls.spacing_percent().to_bits().hash(state);
        if let Some(hatch) = self.hatch {
            "scribble-hatch".hash(state);
            hatch.hash_signature(state);
        }
    }
}
