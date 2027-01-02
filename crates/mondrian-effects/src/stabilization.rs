//! Global camera analysis and exact-time stabilization paths.

mod camera;
mod framing;
mod reprojection;
use reprojection::ResidualGrid;
pub use reprojection::StabilizationReprojection;
mod scan;
use crate::tracking::bounds;
use crate::tracking::rolling::ScanDirection;
pub use crate::tracking::StabilizationMethod;
use camera::Pose;
use mondrian_core::Rational;
use mondrian_core::{mask_data::MaskTrackingSettings, SourceSampleTarget, TimelineTime};
use serde::{Deserialize, Serialize};

use crate::tracking::{track_stabilization_pair, TrackingError, TrackingFrame, TrackingQuality};
use crate::EffectNode;

/// Evidence for the connection between a decoded frame and its predecessor.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StabilizationLink {
    /// The first analyzed image anchors a path.
    FirstFrame,
    /// The host supplied a shot boundary at this exact author time.
    ShotBoundary,
    /// The consecutive analysis images were exactly equal.
    IdenticalFrame,
    /// A global transform was measured with these quality metrics.
    Measured(TrackingQuality),
    /// There were too few textured, repeatable features to connect the images.
    InsufficientTexture,
    /// Matching or fitting could not establish an admissible common motion.
    UnreliableMotion,
}

impl StabilizationLink {
    pub(crate) fn starts_segment(self) -> bool {
        matches!(
            self,
            Self::FirstFrame
                | Self::ShotBoundary
                | Self::InsufficientTexture
                | Self::UnreliableMotion
        )
    }
}

/// One camera position relative to its segment's reference image.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StabilizationSample {
    /// Exact visual Clip author time of the decoded frame.
    pub time: TimelineTime,
    pose: Pose,
    residual: ResidualGrid,
    /// Evidence at this timestamp, including explicit analysis breaks.
    pub link: StabilizationLink,
}

/// Failure to construct or evaluate a stabilization path.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum StabilizationError {
    /// Analysis was interrupted by its owner.
    #[error("stabilization analysis was canceled")]
    Canceled,
    /// Frames and coverage must describe an increasing half-open author-time range.
    #[error("stabilization times must increase within a nonempty analysis range")]
    InvalidTimeRange,
    /// Time is outside the range analyzed by the host.
    #[error("stabilization was not analyzed at the requested author time")]
    OutsideAnalysis,
    /// Authored smoothing or framing values are invalid.
    #[error("invalid stabilization smoothing or framing control")]
    InvalidControls,
    /// Captured observations violated their segment or quality invariants.
    #[error("invalid stabilization analysis observations")]
    InvalidAnalysis,
    /// The persisted analyzer revision is unsupported.
    #[error("unsupported stabilization analysis revision {0}")]
    UnsupportedAnalysisRevision(u32),
    /// The stored analysis no longer describes this media source or time mapping.
    #[error("stabilization analysis source or sample mapping changed")]
    StaleSource,
    /// An input or tracking invariant failed.
    #[error(transparent)]
    Tracking(#[from] TrackingError),
}

/// Streams decoded time-ordered frames while retaining only one analysis image.
#[derive(Debug)]
pub struct StabilizationAnalyzer {
    method: StabilizationMethod,
    tracking: MaskTrackingSettings,
    previous_frame: Option<TrackingFrame>,
    samples: Vec<StabilizationSample>,
}

impl StabilizationAnalyzer {
    /// Start an empty session with the shared bounded feature-matching settings.
    pub fn new(tracking: MaskTrackingSettings) -> Result<Self, StabilizationError> {
        Self::with_method(tracking, StabilizationMethod::Translation)
    }

    /// Select the global model before capturing any observations.
    pub fn with_method(
        tracking: MaskTrackingSettings,
        method: StabilizationMethod,
    ) -> Result<Self, StabilizationError> {
        tracking
            .validate()
            .map_err(|error| TrackingError::InvalidSettings(error.to_string()))?;
        Ok(Self {
            tracking,
            method,
            previous_frame: None,
            samples: Vec::new(),
        })
    }

    /// Analyze one decoded image. `shot_boundary` prevents correspondence across a known edit.
    pub fn push_frame(
        &mut self,
        time: TimelineTime,
        frame: TrackingFrame,
        shot_boundary: bool,
        mut canceled: impl FnMut() -> bool,
    ) -> Result<StabilizationSample, StabilizationError> {
        if canceled() {
            return Err(StabilizationError::Canceled);
        }
        if self.samples.last().is_some_and(|sample| time <= sample.time) {
            return Err(StabilizationError::InvalidTimeRange);
        }
        if self
            .previous_frame
            .as_ref()
            .is_some_and(|p| [p.width(), p.height()] != [frame.width(), frame.height()])
        {
            return Err(TrackingError::FrameExtentMismatch.into());
        }
        let mut pose = Pose::IDENTITY;
        let mut residual = ResidualGrid::default();
        let link = match (&self.previous_frame, self.samples.last()) {
            (Some(previous), Some(sample)) if !shot_boundary => {
                if previous == &frame {
                    pose = sample.pose;
                    StabilizationLink::IdenticalFrame
                } else {
                    match track_stabilization_pair(
                        previous,
                        &frame,
                        self.method,
                        self.tracking,
                        canceled,
                    ) {
                        Ok((observation, inliers)) => {
                            let aspect = f64::from(frame.width()) / f64::from(frame.height());
                            if let Some(next) = sample.pose.advance(
                                observation.transform.matrix(),
                                self.method,
                                aspect,
                            ) {
                                pose = next;
                                residual = ResidualGrid::measure(
                                    &inliers,
                                    observation.transform.matrix(),
                                    [frame.width(), frame.height()],
                                    observation.quality,
                                );
                                StabilizationLink::Measured(observation.quality)
                            } else {
                                StabilizationLink::UnreliableMotion
                            }
                        }
                        Err(TrackingError::InsufficientTexture) => {
                            StabilizationLink::InsufficientTexture
                        }
                        Err(
                            TrackingError::InsufficientMatches
                            | TrackingError::LowConfidence
                            | TrackingError::DegenerateTransform,
                        ) => StabilizationLink::UnreliableMotion,
                        Err(TrackingError::Canceled) => return Err(StabilizationError::Canceled),
                        Err(error) => return Err(error.into()),
                    }
                }
            }
            (Some(_), _) => StabilizationLink::ShotBoundary,
            (None, _) => StabilizationLink::FirstFrame,
        };
        let sample = StabilizationSample { time, pose, link, residual };
        self.samples.push(sample);
        self.previous_frame = Some(frame);
        Ok(sample)
    }

    /// Freeze the observations through an exclusive host-provided coverage endpoint.
    pub fn finish(self, end: TimelineTime) -> Result<StabilizationAnalysis, StabilizationError> {
        let last = self.previous_frame.ok_or(StabilizationError::InvalidTimeRange)?;
        StabilizationAnalysis::from_samples(
            self.method,
            [last.width(), last.height()],
            self.samples.into_boxed_slice(),
            end,
        )
    }
}

/// Immutable camera observations, independent of the user's smoothing and framing settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "StabilizationAnalysisWire")]
pub struct StabilizationAnalysis {
    method: StabilizationMethod,
    raster: [u32; 2],
    samples: Box<[StabilizationSample]>,
    end: TimelineTime,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StabilizationAnalysisWire {
    method: StabilizationMethod,
    raster: [u32; 2],
    #[serde(deserialize_with = "bounds::frames")]
    samples: Box<[StabilizationSample]>,
    end: TimelineTime,
}

impl TryFrom<StabilizationAnalysisWire> for StabilizationAnalysis {
    type Error = StabilizationError;

