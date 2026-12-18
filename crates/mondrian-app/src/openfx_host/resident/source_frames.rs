//! One invocation's already-resolved Source values. No decoder or time mapping
//! lives here: the graph owner supplies exact native OFX times and image values.
use super::{image_scratch::OpenFxImageScratch, *};
use crate::openfx_host::OpenFxClipComponent;
use serde::de::{SeqAccess, Visitor};
use std::sync::{Arc, Mutex};

#[cfg(any(windows, test))]
mod parallel_scan;
mod short_rgba;

#[cfg(test)]
#[path = "source_frames_tests.rs"]
mod tests;

const LIMIT: usize = 256;
// A Source mapping can carry one maximum-sized raster or several smaller
// slices. The owner admits the aggregate backing and retained images.
const MAX_SOURCE_MAPPING_BYTES: usize = MAX_FRAME_BYTES;

/// Layout of the mapped bytes only. Producer format remains a graph contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SourceLayout {
    pub components: OpenFxClipComponent,
    pub depth: NativePixelDepth,
}

impl SourceLayout {
    pub(super) const RGBA_FLOAT: Self = Self {
        components: OpenFxClipComponent::Rgba,
        depth: NativePixelDepth::Float,
    };

    fn pixel_bytes(self) -> usize {
        self.depth.pixel_bytes(self.components)
    }
}

/// One selected input's negotiated representation and nominal frame metadata.
/// Actual producer values can be outside that range. Each value must retain
/// this input's alpha/PAR/render scale, independently from output staging.
#[derive(Debug, Clone, Copy)]
pub(super) struct SourceFrameDomain {
    current: f64,
    first: f64,
    last: f64,
    format: mondrian_effects::EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
    layout: SourceLayout,
    allows_current_delivery: bool,
}

impl SourceFrameDomain {
    pub fn additional(
        timing: &OpenFxRenderTiming,
        sampling: mondrian_core::ImageSampling,
        format: mondrian_effects::EffectValueFormat,
    ) -> Self {
        Self {
            current: timing.frame,
            first: timing.first_frame,
            last: timing.last_frame,
            format,
            sampling,
            layout: SourceLayout::RGBA_FLOAT,
            allows_current_delivery: false,
        }
    }

    /// A connected port may deliver its real current image lazily. Initial
    /// additional Source histories still use `additional` to exclude duplicates.
    pub fn connected(
        current: f64,
        first: f64,
        last: f64,
        sampling: mondrian_core::ImageSampling,
        format: mondrian_effects::EffectValueFormat,
    ) -> Result<Self, OpenFxHostError> {
        let domain = Self {
            current,
            first,
            last,
            format,
            sampling,
            layout: SourceLayout::RGBA_FLOAT,
            allows_current_delivery: true,
        };
        domain.validate()?;
        Ok(domain)
    }

    pub(super) fn with_layout(mut self, layout: SourceLayout) -> Self {
        self.layout = layout;
        self
    }

    pub(super) fn with_components(mut self, components: OpenFxClipComponent) -> Self {
        self.layout.components = components;
        self
    }

    fn validate(self) -> Result<(), OpenFxHostError> {
        // Nominal input metadata need not cover the output's current instant.
        // The original producer admits actual values, including other times.
        if !(if self.allows_current_delivery {
            valid_native_nominal_frame_range(self.first, self.last)
        } else {
            valid_native_frame_range(self.first, self.last)
        }) || !self.current.is_finite()
            || (!self.allows_current_delivery
                && !admits_native_frame_sample(self.first, self.last, self.current))
            || self.format.precision() != mondrian_effects::EffectWorkingPrecision::Float32
        {
            return Err(invalid("invalid selected Source image domain"));
        }
        Ok(())
    }
}

/// Borrowed input from the original graph execution, in native OFX coordinates.
#[derive(Clone, Copy)]
pub(crate) struct SourceFrame<'a> {
    pub time: f64,
    pub x: i32,
    pub y: i32,
    pub frame: mondrian_effects::EffectFloatFrameView<'a>,
    pub rod: source_input::InputBounds,
    pub canonical_rod: [f64; 4],
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Descriptor {
    time: f64,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    offset: usize,
    bytes: usize,
    rod: source_input::InputBounds,
    canonical_rod: [f64; 4],
}

/// No pixel bytes or native addresses occur in control packets.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    backing: ManifestBacking,
    bytes: usize,
    layout: SourceLayout,
    #[serde(deserialize_with = "descriptors")]
    frames: Vec<Descriptor>,
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    #[serde(skip)]
    received_file: Option<fs::File>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ManifestBacking {
    File {
        path: PathBuf,
    },
    #[cfg(target_os = "windows")]
    ReadHandle {
        value: u64,
    },
    #[cfg(target_os = "linux")]
    CallbackFd,
    #[cfg(target_os = "macos")]
    Fileport {
        ticket: u64,
    },
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
fn received_file(manifest: &Manifest) -> Result<&fs::File, OpenFxHostError> {
    manifest
        .received_file
        .as_ref()
        .ok_or_else(|| invalid("Source descriptor was not admitted for this request"))
}

pub(super) fn required_optional<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Manifest>, D::Error> {
    Deserialize::deserialize(d)
}

fn descriptors<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Descriptor>, D::Error> {
    struct Bounded;
    impl<'de> Visitor<'de> for Bounded {
        type Value = Vec<Descriptor>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("at most 256 Source frame descriptors")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut frames = Vec::new();
            frames.try_reserve_exact(LIMIT).map_err(serde::de::Error::custom)?;
            if frames.capacity() > LIMIT {
                return Err(serde::de::Error::custom(
                    "Source descriptor capacity exceeds policy",
                ));
            }
            // Ignore untrusted size_hint: storage is bounded before any push.
            while let Some(frame) = seq.next_element::<Descriptor>()? {
                if frames.len() == LIMIT {
                    return Err(serde::de::Error::custom("too many Source frames"));
                }
                frames.push(frame);
            }
            Ok(frames)
        }
    }
    d.deserialize_seq(Bounded)
}

