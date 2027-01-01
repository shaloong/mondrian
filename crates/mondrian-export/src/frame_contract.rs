//! Typed storage contract for frames crossing the FFmpeg raw-video pipe.
//!
//! Renderer execution precision and pipe sample representation are related but
//! distinct facts. In particular, a renderer `Rgba32Float` texture preserves
//! the precision needed for an encoded 16-bit UNORM pipe; that does not
//! make `rgba64le` a floating-point format.

use half::f16;
use mondrian_core::ColorFrameAlpha;
use mondrian_renderer::GpuColorFrameTextureFormat;
use mondrian_timeline::sequence::DeliveryBitDepth;

/// Exact sample representation and layout of one FFmpeg raw-video frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFrameContract {
    /// Interleaved encoded RGBA with four 8-bit unsigned-normalized channels.
    EncodedRgba8Unorm,
    /// Interleaved encoded RGBA with four little-endian 16-bit
    /// unsigned-normalized channels.
    EncodedRgba16Unorm,
    /// Interleaved true IEEE-754 binary16 RGBA master samples.
    FloatMasterRgba16,
    /// Planar true IEEE-754 binary32 GBR+A master samples.
    ///
    /// FFmpeg names this layout `gbrapf32le`; planes are ordered G, B, R, A.
    FloatMasterRgba32,
    /// Opaque planar IEEE-754 binary32 samples in FFmpeg's G, B, R order.
    FloatMasterRgb32,
}

/// Failure to materialize or inspect an exact export pipe frame.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExportFramePackingError {
    /// The encoder frame cannot fit in the currently available address space or memory.
    #[error("Not enough memory for an export frame ({bytes} bytes). Free memory and retry.")]
    InsufficientMemory {
        /// Required size of the packed frame.
        bytes: usize,
    },
    /// An interleaved input did not contain a complete number of RGBA pixels.
    #[error("export RGBA component count {components} is not divisible by four")]
    InvalidRgbaComponentCount {
        /// Number of supplied components.
        components: usize,
    },
    /// Packed bytes did not contain a complete number of pixels for the
    /// selected frame contract.
    #[error(
        "export pipe byte count {bytes} is not divisible by {bytes_per_pixel} bytes per pixel"
    )]
    InvalidPipeByteCount {
        /// Number of supplied bytes.
        bytes: usize,
        /// Exact storage bytes per pixel for the selected contract.
        bytes_per_pixel: usize,
    },
    /// A float output sample was NaN or infinite.
    #[error("export float component {component_index} is not finite")]
    NonFiniteComponent {
        /// Component index in interleaved RGBA order.
        component_index: usize,
    },
    /// A finite Float32 sample cannot be represented as finite Float16.
    #[error("export float component {component_index} exceeds the finite Float16 range")]
    Float16OutOfRange {
        /// Component index in interleaved RGBA order.
        component_index: usize,
    },
    /// A float master carried coverage outside the normalized alpha domain.
    #[error("export float alpha component {component_index} is outside [0, 1]")]
    AlphaOutOfRange {
        /// Component index in interleaved RGBA order.
        component_index: usize,
    },
    /// An opaque RGB pipe cannot discard a non-opaque alpha channel.
    #[error("opaque export pipe received non-opaque alpha at component {component_index}")]
    NonOpaqueAlpha {
        /// Component index in interleaved RGBA order.
        component_index: usize,
    },
    /// A mapped RGBA32F readback does not contain every complete image row.
    #[error("export RGBA32F readback row layout or byte count is invalid")]
    InvalidRgba32FloatReadback,
}

impl ExportFrameContract {
    /// Select the encoded pipe representation for an admitted codec sample
    /// depth.
    ///
    /// Ten- and twelve-bit codecs consume a 16-bit UNORM staging pipe. They do
    /// not implicitly select a floating-point master contract.
    pub const fn from_bit_depth(bit_depth: DeliveryBitDepth) -> Self {
        match bit_depth {
            DeliveryBitDepth::Eight => Self::EncodedRgba8Unorm,
            DeliveryBitDepth::Ten | DeliveryBitDepth::Twelve => Self::EncodedRgba16Unorm,
        }
    }

    /// GPU output-boundary texture used before pipe serialization.
    ///
    /// `EncodedRgba16Unorm` uses an `Rgba32Float` render target. Float16
    /// cannot represent every 12- or 16-bit normalized code value; retaining
    /// Float32 avoids that extra rounding before the explicit UNORM pack.
    pub const fn gpu_boundary_texture_format(self) -> GpuColorFrameTextureFormat {
        match self {
            Self::EncodedRgba8Unorm => GpuColorFrameTextureFormat::Rgba8Unorm,
            Self::FloatMasterRgba16 => GpuColorFrameTextureFormat::Rgba16Float,
            Self::EncodedRgba16Unorm | Self::FloatMasterRgba32 | Self::FloatMasterRgb32 => {
                GpuColorFrameTextureFormat::Rgba32Float
            }
        }
    }

