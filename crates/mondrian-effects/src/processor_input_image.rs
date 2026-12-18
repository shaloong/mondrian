//! Move an actual producer value into the original input-work path.
use super::*;
use crate::{EffectFloatFrame, EffectFloatImage, EffectFloatImageLayout, EffectFrameExtent};
use std::{result::Result, sync::Arc};

enum ProducerValue {
    Layout(EffectFloatImageLayout),
    Image(EffectFloatImage),
    Region(EffectFloatImageLayout, EffectFloatFrame),
}

impl ProducerValue {
    fn layout(&self) -> EffectFloatImageLayout {
        match self {
            Self::Layout(layout) | Self::Region(layout, _) => *layout,
            Self::Image(image) => image.layout(),
        }
    }
}

struct ProducerImageInput {
    value: ProducerValue,
    time: mondrian_core::TimelineTime,
    roi: EffectPixelRoi,
    frame_seed: i64,
}

impl ProducerImageInput {
    fn new(
        value: ProducerValue,
        request: EffectProcessorInputRequest,
        frame_seed: i64,
    ) -> Result<Self, EffectTemporalExecutionError> {
        let layout = value.layout();
        if layout.support().is_none() {
            return Err(unavailable(
                "producer source has no exact support declaration",
            ));
        }
        let (extent, origin) = layout.raster().unwrap_or((EffectFrameExtent::new(0, 0), [0, 0]));
        let roi = request.region.pixel_roi(extent, origin)?;
        let value = match value {
            ProducerValue::Layout(_) if !roi.is_empty() => {
                return Err(unavailable(
                    "producer layout cannot supply requested pixels",
                ));
            }
            ProducerValue::Image(_) if roi.is_empty() => ProducerValue::Layout(layout),
            ProducerValue::Region(_, ref frame)
                if roi.is_empty()
                    || frame.extent() != EffectFrameExtent::new(roi.width(), roi.height())
                    || frame.format() != layout.format()
                    || frame.sampling() != layout.sampling() =>
            {
                return Err(unavailable(
                    "producer pixels do not match the requested region",
                ));
            }
            value => value,
        };
        Ok(Self { value, time: request.time, roi, frame_seed })
    }

    fn into_tile(
        self,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFrameTileF32, EffectTemporalExecutionError> {
        input_checkpoint(control)?;
        let image = self.image();
        let complete = matches!(&self.value, ProducerValue::Image(_));
        let mut pixels = match self.value {
            ProducerValue::Image(value) => {
                value.into_image().map(|(frame, _)| frame.into_parts().3).unwrap_or_default()
            }
            ProducerValue::Layout(_) => Vec::new(),
            ProducerValue::Region(_, frame) => frame.into_parts().3,
        };
        if complete && image.roi != image.extent.full_frame_roi() {
            let width = image.extent.width() as usize;
            let columns = image.roi.width() as usize;
            for row in 0..image.roi.height() as usize {
                input_checkpoint(control)?;
                let source = (image.roi.y() as usize + row) * width + image.roi.x() as usize;
                // Destinations precede the next source row, so compacting never
                // overwrites unread pixels. Keep the complete admitted capacity.
                pixels.copy_within(source..source + columns, row * columns);
            }
            pixels.truncate(columns * image.roi.height() as usize);
        }
        input_checkpoint(control)?;
        let tile = EffectFrameTileF32::from_shared_with_format(
            image.time,
            image.extent,
            image.sampling,
            image.roi,
            self.frame_seed,
            image.format,
            Arc::new(pixels),
            &mut || control.check().map_err(|_| crate::EffectTemporalFrameProviderError::Canceled),
        );
        // Control latches the exact scheduler stop during the pixel scan.
        // Recover that reason before converting a provider validation error.
        input_checkpoint(control)?;
        tile.map_err(Into::into)
    }
}

impl EffectProcessorInputWork for ProducerImageInput {
    fn image(&self) -> EffectProcessorInputImage {
        let layout = self.value.layout();
        let (extent, origin) = layout.raster().unwrap_or((EffectFrameExtent::new(0, 0), [0, 0]));
        EffectProcessorInputImage {
            time: self.time,
            extent,
            origin,
            roi: self.roi,
            format: layout.format(),
            sampling: layout.sampling(),
            support: EffectProcessorInputSupport::Producer(
                layout.support().expect("construction checked the producer declaration"),
            ),
        }
    }

    fn retained_source_bytes(&self) -> usize {
        match &self.value {
            ProducerValue::Layout(_) => 0,
            ProducerValue::Image(value) => value.retained_bytes(),
            ProducerValue::Region(_, frame) => frame.retained_bytes(),
        }
    }

    fn execute(
        self: Box<Self>,
        resources: &mut EffectProcessorResources<'_>,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFrameTileF32, EffectTemporalExecutionError> {
        let required = held_bytes
            .checked_add(EffectFrameTileF32::backing_owner_bytes())
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        resources.acquire_transient(required).map_err(|error| {
            EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: error.required_bytes,
                budget_bytes: error.available_bytes,
            }
        })?;
        (*self).into_tile(control)
    }
}

impl PreparedEffectProcessorInput {
    /// Use a producer's actual layout for an empty spatial demand (or known
    /// empty output). No pixel work is synthesized. Exact support is required.
    pub fn from_producer_layout(
        layout: EffectFloatImageLayout,
        request: EffectProcessorInputRequest,
        frame_seed: i64,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
    ) -> Result<Self, EffectTemporalExecutionError> {
        Self::from_work(
            ProducerImageInput::new(ProducerValue::Layout(layout), request, frame_seed)?,
            admit,
        )
    }

    /// Move the pixels for the exact clamped request into source work. The layout
    /// describes the complete producer image. The frame contains only the requested
    /// rows and columns, in the same representation and sampling.
    pub fn from_producer_region(
        layout: EffectFloatImageLayout,
        frame: EffectFloatFrame,
        request: EffectProcessorInputRequest,
        frame_seed: i64,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
    ) -> Result<Self, EffectTemporalExecutionError> {
        Self::from_work(
            ProducerImageInput::new(ProducerValue::Region(layout, frame), request, frame_seed)?,
            admit,
        )
    }

    /// Move an actual complete producer result into source work. The producer
    /// must have admitted its pixels before materializing them on the original
    /// resources; this grant accounts for their continued lifetime and work box.
    /// Full coverage moves pixels; partial coverage compacts that same allocation
    /// in place and retains/charges its real capacity. No pixel copy is allocated.
    pub fn from_producer_image(
        image: EffectFloatImage,
        request: EffectProcessorInputRequest,
        frame_seed: i64,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
    ) -> Result<Self, EffectTemporalExecutionError> {
        Self::from_work(
            ProducerImageInput::new(ProducerValue::Image(image), request, frame_seed)?,
            admit,
        )
    }
}

#[cfg(test)]
#[path = "processor_input_image_tests.rs"]
mod tests;