// Charged once in the existing resident owner estimate: both packet descriptor
// vectors and the child's native span, each at its explicit maximum capacity.
pub(crate) const fn storage_bytes() -> usize {
    LIMIT * 2 * std::mem::size_of::<Descriptor>()
        + (LIMIT + 1) * std::mem::size_of::<NativeSourceFrame>()
        + std::mem::size_of::<DeliveryBacking>()
        + VIEW_BYTES
}

// Mapping and strong/weak counts, once per original image in the worst case.
pub(super) const VIEW_BYTES: usize =
    std::mem::size_of::<memmap2::Mmap>() + 2 * std::mem::size_of::<usize>();

pub(super) fn refusal(bytes: usize) -> OpenFxHostError {
    OpenFxHostError::HostResourceRefused(
        mondrian_effects::EffectProcessorHostResourceRefusal::InputDelivery {
            required_bytes: bytes,
        },
    )
}

fn descriptor(
    source: SourceFrame<'_>,
    offset: usize,
    domain: SourceFrameDomain,
    region: Option<source_input::InputBounds>,
) -> Result<Descriptor, OpenFxHostError> {
    let frame = source.frame;
    let expected = domain.format;
    let actual = frame.format();
    // The C ABI's Float association admits Coverage values losslessly. Keep
    // actual Core frame metadata/pixels intact; narrowing or reassociation is
    // never implicit, and RGB domain/precision must still match exactly.
    let alpha_admitted = actual.alpha() == expected.alpha()
        || matches!(
            (actual.alpha(), expected.alpha()),
            (
                mondrian_core::ColorFrameAlpha::StraightCoverage,
                mondrian_core::ColorFrameAlpha::StraightFloat
            ) | (
                mondrian_core::ColorFrameAlpha::PremultipliedCoverage,
                mondrian_core::ColorFrameAlpha::PremultipliedFloat
            )
        );
    if actual.domain() != expected.domain()
        || actual.precision() != expected.precision()
        || !alpha_admitted
        || frame.sampling() != domain.sampling
    {
        return Err(invalid(
            "Source delivery changes the negotiated image representation",
        ));
    }
    validate_frame(
        frame.extent().width(),
        frame.extent().height(),
        frame.pixels().len(),
    )?;
    let bounds = source_input::InputBounds::from_extent(source.x, source.y, frame.extent())?;
    let coverage = region.unwrap_or(bounds);
    if !coverage.valid()
        || coverage.is_empty()
        || !bounds.contains(coverage)
        || (region.is_some() && !source.rod.contains(coverage))
    {
        return Err(invalid(
            "borrowed Source does not cover the requested window",
        ));
    }
    let width = (coverage.x2 - coverage.x1) as u32;
    let height = (coverage.y2 - coverage.y1) as u32;
    let value = Descriptor {
        time: source.time,
        x: coverage.x1,
        y: coverage.y1,
        width,
        height,
        offset,
        bytes: width as usize * height as usize * domain.layout.pixel_bytes(),
        rod: source.rod,
        canonical_rod: source.canonical_rod,
    };
    validate_descriptor(&value, domain)?;
    Ok(value)
}

fn validate_descriptor(d: &Descriptor, domain: SourceFrameDomain) -> Result<(), OpenFxHostError> {
    if !d.time.is_finite()
        || (!domain.allows_current_delivery && d.time == domain.current)
        || d.width == 0
        || d.height == 0
        || d.width > MAX_FRAME_AXIS
        || d.height > MAX_FRAME_AXIS
        || i64::from(d.x) + i64::from(d.width) > i64::from(i32::MAX)
        || i64::from(d.y) + i64::from(d.height) > i64::from(i32::MAX)
        || (d.width as usize)
            .checked_mul(d.height as usize)
            .and_then(|n| n.checked_mul(domain.layout.pixel_bytes()))
            != Some(d.bytes)
        || !d.offset.is_multiple_of(domain.layout.pixel_bytes())
        || !d.rod.matches_support(d.canonical_rod, domain.sampling)
        || !d.rod.valid()
        || d.rod.is_empty()
        || i64::from(d.rod.x2) - i64::from(d.rod.x1) > i64::from(MAX_FRAME_AXIS)
        || i64::from(d.rod.y2) - i64::from(d.rod.y1) > i64::from(MAX_FRAME_AXIS)
        || !d.rod.overlaps(source_input::InputBounds::from_extent(
            d.x,
            d.y,
            mondrian_effects::EffectFrameExtent::new(d.width, d.height),
        )?)
    {
        return Err(invalid(
            "invalid Source delivery time, bounds or byte range",
        ));
    }
    Ok(())
}

// The descriptor proves containment in the admitted raster. Translate the
// bottom-up native bounds to top-down rows and pack into the existing mapping.
fn copy_source_region(
    destination: &mut [u8],
    source: SourceFrame<'_>,
    descriptor: &Descriptor,
    layout: SourceLayout,
    checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
) -> Result<(), OpenFxHostError> {
    let stride = source.frame.extent().width() as usize;
    let width = descriptor.width as usize;
    let x = (descriptor.x - source.x) as usize;
    let top = (i64::from(source.y) + i64::from(source.frame.extent().height())
        - i64::from(descriptor.y)
        - i64::from(descriptor.height)) as usize;
    let pixels = source.frame.pixels();
    let components = layout.components;
    if layout == SourceLayout::RGBA_FLOAT && width == stride {
        let offset = top * stride;
        return copy_native_input(
            destination,
            &pixels[offset..offset + width * descriptor.height as usize],
            checkpoint,
        );
    }
    let row_bytes = width * layout.pixel_bytes();
    let rows_per_checkpoint = FRAME_TRANSFER_BYTES / row_bytes;
    for (row, row_destination) in destination.chunks_exact_mut(row_bytes).enumerate() {
        if row % rows_per_checkpoint == 0 {
            checkpoint()?;
        }
        let start = (top + row) * stride + x;
        let source_row = &pixels[start..start + width];
        if layout.depth != NativePixelDepth::Float {
            pack_narrow_row(row_destination, source_row, layout)?;
            continue;
        }
        match components {
            OpenFxClipComponent::Rgba => {
                row_destination.copy_from_slice(bytemuck::cast_slice(source_row));
            }
            OpenFxClipComponent::Rgb => {
                let rgb = bytemuck::try_cast_slice_mut::<u8, [f32; 3]>(row_destination)
                    .map_err(|_| invalid("unaligned RGB Source backing"))?;
                for (color, pixel) in rgb.iter_mut().zip(source_row) {
                    *color = [pixel[0], pixel[1], pixel[2]];
                }
            }
            OpenFxClipComponent::Alpha => {
                let alpha = bytemuck::try_cast_slice_mut::<u8, f32>(row_destination)
                    .map_err(|_| invalid("unaligned Alpha Source backing"))?;
                for (coverage, pixel) in alpha.iter_mut().zip(source_row) {
                    *coverage = pixel[3];
                }
            }
        }
    }
    checkpoint()
}

