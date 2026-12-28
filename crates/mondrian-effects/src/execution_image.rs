//! Pixel values and storage for the scalar graph's single compiled schedule.
//! No scheduling, processor ownership, cache, or generation lives here.

use super::{scalar_checkpoint, EffectFloatExecutionError as Error, EffectGraphNodeId};
use crate::processor_residency::FloatProcessorExecution;
use crate::{
    EffectFloatFrame, EffectFloatFrameError, EffectFloatFrameView, EffectFloatImage,
    EffectFloatImageLayout, EffectFrameExtent, EffectImageSupport, EffectProcessorControl,
    EffectValueFormat,
};
use mondrian_core::{ColorFrameAlpha, ImageSampling};
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub(super) enum ScalarImageInput<'a> {
    Viewport(EffectFloatFrameView<'a>),
    Complete(crate::EffectFloatImageView<'a>),
    Layout(EffectFloatImageLayout),
}

impl<'a> ScalarImageInput<'a> {
    pub(super) fn layout(self) -> Result<EffectFloatImageLayout, Error> {
        Ok(match self {
            Self::Viewport(frame) => EffectFloatImageLayout::new(
                Some((frame.extent(), [0, 0])),
                frame.format(),
                frame.sampling(),
            )?,
            Self::Complete(image) => image.layout(),
            Self::Layout(layout) => layout,
        })
    }

    pub(super) fn frame(self) -> Option<EffectFloatFrameView<'a>> {
        match self {
            Self::Viewport(frame) => Some(frame),
            Self::Complete(image) => image.frame(),
            Self::Layout(_) => None,
        }
    }
}

pub(super) enum ScalarImageJoin {
    Blend {
        opacity: f32,
        mode: mondrian_core::types::BlendMode,
        seed: i64,
    },
    Mask {
        invert: bool,
        op: crate::mask::MaskOp,
    },
    Masks(crate::MaskCombineMode),
    Matte {
        amount: f32,
    },
}