    /// FFmpeg input pixel format for this exact raw-video byte layout.
    pub const fn ffmpeg_pix_fmt(self) -> &'static str {
        match self {
            Self::EncodedRgba8Unorm => "rgba",
            Self::EncodedRgba16Unorm => "rgba64le",
            Self::FloatMasterRgba16 => "rgbaf16le",
            Self::FloatMasterRgba32 => "gbrapf32le",
            Self::FloatMasterRgb32 => "gbrpf32le",
        }
    }

    /// Exact storage bytes per pixel in this pipe.
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::EncodedRgba8Unorm => 4,
            Self::EncodedRgba16Unorm | Self::FloatMasterRgba16 => 8,
            Self::FloatMasterRgba32 => 16,
            Self::FloatMasterRgb32 => 12,
        }
    }

    /// Canvas byte length for the supplied dimensions.
    pub fn canvas_len(self, width: u32, height: u32) -> usize {
        width as usize * height as usize * self.bytes_per_pixel()
    }

    pub(crate) fn prepare_canvas(
        self,
        canvas: &mut Vec<u8>,
        width: u32,
        height: u32,
    ) -> Result<(), ExportFramePackingError> {
        let bytes = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(self.bytes_per_pixel());
        resize_frame(canvas, bytes)
    }

    /// Whether serialization requires the renderer's encoded-float output
    /// boundary rather than an RGBA8 boundary.
    pub const fn requires_float_output_boundary(self) -> bool {
        !matches!(self, Self::EncodedRgba8Unorm)
    }

    /// Whether the pipe stores true floating-point master samples.
    pub const fn is_float_master(self) -> bool {
        matches!(
            self,
            Self::FloatMasterRgba16 | Self::FloatMasterRgba32 | Self::FloatMasterRgb32
        )
    }

    /// Whether finite input components are clamped to `[0, 1]` during packing.
    pub const fn clamps_to_normalized_range(self) -> bool {
        matches!(self, Self::EncodedRgba8Unorm | Self::EncodedRgba16Unorm)
    }

    /// Pack interleaved RGBA8 values into this contract's exact pipe layout.
    pub fn pack_rgba8(self, rgba: &[u8]) -> Result<Vec<u8>, ExportFramePackingError> {
        validate_rgba_component_count(rgba.len())?;
        match self {
            Self::EncodedRgba8Unorm => Ok(rgba.to_vec()),
            Self::EncodedRgba16Unorm => {
                let mut out = Vec::with_capacity(rgba.len() * 2);
                for channel in rgba {
                    out.extend_from_slice(&u16::from(*channel).saturating_mul(257).to_le_bytes());
                }
                Ok(out)
            }
            Self::FloatMasterRgba16 => {
                let mut out = Vec::with_capacity(rgba.len() * 2);
                for channel in rgba {
                    out.extend_from_slice(
                        &f16::from_f32(f32::from(*channel) / 255.0).to_le_bytes(),
                    );
                }
                Ok(out)
            }
            Self::FloatMasterRgba32 => Ok(pack_gbr_f32_from_rgba8(rgba, GBRA)),
            Self::FloatMasterRgb32 => {
                validate_opaque_alpha(rgba, u8::MAX)?;
                Ok(pack_gbr_f32_from_rgba8(rgba, GBR))
            }
        }
    }

    /// Pack interleaved encoded Float32 RGBA values into the exact pipe layout.
    ///
    /// UNORM contracts validate finite input, clamp to `[0, 1]`, and quantize
    /// once. Float master contracts validate finite input but never clamp.
    pub fn pack_rgba_f32(self, rgba: &[f32]) -> Result<Vec<u8>, ExportFramePackingError> {
        self.pack_rgba_f32_into(rgba, Vec::new())
    }

    pub(crate) fn pack_rgba_f32_into(
        self,
        rgba: &[f32],
        mut out: Vec<u8>,
    ) -> Result<Vec<u8>, ExportFramePackingError> {
        validate_rgba_component_count(rgba.len())?;
        validate_finite(rgba)?;
        match self {
            Self::EncodedRgba8Unorm => {
                resize_frame(&mut out, rgba.len())?;
                for (byte, value) in out.iter_mut().zip(rgba) {
                    *byte = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
                }
                Ok(out)
            }
            Self::EncodedRgba16Unorm => {
                resize_frame(&mut out, rgba.len() * 2)?;
                for (sample, channel) in out.chunks_exact_mut(2).zip(rgba) {
                    sample.copy_from_slice(&quantize_unorm16(*channel).to_le_bytes());
                }
                Ok(out)
            }
            Self::FloatMasterRgba16 => {
                validate_float_alpha(rgba)?;
                resize_frame(&mut out, rgba.len() * 2)?;
                let max = f16::MAX.to_f32();
                for (component_index, (sample, &channel)) in
                    out.chunks_exact_mut(2).zip(rgba).enumerate()
                {
                    if channel.abs() > max {
                        return Err(ExportFramePackingError::Float16OutOfRange { component_index });
                    }
                    sample.copy_from_slice(&f16::from_f32(channel).to_le_bytes());
                }
                Ok(out)
            }
            Self::FloatMasterRgba32 => {
                validate_float_alpha(rgba)?;
                Ok(pack_gbr_f32(rgba, GBRA, false))
            }
            Self::FloatMasterRgb32 => {
                validate_opaque_alpha(rgba, 1.0)?;
                Ok(pack_gbr_f32(rgba, GBR, false))
            }
        }
    }

    /// Pack an associated GBR+A Float32 pipe, converting straight coverage
    /// once during serialization. Associated RGB at zero alpha is preserved.
    pub(crate) fn pack_associated_gbra_f32(
        rgba: &[f32],
        alpha: ColorFrameAlpha,
    ) -> Result<Vec<u8>, ExportFramePackingError> {
        validate_rgba_component_count(rgba.len())?;
        validate_finite(rgba)?;
        validate_float_alpha(rgba)?;
        Ok(pack_gbr_f32(
            rgba,
            GBRA,
            matches!(
                alpha,
                ColorFrameAlpha::StraightCoverage | ColorFrameAlpha::StraightFloat
            ),
        ))
    }

    /// Serialize a padded RGBA32F GPU readback directly into an encoded
    /// RGBA64LE pipe frame. This uses the same finite check and single UNORM
    /// quantization as [`Self::pack_rgba_f32`] without a full-frame f32 raster.
    pub fn pack_rgba32float_readback(
        self,
        mapped: &[u8],
        width: u32,
        height: u32,
        padded_bytes_per_row: u32,
    ) -> Result<Vec<u8>, ExportFramePackingError> {
        self.pack_rgba32float_readback_into(mapped, width, height, padded_bytes_per_row, Vec::new())
    }

    // The supervised encoder returns ownership of the previous frame. Reuse
    // that storage for the next readback, including when the row pitch differs.
    pub(crate) fn pack_rgba32float_readback_into(
        self,
        mapped: &[u8],
        width: u32,
        height: u32,
        padded_bytes_per_row: u32,
        mut out: Vec<u8>,
    ) -> Result<Vec<u8>, ExportFramePackingError> {
        if self != Self::EncodedRgba16Unorm || width == 0 || height == 0 {
            return Err(ExportFramePackingError::InvalidRgba32FloatReadback);
        }
        let components_per_row = (width as usize)
            .checked_mul(4)
            .ok_or(ExportFramePackingError::InvalidRgba32FloatReadback)?;
        let row_len = components_per_row
            .checked_mul(4)
            .ok_or(ExportFramePackingError::InvalidRgba32FloatReadback)?;
        let stride = padded_bytes_per_row as usize;
        let required = stride
            .checked_mul(height as usize)
            .ok_or(ExportFramePackingError::InvalidRgba32FloatReadback)?;
        if stride == 0 || stride < row_len || mapped.len() < required {
            return Err(ExportFramePackingError::InvalidRgba32FloatReadback);
        }
        let output_row_len = components_per_row
            .checked_mul(2)
            .ok_or(ExportFramePackingError::InvalidRgba32FloatReadback)?;
        let output_len = output_row_len
            .checked_mul(height as usize)
            .ok_or(ExportFramePackingError::InvalidRgba32FloatReadback)?;
        resize_frame(&mut out, output_len)?;
        for (row_index, (source, destination)) in mapped
            .chunks_exact(stride)
            .zip(out.chunks_exact_mut(output_row_len))
            .take(height as usize)
            .enumerate()
        {
            // Validate a fixed batch before quantizing it. Separating the rare
            // rejection branch from per-channel arithmetic lets the compiler
            // vectorize the unchanged UNORM rule without alignment assumptions,
            // platform-specific instructions or a full-frame float allocation.
            const BATCH: usize = 16;
            let source = &source[..row_len];
            let mut source_batches = source.chunks_exact(BATCH * 4);
            let mut destination_batches = destination.chunks_exact_mut(BATCH * 2);
            for (batch_index, (source, destination)) in
                source_batches.by_ref().zip(destination_batches.by_ref()).enumerate()
            {
                let values: [f32; BATCH] = std::array::from_fn(|lane| {
                    let start = lane * 4;
                    f32::from_le_bytes(
                        source[start..start + 4].try_into().expect("complete component"),
                    )
                });
                if !values.iter().fold(true, |finite, value| finite & value.is_finite()) {
                    let lane = values
                        .iter()
                        .position(|value| !value.is_finite())
                        .expect("rejected batch has a non-finite component");
                    return Err(ExportFramePackingError::NonFiniteComponent {
                        component_index: row_index * components_per_row
                            + batch_index * BATCH
                            + lane,
                    });
                }
                let packed = values.map(|value| quantize_unorm16(value).to_le());
                destination.copy_from_slice(bytemuck::cast_slice(&packed));
            }
            let complete_components = components_per_row / BATCH * BATCH;
            for (tail_index, (float_bytes, packed_bytes)) in source_batches
                .remainder()
                .chunks_exact(4)
                .zip(destination_batches.into_remainder().chunks_exact_mut(2))
                .enumerate()
            {
                let value =
                    f32::from_le_bytes(float_bytes.try_into().expect("complete tail component"));
                if !value.is_finite() {
                    return Err(ExportFramePackingError::NonFiniteComponent {
                        component_index: row_index * components_per_row
                            + complete_components
                            + tail_index,
                    });
                }
                packed_bytes.copy_from_slice(&quantize_unorm16(value).to_le_bytes());
            }
        }
        Ok(out)
    }

    /// Convert exact pipe bytes to an RGBA8 inspection boundary.
    ///
    /// This is an explicit lossy inspection helper, never an encoder path.
    pub fn to_rgba8_boundary(self, bytes: &[u8]) -> Result<Vec<u8>, ExportFramePackingError> {
        validate_pipe_byte_count(bytes.len(), self.bytes_per_pixel())?;
        match self {
            Self::EncodedRgba8Unorm => Ok(bytes.to_vec()),
            Self::EncodedRgba16Unorm => Ok(bytes
                .chunks_exact(2)
                .map(|channel| {
                    let value = u16::from_le_bytes([channel[0], channel[1]]);
                    (f32::from(value) * (255.0 / 65_535.0)).round() as u8
                })
                .collect()),
            Self::FloatMasterRgba16 => {
                let mut out = Vec::with_capacity(bytes.len() / 2);
                for (component_index, channel) in bytes.chunks_exact(2).enumerate() {
                    let value = f16::from_le_bytes([channel[0], channel[1]]).to_f32();
                    if !value.is_finite() {
                        return Err(ExportFramePackingError::NonFiniteComponent {
                            component_index,
                        });
                    }
                    out.push((value.clamp(0.0, 1.0) * 255.0).round() as u8);
                }
                Ok(out)
            }
            Self::FloatMasterRgba32 | Self::FloatMasterRgb32 => Ok(self
                .to_rgba_f32(bytes)?
                .into_iter()
                .map(|value| (value.clamp(0.0, 1.0) * 255.0).round() as u8)
                .collect()),
        }
    }

    /// Decode exact pipe bytes into interleaved RGBA Float32 samples.
    ///
    /// This preserves finite extended-range values for native float image
    /// encoders and never passes through an integer inspection boundary.
    pub fn to_rgba_f32(self, bytes: &[u8]) -> Result<Vec<f32>, ExportFramePackingError> {
        validate_pipe_byte_count(bytes.len(), self.bytes_per_pixel())?;
        let rgba = match self {
            Self::EncodedRgba8Unorm => {
                bytes.iter().map(|value| f32::from(*value) / 255.0).collect()
            }
            Self::EncodedRgba16Unorm => bytes
                .chunks_exact(2)
                .map(|value| f32::from(u16::from_le_bytes([value[0], value[1]])) / 65_535.0)
                .collect(),
            Self::FloatMasterRgba16 => bytes
                .chunks_exact(2)
                .map(|value| f16::from_le_bytes([value[0], value[1]]).to_f32())
                .collect(),
            Self::FloatMasterRgba32 => unpack_gbr_f32(bytes, GBRA),
            Self::FloatMasterRgb32 => unpack_gbr_f32(bytes, GBR),
        };
        validate_finite(&rgba)?;
        Ok(rgba)
    }

    /// Replace `canvas` with an opaque black frame in this contract's exact
    /// storage layout without allocating an intermediate Float32 raster.
    pub fn fill_black_opaque(self, canvas: &mut Vec<u8>, width: u32, height: u32) {
        let pixels = width as usize * height as usize;
        canvas.clear();
        canvas.resize(self.canvas_len(width, height), 0);
        match self {
            Self::EncodedRgba8Unorm => {
                for pixel in canvas.chunks_exact_mut(4) {
                    pixel[3] = u8::MAX;
                }
            }
            Self::EncodedRgba16Unorm => {
                for pixel in canvas.chunks_exact_mut(8) {
                    pixel[6..8].copy_from_slice(&u16::MAX.to_le_bytes());
                }
            }
            Self::FloatMasterRgba16 => {
                let one = f16::ONE.to_le_bytes();
                for pixel in canvas.chunks_exact_mut(8) {
                    pixel[6..8].copy_from_slice(&one);
                }
            }
            Self::FloatMasterRgba32 => {
                let alpha_plane = 3 * pixels * std::mem::size_of::<f32>();
                for alpha in canvas[alpha_plane..].chunks_exact_mut(4) {
                    alpha.copy_from_slice(&1.0f32.to_le_bytes());
                }
            }
            Self::FloatMasterRgb32 => {}
        }
    }
}

