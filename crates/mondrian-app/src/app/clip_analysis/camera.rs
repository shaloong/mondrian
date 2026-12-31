//! Publish a camera as its own sequence-time track. The original footage
//! defines the aperture. Neither clip placement nor current preview zoom
//! is a camera movement.
use super::{
    failure, AppState, ClipAnalysisRecord, ClipId, EffectId, EffectType, Kind, Result, Target,
};
use crate::app::AppMessage;
use glam::{DMat3, DQuat, DVec3};
use mondrian_core::ResolvedPictureGeometry;
use mondrian_effects::tracking::{camera::CameraAnalysis, motion::MotionAnalysis};
use mondrian_timeline::{
    scene_camera::{GroundPlane, SceneCamera, SceneCameraSample},
    Clip,
};

struct Aperture {
    basis: DMat3,
    horizontal_fov: f64,
}

impl Aperture {
    fn new(picture: ResolvedPictureGeometry, horizontal_fov: f64) -> Self {
        let [a, b, _, c, d, _] = picture.source_to_display_affine().map(f64::from);
        let basis = DMat3::from_cols(
            DVec3::new(a, c, 0.).normalize(),
            DVec3::new(b, d, 0.).normalize(),
            DVec3::Z,
        );
        let horizontal_fov = if picture.orientation().swaps_axes() {
            let resolution = picture.encoded_resolution();
            let aspect = f64::from(resolution.width) * picture.sample_aspect_ratio().to_f64()
                / f64::from(resolution.height);
            2. * ((horizontal_fov.to_radians() * 0.5).tan() / aspect).atan().to_degrees()
        } else {
            horizontal_fov
        };
        Self { basis, horizontal_fov }
    }

    fn transform(&self, v: [f64; 3]) -> [f64; 3] {
        (self.basis * DVec3::from_array(v)).to_array()
    }

    fn rotation(&self, q: [f64; 4]) -> [f64; 4] {
        // Change both world and camera bases. A mirrored source therefore
        // still produces a proper rotation, never a reflected quaternion.
        let r = DMat3::from_quat(DQuat::from_array(q).normalize());
        DQuat::from_mat3(&(self.basis * r * self.basis.transpose()))
            .normalize()
            .to_array()
    }
}

fn track(
    clip: &Clip,
    picture: ResolvedPictureGeometry,
    data: &CameraAnalysis,
) -> Result<SceneCamera> {
    let aperture = Aperture::new(picture, f64::from(data.request().horizontal_fov));
    let mut samples = Vec::with_capacity(data.frames().len());
    for (index, frame) in data.frames().iter().enumerate() {
        samples.push(SceneCameraSample {
            time: clip.clip_to_timeline_time(frame.time())?,
            horizontal_fov: aperture.horizontal_fov,
            orientation: aperture.rotation(frame.orientation()),
            position: frame.position().map(|p| aperture.transform(p)),
            ground: data.ground(index).map(|g| GroundPlane {
                origin: aperture.transform(g.origin),
                normal: aperture.transform(g.normal),
            }),
            start_of_shot: data.starts_shot(index),
        });
    }
    SceneCamera::from_samples(samples)
}

impl AppState {
    pub(crate) fn can_bake_camera(&self, clip: ClipId, effect: EffectId) -> bool {
        self.can_start_clip_analysis()
            && self.active_sequence().is_some_and(|s| {
                s.video_tracks.iter().flat_map(|t| &t.clips).find(|c| c.id == clip).is_some_and(
                    |c| {
                        c.media_asset_id().is_some()
                            && c.effects.iter().any(|e| {
                                e.id == effect
                                    && e.effect_type == EffectType::CameraTracker
                                    && e.is_enabled
                                    && ClipAnalysisRecord::has_record(e)
                            })
                    },
                )
            })
    }

    pub(in crate::app) fn bake_camera(&mut self, clip: ClipId, effect: EffectId) -> Result<()> {
        if !self.can_bake_camera(clip, effect) {
            return Err(failure(
                "Stop playback and complete a current camera analysis first",
            ));
        }
        let sequence = self.active_sequence().ok_or_else(|| failure("No active sequence"))?;
        let input =
            self.analysis_input(sequence, Target { clip, effect, kind: Kind::Camera }, false)?;
        let record = ClipAnalysisRecord::from_effect(input.effect)
            .map_err(failure)?
            .ok_or_else(|| failure("Camera measurements are unavailable"))?;
        let MotionAnalysis::Camera(data) =
            record.validate_for(&input.motion_capture()?).map_err(failure)?
        else {
            return Err(failure("Expected a camera measurement"));
        };
        let camera = track(input.clip, record.picture(), data)?;
        let count = camera.sample_count();
        input.verify_file()?;
        self.commit_active_sequence_edit(
            format!("写入序列相机（{count} 个采样）"),
            move |sequence| {
                sequence.scene_camera = camera;
                Ok(())
            },
        )?;
        self.set_status_hint(
            AppMessage::new("status-camera-tracker-baked").with_count("count", count),
            false,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{PictureOrientation, PictureStreamMetadata, Resolution, SampleAspectRatio};

    #[test]
    fn camera_tracker_transfers_cardinal_and_reflected_camera_bases_without_reflections() {
        for orientation in [
            PictureOrientation::RotateClockwise90,
            PictureOrientation::MirrorHorizontal,
        ] {
            let picture = ResolvedPictureGeometry::resolve(
                Resolution { width: 200, height: 100 },
                PictureStreamMetadata {
                    orientation,
                    sample_aspect_ratio: Some(SampleAspectRatio::new(2, 1).unwrap()),
                    ..Default::default()
                },
                None,
                None,
            )
            .unwrap();
            let aperture = Aperture::new(picture, 90.);
            let q = DQuat::from_rotation_y(0.4);
            let rotation = DQuat::from_array(aperture.rotation(q.to_array()));
            let expected = if orientation.swaps_axes() {
                assert!((aperture.horizontal_fov - 2. * 0.25f64.atan().to_degrees()).abs() < 1e-9);
                DVec3::Y
            } else {
                assert_eq!(aperture.horizontal_fov, 90.);
                -DVec3::X
            };
            assert!(rotation.is_normalized());
            assert_eq!(aperture.transform([1., 0., 0.]), expected.to_array());
            assert!(
                (rotation * DVec3::Z).distance(expected * 0.4f64.sin() + DVec3::Z * 0.4f64.cos())
                    < 1e-10
            );
        }
    }
}