/// Align by signed raster coordinates, then use the original pixel algebra.
/// Inputs are read in place; only the destination can require new backing.
#[allow(clippy::too_many_arguments)]
pub(super) fn join(
    buffers: &mut ScalarImageBuffers,
    mut images: Vec<EffectFloatImage>,
    kind: ScalarImageJoin,
    nominal: EffectFrameExtent,
    scope: &mut FloatProcessorExecution<'_>,
    peak: &mut usize,
    control: &mut EffectProcessorControl<'_>,
) -> Result<EffectFloatImage, Error> {
    if !matches!(kind, ScalarImageJoin::Blend { .. }) {
        let mut live =
            images.iter().fold(0usize, |n, image| n.saturating_add(image.retained_bytes()));
        let mut converted = Vec::with_capacity(images.len());
        for image in images {
            live -= image.retained_bytes();
            let image = buffers.tighten(image, live, scope, peak, control)?;
            let image = straight_coverage(image, crate::EffectAlphaConsumer::AlphaMask)?;
            live = live.saturating_add(image.retained_bytes());
            converted.push(image);
        }
        images = converted;
    }
    let base = images.remove(0);
    let target = join_layout(
        base.layout(),
        images.iter().map(EffectFloatImage::layout),
        &kind,
        control,
    )?;
    if matches!(kind, ScalarImageJoin::Blend { opacity, .. } if opacity == 0.) {
        for image in images {
            buffers.release(image);
        }
        return Ok(base);
    }
    let alpha = target.format().alpha();
    let extra = images.iter().fold(0usize, |n, image| n.saturating_add(image.retained_bytes()));
    let base = buffers.reframe(base, target, extra, scope, peak, control)?;
    let output_format = base.layout().format().with_alpha(alpha);
    let output = map_frame(base, output_format, |mut frame| {
        let (_, origin) = target.raster().expect("nonempty destination");
        let width = frame.width() as usize;
        let region = crate::adjustment::EffectRasterRegion::complete_image(
            nominal.width(),
            nominal.height(),
            origin,
            frame.width(),
            frame.height(),
        );
        if let ScalarImageJoin::Blend { opacity, mode, seed } = kind {
            let incoming = frame.alpha();
            crate::float_frame::blend_float_samples_controlled(
                frame.pixels_mut(),
                incoming,
                alpha_on_layout(images[0].layout(), target)?,
                opacity,
                mode,
                |index| {
                    let x = i64::from(origin[0]) + (index % width) as i64;
                    let y = i64::from(origin[1]) + (index / width) as i64;
                    let seed = super::effect_graph_dither_seed(
                        region.global_row_start(index / width).wrapping_add((index % width) as u64)
                            as u32,
                        seed,
                    );
                    (sample(&images[0], x, y), seed)
                },
                &mut || scalar_checkpoint(control),
            )?;
        } else if images.iter().all(|image| image.layout().raster() == target.raster()) {
            // Non-blend inputs were tightened to their supported enclosure.
            // Identical rasters therefore address identical samples, including
            // a signed origin. Keep the original contiguous kernels for this
            // common case; unequal domains still use transparent coordinate reads.
            let right = images[0].image().expect("aligned nonempty input").0.pixels();
            match kind {
                ScalarImageJoin::Mask { invert, op } => {
                    super::apply_alpha_mask_f32_region_controlled(
                        frame.pixels_mut(),
                        right,
                        invert,
                        op,
                        &mut || scalar_checkpoint(control),
                    )?
                }
                ScalarImageJoin::Masks(op) => super::combine_alpha_masks_f32_controlled(
                    frame.pixels_mut(),
                    right,
                    op,
                    &mut || scalar_checkpoint(control),
                )?,
                ScalarImageJoin::Matte { amount } => super::matte_mix_f32_controlled(
                    frame.pixels_mut(),
                    right,
                    images[1].image().expect("aligned nonempty matte").0.pixels(),
                    amount,
                    &mut || scalar_checkpoint(control),
                )?,
                ScalarImageJoin::Blend { .. } => unreachable!(),
            }
        } else {
            for (index, destination) in frame.pixels_mut().iter_mut().enumerate() {
                if index % 4096 == 0 {
                    scalar_checkpoint(control)?;
                }
                let x = i64::from(origin[0]) + (index % width) as i64;
                let y = i64::from(origin[1]) + (index / width) as i64;
                let right = sample(&images[0], x, y);
                match kind {
                    ScalarImageJoin::Mask { invert, op } => {
                        destination[3] =
                            super::apply_mask_coverage(destination[3], right[3], invert, op);
                    }
                    ScalarImageJoin::Masks(op) => {
                        destination[3] = super::combine_mask_coverage(destination[3], right[3], op);
                    }
                    ScalarImageJoin::Matte { amount } => {
                        let matte = sample(&images[1], x, y);
                        super::matte_mix_f32_in_place(
                            std::slice::from_mut(destination),
                            std::slice::from_ref(&right),
                            std::slice::from_ref(&matte),
                            amount,
                        );
                    }
                    ScalarImageJoin::Blend { .. } => unreachable!(),
                }
            }
        }
        frame.set_format_after_write(output_format);
        frame.view().validate_controlled(&mut || scalar_checkpoint(control))?;
        Ok(frame)
    })?;
    for image in images {
        buffers.release(image);
    }
    Ok(output)
}

/// The node schedule and input-use counts are shared by all three actions.
#[derive(Clone, Copy)]
pub(super) enum ScalarImageMode<'a> {
    Viewport(&'a [crate::AuxiliaryFloatInput<'a>]),
    Complete(&'a [crate::AuxiliaryFloatInput<'a>]),
    Layout(&'a [crate::AuxiliaryFloatLayout]),
}

/// Borrowed source pixels stay charged to their caller. Owned images enter
/// this schedule's buffer ledger. A layout carries no raster samples.
pub(super) enum ScalarImageValue<'a> {
    Image(EffectFloatImage),
    Borrowed(crate::EffectFloatImageView<'a>),
    Layout(EffectFloatImageLayout),
}

