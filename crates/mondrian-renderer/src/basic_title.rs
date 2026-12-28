//! Deterministic Basic Title font resolution, shaping, and CPU rasterization.
//!
//! This Module owns one lazy system-font session and bounded raster cache.
//! Preview and Export use the same Interface; scheduling and publication remain
//! the responsibility of their respective Adapters.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::num::NonZeroUsize;
use std::sync::Arc;

use cosmic_text::{
    Align, Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Stretch, Style, SwashCache, Weight,
    Wrap,
};
use fontdb::{Query, Source as FontSource, ID as FontFaceId};
use lru::LruCache;
use mondrian_core::{
    BasicTitleFontStyle, BasicTitleHorizontalAlign, BasicTitleVerticalAlign, EvaluatedBasicTitle,
    Resolution, WorkingColorSpace, WorkingRgbaF32Frame,
};
use sha2::{Digest, Sha256};

use crate::CpuColorFrame;

mod image_domain;
pub use image_domain::BasicTitleImageDomain;
mod title_decoration;

const DEFAULT_CACHE_ENTRIES: usize = 64;
const DEFAULT_CACHE_BYTES: usize = 128 * 1024 * 1024;
const MAX_RASTER_PIXELS: u64 = 16 * 1024 * 1024;

/// Immutable Basic Title font-selection query.
///
/// All three author properties are non-animatable. A selected-range execution
/// closure may therefore deduplicate this value without sampling frames.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BasicTitleFontQuery {
    /// Exact author-requested family.
    pub family: String,
    /// OpenType/CSS numeric weight.
    pub weight: u16,
    /// Requested font posture.
    pub style: BasicTitleFontStyle,
}

impl BasicTitleFontQuery {
    /// Derive the exact query from an evaluated Basic Title.
    pub fn from_title(title: &EvaluatedBasicTitle) -> Self {
        Self {
            family: title.font_family.clone(),
            weight: title.font_weight,
            style: title.font_style,
        }
    }
}

impl PartialOrd for BasicTitleFontQuery {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for BasicTitleFontQuery {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (
            self.family.as_str(),
            self.weight,
            basic_title_font_style_order(self.style),
        )
            .cmp(&(
                other.family.as_str(),
                other.weight,
                basic_title_font_style_order(other.style),
            ))
    }
}

/// One exact font face frozen for offline Basic Title execution.
#[derive(Debug, Clone)]
pub struct PreparedBasicTitleFontFace {
    bytes: Arc<Vec<u8>>,
    face_index: u32,
    fingerprint: [u8; 32],
    postscript_name: String,
    resolved_weight: u16,
}

impl PreparedBasicTitleFontFace {
    /// Exact font-file bytes retained by this face.
    pub fn bytes(&self) -> &[u8] {
        self.bytes.as_slice()
    }

    /// Face index inside a font collection.
    pub const fn face_index(&self) -> u32 {
        self.face_index
    }

    /// SHA-256 of face index and exact font-file bytes.
    pub const fn fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }

    /// Resolved PostScript face name.
    pub fn postscript_name(&self) -> &str {
        self.postscript_name.as_str()
    }

    /// Resolved numeric weight.
    pub const fn resolved_weight(&self) -> u16 {
        self.resolved_weight
    }
}

/// Byte-frozen font closure for one selected offline visual execution.
///
/// Font bytes are deduplicated by exact face fingerprint. Worker rasterizers
/// load only these in-memory sources and never query the live system catalog.
#[derive(Debug, Clone, Default)]
pub struct PreparedBasicTitleFontSet {
    bindings: HashMap<BasicTitleFontQuery, [u8; 32]>,
    faces: HashMap<[u8; 32], PreparedBasicTitleFontFace>,
    sources: HashMap<[u8; 32], Arc<Vec<u8>>>,
    retained_bytes: usize,
}

impl PreparedBasicTitleFontSet {
    /// Resolve and byte-freeze every selected query under one aggregate grant.
    pub fn prepare(
        queries: impl IntoIterator<Item = BasicTitleFontQuery>,
        max_bytes: usize,
    ) -> Result<Self, BasicTitleRasterError> {
        let mut queries = queries.into_iter().collect::<Vec<_>>();
        queries.sort();
        queries.dedup();
        if queries.is_empty() {
            return Ok(Self::default());
        }

        let font_system = FontSystem::new();
        let mut prepared = Self::default();
        for query in queries {
            let resolved = resolve_font_face(&font_system, &query)?;
            let (bytes, face_index) = font_system
                .db()
                .with_face_data(resolved.id, |bytes, face_index| {
                    (bytes.to_vec(), face_index)
                })
                .ok_or_else(|| BasicTitleRasterError::FontFaceUnavailable {
                    postscript_name: resolved.postscript_name.clone(),
                })?;
            let fingerprint = fingerprint_font_bytes(bytes.as_slice(), face_index);
            if fingerprint != resolved.fingerprint {
                return Err(BasicTitleRasterError::FontDependencyChanged {
                    postscript_name: resolved.postscript_name,
                    expected: resolved.fingerprint,
                    actual: fingerprint,
                });
            }
            if !prepared.faces.contains_key(&fingerprint) {
                let source_fingerprint = fingerprint_font_source(bytes.as_slice());
                let source = if let Some(source) = prepared.sources.get(&source_fingerprint) {
                    Arc::clone(source)
                } else {
                    let retained_bytes = prepared.retained_bytes.checked_add(bytes.len()).ok_or(
                        BasicTitleRasterError::PreparedFontByteBudgetExceeded {
                            required: usize::MAX,
                            limit: max_bytes,
                        },
                    )?;
                    if retained_bytes > max_bytes {
                        return Err(BasicTitleRasterError::PreparedFontByteBudgetExceeded {
                            required: retained_bytes,
                            limit: max_bytes,
                        });
                    }
                    prepared.retained_bytes = retained_bytes;
                    let source = Arc::new(bytes);
                    prepared.sources.insert(source_fingerprint, Arc::clone(&source));
                    source
                };
                prepared.faces.insert(
                    fingerprint,
                    PreparedBasicTitleFontFace {
                        bytes: source,
                        face_index,
                        fingerprint,
                        postscript_name: resolved.postscript_name.clone(),
                        resolved_weight: resolved.resolved_weight,
                    },
                );
            }
            prepared.bindings.insert(query, fingerprint);
        }
        Ok(prepared)
    }

    /// Number of distinct author queries in the selected closure.
    pub fn binding_count(&self) -> usize {
        self.bindings.len()
    }

    /// Whether this frozen closure contains one exact author query.
    pub fn contains_query(&self, query: &BasicTitleFontQuery) -> bool {
        self.bindings.contains_key(query)
    }

    /// Frozen author queries in unspecified iteration order.
    pub fn queries(&self) -> impl ExactSizeIterator<Item = &BasicTitleFontQuery> {
        self.bindings.keys()
    }

    /// Number of distinct byte-frozen faces.
    pub fn face_count(&self) -> usize {
        self.faces.len()
    }

    /// Number of distinct retained font files or in-memory source blobs.
    pub fn source_count(&self) -> usize {
        self.sources.len()
    }

    /// Aggregate deduplicated font-source bytes.
    pub const fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }
}

/// Font and raster facts bound to one generated title frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasicTitleRasterDiagnostics {
    /// Exact family requested by author state.
    pub requested_family: String,
    /// Resolved PostScript face name.
    pub resolved_postscript_name: String,
    /// Resolved face weight.
    pub resolved_weight: u16,
    /// Stable hash of the font bytes and face index used by this Session.
    pub face_fingerprint: [u8; 32],
    /// Shaped glyph count.
    pub glyphs: u32,
    /// Whether the bounded raster cache supplied this frame.
    pub cache_hit: bool,
}

/// A tightly cropped working-linear title frame and its source geometry.
#[derive(Debug, Clone)]
pub struct BasicTitleRasterFrame {
    /// Straight-alpha working-linear pixels.
    frame: CpuColorFrame,
    // Exact crop origin in the executed sampled title plane. It may be negative
    // or outside the author canvas; later Clip transforms can make it visible.
    sampled_origin: [i32; 2],
    // Executed uniform density, retained before its affine projection rounds.
    sampled_scale: f32,
    /// Session-stable semantic and resolved-font identity.
    identity: BasicTitleRasterIdentity,
    /// Font/raster execution evidence.
    diagnostics: BasicTitleRasterDiagnostics,
}

/// Actual producer geometry and font binding without working-pixel ownership.
/// This is measured by the same font/layout path as a raster request; it is not
/// inferred from canvas dimensions, font advances or a rounded affine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BasicTitleRasterMetadata {
    extent: mondrian_effects::EffectFrameExtent,
    sampled_origin: [i32; 2],
    sampled_scale: f32,
    sampling: mondrian_core::ImageSampling,
    working_color_space: WorkingColorSpace,
    identity: BasicTitleRasterIdentity,
    face_fingerprint: [u8; 32],
}

impl BasicTitleRasterMetadata {
    pub const fn extent(self) -> mondrian_effects::EffectFrameExtent {
        self.extent
    }
    pub const fn sampled_origin(self) -> [i32; 2] {
        self.sampled_origin
    }
    pub const fn sampling(self) -> mondrian_core::ImageSampling {
        self.sampling
    }
    pub const fn working_color_space(self) -> WorkingColorSpace {
        self.working_color_space
    }
    pub const fn identity(self) -> BasicTitleRasterIdentity {
        self.identity
    }
    pub const fn face_fingerprint(self) -> [u8; 32] {
        self.face_fingerprint
    }

    /// Prove the exact original semantic request as well as its resolved face.
    pub fn matches_request(self, request: BasicTitleRasterRequestIdentity) -> bool {
        self.identity == title_raster_identity(request, self.face_fingerprint)
    }
}

enum TitleProduction {
    Metadata(BasicTitleRasterMetadata),
    Pixels(BasicTitleRasterFrame),
}

/// Complete strong identity of one font-independent Basic Title raster request.
///
/// The full 32-byte value is cache authority. A compact projection must never
/// be used as equality authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BasicTitleRasterRequestIdentity([u8; 32]);

impl BasicTitleRasterRequestIdentity {
    /// Full request identity for existing source/cache identity composition.
    pub const fn digest(self) -> [u8; 32] {
        self.0
    }
}

impl std::fmt::Display for BasicTitleRasterRequestIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write_hex_identity(self.0, formatter)
    }
}

/// Complete strong identity of one generated Basic Title frame.
///
/// This extends the complete raster request identity with the exact resolved
/// font bytes and face index used by the raster Session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BasicTitleRasterIdentity([u8; 32]);

impl BasicTitleRasterIdentity {
    /// Stable digest of the complete shaped/rasterized title request.
    pub const fn digest(self) -> [u8; 32] {
        self.0
    }
}

impl std::fmt::Display for BasicTitleRasterIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write_hex_identity(self.0, formatter)
    }
}

impl BasicTitleRasterFrame {
    /// Borrow no pixel backing when projecting this actual producer result.
    pub fn metadata(&self) -> BasicTitleRasterMetadata {
        let pixels = self.frame.rgba_f32();
        BasicTitleRasterMetadata {
            extent: mondrian_effects::EffectFrameExtent::new(pixels.width, pixels.height),
            sampled_origin: self.sampled_origin,
            sampled_scale: self.sampled_scale,
            sampling: pixels.sampling,
            working_color_space: pixels.color_space,
            identity: self.identity,
            face_fingerprint: self.diagnostics.face_fingerprint,
        }
    }
    /// Borrow the generated working-linear frame.
    pub fn frame(&self) -> &CpuColorFrame {
        &self.frame
    }

    /// Exact crop origin in the sampled title plane, before Clip transforms.
    /// Glyphs outside the author canvas are retained, so either value may be
    /// negative and the crop need not fit inside that canvas.
    pub const fn sampled_origin(&self) -> [i32; 2] {
        self.sampled_origin
    }