    fn try_from(wire: StabilizationAnalysisWire) -> Result<Self, Self::Error> {
        Self::from_samples(wire.method, wire.raster, wire.samples, wire.end)
    }
}

/// Original media evidence shared by motion analysis jobs.
pub use crate::tracking::AnalysisSource as StabilizationSource;

const ANALYSIS_REVISION: u32 = 4;
const EFFECT_RECORD_KEY: &str = "stabilization_analysis";

/// A serializable analysis tied to the exact decoded sources of the observations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "StabilizationRecordWire")]
pub struct StabilizationRecord {
    input_identity: [u8; 32],
    rate: Rational,
    algorithm_revision: u32,
    source: StabilizationSource,
    settings: MaskTrackingSettings,
    targets: Box<[SourceSampleTarget]>,
    analysis: StabilizationAnalysis,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StabilizationRecordWire {
    input_identity: [u8; 32],
    rate: Rational,
    algorithm_revision: u32,
    source: StabilizationSource,
    settings: MaskTrackingSettings,
    #[serde(deserialize_with = "bounds::frames")]
    targets: Box<[SourceSampleTarget]>,
    analysis: StabilizationAnalysis,
}

impl TryFrom<StabilizationRecordWire> for StabilizationRecord {
    type Error = StabilizationError;

    fn try_from(wire: StabilizationRecordWire) -> Result<Self, Self::Error> {
        if wire.algorithm_revision != ANALYSIS_REVISION {
            return Err(StabilizationError::UnsupportedAnalysisRevision(
                wire.algorithm_revision,
            ));
        }
        Self::new(
            wire.source,
            wire.input_identity,
            wire.rate,
            wire.settings,
            wire.targets,
            wire.analysis,
        )
    }
}

impl StabilizationRecord {
    /// Whether this effect carries a saved record. Decoding verifies its validity.
    pub fn has_saved_analysis(effect: &EffectNode) -> bool {
        let Some(saved) = effect.params.get(EFFECT_RECORD_KEY) else {
            return false;
        };
        saved["algorithm_revision"] == ANALYSIS_REVISION
            && StabilizationMethod::from_effect(effect).is_ok_and(|method| {
                serde_json::from_value::<StabilizationMethod>(saved["analysis"]["method"].clone())
                    .is_ok_and(|saved| saved == method)
            })
    }

    /// Read and validate the analysis published in an effect's authoring data.
    pub fn from_effect(effect: &EffectNode) -> Result<Option<Self>, serde_json::Error> {
        let record = effect
            .params
            .get(EFFECT_RECORD_KEY)
            .cloned()
            .map(serde_json::from_value::<Self>)
            .transpose()?;
        Ok(record.filter(|record| {
            StabilizationMethod::from_effect(effect).is_ok_and(|method| method == record.method())
        }))
    }

    /// Publish an analysis through the effect's persistent authoring data.
    pub fn store_in_effect(&self, effect: &mut EffectNode) -> Result<(), serde_json::Error> {
        let value = serde_json::to_value(self)?;
        if let Some(params) = effect.params.as_object_mut() {
            params.insert(EFFECT_RECORD_KEY.to_owned(), value);
        } else {
            effect.params = serde_json::json!({ (EFFECT_RECORD_KEY): value });
        }
        Ok(())
    }

    /// Media identity that the host must verify before executing this analysis.
    pub const fn source(&self) -> StabilizationSource {
        self.source
    }

    /// Model that produced the measured camera trajectory.
    pub const fn method(&self) -> StabilizationMethod {
        self.analysis.method
    }

    /// Host-resolved decode, alpha and working-color decisions.
    pub const fn input_identity(&self) -> [u8; 32] {
        self.input_identity
    }
    /// Clock used to sample the analyzed clip.
    pub const fn rate(&self) -> Rational {
        self.rate
    }

    /// The exact tracker settings frozen with the observations.
    pub const fn settings(&self) -> MaskTrackingSettings {
        self.settings
    }

    pub(crate) const fn analysis(&self) -> &StabilizationAnalysis {
        &self.analysis
    }

    /// Bind one explicit source request to each exact analysis time.
    pub fn new(
        source: StabilizationSource,
        input_identity: [u8; 32],
        rate: Rational,
        settings: MaskTrackingSettings,
        targets: Box<[SourceSampleTarget]>,
        analysis: StabilizationAnalysis,
    ) -> Result<Self, StabilizationError> {
        if !source.media.authorizes_reuse() {
            return Err(StabilizationError::StaleSource);
        }
        settings
            .validate()
            .map_err(|error| TrackingError::InvalidSettings(error.to_string()))?;
        if rate.num <= 0
            || rate.den <= 0
            || analysis.raster.into_iter().any(|n| n > settings.analysis_max_dimension)
            || targets.len() != analysis.samples.len()
            || analysis.samples.iter().any(|sample| {
                matches!(sample.link, StabilizationLink::Measured(quality)
                if quality.matched_features > settings.max_features
                    || quality.inlier_ratio + f32::EPSILON < settings.minimum_inlier_ratio)
            })
        {
            return Err(StabilizationError::InvalidAnalysis);
        }
        Ok(Self {
            input_identity,
            rate,
            algorithm_revision: ANALYSIS_REVISION,
            source,
            settings,
            targets,
            analysis,
        })
    }

    /// Admit observations only if media, analysis settings and exact sample mapping agree.
    pub fn analysis_for_source(
        &self,
        source: StabilizationSource,
        settings: MaskTrackingSettings,
        mut resolve: impl FnMut(TimelineTime) -> Option<SourceSampleTarget>,
    ) -> Result<&StabilizationAnalysis, StabilizationError> {
        if source != self.source
            || settings != self.settings
            || self
                .analysis
                .samples
                .iter()
                .zip(&self.targets)
                .any(|(sample, &target)| resolve(sample.time) != Some(target))
        {
            return Err(StabilizationError::StaleSource);
        }
        Ok(&self.analysis)
    }
}

/// Target camera motion inside a connected segment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StabilizationMotion {
    /// Fit a local straight path in time inside this radius, in seconds.
    Smooth { radius_seconds: f64 },
    /// Stabilize to the first camera position in each segment.
    Lock,
}

/// How the corrected frame is placed within the complete raster.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StabilizationFraming {
    /// Retain the full output extent and leave uncovered areas transparent.
    ExposeEdges,
    /// Apply a constant zoom per connected segment, limited to this scale.
    AutoZoom {
        /// Maximum automatic magnification. Additional scale follows independently.
        max_scale: f64,
        /// Fraction of the width and height outside the centered action
        /// rectangle, half on each side, from 0 to 1.
        action_safe_margin: f64,
        /// Fraction of the permitted field-of-view loss available for
        /// smoothing. A locked shot keeps full correction at the zoom limit.
        crop_balance: f64,
    },
}

/// User decisions that can be changed without touching decoded motion evidence.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StabilizationReplay {
    /// Desired motion in each connected shot.
    pub motion: StabilizationMotion,
    /// Exposure bounds and crop budget.
    pub framing: StabilizationFraming,
    /// Manual magnification applied after automatic framing.
    pub additional_scale: f64,
    /// Preserve the original isotropic lens zoom.
    pub preserve_scale: bool,
    /// Sensor readout duration as a fraction of the local source sample period.
    /// Zero disables scan correction, including its crop allowance.
    pub readout: f64,
    /// Sensor scan in source image coordinates, independent of Clip retiming.
    pub direction: ScanDirection,
}

impl StabilizationRecord {
    /// Rebuild a replay in source time, preserving holds and reverse retiming.
    pub fn prepare_replay(
        &self,
        replay: StabilizationReplay,
        canceled: impl FnMut() -> bool,
    ) -> Result<StabilizationPath, StabilizationError> {
        self.analysis.prepare_replay(replay, Some(&self.targets), canceled)
    }
}

/// One extent-independent inverse mapping to the source raster.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StabilizedView {
    /// Normalized displacement at the center of the complete frame.
    pub source_offset: [f64; 2],
    /// Magnification about the output center. Zero produces transparent output.
    pub zoom: f64,
    linear: [f64; 4],
    perspective: [f64; 2],
    scan: scan::Exposure,
}

/// A graph invocation retains its analyzed source for admission and identity.
#[derive(Debug, Clone, PartialEq)]
pub struct StabilizationWarp {
    sampling: StabilizationSampling,
    source: Option<StabilizationSource>,
    pub(crate) reprojection: Option<std::sync::Arc<StabilizationReprojection>>,
}

