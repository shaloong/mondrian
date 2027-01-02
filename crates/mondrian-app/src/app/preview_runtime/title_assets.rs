//! Asset Library metadata used by generated Clip Info titles.

use super::*;
use mondrian_core::{TitleAssetMetadata, TitleMetadataField};

#[derive(Default)]
pub(super) struct PreviewTitleAssets {
    author_generation: Option<u64>,
    needs_metadata: bool,
    include_video_streams: bool,
    include_sound_timecodes: bool,
    library_revision: Option<u64>,
    names: Option<Arc<TitleAssetMetadata>>,
}

impl PreviewTitleAssets {
    pub(super) fn names(&self) -> Option<Arc<TitleAssetMetadata>> {
        self.names.clone()
    }

    /// Refresh only for projects that have a title requesting Library facts.
    /// Returns whether retaining a previously completed plan would be stale.
    pub(super) fn refresh(&mut self, authoring: &PreviewAuthoringSnapshot<'_>) -> bool {
        let generation = authoring.author_generation();
        if self.author_generation != Some(generation) {
            self.author_generation = Some(generation);
            let mut needs_metadata = false;
            let mut include_video_streams = false;
            let mut include_sound_timecodes = false;
            for title in authoring
                .sequences()
                .iter()
                .flat_map(|sequence| &sequence.video_tracks)
                .flat_map(|track| &track.clips)
                .filter_map(|clip| clip.content.basic_title())
            {
                if let Ok(Some(info)) = title.clip_info() {
                    needs_metadata |= info.field.uses_asset_metadata();
                    include_video_streams |= info.field.uses_video_stream();
                }
                if let Ok(Some(lines)) = title.metadata_lines() {
                    for line in lines.into_iter().filter(|line| line.enabled) {
                        needs_metadata |= line.field.uses_asset_metadata();
                        include_video_streams |= matches!(line.field, TitleMetadataField::Clip(field) if field.uses_video_stream());
                        include_sound_timecodes |= line.field == TitleMetadataField::SoundTimecode;
                    }
                }
                if include_video_streams && include_sound_timecodes {
                    break;
                }
            }
            self.needs_metadata = needs_metadata;
            if self.include_video_streams != include_video_streams
                || self.include_sound_timecodes != include_sound_timecodes
            {
                self.include_video_streams = include_video_streams;
                self.include_sound_timecodes = include_sound_timecodes;
                self.library_revision = None;
            }
        }
        let (revision, names) = if self.needs_metadata {
            let library = authoring.asset_library();
            if let Ok(revision) = library.database_revision()
                && self.library_revision == Some(revision)
            {
                return false;
            }
            match library.capture_title_asset_metadata(
                self.include_video_streams,
                self.include_sound_timecodes,
            ) {
                Ok((revision, names)) => (Some(revision), Some(Arc::new(names))),
                Err(error) => {
                    tracing::warn!(%error, "Title Asset Library snapshot unavailable");
                    (None, None)
                }
            }
        } else {
            (None, None)
        };
        self.library_revision = revision;
        if self.names == names {
            return false;
        }
        self.names = names;
        true
    }
}
