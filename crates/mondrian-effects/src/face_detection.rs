//! Offline, frame-local detection. The author selects a versioned model.
//! The executor selects the backend. Neither choice depends on machine state.
//! Model adapters lower to the same bounded tensor program for scalar and GPU
//! execution. No image, activation or detection is retained across frames.

mod cpu;
mod yunet;

use crate::EffectFrameExtent;
use mondrian_core::WorkingColorSpace;
use std::hash::{Hash, Hasher};

/// Maximum number of rectangles after non-maximum suppression.
pub const MAX_FACES: usize = 8;

/// Stable model identity. A change of weights or decoder requires a new key.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum FaceModel {
    /// YuNet, March 2023, box and confidence heads.
    YuNet2023,
}

impl FaceModel {
    /// Models whose parameters are bundled for offline operation.
    pub const ALL: [Self; 1] = [Self::YuNet2023];
    /// Model identifier for the authoring menu.
    pub const fn label(self) -> &'static str {
        match self {
            Self::YuNet2023 => "YuNet 2023",
        }
    }
    /// Project and schema option key.
    pub const fn key(self) -> &'static str {
        match self {
            Self::YuNet2023 => "yunet_2023",
        }
    }

    /// Parse an explicit selection. Unknown models must not silently change a grade.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|model| model.key() == key)
    }

    /// Digest of the immutable distributed model payload.
    pub const fn digest(self) -> &'static str {
        match self {
            Self::YuNet2023 => yunet::DIGEST,
        }
    }
}

/// Model and input interpretation frozen into the graph, independent of placement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FaceProfile {
    model: FaceModel,
    space: WorkingColorSpace,
}

impl FaceProfile {
    /// Identify the detector and the primaries of this stage's actual input.
    pub const fn new(model: FaceModel, space: WorkingColorSpace) -> Self {
        Self { model, space }
    }
    /// Selected model.
    pub const fn model(self) -> FaceModel {
        self.model
    }
    /// Scene-linear space before detector preprocessing.
    pub const fn space(self) -> WorkingColorSpace {
        self.space
    }
}

impl Hash for FaceProfile {
    fn hash<H: Hasher>(&self, state: &mut H) {
        "face-metering-v1".hash(state);
        self.model.key().hash(state);
        self.model.digest().hash(state);
        self.space.hash(state);
    }
}

/// Detection failures are distinct from a successful frame with no faces.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FaceDetectionError {
    /// A complete, nonempty source grid is required.
    #[error("face detection requires a complete source raster")]
    InvalidRaster,
}

/// Half-open source-grid boxes [left, top, right, bottom], zero-filled tail.
pub type FaceRegions = [[u32; 4]; MAX_FACES];

/// CPU backend extension point. Implementations must consume the frozen
/// profile and input grid and return source-space boxes, including an empty
/// result on a valid frame with no detections.
pub trait FaceInference {
    /// Backend-specific error, including cancellation.
    type Error;
    /// Analyze a single stage input without mutating its pixels.
    fn infer(&mut self, plan: &FacePlan, pixels: &[[f32; 4]]) -> Result<FaceRegions, Self::Error>;
}

/// Fixed-size plan. Dynamic memory for activations is charged separately.
#[derive(Debug)]
pub struct FacePlan {
    profile: FaceProfile,
    extent: EffectFrameExtent,
    activation_len: usize,
    steps: Vec<[u32; 12]>,
}

impl FacePlan {
    /// Specialize the model at an exact frame size. The device and CPU share
    /// the same fit, padding, head locations and scratch offsets.
    pub fn new(profile: FaceProfile, extent: EffectFrameExtent) -> Self {
        match profile.model {
            FaceModel::YuNet2023 => yunet::plan(profile, extent),
        }
    }
    /// Input specification of this plan.
    pub fn profile(&self) -> FaceProfile {
        self.profile
    }
    /// Original input dimensions, before fitting.
    pub fn extent(&self) -> EffectFrameExtent {
        self.extent
    }
    /// Packed HWC steps. Fields are opcode, output W/H/C, input and output
    /// offsets, input C, kernel and skip offsets, ReLU, active width and height.
    /// All offsets are measured in f32 values. The final step addresses three heads.
    pub fn steps(&self) -> &[[u32; 12]] {
        &self.steps
    }
    /// Shared read-only coefficients including all working-space transforms.
    pub fn weights(&self) -> &'static [f32] {
        match self.profile.model {
            FaceModel::YuNet2023 => yunet::weights(),
        }
    }
    /// Mutable f32 values required by the backend.
    pub fn activation_len(&self) -> usize {
        self.activation_len
    }
    pub(crate) fn scratch_bytes(&self) -> usize {
        self.activation_len * size_of::<f32>() + self.steps.capacity() * size_of::<[u32; 12]>()
    }

    /// Run the built-in CPU backend without a deadline.
    pub fn detect(&self, pixels: &[[f32; 4]]) -> Result<FaceRegions, FaceDetectionError> {
        cpu::Scalar::new(&mut || Ok::<(), std::convert::Infallible>(()))
            .infer(self, pixels)
            .map_err(|e| match e {
                InferenceError::InvalidRaster => FaceDetectionError::InvalidRaster,
                InferenceError::Interrupted(never) => match never {},
            })
    }
}

pub(crate) enum InferenceError<E> {
    InvalidRaster,
    Interrupted(E),
}

pub(crate) fn detect_controlled<E>(
    plan: &FacePlan,
    pixels: &[[f32; 4]],
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<FaceRegions, InferenceError<E>> {
    cpu::Scalar::new(checkpoint).infer(plan, pixels)
}