/// Coefficients shared by both samplers after graph admission. Device plans
/// never need to carry the analysis provenance through each dispatch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StabilizationSampling {
    matrix: [f32; 9],
    scan: [f32; 7],
}

impl StabilizationWarp {
    /// Convert a stabilized view to the precision used on both execution backends.
    pub fn new(view: StabilizedView) -> Result<Self, StabilizationError> {
        if view.zoom == 0.0 {
            return Ok(Self {
                sampling: StabilizationSampling { matrix: [0.; 9], scan: [0.; 7] },
                source: None,
                reprojection: None,
            });
        }
        let [a, b, c, d] = view.linear.map(|v| v / view.zoom);
        let [p, q] = view.perspective.map(|v| v / view.zoom);
        let [x, y] = view.source_offset;
        let matrix = [a, b, x, c, d, y, p, q, 1.].map(|v| v as f32);
        if !(view.zoom > 0. && view.zoom.is_finite()) || !matrix.iter().all(|v| v.is_finite()) {
            return Err(StabilizationError::InvalidControls);
        }
        Ok(Self {
            sampling: StabilizationSampling { matrix, scan: view.scan.controls() },
            source: None,
            reprojection: None,
        })
    }

    pub(crate) fn with_source(mut self, source: StabilizationSource) -> Self {
        self.source = Some(source);
        self
    }

    pub(crate) const fn source(&self) -> Option<StabilizationSource> {
        self.source
    }

    /// The executable inverse transform, independent of the originating asset.
    pub const fn sampling(&self) -> StabilizationSampling {
        self.sampling
    }

    /// Whether this invocation leaves the image unchanged.
    pub fn is_identity(&self) -> bool {
        self.reprojection.is_none() && self.sampling.is_identity()
    }
}

impl StabilizationSampling {
    /// Whether every output center samples the corresponding source texel.
    pub fn is_identity(self) -> bool {
        self.scan[6] == 0. && self.matrix == [1., 0., 0., 0., 1., 0., 0., 0., 1.]
    }

    /// Centered, normalized, row-major inverse sample matrix.
    pub const fn gpu_controls(self) -> [f32; 9] {
        self.matrix
    }

    /// Center displacement, row-major velocity gradient, and scan axis
    /// (0 disabled, 1 horizontal, 2 vertical). Sign is included in velocity.
    pub const fn scan_controls(self) -> [f32; 7] {
        self.scan
    }
}

/// Warp a straight RGBA Float32 frame, filtering color and alpha together.
pub fn stabilize_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    warp: StabilizationWarp,
) -> bool {
    apply_stabilization_f32_controlled(pixels, width, height, warp, &mut || {
        Ok::<_, std::convert::Infallible>(())
    })
    .unwrap_or(false)
}

pub(crate) fn apply_stabilization_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    warp: StabilizationWarp,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    if width == 0 || height == 0 || width.checked_mul(height) != Some(pixels.len()) {
        return Ok(false);
    }
    let warp = warp.sampling();
    if warp.is_identity() {
        return Ok(true);
    }
    checkpoint()?;
    if warp.matrix[8] == 0.0 {
        for row in pixels.chunks_exact_mut(width) {
            checkpoint()?;
            row.fill([0.0; 4]);
        }
        return Ok(true);
    }
    let mut source = pixels.to_vec();
    crate::straight_alpha::premultiply_rgba_controlled(&mut source, checkpoint)?;
    let size = [width as f32, height as f32];
    let [a, b, tx, c, d, ty, p, q, _] = warp.matrix;
    for (row, output) in pixels.chunks_exact_mut(width).enumerate() {
        checkpoint()?;
        let v = (row as f32 + 0.5) / size[1] - 0.5;
        for (col, pixel) in output.iter_mut().enumerate() {
            let u = (col as f32 + 0.5) / size[0] - 0.5;
            let w = p * u + q * v + 1.;
            if w <= 1.0e-6 {
                *pixel = [0.; 4];
                continue;
            }
            let Some([x, y]) = scan::observe(
                [(a * u + b * v + tx) / w, (c * u + d * v + ty) / w],
                warp.scan,
            ) else {
                *pixel = [0.; 4];
                continue;
            };
            let (x, y) = (x + 0.5, y + 0.5);
            let bounds = -1.0e-6..=1. + 1.0e-6;
            *pixel = if bounds.contains(&x) && bounds.contains(&y) {
                let x = x * size[0];
                let y = y * size[1];
                crate::coverage::straight_rgba_from_premultiplied(
                    crate::resample::sample_bilinear_clamped(
                        &source,
                        width,
                        height,
                        f64::from(x - 0.5),
                        f64::from(y - 0.5),
                    ),
                )
            } else {
                [0.0; 4]
            };
        }
    }
    Ok(true)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct PreparedSample {
    time: TimelineTime,
    view: StabilizedView,
    pose: Pose,
    residual: ResidualGrid,
    reliable: bool,
    trusted_start: usize,
    starts_segment: bool,
}

/// Frozen inverse maps shared by preview and export for one analysis and control snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct StabilizationPath {
    samples: Box<[PreparedSample]>,
    end: TimelineTime,
    raster: [u32; 2],
}

impl StabilizationAnalysis {
    fn from_samples(
        method: StabilizationMethod,
        raster: [u32; 2],
        samples: Box<[StabilizationSample]>,
        end: TimelineTime,
    ) -> Result<Self, StabilizationError> {
        if samples.last().is_none_or(|sample| end <= sample.time)
            || samples.windows(2).any(|pair| pair[0].time >= pair[1].time)
        {
            return Err(StabilizationError::InvalidTimeRange);
        }
        if !bounds::valid_raster(raster)
            || samples.len() > bounds::MAX_TRACK_FRAMES
            || samples[0].link != StabilizationLink::FirstFrame
        {
            return Err(StabilizationError::InvalidAnalysis);
        }
        for (index, sample) in samples.iter().enumerate() {
            if !sample.residual.valid(sample.link)
                || !sample.pose.valid(method, f64::from(raster[0]) / f64::from(raster[1]))
                || (sample.link.starts_segment() && sample.pose != Pose::IDENTITY)
                || (index > 0 && sample.link == StabilizationLink::FirstFrame)
                || (sample.link == StabilizationLink::IdenticalFrame
                    && sample.pose != samples[index - 1].pose)
            {
                return Err(StabilizationError::InvalidAnalysis);
            }
            if let StabilizationLink::Measured(quality) = sample.link
                && (usize::from(quality.inlier_features) < method.minimum()
                    || quality.inlier_features > quality.matched_features
                    || !(0.0..=1.0).contains(&quality.inlier_ratio)
                    || (quality.inlier_ratio
                        - f32::from(quality.inlier_features) / f32::from(quality.matched_features))
                    .abs()
                        > f32::EPSILON
                    || !(method.minimum_coverage()..=1.0).contains(&quality.feature_coverage)
                    || !quality.rms_error_px.is_finite()
                    || quality.rms_error_px < 0.0)
            {
                return Err(StabilizationError::InvalidAnalysis);
            }
        }
        Ok(Self { method, raster, samples, end })
    }

    /// Global motion model shared by every measured segment.
    pub const fn method(&self) -> StabilizationMethod {
        self.method
    }

    /// Recorded samples in strictly increasing Clip author time.
    pub fn samples(&self) -> &[StabilizationSample] {
        &self.samples
    }

    /// Start and exclusive end of the analyzed visual author-time range.
    pub fn analysis_interval(&self) -> (TimelineTime, TimelineTime) {
        (self.samples[0].time, self.end)
    }

    /// Smooth each segment in physical time and solve a constant zoom over it.
    pub fn prepare_path(
        &self,
        motion: StabilizationMotion,
        framing: StabilizationFraming,
        additional_scale: f64,
        canceled: impl FnMut() -> bool,
    ) -> Result<StabilizationPath, StabilizationError> {
        self.prepare_path_with_scale(motion, framing, additional_scale, false, canceled)
    }

