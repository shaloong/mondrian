//! Image-sequence validation and manifest publication.
//!
//! FFmpeg is an encoding Adapter, not publication evidence. This Module
//! independently decodes every numbered frame, records its content identity,
//! and writes the manifest before the enclosing directory crosses the
//! namespace publication Seam.

use crate::artifact_identity::sha256_file;
use crate::frame_contract::ExportFrameContract;
use crate::preset::{ExportAlphaMode, ImageSequenceFormat};
use mondrian_core::{ColorSpace, ExecutionCancellationToken, Rational, SampleAspectRatio};
use mondrian_media::FfmpegCommand as Command;
use mondrian_renderer::TimelineCpuVisualExecutionLease;
use serde::{Deserialize, Serialize};
use std::io::{self, BufReader, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub(crate) const MANIFEST_FILE_NAME: &str = "manifest.json";
pub(crate) const FRAME_FILE_PREFIX: &str = "frame-";
pub(crate) const FRAME_FILE_DIGITS: usize = 8;

/// Physical encoder family selected by the exact image representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageSequenceEncoderAdapter {
    /// One supervised FFmpeg image2 process consumes the rendered frame pipe.
    FfmpegImage2,
    /// Encode each rendered frame directly in the staging directory.
    NativeFrame,
}

/// Complete execution contract for one still-image representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ImageSequenceEncodingContract {
    pub frame: ExportFrameContract,
    pub output_pixel_format: &'static str,
    pub adapter: ImageSequenceEncoderAdapter,
}

/// Return the renderer boundary owned by an image representation.
///
/// Alpha changes channel presence at the encoder, but never changes scalar
/// precision or the renderer-side four-channel staging contract.
pub(crate) fn image_sequence_frame_contract(
    format: ImageSequenceFormat,
    output_pixel_format: &str,
) -> ExportFrameContract {
    match format {
        ImageSequenceFormat::Png8 => ExportFrameContract::EncodedRgba8Unorm,
        ImageSequenceFormat::Png16 | ImageSequenceFormat::Dpx16 | ImageSequenceFormat::Tiff16 => {
            ExportFrameContract::EncodedRgba16Unorm
        }
        ImageSequenceFormat::OpenExrHalf | ImageSequenceFormat::OpenExrFloat
            if output_pixel_format == "gbrpf32le" =>
        {
            ExportFrameContract::FloatMasterRgb32
        }
        ImageSequenceFormat::OpenExrHalf
        | ImageSequenceFormat::OpenExrFloat
        | ImageSequenceFormat::TiffFloat => ExportFrameContract::FloatMasterRgba32,
    }
}

/// Resolve file representation, renderer boundary and encoder Adapter once.
pub(crate) fn resolve_image_sequence_encoding(
    format: ImageSequenceFormat,
    alpha_mode: ExportAlphaMode,
) -> Result<ImageSequenceEncodingContract, &'static str> {
    let alpha = alpha_mode == ExportAlphaMode::Preserve;
    use ImageSequenceEncoderAdapter::{FfmpegImage2, NativeFrame};
    let (output_pixel_format, adapter) = match format {
        ImageSequenceFormat::Png8 => (if alpha { "rgba" } else { "rgb24" }, FfmpegImage2),
        ImageSequenceFormat::Png16 => (if alpha { "rgba64be" } else { "rgb48be" }, FfmpegImage2),
        ImageSequenceFormat::OpenExrHalf | ImageSequenceFormat::OpenExrFloat => {
            (if alpha { "gbrapf32le" } else { "gbrpf32le" }, NativeFrame)
        }
        ImageSequenceFormat::Dpx16 if !alpha => ("rgb48be", FfmpegImage2),
        ImageSequenceFormat::Dpx16 => {
            return Err("DPX 16-bit master does not preserve alpha in this product contract");
        }
        ImageSequenceFormat::Tiff16 => (if alpha { "rgba64le" } else { "rgb48le" }, FfmpegImage2),
        ImageSequenceFormat::TiffFloat => (
            if alpha {
                "rgbaf32-native"
            } else {
                "rgbf32-native"
            },
            NativeFrame,
        ),
    };
    Ok(ImageSequenceEncodingContract {
        frame: image_sequence_frame_contract(format, output_pixel_format),
        output_pixel_format,
        adapter,
    })
}

/// Immutable expectations for one complete image-sequence deliverable.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ImageSequenceValidationContract {
    pub format: ImageSequenceFormat,
    pub frame_count: u64,
    pub width: u32,
    pub height: u32,
    pub frame_rate: Rational,
    pub sample_aspect_ratio: SampleAspectRatio,
    pub color_space: ColorSpace,
    pub alpha_mode: ExportAlphaMode,
}

/// Durable inventory for one atomically published image sequence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ImageSequenceManifest {
    schema_version: u32,
    format: ImageSequenceFormat,
    frame_contract: ExportFrameContract,
    output_pixel_format: String,
    frame_count: u64,
    width: u32,
    height: u32,
    frame_rate: Rational,
    color_space: ColorSpace,
    alpha_mode: ExportAlphaMode,
    /// Physical channel association, distinct from the preserve/flatten policy.
    alpha_association: String,
    frames: Vec<ImageSequenceFrameManifest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ImageSequenceFrameManifest {
    index: u64,
    file_name: String,
    byte_len: u64,
    sha256: String,
}

pub(crate) fn frame_file_name(index: u64, format: ImageSequenceFormat) -> String {
    let extension = match format {
        ImageSequenceFormat::Png8 | ImageSequenceFormat::Png16 => "png",
        ImageSequenceFormat::OpenExrHalf | ImageSequenceFormat::OpenExrFloat => "exr",
        ImageSequenceFormat::Dpx16 => "dpx",
        ImageSequenceFormat::Tiff16 | ImageSequenceFormat::TiffFloat => "tiff",
    };
    format!("{FRAME_FILE_PREFIX}{index:0FRAME_FILE_DIGITS$}.{extension}")
}

pub(crate) fn ffmpeg_frame_pattern(directory: &Path, format: ImageSequenceFormat) -> PathBuf {
    let extension = match format {
        ImageSequenceFormat::Png8 | ImageSequenceFormat::Png16 => "png",
        ImageSequenceFormat::OpenExrHalf | ImageSequenceFormat::OpenExrFloat => "exr",
        ImageSequenceFormat::Dpx16 => "dpx",
        ImageSequenceFormat::Tiff16 | ImageSequenceFormat::TiffFloat => "tiff",
    };
    directory.join(format!(
        "{FRAME_FILE_PREFIX}%0{FRAME_FILE_DIGITS}d.{extension}"
    ))
}

/// Alpha-bearing OpenEXR uses associated RGB from staging through publication.
pub(crate) fn image_sequence_uses_associated_alpha(
    format: ImageSequenceFormat,
    frame: ExportFrameContract,
) -> bool {
    matches!(
        format,
        ImageSequenceFormat::OpenExrHalf | ImageSequenceFormat::OpenExrFloat
    ) && frame == ExportFrameContract::FloatMasterRgba32
}

