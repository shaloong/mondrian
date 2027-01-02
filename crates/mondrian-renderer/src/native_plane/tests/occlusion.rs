use super::*;
use mondrian_effects::ambient_occlusion::camera::{Camera, CameraRequest, Eye, Intrinsics};

fn kind(camera: Camera, eye: Eye, composite: bool) -> PlaneKind {
    PlaneKind::Occlusion(CameraRequest { camera, eye, composite })
}

#[test]
fn ambient_occlusion_depth_uses_the_selected_frustum_and_display_window() {
    let (_dir, source) = with_metadata(
        vec![floats("Z", [3.; 8]), floats("right.Z", [5.; 8])],
        |file| {
            let views = b"\x04\0\0\0left\x05\0\0\0right";
            attribute(file, "multiView", "stringvector", views);
            let matrix =
                |m: [f32; 16]| m.into_iter().flat_map(f32::to_le_bytes).collect::<Vec<_>>();
            attribute(
                file,
                "worldToCamera",
                "m44f",
                &matrix([
                    1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
                ]),
            );
            attribute(
                file,
                "worldToNDC",
                "m44f",
                &matrix([
                    1., 0., 0., 0., 0., -2., 0., 0., 0.5, 0.5, 1., 1., 0., 0., -1., 0.,
                ]),
            );
        },
    );
    let left = source.plan(kind(Camera::FromFile, Eye::Left, true)).unwrap();
    let pixels = left.decode(|| false).unwrap();
    assert_eq!(pixels[0], [-0.375, -1. / 6., 0., 0.]);
    assert_eq!(pixels[4], [-0.375, 0., 3., 1.]);
    assert_eq!(pixels[7], [0.375, 0., 0., 0.]);
    assert!(source.plan(kind(Camera::FromFile, Eye::Right, false)).is_err());
    let camera = Camera::Manual(Intrinsics::new(4., 6., 2., 1.5).unwrap());
    let right = source.plan(kind(camera, Eye::Right, false)).unwrap();
    assert_eq!(right.decode(|| false).unwrap()[4], [-0.375, 0., 5., 1.]);
    assert!(matches!(
        source.plan(kind(camera, Eye::Right, true)),
        Err(NativePlaneError::EyeMismatch)
    ));
    assert!(matches!(
        left.decode(|| true),
        Err(NativePlaneError::Media(PlaneError::Cancelled))
    ));
    std::fs::write(&source.path, b"changed").unwrap();
    assert!(matches!(
        left.decode(|| false),
        Err(NativePlaneError::Media(PlaneError::SourceChanged))
    ));
}

#[test]
fn ambient_occlusion_never_infers_a_missing_camera_or_stereo_label() {
    let (_dir, source) = original(vec![floats("left.Z", [3.; 8])]);
    let manual = Camera::Manual(Intrinsics::new(4., 6., 2., 1.5).unwrap());
    assert!(matches!(
        source.plan(kind(Camera::FromFile, Eye::Default, true)),
        Err(NativePlaneError::Projection(_))
    ));
    assert!(source.plan(kind(manual, Eye::Left, false)).is_err());
    assert!(source.plan(kind(manual, Eye::Default, true)).is_ok());
}