    /// Rebuild replay controls without tracking again. Preserving scale cancels
    /// only the local isotropic lens correction before applying framing zoom.
    pub fn prepare_path_with_scale(
        &self,
        motion: StabilizationMotion,
        framing: StabilizationFraming,
        additional_scale: f64,
        preserve_scale: bool,
        canceled: impl FnMut() -> bool,
    ) -> Result<StabilizationPath, StabilizationError> {
        self.prepare_replay(
            StabilizationReplay {
                motion,
                framing,
                additional_scale,
                preserve_scale,
                readout: 0.,
                direction: ScanDirection::default(),
            },
            None,
            canceled,
        )
    }

    fn prepare_replay(
        &self,
        controls: StabilizationReplay,
        source_samples: Option<&[SourceSampleTarget]>,
        mut canceled: impl FnMut() -> bool,
    ) -> Result<StabilizationPath, StabilizationError> {
        let StabilizationReplay {
            motion,
            framing,
            additional_scale,
            preserve_scale,
            readout,
            direction,
        } = controls;
        if !additional_scale.is_finite()
            || !(0.0..=1.).contains(&readout)
            || additional_scale < 0.0
            || matches!(motion, StabilizationMotion::Smooth { radius_seconds } if !radius_seconds.is_finite() || radius_seconds < 0.0)
        {
            return Err(StabilizationError::InvalidControls);
        }

        let plan = framing::Plan::new(framing, motion, self.method)?;
        let source_times = if readout > 0. {
            let times = source_samples
                .filter(|t| t.len() == self.samples.len())
                .ok_or(StabilizationError::InvalidAnalysis)?;
            Some(times)
        } else {
            None
        };
        let mut samples = Vec::with_capacity(self.samples.len());
        let mut trusted_start = 0;
        let mut targets = if plan.needs_targets() {
            Vec::with_capacity(self.samples.len())
        } else {
            Vec::new()
        };
        let starts = self
            .samples
            .iter()
            .enumerate()
            .filter_map(|(index, sample)| sample.link.starts_segment().then_some(index));
        let ends = starts.clone().skip(1).chain(std::iter::once(self.samples.len()));
        for (start, end) in starts.zip(ends) {
            let segment = &self.samples[start..end];
            targets.clear();
            let aspect = f64::from(self.raster[0]) / f64::from(self.raster[1]);
            for (index, sample) in segment.iter().enumerate() {
                if canceled() {
                    return Err(StabilizationError::Canceled);
                }
                let target = match motion {
                    StabilizationMotion::Lock => Pose::IDENTITY,
                    StabilizationMotion::Smooth { radius_seconds } => {
                        local_line(segment, index, radius_seconds)
                    }
                };
                let mut view = sample
                    .pose
                    .correction(target, aspect, preserve_scale)
                    .ok_or(StabilizationError::InvalidAnalysis)?;
                if let Some(times) = source_times {
                    view.scan = scan::estimate(
                        segment,
                        &times[start..end],
                        index,
                        self.raster,
                        readout,
                        direction,
                    );
                }
                if plan.needs_targets() {
                    targets.push(target);
                }
                let reliable = matches!(sample.link, StabilizationLink::Measured(q) if reprojection::reliable(q));
                if !reliable {
                    trusted_start = samples.len();
                }
                samples.push(PreparedSample {
                    time: sample.time,
                    view,
                    pose: sample.pose,
                    residual: sample.residual,
                    reliable,
                    trusted_start,
                    starts_segment: index == 0,
                });
            }
            let zoom = plan.fit(
                &mut samples[start..end],
                framing::Camera { segment, targets: &targets, aspect, preserve_scale },
                &mut canceled,
            )? * additional_scale;
            if !zoom.is_finite() || zoom < 0.0 || (zoom > 0.0 && !zoom.recip().is_finite()) {
                return Err(StabilizationError::InvalidControls);
            }
            for sample in &mut samples[start..end] {
                sample.view.zoom = zoom;
            }
        }
        Ok(StabilizationPath {
            samples: samples.into_boxed_slice(),
            end: self.end,
            raster: self.raster,
        })
    }
}

impl StabilizationPath {
    pub(crate) fn retained_bytes_estimate(&self) -> usize {
        std::mem::size_of_val(self.samples.as_ref())
    }

    /// Evaluate inside the half-open analyzed interval, with no interpolation across cuts.
    pub fn view_at(&self, time: TimelineTime) -> Result<StabilizedView, StabilizationError> {
        if time < self.samples[0].time || time >= self.end {
            return Err(StabilizationError::OutsideAnalysis);
        }
        let right = self.samples.partition_point(|sample| sample.time <= time);
        let left = self.samples[right - 1];
        let Some(right) = self.samples.get(right).filter(|next| !next.starts_segment) else {
            return Ok(left.view);
        };
        let phase = elapsed_seconds(time, left.time) / elapsed_seconds(right.time, left.time);
        Ok(left.view.interpolate(right.view, phase))
    }
}

fn local_line(samples: &[StabilizationSample], index: usize, radius: f64) -> Pose {
    let center = samples[index];
    if radius == 0.0 {
        return center.pose;
    }
    let start = samples[..index]
        .partition_point(|sample| elapsed_seconds(center.time, sample.time) >= radius);
    let end = index
        + samples[index..]
            .partition_point(|sample| elapsed_seconds(sample.time, center.time) < radius);
    let scale = elapsed_seconds(center.time, samples[start].time)
        .max(elapsed_seconds(samples[end - 1].time, center.time));
    if scale == 0.0 {
        return center.pose;
    }
    let (mut sw, mut sx, mut sxx) = (0.0_f64, 0.0_f64, 0.0_f64);
    let (mut sy, mut sxy) = ([0.0; 8], [0.0; 8]);
    for sample in &samples[start..end] {
        let elapsed = elapsed_seconds(sample.time, center.time);
        let x = elapsed / scale;
        let weight = 1.0 - elapsed.abs() / radius;
        sw += weight;
        sx += weight * x;
        sxx += weight * x * x;
        for axis in 0..8 {
            let delta = sample.pose.0[axis] - center.pose.0[axis];
            sy[axis] += weight * delta;
            sxy[axis] += weight * x * delta;
        }
    }
    let determinant = sw * sxx - sx * sx;
    if determinant <= f64::EPSILON {
        return center.pose;
    }
    Pose(std::array::from_fn(|axis| {
        center.pose.0[axis] + (sxx * sy[axis] - sx * sxy[axis]) / determinant
    }))
}

