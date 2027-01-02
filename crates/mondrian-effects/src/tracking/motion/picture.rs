//! Resolve persisted geometry through the same checks as source admission.
use super::invalid;
use crate::tracking::TrackingError;
use mondrian_core::{
    PictureOrientation, PictureScan, PictureStreamMetadata, Resolution, ResolvedPictureGeometry,
    SampleAspectRatio,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "PictureWire", into = "PictureWire")]
pub(super) struct Picture(pub ResolvedPictureGeometry);

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PictureWire {
    resolution: Resolution,
    aspect: [u32; 2],
    orientation: PictureOrientation,
    scan: PictureScan,
}

impl From<Picture> for PictureWire {
    fn from(Picture(p): Picture) -> Self {
        let ratio = p.sample_aspect_ratio();
        Self {
            resolution: p.encoded_resolution(),
            aspect: [ratio.numerator(), ratio.denominator()],
            orientation: p.orientation(),
            scan: p.scan(),
        }
    }
}

impl TryFrom<PictureWire> for Picture {
    type Error = TrackingError;
    fn try_from(w: PictureWire) -> Result<Self, Self::Error> {
        let [num, den] = w.aspect;
        let ratio = SampleAspectRatio::new(num, den)
            .ok_or_else(|| invalid("invalid analysis sample aspect ratio"))?;
        if ratio.numerator() != num || ratio.denominator() != den {
            return Err(invalid("noncanonical analysis sample aspect ratio"));
        }
        let metadata = PictureStreamMetadata {
            sample_aspect_ratio: Some(ratio),
            field_order: w.scan.field_order(),
            orientation: w.orientation,
            ..Default::default()
        };
        ResolvedPictureGeometry::resolve(w.resolution, metadata, None, None)
            .map(Self)
            .map_err(|e| invalid(&e.to_string()))
    }
}

impl Picture {
    pub(super) fn validate(self) -> Result<(), TrackingError> {
        Self::try_from(PictureWire::from(self)).map(|_| ())
    }
}