impl<'a> ScalarImageValue<'a> {
    pub(super) fn layout(&self) -> EffectFloatImageLayout {
        match self {
            Self::Image(image) => image.layout(),
            Self::Borrowed(image) => image.layout(),
            Self::Layout(layout) => *layout,
        }
    }

    pub(super) fn retained_bytes(&self) -> usize {
        match self {
            Self::Image(image) => image.retained_bytes(),
            Self::Borrowed(_) | Self::Layout(_) => 0,
        }
    }

    pub(super) fn image_view(&self) -> Option<crate::EffectFloatImageView<'_>> {
        match self {
            Self::Image(image) => Some(image.view()),
            Self::Borrowed(image) => Some(*image),
            Self::Layout(_) => None,
        }
    }
}

pub(super) fn with_format(
    layout: EffectFloatImageLayout,
    format: EffectValueFormat,
) -> Result<EffectFloatImageLayout, Error> {
    let mapped = EffectFloatImageLayout::new(layout.raster(), format, layout.sampling())?;
    Ok(if let Some(support) = layout.support() {
        mapped.with_support(support)?
    } else {
        mapped
    })
}

pub(super) fn tightened_layout(
    layout: EffectFloatImageLayout,
) -> Result<EffectFloatImageLayout, Error> {
    let target = EffectFloatImageLayout::new(
        bounds(layout)?.map(raster).transpose()?,
        layout.format(),
        layout.sampling(),
    )?;
    Ok(if let Some(support) = layout.support() {
        target.with_support(support)?
    } else {
        target
    })
}

pub(super) fn with_frame(
    layout: EffectFloatImageLayout,
    frame: Option<EffectFloatFrame>,
) -> Result<EffectFloatImage, Error> {
    let value = if let Some(frame) = frame {
        let (_, origin) = layout.raster().ok_or(EffectFloatFrameError::ExtentOverflow)?;
        EffectFloatImage::from_frame(frame, origin)?
    } else {
        EffectFloatImage::empty(layout.format(), layout.sampling())?
    };
    Ok(if let Some(support) = layout.support() {
        value.with_support(support)?
    } else {
        value
    })
}

/// Change sample representation while retaining the producer's sole geometry.
pub(super) fn map_frame(
    image: EffectFloatImage,
    empty_format: EffectValueFormat,
    transform: impl FnOnce(EffectFloatFrame) -> Result<EffectFloatFrame, Error>,
) -> Result<EffectFloatImage, Error> {
    let layout = image.layout();
    if let Some((frame, _)) = image.into_image() {
        with_frame(layout, Some(transform(frame)?))
    } else {
        let empty = EffectFloatImageLayout::new(None, empty_format, layout.sampling())?;
        let empty = if let Some(support) = layout.support() {
            empty.with_support(support)?
        } else {
            empty
        };
        with_frame(empty, None)
    }
}

pub(super) fn straight_coverage(
    image: EffectFloatImage,
    consumer: crate::EffectAlphaConsumer,
) -> Result<EffectFloatImage, Error> {
    let format = coverage_layout(image.layout())?.format();
    map_frame(image, format, |frame| {
        Ok(crate::materialize_straight_coverage(frame, consumer)?)
    })
}

pub(super) fn coverage_layout(
    layout: EffectFloatImageLayout,
) -> Result<EffectFloatImageLayout, Error> {
    let format = layout.format();
    let alpha = if format.alpha() == ColorFrameAlpha::Opaque {
        ColorFrameAlpha::Opaque
    } else {
        ColorFrameAlpha::StraightCoverage
    };
    with_format(layout, format.with_alpha(alpha))
}

pub(super) fn bounds(layout: EffectFloatImageLayout) -> Result<Option<[i64; 4]>, Error> {
    if let Some(support) = layout.support() {
        return Ok(support.raster_bounds()?);
    }
    Ok(layout.raster().map(|(extent, [x, y])| {
        [
            i64::from(x),
            i64::from(y),
            i64::from(x) + i64::from(extent.width()),
            i64::from(y) + i64::from(extent.height()),
        ]
    }))
}

