use super::*;

#[test]
fn native_plane_catalog_grant_counts_large_metadata_before_selection() {
    let extra = "q".repeat(80_000);
    let (_dir, source) = with_attributes(vec![floats("Z", [0.25; 8])], &[("comments", &extra)]);
    let bytes = source.catalog_bytes().unwrap();
    assert!(bytes > extra.len());
    assert!(
        matches!(PlaneCatalog::probe_with_budget(&source.path,source.revision,bytes-1),
    Err(PlaneError::Budget{required,available}) if required==bytes && available==bytes-1)
    );
    let catalog = PlaneCatalog::probe_with_budget(&source.path, source.revision, bytes).unwrap();
    assert_eq!(catalog.reservation_bytes(), bytes);
    let mut pool = NativePlaneCatalogs::<()>::default();
    let refused = pool.acquire(
        &source,
        |_, _| Err(NativePlaneError::WorkingSet),
        std::convert::identity,
    );
    assert!(matches!(refused, Err(NativePlaneError::WorkingSet)));
    assert_eq!(pool.reserved_bytes(), 0);
}

#[test]
fn native_plane_catalog_shares_within_revision_and_rejects_replaced_sources() {
    let (_dir, source) = original(vec![floats("Z", [1.; 8]), ("ObjectID", 0, [17; 8])]);
    let mut pool = NativePlaneCatalogs::<()>::default();
    let bytes = source.catalog_bytes().unwrap();
    let old = pool
        .acquire(
            &source,
            |n, total| {
                assert_eq!((n, total), (bytes, bytes));
                Ok(())
            },
            std::convert::identity,
        )
        .unwrap()
        .plan(PlaneKind::Depth, None)
        .unwrap();
    let second = pool
        .acquire(
            &source,
            |_, _| panic!("repeated directory charge"),
            std::convert::identity,
        )
        .unwrap()
        .plan(PlaneKind::ObjectId { coverage: false }, None)
        .unwrap();
    assert_eq!(second.decode(|| false).unwrap()[4], [17., 0., 1., 1.]);
    assert_eq!(pool.reserved_bytes(), bytes);
    let (_replacement, new) = original(vec![floats("Z", [2.; 8])]);
    std::fs::rename(&source.path, source.path.with_extension("old")).unwrap();
    std::fs::copy(&new.path, &source.path).unwrap();
    assert!(matches!(
        pool.acquire(
            &source,
            |_, _| panic!("stale catalog charged twice"),
            std::convert::identity
        ),
        Err(NativePlaneError::Media(PlaneError::SourceChanged))
    ));
    assert!(matches!(
        old.decode(|| false),
        Err(NativePlaneError::Media(PlaneError::SourceChanged))
    ));
    let revision = MediaFileFingerprint::capture(&source.path);
    let fresh = NativePlaneSource { revision, ..source };
    let expected = bytes + fresh.catalog_bytes().unwrap();
    let new = pool
        .acquire(
            &fresh,
            |_, total| {
                assert_eq!(total, expected);
                Ok(())
            },
            std::convert::identity,
        )
        .unwrap()
        .plan(PlaneKind::Depth, None)
        .unwrap();
    assert_eq!(new.decode(|| false).unwrap()[4], [2., 0., 0., 1.]);
    assert_eq!(pool.reserved_bytes(), expected);
}