// Integer storage maps [0, 1] to the unsigned range. Binary16 instead keeps
// the signed floating-point domain and applies round-to-nearest-even.
fn pack_narrow_row(
    destination: &mut [u8],
    source: &[[f32; 4]],
    layout: SourceLayout,
) -> Result<(), OpenFxHostError> {
    match layout.depth {
        NativePixelDepth::Byte if layout.components == OpenFxClipComponent::Rgba => {
            mondrian_core::rgba8_quantization::quantize_rgba8_into(source, destination);
        }
        NativePixelDepth::Byte => {
            pack_channels(destination, source, layout.components, quantize_byte);
        }
        NativePixelDepth::Short => {
            // The mapping starts aligned and all row offsets are in whole pixels.
            let destination = bytemuck::try_cast_slice_mut::<u8, u16>(destination)
                .map_err(|_| invalid("unaligned Short Source backing"))?;
            if layout.components == OpenFxClipComponent::Rgba {
                short_rgba::pack(destination, source);
            } else {
                pack_channels(destination, source, layout.components, quantize_short);
            }
        }
        NativePixelDepth::Half => {
            let destination = bytemuck::try_cast_slice_mut::<u8, u16>(destination)
                .map_err(|_| invalid("unaligned Half Source backing"))?;
            if layout.components == OpenFxClipComponent::Rgba {
                use half::slice::{HalfBitsSliceExt, HalfFloatSliceExt};

                destination
                    .reinterpret_cast_mut::<half::f16>()
                    .convert_from_f32_slice(source.as_flattened());
            } else {
                pack_channels(destination, source, layout.components, |value| {
                    half::f16::from_f32(value).to_bits()
                });
            }
            if destination.iter().any(|&bits| !half::f16::from_bits(bits).is_finite()) {
                return Err(invalid("Source sample is outside the finite Half range"));
            }
        }
        NativePixelDepth::Float => unreachable!("narrow Source encoding"),
    }
    Ok(())
}

fn quantize_byte(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * f32::from(u8::MAX)).round() as u8
}