pub(super) fn raster(rect: [i64; 4]) -> Result<(EffectFrameExtent, [i32; 2]), Error> {
    let overflow = || Error::FrameContract(EffectFloatFrameError::ExtentOverflow);
    let extent = EffectFrameExtent::new(
        u32::try_from(rect[2].checked_sub(rect[0]).ok_or_else(overflow)?)
            .map_err(|_| overflow())?,
        u32::try_from(rect[3].checked_sub(rect[1]).ok_or_else(overflow)?)
            .map_err(|_| overflow())?,
    );
    let origin = [
        i32::try_from(rect[0]).map_err(|_| overflow())?,
        i32::try_from(rect[1]).map_err(|_| overflow())?,
    ];
    Ok((extent, origin))
}

/// The host owns this rectangular staging grid, so its enclosure is explicit.
/// Native/other producers keep their own enclosure policy instead of using this.
pub(super) fn rectangular_support(
    extent: EffectFrameExtent,
    origin: [i32; 2],
    nominal: EffectFrameExtent,
    sampling: ImageSampling,
) -> Result<EffectImageSupport, Error> {
    Ok(EffectImageSupport::rectangular_raster(
        extent, origin, nominal, sampling,
    )?)
}

pub(super) fn sample(image: &EffectFloatImage, x: i64, y: i64) -> [f32; 4] {
    let Some((frame, origin)) = image.image() else {
        return [0.; 4];
    };
    // Metadata has already been admitted; an unknown support does not invent one.
    let Some([left, top, right, bottom]) = bounds(image.layout()).expect("validated image support")
    else {
        return [0.; 4];
    };
    if x < left || x >= right || y < top || y >= bottom {
        return [0.; 4];
    }
    frame.pixels()[(y - i64::from(origin[1])) as usize * frame.width() as usize
        + (x - i64::from(origin[0])) as usize]
}

/// A finite graph join evaluates the rectangular union, with transparent samples
/// outside each entering image. Unknown continuous support stays unknown.
pub(super) fn union_layout(
    first: EffectFloatImageLayout,
    rest: impl IntoIterator<Item = EffectFloatImageLayout>,
    format: EffectValueFormat,
) -> Result<EffectFloatImageLayout, Error> {
    let mut rect: Option<[i64; 4]> = None;
    let mut support: Option<EffectImageSupport> = None;
    let mut unknown = false;
    for layout in std::iter::once(first).chain(rest) {
        if layout.sampling() != first.sampling() {
            return Err(EffectFloatFrameError::SamplingMismatch {
                expected: first.sampling(),
                actual: layout.sampling(),
            }
            .into());
        }
        let Some(b) = bounds(layout)? else {
            continue;
        };
        rect = Some(match rect {
            None => b,
            Some(a) => [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ],
        });
        if let Some(next) = layout.support() {
            support = Some(if let Some(old) = support {
                let next =
                    next.rebase_raster_reference(old.raster_reference(), layout.sampling())?;
                let a = old.continuous_region();
                let b = next.continuous_region();
                let p = old.pixel_region();
                let q = next.pixel_region();
                EffectImageSupport::new(
                    [
                        a[0].min(b[0]),
                        a[1].min(b[1]),
                        a[2].max(b[2]),
                        a[3].max(b[3]),
                    ],
                    [
                        p[0].min(q[0]),
                        p[1].min(q[1]),
                        p[2].max(q[2]),
                        p[3].max(q[3]),
                    ],
                    old.raster_reference(),
                )?
            } else {
                next
            });
        } else {
            unknown = true;
        }
    }
    let layout =
        EffectFloatImageLayout::new(rect.map(raster).transpose()?, format, first.sampling())?;
    let support = support.or_else(|| {
        if rect.is_none() {
            first.support()
        } else {
            None
        }
    });
    Ok(if !unknown {
        if let Some(support) = support {
            layout.with_support(support)?
        } else {
            layout
        }
    } else {
        layout
    })
}