/// Configure the FFmpeg encoder for an image sequence it owns.
pub(crate) fn apply_ffmpeg_image_encoder_args(
    command: &mut Command,
    format: ImageSequenceFormat,
    output_pixel_format: &str,
) -> Result<(), &'static str> {
    match format {
        ImageSequenceFormat::Png8 | ImageSequenceFormat::Png16 => {
            command.arg("-c:v").arg("png").arg("-compression_level").arg("6");
        }
        ImageSequenceFormat::OpenExrHalf | ImageSequenceFormat::OpenExrFloat => {
            return Err("OpenEXR is owned by the native image encoder Adapter");
        }
        ImageSequenceFormat::Dpx16 => {
            command.arg("-c:v").arg("dpx");
        }
        ImageSequenceFormat::Tiff16 => {
            command.arg("-c:v").arg("tiff").arg("-compression_algo").arg("deflate");
        }
        ImageSequenceFormat::TiffFloat => {
            return Err("TIFF Float32 is owned by the native image encoder Adapter");
        }
    }
    command.arg("-pix_fmt").arg(output_pixel_format);
    Ok(())
}

/// Encode exactly one already-prepared image at a new staged frame path.
/// The owning attempt discards the staging tree if an issued write fails.
pub(crate) fn write_native_image_sequence_frame(
    path: &Path,
    contract: ImageSequenceValidationContract,
    frame_contract: ExportFrameContract,
    frame_bytes: &[u8],
    cancel: &ExecutionCancellationToken,
    cpu: &TimelineCpuVisualExecutionLease,
) -> Result<(), String> {
    match contract.format {
        ImageSequenceFormat::OpenExrHalf | ImageSequenceFormat::OpenExrFloat => {
            write_native_exr_frame(path, contract, frame_contract, frame_bytes, cancel, cpu)
        }
        ImageSequenceFormat::TiffFloat => write_native_tiff_float_frame(
            path,
            contract.width,
            contract.height,
            contract.alpha_mode,
            frame_contract,
            frame_bytes,
        ),
        _ => Err("FFmpeg image format entered the native frame encoder".to_owned()),
    }
}

fn exr_chromaticities(
    color_space: ColorSpace,
) -> Result<exr::meta::attribute::Chromaticities, String> {
    use exr::{math::Vec2, meta::attribute::Chromaticities};

    let [red, green, blue, white] = color_space
        .scene_linear_chromaticities()
        .ok_or_else(|| format!("no OpenEXR chromaticities available for {color_space:?}"))?
        .xy()
        .map(|[x, y]| Vec2(x, y));
    Ok(Chromaticities { red, green, blue, white })
}

fn exr_frame_rate(frame_rate: Rational) -> Result<exr::meta::attribute::Rational, String> {
    if frame_rate.num <= 0 || frame_rate.den <= 0 {
        return Err("OpenEXR frame rate must be positive".to_owned());
    }
    let rate = frame_rate.reduce();
    let num = i32::try_from(rate.num).map_err(|_| "OpenEXR frame-rate numerator exceeds i32")?;
    let den = u32::try_from(rate.den).map_err(|_| "OpenEXR frame-rate denominator exceeds u32")?;
    Ok((num, den))
}

/// A scanline source backed by the Export job's already packed Float32 plane.
#[derive(Clone, Copy)]
struct ExrFloatPlane<'a> {
    width: usize,
    little_endian_samples: &'a [[u8; 4]],
}

impl<'writer> exr::image::write::samples::WritableSamples<'writer> for ExrFloatPlane<'_> {
    fn sample_type(&self) -> exr::meta::attribute::SampleType {
        exr::meta::attribute::SampleType::F32
    }

    fn infer_level_modes(&self) -> (exr::meta::attribute::LevelMode, exr::math::RoundingMode) {
        (
            exr::meta::attribute::LevelMode::Singular,
            exr::math::RoundingMode::Down,
        )
    }

    type Writer = Self;

    fn create_samples_writer(&'writer self, _: &exr::meta::header::Header) -> Self {
        *self
    }
}

impl exr::image::write::samples::SamplesWriter for ExrFloatPlane<'_> {
    fn extract_line(&self, line: exr::block::lines::LineRefMut<'_>) {
        let start = line.location.position.y() * self.width + line.location.position.x();
        let source = &self.little_endian_samples[start..start + line.location.sample_count];
        let (destination, remainder) = line.value.as_chunks_mut::<4>();
        debug_assert!(remainder.is_empty());
        // The EXR writer takes native-endian samples before compression.
        #[cfg(target_endian = "little")]
        destination.copy_from_slice(source);
        #[cfg(target_endian = "big")]
        for (destination, source) in destination.iter_mut().zip(source) {
            *destination = u32::from_le_bytes(*source).to_ne_bytes();
        }
    }
}