fn quantize_short(value: f32) -> u16 {
    (value.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16
}

fn pack_channels<T: Copy>(
    destination: &mut [T],
    source: &[[f32; 4]],
    components: OpenFxClipComponent,
    quantize: impl Fn(f32) -> T,
) {
    fn pack<T: Copy, const N: usize, const FIRST: usize>(
        destination: &mut [T],
        source: &[[f32; 4]],
        quantize: impl Fn(f32) -> T,
    ) {
        let (pixels, tail) = destination.as_chunks_mut::<N>();
        debug_assert_eq!(pixels.len(), source.len());
        debug_assert!(tail.is_empty());
        for (target, rgba) in pixels.iter_mut().zip(source) {
            *target = std::array::from_fn(|channel| quantize(rgba[FIRST + channel]));
        }
    }

    match components {
        OpenFxClipComponent::Rgba => pack::<T, 4, 0>(destination, source, quantize),
        OpenFxClipComponent::Rgb => pack::<T, 3, 0>(destination, source, quantize),
        OpenFxClipComponent::Alpha => pack::<T, 1, 3>(destination, source, quantize),
    }
}

/// Own the backing until the matching terminal response or child settlement.
/// A retained mapping stays immutable while native code can read that delivery.
#[derive(Debug)]
pub(super) struct Delivery {
    pub manifest: Manifest,
    pub _file: DeliveryBacking,
    transient_bytes: usize,
}

#[derive(Debug)]
pub(super) struct ReusableSourceMapping {
    file: tempfile::NamedTempFile,
    mapping: Mutex<memmap2::MmapMut>,
    pub(super) bytes: usize,
}

#[derive(Debug)]
pub(super) enum DeliveryBacking {
    File(tempfile::NamedTempFile),
    Reusable(Arc<ReusableSourceMapping>),
    #[cfg(target_os = "macos")]
    Shared(fs::File),
}

impl DeliveryBacking {
    /// Fileports travel independently of the control packet. For a file
    /// or reusable mapping, the Render publisher first checks whether it
    /// already duplicated a Windows handle into the worker.
    pub(super) fn transferred_out_of_band(&self) -> bool {
        match self {
            Self::File(_) | Self::Reusable(_) => false,
            #[cfg(target_os = "macos")]
            Self::Shared(_) => true,
        }
    }

    fn file(&self) -> &fs::File {
        match self {
            Self::File(file) => file.as_file(),
            Self::Reusable(slot) => slot.file.as_file(),
            #[cfg(target_os = "macos")]
            Self::Shared(file) => file,
        }
    }

    #[cfg(any(test, target_os = "linux"))]
    fn path(&self) -> &Path {
        match self {
            Self::File(file) => file.path(),
            Self::Reusable(slot) => slot.file.path(),
            #[cfg(target_os = "macos")]
            Self::Shared(_) => panic!("test requires filesystem-backed Source"),
        }
    }
}

impl Manifest {
    #[cfg(target_os = "windows")]
    pub(super) fn read_handle(&self) -> Option<u64> {
        match self.backing {
            ManifestBacking::ReadHandle { value } => Some(value),
            _ => None,
        }
    }

    /// Own the receiver handle before the request can be canceled.
    ///
    /// # Safety
    /// The manifest must come from the authenticated publisher's exact
    /// Render or outstanding InputReply on this worker's resident connection.
    /// No other manifest in the same packet may claim this handle.
    #[cfg(target_os = "windows")]
    pub(super) unsafe fn admit_read_handle(&mut self) -> Result<(), OpenFxHostError> {
        if let Some(value) = self.read_handle() {
            if self.received_file.is_some() {
                return Err(invalid("native Source handle already admitted"));
            }
            // SAFETY: the caller guarantees the publisher transferred this
            // unique receiver-local handle for the current request.
            self.received_file = Some(unsafe { super::source_handle::admit(value) }?);
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub(super) fn admit_callback_fd(
        &mut self,
        receiver: Option<&descriptor_channel::Receiver>,
        reply: descriptor_channel::InputReply,
    ) -> Result<(), OpenFxHostError> {
        if matches!(self.backing, ManifestBacking::CallbackFd) {
            let receiver = receiver.ok_or_else(|| invalid("unbound Source descriptor"))?;
            if self.received_file.is_some() {
                return Err(invalid("native Source descriptor already admitted"));
            }
            self.received_file = Some(receiver.receive(reply)?);
        } else if receiver.is_some() {
            return Err(invalid("pixel reply lacks its Source descriptor"));
        }
        Ok(())
    }

    pub fn count(&self) -> usize {
        self.frames.len()
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }
    pub(super) fn additional_count(&self, current: f64) -> usize {
        self.frames.iter().filter(|frame| frame.time != current).count()
    }
}

pub(super) enum DeliveryService {
    Checkpoint,
    Memory(usize),
    ReusableMemory(usize),
}

pub(super) enum SourceSampleValidation {
    /// Validate the original samples before a conversion could hide invalid data.
    BeforeConversion,
    /// The original producer's samples must be admitted before granting backing.
    BeforeDelivery,
}

/// Only the invocation's already published read-only loans can alias a new
/// callback. Scratch from a previous invocation is eligible for overwrite only.
#[derive(Default)]
pub(super) struct SourceReuse<'a> {
    pub scratch: Option<OpenFxImageScratch>,
    pub pending: &'a [DeliveryBacking],
}

impl SourceReuse<'_> {
    fn identical_loan(
        &self,
        pixels: &[u8],
        service: &mut dyn FnMut(DeliveryService) -> Result<bool, OpenFxHostError>,
    ) -> Result<Option<Arc<ReusableSourceMapping>>, OpenFxHostError> {
        // Bound the search independently of shutter samples. Adjacent taps
        // often coincide with the last tap or the initial current image.
        let Some((last, earlier)) = self.pending.split_last() else {
            return Ok(None);
        };
        'candidate: for backing in [Some(last), earlier.first()].into_iter().flatten() {
            let DeliveryBacking::Reusable(slot) = backing else {
                continue;
            };
            if slot.bytes != pixels.len() {
                continue;
            }
            // A live loan pins immutable bytes. Never hold the mapping lock
            // across a checkpoint or wait for another writer.
            for (i, block) in pixels.chunks(FRAME_TRANSFER_BYTES).enumerate() {
                service(DeliveryService::Checkpoint)?;
                let Ok(view) = slot.mapping.try_lock() else {
                    continue 'candidate;
                };
                let start = i * FRAME_TRANSFER_BYTES;
                if &view[start..start + block.len()] != block {
                    continue 'candidate;
                }
            }
            return Ok(Some(Arc::clone(slot)));
        }
        Ok(None)
    }
}