/// The same geometry and alpha laws serve actual pixel joins and metadata
/// queries. Callers have already tightened/normalized non-blend operands.
pub(super) fn join_layout(
    first: EffectFloatImageLayout,
    rest: impl Iterator<Item = EffectFloatImageLayout> + Clone,
    kind: &ScalarImageJoin,
    control: &mut EffectProcessorControl<'_>,
) -> Result<EffectFloatImageLayout, Error> {
    let target = union_layout(first, rest.clone(), first.format())?;
    let alpha = if let ScalarImageJoin::Blend { opacity, mode, .. } = kind {
        let source = rest.clone().next().ok_or_else(|| {
            super::unsupported_float_graph_node(EffectGraphNodeId(0), "missing_overlay")
        })?;
        if source.format().domain() != first.format().domain() {
            return Err(EffectFloatFrameError::FormatMismatch {
                expected: first.format(),
                actual: source.format(),
            }
            .into());
        }
        let alpha = crate::float_frame::blend_float_samples_controlled(
            &mut [],
            alpha_on_layout(first, target)?,
            alpha_on_layout(source, target)?,
            *opacity,
            *mode,
            |_| ([0.; 4], 0),
            &mut || scalar_checkpoint(control),
        )?;
        if *opacity == 0. {
            return Ok(first);
        }
        alpha
    } else {
        ColorFrameAlpha::StraightCoverage
    };
    with_format(target, first.format().with_alpha(alpha))
}

/// Opaque is a statement about addressed samples, not transparent image exterior.
pub(super) fn alpha_on_layout(
    image: EffectFloatImageLayout,
    target: EffectFloatImageLayout,
) -> Result<ColorFrameAlpha, Error> {
    let alpha = image.format().alpha();
    if alpha != ColorFrameAlpha::Opaque {
        return Ok(alpha);
    }
    Ok(if bounds(image)? == bounds(target)? {
        alpha
    } else {
        ColorFrameAlpha::StraightCoverage
    })
}

pub(super) struct ScalarImageBuffers<'a> {
    pub(super) outputs: HashMap<EffectGraphNodeId, ScalarImageValue<'a>>,
    pool: Vec<Vec<[f32; 4]>>,
    budgeted: bool,
    metadata_bytes: usize,
}

impl<'a> ScalarImageBuffers<'a> {
    pub(super) fn new(count: usize, budgeted: bool, metadata_bytes: usize) -> Result<Self, Error> {
        let mut outputs = HashMap::new();
        outputs
            .try_reserve(count)
            .map_err(|_| EffectFloatFrameError::AllocationUnavailable {
                required_bytes: Self::layout_working_bytes(count, 0),
            })?;
        Ok(Self {
            outputs,
            pool: Vec::new(),
            budgeted,
            metadata_bytes,
        })
    }

