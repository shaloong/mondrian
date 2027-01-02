use super::*;
use crate::tracking::AnalysisSource;
use mondrian_core::{
    AssetId, MediaFileChangeStamp, MediaFileFingerprint, MediaFileObjectIdentity, Resolution,
    SourceSampleTarget,
};

pub(super) fn record(
    tracks: MotionAnalysis,
    times: [TimelineTime; 3],
    end: TimelineTime,
) -> MotionRecord {
    let [width, height] = tracks.raster();
    let source = AnalysisSource {
        asset: AssetId::new(),
        video_stream: 1,
        media: MediaFileFingerprint {
            len: Some(512),
            modified_secs: Some(12),
            modified_nanos: Some(40),
            object_identity: Some(MediaFileObjectIdentity::Unix { device: 2, inode: 4 }),
            change_stamp: Some(MediaFileChangeStamp::Unix { seconds: 12, nanoseconds: 40 }),
        },
    };
    MotionRecord::new(
        source,
        [21; 32],
        end,
        Box::new(times.map(SourceSampleTarget::covering)),
        tracks,
        ResolvedPictureGeometry::resolve(
            Resolution { width, height },
            Default::default(),
            None,
            None,
        )
        .unwrap(),
    )
    .unwrap()
}