fn elapsed_seconds(later: TimelineTime, earlier: TimelineTime) -> f64 {
    let n = i128::from(later.numerator()) * i128::from(earlier.denominator())
        - i128::from(earlier.numerator()) * i128::from(later.denominator());
    n as f64 / (later.denominator() as f64 * earlier.denominator() as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{AssetId, MediaFileFingerprint};

    #[test]
    fn authored_stabilizer_reopens_and_builds_a_trimmed_clip_graph_with_source_evidence() {
        use crate::{
            instantiate_effect_node, EffectGraphBuildError, EffectType, PreparedEffectProgram,
        };
        use mondrian_core::{MediaFileChangeStamp, MediaFileObjectIdentity, WorkingColorSpace};

        let mut effect = instantiate_effect_node(EffectType::Stabilizer).unwrap();
        let source = StabilizationSource {
            asset: AssetId::new(),
            video_stream: 2,
            media: MediaFileFingerprint {
                len: Some(201),
                modified_secs: Some(1),
                modified_nanos: Some(2),
                object_identity: Some(MediaFileObjectIdentity::Unix { device: 1, inode: 2 }),
                change_stamp: Some(MediaFileChangeStamp::Unix { seconds: 4, nanoseconds: 0 }),
            },
        };
        let color = WorkingColorSpace::default();
        assert!(matches!(
            PreparedEffectProgram::prepare(std::slice::from_ref(&effect), &[], color),
            Err(EffectGraphBuildError::ResourceUnavailable { .. })
        ));
        let pending = PreparedEffectProgram::prepare_for_auxiliary_preview(
            std::slice::from_ref(&effect),
            &[],
            color,
        )
        .unwrap()
        .evaluate(TimelineTime::ZERO)
        .unwrap();
        assert_eq!(pending.stabilization_sources().count(), 0);
        let clip_in = time(1, 2);
        let sample = time(2, 3);
        let clip_out = time(3, 4);
        let record = StabilizationRecord::new(
            source,
            [11; 32],
            Rational::FPS_30,
            MaskTrackingSettings::default(),
            [clip_in, sample].into_iter().map(SourceSampleTarget::covering).collect(),
            freeze(
                vec![observed(clip_in, 0.0, 0.0), observed(sample, 0.1, -0.1)],
                clip_out,
            ),
        )
        .unwrap();
        record.store_in_effect(&mut effect).unwrap();
        let reopened =
            serde_json::from_slice::<EffectNode>(&serde_json::to_vec(&effect).unwrap()).unwrap();
        let program = PreparedEffectProgram::prepare(&[reopened], &[], color).unwrap();
        let graph = program.evaluate(sample).unwrap();
        assert_eq!(graph.stabilization_sources().collect::<Vec<_>>(), [source]);
        assert!(program.evaluate(clip_out).is_err());

        use mondrian_core::{PropertyHost, PropertyMutation, PropertyValue};
        let update = |effect: &mut EffectNode, key, value| {
            effect
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: EffectType::Stabilizer.property_path(key),
                    value,
                })
                .unwrap();
        };
        update(&mut effect, "preserve_scale", PropertyValue::Bool(true));
        update(&mut effect, "result", PropertyValue::Enum("lock".into()));
        let replay = |effect: &EffectNode| {
            let evaluated =
                PreparedEffectProgram::prepare(std::slice::from_ref(effect), &[], color)
                    .unwrap()
                    .evaluate(sample)
                    .unwrap();
            assert_eq!(
                evaluated.stabilization_sources().collect::<Vec<_>>(),
                [source]
            );
            evaluated.semantic_fingerprint()
        };
        let strict = replay(&effect);
        update(&mut effect, "action_safe_margin", PropertyValue::Float(20.));
        assert_ne!(strict, replay(&effect));
        update(&mut effect, "crop_balance", PropertyValue::Float(0.));
        update(&mut effect, "action_safe_margin", PropertyValue::Float(0.));
        // A lock has no smoothing tradeoff. Undo restores exact pixel identity
        // and all changes above leave the saved observations untouched.
        assert_eq!(strict, replay(&effect));
        update(&mut effect, "readout", PropertyValue::Float(75.));
        let down = replay(&effect);
        assert_ne!(strict, down);
        update(
            &mut effect,
            "scan_direction",
            PropertyValue::Enum("up".into()),
        );
        let up = replay(&effect);
        // Opposite scans need the same crop, but different sampling and
        // different cache identities even when the camera matrix is equal.
        assert_ne!(down, up);
        let saved = serde_json::to_vec(&effect).unwrap();
        let restored = serde_json::from_slice::<EffectNode>(&saved).unwrap();
        assert_eq!(up, replay(&restored));
        update(&mut effect, "readout", PropertyValue::Float(0.));
        assert_eq!(strict, replay(&effect));
        assert_eq!(
            StabilizationRecord::from_effect(&effect).unwrap().as_ref(),
            Some(&record)
        );
        update(
            &mut effect,
            "framing",
            PropertyValue::Enum("temporal_fill".into()),
        );
        let program =
            PreparedEffectProgram::prepare(std::slice::from_ref(&effect), &[], color).unwrap();
        assert_eq!(
            program.input_history_extent().unwrap().past,
            crate::EffectTemporalSpan::Finite(time(1, 2))
        );
        assert!(program.evaluate(clip_in).unwrap().input_history_binding(0).is_none());
        let corrected = program.evaluate(sample).unwrap();
        assert_eq!(corrected.analysis_sources().collect::<Vec<_>>(), [source]);
        assert_eq!(
            corrected.stabilization_sources().collect::<Vec<_>>(),
            [source]
        );
        assert_eq!(
            corrected.primary_temporal_input_extent().unwrap(),
            crate::EffectTemporalInputExtent::CURRENT_FRAME
        );
        let (stage, binding) = corrected.input_history_binding(0).unwrap();
        assert_eq!(binding.offset(), time(-1, 6));
        let prefix = program.input_for_stage(stage).unwrap().evaluate(clip_in).unwrap();
        assert!(prefix.stabilization_sources().next().is_none());
        let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&corrected).unwrap();
        let [crate::EffectGpuStage::Spatial {
            pass: crate::EffectGpuSpatialPass::StabilizationReprojection { grade, slots },
            ..
        }] = pipeline.stages()
        else {
            panic!("missing history pass")
        };
        assert_eq!(slots.as_ref(), [Some(0)]);
        assert_eq!(grade.history_offset(), Some(time(-1, 6)));
        update(&mut effect, "fill_feather", PropertyValue::Float(0.));
        assert_ne!(corrected.semantic_fingerprint(), replay(&effect));
        update(&mut effect, "fill_history", PropertyValue::Float(0.1));
        let short =
            PreparedEffectProgram::prepare(std::slice::from_ref(&effect), &[], color).unwrap();
        assert!(short.evaluate(sample).unwrap().input_history_binding(0).is_none());
        update(
            &mut effect,
            "method",
            PropertyValue::Enum("perspective".into()),
        );
        assert!(!StabilizationRecord::has_saved_analysis(&effect));
        assert!(StabilizationRecord::from_effect(&effect).unwrap().is_none());
        assert!(matches!(
            PreparedEffectProgram::prepare(&[effect], &[], color),
            Err(EffectGraphBuildError::ResourceUnavailable { .. })
        ));
    }

    #[test]
    fn persisted_analysis_rejects_stale_source_samples_and_corrupt_segments() {
        use mondrian_core::{MediaFileChangeStamp, MediaFileObjectIdentity};
        let source = StabilizationSource {
            asset: AssetId::new(),
            video_stream: 1,
            media: MediaFileFingerprint {
                len: Some(514),
                modified_secs: Some(31),
                modified_nanos: Some(3),
                object_identity: Some(MediaFileObjectIdentity::Unix { device: 1, inode: 2 }),
                change_stamp: Some(MediaFileChangeStamp::Unix { seconds: 42, nanoseconds: 0 }),
            },
        };
        let settings = MaskTrackingSettings::default();
        let times = [time(1, 3), time(11, 30)];
        let mapped = |at: TimelineTime| {
            Some(SourceSampleTarget::covering(
                at.checked_add(TimelineTime::ONE).unwrap(),
            ))
        };
        let targets = times.iter().map(|&at| mapped(at).unwrap()).collect();
        let analysis = freeze(
            vec![
                observed(times[0], 0.0, 0.0),
                observed(times[1], 0.03125, -0.125),
            ],
            time(2, 5),
        );
        let record = StabilizationRecord::new(
            source,
            [7; 32],
            Rational::FPS_30,
            settings,
            targets,
            analysis.clone(),
        )
        .unwrap();
        let payload = serde_json::to_value(record).unwrap();
        let reopened: StabilizationRecord = serde_json::from_value(payload.clone()).unwrap();
        assert_eq!(
            reopened.analysis_for_source(source, settings, mapped),
            Ok(&analysis)
        );
        assert_eq!(
            reopened.analysis_for_source(
                StabilizationSource { video_stream: 0, ..source },
                settings,
                mapped
            ),
            Err(StabilizationError::StaleSource)
        );
        assert_eq!(
            reopened.analysis_for_source(source, settings, |at| Some(
                SourceSampleTarget::covering(at)
            )),
            Err(StabilizationError::StaleSource)
        );
        assert_eq!(
            reopened.analysis_for_source(
                source,
                MaskTrackingSettings { search_radius: 12, ..settings },
                mapped
            ),
            Err(StabilizationError::StaleSource)
        );
        let mut invalid = payload.clone();
        invalid["analysis"]["raster"] = serde_json::json!([961, 120]);
        assert!(serde_json::from_value::<StabilizationRecord>(invalid).is_err());
        let mut invalid = payload.clone();
        invalid["rate"]["den"] = serde_json::json!(0);
        assert!(serde_json::from_value::<StabilizationRecord>(invalid).is_err());
        let mut old_revision = payload.clone();
        old_revision["algorithm_revision"] = serde_json::json!(0);
        assert!(serde_json::from_value::<StabilizationRecord>(old_revision).is_err());
        let mut invalid = payload;
        invalid["analysis"]["samples"][1]["time"] = serde_json::to_value(times[0]).unwrap();
        assert!(serde_json::from_value::<StabilizationRecord>(invalid).is_err());
    }

    #[test]
    fn stabilized_graph_uses_real_raster_extent_and_preserves_coverage_in_bilinear_taps() {
        use crate::{
            apply_compiled_effect_graph_rgba_f32, compile_reference_render_graph,
            lower_effect_graph_to_gpu_pipeline, EffectColorDomain, EffectFloatFrameView,
            EffectFrameExtent, EffectGpuSpatialPass, EffectGpuStage, EffectGraphBuilderState,
            EffectRenderOp, EffectValueFormat, EffectWorkingPrecision,
        };
        use mondrian_core::{ColorFrameAlpha, ImageSampling};

        let warp = StabilizationWarp::new(StabilizedView {
            source_offset: [0.125, 0.0],
            zoom: 1.0,
            ..StabilizedView::IDENTITY
        })
        .unwrap();
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::StabilizationWarp { warp: warp.clone() });
        let graph = compile_reference_render_graph(builder.finish()).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        assert!(matches!(pipeline.stages(), [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::StabilizationWarp { warp: lowered }, ..
        }] if *lowered == warp.sampling()));
        let input = [
            [1.5, -0.2, 0.4, 1.0],
            [200.0, 1.0, 0.0, 0.0],
            [0.25, 2.0, 0.5, 1.0],
            [0.0, 0.0, 4.0, 1.0],
        ];
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        let view = EffectFloatFrameView::new(
            EffectFrameExtent::new(4, 1),
            format,
            ImageSampling::UNIT_SQUARE,
            &input,
        );
        let output = apply_compiled_effect_graph_rgba_f32(view, &graph, 0).unwrap();
        assert_eq!(output.pixels()[0], [1.5, -0.2, 0.4, 0.5]);
        assert_eq!(output.pixels()[1], [0.25, 2.0, 0.5, 0.5]);
        assert_eq!(output.pixels()[2], [0.125, 1.0, 2.25, 1.0]);
        assert_eq!(output.pixels()[3], [0.0, 0.0, 4.0, 1.0]);
    }

    fn time(numerator: i64, denominator: i64) -> TimelineTime {
        TimelineTime::new(numerator, denominator).unwrap()
    }

    pub(super) fn observed(time: TimelineTime, tx: f64, ty: f64) -> StabilizationSample {
        StabilizationSample {
            time,
            residual: Default::default(),
            pose: Pose([tx, ty, 0., 0., 0., 0., 0., 0.]),
            link: StabilizationLink::Measured(TrackingQuality {
                matched_features: 45,
                inlier_features: 45,
                inlier_ratio: 1.0,
                rms_error_px: 0.0,
                feature_coverage: 0.8,
            }),
        }
    }

    pub(super) fn freeze(
        mut samples: Vec<StabilizationSample>,
        end: TimelineTime,
    ) -> StabilizationAnalysis {
        samples[0].link = StabilizationLink::FirstFrame;
        // Synthetic smoothing fixtures can start at a nonzero displacement.
        StabilizationAnalysis {
            method: StabilizationMethod::Translation,
            raster: [160, 120],
            samples: samples.into_boxed_slice(),
            end,
        }
    }

    #[test]
    fn local_fit_preserves_irregular_constant_velocity_including_the_endpoints() {
        let times = [0, 3, 4, 8, 9, 11, 16];
        let samples = times
            .iter()
            .map(|&t| observed(time(t, 24), t as f64 * 0.007, t as f64 * -0.002))
            .collect();
        let path = freeze(samples, time(17, 24))
            .prepare_path(
                StabilizationMotion::Smooth { radius_seconds: 1.0 },
                StabilizationFraming::ExposeEdges,
                1.0,
                || false,
            )
            .unwrap();
        for t in [16, 8, 1, 4, 0, 16] {
            let view = path.view_at(time(t, 24)).unwrap();
            assert_eq!(view.source_offset, [0.0; 2]);
            assert_eq!(view.zoom, 1.0);
        }
    }

    #[test]
    fn local_fit_attenuates_alternating_image_jitter_without_removing_camera_drift() {
        let samples = (0..=60)
            .map(|i| {
                let jitter = if i % 2 == 0 { 0.02 } else { -0.02 };
                observed(time(i, 30), i as f64 * 0.002 + jitter, 0.0)
            })
            .collect();
        let analysis = freeze(samples, time(61, 30));
        let path = analysis
            .prepare_path(
                StabilizationMotion::Smooth { radius_seconds: 0.5 },
                StabilizationFraming::ExposeEdges,
                1.0,
                || false,
            )
            .unwrap();
        for (i, sample) in analysis.samples().iter().enumerate().take(46).skip(15) {
            let stabilized = sample.pose.0[0] - path.view_at(sample.time).unwrap().source_offset[0];
            assert!(
                (stabilized - i as f64 * 0.002).abs() < 0.002,
                "frame {i}: {stabilized}"
            );
        }
        let disabled = analysis
            .prepare_path(
                StabilizationMotion::Smooth { radius_seconds: 0.0 },
                StabilizationFraming::ExposeEdges,
                1.0,
                || false,
            )
            .unwrap();
        assert_eq!(
            disabled.view_at(time(30, 30)).unwrap().source_offset,
            [0.0; 2]
        );
    }

    #[test]
    fn locking_breaks_at_the_exact_cut_and_frames_each_segment_without_zoom_pumping() {
        let samples = vec![
            observed(time(0, 1), 0.0, 0.0),
            observed(time(1, 1), 0.10, -0.05),
            StabilizationSample {
                residual: Default::default(),
                time: time(2, 1),
                pose: Pose::IDENTITY,
                link: StabilizationLink::ShotBoundary,
            },
            observed(time(3, 1), -0.04, 0.0),
        ];
        let analysis = freeze(samples, time(4, 1));
        let path = analysis
            .prepare_path(
                StabilizationMotion::Lock,
                StabilizationFraming::AutoZoom {
                    max_scale: 1.5,
                    action_safe_margin: 0.,
                    crop_balance: 0.5,
                },
                1.0,
                || false,
            )
            .unwrap();
        let middle = path.view_at(time(1, 2)).unwrap();
        let before = path.view_at(time(1999, 1000)).unwrap();
        let after = path.view_at(time(2, 1)).unwrap();
        assert_eq!(
            middle,
            StabilizedView {
                source_offset: [0.05, -0.025],
                zoom: 1.25,
                ..StabilizedView::IDENTITY
            }
        );
        assert_eq!(before.source_offset, [0.10, -0.05]);
        assert_eq!(before.zoom, path.view_at(TimelineTime::ZERO).unwrap().zoom);
        assert_eq!(after.source_offset, [0.0; 2]);
        assert!(after.zoom < before.zoom);
        assert!(!before.exposes_edges());
        assert_eq!(
            path.view_at(time(4, 1)),
            Err(StabilizationError::OutsideAnalysis)
        );
        assert_eq!(
            path.view_at(time(-1, 1000)),
            Err(StabilizationError::OutsideAnalysis)
        );
        let limited = analysis
            .prepare_path(
                StabilizationMotion::Lock,
                StabilizationFraming::AutoZoom {
                    max_scale: 1.1,
                    action_safe_margin: 0.,
                    crop_balance: 0.5,
                },
                1.0,
                || false,
            )
            .unwrap();
        assert!(limited.view_at(time(1, 1)).unwrap().exposes_edges());
        let collapsed = analysis
            .prepare_path(
                StabilizationMotion::Lock,
                StabilizationFraming::AutoZoom {
                    max_scale: 1.5,
                    action_safe_margin: 0.,
                    crop_balance: 0.5,
                },
                0.0,
                || false,
            )
            .unwrap()
            .view_at(time(1, 1))
            .unwrap();
        assert_eq!(collapsed.source_position([0.5; 2]), None);
        let mut pixels = [[1.5, -0.2, 0.4, 0.8]; 4];
        assert!(stabilize_frame_f32(
            &mut pixels,
            2,
            2,
            StabilizationWarp::new(collapsed).unwrap()
        ));
        assert_eq!(pixels, [[0.0; 4]; 4]);
    }

    #[test]
    fn stabilization_safe_aperture_and_crop_pressure_are_segment_constant() {
        let analysis = freeze(
            vec![
                observed(time(0, 10), 0., 0.),
                observed(time(1, 10), 0.2, -0.05),
                observed(time(2, 10), 0., 0.),
                StabilizationSample {
                    residual: Default::default(),
                    time: time(3, 10),
                    pose: Pose::IDENTITY,
                    link: StabilizationLink::ShotBoundary,
                },
                observed(time(4, 10), 0., 0.),
            ],
            time(5, 10),
        );
        let replay = |motion, margin, balance, additional| {
            analysis.prepare_path(
                motion,
                StabilizationFraming::AutoZoom {
                    max_scale: 1.25,
                    action_safe_margin: margin,
                    crop_balance: balance,
                },
                additional,
                || false,
            )
        };
        let smooth = StabilizationMotion::Smooth { radius_seconds: 1. };
        for (balance, expected_shift) in [(0., 0.), (0.5, 0.05), (1., 0.1)] {
            let path = replay(smooth, 0., balance, 1.).unwrap();
            let peak = path.view_at(time(1, 10)).unwrap();
            assert!((peak.source_offset[0] - expected_shift).abs() < 1.0e-7);
            assert!((peak.source_offset[1] + expected_shift * 0.25).abs() < 1.0e-7);
            assert!(peak.zoom <= 1.25);
            for t in 0..30 {
                let v = path.view_at(time(t, 100)).unwrap();
                assert_eq!(v.zoom, peak.zoom);
                assert!(!v.exposes_edges());
            }
            assert_eq!(path.view_at(time(3, 10)).unwrap(), StabilizedView::IDENTITY);
        }
        let locked = |margin, additional| {
            replay(StabilizationMotion::Lock, margin, 0., additional)
                .unwrap()
                .view_at(time(1, 10))
                .unwrap()
        };
        assert!(locked(0., 1.).exposes_edges());
        let safe = locked(0.3, 1.);
        assert!((safe.zoom - 0.7 / 0.6).abs() < 1.0e-12);
        assert!((safe.source_position([0.85, 0.5]).unwrap()[0] - 1.).abs() < 1.0e-12);
        assert_eq!(locked(1., 1.).zoom, 1.);
        assert_eq!(locked(0., 2.).zoom, 2.5);
        assert_eq!(locked(0., 0.).source_position([0.5; 2]), None);
        for (margin, balance) in [
            (f64::NAN, 0.),
            (0., 1.01),
            (-0.01, 0.5),
            (0., f64::INFINITY),
        ] {
            assert!(matches!(
                replay(smooth, margin, balance, 1.),
                Err(StabilizationError::InvalidControls)
            ));
        }
    }

    #[test]
    fn stabilization_crop_reduces_roll_without_collapsing_wide_angle_frames() {
        let mut first = observed(time(0, 10), 0., 0.);
        first.link = StabilizationLink::FirstFrame;
        let mut second = observed(time(1, 10), 0., 0.);
        second.pose.0[2] = 0.6;
        let third = observed(time(2, 10), 0., 0.);
        let analysis = StabilizationAnalysis::from_samples(
            StabilizationMethod::Similarity,
            [240, 120],
            Box::new([first, second, third]),
            time(3, 10),
        )
        .unwrap();
        let path = analysis
            .prepare_path(
                StabilizationMotion::Smooth { radius_seconds: 1. },
                StabilizationFraming::AutoZoom {
                    max_scale: 1.12,
                    action_safe_margin: 0.05,
                    crop_balance: 1.,
                },
                1.,
                || false,
            )
            .unwrap();
        let peak = path.view_at(time(1, 10)).unwrap();
        assert!(peak.zoom > 1.11999 && peak.zoom <= 1.12);
        let [a, b, c, d] = peak.linear;
        assert!(b.abs() > 0.01 && (c + 4. * b).abs() < 1.0e-10);
        assert!((a * d - b * c - 1.).abs() < 1.0e-10);
        for t in 0..=20 {
            let v = path.view_at(time(t, 100)).unwrap();
            for x in [0.025, 0.975] {
                for y in [0.025, 0.975] {
                    let p = v.source_position([x, y]).unwrap();
                    assert!(p.into_iter().all(|z| (-1.0e-12..=1. + 1.0e-12).contains(&z)));
                }
            }
        }
    }

    fn texture(width: u32, height: u32, shift: [f64; 2]) -> TrackingFrame {
        warped_texture(width, height, |x, y| [x - shift[0], y - shift[1]])
    }

    fn warped_texture(
        width: u32,
        height: u32,
        map: impl Fn(f64, f64) -> [f64; 2],
    ) -> TrackingFrame {
        let grid_value = |x: i32, y: i32| {
            let bits = (x as u32).wrapping_mul(0x9e37_79b9) ^ (y as u32).wrapping_mul(0x85eb_ca6b);
            let bits = (bits ^ (bits >> 16)).wrapping_mul(0x7feb_352d);
            f64::from((bits ^ (bits >> 15)) as u16) / 65_535.0
        };
        let grid_sample = |x: f64, y: f64| {
            let (ix, iy) = (x.floor() as i32, y.floor() as i32);
            let (fx, fy) = (x - f64::from(ix), y - f64::from(iy));
            let top = grid_value(ix, iy) * (1.0 - fx) + grid_value(ix + 1, iy) * fx;
            let bottom = grid_value(ix, iy + 1) * (1.0 - fx) + grid_value(ix + 1, iy + 1) * fx;
            top * (1.0 - fy) + bottom * fy
        };
        let luma = (0..width * height)
            .map(|i| {
                let [x, y] = map(f64::from(i % width), f64::from(i / width));
                (0.7 * grid_sample(x / 3.5, y / 3.5)
                    + 0.3 * grid_sample((x + 91.3) / 6.7, (y - 27.1) / 6.7)) as f32
            })
            .collect();
        TrackingFrame::new(width, height, luma).unwrap()
    }

    #[test]
    fn stabilization_fits_off_axis_rotation_and_can_preserve_lens_zoom_without_reanalysis() {
        let (w, h) = (192, 112);
        let mut analyzer = StabilizationAnalyzer::with_method(
            MaskTrackingSettings {
                search_radius: 10,
                max_features: 96,
                ..Default::default()
            },
            StabilizationMethod::Similarity,
        )
        .unwrap();
        let (s, c) = 0.042_f64.sin_cos();
        let scale = 1.018;
        let (cx, cy) = (60., 44.);
        let candidate = warped_texture(w, h, |x, y| {
            let x = x - cx;
            let y = y - cy;
            [cx + (c * x + s * y) / scale, cy + (c * y - s * x) / scale]
        });
        analyzer
            .push_frame(time(0, 1), texture(w, h, [0.; 2]), false, || false)
            .unwrap();
        let measured = analyzer.push_frame(time(1, 1), candidate, false, || false).unwrap();
        assert!(matches!(measured.link, StabilizationLink::Measured(_)));
        let analysis = analyzer.finish(time(2, 1)).unwrap();
        let path = |keep| {
            analysis
                .prepare_path_with_scale(
                    StabilizationMotion::Lock,
                    StabilizationFraming::ExposeEdges,
                    1.,
                    keep,
                    || false,
                )
                .unwrap()
        };
        let view = path(false).view_at(time(1, 1)).unwrap();
        for [x, y] in [[35., 32.], [134., 78.]] {
            let actual = view.source_position([(x + 0.5) / 192., (y + 0.5) / 112.]).unwrap();
            let x = x - cx;
            let y = y - cy;
            let expected = [cx + scale * (c * x - s * y), cy + scale * (s * x + c * y)];
            assert!((actual[0] * 192. - 0.5 - expected[0]).abs() < 0.8);
            assert!((actual[1] * 112. - 0.5 - expected[1]).abs() < 0.8);
        }
        let kept = path(true).view_at(time(1, 1)).unwrap();
        let [a, b, c, d] = kept.linear;
        assert!((a * d - b * c - 1.).abs() < 1.0e-12);
        assert_eq!(view.source_offset, kept.source_offset);
        assert!(b.abs() > 0.01);
    }

    #[test]
    fn stabilization_projective_auto_framing_covers_corners_and_refuses_horizons() {
        let method = StabilizationMethod::Perspective;
        let matrix = [1.08, 0.02, 0.025, -0.03, 1.01, 0.01, 0.11, -0.08, 1.];
        let pose = Pose::IDENTITY.advance(matrix, method, 1.5).unwrap();
        let mut first = observed(time(0, 1), 0., 0.);
        first.link = StabilizationLink::FirstFrame;
        let mut last = observed(time(1, 1), 0., 0.);
        last.pose = pose;
        let analysis = StabilizationAnalysis::from_samples(
            method,
            [180, 120],
            Box::new([first, last]),
            time(2, 1),
        )
        .unwrap();
        let analysis: StabilizationAnalysis =
            serde_json::from_slice(&serde_json::to_vec(&analysis).unwrap()).unwrap();
        let path = analysis
            .prepare_path(
                StabilizationMotion::Lock,
                StabilizationFraming::AutoZoom {
                    max_scale: 2.,
                    action_safe_margin: 0.,
                    crop_balance: 0.5,
                },
                1.,
                || false,
            )
            .unwrap();
        let view = path.view_at(time(1, 1)).unwrap();
        assert!(view.zoom > 1.);
        assert!(!view.exposes_edges());
        for i in 0..10 {
            let at = path.view_at(time(i, 10)).unwrap();
            assert_eq!(at.zoom, view.zoom);
            assert!(!at.exposes_edges());
        }
        let unframed = StabilizedView { zoom: 1., ..view };
        let [x, y] = [0.61, 0.25];
        let actual = unframed.source_position([x, y]).unwrap();
        let w = 0.11 * x - 0.08 * y + 1.;
        assert!((actual[0] - (1.08 * x + 0.02 * y + 0.025) / w).abs() < 1.0e-12);
        assert!((actual[1] - (-0.03 * x + 1.01 * y + 0.01) / w).abs() < 1.0e-12);
        assert_eq!(
            path.retained_bytes_estimate(),
            2 * std::mem::size_of::<PreparedSample>()
        );
        assert!(Pose::IDENTITY
            .advance([1., 0., 0., 0., 1., 0., -1.1, 0., 1.], method, 1.5)
            .is_none());
        assert_eq!(
            StabilizationAnalysis::from_samples(
                StabilizationMethod::Similarity,
                [180, 120],
                Box::new([first, last]),
                time(2, 1)
            ),
            Err(StabilizationError::InvalidAnalysis)
        );
    }

    #[test]
    fn stabilization_unwraps_rotation_before_smoothing_across_the_half_turn() {
        let mut pose = Pose::IDENTITY;
        let (s, c) = 0.2_f64.sin_cos();
        let step = [
            c,
            -s,
            0.5 * (1. - c + s),
            s,
            c,
            0.5 * (1. - s - c),
            0.,
            0.,
            1.,
        ];
        let mut samples = Vec::new();
        for i in 0..21 {
            let mut sample = observed(time(i, 30), 0., 0.);
            if i == 0 {
                sample.link = StabilizationLink::FirstFrame;
            }
            sample.pose = pose;
            samples.push(sample);
            pose = pose.advance(step, StabilizationMethod::Similarity, 1.).unwrap();
        }
        let analysis = StabilizationAnalysis::from_samples(
            StabilizationMethod::Similarity,
            [120, 120],
            samples.into_boxed_slice(),
            time(21, 30),
        )
        .unwrap();
        let path = analysis
            .prepare_path(
                StabilizationMotion::Smooth { radius_seconds: 0.4 },
                StabilizationFraming::ExposeEdges,
                1.,
                || false,
            )
            .unwrap();
        assert!(StabilizationWarp::new(path.view_at(time(16, 30)).unwrap())
            .unwrap()
            .is_identity());
    }

    #[test]
    fn decoded_pair_recovers_subpixel_camera_offset_and_lock_uses_the_inverse_sign() {
        let mut analyzer = StabilizationAnalyzer::new(MaskTrackingSettings {
            search_radius: 9,
            max_features: 96,
            ..Default::default()
        })
        .unwrap();
        let (w, h) = (160, 96);
        analyzer
            .push_frame(TimelineTime::ZERO, texture(w, h, [0.0; 2]), false, || false)
            .unwrap();
        let sample = analyzer
            .push_frame(time(1, 30), texture(w, h, [3.35, -2.25]), false, || false)
            .unwrap();
        let StabilizationLink::Measured(quality) = sample.link else {
            panic!("{sample:?}")
        };
        let x = sample.pose.0[0] * f64::from(w);
        let y = sample.pose.0[1] * f64::from(h);
        eprintln!(
            "stabilization tracked {x}, {y}, {} inliers, fit {} px",
            quality.inlier_features, quality.rms_error_px
        );
        assert!((x - 3.35).abs() < 0.20);
        assert!((y + 2.25).abs() < 0.20);
        let path = analyzer
            .finish(time(2, 30))
            .unwrap()
            .prepare_path(
                StabilizationMotion::Lock,
                StabilizationFraming::ExposeEdges,
                1.0,
                || false,
            )
            .unwrap();
        let coord = path.view_at(time(1, 30)).unwrap().source_position([0.5; 2]).unwrap();
        assert!((coord[0] - 0.5 - sample.pose.0[0]).abs() < 1e-13);
        assert!((coord[1] - 0.5 - sample.pose.0[1]).abs() < 1e-13);
    }

    #[test]
    fn transparent_rgb_is_not_motion_evidence_and_tracking_breaks_remain_distinguishable() {
        let (w, h) = (120, 90);
        let flat = |value| TrackingFrame::new(w, h, vec![value; (w * h) as usize]).unwrap();
        let mut analyzer = StabilizationAnalyzer::new(MaskTrackingSettings::default()).unwrap();
        let first = analyzer.push_frame(time(0, 1), flat(0.4), false, || false).unwrap();
        let repeated = analyzer.push_frame(time(1, 1), flat(0.4), false, || false).unwrap();
        let other = analyzer.push_frame(time(2, 1), flat(0.6), false, || false).unwrap();
        let hidden = (0..w * h).flat_map(|i| [(i % 21) as f32, 0.0, 0.0, 0.0]).collect::<Vec<_>>();
        let hidden = TrackingFrame::from_covered_rgba_f32(w, h, &hidden).unwrap();
        let invisible = analyzer.push_frame(time(3, 1), hidden.clone(), true, || false).unwrap();
        let textured = analyzer
            .push_frame(time(4, 1), texture(w, h, [0.0; 2]), false, || false)
            .unwrap();
        assert_eq!(first.link, StabilizationLink::FirstFrame);
        assert_eq!(repeated.link, StabilizationLink::IdenticalFrame);
        assert_eq!(other.link, StabilizationLink::InsufficientTexture);
        assert_eq!(invisible.link, StabilizationLink::ShotBoundary);
        assert_eq!(textured.link, StabilizationLink::InsufficientTexture);
    }

    #[test]
    fn cancellation_and_invalid_frame_sizes_never_advance_the_session() {
        let mut analyzer = StabilizationAnalyzer::new(MaskTrackingSettings::default()).unwrap();
        let flat = |value| TrackingFrame::new(16, 16, vec![value; 16 * 16]).unwrap();
        let first = time(0, 1);
        let second = time(1, 1);
        analyzer.push_frame(first, flat(0.0), false, || false).unwrap();
        assert_eq!(
            analyzer.push_frame(second, flat(0.0), false, || true),
            Err(StabilizationError::Canceled)
        );
        assert_eq!(
            analyzer.push_frame(second, flat(0.1), false, || false),
            Err(TrackingError::InvalidRegion.into())
        );
        assert_eq!(
            analyzer.push_frame(second, flat(0.0), false, || false).unwrap().link,
            StabilizationLink::IdenticalFrame
        );
        assert_eq!(
            analyzer.finish(second),
            Err(StabilizationError::InvalidTimeRange)
        );
    }
}