fn quantize_unorm16(value: f32) -> u16 {
    (value.clamp(0.0, 1.0) * 65_535.0).round() as u16
}

fn validate_rgba_component_count(components: usize) -> Result<(), ExportFramePackingError> {
    if components.is_multiple_of(4) {
        Ok(())
    } else {
        Err(ExportFramePackingError::InvalidRgbaComponentCount { components })
    }
}

fn validate_pipe_byte_count(
    bytes: usize,
    bytes_per_pixel: usize,
) -> Result<(), ExportFramePackingError> {
    if bytes.is_multiple_of(bytes_per_pixel) {
        Ok(())
    } else {
        Err(ExportFramePackingError::InvalidPipeByteCount { bytes, bytes_per_pixel })
    }
}

fn validate_finite(rgba: &[f32]) -> Result<(), ExportFramePackingError> {
    if let Some((component_index, _)) =
        rgba.iter().enumerate().find(|(_, value)| !value.is_finite())
    {
        return Err(ExportFramePackingError::NonFiniteComponent { component_index });
    }
    Ok(())
}

fn validate_float_alpha(rgba: &[f32]) -> Result<(), ExportFramePackingError> {
    if let Some((pixel_index, _)) = rgba
        .chunks_exact(4)
        .enumerate()
        .find(|(_, pixel)| !(0.0..=1.0).contains(&pixel[3]))
    {
        return Err(ExportFramePackingError::AlphaOutOfRange {
            component_index: pixel_index * 4 + 3,
        });
    }
    Ok(())
}