impl Delivery {
    #[cfg(target_os = "windows")]
    pub(super) fn duplicate_for_worker(
        mut self,
        peer: &std::process::Child,
    ) -> Result<Self, OpenFxHostError> {
        let value = super::source_handle::duplicate(self._file.file(), peer)?;
        self.manifest.backing = ManifestBacking::ReadHandle { value };
        Ok(self)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn send_for_callback(
        mut self,
        channel: &descriptor_channel::Sender,
        reply: descriptor_channel::InputReply,
    ) -> Result<Self, OpenFxHostError> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

        // Reopen read-only and match the live backing before granting it.
        // Opening a substituted path must never block the render driver.
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self._file.path())
            .map_err(control_error)?;
        let reopened = file.metadata().map_err(control_error)?;
        let backing = self._file.file().metadata().map_err(control_error)?;
        if (reopened.dev(), reopened.ino()) != (backing.dev(), backing.ino()) {
            return Err(invalid(
                "Source descriptor does not refer to the held backing",
            ));
        }
        channel.send(reply, &file)?;
        self.manifest.backing = ManifestBacking::CallbackFd;
        Ok(self)
    }

    /// Queue the descriptor only when its enclosing render or input reply is
    /// ready to commit. A failure after publication requires worker retirement.
    pub(super) fn publish(
        self,
        #[cfg(target_os = "macos")] transfer: Option<&source_transfer::Sender>,
        pending: &mut Vec<DeliveryBacking>,
    ) -> Result<Manifest, OpenFxHostError> {
        #[cfg(target_os = "macos")]
        if let (DeliveryBacking::Shared(file), ManifestBacking::Fileport { ticket }) =
            (&self._file, &self.manifest.backing)
        {
            let transfer = transfer.ok_or_else(|| invalid("Source descriptor has no sender"))?;
            transfer.send(file, *ticket)?;
        }
        pending.push(self._file);
        Ok(self.manifest)
    }

    /// Bytes charged to this invocation, excluding a mapping already
    /// included in the instance's active reusable-backing grant.
    pub(super) fn transient_backing_bytes(&self) -> usize {
        self.transient_bytes
    }

    #[cfg(test)]
    pub fn acquire(
        sources: &[SourceFrame<'_>],
        timing: &OpenFxRenderTiming,
        sampling: mondrian_core::ImageSampling,
        format: mondrian_effects::EffectValueFormat,
        memory: &mut dyn FnMut(usize) -> Result<bool, OpenFxHostError>,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Option<Self>, OpenFxHostError> {
        Self::acquire_serviced(
            sources,
            timing,
            sampling,
            format,
            None,
            #[cfg(target_os = "macos")]
            None,
            &mut |request| match request {
                DeliveryService::Checkpoint => checkpoint().map(|()| true),
                DeliveryService::Memory(bytes) | DeliveryService::ReusableMemory(bytes) => {
                    memory(bytes)
                }
            },
        )
    }

    pub fn acquire_serviced(
        sources: &[SourceFrame<'_>],
        timing: &OpenFxRenderTiming,
        sampling: mondrian_core::ImageSampling,
        format: mondrian_effects::EffectValueFormat,
        scratch: Option<OpenFxImageScratch>,
        #[cfg(target_os = "macos")] transfer: Option<&mut source_transfer::Sender>,
        service: &mut dyn FnMut(DeliveryService) -> Result<bool, OpenFxHostError>,
    ) -> Result<Option<Self>, OpenFxHostError> {
        Self::acquire_selected(
            sources,
            SourceFrameDomain::additional(timing, sampling, format),
            None,
            SourceReuse { scratch, pending: &[] },
            SourceSampleValidation::BeforeConversion,
            #[cfg(target_os = "macos")]
            transfer,
            service,
        )
    }

    pub fn acquire_in_domain(
        sources: &[SourceFrame<'_>],
        domain: SourceFrameDomain,
        #[cfg(target_os = "macos")] transfer: Option<&mut source_transfer::Sender>,
        service: &mut dyn FnMut(DeliveryService) -> Result<bool, OpenFxHostError>,
    ) -> Result<Option<Self>, OpenFxHostError> {
        Self::acquire_selected(
            sources,
            domain,
            None,
            SourceReuse::default(),
            SourceSampleValidation::BeforeDelivery,
            #[cfg(target_os = "macos")]
            transfer,
            service,
        )
    }

    pub(super) fn acquire_frame(
        source: SourceFrame<'_>,
        domain: SourceFrameDomain,
        region: Option<source_input::InputBounds>,
        reuse: SourceReuse<'_>,
        #[cfg(target_os = "macos")] transfer: Option<&mut source_transfer::Sender>,
        service: &mut dyn FnMut(DeliveryService) -> Result<bool, OpenFxHostError>,
    ) -> Result<Self, OpenFxHostError> {
        Self::acquire_selected(
            &[source],
            domain,
            region,
            reuse,
            SourceSampleValidation::BeforeConversion,
            #[cfg(target_os = "macos")]
            transfer,
            service,
        )?
        .ok_or_else(|| invalid("borrowed Source has no pixels"))
    }

    pub(super) fn acquire_selected(
        sources: &[SourceFrame<'_>],
        domain: SourceFrameDomain,
        region: Option<source_input::InputBounds>,
        reuse: SourceReuse<'_>,
        validation: SourceSampleValidation,
        #[cfg(target_os = "macos")] transfer: Option<&mut source_transfer::Sender>,
        service: &mut dyn FnMut(DeliveryService) -> Result<bool, OpenFxHostError>,
    ) -> Result<Option<Self>, OpenFxHostError> {
        service(DeliveryService::Checkpoint)?;
        if sources.is_empty() {
            return Ok(None);
        }
        domain.validate()?;
        if sources.len() > LIMIT {
            return Err(invalid("too many Source delivery frames"));
        }
        let mut bytes = 0usize;
        let mut exact_rgba = domain.layout == SourceLayout::RGBA_FLOAT;
        // Validate the complete set before allocation/admission. No partial file
        // or native invocation can escape a bad authored descriptor.
        for (i, source) in sources.iter().enumerate() {
            service(DeliveryService::Checkpoint)?;
            let d = descriptor(*source, bytes, domain, region)?;
            if sources[..i].iter().any(|previous| previous.time == d.time) {
                return Err(invalid("duplicate Source delivery time"));
            }
            if matches!(validation, SourceSampleValidation::BeforeDelivery)
                || source.frame.format() != domain.format
                || domain.layout.depth != NativePixelDepth::Float
            {
                source.frame.validate_controlled(&mut || {
                    service(DeliveryService::Checkpoint).map(|_| ())
                })?;
            }
            // Containment plus equal extents proves that the delivery covers
            // all supplied pixels, including a viewport cropped by the producer.
            exact_rgba &= source.frame.format() == domain.format
                && d.width == source.frame.extent().width()
                && d.height == source.frame.extent().height();
            bytes = bytes
                .checked_add(d.bytes)
                .filter(|n| *n <= MAX_SOURCE_MAPPING_BYTES)
                .ok_or_else(|| invalid("Source delivery exceeds the bounded payload"))?;
        }
        let charged = bytes;
        #[cfg(target_os = "macos")]
        let charged = if transfer.is_some() {
            anonymous_frame::physical_extent(bytes).map_err(control_error)?
        } else {
            charged
        };
        let scratch = reuse.scratch.as_ref().filter(|_| exact_rgba);
        #[cfg(target_os = "macos")]
        let scratch = scratch.filter(|_| transfer.is_none());
        let shared = match sources {
            [source] if scratch.is_some() => {
                reuse.identical_loan(bytemuck::cast_slice(source.frame.pixels()), service)?
            }
            _ => None,
        };
        let read_only = shared.is_some();
        let cached = shared.map(|slot| (slot, true)).or_else(|| scratch?.borrow_idle(bytes));
        let transient_bytes = if cached.as_ref().is_some_and(|(_, charged)| *charged) {
            0
        } else {
            charged
        };
        let can_install =
            cached.is_none() && scratch.is_some_and(|scratch| scratch.can_allocate(bytes));
        let grant = if can_install {
            DeliveryService::ReusableMemory(transient_bytes)
        } else {
            DeliveryService::Memory(transient_bytes)
        };
        if !service(grant)? {
            service(DeliveryService::Checkpoint)?;
            return Err(refusal(charged));
        }
        service(DeliveryService::Checkpoint)?;
        let mut frames = Vec::new();
        frames.try_reserve_exact(sources.len()).map_err(|_| refusal(bytes))?;
        if frames.capacity() > LIMIT {
            return Err(refusal(bytes));
        }
        let create_file = || {
            let file = tempfile::NamedTempFile::new().map_err(|_| refusal(charged))?;
            if file.path().as_os_str().as_encoded_bytes().len() > 4096 {
                return Err(refusal(charged));
            }
            file.as_file().set_len(bytes as u64).map_err(|_| refusal(charged))?;
            Ok(file)
        };
        let retained = if let Some((slot, _)) = cached {
            Some((slot, false))
        } else if can_install {
            let file = create_file()?;
            // SAFETY: this is a fresh private file of the exact admitted extent.
            match unsafe { memmap2::MmapOptions::new().len(bytes).map_mut(file.as_file()) } {
                Ok(mapping) => Some((
                    Arc::new(ReusableSourceMapping { file, mapping: Mutex::new(mapping), bytes }),
                    true,
                )),
                Err(_) => None,
            }
        } else {
            None
        };
        let file_backing = || match &retained {
            Some((slot, _)) => Ok(DeliveryBacking::Reusable(Arc::clone(slot))),
            None => create_file().map(DeliveryBacking::File),
        };
        #[cfg(not(target_os = "macos"))]
        let file = file_backing()?;
        #[cfg(target_os = "macos")]
        let (file, reader) = if transfer.is_some() {
            let (writer, reader) =
                anonymous_frame::create_read_delivery(bytes).map_err(|_| refusal(charged))?;
            (DeliveryBacking::Shared(writer), Some(reader))
        } else {
            (file_backing()?, None)
        };
        let direct_file_write = exact_rgba && matches!(&file, DeliveryBacking::File(_));
        let mut retained_view = retained
            .as_ref()
            .filter(|_| !read_only)
            .map(|(slot, _)| slot.mapping.lock().expect("Source mapping"));
        let mut mapping = if direct_file_write || retained.is_some() {
            None
        } else {
            // SAFETY: exclusive fresh backing. The mapping drops before the
            // grant reaches native code, which only receives read-only mappings.
            Some(
                unsafe { memmap2::MmapOptions::new().len(bytes).map_mut(file.file()) }
                    .map_err(|_| refusal(charged))?,
            )
        };
        // The fresh file's cursor starts at zero. The same cursor advances
        // through the descriptor order before the manifest can be published.
        let mut writer = file.file();
        let mut offset = 0;
        for source in sources {
            let d = descriptor(*source, offset, domain, region)?;
            let mut checkpoint = || service(DeliveryService::Checkpoint).map(|_| ());
            // An identical loan needs no writer. Its descriptor still belongs
            // to this request, including the new time, origin and RoD.
            if let Some(mapping) = mapping.as_mut().or(retained_view.as_deref_mut()) {
                let destination = &mut mapping[offset..offset + d.bytes];
                copy_source_region(destination, *source, &d, domain.layout, &mut checkpoint)?;
            } else if direct_file_write {
                let pixels = bytemuck::cast_slice(source.frame.pixels());
                for chunk in pixels.chunks(FRAME_TRANSFER_BYTES) {
                    checkpoint()?;
                    writer.write_all(chunk).map_err(|_| refusal(charged))?;
                }
                checkpoint()?;
            }
            offset += d.bytes;
            frames.push(d);
        }
        service(DeliveryService::Checkpoint)?;
        drop(mapping);
        drop(retained_view);
        if let Some((slot, true)) = retained {
            scratch.expect("reusable Source admission").install(slot);
        }
        let backing = match &file {
            DeliveryBacking::File(file) => ManifestBacking::File { path: file.path().to_owned() },
            DeliveryBacking::Reusable(slot) => {
                ManifestBacking::File { path: slot.file.path().to_owned() }
            }
            #[cfg(target_os = "macos")]
            DeliveryBacking::Shared(_) => {
                let transfer = transfer.expect("shared backing has a descriptor sender");
                ManifestBacking::Fileport { ticket: transfer.reserve()? }
            }
        };
        #[cfg(target_os = "macos")]
        let file = match reader {
            Some(reader) => DeliveryBacking::Shared(reader),
            None => file,
        };
        #[cfg(test)]
        if transient_bytes == 0 && std::env::var_os("MONDRIAN_TEST_REPORT_SOURCE_REUSE").is_some() {
            if read_only {
                println!("OpenFX shared live Source backing bytes={bytes}");
            } else {
                println!("OpenFX reused admitted Source backing bytes={bytes}");
            }
        }
        Ok(Some(Self {
            manifest: Manifest {
                backing,
                bytes,
                layout: domain.layout,
                frames,
                #[cfg(any(target_os = "windows", target_os = "linux"))]
                received_file: None,
            },
            _file: file,
            transient_bytes,
        }))
    }
}

/// Pointers borrow this read-only mapping only during the dispatch stack below.
pub(super) struct MappedSources {
    pub frames: Vec<NativeSourceFrame>,
    _mapping: Option<Arc<memmap2::Mmap>>,
}

impl MappedSources {
    /// The implicit current viewport never consumed one of the 256 historical
    /// slots. Keep that limit when presenting the same Source through a Clip table.
    pub(super) fn prepend_current(
        &mut self,
        current: Option<NativeSourceFrame>,
    ) -> Result<(), OpenFxHostError> {
        if let Some(current) = current {
            if self.frames.len() > LIMIT || self.frames.iter().any(|v| v.time == current.time) {
                return Err(invalid("current Source repeats an additional image"));
            }
            self.frames.try_reserve_exact(1).map_err(|e| unavailable(e.to_string()))?;
            if self.frames.capacity() > LIMIT + 1 {
                return Err(invalid("complete Source span exceeds policy"));
            }
            self.frames.insert(0, current);
        }
        Ok(())
    }
    pub fn require_current_image(&self, current: f64) -> Result<(), OpenFxHostError> {
        self.require_full_images()?;
        if self.frames.iter().filter(|frame| frame.time == current).count() != 1 {
            return Err(invalid(
                "connected input does not contain its unique current image",
            ));
        }
        Ok(())
    }
    /// Initial source sets are complete images. Regional payloads enter only
    /// through their exact outstanding invocation request, never this bootstrap.
    pub fn require_full_images(&self) -> Result<(), OpenFxHostError> {
        for value in &self.frames {
            if !source_input::InputBounds::from_extent(
                value.x,
                value.y,
                mondrian_effects::EffectFrameExtent::new(value.width as u32, value.height as u32),
            )?
            .contains(value.rod)
            {
                return Err(invalid(
                    "initial Source set contains partial pixel coverage",
                ));
            }
        }
        Ok(())
    }
    pub(super) fn into_single(mut self) -> Result<MappedInput, OpenFxHostError> {
        if self.frames.len() != 1 {
            return Err(invalid("Source reply must contain exactly one image"));
        }
        let native = self.frames.pop().expect("one checked source image");
        let mapping =
            self._mapping.take().ok_or_else(|| invalid("Source reply lost its mapping"))?;
        if native.bytes != mapping.len() || native.pixels.cast::<u8>() != mapping.as_ptr() {
            return Err(invalid("Source reply is not one complete mapped value"));
        }
        Ok(MappedInput {
            time: native.time,
            x: native.x,
            y: native.y,
            width: native.width,
            height: native.height,
            alpha: native.alpha,
            pixel_aspect_ratio: native.pixel_aspect_ratio,
            rod: native.rod,
            canonical_rod: native.canonical_rod,
            mapping,
        })
    }
    pub fn open(
        manifest: Option<&Manifest>,
        #[cfg(target_os = "macos")] receiver: Option<&source_transfer::Receiver>,
        prepare: &Prepare,
        timing: &OpenFxRenderTiming,
        sampling: mondrian_core::ImageSampling,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Self, OpenFxHostError> {
        if manifest.is_some() && !prepare.context.has_source() {
            return Err(invalid(
                "only a connected Source can deliver additional images",
            ));
        }
        Self::open_bound(
            manifest,
            #[cfg(target_os = "macos")]
            receiver,
            SourceFrameDomain::additional(
                timing,
                sampling,
                mondrian_effects::EffectValueFormat::new(
                    mondrian_effects::EffectWorkingPrecision::Float32,
                    mondrian_effects::EffectColorDomain::SceneLinearRgb,
                    prepare.input_alpha,
                ),
            ),
            checkpoint,
        )
    }

    #[cfg(test)]
    pub fn open_in_domain(
        manifest: Option<&Manifest>,
        domain: SourceFrameDomain,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Self, OpenFxHostError> {
        Self::open_bound(
            manifest,
            #[cfg(target_os = "macos")]
            None,
            domain,
            checkpoint,
        )
    }

    pub(super) fn open_bound(
        manifest: Option<&Manifest>,
        #[cfg(target_os = "macos")] receiver: Option<&source_transfer::Receiver>,
        domain: SourceFrameDomain,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Self, OpenFxHostError> {
        Self::open_with_views(
            manifest,
            #[cfg(target_os = "macos")]
            receiver,
            domain,
            None,
            checkpoint,
        )
    }

    pub(super) fn open_with_views(
        manifest: Option<&Manifest>,
        #[cfg(target_os = "macos")] receiver: Option<&source_transfer::Receiver>,
        domain: SourceFrameDomain,
        views: Option<&mut super::source_views::LiveViews>,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Self, OpenFxHostError> {
        checkpoint()?;
        let Some(manifest) = manifest else {
            return Ok(Self { frames: Vec::new(), _mapping: None });
        };
        domain.validate()?;
        if manifest.layout != domain.layout
            || manifest.frames.is_empty()
            || manifest.frames.len() > LIMIT
            || manifest.bytes == 0
            || manifest.bytes > MAX_SOURCE_MAPPING_BYTES
        {
            return Err(invalid("invalid Source delivery envelope"));
        }
        let mut offset = 0usize;
        for (i, d) in manifest.frames.iter().enumerate() {
            validate_descriptor(d, domain)?;
            if d.offset != offset
                || manifest.frames[..i].iter().any(|previous| previous.time == d.time)
            {
                return Err(invalid("Source delivery overlaps, gaps or repeats a time"));
            }
            offset = offset
                .checked_add(d.bytes)
                .filter(|n| *n <= manifest.bytes)
                .ok_or_else(|| invalid("Source delivery exceeds its backing"))?;
        }
        if offset != manifest.bytes {
            return Err(invalid("Source delivery has trailing bytes"));
        }
        let local_file;
        let (file, physical_bytes) = match &manifest.backing {
            ManifestBacking::File { path } => {
                if !path.is_absolute() || path.as_os_str().as_encoded_bytes().len() > 4096 {
                    return Err(invalid("invalid Source backing path"));
                }
                local_file = fs::File::open(path).map_err(control_error)?;
                if !local_file.metadata().map_err(control_error)?.is_file() {
                    return Err(invalid("Source backing must be a regular file"));
                }
                (&local_file, manifest.bytes)
            }
            #[cfg(target_os = "windows")]
            ManifestBacking::ReadHandle { .. } => (received_file(manifest)?, manifest.bytes),
            #[cfg(target_os = "linux")]
            ManifestBacking::CallbackFd => (received_file(manifest)?, manifest.bytes),
            #[cfg(target_os = "macos")]
            ManifestBacking::Fileport { ticket } => {
                let receiver = receiver.ok_or_else(|| invalid("unbound Source descriptor"))?;
                let extent =
                    anonymous_frame::physical_extent(manifest.bytes).map_err(control_error)?;
                local_file = receiver.receive(*ticket, source_transfer::Access::ReadOnly)?;
                (&local_file, extent)
            }
        };
        let metadata = file.metadata().map_err(control_error)?;
        if metadata.len() != physical_bytes as u64 {
            return Err(invalid("Source delivery backing length differs"));
        }
        // A fileport is a fresh transfer, potentially with a padded extent.
        #[cfg(target_os = "macos")]
        let views = views.filter(|_| !matches!(manifest.backing, ManifestBacking::Fileport { .. }));
        let existing = views.as_ref().and_then(|v| v.find(file, &metadata));
        let mapping = if let Some(mapping) = existing {
            mapping
        } else {
            // SAFETY: the parent pins each immutable loan through the matching
            // terminal or process settlement. No view escapes this Render.
            let mapping = unsafe { memmap2::MmapOptions::new().len(manifest.bytes).map(file) }
                .map_err(|e| unavailable(e.to_string()))?;
            let mapping = Arc::new(mapping);
            if let Some(views) = views {
                views.remember(file, &metadata, &mapping);
            }
            mapping
        };
        // A shared backing proves neither layout nor alpha. Always validate
        // the requested interpretation and service the same checkpoints.
        let mut frames = Vec::new();
        // Leave one slot for the implicit current image on the legacy path.
        let source_slots = manifest.frames.len() + 1;
        frames.try_reserve_exact(source_slots).map_err(|e| unavailable(e.to_string()))?;
        if frames.capacity() > LIMIT + 1 {
            return Err(unavailable("native Source span capacity exceeds policy"));
        }
        let alpha = native_alpha_association(domain.format.alpha());
        for d in &manifest.frames {
            let pixels = &mapping[d.offset..d.offset + d.bytes];
            let association = domain.format.alpha();
            if domain.layout.depth == NativePixelDepth::Float {
                match domain.layout.components {
                    OpenFxClipComponent::Rgba => validate_mapped_pixels(
                        pixels,
                        |rgba: &[[f32; 4]]| association.admits_rgba_f32(rgba),
                        checkpoint,
                    )?,
                    OpenFxClipComponent::Rgb => validate_mapped_pixels(
                        pixels,
                        |rgb: &[[f32; 3]]| {
                            mondrian_core::float_samples::all_finite(rgb.as_flattened())
                        },
                        checkpoint,
                    )?,
                    OpenFxClipComponent::Alpha => validate_mapped_pixels(
                        pixels,
                        |alpha: &[f32]| alpha.iter().all(|&value| association.admits_alpha(value)),
                        checkpoint,
                    )?,
                }
            } else if domain.layout.depth == NativePixelDepth::Half {
                let channel_count = domain.layout.components as usize;
                validate_mapped_pixels(
                    pixels,
                    |samples: &[u16]| {
                        samples.chunks_exact(channel_count).all(|pixel| {
                            let (last, color) =
                                pixel.split_last().expect("admitted component count");
                            let last = half::f16::from_bits(*last);
                            color.iter().all(|&bits| half::f16::from_bits(bits).is_finite())
                                && if channel_count == 3 {
                                    last.is_finite()
                                } else {
                                    association.admits_alpha(last.to_f32())
                                }
                        })
                    },
                    checkpoint,
                )?;
            } else if association == mondrian_core::ColorFrameAlpha::Opaque
                && domain.layout.components != OpenFxClipComponent::Rgb
            {
                // Byte and Short have no invalid scalar bit patterns. Opaque
                // storage still requires its A lane to encode one.
                let pixel_bytes = domain.layout.pixel_bytes();
                let sample_bytes = domain.layout.depth.sample_bytes();
                for chunk in pixels.chunks((FRAME_TRANSFER_BYTES / pixel_bytes) * pixel_bytes) {
                    checkpoint()?;
                    if chunk.chunks_exact(pixel_bytes).any(|pixel| {
                        pixel[pixel_bytes - sample_bytes..].iter().any(|&byte| byte != u8::MAX)
                    }) {
                        return Err(invalid("opaque Source delivery has a non-opaque sample"));
                    }
                }
            }
            frames.push(NativeSourceFrame {
                time: d.time,
                pixels: pixels.as_ptr().cast(),
                bytes: d.bytes,
                x: d.x,
                y: d.y,
                width: d.width as c_int,
                height: d.height as c_int,
                alpha,
                pixel_aspect_ratio: domain.sampling.sample_aspect_ratio().to_f64(),
                rod: d.rod,
                canonical_rod: d.canonical_rod,
            });
        }
        checkpoint()?;
        Ok(Self { frames, _mapping: Some(mapping) })
    }
}

fn validate_mapped_pixels<P: bytemuck::Pod + Sync>(
    bytes: &[u8],
    valid: impl Fn(&[P]) -> bool + Sync,
    checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
) -> Result<(), OpenFxHostError> {
    let pixels = bytemuck::try_cast_slice::<u8, P>(bytes)
        .map_err(|_| invalid("unaligned Source delivery pixels"))?;
    let chunk_len = FRAME_TRANSFER_BYTES / std::mem::size_of::<P>();
    for chunk in pixels.chunks(chunk_len) {
        checkpoint()?;
        // Windows first-touch faults dominate scans of fresh file views.
        // Keep exactly the original cancellation and validation boundaries.
        #[cfg(windows)]
        let result = if chunk.len() == chunk_len {
            parallel_scan::check(chunk, &valid).unwrap_or_else(|| valid(chunk))
        } else {
            valid(chunk)
        };
        #[cfg(not(windows))]
        let result = valid(chunk);
        if !result {
            return Err(invalid(
                "Source delivery violates floating-point image representation",
            ));
        }
    }
    Ok(())
}

// No raw pointers are stored in the cross-callback cache. Mmap and these scalar
// facts are Send+Sync; borrowed native pointers are formed only during fetch.
pub(super) struct MappedInput {
    pub time: f64,
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    alpha: c_int,
    pixel_aspect_ratio: f64,
    mapping: Arc<memmap2::Mmap>,
    rod: source_input::InputBounds,
    canonical_rod: [f64; 4],
}
impl MappedInput {
    pub fn bytes(&self) -> usize {
        self.mapping.len()
    }
    pub fn view(&self) -> NativeSourceFrame {
        NativeSourceFrame {
            time: self.time,
            pixels: self.mapping.as_ptr().cast(),
            bytes: self.mapping.len(),
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
            alpha: self.alpha,
            pixel_aspect_ratio: self.pixel_aspect_ratio,
            rod: self.rod,
            canonical_rod: self.canonical_rod,
        }
    }
    pub fn bounds(&self) -> source_input::InputBounds {
        source_input::InputBounds {
            x1: self.x,
            y1: self.y,
            x2: self.x + self.width,
            y2: self.y + self.height,
        }
    }
}
