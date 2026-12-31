use super::*;

fn stereo(channels: Vec<Channel<'_>>) -> (TempDir, NativePlaneSource) {
    with_metadata(channels, |file| {
        attribute(
            file,
            "multiView",
            "stringvector",
            b"\x04\0\0\0left\x05\0\0\0right",
        );
    })
}

#[test]
fn native_planes_named_depth_selects_only_the_requested_default_view_layer() {
    use mondrian_effects::data_plane::DepthChannel;
    let (_dir, source) = stereo(vec![
        floats("far.left.Z", [9.; 8]),
        floats("near.left.Z", [2.; 8]),
        floats("near.right.Z", [20.; 8]),
        floats("only.right.Z", [30.; 8]),
        floats("near.N.left.Z", [1.; 8]),
        ("index.left.Z", 0, [1; 8]),
    ]);
    let named = |part, name| PlaneKind::NamedDepth(DepthChannel::new(part, name).unwrap());
    assert!(matches!(
        source.plan(PlaneKind::Depth),
        Err(NativePlaneError::Ambiguous("Z"))
    ));
    for (channel, z) in [("near.Z", 2.), ("far.Z", 9.)] {
        let plan = source.plan(named("", channel)).unwrap();
        assert_eq!(plan.decode(|| false).unwrap()[4], [z, 0., 0., 1.]);
    }
    for missing in [
        named("", "only.Z"),
        named("", "Near.Z"),
        named("missing", "near.Z"),
    ] {
        assert!(matches!(
            source.plan(missing),
            Err(NativePlaneError::Missing("Z"))
        ));
    }
    assert!(matches!(
        source.plan(named("", "index.Z")),
        Err(NativePlaneError::Precision("Z"))
    ));
}

#[test]
fn native_planes_bind_default_view_before_channel_suffix_and_layer() {
    let (_dir, source) = stereo(vec![
        floats("pass.left.Z", [4.; 8]),
        floats("pass.right.Z", [9.; 8]),
        floats("pass.N.left.X", [0.; 8]),
        floats("pass.N.left.Y", [-1.; 8]),
        floats("pass.N.left.Z", [0.; 8]),
        ("pass.left.ObjectID", 0, [65540; 8]),
        ("pass.right.ObjectID", 0, [1; 8]),
        floats("pass.left.Coverage", [0.75; 8]),
        floats("pass.right.Coverage", [0.25; 8]),
    ]);
    for (kind, expected) in [
        (PlaneKind::Depth, [4., 0., 0., 1.]),
        (PlaneKind::FogDepth, [4., 0., 0., 1.]),
        (PlaneKind::SurfaceNormal, [0., -1., 0., 1.]),
        (PlaneKind::ObjectId { coverage: true }, [4., 1., 0.75, 1.]),
        (PlaneKind::Coverage, [0.75, 0., 0., 1.]),
    ] {
        let plan = source.plan(kind).unwrap();
        assert_eq!(plan.decode(|| false).unwrap()[4], expected, "{kind:?}");
    }
}

#[test]
fn native_planes_do_not_substitute_another_eye_or_a_vector_component() {
    for name in ["right.Z", "pass.N.left.Z", "undeclared.Z"] {
        let (_dir, source) = stereo(vec![floats(name, [1.; 8])]);
        for kind in [PlaneKind::Depth, PlaneKind::FogDepth] {
            assert!(
                matches!(source.plan(kind), Err(NativePlaneError::Missing("Z"))),
                "{name}"
            );
        }
    }
    let (_dir, source) = stereo(vec![
        ("left.MaterialID", 0, [7; 8]),
        floats("right.Coverage", [1.; 8]),
        floats("Velocity.left.X", [2.; 8]),
        floats("Velocity.right.Y", [3.; 8]),
    ]);
    assert!(matches!(
        source.plan(PlaneKind::MaterialId { coverage: true }),
        Err(NativePlaneError::Missing("Coverage"))
    ));
    assert!(matches!(
        source.plan(PlaneKind::Velocity),
        Err(NativePlaneError::Missing("Velocity.Y"))
    ));
}

#[test]
fn native_planes_follow_first_declared_view_and_refuse_duplicate_default_names() {
    let (_dir, source) = with_metadata(
        vec![floats("right.Z", [3.; 8]), floats("left.Z", [9.; 8])],
        |file| {
            attribute(
                file,
                "multiView",
                "stringvector",
                b"\x05\0\0\0right\x04\0\0\0left",
            )
        },
    );
    assert_eq!(
        source.plan(PlaneKind::Depth).unwrap().decode(|| false).unwrap()[4][0],
        3.
    );
    let (_dir, source) = stereo(vec![floats("Z", [5.; 8]), floats("right.Z", [4.; 8])]);
    assert_eq!(
        source.plan(PlaneKind::Depth).unwrap().decode(|| false).unwrap()[4][0],
        5.
    );
    let (_dir, source) = stereo(vec![floats("Z", [5.; 8]), floats("left.Z", [4.; 8])]);
    assert!(matches!(
        source.plan(PlaneKind::Depth),
        Err(NativePlaneError::Ambiguous("Z"))
    ));
}