fn write_native_exr_frame(
    path: &Path,
    contract: ImageSequenceValidationContract,
    frame_contract: ExportFrameContract,
    frame_bytes: &[u8],
    cancel: &ExecutionCancellationToken,
    cpu: &TimelineCpuVisualExecutionLease,
) -> Result<(), String> {
    use exr::meta::header::ImageAttributes;
    use exr::prelude::{
        AnyChannel, AnyChannels, ChannelDescription, Encoding, Image, IntegerBounds, Layer,
        LayerAttributes, SampleType, SpecificChannels, Vec2,
    };

    let size = Vec2(contract.width as usize, contract.height as usize);
    let pixels = size
        .width()
        .checked_mul(size.height())
        .filter(|&count| count != 0)
        .ok_or_else(|| "invalid OpenEXR frame dimensions".to_owned())?;
    let preserve_alpha = contract.alpha_mode == ExportAlphaMode::Preserve;
    let expected_frame = if preserve_alpha {
        ExportFrameContract::FloatMasterRgba32
    } else {
        ExportFrameContract::FloatMasterRgb32
    };
    let (samples, remainder) = frame_bytes.as_chunks::<4>();
    if frame_contract != expected_frame
        || !remainder.is_empty()
        || pixels.checked_mul(if preserve_alpha { 4 } else { 3 }) != Some(samples.len())
    {
        return Err("OpenEXR frame does not match its planar Float32 contract".to_owned());
    }

    let sample_type = if contract.format == ImageSequenceFormat::OpenExrHalf {
        let half_max = half::f16::MAX.to_f32();
        if samples[..3 * pixels]
            .iter()
            .any(|&sample| !(-half_max..=half_max).contains(&f32::from_le_bytes(sample)))
        {
            return Err("OpenEXR RGB contains a sample outside the finite Half range".to_owned());
        }
        SampleType::F16
    } else {
        SampleType::F32
    };
    let mut image = ImageAttributes::new(IntegerBounds::from_dimensions(size));
    image.chromaticities = Some(exr_chromaticities(contract.color_space)?);
    image.pixel_aspect = contract.sample_aspect_ratio.to_f64() as f32;
    let layer = LayerAttributes {
        frames_per_second: Some(exr_frame_rate(contract.frame_rate)?),
        ..LayerAttributes::default()
    };

    let mut file = BufWriter::new(CancellableExrFile {
        file: std::fs::File::create_new(path)
            .map_err(|error| format!("cannot create OpenEXR frame {}: {error}", path.display()))?,
        cancel,
    });
    let encoding = Encoding::SMALL_LOSSLESS;
    let result = if sample_type == SampleType::F32 {
        // FloatMaster already owns G, B, R, and optional A planes. Deliver
        // their scanlines directly in EXR's alphabetical channel order.
        let channel = |name, plane| {
            AnyChannel::new(
                name,
                ExrFloatPlane {
                    width: size.width(),
                    little_endian_samples: &samples[plane * pixels..(plane + 1) * pixels],
                },
            )
        };
        let mut channels = AnyChannels {
            list: [channel("B", 1), channel("G", 0), channel("R", 2)].into_iter().collect(),
        };
        if preserve_alpha {
            channels.list.insert(0, channel("A", 3));
        }
        let image = Image::new(image, Layer::new(size, layer, encoding, channels));
        write_exr_blocks(&image, &mut file, pixels, cancel, cpu)
    } else {
        let make_channel = |name| ChannelDescription::named(name, SampleType::F16);
        let rgb = SpecificChannels::build()
            .with_channel_details::<f32>(make_channel("R"))
            .with_channel_details::<f32>(make_channel("G"))
            .with_channel_details::<f32>(make_channel("B"));
        let get_rgb = |index| {
            (
                f32::from_le_bytes(samples[2 * pixels + index]),
                f32::from_le_bytes(samples[index]),
                f32::from_le_bytes(samples[pixels + index]),
            )
        };
        if preserve_alpha {
            let channels =
                rgb.with_channel_details::<f32>(make_channel("A")).with_pixel_fn(|Vec2(x, y)| {
                    let index = y * size.width() + x;
                    let (r, g, b) = get_rgb(index);
                    (r, g, b, f32::from_le_bytes(samples[3 * pixels + index]))
                });
            let image = Image::new(image, Layer::new(size, layer, encoding, channels));
            write_exr_blocks(&image, &mut file, pixels, cancel, cpu)
        } else {
            let channels = rgb.with_pixel_fn(|Vec2(x, y)| get_rgb(y * size.width() + x));
            let image = Image::new(image, Layer::new(size, layer, encoding, channels));
            write_exr_blocks(&image, &mut file, pixels, cancel, cpu)
        }
    };
    result.map_err(|error| format!("cannot encode OpenEXR frame {}: {error}", path.display()))?;
    file.flush()
        .map_err(|error| format!("cannot finish OpenEXR frame {}: {error}", path.display()))
}

fn write_exr_blocks<'image, L: exr::image::write::layers::WritableLayers<'image>>(
    image: &'image exr::image::Image<L>,
    file: &mut (impl Write + Seek),
    pixels: usize,
    cancel: &ExecutionCancellationToken,
    cpu: &TimelineCpuVisualExecutionLease,
) -> exr::error::UnitResult {
    use exr::block::{self, writer::ChunksWriter, UncompressedBlock};
    use exr::image::write::layers::LayersWriter;

    let headers = image.layer_data.infer_headers(&image.attributes);
    let layers = image.layer_data.create_writer(&headers);
    block::write(file, headers, true, |meta, writer| {
        let headers = &meta.headers;
        cpu.try_for_each_ordered(
            pixels,
            block::enumerate_ordered_header_block_indices(headers),
            |(slot, index)| {
                if cancel.is_canceled() {
                    return Err(io::Error::other("OpenEXR encoding canceled").into());
                }
                let data = layers.extract_uncompressed_block(headers, index);
                UncompressedBlock { index, data }
                    .compress_to_chunk(headers)
                    .map(|chunk| (slot, chunk))
            },
            |(slot, chunk)| writer.write_chunk(slot, chunk),
        )
    })
}

/// Abort the synchronous per-frame writer at the next compressed block write.
struct CancellableExrFile<'a> {
    file: std::fs::File,
    cancel: &'a ExecutionCancellationToken,
}

impl CancellableExrFile<'_> {
    fn check_cancel(&self) -> io::Result<()> {
        if self.cancel.is_canceled() {
            return Err(io::Error::other("OpenEXR encoding canceled"));
        }
        Ok(())
    }
}

impl Write for CancellableExrFile<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.check_cancel()?;
        self.file.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.check_cancel()?;
        self.file.flush()
    }
}

impl Seek for CancellableExrFile<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.check_cancel()?;
        self.file.seek(pos)
    }
}

/// Encode one exact Float32 TIFF frame without an integer or RGBA8 seam.
pub(crate) fn write_native_tiff_float_frame(
    path: &Path,
    width: u32,
    height: u32,
    alpha_mode: ExportAlphaMode,
    frame_contract: ExportFrameContract,
    frame_bytes: &[u8],
) -> Result<(), String> {
    if frame_contract != ExportFrameContract::FloatMasterRgba32 {
        return Err("native TIFF Float32 encoder received a non-Float32 frame contract".to_owned());
    }
    let rgba = frame_contract
        .to_rgba_f32(frame_bytes)
        .map_err(|error| format!("cannot unpack TIFF Float32 frame: {error}"))?;
    let file = std::fs::File::create_new(path).map_err(|error| {
        format!(
            "cannot create TIFF Float32 frame {}: {error}",
            path.display()
        )
    })?;
    let mut encoder = tiff::encoder::TiffEncoder::new(BufWriter::new(file))
        .map_err(|error| format!("cannot initialize TIFF Float32 encoder: {error}"))?;
    if alpha_mode == ExportAlphaMode::Preserve {
        encoder
            .write_image::<tiff::encoder::colortype::RGBA32Float>(width, height, &rgba)
            .map_err(|error| {
                format!(
                    "cannot encode TIFF Float32 frame {}: {error}",
                    path.display()
                )
            })
    } else {
        let rgb = rgba
            .chunks_exact(4)
            .flat_map(|pixel| pixel[..3].iter().copied())
            .collect::<Vec<_>>();
        encoder
            .write_image::<tiff::encoder::colortype::RGB32Float>(width, height, &rgb)
            .map_err(|error| {
                format!(
                    "cannot encode TIFF Float32 frame {}: {error}",
                    path.display()
                )
            })
    }
}