    /// Conservative logical policy for the value/use tables and bounded node
    /// operands. It is not a measurement of allocator or whole-process heap use.
    pub(super) fn layout_working_bytes(nodes: usize, uses: usize) -> usize {
        nodes
            .saturating_mul(
                std::mem::size_of::<(EffectGraphNodeId, ScalarImageValue)>().saturating_mul(4),
            )
            .saturating_add(uses.saturating_mul(
                std::mem::size_of::<(EffectGraphNodeId, usize)>().saturating_mul(4),
            ))
    }
    pub(super) fn bytes(&self) -> usize {
        self.metadata_bytes.saturating_add(
            self.outputs
                .values()
                .fold(0usize, |sum, value| {
                    sum.saturating_add(value.retained_bytes())
                })
                .saturating_add(self.pool.iter().fold(0usize, |sum, storage| {
                    sum.saturating_add(
                        storage.capacity().saturating_mul(std::mem::size_of::<[f32; 4]>()),
                    )
                })),
        )
    }
    pub(super) fn admit(
        &mut self,
        extra: usize,
        scope: &mut FloatProcessorExecution<'_>,
        peak: &mut usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<(), Error> {
        scalar_checkpoint(control)?;
        let feedback = scope.feedback_bytes(control);
        while self.budgeted
            && self.bytes().saturating_add(extra).saturating_add(feedback) > scope.working_bytes
            && !self.pool.is_empty()
        {
            self.pool.pop();
        }
        let required = self.bytes().saturating_add(extra).saturating_add(feedback);
        if self.budgeted && required > scope.working_bytes {
            return Err(Error::WorkingSetBudgetExceeded {
                required_bytes: required,
                budget_bytes: scope.working_bytes,
            });
        }
        let working = if self.budgeted {
            scope.admit_working(required)?
        } else {
            required
        };
        *peak = (*peak).max(working);
        Ok(())
    }
    pub(super) fn allocate(
        &mut self,
        len: usize,
        extra: usize,
        scope: &mut FloatProcessorExecution<'_>,
        peak: &mut usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Vec<[f32; 4]>, Error> {
        let mut storage = self.reserve(len, extra, scope, peak, control)?;
        while storage.len() < len {
            scalar_checkpoint(control)?;
            storage.resize(len.min(storage.len().saturating_add(4096)), [0.; 4]);
        }
        Ok(storage)
    }

    /// Admit capacity before allocation. A caller that writes every sample can
    /// extend this empty Vec directly, without a second full-image zero write.
    fn reserve(
        &mut self,
        len: usize,
        extra: usize,
        scope: &mut FloatProcessorExecution<'_>,
        peak: &mut usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Vec<[f32; 4]>, Error> {
        let bytes = len
            .checked_mul(std::mem::size_of::<[f32; 4]>())
            .filter(|bytes| *bytes <= isize::MAX as usize)
            .ok_or(EffectFloatFrameError::ExtentOverflow)?;
        let index = self
            .pool
            .iter()
            .enumerate()
            .filter(|(_, s)| s.capacity() >= len)
            .min_by_key(|(_, s)| s.capacity())
            .map(|(i, _)| i);
        let mut storage = index.map(|i| self.pool.swap_remove(i)).unwrap_or_default();
        storage.clear();
        // No reallocating a live old backing: unused small buffers remain
        // optional pool storage and are released by admission before new backing.
        self.admit(
            extra.saturating_add(
                storage.capacity().max(len).saturating_mul(std::mem::size_of::<[f32; 4]>()),
            ),
            scope,
            peak,
            control,
        )?;
        storage
            .try_reserve_exact(len.saturating_sub(storage.len()))
            .map_err(|_| EffectFloatFrameError::AllocationUnavailable { required_bytes: bytes })?;
        self.admit(
            extra
                .saturating_add(storage.capacity().saturating_mul(std::mem::size_of::<[f32; 4]>())),
            scope,
            peak,
            control,
        )?;
        Ok(storage)
    }
    pub(super) fn duplicate(
        &mut self,
        input: ScalarImageInput<'_>,
        extra: usize,
        scope: &mut FloatProcessorExecution<'_>,
        peak: &mut usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFloatImage, Error> {
        if matches!(input, ScalarImageInput::Layout(_)) {
            return Err(super::unsupported_float_graph_node(
                EffectGraphNodeId(0),
                "layout_has_no_pixels",
            ));
        }
        let layout = input.layout()?;
        let frame = if let Some(frame) = input.frame() {
            let mut pixels = self.reserve(frame.pixels().len(), extra, scope, peak, control)?;
            for source in frame.pixels().chunks(4096) {
                scalar_checkpoint(control)?;
                pixels.extend_from_slice(source);
            }
            Some(EffectFloatFrame::from_validated_parts(
                frame.extent(),
                frame.format(),
                frame.sampling(),
                pixels,
            ))
        } else {
            None
        };
        with_frame(layout, frame)
    }
    pub(super) fn take(
        &mut self,
        uses: &mut HashMap<EffectGraphNodeId, usize>,
        id: EffectGraphNodeId,
        extra: usize,
        scope: &mut FloatProcessorExecution<'_>,
        peak: &mut usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFloatImage, Error> {
        let value = self.take_value(uses, id, extra, scope, peak, control)?;
        self.materialize(value, id, extra, scope, peak, control)
    }

    pub(super) fn materialize(
        &mut self,
        value: ScalarImageValue<'a>,
        id: EffectGraphNodeId,
        extra: usize,
        scope: &mut FloatProcessorExecution<'_>,
        peak: &mut usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFloatImage, Error> {
        match value {
            ScalarImageValue::Image(image) => Ok(image),
            ScalarImageValue::Borrowed(image) => self.duplicate(
                ScalarImageInput::Complete(image),
                extra,
                scope,
                peak,
                control,
            ),
            ScalarImageValue::Layout(_) => Err(super::unsupported_float_graph_node(
                id,
                "layout_has_no_pixels",
            )),
        }
    }

    pub(super) fn take_layout(
        &mut self,
        uses: &mut HashMap<EffectGraphNodeId, usize>,
        id: EffectGraphNodeId,
        scope: &mut FloatProcessorExecution<'_>,
        peak: &mut usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFloatImageLayout, Error> {
        match self.take_value(uses, id, 0, scope, peak, control)? {
            ScalarImageValue::Layout(layout) => Ok(layout),
            ScalarImageValue::Image(_) | ScalarImageValue::Borrowed(_) => Err(
                super::unsupported_float_graph_node(id, "expected_layout_value"),
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn take_value(
        &mut self,
        uses: &mut HashMap<EffectGraphNodeId, usize>,
        id: EffectGraphNodeId,
        extra: usize,
        scope: &mut FloatProcessorExecution<'_>,
        peak: &mut usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<ScalarImageValue<'a>, Error> {
        let remaining = uses
            .get_mut(&id)
            .filter(|n| **n > 0)
            .ok_or(Error::MissingOutput { node_id: id })?;
        *remaining -= 1;
        let value = self.outputs.remove(&id).ok_or(Error::MissingOutput { node_id: id })?;
        if *remaining == 0 {
            return Ok(value);
        }
        let copy = match &value {
            ScalarImageValue::Layout(layout) => ScalarImageValue::Layout(*layout),
            ScalarImageValue::Borrowed(image) => ScalarImageValue::Borrowed(*image),
            ScalarImageValue::Image(image) => ScalarImageValue::Image(self.duplicate(
                ScalarImageInput::Complete(image.view()),
                extra.saturating_add(image.retained_bytes()),
                scope,
                peak,
                control,
            )?),
        };
        self.outputs.insert(id, value);
        Ok(copy)
    }
    pub(super) fn release(&mut self, image: EffectFloatImage) {
        if let Some((frame, _)) = image.into_image() {
            let mut storage = frame.into_parts().3;
            storage.clear();
            self.pool.push(storage);
        }
    }
    /// Retain only producer-supported pixels for local kernels. Padding must not
    /// become a blur edge, hidden RGB, or an input to a nonlinear color transform.
    pub(super) fn tighten(
        &mut self,
        image: EffectFloatImage,
        extra: usize,
        scope: &mut FloatProcessorExecution<'_>,
        peak: &mut usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFloatImage, Error> {
        let target = tightened_layout(image.layout())?;
        self.reframe(image, target, extra, scope, peak, control)
    }
    pub(super) fn reframe(
        &mut self,
        image: EffectFloatImage,
        target: EffectFloatImageLayout,
        extra: usize,
        scope: &mut FloatProcessorExecution<'_>,
        peak: &mut usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFloatImage, Error> {
        let old = image.layout();
        if target.raster() == old.raster() && bounds(old)? == bounds(target)? {
            return with_frame(target, image.into_image().map(|(frame, _)| frame));
        }
        let Some((extent, [x, y])) = target.raster() else {
            return with_frame(target, None);
        };
        let alpha = alpha_on_layout(old, target)?;
        let len = (extent.width() as usize)
            .checked_mul(extent.height() as usize)
            .ok_or(EffectFloatFrameError::ExtentOverflow)?;
        let mut pixels = self.reserve(
            len,
            extra.saturating_add(image.retained_bytes()),
            scope,
            peak,
            control,
        )?;
        for row in 0..extent.height() {
            for column in (0..extent.width()).step_by(4096) {
                scalar_checkpoint(control)?;
                let end = column.saturating_add(4096).min(extent.width());
                pixels.extend((column..end).map(|column| {
                    sample(
                        &image,
                        i64::from(x) + i64::from(column),
                        i64::from(y) + i64::from(row),
                    )
                }));
            }
        }
        let frame = EffectFloatFrame::from_validated_parts(
            extent,
            old.format().with_alpha(alpha),
            old.sampling(),
            pixels,
        );
        self.release(image);
        with_frame(target, Some(frame))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format() -> EffectValueFormat {
        EffectValueFormat::new(
            crate::EffectWorkingPrecision::Float32,
            crate::EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightFloat,
        )
    }

    #[test]
    fn layout_union_preserves_signed_support_unknown_and_sampling_contracts() {
        let sampling = ImageSampling::UNIT_SQUARE;
        let left = EffectFloatImageLayout::new(
            Some((EffectFrameExtent::new(4, 4), [-4, 0])),
            format(),
            sampling,
        )
        .unwrap()
        .with_support(EffectImageSupport::new([-4., 0., 0., 4.], [-4, 0, 0, 4], [0, 4]).unwrap())
        .unwrap();
        let right = EffectFloatImageLayout::new(
            Some((EffectFrameExtent::new(4, 4), [2, 2])),
            format(),
            sampling,
        )
        .unwrap()
        .with_support(EffectImageSupport::new([2., -2., 6., 2.], [2, -2, 6, 2], [0, 4]).unwrap())
        .unwrap();
        let union = union_layout(left, [right], format()).unwrap();
        assert_eq!(
            union.raster(),
            Some((EffectFrameExtent::new(10, 6), [-4, 0]))
        );
        let support = union.support().unwrap();
        assert_eq!(support.continuous_region(), [-4., -2., 6., 4.]);
        assert_eq!(support.pixel_region(), [-4, -2, 6, 4]);
        assert_eq!(support.raster_reference(), [0, 4]);
        assert_eq!(union.format(), format());
        assert_eq!(union.sampling(), sampling);

        let unknown = EffectFloatImageLayout::new(right.raster(), format(), sampling).unwrap();
        let union_unknown = union_layout(left, [unknown], format()).unwrap();
        assert_eq!(union_unknown.raster(), union.raster());
        assert!(
            union_unknown.support().is_none(),
            "unknown support cannot become known"
        );
        let other_grid = ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(2, 1).unwrap(),
            [mondrian_core::Rational::new(1, 1); 2],
        )
        .unwrap();
        let incompatible =
            EffectFloatImageLayout::new(right.raster(), format(), other_grid).unwrap();
        assert!(matches!(
            union_layout(left, [incompatible], format()),
            Err(Error::FrameContract(
                EffectFloatFrameError::SamplingMismatch { .. }
            ))
        ));
        let empty = EffectFloatImageLayout::new(None, format(), sampling).unwrap();
        assert_eq!(
            union_layout(empty, [empty], format()).unwrap().raster(),
            None
        );
    }

    #[test]
    fn large_layout_union_needs_no_pixel_backing() {
        // The layouts describe hundreds of MiB, but this operation receives no
        // frame or image owner and must need no pixel storage to determine bounds.
        let extent = EffectFrameExtent::new(4096, 4096);
        let large = EffectFloatImageLayout::new(
            Some((extent, [-16, -8])),
            format(),
            ImageSampling::UNIT_SQUARE,
        )
        .unwrap();
        let small = EffectFloatImageLayout::new(
            Some((EffectFrameExtent::new(3, 5), [7, -11])),
            format(),
            ImageSampling::UNIT_SQUARE,
        )
        .unwrap();
        assert_eq!(
            union_layout(large, [small], format()).unwrap().raster(),
            Some((
                EffectFrameExtent::new(extent.width(), extent.height() + 3),
                [-16, -11]
            ))
        );
    }
}