    /// Mapping from sampled raster pixels to title author coordinates.
    /// Preserve the producer's original division order for existing consumers.
    pub const fn sampled_source_to_author(&self) -> [f32; 6] {
        [
            1.0 / self.sampled_scale,
            0.0,
            self.sampled_origin[0] as f32 / self.sampled_scale,
            0.0,
            1.0 / self.sampled_scale,
            self.sampled_origin[1] as f32 / self.sampled_scale,
        ]
    }

    /// Complete semantic and resolved-font identity.
    pub const fn identity(&self) -> BasicTitleRasterIdentity {
        self.identity
    }

    /// Prove this result belongs to an exact request and its resolved font.
    pub fn matches_request(&self, request: BasicTitleRasterRequestIdentity) -> bool {
        self.identity == title_raster_identity(request, self.diagnostics.face_fingerprint)
    }

    /// Borrow font and raster execution evidence.
    pub const fn diagnostics(&self) -> &BasicTitleRasterDiagnostics {
        &self.diagnostics
    }

    /// Consume the generated source and return its working-linear frame.
    pub fn into_frame(self) -> CpuColorFrame {
        self.frame
    }

    /// Host pixel bytes retained by this generated frame.
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of_val(self.frame.rgba_f32().data.as_slice())
    }
}

/// Fail-closed Basic Title generation error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BasicTitleRasterError {
    /// Producer crops cannot share the requested source plane.
    #[error("Basic Title source image domain is invalid: {reason}")]
    InvalidImageDomain { reason: &'static str },
    /// The actual rasterization density cannot be represented exactly.
    #[error(transparent)]
    Sampling(#[from] mondrian_core::ImageSamplingError),
    /// Author or sampled canvas has no usable pixels.
    #[error(
        "Basic Title canvas is invalid: author {author_width}x{author_height}, sampled {sampled_width}x{sampled_height}"
    )]
    InvalidCanvas {
        author_width: u32,
        author_height: u32,
        sampled_width: u32,
        sampled_height: u32,
    },
    /// The Sequence title-safe total margin leaves no finite layout area.
    #[error("Basic Title safe-area total margin `{value}` must be finite and in [0, 1)")]
    InvalidTitleSafeMargin { value: String },
    /// The exact named font dependency is unavailable.
    #[error("Basic Title font family `{family}` is unavailable")]
    MissingFontFamily { family: String },
    /// Shaping needed an undeclared fallback face.
    #[error(
        "Basic Title font `{requested_family}` cannot render all text without undeclared fallback `{fallback_postscript_name}`"
    )]
    UndeclaredFontFallback {
        requested_family: String,
        fallback_postscript_name: String,
    },
    /// The font database could not expose bytes for the chosen face.
    #[error("Basic Title font face `{postscript_name}` could not be fingerprinted")]
    FontFaceUnavailable { postscript_name: String },
    /// A font file changed after this generation Session bound its face.
    #[error(
        "Basic Title font face `{postscript_name}` changed during one generation Session (expected {expected:?}, observed {actual:?})"
    )]
    FontDependencyChanged {
        postscript_name: String,
        expected: [u8; 32],
        actual: [u8; 32],
    },
    /// Byte-frozen selected faces exceed the offline execution grant.
    #[error(
        "prepared Basic Title font sources require {required} bytes, exceeding the {limit}-byte grant"
    )]
    PreparedFontByteBudgetExceeded {
        /// Deduplicated font-source bytes required by the selected closure.
        required: usize,
        /// Maximum font-source bytes admitted for the offline Session.
        limit: usize,
    },
    /// Shaped pixels exceed the bounded title-frame admission.
    #[error(
        "Basic Title raster {width}x{height} exceeds the {max_pixels}-pixel generation budget"
    )]
    RasterBudgetExceeded {
        width: u32,
        height: u32,
        max_pixels: u64,
    },
    /// Pixel allocation arithmetic overflowed.
    #[error("Basic Title raster dimensions overflowed addressable memory")]
    RasterSizeOverflow,
    /// Expanded title output and filter scratch exceed the per-job grant.
    #[error("Basic Title decoration requires {required} bytes, exceeding the {limit}-byte budget")]
    DecorationByteBudgetExceeded { required: usize, limit: usize },
    /// The allocator could not reserve an admitted decoration raster.
    #[error("Basic Title decoration raster allocation failed")]
    DecorationAllocationFailed,
}

impl From<title_decoration::Error> for BasicTitleRasterError {
    fn from(error: title_decoration::Error) -> Self {
        match error {
            title_decoration::Error::Overflow => Self::RasterSizeOverflow,
            title_decoration::Error::Pixels { width, height } => Self::RasterBudgetExceeded {
                width,
                height,
                max_pixels: title_decoration::MAX_PIXELS,
            },
            title_decoration::Error::Bytes { required, limit } => {
                Self::DecorationByteBudgetExceeded { required, limit }
            }
            title_decoration::Error::Allocation => Self::DecorationAllocationFailed,
        }
    }
}

/// Session-owned Basic Title generator with a bounded pixel cache.
pub struct BasicTitleRasterizer {
    font_system: Option<FontSystem>,
    swash_cache: SwashCache,
    cache: LruCache<BasicTitleRasterIdentity, BasicTitleRasterFrame>,
    cache_bytes: usize,
    max_cache_bytes: usize,
    max_glyph_cache_entries: usize,
    face_bindings: HashMap<BasicTitleFontQuery, [u8; 32]>,
}

impl std::fmt::Debug for BasicTitleRasterizer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BasicTitleRasterizer")
            .field("font_system_initialized", &self.font_system.is_some())
            .field("cache_entries", &self.cache.len())
            .field("cache_bytes", &self.cache_bytes)
            .field("glyph_cache_bytes", &self.glyph_cache_bytes())
            .field("max_cache_bytes", &self.max_cache_bytes)
            .field("max_glyph_cache_entries", &self.max_glyph_cache_entries)
            .field("face_bindings", &self.face_bindings.len())
            .finish()
    }
}

impl Default for BasicTitleRasterizer {
    fn default() -> Self {
        Self::new()
    }
}

