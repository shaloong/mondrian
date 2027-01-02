//! Bind a depth view and its own pinhole evidence as one atomic choice.
use super::*;
use mondrian_effects::ambient_occlusion::camera::{
    Camera, CameraRequest, Eye, Intrinsics, ProjectionError,
};
use mondrian_media::named_plane::PlaneViews;

pub(super) fn select(
    catalog: &PlaneCatalog,
    request: CameraRequest,
    encoded: [u32; 2],
) -> Result<(usize, Intrinsics), NativePlaneError> {
    let default = catalog.projection(0)?.views.default_name();
    let requested = match request.eye {
        Eye::Default => default,
        Eye::Left => Some("left"),
        Eye::Right => Some("right"),
    };
    if request.composite && requested != default {
        return Err(NativePlaneError::EyeMismatch);
    }
    let mut selected = None;
    for ch in catalog.channels_for_view(requested)? {
        if layout::is_depth(&ch.name) && selected.replace(ch.index).is_some() {
            return Err(NativePlaneError::Ambiguous("camera Z"));
        }
    }
    let index = selected.ok_or(NativePlaneError::Missing("camera Z for selected eye"))?;
    let channel = &catalog.channels()[index];
    channel.validate_primary_grid(encoded)?;
    if channel.kind == SampleKind::U32 {
        return Err(NativePlaneError::Precision("camera Z"));
    }
    let metadata = catalog.projection(channel.part)?;
    let intrinsics = match request.camera {
        Camera::Manual(camera) => camera,
        Camera::FromFile => {
            if matches!(metadata.views, PlaneViews::Multi(_)) && requested != default {
                // One transform pair cannot establish a secondary frustum.
                return Err(ProjectionError::Missing.into());
            }
            Intrinsics::from_matrices(
                metadata.world_to_camera.ok_or(ProjectionError::Missing)?,
                metadata.world_to_ndc.ok_or(ProjectionError::Missing)?,
                encoded,
            )?
        }
    };
    intrinsics.validate_grid(encoded)?;
    Ok((index, intrinsics))
}

pub(super) fn pack(
    projection: Intrinsics,
    data: PlaneWindow,
    [width, height]: [u32; 2],
    samples: &[PlaneSamples],
    cancelled: &mut impl FnMut() -> bool,
) -> Result<Vec<[f32; 4]>, NativePlaneError> {
    let [PlaneSamples::Float(z)] = samples else {
        return Err(PlaneError::Selection.into());
    };
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(width as usize * height as usize)
        .map_err(|_| NativePlaneError::WorkingSet)?;
    for y in 0..height {
        if cancelled() {
            return Err(PlaneError::Cancelled.into());
        }
        pixels.extend((0..width).map(|x| {
            let value = data.index([x as i32, y as i32]).map_or(0., |i| z[i]);
            projection.sample(x, y, value)
        }));
    }
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ambient_occlusion_eyes_follow_the_part_or_documented_view_token() {
        let candidate = |views: &PlaneViews<'_>, name: &str, requested: Option<&str>| {
            views.channel_for_view(name, requested).is_some_and(|c| layout::is_depth(&c))
        };
        let views = PlaneViews::Multi(vec!["right", "left"]);
        assert!(candidate(&views, "Z", Some("right")));
        assert!(!candidate(&views, "Z", Some("left")));
        assert!(candidate(&views, "front.left.Z", Some("left")));
        assert!(!candidate(&views, "front.left.Z", Some("right")));
        assert!(!candidate(&views, "front.Z", Some("right")));
        assert!(!candidate(&views, "N.left.Z", Some("left")));
        assert!(candidate(
            &PlaneViews::Part("left"),
            "front.Z",
            Some("left")
        ));
        assert!(!candidate(&PlaneViews::Unspecified, "left.Z", Some("left")));
    }
}