fn validate_opaque_alpha<T: PartialEq + Copy>(
    rgba: &[T],
    opaque: T,
) -> Result<(), ExportFramePackingError> {
    if let Some(index) = rgba.chunks_exact(4).position(|pixel| pixel[3] != opaque) {
        return Err(ExportFramePackingError::NonOpaqueAlpha { component_index: index * 4 + 3 });
    }
    Ok(())
}

fn resize_frame(out: &mut Vec<u8>, bytes: usize) -> Result<(), ExportFramePackingError> {
    if bytes > out.capacity() {
        out.try_reserve_exact(bytes - out.len())
            .map_err(|_| ExportFramePackingError::InsufficientMemory { bytes })?;
    }
    out.resize(bytes, 0);
    Ok(())
}

const GBR: &[usize] = &[1, 2, 0];
const GBRA: &[usize] = &[1, 2, 0, 3];

fn pack_gbr_f32(rgba: &[f32], order: &[usize], associate_rgb: bool) -> Vec<u8> {
    let pixels = rgba.len() / 4;
    let plane_bytes = pixels * std::mem::size_of::<f32>();
    let mut out = vec![0u8; plane_bytes * order.len()];
    for (pixel_index, pixel) in rgba.chunks_exact(4).enumerate() {
        for (plane, &component) in order.iter().enumerate() {
            let offset = plane * plane_bytes + pixel_index * std::mem::size_of::<f32>();
            let sample = if associate_rgb && component != 3 {
                pixel[component] * pixel[3]
            } else {
                pixel[component]
            };
            out[offset..offset + 4].copy_from_slice(&sample.to_le_bytes());
        }
    }
    out
}