/// Independently validate every frame and durably add the complete manifest.
pub(crate) fn validate_and_write_manifest(
    directory: &Path,
    contract: ImageSequenceValidationContract,
    cancel: &ExecutionCancellationToken,
    cpu: &TimelineCpuVisualExecutionLease,
) -> Result<(), String> {
    let expected_count = usize::try_from(contract.frame_count)
        .map_err(|_| "image-sequence frame count exceeds addressable memory".to_owned())?;
    let actual_entries = std::fs::read_dir(directory)
        .map_err(|error| format!("cannot enumerate image-sequence staging directory: {error}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("cannot enumerate image-sequence staging entry: {error}"))?;
    if actual_entries.len() != expected_count {
        return Err(format!(
            "image sequence contains {} objects; expected exactly {} frames",
            actual_entries.len(),
            expected_count
        ));
    }

    let mut frames = Vec::with_capacity(expected_count);
    for index in 0..contract.frame_count {
        if cancel.is_canceled() {
            return Err("image-sequence validation cancelled".to_owned());
        }
        let file_name = frame_file_name(index, contract.format);
        let path = directory.join(&file_name);
        let metadata = std::fs::symlink_metadata(&path)
            .map_err(|error| format!("missing image-sequence frame {file_name}: {error}"))?;
        if !metadata.file_type().is_file() {
            return Err(format!(
                "image-sequence object is not a regular file: {file_name}"
            ));
        }
        validate_frame_decode(&path, contract, cancel, cpu)?;
        frames.push(ImageSequenceFrameManifest {
            index,
            file_name,
            byte_len: metadata.len(),
            sha256: sha256_file(&path, cancel, "image-sequence frame")?,
        });
    }

    let encoding = resolve_image_sequence_encoding(contract.format, contract.alpha_mode)
        .map_err(|error| format!("image-sequence manifest contract is invalid: {error}"))?;
    let manifest = ImageSequenceManifest {
        schema_version: 3,
        format: contract.format,
        frame_contract: encoding.frame,
        output_pixel_format: encoding.output_pixel_format.to_owned(),
        frame_count: contract.frame_count,
        width: contract.width,
        height: contract.height,
        frame_rate: contract.frame_rate,
        color_space: contract.color_space,
        alpha_mode: contract.alpha_mode,
        alpha_association: if contract.alpha_mode != ExportAlphaMode::Preserve {
            "opaque"
        } else if image_sequence_uses_associated_alpha(contract.format, encoding.frame) {
            "premultiplied"
        } else {
            "straight"
        }
        .to_owned(),
        frames,
    };
    let bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|error| format!("cannot serialize image-sequence manifest: {error}"))?;
    mondrian_storage::write_durable_file_atomically(&directory.join(MANIFEST_FILE_NAME), &bytes)
        .map_err(|error| format!("cannot durably publish image-sequence manifest: {error}"))?;
    Ok(())
}

fn validate_frame_decode(
    path: &Path,
    contract: ImageSequenceValidationContract,
    cancel: &ExecutionCancellationToken,
    cpu: &TimelineCpuVisualExecutionLease,
) -> Result<(), String> {
    if contract.format == ImageSequenceFormat::Dpx16 {
        return validate_dpx16_frame(path, contract);
    }
    if matches!(
        contract.format,
        ImageSequenceFormat::OpenExrHalf | ImageSequenceFormat::OpenExrFloat
    ) {
        return validate_native_exr_frame(path, contract, cancel, cpu);
    }
    if matches!(
        contract.format,
        ImageSequenceFormat::Tiff16 | ImageSequenceFormat::TiffFloat
    ) {
        return validate_tiff_frame(path, contract);
    }
    let reader = image::ImageReader::open(path)
        .map_err(|error| format!("cannot open encoded frame {}: {error}", path.display()))?
        .with_guessed_format()
        .map_err(|error| format!("cannot identify encoded frame {}: {error}", path.display()))?;
    let expected_format = match contract.format {
        ImageSequenceFormat::Png8 | ImageSequenceFormat::Png16 => image::ImageFormat::Png,
        ImageSequenceFormat::OpenExrHalf
        | ImageSequenceFormat::OpenExrFloat
        | ImageSequenceFormat::Dpx16
        | ImageSequenceFormat::Tiff16
        | ImageSequenceFormat::TiffFloat => {
            unreachable!("specialized validation returned above")
        }
    };
    if reader.format() != Some(expected_format) {
        return Err(format!(
            "encoded frame format does not match {:?}: {}",
            contract.format,
            path.display()
        ));
    }
    let decoded = reader
        .decode()
        .map_err(|error| format!("cannot decode encoded frame {}: {error}", path.display()))?;
    if decoded.width() != contract.width || decoded.height() != contract.height {
        return Err(format!(
            "encoded frame dimensions are {}x{}, expected {}x{}: {}",
            decoded.width(),
            decoded.height(),
            contract.width,
            contract.height,
            path.display()
        ));
    }
    let carries_alpha = decoded.color().has_alpha();
    if carries_alpha != (contract.alpha_mode == ExportAlphaMode::Preserve) {
        return Err(format!(
            "encoded frame alpha contract mismatch (has_alpha={carries_alpha}): {}",
            path.display()
        ));
    }
    let expected_color = match (contract.format, carries_alpha) {
        (ImageSequenceFormat::Png8, false) => image::ColorType::Rgb8,
        (ImageSequenceFormat::Png8, true) => image::ColorType::Rgba8,
        (ImageSequenceFormat::Png16, false) => image::ColorType::Rgb16,
        (ImageSequenceFormat::Png16, true) => image::ColorType::Rgba16,
        (
            ImageSequenceFormat::OpenExrHalf
            | ImageSequenceFormat::OpenExrFloat
            | ImageSequenceFormat::Dpx16
            | ImageSequenceFormat::Tiff16
            | ImageSequenceFormat::TiffFloat,
            _,
        ) => unreachable!("specialized validation returned above"),
    };
    if decoded.color() != expected_color {
        return Err(format!(
            "encoded frame sample/channel contract is {:?}, expected {:?}: {}",
            decoded.color(),
            expected_color,
            path.display()
        ));
    }
    Ok(())
}

fn validate_tiff_frame(
    path: &Path,
    contract: ImageSequenceValidationContract,
) -> Result<(), String> {
    use tiff::decoder::{Decoder, DecodingResult};

    let file = std::fs::File::open(path)
        .map_err(|error| format!("cannot open TIFF frame {}: {error}", path.display()))?;
    let mut decoder = Decoder::new(BufReader::new(file))
        .map_err(|error| format!("cannot read TIFF header {}: {error}", path.display()))?;
    let dimensions = decoder
        .dimensions()
        .map_err(|error| format!("cannot read TIFF dimensions {}: {error}", path.display()))?;
    if dimensions != (contract.width, contract.height) {
        return Err(format!(
            "TIFF dimensions are {}x{}, expected {}x{}: {}",
            dimensions.0,
            dimensions.1,
            contract.width,
            contract.height,
            path.display()
        ));
    }
    let expected_alpha = contract.alpha_mode == ExportAlphaMode::Preserve;
    let color = decoder
        .colortype()
        .map_err(|error| format!("cannot read TIFF color type {}: {error}", path.display()))?;
    let expected_color = match (contract.format, expected_alpha) {
        (ImageSequenceFormat::Tiff16, false) => tiff::ColorType::RGB(16),
        (ImageSequenceFormat::Tiff16, true) => tiff::ColorType::RGBA(16),
        (ImageSequenceFormat::TiffFloat, false) => tiff::ColorType::RGB(32),
        (ImageSequenceFormat::TiffFloat, true) => tiff::ColorType::RGBA(32),
        _ => return Err("non-TIFF format entered TIFF validation".to_owned()),
    };
    if color != expected_color {
        return Err(format!(
            "TIFF color type is {color:?}, expected {expected_color:?}: {}",
            path.display()
        ));
    }
    let decoded = decoder
        .read_image()
        .map_err(|error| format!("cannot decode TIFF frame {}: {error}", path.display()))?;
    let scalar_matches = matches!(
        (contract.format, decoded),
        (ImageSequenceFormat::Tiff16, DecodingResult::U16(_))
            | (ImageSequenceFormat::TiffFloat, DecodingResult::F32(_))
    );
    if !scalar_matches {
        return Err(format!(
            "TIFF scalar representation does not match {:?}: {}",
            contract.format,
            path.display()
        ));
    }
    Ok(())
}

fn validate_native_exr_frame(
    path: &Path,
    contract: ImageSequenceValidationContract,
    cancel: &ExecutionCancellationToken,
    cpu: &TimelineCpuVisualExecutionLease,
) -> Result<(), String> {
    use exr::block::{self, reader::ChunksReader};

    let decode_error = |error| format!("cannot decode OpenEXR frame {}: {error}", path.display());
    let file = std::fs::File::open(path)
        .map_err(|error| format!("cannot open OpenEXR frame {}: {error}", path.display()))?;
    let reader = block::read(BufReader::new(file), true).map_err(decode_error)?;
    validate_exr_channel_storage(path, contract, reader.headers())?;
    // Read chunks in file order and decode at most one per admitted worker.
    // Only the validated block index survives decompression.
    let remaining: std::collections::HashSet<_> =
        block::enumerate_ordered_header_block_indices(reader.headers())
            .map(|(_, index)| index)
            .collect();
    let remaining = parking_lot::Mutex::new(remaining);
    let mut chunks = reader.filter_chunks(true, |_, _, _| true).map_err(decode_error)?;
    let metadata = chunks.meta_data().clone();
    let chunks = std::iter::from_fn(|| {
        if cancel.is_canceled() {
            return None;
        }
        chunks.next()
    });
    let pixels = (contract.width as usize).saturating_mul(contract.height as usize);
    // Only coverage matters here. A slow ZIP block need not hold up the
    // next reads. Never hold the coverage lock during I/O or decompression.
    cpu.try_for_each_unordered(pixels, chunks, |chunk| {
        if cancel.is_canceled() {
            return Err("image-sequence validation cancelled".to_owned());
        }
        let index = block::UncompressedBlock::decompress_chunk(
            chunk.map_err(decode_error)?,
            &metadata,
            true,
        )
        .map_err(decode_error)?
        .index;
        if !remaining.lock().remove(&index) {
            return Err(format!(
                "unexpected OpenEXR pixel block: {}",
                path.display()
            ));
        }
        Ok(())
    })?;
    if cancel.is_canceled() {
        return Err("image-sequence validation cancelled".to_owned());
    }
    if !remaining.into_inner().is_empty() {
        return Err(format!(
            "OpenEXR frame is missing pixel blocks: {}",
            path.display()
        ));
    }
    Ok(())
}

fn validate_exr_channel_storage(
    path: &Path,
    contract: ImageSequenceValidationContract,
    headers: &[exr::meta::header::Header],
) -> Result<(), String> {
    use exr::prelude::SampleType;

    let [header] = headers else {
        return Err(format!(
            "OpenEXR master must contain exactly one layer: {}",
            path.display()
        ));
    };
    if header.layer_size.width() != contract.width as usize
        || header.layer_size.height() != contract.height as usize
    {
        return Err(format!(
            "OpenEXR data window does not match export raster: {}",
            path.display()
        ));
    }
    if header.shared_attributes.chromaticities != Some(exr_chromaticities(contract.color_space)?) {
        return Err(format!(
            "OpenEXR chromaticities do not match {:?}: {}",
            contract.color_space,
            path.display(),
        ));
    }
    if header.shared_attributes.pixel_aspect != contract.sample_aspect_ratio.to_f64() as f32
        || header.own_attributes.frames_per_second != Some(exr_frame_rate(contract.frame_rate)?)
    {
        return Err(format!(
            "OpenEXR picture metadata does not match export sample aspect ratio or frame rate: {}",
            path.display(),
        ));
    }
    let expected_sample = match contract.format {
        ImageSequenceFormat::OpenExrHalf => SampleType::F16,
        ImageSequenceFormat::OpenExrFloat => SampleType::F32,
        _ => return Err("non-OpenEXR format entered EXR validation".to_owned()),
    };
    let expected_channels = if contract.alpha_mode == ExportAlphaMode::Preserve {
        ["A", "B", "G", "R"].as_slice()
    } else {
        ["B", "G", "R"].as_slice()
    };
    let actual_channels = header
        .channels
        .list
        .iter()
        .map(|channel| channel.name.to_string())
        .collect::<Vec<_>>();
    if actual_channels.iter().map(String::as_str).collect::<Vec<_>>() != expected_channels {
        return Err(format!(
            "OpenEXR channels {:?} do not match {:?}: {}",
            actual_channels,
            expected_channels,
            path.display()
        ));
    }
    if header
        .channels
        .list
        .iter()
        .any(|channel| channel.sample_type != expected_sample)
    {
        return Err(format!(
            "OpenEXR channel sample type does not match {:?}: {}",
            expected_sample,
            path.display()
        ));
    }
    Ok(())
}

fn validate_dpx16_frame(
    path: &Path,
    contract: ImageSequenceValidationContract,
) -> Result<(), String> {
    let header = std::fs::read(path)
        .map_err(|error| format!("cannot read DPX frame {}: {error}", path.display()))?;
    if header.len() < 804 {
        return Err(format!("DPX header is truncated: {}", path.display()));
    }
    let big_endian = match &header[..4] {
        b"SDPX" => true,
        b"XPDS" => false,
        _ => return Err(format!("DPX magic is invalid: {}", path.display())),
    };
    let read_u32 = |offset: usize| {
        let bytes = [
            header[offset],
            header[offset + 1],
            header[offset + 2],
            header[offset + 3],
        ];
        if big_endian {
            u32::from_be_bytes(bytes)
        } else {
            u32::from_le_bytes(bytes)
        }
    };
    let width = read_u32(772);
    let height = read_u32(776);
    if width != contract.width || height != contract.height {
        return Err(format!(
            "DPX dimensions are {width}x{height}, expected {}x{}: {}",
            contract.width,
            contract.height,
            path.display()
        ));
    }
    if header[800] != 50 || header[803] != 16 {
        return Err(format!(
            "DPX image element is not 16-bit RGB (descriptor={}, bits={}): {}",
            header[800],
            header[803],
            path.display()
        ));
    }
    let mut command = mondrian_media::ffmpeg_command().map_err(|error| error.to_string())?;
    let output = command
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-i")
        .arg(path)
        .arg("-frames:v")
        .arg("1")
        .arg("-f")
        .arg("null")
        .arg("-")
        .output()
        .map_err(|error| format!("cannot launch independent DPX decode: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "DPX decode validation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_renderer::{TimelineCompositeScratch, TimelineCpuExecutionPolicy};
    use std::io::Write;
    use std::process::Stdio;

    fn cpu_execution(workers: usize) -> TimelineCpuVisualExecutionLease {
        let mut scratch = TimelineCompositeScratch::default();
        scratch.reconfigure_cpu_execution(TimelineCpuExecutionPolicy::new(workers, 1));
        scratch.cpu_visual_execution_lease()
    }

    fn contract(frame_count: u64) -> ImageSequenceValidationContract {
        ImageSequenceValidationContract {
            format: ImageSequenceFormat::Png8,
            frame_count,
            width: 4,
            height: 3,
            frame_rate: Rational::FPS_25,
            sample_aspect_ratio: SampleAspectRatio::SQUARE,
            color_space: ColorSpace::Srgb,
            alpha_mode: ExportAlphaMode::Preserve,
        }
    }

    #[test]
    fn native_staged_frame_has_exactly_one_writer() {
        let cpu = cpu_execution(1);
        let cancel = ExecutionCancellationToken::new();
        for format in [
            ImageSequenceFormat::OpenExrHalf,
            ImageSequenceFormat::OpenExrFloat,
            ImageSequenceFormat::TiffFloat,
        ] {
            let directory = tempfile::tempdir().unwrap();
            let contract = ImageSequenceValidationContract {
                format,
                color_space: ColorSpace::LinearRec709,
                ..contract(1)
            };
            let frame = resolve_image_sequence_encoding(format, contract.alpha_mode).unwrap().frame;
            let path = directory.path().join(frame_file_name(0, format));
            let pixel_count = (contract.width * contract.height) as usize;
            let pixels = [0.25, 0.75].map(|red| {
                let rgba = [red, 0.0, 0.0, 1.0].repeat(pixel_count);
                frame.pack_rgba_f32(&rgba).unwrap()
            });
            let start = std::sync::Barrier::new(2);
            let encode = |bytes: &[u8]| {
                start.wait();
                write_native_image_sequence_frame(&path, contract, frame, bytes, &cancel, &cpu)
            };
            let winner = std::thread::scope(|scope| {
                let first = scope.spawn(|| encode(&pixels[0]));
                let second = encode(&pixels[1]);
                match (first.join().unwrap(), second) {
                    (Ok(()), Err(error)) if error.contains("cannot create") => 0,
                    (Err(error), Ok(())) if error.contains("cannot create") => 1,
                    outcomes => panic!("{format:?} expected one creator, got {outcomes:?}"),
                }
            });
            validate_frame_decode(&path, contract, &cancel, &cpu).unwrap();

            let control = tempfile::tempdir().unwrap();
            let expected = control.path().join(frame_file_name(0, format));
            write_native_image_sequence_frame(
                &expected,
                contract,
                frame,
                &pixels[winner],
                &cancel,
                &cpu,
            )
            .unwrap();
            assert_eq!(
                std::fs::read(&path).unwrap(),
                std::fs::read(&expected).unwrap()
            );
        }
    }

    #[test]
    fn complete_decodable_sequence_receives_content_identity_manifest() {
        let directory = tempfile::tempdir().expect("temporary sequence directory");
        for index in 0..2 {
            image::RgbaImage::from_pixel(4, 3, image::Rgba([index as u8, 20, 30, 128]))
                .save(directory.path().join(frame_file_name(index, ImageSequenceFormat::Png8)))
                .expect("write PNG fixture");
        }

        validate_and_write_manifest(
            directory.path(),
            contract(2),
            &ExecutionCancellationToken::new(),
            &cpu_execution(1),
        )
        .expect("complete sequence should validate");

        let manifest: ImageSequenceManifest = serde_json::from_slice(
            &std::fs::read(directory.path().join(MANIFEST_FILE_NAME)).expect("read manifest"),
        )
        .expect("parse manifest");
        assert_eq!(manifest.frame_count, 2);
        assert_eq!(manifest.frames.len(), 2);
        assert!(manifest.frames.iter().all(|frame| frame.sha256.len() == 64));
    }

    #[test]
    fn missing_or_extra_namespace_objects_fail_closed_before_manifest() {
        let directory = tempfile::tempdir().expect("temporary sequence directory");
        image::RgbaImage::new(4, 3)
            .save(directory.path().join(frame_file_name(0, ImageSequenceFormat::Png8)))
            .expect("write PNG fixture");
        std::fs::write(directory.path().join("unexpected.txt"), b"not a frame")
            .expect("write unexpected object");

        let error = validate_and_write_manifest(
            directory.path(),
            contract(1),
            &ExecutionCancellationToken::new(),
            &cpu_execution(1),
        )
        .expect_err("extra objects must invalidate sequence completeness");
        assert!(error.contains("expected exactly 1 frames"));
        assert!(!directory.path().join(MANIFEST_FILE_NAME).exists());
    }

    #[test]
    fn corrupt_png_fails_independent_decode_validation() {
        let directory = tempfile::tempdir().expect("temporary sequence directory");
        std::fs::write(
            directory.path().join(frame_file_name(0, ImageSequenceFormat::Png8)),
            b"not a PNG",
        )
        .expect("write corrupt fixture");

        let error = validate_and_write_manifest(
            directory.path(),
            contract(1),
            &ExecutionCancellationToken::new(),
            &cpu_execution(1),
        )
        .expect_err("corrupt frame must fail independent decode");
        assert!(error.contains("not PNG") || error.contains("decode"));
    }

    fn assert_extended_float_samples_survive(
        path: &Path,
        format: ImageSequenceFormat,
        alpha_mode: ExportAlphaMode,
        expected: [f32; 4],
    ) {
        let (actual_samples, tolerance) = match format {
            ImageSequenceFormat::OpenExrHalf | ImageSequenceFormat::OpenExrFloat => {
                let image = exr::prelude::read_all_flat_layers_from_file(path)
                    .expect("decode float OpenEXR proof frame");
                let layer = image.layer_data.first().expect("one OpenEXR layer");
                let sample = |name: &str| {
                    layer
                        .channel_data
                        .list
                        .iter()
                        .find(|channel| channel.name.to_string() == name)
                        .unwrap_or_else(|| panic!("missing OpenEXR {name} channel"))
                        .sample_data
                        .values_as_f32()
                        .next()
                        .unwrap_or_else(|| panic!("empty OpenEXR {name} channel"))
                };
                (
                    [
                        sample("R"),
                        sample("G"),
                        sample("B"),
                        if alpha_mode == ExportAlphaMode::Preserve {
                            sample("A")
                        } else {
                            1.
                        },
                    ],
                    if format == ImageSequenceFormat::OpenExrHalf {
                        1.0e-3
                    } else {
                        1.0e-6
                    },
                )
            }
            ImageSequenceFormat::TiffFloat => {
                let file = std::fs::File::open(path).expect("open float TIFF proof frame");
                let mut decoder = tiff::decoder::Decoder::new(BufReader::new(file))
                    .expect("decode float TIFF proof frame");
                let tiff::decoder::DecodingResult::F32(samples) =
                    decoder.read_image().expect("read float TIFF samples")
                else {
                    panic!("float TIFF proof frame did not decode as Float32");
                };
                ([samples[0], samples[1], samples[2], samples[3]], 1.0e-6)
            }
            _ => return,
        };

        let expected = if alpha_mode == ExportAlphaMode::Preserve
            && matches!(
                format,
                ImageSequenceFormat::OpenExrHalf | ImageSequenceFormat::OpenExrFloat
            ) {
            [
                expected[0] * expected[3],
                expected[1] * expected[3],
                expected[2] * expected[3],
                expected[3],
            ]
        } else {
            expected
        };
        for (channel, (actual, expected)) in actual_samples.into_iter().zip(expected).enumerate() {
            assert!(
                (actual - expected).abs() <= tolerance,
                "{format:?} channel {channel} changed extended-range sample: actual={actual}, expected={expected}, decoded={actual_samples:?}"
            );
        }
    }

    #[test]
    fn high_precision_representation_matrix_encodes_and_validates_exact_storage() {
        let cases = [
            (ImageSequenceFormat::Png16, ExportAlphaMode::Preserve),
            (ImageSequenceFormat::OpenExrHalf, ExportAlphaMode::Preserve),
            (ImageSequenceFormat::OpenExrFloat, ExportAlphaMode::Preserve),
            (
                ImageSequenceFormat::OpenExrHalf,
                ExportAlphaMode::FlattenBlack,
            ),
            (
                ImageSequenceFormat::OpenExrFloat,
                ExportAlphaMode::FlattenBlack,
            ),
            (ImageSequenceFormat::Dpx16, ExportAlphaMode::FlattenBlack),
            (ImageSequenceFormat::Tiff16, ExportAlphaMode::Preserve),
            (ImageSequenceFormat::TiffFloat, ExportAlphaMode::Preserve),
        ];
        let rgba = [
            -0.25_f32, 0.5, 3.0, 0.5, // remains above unity even after EXR association
            0.125, 0.75, 1.0, 1.0,
        ];

        for (format, alpha_mode) in cases {
            let mut rgba = rgba;
            if alpha_mode == ExportAlphaMode::FlattenBlack
                && matches!(
                    format,
                    ImageSequenceFormat::OpenExrHalf | ImageSequenceFormat::OpenExrFloat
                )
            {
                rgba[1] = 0.2345679;
                rgba[3] = 1.;
            }
            let directory = tempfile::tempdir().expect("temporary image master directory");
            let path = directory.path().join(frame_file_name(0, format));
            let encoding = resolve_image_sequence_encoding(format, alpha_mode)
                .expect("representation should resolve");
            let bytes = if image_sequence_uses_associated_alpha(format, encoding.frame) {
                ExportFrameContract::pack_associated_gbra_f32(
                    &rgba,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                )
            } else {
                encoding.frame.pack_rgba_f32(&rgba)
            }
            .expect("pack exact master frame");
            let contract = ImageSequenceValidationContract {
                format,
                frame_count: 1,
                width: 2,
                height: 1,
                frame_rate: Rational::new(24_000, 1_001),
                sample_aspect_ratio: SampleAspectRatio::new(4, 3).unwrap(),
                color_space: match (format, alpha_mode) {
                    (ImageSequenceFormat::OpenExrHalf, ExportAlphaMode::Preserve) => {
                        ColorSpace::AcesCg
                    }
                    (ImageSequenceFormat::OpenExrHalf, _) => ColorSpace::Aces2065_1,
                    (ImageSequenceFormat::OpenExrFloat, ExportAlphaMode::Preserve) => {
                        ColorSpace::LinearRec2020
                    }
                    (ImageSequenceFormat::OpenExrFloat, _) => ColorSpace::LinearP3D65,
                    (ImageSequenceFormat::Png16, _) => ColorSpace::Srgb,
                    _ => ColorSpace::LinearRec709,
                },
                alpha_mode,
            };
            match encoding.adapter {
                ImageSequenceEncoderAdapter::FfmpegImage2 => {
                    let mut command =
                        mondrian_media::ffmpeg_command().expect("admit image fixture command");
                    command
                        .arg("-y")
                        .arg("-hide_banner")
                        .arg("-loglevel")
                        .arg("error")
                        .arg("-f")
                        .arg("rawvideo")
                        .arg("-pix_fmt")
                        .arg(encoding.frame.ffmpeg_pix_fmt())
                        .arg("-s")
                        .arg("2x1")
                        .arg("-i")
                        .arg("pipe:0");
                    apply_ffmpeg_image_encoder_args(
                        &mut command,
                        format,
                        encoding.output_pixel_format,
                    )
                    .expect("FFmpeg representation lowering");
                    command
                        .arg("-frames:v")
                        .arg("1")
                        .arg("-f")
                        .arg("image2")
                        .arg(&path)
                        .stdin(Stdio::piped())
                        .stdout(Stdio::null())
                        .stderr(Stdio::piped());
                    let mut child = command.spawn().expect("launch bundled FFmpeg");
                    child
                        .stdin
                        .take()
                        .expect("FFmpeg stdin")
                        .write_all(&bytes)
                        .expect("write exact frame");
                    let output = child.wait_with_output().expect("wait for FFmpeg");
                    assert!(
                        output.status.success(),
                        "{format:?} encoding failed: {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                ImageSequenceEncoderAdapter::NativeFrame => {
                    write_native_image_sequence_frame(
                        &path,
                        contract,
                        encoding.frame,
                        &bytes,
                        &ExecutionCancellationToken::new(),
                        &cpu_execution(1),
                    )
                    .expect("native image encoding");
                }
            }

            validate_frame_decode(
                &path,
                contract,
                &ExecutionCancellationToken::new(),
                &cpu_execution(1),
            )
            .unwrap_or_else(|error| panic!("{format:?} validation failed: {error}"));
            if matches!(
                format,
                ImageSequenceFormat::OpenExrHalf | ImageSequenceFormat::OpenExrFloat
            ) {
                use exr::prelude::{MetaData, Vec2};
                let metadata = MetaData::read_from_file(&path, true).unwrap();
                let chromaticities = metadata.headers[0].shared_attributes.chromaticities.unwrap();
                let (expected_primary, expected_white) = match contract.color_space {
                    ColorSpace::AcesCg => (Vec2(0.713, 0.293), Vec2(0.32168, 0.33767)),
                    ColorSpace::Aces2065_1 => (Vec2(0.7347, 0.2653), Vec2(0.32168, 0.33767)),
                    ColorSpace::LinearRec2020 => (Vec2(0.708, 0.292), Vec2(0.3127, 0.3290)),
                    ColorSpace::LinearP3D65 => (Vec2(0.680, 0.320), Vec2(0.3127, 0.3290)),
                    _ => unreachable!("test declares a non-default EXR color space"),
                };
                assert_eq!(chromaticities.red, expected_primary);
                assert_eq!(chromaticities.white, expected_white);
                if contract.color_space == ColorSpace::Aces2065_1 {
                    assert_eq!(chromaticities.blue, Vec2(0.0001, -0.077));
                }
                let wrong = ImageSequenceValidationContract {
                    color_space: ColorSpace::LinearRec709,
                    ..contract
                };
                assert!(
                    validate_exr_channel_storage(&path, wrong, &metadata.headers)
                        .unwrap_err()
                        .contains("chromaticities")
                );
            }
            assert_extended_float_samples_survive(
                &path,
                format,
                alpha_mode,
                [rgba[0], rgba[1], rgba[2], rgba[3]],
            );
        }
    }

    #[test]
    fn float_master_alpha_outside_coverage_domain_fails_closed() {
        let error = ExportFrameContract::FloatMasterRgba32
            .pack_rgba_f32(&[0.0, 0.0, 0.0, 1.01])
            .expect_err("float alpha above one must fail");
        assert!(matches!(
            error,
            crate::frame_contract::ExportFramePackingError::AlphaOutOfRange { component_index: 3 }
        ));
    }

    #[test]
    fn float_exr_preserves_planar_samples_across_zip_blocks() {
        use exr::{image::FlatSamples, prelude::read_all_flat_layers_from_file};

        let width = 5;
        // ZIP scanline blocks contain 16 rows. Exercise a partial final block.
        let height = 33;
        let pixel_count = width * height;
        let serial = cpu_execution(1);
        let parallel = cpu_execution(2);
        for alpha_mode in [ExportAlphaMode::Preserve, ExportAlphaMode::FlattenBlack] {
            let directory = tempfile::tempdir().unwrap();
            let format = ImageSequenceFormat::OpenExrFloat;
            let contract = ImageSequenceValidationContract {
                format,
                frame_count: 1,
                width: width as u32,
                height: height as u32,
                frame_rate: Rational::new(25, 1),
                sample_aspect_ratio: SampleAspectRatio::SQUARE,
                color_space: ColorSpace::LinearRec709,
                alpha_mode,
            };
            let frame = resolve_image_sequence_encoding(format, alpha_mode).unwrap().frame;
            let names = if alpha_mode == ExportAlphaMode::Preserve {
                &["G", "B", "R", "A"][..]
            } else {
                &["G", "B", "R"][..]
            };
            let value = |plane: usize, pixel: usize| {
                if plane == 3 {
                    (pixel % 9) as f32 / 8.0
                } else {
                    (pixel as f32 - 71.0) / 16.0 + plane as f32
                }
            };
            let packed: Vec<_> = (0..names.len())
                .flat_map(|plane| {
                    (0..pixel_count).flat_map(move |pixel| value(plane, pixel).to_le_bytes())
                })
                .collect();
            let path = directory.path().join(format!("source-{alpha_mode:?}.exr"));
            let control = directory.path().join("serial.exr");
            let cancel = ExecutionCancellationToken::new();
            write_native_image_sequence_frame(&control, contract, frame, &packed, &cancel, &serial)
                .unwrap();
            write_native_image_sequence_frame(&path, contract, frame, &packed, &cancel, &parallel)
                .unwrap();
            assert_eq!(
                std::fs::read(&control).unwrap(),
                std::fs::read(&path).unwrap()
            );
            validate_native_exr_frame(&path, contract, &cancel, &parallel).unwrap();
            let image = read_all_flat_layers_from_file(path).unwrap();
            let [layer] = image.layer_data.as_slice() else {
                panic!("expected one scanline image");
            };
            assert_eq!(layer.channel_data.list.len(), names.len());
            for (plane, name) in names.iter().enumerate() {
                let channel = layer
                    .channel_data
                    .list
                    .iter()
                    .find(|channel| channel.name.to_string() == *name)
                    .unwrap();
                let FlatSamples::F32(samples) = &channel.sample_data else {
                    panic!("expected native Float32 {name} samples");
                };
                assert_eq!(samples.len(), pixel_count);
                for (pixel, sample) in samples.iter().enumerate() {
                    assert_eq!(
                        sample.to_bits(),
                        value(plane, pixel).to_bits(),
                        "{name} sample {pixel}"
                    );
                }
            }
            cancel.cancel();
            let error = write_native_image_sequence_frame(
                &directory.path().join("canceled.exr"),
                contract,
                frame,
                &packed,
                &cancel,
                &parallel,
            )
            .unwrap_err();
            assert!(error.contains("canceled"), "{error}");
        }
    }

    #[test]
    fn open_exr_staging_rejects_truncated_pixel_data_before_publication() {
        let directory = tempfile::tempdir().unwrap();
        let contract = ImageSequenceValidationContract {
            format: ImageSequenceFormat::OpenExrFloat,
            width: 8,
            height: 33,
            frame_count: 1,
            frame_rate: Rational::new(24, 1),
            sample_aspect_ratio: SampleAspectRatio::SQUARE,
            color_space: ColorSpace::LinearRec709,
            alpha_mode: ExportAlphaMode::Preserve,
        };
        let cancel = ExecutionCancellationToken::new();
        let path = directory.path().join(frame_file_name(0, contract.format));
        let cpu = cpu_execution(2);
        let pixels =
            vec![0; contract.width as usize * contract.height as usize * 4 * size_of::<f32>()];
        write_native_image_sequence_frame(
            &path,
            contract,
            ExportFrameContract::FloatMasterRgba32,
            &pixels,
            &cancel,
            &cpu,
        )
        .unwrap();
        validate_frame_decode(&path, contract, &cancel, &cpu).unwrap();

        let bytes = std::fs::metadata(&path).unwrap().len();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(bytes - 1)
            .unwrap();
        let error =
            validate_and_write_manifest(directory.path(), contract, &cancel, &cpu).unwrap_err();
        assert!(error.contains("cannot decode OpenEXR frame"), "{error}");
        assert!(!directory.path().join(MANIFEST_FILE_NAME).exists());
    }

    #[test]
    fn open_exr_half_rejects_finite_rgb_outside_half_range_before_encoding() {
        let encoding = resolve_image_sequence_encoding(
            ImageSequenceFormat::OpenExrHalf,
            ExportAlphaMode::Preserve,
        )
        .expect("OpenEXR Half contract");
        let bytes = encoding
            .frame
            .pack_rgba_f32(&[half::f16::MAX.to_f32() * 2.0, 0.0, 0.0, 1.0])
            .expect("Float32 seam accepts finite source");
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(frame_file_name(0, ImageSequenceFormat::OpenExrHalf));
        let contract = ImageSequenceValidationContract {
            format: ImageSequenceFormat::OpenExrHalf,
            width: 1,
            height: 1,
            color_space: ColorSpace::LinearRec709,
            ..contract(1)
        };
        let error = write_native_image_sequence_frame(
            &path,
            contract,
            encoding.frame,
            &bytes,
            &ExecutionCancellationToken::new(),
            &cpu_execution(1),
        )
        .expect_err("Half encoder admission must reject unrepresentable RGB");
        assert!(error.contains("finite Half range"));
        assert!(!path.exists());
    }
}