impl BasicTitleRasterizer {
    /// Enumerate the exact family names accepted by this rasterizer's font
    /// database. Call on the font owner thread; the first call discovers its
    /// normal platform font set once, shared with subsequent title shaping.
    pub fn available_font_families(&mut self) -> Vec<String> {
        let system = self.font_system.get_or_insert_with(FontSystem::new);
        system
            .db()
            .faces()
            .flat_map(|face| face.families.iter().map(|(family, _)| family))
            .filter(|family| {
                !family.trim().is_empty()
                    && family.len() <= mondrian_core::title::BASIC_TITLE_MAX_FONT_FAMILY_BYTES
            })
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Create a lazy system-font Session with production cache budgets.
    pub fn new() -> Self {
        Self::with_cache_budget(DEFAULT_CACHE_ENTRIES, DEFAULT_CACHE_BYTES)
    }

    /// Create a rasterizer with explicit bounded cache budgets.
    pub fn with_cache_budget(max_entries: usize, max_bytes: usize) -> Self {
        let entries = NonZeroUsize::new(max_entries).unwrap_or(NonZeroUsize::MIN);
        Self {
            font_system: None,
            swash_cache: SwashCache::new(),
            cache: LruCache::new(entries),
            cache_bytes: 0,
            max_cache_bytes: max_bytes,
            max_glyph_cache_entries: if max_bytes == 0 {
                0
            } else {
                max_entries.saturating_mul(64).max(64)
            },
            face_bindings: HashMap::new(),
        }
    }

    /// Create an offline raster Session from byte-frozen font sources.
    ///
    /// The resulting `FontSystem` contains only the supplied in-memory faces;
    /// it never loads or queries the live system font catalog.
    pub fn with_prepared_font_set(
        max_entries: usize,
        max_bytes: usize,
        prepared: &PreparedBasicTitleFontSet,
    ) -> Result<Self, BasicTitleRasterError> {
        let mut database = fontdb::Database::new();
        for source in prepared.sources.values() {
            let bytes: Arc<dyn AsRef<[u8]> + Send + Sync> = source.clone();
            database.load_font_source(FontSource::Binary(bytes));
        }
        database.set_monospace_family("Noto Sans Mono");
        database.set_sans_serif_family("Open Sans");
        database.set_serif_family("DejaVu Serif");
        let font_system = FontSystem::new_with_locale_and_db("en-US".to_owned(), database);
        for (query, expected) in &prepared.bindings {
            let resolved = resolve_font_face(&font_system, query)?;
            if resolved.fingerprint != *expected {
                return Err(BasicTitleRasterError::FontDependencyChanged {
                    postscript_name: resolved.postscript_name,
                    expected: *expected,
                    actual: resolved.fingerprint,
                });
            }
            let expected_face = prepared.faces.get(expected).ok_or_else(|| {
                BasicTitleRasterError::FontFaceUnavailable {
                    postscript_name: resolved.postscript_name.clone(),
                }
            })?;
            if resolved.postscript_name != expected_face.postscript_name
                || resolved.resolved_weight != expected_face.resolved_weight
            {
                return Err(BasicTitleRasterError::FontDependencyChanged {
                    postscript_name: resolved.postscript_name,
                    expected: *expected,
                    actual: resolved.fingerprint,
                });
            }
        }
        let entries = NonZeroUsize::new(max_entries).unwrap_or(NonZeroUsize::MIN);
        Ok(Self {
            font_system: Some(font_system),
            swash_cache: SwashCache::new(),
            cache: LruCache::new(entries),
            cache_bytes: 0,
            max_cache_bytes: max_bytes,
            max_glyph_cache_entries: if max_bytes == 0 {
                0
            } else {
                max_entries.saturating_mul(64).max(64)
            },
            face_bindings: prepared.bindings.clone(),
        })
    }

    /// Aggregate retained frame/glyph cache bytes owned by this Session.
    pub fn retained_cache_bytes(&self) -> usize {
        self.cache_bytes.saturating_add(self.glyph_cache_bytes())
    }

    /// Aggregate retained frame/glyph cache byte limit.
    pub const fn cache_byte_budget(&self) -> usize {
        self.max_cache_bytes
    }

    /// Resolve, shape, and rasterize one evaluated title into working space.
    pub fn rasterize(
        &mut self,
        title: &EvaluatedBasicTitle,
        author_resolution: Resolution,
        title_safe_margin: f32,
        sampled_resolution: Resolution,
        working_color_space: WorkingColorSpace,
        owner_sample_aspect_ratio: mondrian_core::SampleAspectRatio,
    ) -> Result<BasicTitleRasterFrame, BasicTitleRasterError> {
        self.rasterize_with_admission(
            title,
            author_resolution,
            title_safe_margin,
            sampled_resolution,
            working_color_space,
            owner_sample_aspect_ratio,
            |_| Ok(()),
        )
    }

    /// Generate an original title source after its consumer admits the exact
    /// cropped pixel bytes. Admission also precedes lending a cached frame;
    /// cached pixels remain Arc-shared under this rasterizer's existing owner.
    /// Font/shaping/cache storage keeps its original bounded ownership.
    /// The consumer's error type preserves budget refusal and cancellation.
    #[allow(clippy::too_many_arguments)]
    pub fn rasterize_with_admission<E: From<BasicTitleRasterError>>(
        &mut self,
        title: &EvaluatedBasicTitle,
        author_resolution: Resolution,
        title_safe_margin: f32,
        sampled_resolution: Resolution,
        working_color_space: WorkingColorSpace,
        owner_sample_aspect_ratio: mondrian_core::SampleAspectRatio,
        admit: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<BasicTitleRasterFrame, E> {
        match self.produce_with_admission(
            title,
            author_resolution,
            title_safe_margin,
            sampled_resolution,
            working_color_space,
            owner_sample_aspect_ratio,
            true,
            true,
            admit,
        )? {
            TitleProduction::Pixels(frame) => Ok(frame),
            TitleProduction::Metadata(_) => unreachable!("pixel production returns pixels"),
        }
    }

    /// Measure exact ink geometry without allocating, copying or lending a
    /// working RGBA image. Font/shaping/glyph caches keep their original bounded
    /// owner. The consumer receives zero-byte checkpoints for refusal/cancel.
    #[allow(clippy::too_many_arguments)]
    pub fn metadata_with_admission<E: From<BasicTitleRasterError>>(
        &mut self,
        title: &EvaluatedBasicTitle,
        author_resolution: Resolution,
        title_safe_margin: f32,
        sampled_resolution: Resolution,
        working_color_space: WorkingColorSpace,
        owner_sample_aspect_ratio: mondrian_core::SampleAspectRatio,
        admit: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<BasicTitleRasterMetadata, E> {
        match self.produce_with_admission(
            title,
            author_resolution,
            title_safe_margin,
            sampled_resolution,
            working_color_space,
            owner_sample_aspect_ratio,
            false,
            false,
            admit,
        )? {
            TitleProduction::Metadata(metadata) => Ok(metadata),
            TitleProduction::Pixels(_) => unreachable!("metadata production retains no pixels"),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn produce_with_admission<E: From<BasicTitleRasterError>>(
        &mut self,
        title: &EvaluatedBasicTitle,
        author_resolution: Resolution,
        title_safe_margin: f32,
        sampled_resolution: Resolution,
        working_color_space: WorkingColorSpace,
        owner_sample_aspect_ratio: mondrian_core::SampleAspectRatio,
        with_pixels: bool,
        publish_cache: bool,
        mut admit: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<TitleProduction, E> {
        if !with_pixels {
            admit(0)?;
        }
        validate_canvas(author_resolution, sampled_resolution)?;
        validate_title_safe_margin(title_safe_margin)?;
        let font_system = self.font_system.get_or_insert_with(FontSystem::new);
        let requested_style = cosmic_style(title.font_style);
        let requested_weight = Weight(title.font_weight);
        let face_query = BasicTitleFontQuery::from_title(title);
        let resolved_face = resolve_font_face(font_system, &face_query)?;
        let primary_id = resolved_face.id;
        let resolved_postscript_name = resolved_face.postscript_name;
        let resolved_weight = resolved_face.resolved_weight;
        let face_fingerprint = resolved_face.fingerprint;
        bind_face_fingerprint(
            &mut self.face_bindings,
            face_query,
            &resolved_postscript_name,
            face_fingerprint,
        )?;
        let request_identity = basic_title_raster_request_identity(
            title,
            author_resolution,
            title_safe_margin,
            sampled_resolution,
            working_color_space,
            owner_sample_aspect_ratio,
        );
        let identity = title_raster_identity(request_identity, face_fingerprint);
        if let Some(cached) = self.cache.get(&identity) {
            if !with_pixels {
                admit(0)?;
                return Ok(TitleProduction::Metadata(cached.metadata()));
            }
            admit(cached.retained_bytes())?;
            let mut cached = cached.clone();
            cached.diagnostics.cache_hit = true;
            return Ok(TitleProduction::Pixels(cached));
        }

        let uniform_scale = (sampled_resolution.width as f32 / author_resolution.width as f32)
            .min(sampled_resolution.height as f32 / author_resolution.height as f32);
        let sampling = mondrian_core::ImageSampling::from_uniform_f32(
            owner_sample_aspect_ratio,
            uniform_scale,
        )
        .map_err(BasicTitleRasterError::from)?;
        if !title.positioned_lines.is_empty() {
            return self.produce_positioned_lines_with_admission(
                title,
                author_resolution,
                title_safe_margin,
                sampled_resolution,
                working_color_space,
                owner_sample_aspect_ratio,
                sampling,
                uniform_scale,
                identity,
                resolved_postscript_name,
                resolved_weight,
                face_fingerprint,
                with_pixels,
                admit,
            );
        }
        let sampled_font_size = title.font_size * uniform_scale;
        let sampled_line_height = sampled_font_size * title.line_height;
        let safe_margin_per_side = title_safe_margin * 0.5;
        let safe_width = author_resolution.width as f32 * (1.0 - title_safe_margin) * uniform_scale;
        let safe_height =
            author_resolution.height as f32 * (1.0 - title_safe_margin) * uniform_scale;
        let safe_left = author_resolution.width as f32 * safe_margin_per_side * uniform_scale;
        let safe_top = author_resolution.height as f32 * safe_margin_per_side * uniform_scale;

        let mut buffer = Buffer::new(
            font_system,
            Metrics::new(sampled_font_size, sampled_line_height),
        );
        buffer.set_size(Some(safe_width.max(1.0)), None);
        buffer.set_wrap(Wrap::None);
        let attrs = Attrs::new()
            .family(Family::Name(title.font_family.as_str()))
            .weight(requested_weight)
            .style(requested_style)
            .letter_spacing(title.tracking_em);
        buffer.set_text(
            title.text.as_str(),
            &attrs,
            Shaping::Advanced,
            Some(cosmic_align(title.horizontal_align)),
        );
        buffer.shape_until_scroll(font_system, true);

        let mut glyphs = 0u32;
        let mut block_height = 0.0f32;
        for run in buffer.layout_runs() {
            block_height = block_height.max(run.line_top + run.line_height);
            for glyph in run.glyphs {
                glyphs = glyphs.saturating_add(1);
                if glyph.font_id != primary_id {
                    let fallback = font_system
                        .db()
                        .face(glyph.font_id)
                        .map(|face| face.post_script_name.clone())
                        .unwrap_or_else(|| format!("{:?}", glyph.font_id));
                    return Err(BasicTitleRasterError::UndeclaredFontFallback {
                        requested_family: title.font_family.clone(),
                        fallback_postscript_name: fallback,
                    }
                    .into());
                }
            }
        }
        let vertical_offset = match title.vertical_align {
            BasicTitleVerticalAlign::Top => safe_top,
            BasicTitleVerticalAlign::Center => {
                safe_top + ((safe_height - block_height).max(0.0) * 0.5)
            }
            BasicTitleVerticalAlign::Bottom => safe_top + (safe_height - block_height).max(0.0),
        };
        let [left, top] = title.layout_anchor.map_or([safe_left, vertical_offset], |position| {
            let alignment_offset = match title.horizontal_align {
                BasicTitleHorizontalAlign::Left => 0.0,
                BasicTitleHorizontalAlign::Center => safe_width.max(1.0) * 0.5,
                BasicTitleHorizontalAlign::Right => safe_width.max(1.0),
            };
            [
                position[0] * uniform_scale - alignment_offset,
                position[1] * uniform_scale,
            ]
        });
        let offset_x = left.round() as i32;
        let offset_y = top.round() as i32;

        let appearance = title.appearance;
        let style = title_decoration::Style {
            fill: color_channels(title.fill),
            stroke_width: appearance.stroke_width,
            stroke_color: color_channels(appearance.stroke_color),
            shadow_distance: appearance.shadow_distance,
            shadow_softness: appearance.shadow_softness,
            shadow_color: color_channels(appearance.shadow_color),
            background_color: color_channels(appearance.background_color),
            background_opacity: appearance.background_opacity,
            opacity: appearance.opacity,
        };
        let geometry_active = style.geometry_active();
        let mut bounds = PixelBounds::default();
        let mut ink: Option<title_decoration::Rect> = None;
        buffer.draw(
            font_system,
            &mut self.swash_cache,
            cosmic_text::Color::rgb(255, 255, 255),
            |x, y, width, height, color| {
                if color.a() == 0 || width == 0 || height == 0 {
                    return;
                }
                if geometry_active {
                    let x0 = i64::from(x) + i64::from(offset_x);
                    let y0 = i64::from(y) + i64::from(offset_y);
                    let glyph = title_decoration::Rect {
                        x0,
                        y0,
                        x1: x0 + i64::from(width),
                        y1: y0 + i64::from(height),
                    };
                    ink = Some(ink.map_or(glyph, |current| current.union(glyph)));
                } else {
                    bounds.include(
                        x.saturating_add(offset_x),
                        y.saturating_add(offset_y),
                        width,
                        height,
                    );
                }
            },
        );
        trim_swash_cache_to_aggregate_budget(
            &mut self.swash_cache,
            self.cache_bytes,
            self.max_cache_bytes,
            self.max_glyph_cache_entries,
        );

        let (crop_x, crop_y, width, height, decoration_plan) = match (ink, geometry_active) {
            (Some(ink), true) => {
                let plan = title_decoration::Plan::for_ink(ink, style, uniform_scale)
                    .map_err(BasicTitleRasterError::from)?;
                let crop = plan.crop();
                let [crop_x, crop_y] = title_rect_origin(crop)?;
                let (width, height) = plan.dimensions();
                (crop_x, crop_y, width, height, Some(plan))
            }
            _ => {
                let (crop_x, crop_y, width, height) = bounds.extent()?.unwrap_or((0, 0, 1, 1));
                (crop_x, crop_y, width, height, None)
            }
        };
        let bilinear_composite_projection = geometry_active || title.layout_anchor.is_some();
        if !with_pixels {
            validate_face_binding(
                font_system,
                primary_id,
                &resolved_postscript_name,
                face_fingerprint,
            )?;
            admit(0)?;
            return Ok(TitleProduction::Metadata(BasicTitleRasterMetadata {
                extent: mondrian_effects::EffectFrameExtent::new(width, height),
                sampled_origin: [crop_x, crop_y],
                sampled_scale: uniform_scale,
                sampling,
                working_color_space,
                identity,
                face_fingerprint,
            }));
        }
        admit_raster(width, height)?;
        let pixel_count = (width as usize)
            .checked_mul(height as usize)
            .ok_or(BasicTitleRasterError::RasterSizeOverflow)?;
        let pixel_bytes = pixel_count
            .checked_mul(std::mem::size_of::<[f32; 4]>())
            .ok_or(BasicTitleRasterError::RasterSizeOverflow)?;
        admit(pixel_bytes)?;
        let mut decoration = decoration_plan
            .map(title_decoration::Raster::prepare_plan)
            .transpose()
            .map_err(BasicTitleRasterError::from)?;
        let mut pixels = if decoration.is_some() {
            Vec::new()
        } else {
            vec![[0.0f32; 4]; pixel_count]
        };
        let mut decoration_result: Result<(), title_decoration::Error> = Ok(());
        buffer.draw(
            font_system,
            &mut self.swash_cache,
            cosmic_text::Color::rgb(255, 255, 255),
            |x, y, draw_width, draw_height, color| {
                if color.a() == 0 {
                    return;
                }
                if let Some(decoration) = &mut decoration {
                    if decoration_result.is_ok() {
                        decoration_result = decoration.add_coverage(
                            i64::from(x) + i64::from(offset_x),
                            i64::from(y) + i64::from(offset_y),
                            draw_width,
                            draw_height,
                            color.a(),
                        );
                    }
                    return;
                }
                paint_coverage(
                    &mut pixels,
                    width,
                    height,
                    x.saturating_add(offset_x).saturating_sub(crop_x),
                    y.saturating_add(offset_y).saturating_sub(crop_y),
                    draw_width,
                    draw_height,
                    color.a() as f32 / 255.0,
                    title.fill,
                );
            },
        );
        trim_swash_cache_to_aggregate_budget(
            &mut self.swash_cache,
            self.cache_bytes,
            self.max_cache_bytes,
            self.max_glyph_cache_entries,
        );
        decoration_result.map_err(BasicTitleRasterError::from)?;
        validate_face_binding(
            font_system,
            primary_id,
            &resolved_postscript_name,
            face_fingerprint,
        )?;

        let pixels = if let Some(decoration) = decoration {
            let output = decoration.finish();
            debug_assert_eq!(
                (output.crop_x, output.crop_y, output.width, output.height),
                (i64::from(crop_x), i64::from(crop_y), width, height)
            );
            output.pixels
        } else {
            if appearance.opacity != 1.0 {
                for pixel in &mut pixels {
                    pixel[3] *= appearance.opacity;
                    if pixel[3] == 0.0 {
                        *pixel = [0.0; 4];
                    }
                }
            }
            pixels
        };
        let frame = BasicTitleRasterFrame {
            frame: CpuColorFrame::working_with_composite_projection(
                WorkingRgbaF32Frame {
                    sampling,
                    alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                    width,
                    height,
                    data: pixels,
                    color_space: working_color_space,
                },
                bilinear_composite_projection,
            ),
            sampled_origin: [crop_x, crop_y],
            sampled_scale: uniform_scale,
            identity,
            diagnostics: BasicTitleRasterDiagnostics {
                requested_family: title.font_family.clone(),
                resolved_postscript_name,
                resolved_weight,
                face_fingerprint,
                glyphs,
                cache_hit: false,
            },
        };
        if publish_cache {
            self.insert_cache(identity, frame.clone());
        }
        Ok(TitleProduction::Pixels(frame))
    }

    /// Materialize metadata for one independently anchored metadata line
    /// without instantiating the outer generic admission path recursively.
    #[allow(clippy::too_many_arguments)]
    fn produce_positioned_line_metadata(
        &mut self,
        styled_line: &EvaluatedBasicTitle,
        author_resolution: Resolution,
        title_safe_margin: f32,
        sampled_resolution: Resolution,
        working_color_space: WorkingColorSpace,
        owner_sample_aspect_ratio: mondrian_core::SampleAspectRatio,
    ) -> Result<BasicTitleRasterMetadata, BasicTitleRasterError> {
        match self.produce_with_admission::<BasicTitleRasterError>(
            styled_line,
            author_resolution,
            title_safe_margin,
            sampled_resolution,
            working_color_space,
            owner_sample_aspect_ratio,
            false,
            false,
            |_| Ok(()),
        )? {
            TitleProduction::Metadata(metadata) => Ok(metadata),
            TitleProduction::Pixels(_) => unreachable!("metadata production returns metadata"),
        }
    }

    /// Render one independently anchored metadata line without publishing it
    /// into the session cache; the parent publishes only after its own admission.
    #[allow(clippy::too_many_arguments)]
    fn produce_positioned_line_pixels(
        &mut self,
        styled_line: &EvaluatedBasicTitle,
        author_resolution: Resolution,
        title_safe_margin: f32,
        sampled_resolution: Resolution,
        working_color_space: WorkingColorSpace,
        owner_sample_aspect_ratio: mondrian_core::SampleAspectRatio,
    ) -> Result<BasicTitleRasterFrame, BasicTitleRasterError> {
        match self.produce_with_admission::<BasicTitleRasterError>(
            styled_line,
            author_resolution,
            title_safe_margin,
            sampled_resolution,
            working_color_space,
            owner_sample_aspect_ratio,
            true,
            false,
            |_| Ok(()),
        )? {
            TitleProduction::Pixels(raster) => Ok(raster),
            TitleProduction::Metadata(_) => unreachable!("pixel production returns pixels"),
        }
    }

    /// Composite independently anchored metadata lines, preserving each line's
    /// own crop and applying the title-level opacity once after line overlap.
    #[allow(clippy::too_many_arguments)]
    fn produce_positioned_lines_with_admission<E: From<BasicTitleRasterError>>(
        &mut self,
        title: &EvaluatedBasicTitle,
        author_resolution: Resolution,
        title_safe_margin: f32,
        sampled_resolution: Resolution,
        working_color_space: WorkingColorSpace,
        owner_sample_aspect_ratio: mondrian_core::SampleAspectRatio,
        sampling: mondrian_core::ImageSampling,
        uniform_scale: f32,
        identity: BasicTitleRasterIdentity,
        resolved_postscript_name: String,
        resolved_weight: u16,
        face_fingerprint: [u8; 32],
        with_pixels: bool,
        mut admit: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<TitleProduction, E> {
        let mut styled_line = title.clone();
        styled_line.positioned_lines.clear();
        styled_line.appearance.opacity = 1.0;
        if !with_pixels {
            let mut bounds: Option<title_decoration::Rect> = None;
            for line in &title.positioned_lines {
                styled_line.text.clone_from(&line.text);
                styled_line.layout_anchor = Some(line.anchor);
                styled_line.font_size = line.font_size;
                let metadata = self.produce_positioned_line_metadata(
                    &styled_line,
                    author_resolution,
                    title_safe_margin,
                    sampled_resolution,
                    working_color_space,
                    owner_sample_aspect_ratio,
                )?;
                let rect = title_metadata_rect(metadata);
                bounds = Some(bounds.map_or(rect, |current| current.union(rect)));
            }
            let bounds = bounds.expect("positioned-title callers provide at least one line");
            let origin = title_rect_origin(bounds)?;
            let (width, height) = bounds.dimensions().map_err(BasicTitleRasterError::from)?;
            admit(0)?;
            return Ok(TitleProduction::Metadata(BasicTitleRasterMetadata {
                extent: mondrian_effects::EffectFrameExtent::new(width, height),
                sampled_origin: origin,
                sampled_scale: uniform_scale,
                sampling,
                working_color_space,
                identity,
                face_fingerprint,
            }));
        }

        let mut rasters: Vec<BasicTitleRasterFrame> =
            Vec::with_capacity(title.positioned_lines.len());
        let mut scratch_pixels = 0u64;
        let mut glyphs = 0u32;
        for line in &title.positioned_lines {
            styled_line.text.clone_from(&line.text);
            styled_line.layout_anchor = Some(line.anchor);
            styled_line.font_size = line.font_size;
            let raster = self.produce_positioned_line_pixels(
                &styled_line,
                author_resolution,
                title_safe_margin,
                sampled_resolution,
                working_color_space,
                owner_sample_aspect_ratio,
            )?;
            let extent = raster.frame().rgba_f32();
            let extent_width = extent.width;
            let extent_height = extent.height;
            scratch_pixels =
                scratch_pixels.saturating_add(u64::from(extent_width) * u64::from(extent_height));
            glyphs = glyphs.saturating_add(raster.diagnostics().glyphs);
            rasters.push(raster);
            if scratch_pixels > MAX_RASTER_PIXELS {
                return Err(BasicTitleRasterError::RasterBudgetExceeded {
                    width: extent_width,
                    height: extent_height,
                    max_pixels: MAX_RASTER_PIXELS,
                }
                .into());
            }
        }
        let bounds = rasters
            .iter()
            .map(title_raster_rect)
            .reduce(|current, rect| current.union(rect))
            .expect("positioned-title callers provide at least one line");
        let origin = title_rect_origin(bounds)?;
        let (width, height) = bounds.dimensions().map_err(BasicTitleRasterError::from)?;
        let union_pixel_count = (width as usize)
            .checked_mul(height as usize)
            .ok_or(BasicTitleRasterError::RasterSizeOverflow)?;
        let union_pixels = u64::from(width) * u64::from(height);
        if scratch_pixels.saturating_add(union_pixels) > MAX_RASTER_PIXELS {
            return Err(BasicTitleRasterError::RasterBudgetExceeded {
                width,
                height,
                max_pixels: MAX_RASTER_PIXELS,
            }
            .into());
        }
        admit_raster(width, height)?;
        let pixel_bytes = union_pixel_count
            .checked_mul(std::mem::size_of::<[f32; 4]>())
            .ok_or(BasicTitleRasterError::RasterSizeOverflow)?;
        admit(pixel_bytes)?;

        // Lines produced above were kept local until the consumer admitted the
        // returned union pixels. Publish only then, so a refusal cannot retain
        // new raster cache entries.
        for raster in &rasters {
            if !raster.diagnostics().cache_hit {
                self.insert_cache(raster.identity(), raster.clone());
            }
        }
        let mut pixels = vec![[0.0f32; 4]; union_pixel_count];
        for raster in &rasters {
            let frame = raster.frame().rgba_f32();
            let [raster_x, raster_y] = raster.sampled_origin();
            let dst_x = (i64::from(raster_x) - bounds.x0) as usize;
            let dst_y = (i64::from(raster_y) - bounds.y0) as usize;
            for (row, src) in frame.data.chunks_exact(frame.width as usize).enumerate() {
                let start = (dst_y + row) * width as usize + dst_x;
                for (dst, &src) in pixels[start..start + src.len()].iter_mut().zip(src) {
                    title_decoration::over(dst, src, 1.0);
                }
            }
        }
        for pixel in &mut pixels {
            let [r, g, b, a] = *pixel;
            if a > 0.0 && title.appearance.opacity > 0.0 {
                *pixel = [r / a, g / a, b / a, a * title.appearance.opacity];
            } else {
                *pixel = [0.0; 4];
            }
        }
        let frame = BasicTitleRasterFrame {
            frame: CpuColorFrame::working_with_composite_projection(
                WorkingRgbaF32Frame {
                    sampling,
                    alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                    width,
                    height,
                    data: pixels,
                    color_space: working_color_space,
                },
                true,
            ),
            sampled_origin: origin,
            sampled_scale: uniform_scale,
            identity,
            diagnostics: BasicTitleRasterDiagnostics {
                requested_family: title.font_family.clone(),
                resolved_postscript_name,
                resolved_weight,
                face_fingerprint,
                glyphs,
                cache_hit: false,
            },
        };
        self.insert_cache(identity, frame.clone());
        Ok(TitleProduction::Pixels(frame))
    }

    fn insert_cache(&mut self, key: BasicTitleRasterIdentity, frame: BasicTitleRasterFrame) {
        let frame_bytes = frame.retained_bytes();
        if frame_bytes > self.max_cache_bytes {
            return;
        }
        if let Some(replaced) = self.cache.put(key, frame) {
            self.cache_bytes = self.cache_bytes.saturating_sub(replaced.retained_bytes());
        }
        self.cache_bytes = self.cache_bytes.saturating_add(frame_bytes);
        while self.cache_bytes > self.max_cache_bytes {
            let Some((_, retired)) = self.cache.pop_lru() else {
                self.cache_bytes = 0;
                break;
            };
            self.cache_bytes = self.cache_bytes.saturating_sub(retired.retained_bytes());
        }
        self.trim_aggregate_cache();
    }

    fn glyph_cache_bytes(&self) -> usize {
        swash_cache_bytes(&self.swash_cache)
    }

    fn trim_aggregate_cache(&mut self) {
        trim_swash_cache_to_aggregate_budget(
            &mut self.swash_cache,
            self.cache_bytes,
            self.max_cache_bytes,
            self.max_glyph_cache_entries,
        );
    }
}

fn swash_cache_bytes(swash_cache: &SwashCache) -> usize {
    let images = swash_cache
        .image_cache
        .values()
        .filter_map(Option::as_ref)
        .fold(0_usize, |bytes, image| {
            bytes.saturating_add(image.data.len())
        });
    swash_cache
        .outline_command_cache
        .values()
        .filter_map(Option::as_ref)
        .fold(images, |bytes, commands| {
            bytes.saturating_add(std::mem::size_of_val(commands.as_ref()))
        })
}

fn trim_swash_cache_to_aggregate_budget(
    swash_cache: &mut SwashCache,
    frame_cache_bytes: usize,
    max_cache_bytes: usize,
    max_glyph_cache_entries: usize,
) {
    let glyph_entries = swash_cache
        .image_cache
        .len()
        .saturating_add(swash_cache.outline_command_cache.len());
    if frame_cache_bytes.saturating_add(swash_cache_bytes(swash_cache)) <= max_cache_bytes
        && glyph_entries <= max_glyph_cache_entries
    {
        return;
    }
    // Swash exposes no bounded eviction Interface. Clearing this transient
    // acceleration cache preserves face bindings and frame-cache identity
    // while keeping persistent title residency inside the caller budget.
    swash_cache.image_cache.clear();
    swash_cache.outline_command_cache.clear();
}

fn bind_face_fingerprint(
    bindings: &mut HashMap<BasicTitleFontQuery, [u8; 32]>,
    query: BasicTitleFontQuery,
    postscript_name: &str,
    actual: [u8; 32],
) -> Result<(), BasicTitleRasterError> {
    if let Some(expected) = bindings.get(&query) {
        if *expected != actual {
            return Err(BasicTitleRasterError::FontDependencyChanged {
                postscript_name: postscript_name.to_owned(),
                expected: *expected,
                actual,
            });
        }
    } else {
        bindings.insert(query, actual);
    }
    Ok(())
}

/// Return the font-independent identity of one Basic Title raster request.
///
/// Preview uses this key only to coalesce identical background work. The
/// completed frame identity additionally contains the resolved font bytes and
/// face index, so downstream output identity names the exact face used. This
/// request key is Session-scoped; a font-catalog refresh must rotate the owning
/// raster Session instead of reusing it.
pub fn basic_title_raster_request_identity(
    title: &EvaluatedBasicTitle,
    author_resolution: Resolution,
    title_safe_margin: f32,
    sampled_resolution: Resolution,
    working_color_space: WorkingColorSpace,
    owner_sample_aspect_ratio: mondrian_core::SampleAspectRatio,
) -> BasicTitleRasterRequestIdentity {
    let mut hasher =
        BasicTitleIdentityHasher::new(b"mondrian.renderer.basic-title-raster-request.v1");
    hash_title_raster_request(
        &mut hasher,
        title,
        author_resolution,
        title_safe_margin,
        sampled_resolution,
        working_color_space,
    );
    owner_sample_aspect_ratio.hash(&mut hasher);
    BasicTitleRasterRequestIdentity(hasher.finish_identity())
}

/// Project a sampled title raster through its Clip transform into one sampled
/// output canvas.
pub fn project_basic_title_transform(
    clip_transform: [f32; 6],
    sampled_source_to_author: [f32; 6],
    output_author_resolution: Resolution,
    output_sampled_resolution: Resolution,
) -> Option<[f32; 6]> {
    if output_author_resolution.width == 0
        || output_author_resolution.height == 0
        || output_sampled_resolution.width == 0
        || output_sampled_resolution.height == 0
        || clip_transform
            .iter()
            .chain(sampled_source_to_author.iter())
            .any(|v| !v.is_finite())
    {
        return None;
    }
    let source_to_transformed_author = multiply_affine(clip_transform, sampled_source_to_author);
    let author_to_output = [
        output_sampled_resolution.width as f32 / output_author_resolution.width as f32,
        0.0,
        0.0,
        0.0,
        output_sampled_resolution.height as f32 / output_author_resolution.height as f32,
        0.0,
    ];
    let projected = multiply_affine(author_to_output, source_to_transformed_author);
    projected.iter().all(|value| value.is_finite()).then_some(projected)
}

fn multiply_affine(left: [f32; 6], right: [f32; 6]) -> [f32; 6] {
    [
        left[0] * right[0] + left[1] * right[3],
        left[0] * right[1] + left[1] * right[4],
        left[0] * right[2] + left[1] * right[5] + left[2],
        left[3] * right[0] + left[4] * right[3],
        left[3] * right[1] + left[4] * right[4],
        left[3] * right[2] + left[4] * right[5] + left[5],
    ]
}

fn validate_canvas(author: Resolution, sampled: Resolution) -> Result<(), BasicTitleRasterError> {
    if author.width == 0 || author.height == 0 || sampled.width == 0 || sampled.height == 0 {
        Err(BasicTitleRasterError::InvalidCanvas {
            author_width: author.width,
            author_height: author.height,
            sampled_width: sampled.width,
            sampled_height: sampled.height,
        })
    } else {
        Ok(())
    }
}

fn validate_title_safe_margin(value: f32) -> Result<(), BasicTitleRasterError> {
    if value.is_finite() && (0.0..1.0).contains(&value) {
        Ok(())
    } else {
        Err(BasicTitleRasterError::InvalidTitleSafeMargin { value: value.to_string() })
    }
}

fn admit_raster(width: u32, height: u32) -> Result<(), BasicTitleRasterError> {
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or(BasicTitleRasterError::RasterSizeOverflow)?;
    if pixels > MAX_RASTER_PIXELS {
        Err(BasicTitleRasterError::RasterBudgetExceeded {
            width,
            height,
            max_pixels: MAX_RASTER_PIXELS,
        })
    } else {
        Ok(())
    }
}

fn cosmic_style(style: BasicTitleFontStyle) -> Style {
    match style {
        BasicTitleFontStyle::Normal => Style::Normal,
        BasicTitleFontStyle::Italic => Style::Italic,
        BasicTitleFontStyle::Oblique => Style::Oblique,
    }
}

const fn basic_title_font_style_order(style: BasicTitleFontStyle) -> u8 {
    match style {
        BasicTitleFontStyle::Normal => 0,
        BasicTitleFontStyle::Italic => 1,
        BasicTitleFontStyle::Oblique => 2,
    }
}

fn cosmic_align(align: BasicTitleHorizontalAlign) -> Align {
    match align {
        BasicTitleHorizontalAlign::Left => Align::Left,
        BasicTitleHorizontalAlign::Center => Align::Center,
        BasicTitleHorizontalAlign::Right => Align::Right,
    }
}

fn validate_face_binding(
    font_system: &FontSystem,
    id: FontFaceId,
    postscript_name: &str,
    expected: [u8; 32],
) -> Result<(), BasicTitleRasterError> {
    let actual = fingerprint_face(font_system, id).ok_or_else(|| {
        BasicTitleRasterError::FontFaceUnavailable { postscript_name: postscript_name.into() }
    })?;
    if actual != expected {
        return Err(BasicTitleRasterError::FontDependencyChanged {
            postscript_name: postscript_name.into(),
            expected,
            actual,
        });
    }
    Ok(())
}

fn fingerprint_face(font_system: &FontSystem, id: FontFaceId) -> Option<[u8; 32]> {
    font_system.db().with_face_data(id, |bytes, face_index| {
        fingerprint_font_bytes(bytes, face_index)
    })
}

fn fingerprint_font_bytes(bytes: &[u8], face_index: u32) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(face_index.to_le_bytes());
    hasher.update(bytes);
    hasher.finalize().into()
}

fn fingerprint_font_source(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

struct ResolvedBasicTitleFontFace {
    id: FontFaceId,
    postscript_name: String,
    resolved_weight: u16,
    fingerprint: [u8; 32],
}

fn resolve_font_face(
    font_system: &FontSystem,
    query: &BasicTitleFontQuery,
) -> Result<ResolvedBasicTitleFontFace, BasicTitleRasterError> {
    let families = [Family::Name(query.family.as_str())];
    let id = font_system
        .db()
        .query(&Query {
            families: &families,
            weight: Weight(query.weight),
            stretch: Stretch::Normal,
            style: cosmic_style(query.style),
        })
        .ok_or_else(|| BasicTitleRasterError::MissingFontFamily { family: query.family.clone() })?;
    let face = font_system
        .db()
        .face(id)
        .ok_or_else(|| BasicTitleRasterError::MissingFontFamily { family: query.family.clone() })?;
    let postscript_name = face.post_script_name.clone();
    let fingerprint = fingerprint_face(font_system, id).ok_or_else(|| {
        BasicTitleRasterError::FontFaceUnavailable { postscript_name: postscript_name.clone() }
    })?;
    Ok(ResolvedBasicTitleFontFace {
        id,
        postscript_name,
        resolved_weight: face.weight.0,
        fingerprint,
    })
}

fn title_raster_identity(
    request_identity: BasicTitleRasterRequestIdentity,
    face_fingerprint: [u8; 32],
) -> BasicTitleRasterIdentity {
    let mut hasher =
        BasicTitleIdentityHasher::new(b"mondrian.renderer.basic-title-raster-frame.v1");
    request_identity.hash(&mut hasher);
    face_fingerprint.hash(&mut hasher);
    BasicTitleRasterIdentity(hasher.finish_identity())
}

struct BasicTitleIdentityHasher {
    hasher: Sha256,
}

impl BasicTitleIdentityHasher {
    fn new(domain: &'static [u8]) -> Self {
        let mut identity = Self { hasher: Sha256::new() };
        identity.write(domain);
        identity
    }

    fn finish_identity(self) -> [u8; 32] {
        self.hasher.finalize().into()
    }
}

impl Hasher for BasicTitleIdentityHasher {
    fn finish(&self) -> u64 {
        let identity: [u8; 32] = self.hasher.clone().finalize().into();
        u64::from_le_bytes([
            identity[0],
            identity[1],
            identity[2],
            identity[3],
            identity[4],
            identity[5],
            identity[6],
            identity[7],
        ])
    }

    fn write(&mut self, bytes: &[u8]) {
        self.hasher.update((bytes.len() as u64).to_le_bytes());
        self.hasher.update(bytes);
    }
}

fn write_hex_identity(
    identity: [u8; 32],
    formatter: &mut std::fmt::Formatter<'_>,
) -> std::fmt::Result {
    for byte in identity {
        write!(formatter, "{byte:02x}")?;
    }
    Ok(())
}

fn hash_title_raster_request(
    hasher: &mut impl Hasher,
    title: &EvaluatedBasicTitle,
    author: Resolution,
    title_safe_margin: f32,
    sampled: Resolution,
    working: WorkingColorSpace,
) {
    // Revision tag prevents an implementation contract change from reusing
    // an earlier session key.
    3u8.hash(hasher);
    title.text.hash(hasher);
    title.font_family.hash(hasher);
    title.font_weight.hash(hasher);
    title.font_style.hash(hasher);
    title.font_size.to_bits().hash(hasher);
    let appearance = title.appearance;
    for color in [
        title.fill,
        appearance.stroke_color,
        appearance.shadow_color,
        appearance.background_color,
    ] {
        color_channels(color).map(f32::to_bits).hash(hasher);
    }
    for value in [
        appearance.stroke_width,
        appearance.shadow_distance,
        appearance.shadow_softness,
        appearance.background_opacity,
        appearance.opacity,
    ] {
        value.to_bits().hash(hasher);
    }
    title.tracking_em.to_bits().hash(hasher);
    title.line_height.to_bits().hash(hasher);
    title.horizontal_align.hash(hasher);
    title.vertical_align.hash(hasher);
    title.layout_anchor.map(|anchor| anchor.map(f32::to_bits)).hash(hasher);
    if !title.positioned_lines.is_empty() {
        title.positioned_lines.len().hash(hasher);
        for line in &title.positioned_lines {
            line.text.hash(hasher);
            line.anchor.map(f32::to_bits).hash(hasher);
            line.font_size.to_bits().hash(hasher);
        }
    }
    author.width.hash(hasher);
    author.height.hash(hasher);
    title_safe_margin.to_bits().hash(hasher);
    sampled.width.hash(hasher);
    sampled.height.hash(hasher);
    working.hash(hasher);
}

#[derive(Debug, Default)]
struct PixelBounds {
    min_x: i64,
    min_y: i64,
    max_x: i64,
    max_y: i64,
    present: bool,
}

impl PixelBounds {
    fn include(&mut self, x: i32, y: i32, width: u32, height: u32) {
        let x = i64::from(x);
        let y = i64::from(y);
        let max_x = x.saturating_add(i64::from(width));
        let max_y = y.saturating_add(i64::from(height));
        if !self.present {
            self.min_x = x;
            self.min_y = y;
            self.max_x = max_x;
            self.max_y = max_y;
            self.present = true;
        } else {
            self.min_x = self.min_x.min(x);
            self.min_y = self.min_y.min(y);
            self.max_x = self.max_x.max(max_x);
            self.max_y = self.max_y.max(max_y);
        }
    }

    fn extent(&self) -> Result<Option<(i32, i32, u32, u32)>, BasicTitleRasterError> {
        if !self.present {
            return Ok(None);
        }
        let min_x =
            i32::try_from(self.min_x).map_err(|_| BasicTitleRasterError::RasterSizeOverflow)?;
        let min_y =
            i32::try_from(self.min_y).map_err(|_| BasicTitleRasterError::RasterSizeOverflow)?;
        let width = self
            .max_x
            .checked_sub(self.min_x)
            .and_then(|width| u32::try_from(width).ok())
            .ok_or(BasicTitleRasterError::RasterSizeOverflow)?;
        let height = self
            .max_y
            .checked_sub(self.min_y)
            .and_then(|height| u32::try_from(height).ok())
            .ok_or(BasicTitleRasterError::RasterSizeOverflow)?;
        Ok(Some((min_x, min_y, width.max(1), height.max(1))))
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_coverage(
    pixels: &mut [[f32; 4]],
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    draw_width: u32,
    draw_height: u32,
    coverage: f32,
    fill: mondrian_core::Color,
) {
    let source_alpha = (coverage * fill.a).clamp(0.0, 1.0);
    if source_alpha <= 0.0 {
        return;
    }
    for row in 0..draw_height {
        let target_y = i64::from(y) + i64::from(row);
        if !(0..i64::from(height)).contains(&target_y) {
            continue;
        }
        for column in 0..draw_width {
            let target_x = i64::from(x) + i64::from(column);
            if !(0..i64::from(width)).contains(&target_x) {
                continue;
            }
            let index = target_y as usize * width as usize + target_x as usize;
            if let Some(pixel) = pixels.get_mut(index) {
                pixel[0] = fill.r;
                pixel[1] = fill.g;
                pixel[2] = fill.b;
                pixel[3] = source_alpha + pixel[3] * (1.0 - source_alpha);
            }
        }
    }
}

fn color_channels(color: mondrian_core::Color) -> [f32; 4] {
    [color.r, color.g, color.b, color.a]
}

fn title_metadata_rect(metadata: BasicTitleRasterMetadata) -> title_decoration::Rect {
    let origin = metadata.sampled_origin();
    let extent = metadata.extent();
    title_decoration_rect(origin, extent.width(), extent.height())
}

fn title_raster_rect(raster: &BasicTitleRasterFrame) -> title_decoration::Rect {
    let frame = raster.frame().rgba_f32();
    title_decoration_rect(raster.sampled_origin(), frame.width, frame.height)
}

fn title_decoration_rect(origin: [i32; 2], width: u32, height: u32) -> title_decoration::Rect {
    let x0 = i64::from(origin[0]);
    let y0 = i64::from(origin[1]);
    title_decoration::Rect {
        x0,
        y0,
        x1: x0 + i64::from(width),
        y1: y0 + i64::from(height),
    }
}

fn title_rect_origin(rect: title_decoration::Rect) -> Result<[i32; 2], BasicTitleRasterError> {
    let x = i32::try_from(rect.x0).map_err(|_| BasicTitleRasterError::RasterSizeOverflow)?;
    let y = i32::try_from(rect.y0).map_err(|_| BasicTitleRasterError::RasterSizeOverflow)?;
    Ok([x, y])
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{default_basic_title_font_family, BasicTitle, TimelineTime};

    fn evaluated(text: &str) -> EvaluatedBasicTitle {
        BasicTitle::new(text, default_basic_title_font_family())
            .expect("title")
            .evaluate(TimelineTime::ZERO)
            .expect("evaluate")
    }

    #[test]
    fn title_metadata_uses_exact_producer_geometry_without_working_pixels() {
        let mut rasterizer = BasicTitleRasterizer::with_cache_budget(4, 8 * 1024 * 1024);
        let mut title = evaluated(&"Off-canvas ink ".repeat(4));
        title.font_size = 36.;
        title.horizontal_align = BasicTitleHorizontalAlign::Right;
        title.vertical_align = BasicTitleVerticalAlign::Bottom;
        title.fill = mondrian_core::Color { r: 2., g: -0.25, b: 1.5, a: 0.6 };
        let author = Resolution { width: 317, height: 179 };
        let sampled = Resolution { width: 159, height: 90 };
        let par = mondrian_core::SampleAspectRatio::new(4, 3).unwrap();
        let space = WorkingColorSpace::LinearRec2020;
        let metadata = rasterizer
            .metadata_with_admission(&title, author, 0.2, sampled, space, par, |bytes| {
                assert_eq!(bytes, 0, "geometry cannot lend or allocate working pixels");
                Ok::<_, BasicTitleRasterError>(())
            })
            .unwrap();
        assert!(
            rasterizer.cache.is_empty(),
            "metadata creates no raster-cache entry"
        );
        assert_eq!(rasterizer.cache_bytes, 0);
        let origin = metadata.sampled_origin();
        assert!(
            origin.iter().any(|value| *value < 0)
                || i64::from(origin[0]) + i64::from(metadata.extent().width())
                    > i64::from(sampled.width)
                || i64::from(origin[1]) + i64::from(metadata.extent().height())
                    > i64::from(sampled.height),
            "retain actual ink outside the canvas: {metadata:?}"
        );
        let request = basic_title_raster_request_identity(&title, author, 0.2, sampled, space, par);
        assert!(metadata.matches_request(request));
        let mut pixel_bytes = 0;
        let raster = rasterizer
            .rasterize_with_admission(&title, author, 0.2, sampled, space, par, |bytes| {
                pixel_bytes = bytes;
                Ok::<_, BasicTitleRasterError>(())
            })
            .unwrap();
        assert!(pixel_bytes > 0);
        assert_eq!(metadata, raster.metadata());
        assert_eq!(
            BasicTitleImageDomain::from_metadata([metadata]).unwrap(),
            BasicTitleImageDomain::from_rasters([&raster]).unwrap()
        );
        let cached = rasterizer
            .metadata_with_admission(&title, author, 0.2, sampled, space, par, |bytes| {
                assert_eq!(bytes, 0, "cached metadata does not lend its pixel Arc");
                Ok::<_, BasicTitleRasterError>(())
            })
            .unwrap();
        assert_eq!(metadata, cached);
        let mut changed = title.clone();
        changed.fill.a = 0.25;
        assert!(
            !metadata.matches_request(basic_title_raster_request_identity(
                &changed, author, 0.2, sampled, space, par
            ))
        );
    }

    #[test]
    fn title_metadata_preserves_typed_refusal_before_font_work() {
        #[derive(Debug, PartialEq)]
        enum Refusal {
            Raster,
            Canceled,
        }
        impl From<BasicTitleRasterError> for Refusal {
            fn from(_: BasicTitleRasterError) -> Self {
                Self::Raster
            }
        }
        let mut rasterizer = BasicTitleRasterizer::new();
        let result = rasterizer.metadata_with_admission(
            &evaluated("Canceled geometry"),
            Resolution::FHD,
            0.2,
            Resolution::HD,
            WorkingColorSpace::LinearRec709,
            mondrian_core::SampleAspectRatio::SQUARE,
            |bytes| {
                assert_eq!(bytes, 0);
                Err::<(), _>(Refusal::Canceled)
            },
        );
        assert_eq!(result.unwrap_err(), Refusal::Canceled);
        assert!(rasterizer.font_system.is_none());
        assert_eq!(rasterizer.retained_cache_bytes(), 0);
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn platform_default_title_renders_authored_chinese_without_undeclared_fallback() {
        let mut rasterizer = BasicTitleRasterizer::new();
        let output = rasterizer
            .rasterize(
                &evaluated("标题"),
                Resolution::FHD,
                0.20,
                Resolution::HD,
                WorkingColorSpace::LinearRec709,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .expect("the default title must use its declared font");
        assert!(output.frame.rgba_f32().data.iter().any(|pixel| pixel[3] > 0.0));
    }

    #[test]
    fn clip_info_title_aligns_about_the_requested_anchor() {
        use mondrian_core::automation::{PropertyMutation, PropertyValue};

        let resolution = Resolution { width: 400, height: 200 };
        let mut title = BasicTitle::new_clip_info(default_basic_title_font_family()).unwrap();
        title
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: BasicTitle::FONT_SIZE_PATH.to_owned(),
                value: PropertyValue::Float(34.0),
            })
            .unwrap();
        let mut rasterizer = BasicTitleRasterizer::new();
        let positions: Vec<_> = ["left", "center", "right"]
            .into_iter()
            .map(|alignment| {
                title
                    .apply_property_mutation(PropertyMutation::SetStaticValue {
                        path: BasicTitle::HORIZONTAL_ALIGN_PATH.to_owned(),
                        value: PropertyValue::Enum(alignment.to_owned()),
                    })
                    .unwrap();
                let info = title.clip_info().unwrap().unwrap();
                let evaluated = title
                    .evaluate_clip_info_for_render(TimelineTime::ZERO, info, "Shot 12", resolution)
                    .unwrap();
                let frame = rasterizer
                    .rasterize(
                        &evaluated,
                        resolution,
                        0.2,
                        resolution,
                        WorkingColorSpace::LinearRec709,
                        mondrian_core::SampleAspectRatio::SQUARE,
                    )
                    .unwrap();
                let x = frame.sampled_source_to_author()[2];
                (x, frame.frame().rgba_f32().width as f32)
            })
            .collect();
        let [left, center, right] = positions.as_slice() else {
            unreachable!()
        };
        assert!((left.0 - 200.0).abs() <= 5.0);
        assert!((center.0 + center.1 * 0.5 - 200.0).abs() <= 5.0);
        assert!((right.0 + right.1 - 200.0).abs() <= 5.0);
    }

    #[test]
    fn timecode_title_raster_identity_includes_label_and_anchor() {
        use mondrian_core::{Rational, TimelineDisplaySettings, TitleTimecode};

        let clock = TitleTimecode::default();
        let evaluate = |clock, sequence_time| {
            BasicTitle::new_timecode(clock, default_basic_title_font_family())
                .unwrap()
                .evaluate_for_render(
                    TimelineTime::ZERO,
                    sequence_time,
                    Rational::FPS_30,
                    TimelineDisplaySettings::frames(0),
                    None,
                )
                .unwrap()
        };
        let resolution = Resolution { width: 320, height: 180 };
        let mut rasterizer = BasicTitleRasterizer::new();
        let mut render = |title: &EvaluatedBasicTitle| {
            rasterizer
                .rasterize(
                    title,
                    resolution,
                    0.20,
                    resolution,
                    WorkingColorSpace::LinearRec709,
                    mondrian_core::SampleAspectRatio::SQUARE,
                )
                .unwrap()
        };
        let at_origin = evaluate(clock, TimelineTime::ZERO);
        let first = render(&at_origin);
        assert!(render(&at_origin).diagnostics.cache_hit);
        assert!(first.frame().rgba_f32().data.iter().any(|pixel| pixel[3] > 0.0));

        let next = evaluate(clock, TimelineTime::new(1, 30).unwrap());
        assert_eq!(next.text, "00:00:00:01");
        assert_ne!(render(&next).identity(), first.identity());

        let moved = evaluate(
            TitleTimecode { position: [45.6, 31.6], ..clock },
            TimelineTime::ZERO,
        );
        let moved = render(&moved);
        assert_ne!(moved.identity(), first.identity());
        let a = first.sampled_source_to_author();
        let b = moved.sampled_source_to_author();
        assert_eq!([b[2] - a[2], b[5] - a[5]], [20.0, 6.0]);
        assert_eq!(first.frame().rgba_f32().data, moved.frame().rgba_f32().data);

        let mut transparent = at_origin;
        transparent.appearance.background_opacity = 0.0;
        assert!(render(&transparent).frame().uses_bilinear_composite_projection());
    }

    #[test]
    fn metadata_burn_in_applies_global_opacity_once_after_line_overlap() {
        let mut title = evaluated("");
        let line = mondrian_core::PositionedTitleLine {
            text: "Overlap".into(),
            anchor: [320.0, 160.0],
            font_size: 36.0,
        };
        title.appearance.opacity = 0.4;
        title.positioned_lines = vec![line.clone(), line];
        let mut rasterizer = BasicTitleRasterizer::new();
        let mut render = |title: &EvaluatedBasicTitle| {
            rasterizer
                .rasterize(
                    title,
                    Resolution::FHD,
                    0.15,
                    Resolution::FHD,
                    WorkingColorSpace::LinearRec709,
                    mondrian_core::SampleAspectRatio::SQUARE,
                )
                .unwrap()
        };
        let combined = render(&title);
        let max_alpha = combined
            .frame()
            .rgba_f32()
            .data
            .iter()
            .map(|pixel| pixel[3])
            .fold(0.0, f32::max);
        assert!((max_alpha - 0.4).abs() < 1e-6);
        assert!(render(&title).diagnostics().cache_hit);
        title.positioned_lines[1].anchor[1] += 20.0;
        assert_ne!(combined.identity(), render(&title).identity());
    }

    #[test]
    fn decorated_title_keeps_the_glyph_anchor_and_applies_opacity_to_the_group() {
        let mut rasterizer = BasicTitleRasterizer::new();
        let mut title = evaluated("Mondrian\nTitle");
        title.font_size = 34.0;
        title.horizontal_align = BasicTitleHorizontalAlign::Left;
        title.vertical_align = BasicTitleVerticalAlign::Top;
        let mut rasterize = |title: &EvaluatedBasicTitle| {
            rasterizer
                .rasterize(
                    title,
                    Resolution { width: 320, height: 180 },
                    0.0,
                    Resolution { width: 250, height: 119 },
                    WorkingColorSpace::LinearRec709,
                    mondrian_core::SampleAspectRatio::new(4, 3).unwrap(),
                )
                .unwrap()
        };
        let plain = rasterize(&title);
        let same = rasterize(&title);
        assert!(same.diagnostics.cache_hit);
        assert_eq!(plain.frame.rgba_f32().data, same.frame.rgba_f32().data);
        title.appearance.opacity = 0.25;
        let dim = rasterize(&title);
        assert_eq!(
            dim.sampled_source_to_author(),
            plain.sampled_source_to_author()
        );
        for (source, dimmed) in plain.frame.rgba_f32().data.iter().zip(&dim.frame.rgba_f32().data) {
            assert_eq!(&source[..3], &dimmed[..3]);
            assert_eq!(source[3] * 0.25, dimmed[3]);
        }

        let query = BasicTitleFontQuery::from_title(&title);
        title.appearance.stroke_width = 9.0;
        title.appearance.shadow_distance = 6.0;
        title.appearance.background_opacity = 0.5;
        title.appearance.opacity = 1.0;
        let decorated = rasterize(&title);
        assert_eq!(BasicTitleFontQuery::from_title(&title), query);
        assert_eq!(
            decorated.diagnostics.face_fingerprint,
            plain.diagnostics.face_fingerprint
        );
        assert_ne!(decorated.identity, plain.identity);
        assert!(decorated.frame.descriptor().width > plain.frame.descriptor().width);
        assert!(decorated.frame.descriptor().height > plain.frame.descriptor().height);
        assert!(decorated.sampled_source_to_author()[2] < plain.sampled_source_to_author()[2]);
        assert!(decorated.sampled_source_to_author()[5] < plain.sampled_source_to_author()[5]);
        title.appearance.opacity = 0.5;
        let dim = rasterize(&title);
        assert_eq!(
            dim.sampled_source_to_author(),
            decorated.sampled_source_to_author()
        );
        for (source, dimmed) in
            decorated.frame.rgba_f32().data.iter().zip(&dim.frame.rgba_f32().data)
        {
            assert_eq!(&source[..3], &dimmed[..3]);
            assert_eq!(source[3] * 0.5, dimmed[3]);
        }
        title.text = "   \n   ".into();
        let blank = rasterize(&title);
        assert_eq!(blank.frame.rgba_f32().data, [[0.0; 4]]);
    }

    #[test]
    fn title_raster_is_tightly_cropped_straight_alpha_working_color() {
        let mut rasterizer = BasicTitleRasterizer::new();
        let output = rasterizer
            .rasterize(
                &evaluated("Mondrian"),
                Resolution::FHD,
                0.20,
                Resolution::FHD,
                WorkingColorSpace::LinearRec709,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .expect("raster");

        assert!(output.frame.descriptor().width < Resolution::FHD.width);
        assert!(output.frame.descriptor().height < Resolution::FHD.height);
        assert_eq!(
            output.frame.descriptor().alpha,
            crate::ColorFrameAlpha::StraightCoverage
        );
        assert!(output.frame.rgba_f32().data.iter().any(|pixel| pixel[3] > 0.0));
        assert!(!output.diagnostics.cache_hit);
    }

    #[test]
    fn title_crop_origin_tracks_canvas_alignment_without_changing_source_pixels() {
        let mut rasterizer = BasicTitleRasterizer::new();
        let mut title = evaluated("Glyph");
        title.font_size = 32.0;
        title.fill = mondrian_core::Color { r: 1.0, g: 0.25, b: 0.5, a: 0.75 };
        title.horizontal_align = BasicTitleHorizontalAlign::Right;
        title.vertical_align = BasicTitleVerticalAlign::Top;
        let first_canvas = Resolution { width: 512, height: 96 };
        let shift = 127;
        let second_canvas = Resolution { width: first_canvas.width + shift, ..first_canvas };
        let mut render = |canvas| {
            rasterizer
                .rasterize(
                    &title,
                    canvas,
                    0.0,
                    canvas,
                    WorkingColorSpace::LinearRec709,
                    mondrian_core::SampleAspectRatio::SQUARE,
                )
                .unwrap()
        };
        let first = render(first_canvas);
        let second = render(second_canvas);
        let again = render(first_canvas);
        assert_eq!(
            second.sampled_origin()[0] - first.sampled_origin()[0],
            shift as i32
        );
        assert_eq!(second.sampled_origin()[1], first.sampled_origin()[1]);
        assert_eq!(
            second.frame().rgba_f32().data,
            first.frame().rgba_f32().data
        );
        assert_eq!(again.sampled_origin(), first.sampled_origin());
        assert_eq!(
            again.sampled_source_to_author(),
            first.sampled_source_to_author()
        );
        assert!(again.diagnostics().cache_hit);
    }

    #[test]
    fn title_crop_retains_visible_glyph_pixels_outside_the_author_canvas() {
        let mut rasterizer = BasicTitleRasterizer::new();
        let mut title = evaluated(&"Mondrian ".repeat(16));
        title.font_size = 48.0;
        title.fill = mondrian_core::Color { r: 1.0, g: 0.25, b: 0.5, a: 0.75 };
        title.horizontal_align = BasicTitleHorizontalAlign::Left;
        title.vertical_align = BasicTitleVerticalAlign::Top;
        let canvas = Resolution { width: 32, height: 24 };
        let raster = rasterizer
            .rasterize(
                &title,
                canvas,
                0.0,
                canvas,
                WorkingColorSpace::LinearRec709,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .unwrap();
        let source = raster.frame().rgba_f32();
        let origin = raster.sampled_origin();
        assert!(
            source.data.iter().enumerate().any(|(index, pixel)| {
                let x = i64::from(origin[0]) + (index % source.width as usize) as i64;
                let y = i64::from(origin[1]) + (index / source.width as usize) as i64;
                pixel[3] > 0.0
                    && (x < 0
                        || y < 0
                        || x >= i64::from(canvas.width)
                        || y >= i64::from(canvas.height))
            }),
            "cropping to the canvas would discard glyphs that a later Clip transform can reveal"
        );
    }

    #[test]
    fn fractional_title_crop_retains_executed_density_and_owner_par_in_cache() {
        let mut rasterizer = BasicTitleRasterizer::new();
        let title = evaluated("Fractional crop");
        let author = Resolution::FHD;
        let sampled = Resolution { width: 640, height: 361 };
        let par_a = mondrian_core::SampleAspectRatio::new(2, 1).unwrap();
        let par_b = mondrian_core::SampleAspectRatio::new(4, 3).unwrap();
        let first = rasterizer
            .rasterize(
                &title,
                author,
                0.20,
                sampled,
                WorkingColorSpace::LinearRec709,
                par_a,
            )
            .unwrap();
        let second = rasterizer
            .rasterize(
                &title,
                author,
                0.20,
                sampled,
                WorkingColorSpace::LinearRec709,
                par_b,
            )
            .unwrap();
        let again = rasterizer
            .rasterize(
                &title,
                author,
                0.20,
                sampled,
                WorkingColorSpace::LinearRec709,
                par_a,
            )
            .unwrap();
        // The executed f32 rate is 1/3, while the cropped extent covers only glyphs.
        let expected = mondrian_core::ImageSampling::new(
            par_a,
            [mondrian_core::Rational::new(11184811, 33554432); 2],
        )
        .unwrap();
        assert_eq!(first.frame.rgba_f32().sampling, expected);
        assert_eq!(
            second.frame.rgba_f32().sampling.sample_aspect_ratio(),
            par_b
        );
        assert_eq!(
            second.frame.rgba_f32().sampling.render_scale(),
            expected.render_scale()
        );
        assert!(first.frame.rgba_f32().width < sampled.width);
        assert!(first.frame.rgba_f32().height < sampled.height);
        assert_eq!(first.sampled_source_to_author()[0], 1.0 / (1.0_f32 / 3.0));
        assert_eq!(first.frame.rgba_f32().data, second.frame.rgba_f32().data);
        assert_ne!(first.identity(), second.identity());
        assert!(!first.diagnostics().cache_hit);
        assert!(!second.diagnostics().cache_hit);
        assert!(again.diagnostics().cache_hit);
        assert_eq!(again.identity(), first.identity());
        assert_eq!(again.sampled_origin(), first.sampled_origin());
        assert_eq!(again.frame.rgba_f32().sampling, expected);
        assert_ne!(
            basic_title_raster_request_identity(
                &title,
                author,
                0.20,
                sampled,
                WorkingColorSpace::LinearRec709,
                par_a
            ),
            basic_title_raster_request_identity(
                &title,
                author,
                0.20,
                sampled,
                WorkingColorSpace::LinearRec709,
                par_b
            ),
        );
    }

    #[test]
    fn same_title_reuses_bounded_session_raster() {
        let mut rasterizer = BasicTitleRasterizer::new();
        let title = evaluated("Cached");
        let first = rasterizer
            .rasterize(
                &title,
                Resolution::FHD,
                0.20,
                Resolution::HD,
                WorkingColorSpace::LinearRec709,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .expect("first");
        let second = rasterizer
            .rasterize(
                &title,
                Resolution::FHD,
                0.20,
                Resolution::HD,
                WorkingColorSpace::LinearRec709,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .expect("second");

        assert_eq!(first.identity, second.identity);
        assert!(!first.diagnostics.cache_hit);
        assert!(second.diagnostics.cache_hit);
    }

    #[test]
    fn prepared_font_set_deduplicates_bytes_and_rasterizes_without_system_catalog() {
        let title = evaluated("Frozen face");
        let query = BasicTitleFontQuery::from_title(&title);
        let prepared =
            PreparedBasicTitleFontSet::prepare([query.clone(), query], 128 * 1024 * 1024)
                .expect("freeze selected face");
        assert_eq!(prepared.binding_count(), 1);
        assert_eq!(prepared.face_count(), 1);
        assert_eq!(prepared.source_count(), 1);
        assert!(prepared.retained_bytes() > 0);

        let mut rasterizer =
            BasicTitleRasterizer::with_prepared_font_set(4, 16 * 1024 * 1024, &prepared)
                .expect("construct frozen-source rasterizer");
        let frame = rasterizer
            .rasterize(
                &title,
                Resolution::FHD,
                0.20,
                Resolution::HD,
                WorkingColorSpace::LinearRec709,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .expect("rasterize from frozen face bytes");
        assert_eq!(
            frame.diagnostics().face_fingerprint,
            prepared.faces.values().next().expect("frozen face").fingerprint()
        );
    }

    #[test]
    fn prepared_font_set_rejects_face_bytes_beyond_grant() {
        let query = BasicTitleFontQuery::from_title(&evaluated("Budget"));
        let error = PreparedBasicTitleFontSet::prepare([query], 0)
            .expect_err("font bytes must be admitted before offline execution");
        assert!(matches!(
            error,
            BasicTitleRasterError::PreparedFontByteBudgetExceeded { limit: 0, .. }
        ));
    }

    #[test]
    fn consumer_admission_preserves_typed_refusal_cropped_pixels_and_shared_cache() {
        #[derive(Debug)]
        enum SourceError {
            Raster(BasicTitleRasterError),
            Canceled,
        }
        impl From<BasicTitleRasterError> for SourceError {
            fn from(error: BasicTitleRasterError) -> Self {
                Self::Raster(error)
            }
        }
        let mut title = evaluated("Admission");
        title.font_size = 37.0;
        let author = Resolution { width: 517, height: 283 };
        let sampled = Resolution { width: 259, height: 142 };
        let margin = 0.2;
        let space = WorkingColorSpace::LinearRec709;
        let par = mondrian_core::SampleAspectRatio::SQUARE;
        let expected = BasicTitleRasterizer::new()
            .rasterize(&title, author, margin, sampled, space, par)
            .unwrap();
        for warm in [false, true] {
            let mut rasterizer = BasicTitleRasterizer::new();
            let cached = warm.then(|| {
                rasterizer.rasterize(&title, author, margin, sampled, space, par).unwrap()
            });
            let previous_cache_bytes = rasterizer.cache_bytes;
            let mut requested = Vec::new();
            let error = rasterizer
                .rasterize_with_admission(&title, author, margin, sampled, space, par, |bytes| {
                    requested.push(bytes);
                    Err(SourceError::Canceled)
                })
                .unwrap_err();
            match error {
                SourceError::Canceled => {}
                SourceError::Raster(error) => panic!("unexpected producer failure: {error}"),
            }
            assert_eq!(requested, [expected.retained_bytes()]);
            assert_eq!(
                rasterizer.cache_bytes, previous_cache_bytes,
                "refusal must not publish new raster pixels"
            );
            let actual = rasterizer
                .rasterize_with_admission(&title, author, margin, sampled, space, par, |bytes| {
                    assert_eq!(bytes, expected.retained_bytes());
                    Ok::<(), SourceError>(())
                })
                .unwrap();
            assert_eq!(actual.frame(), expected.frame());
            assert_eq!(
                actual.sampled_source_to_author(),
                expected.sampled_source_to_author()
            );
            assert_eq!(actual.identity(), expected.identity());
            if let Some(cached) = cached {
                assert!(
                    actual.frame().shares_storage_with(cached.frame()),
                    "a cache hit lends the original immutable pixels"
                );
            }
        }
    }

    #[test]
    fn aggregate_budget_includes_swash_glyph_residency() {
        let mut rasterizer = BasicTitleRasterizer::with_cache_budget(1, 1);
        rasterizer
            .rasterize(
                &evaluated("Bounded glyph cache"),
                Resolution::FHD,
                0.20,
                Resolution::HD,
                WorkingColorSpace::LinearRec709,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .expect("raster");

        assert!(rasterizer.retained_cache_bytes() <= rasterizer.cache_byte_budget());
        assert!(rasterizer.cache.is_empty());
        assert!(rasterizer.swash_cache.image_cache.is_empty());
        assert!(rasterizer.swash_cache.outline_command_cache.is_empty());
    }

    #[test]
    fn named_missing_font_fails_closed() {
        let mut title = evaluated("Missing");
        title.font_family = "Mondrian Font That Does Not Exist 9F0E".to_owned();
        let error = BasicTitleRasterizer::new()
            .rasterize(
                &title,
                Resolution::FHD,
                0.20,
                Resolution::FHD,
                WorkingColorSpace::LinearRec709,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .expect_err("missing font must fail");

        assert!(matches!(
            error,
            BasicTitleRasterError::MissingFontFamily { .. }
        ));
    }

    #[test]
    fn generation_session_binds_one_exact_face_per_font_query() {
        let mut bindings = HashMap::new();
        let query = BasicTitleFontQuery {
            family: "Mondrian Test Sans".to_owned(),
            weight: 400,
            style: BasicTitleFontStyle::Normal,
        };
        let original = [0x11; 32];

        bind_face_fingerprint(
            &mut bindings,
            query.clone(),
            "MondrianTest-Regular",
            original,
        )
        .expect("first observation binds the face");
        bind_face_fingerprint(
            &mut bindings,
            query.clone(),
            "MondrianTest-Regular",
            original,
        )
        .expect("the bound face remains valid");

        let error = bind_face_fingerprint(&mut bindings, query, "MondrianTest-Regular", [0x22; 32])
            .expect_err("a font dependency cannot drift inside one generation session");
        assert!(matches!(
            error,
            BasicTitleRasterError::FontDependencyChanged {
                expected,
                actual,
                ..
            } if expected == original && actual == [0x22; 32]
        ));
    }

    #[test]
    fn title_safe_margin_is_part_of_layout_identity_and_fails_closed_when_invalid() {
        let title = evaluated("Safe");
        let narrow = basic_title_raster_request_identity(
            &title,
            Resolution::FHD,
            0.10,
            Resolution::HD,
            WorkingColorSpace::LinearRec709,
            mondrian_core::SampleAspectRatio::SQUARE,
        );
        let wide = basic_title_raster_request_identity(
            &title,
            Resolution::FHD,
            0.20,
            Resolution::HD,
            WorkingColorSpace::LinearRec709,
            mondrian_core::SampleAspectRatio::SQUARE,
        );
        assert_ne!(narrow, wide);

        let error = BasicTitleRasterizer::new()
            .rasterize(
                &title,
                Resolution::FHD,
                f32::NAN,
                Resolution::HD,
                WorkingColorSpace::LinearRec709,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .expect_err("invalid safe area must fail");
        assert!(matches!(
            error,
            BasicTitleRasterError::InvalidTitleSafeMargin { .. }
        ));
    }

    #[test]
    fn title_raster_request_identity_covers_every_rendering_input() {
        let title = evaluated("Identity");
        let base = basic_title_raster_request_identity(
            &title,
            Resolution::FHD,
            0.20,
            Resolution::HD,
            WorkingColorSpace::LinearRec709,
            mondrian_core::SampleAspectRatio::SQUARE,
        );
        let mut variants = Vec::new();

        let mut changed = title.clone();
        changed.text.push('!');
        variants.push(("text", changed));
        let mut changed = title.clone();
        changed.font_family.push_str(" Alternate");
        variants.push(("font_family", changed));
        let mut changed = title.clone();
        changed.font_weight = changed.font_weight.saturating_add(1);
        variants.push(("font_weight", changed));
        let mut changed = title.clone();
        changed.font_style = BasicTitleFontStyle::Italic;
        variants.push(("font_style", changed));
        let mut changed = title.clone();
        changed.font_size += 1.0;
        variants.push(("font_size", changed));
        let mut changed = title.clone();
        changed.fill.r = if changed.fill.r.to_bits() == 0.25f32.to_bits() {
            0.5
        } else {
            0.25
        };
        variants.push(("fill", changed));
        let mut changed = title.clone();
        changed.tracking_em += 0.01;
        variants.push(("tracking", changed));
        let mut changed = title.clone();
        changed.line_height += 0.1;
        variants.push(("line_height", changed));
        let mut changed = title.clone();
        changed.horizontal_align = BasicTitleHorizontalAlign::Left;
        variants.push(("horizontal_align", changed));
        let mut changed = title.clone();
        changed.vertical_align = BasicTitleVerticalAlign::Top;
        variants.push(("vertical_align", changed));

        for (field, changed) in variants {
            assert_ne!(
                base,
                basic_title_raster_request_identity(
                    &changed,
                    Resolution::FHD,
                    0.20,
                    Resolution::HD,
                    WorkingColorSpace::LinearRec709,
                    mondrian_core::SampleAspectRatio::SQUARE
                ),
                "{field} must participate in Basic Title request identity"
            );
        }

        assert_ne!(
            base,
            basic_title_raster_request_identity(
                &title,
                Resolution { width: 1919, height: 1080 },
                0.20,
                Resolution::HD,
                WorkingColorSpace::LinearRec709,
                mondrian_core::SampleAspectRatio::SQUARE
            ),
            "author extent must participate in Basic Title request identity"
        );
        assert_ne!(
            base,
            basic_title_raster_request_identity(
                &title,
                Resolution::FHD,
                0.21,
                Resolution::HD,
                WorkingColorSpace::LinearRec709,
                mondrian_core::SampleAspectRatio::SQUARE
            ),
            "title-safe margin must participate in Basic Title request identity"
        );
        assert_ne!(
            base,
            basic_title_raster_request_identity(
                &title,
                Resolution::FHD,
                0.20,
                Resolution { width: 1279, height: 720 },
                WorkingColorSpace::LinearRec709,
                mondrian_core::SampleAspectRatio::SQUARE
            ),
            "sampled extent must participate in Basic Title request identity"
        );
        assert_ne!(
            base,
            basic_title_raster_request_identity(
                &title,
                Resolution::FHD,
                0.20,
                Resolution::HD,
                WorkingColorSpace::LinearRec2020,
                mondrian_core::SampleAspectRatio::SQUARE
            ),
            "working color space must participate in Basic Title request identity"
        );
    }

    #[test]
    fn title_raster_identity_binds_font_and_uses_all_strong_identity_bytes() {
        let request = basic_title_raster_request_identity(
            &evaluated("Font Identity"),
            Resolution::FHD,
            0.20,
            Resolution::HD,
            WorkingColorSpace::LinearRec709,
            mondrian_core::SampleAspectRatio::SQUARE,
        );
        assert_eq!(
            title_raster_identity(request, [0x11; 32]),
            title_raster_identity(request, [0x11; 32])
        );
        assert_ne!(
            title_raster_identity(request, [0x11; 32]),
            title_raster_identity(request, [0x22; 32]),
            "resolved font bytes and face index must participate in frame identity"
        );

        let mut first = [0x44; 32];
        let mut second = first;
        first[31] = 0x55;
        second[31] = 0xaa;
        assert_eq!(&first[..8], &second[..8]);
        let first = BasicTitleRasterIdentity(first);
        let second = BasicTitleRasterIdentity(second);
        let mut cache = HashMap::new();
        cache.insert(first, "first");
        cache.insert(second, "second");
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(&first), Some(&"first"));
        assert_eq!(cache.get(&second), Some(&"second"));
    }

    #[test]
    fn sampled_title_transform_preserves_author_position() {
        let projected = project_basic_title_transform(
            [1.0, 0.0, 20.0, 0.0, 1.0, 10.0],
            [2.0, 0.0, 100.0, 0.0, 2.0, 50.0],
            Resolution::FHD,
            Resolution::HD,
        )
        .expect("projection");

        assert_eq!(projected, [4.0 / 3.0, 0.0, 80.0, 0.0, 4.0 / 3.0, 40.0]);
    }
}