fn pack_gbr_f32_from_rgba8(rgba: &[u8], order: &[usize]) -> Vec<u8> {
    let pixels = rgba.len() / 4;
    let plane_bytes = pixels * std::mem::size_of::<f32>();
    let mut out = vec![0u8; plane_bytes * order.len()];
    for (pixel_index, pixel) in rgba.chunks_exact(4).enumerate() {
        for (plane, &component) in order.iter().enumerate() {
            let offset = plane * plane_bytes + pixel_index * std::mem::size_of::<f32>();
            let value = f32::from(pixel[component]) / 255.0;
            out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
    out
}

fn unpack_gbr_f32(bytes: &[u8], order: &[usize]) -> Vec<f32> {
    let pixels = bytes.len() / (order.len() * std::mem::size_of::<f32>());
    let plane_bytes = pixels * std::mem::size_of::<f32>();
    let mut out = Vec::with_capacity(pixels * 4);
    for pixel_index in 0..pixels {
        let mut rgba = [0.0, 0.0, 0.0, 1.0];
        for (plane, &component) in order.iter().enumerate() {
            let offset = plane * plane_bytes + pixel_index * std::mem::size_of::<f32>();
            rgba[component] = f32::from_le_bytes([
                bytes[offset],
                bytes[offset + 1],
                bytes[offset + 2],
                bytes[offset + 3],
            ]);
        }
        out.extend(rgba);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::Stdio;

    #[test]
    fn codec_depth_selects_only_encoded_unorm_pipe_contracts() {
        assert_eq!(
            ExportFrameContract::from_bit_depth(DeliveryBitDepth::Eight),
            ExportFrameContract::EncodedRgba8Unorm
        );
        assert_eq!(
            ExportFrameContract::from_bit_depth(DeliveryBitDepth::Ten),
            ExportFrameContract::EncodedRgba16Unorm
        );
        assert_eq!(
            ExportFrameContract::from_bit_depth(DeliveryBitDepth::Twelve),
            ExportFrameContract::EncodedRgba16Unorm
        );
    }

    #[test]
    fn pipe_metadata_names_real_storage_not_renderer_intermediate() {
        let cases = [
            (
                ExportFrameContract::EncodedRgba8Unorm,
                "rgba",
                4,
                false,
                true,
            ),
            (
                ExportFrameContract::EncodedRgba16Unorm,
                "rgba64le",
                8,
                false,
                true,
            ),
            (
                ExportFrameContract::FloatMasterRgba16,
                "rgbaf16le",
                8,
                true,
                false,
            ),
            (
                ExportFrameContract::FloatMasterRgba32,
                "gbrapf32le",
                16,
                true,
                false,
            ),
            (
                ExportFrameContract::FloatMasterRgb32,
                "gbrpf32le",
                12,
                true,
                false,
            ),
        ];

        for (contract, pix_fmt, bytes, float_master, clamps) in cases {
            assert_eq!(contract.ffmpeg_pix_fmt(), pix_fmt);
            assert_eq!(contract.bytes_per_pixel(), bytes);
            assert_eq!(contract.is_float_master(), float_master);
            assert_eq!(contract.clamps_to_normalized_range(), clamps);
        }
    }

    #[test]
    fn encoder_canvas_is_reused_for_padded_readbacks_and_cpu_fallback() {
        let contract = ExportFrameContract::EncodedRgba16Unorm;
        let mut canvas = vec![0xff; 64];
        let allocation = canvas.as_ptr();
        let rgba = [0.0f32, 0.125, 1.0, 1.0, 0.25, 0.5, 0.75, 1.0];
        let mut mapped = Vec::new();
        for pixel in rgba.chunks_exact(4) {
            mapped.extend(pixel.iter().flat_map(|v| v.to_le_bytes()));
            mapped.extend([0xff; 8]);
        }
        let expected = contract.pack_rgba_f32(&rgba).expect("reference");
        for _ in 0..3 {
            canvas = contract
                .pack_rgba32float_readback_into(&mapped, 1, 2, 24, canvas)
                .expect("readback");
            assert_eq!(canvas.as_ptr(), allocation);
            assert_eq!(canvas, expected);
            canvas.fill(0xff);
            canvas = contract.pack_rgba_f32_into(&rgba, canvas).expect("CPU");
            assert_eq!(canvas.as_ptr(), allocation);
            assert_eq!(canvas, expected);
        }
    }

    #[test]
    fn unallocatable_export_canvas_returns_a_recoverable_error() {
        let mut canvas = vec![42; 8];
        let result =
            ExportFrameContract::EncodedRgba16Unorm.prepare_canvas(&mut canvas, u32::MAX, u32::MAX);
        assert_eq!(
            result,
            Err(ExportFramePackingError::InsufficientMemory { bytes: usize::MAX })
        );
        assert_eq!(canvas, [42; 8]);
    }

    #[test]
    fn encoded_unorm16_gpu_boundary_preserves_all_pipe_codes() {
        let contract = ExportFrameContract::EncodedRgba16Unorm;
        let stored: Vec<f32> = (u16::MIN..=u16::MAX)
            .map(|code| {
                let encoded = f32::from(code) / 65_535.0;
                match contract.gpu_boundary_texture_format() {
                    GpuColorFrameTextureFormat::Rgba16Float => f16::from_f32(encoded).to_f32(),
                    GpuColorFrameTextureFormat::Rgba32Float => encoded,
                    _ => panic!("encoded high-depth output must defer integer quantization"),
                }
            })
            .collect();
        let packed = contract.pack_rgba_f32(&stored).expect("finite encoded ramp");
        for (code, bytes) in (u16::MIN..=u16::MAX).zip(packed.chunks_exact(2)) {
            assert_eq!(u16::from_le_bytes([bytes[0], bytes[1]]), code);
        }
    }

    #[test]
    fn unorm16_clamps_and_quantizes_normalized_float_components() {
        let packed = ExportFrameContract::EncodedRgba16Unorm
            .pack_rgba_f32(&[-0.25, 0.5, 1.0, 1.5])
            .expect("pack UNORM16");
        let values: Vec<_> = packed
            .chunks_exact(2)
            .map(|value| u16::from_le_bytes([value[0], value[1]]))
            .collect();
        assert_eq!(values, [0, 32_768, 65_535, 65_535]);
    }

    #[test]
    fn direct_rgba32float_readback_preserves_all_unorm16_codes_and_ignores_padding() {
        let mut samples: Vec<f32> =
            (u16::MIN..=u16::MAX).map(|code| f32::from(code) / 65_535.0).collect();
        for code in u16::MIN..u16::MAX {
            let threshold = (f32::from(code) + 0.5) / 65_535.0;
            samples.extend([threshold.next_down(), threshold, threshold.next_up()]);
        }
        samples.extend([-f32::MAX, -0.0, 1.5, f32::MAX]);
        while !samples.len().is_multiple_of(4) {
            samples.push(f32::from_bits(1));
        }
        let width = (samples.len() / 4) as u32;
        let row_len = samples.len() * 4;
        let stride = row_len + 4;
        let mut mapped = vec![0; stride * 2];
        for row in 0..2 {
            for (index, sample) in samples.iter().enumerate() {
                mapped[row * stride + index * 4..][..4].copy_from_slice(&sample.to_le_bytes());
            }
            mapped[row * stride + row_len..][..4].copy_from_slice(&f32::NAN.to_le_bytes());
        }
        let expected_samples: Vec<f32> =
            samples.iter().copied().cycle().take(samples.len() * 2).collect();
        let contract = ExportFrameContract::EncodedRgba16Unorm;
        assert_eq!(
            contract
                .pack_rgba32float_readback(&mapped, width, 2, stride as u32)
                .expect("direct readback pack"),
            contract.pack_rgba_f32(&expected_samples).expect("float pack")
        );
    }

    #[test]
    fn direct_rgba32float_readback_rejects_invalid_layouts_and_non_finite_samples() {
        let contract = ExportFrameContract::EncodedRgba16Unorm;
        for (mapped, width, height, stride) in [
            (vec![0; 31], 1, 2, 16),
            (vec![0; 32], 2, 1, 16),
            (vec![], 0, 1, 16),
            (vec![], 1, 0, 16),
            (vec![], 1, 1, 0),
        ] {
            assert_eq!(
                contract.pack_rgba32float_readback(&mapped, width, height, stride),
                Err(ExportFramePackingError::InvalidRgba32FloatReadback)
            );
        }
        assert_eq!(
            ExportFrameContract::FloatMasterRgba32.pack_rgba32float_readback(&[0; 16], 1, 1, 16),
            Err(ExportFramePackingError::InvalidRgba32FloatReadback)
        );
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut mapped = vec![0; 48];
            mapped[28..32].copy_from_slice(&value.to_le_bytes());
            assert_eq!(
                contract.pack_rgba32float_readback(&mapped, 1, 2, 24),
                Err(ExportFramePackingError::NonFiniteComponent { component_index: 5 })
            );
        }
    }

    #[test]
    fn direct_readback_reports_first_non_finite_component_in_every_batch_lane_and_tail() {
        let contract = ExportFrameContract::EncodedRgba16Unorm;
        for width in [1_u32, 3, 4, 5, 7, 8, 9] {
            let components = width as usize * 4;
            let stride = width as usize * 16 + 3;
            for row in 0..2 {
                for bad_lane in 0..components {
                    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                        // Prefix and row padding deliberately make both rows
                        // unaligned. Neither prefix nor padding is a sample.
                        let mut storage = vec![0xff; 1 + stride * 2];
                        let mapped = &mut storage[1..];
                        for y in 0..2 {
                            for lane in 0..components {
                                let start = y * stride + lane * 4;
                                mapped[start..start + 4].copy_from_slice(&0.5_f32.to_le_bytes());
                            }
                        }
                        let start = row * stride + bad_lane * 4;
                        mapped[start..start + 4].copy_from_slice(&bad.to_le_bytes());
                        // A later rejection must not hide the first logical index.
                        let last = stride + (components - 1) * 4;
                        mapped[last..last + 4].copy_from_slice(&f32::NAN.to_le_bytes());
                        assert_eq!(
                            contract.pack_rgba32float_readback(mapped, width, 2, stride as u32),
                            Err(ExportFramePackingError::NonFiniteComponent {
                                component_index: row * components + bad_lane,
                            })
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn float16_master_preserves_extended_range_without_unorm_clamp() {
        let input = [-0.25, 0.5, 1.5, 1.0];
        let packed = ExportFrameContract::FloatMasterRgba16
            .pack_rgba_f32(&input)
            .expect("pack Float16");
        let actual: Vec<_> = packed
            .chunks_exact(2)
            .map(|value| f16::from_le_bytes([value[0], value[1]]).to_f32())
            .collect();
        assert_eq!(actual, input);
    }

    #[test]
    fn float32_master_packs_ffmpeg_gbrap_planes_bit_exactly() {
        let input = [
            -0.25f32, 0.5, 1.5, 0.25, // pixel 0 RGBA
            2.0, -1.0, 0.125, 1.0, // pixel 1 RGBA
        ];
        let packed = ExportFrameContract::FloatMasterRgba32
            .pack_rgba_f32(&input)
            .expect("pack Float32");
        let actual: Vec<_> = packed
            .chunks_exact(4)
            .map(|value| f32::from_le_bytes([value[0], value[1], value[2], value[3]]))
            .collect();
        assert_eq!(actual, [0.5, -1.0, 1.5, 0.125, -0.25, 2.0, 0.25, 1.0]);
    }

    #[test]
    fn associated_float32_pipe_respects_the_rgb_association_and_delivery_coverage() {
        let input = [-2.0, 4.0, 0.5, 0.25, 7.0, -3.0, 11.0, 0.0];
        let contract = ExportFrameContract::FloatMasterRgba32;
        for alpha in [
            ColorFrameAlpha::StraightCoverage,
            ColorFrameAlpha::StraightFloat,
        ] {
            let bytes = ExportFrameContract::pack_associated_gbra_f32(&input, alpha).unwrap();
            assert_eq!(
                contract.to_rgba_f32(&bytes).unwrap(),
                [-0.5, 1.0, 0.125, 0.25, 0.0, -0.0, 0.0, 0.0]
            );
        }
        for alpha in [
            ColorFrameAlpha::PremultipliedCoverage,
            ColorFrameAlpha::PremultipliedFloat,
        ] {
            let bytes = ExportFrameContract::pack_associated_gbra_f32(&input, alpha).unwrap();
            assert_eq!(contract.to_rgba_f32(&bytes).unwrap(), input);
        }
        assert_eq!(
            ExportFrameContract::pack_associated_gbra_f32(
                &[0.5, 1.0, -2.0, -0.25],
                ColorFrameAlpha::PremultipliedFloat,
            ),
            Err(ExportFramePackingError::AlphaOutOfRange { component_index: 3 }),
        );
    }

    #[test]
    fn opaque_float_master_round_trips_signed_hdr_without_discarding_coverage() {
        let contract = ExportFrameContract::FloatMasterRgb32;
        let input = [-0.37_f32, 1.83, 0.234_567_9, 1., 0.125, -1.5, 2., 1.];
        let packed = contract.pack_rgba_f32(&input).unwrap();
        let samples = packed
            .chunks_exact(4)
            .map(|bytes| f32::from_le_bytes(bytes.try_into().unwrap()))
            .collect::<Vec<_>>();
        assert_eq!(samples, [1.83, -1.5, 0.234_567_9, 2., -0.37, 0.125]);
        assert_eq!(contract.to_rgba_f32(&packed).unwrap(), input);
        assert_eq!(
            contract.pack_rgba_f32(&[-0.37, 1.83, 0.234_567_9, 0.9]),
            Err(ExportFramePackingError::NonOpaqueAlpha { component_index: 3 }),
        );
    }

    #[test]
    fn float_contracts_fail_closed_on_non_finite_or_half_overflow() {
        assert!(matches!(
            ExportFrameContract::FloatMasterRgba32.pack_rgba_f32(&[0.0, f32::NAN, 0.0, 1.0]),
            Err(ExportFramePackingError::NonFiniteComponent { component_index: 1 })
        ));
        assert!(matches!(
            ExportFrameContract::FloatMasterRgba16.pack_rgba_f32(&[
                0.0,
                f32::from(f16::MAX) * 2.0,
                0.0,
                1.0
            ]),
            Err(ExportFramePackingError::Float16OutOfRange { component_index: 1 })
        ));
    }

    #[test]
    fn black_opaque_fill_honors_interleaved_and_planar_alpha_layouts() {
        for contract in [
            ExportFrameContract::EncodedRgba8Unorm,
            ExportFrameContract::EncodedRgba16Unorm,
            ExportFrameContract::FloatMasterRgba16,
            ExportFrameContract::FloatMasterRgba32,
            ExportFrameContract::FloatMasterRgb32,
        ] {
            let mut canvas = Vec::new();
            contract.fill_black_opaque(&mut canvas, 2, 1);
            assert_eq!(canvas.len(), contract.canvas_len(2, 1));
            assert_eq!(
                contract.to_rgba8_boundary(&canvas).expect("inspect black"),
                [0, 0, 0, 255, 0, 0, 0, 255]
            );
        }
    }

    #[test]
    fn packing_rejects_partial_pixels_and_truncated_pipe_bytes() {
        assert!(matches!(
            ExportFrameContract::EncodedRgba8Unorm.pack_rgba_f32(&[0.0; 3]),
            Err(ExportFramePackingError::InvalidRgbaComponentCount { components: 3 })
        ));
        assert!(matches!(
            ExportFrameContract::EncodedRgba16Unorm.to_rgba8_boundary(&[0; 7]),
            Err(ExportFramePackingError::InvalidPipeByteCount { bytes: 7, bytes_per_pixel: 8 })
        ));
    }

    #[test]
    fn bundled_ffmpeg_accepts_every_declared_rawvideo_pipe_layout() {
        for contract in [
            ExportFrameContract::EncodedRgba8Unorm,
            ExportFrameContract::EncodedRgba16Unorm,
            ExportFrameContract::FloatMasterRgba16,
            ExportFrameContract::FloatMasterRgba32,
            ExportFrameContract::FloatMasterRgb32,
        ] {
            let mut frame = Vec::new();
            contract.fill_black_opaque(&mut frame, 1, 1);
            let mut child =
                mondrian_media::ffmpeg_command().expect("admit rawvideo fixture command");
            child
                .arg("-hide_banner")
                .arg("-loglevel")
                .arg("error")
                .arg("-f")
                .arg("rawvideo")
                .arg("-pix_fmt")
                .arg(contract.ffmpeg_pix_fmt())
                .arg("-s")
                .arg("1x1")
                .arg("-i")
                .arg("pipe:0")
                .arg("-frames:v")
                .arg("1")
                .arg("-f")
                .arg("null")
                .arg("-")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            let mut child = child.spawn().expect("launch bundled FFmpeg");
            child
                .stdin
                .take()
                .expect("FFmpeg stdin")
                .write_all(&frame)
                .expect("write exact raw-video frame");
            let output = child.wait_with_output().expect("wait for FFmpeg");
            assert!(
                output.status.success(),
                "FFmpeg rejected {}: {}",
                contract.ffmpeg_pix_fmt(),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}
