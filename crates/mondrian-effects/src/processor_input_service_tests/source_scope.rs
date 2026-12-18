use super::*;

#[test]
fn immutable_source_scope_restores_on_result_error_and_unwind_without_payload_copy() {
    let outer = Arc::new(String::from("original source semantics"));
    let inner = Arc::new(String::from("nested source semantics"));
    let mut control = EffectProcessorControl::uncancelled();
    assert!(!control.has_input_scope());
    control.with_input_scope(outer.clone(), |control| {
        assert!(Arc::ptr_eq(
            &outer,
            &control.input_scope::<String>().unwrap()
        ));
        assert!(control.has_input_scope());
        assert!(control.input_scope::<usize>().is_none());
        let error = control.with_input_scope(inner.clone(), |control| {
            assert!(Arc::ptr_eq(
                &inner,
                &control.input_scope::<String>().unwrap()
            ));
            Err::<(), _>("source unavailable")
        });
        assert_eq!(error, Err("source unavailable"));
        assert!(Arc::ptr_eq(
            &outer,
            &control.input_scope::<String>().unwrap()
        ));
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            control.with_input_scope(inner.clone(), |_| panic!("nested host work"));
        }));
        assert!(panic.is_err());
        assert!(Arc::ptr_eq(
            &outer,
            &control.input_scope::<String>().unwrap()
        ));
    });
    assert!(!control.has_input_scope());
    assert_eq!(Arc::strong_count(&outer), 1);
    assert_eq!(Arc::strong_count(&inner), 1);
}

struct NoRequests;
impl EffectProcessorInputService for NoRequests {
    fn prepare_input(
        &mut self,
        _: &CompiledEffectStageBinding,
        _: EffectProcessorInputRequest,
        _: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        panic!("scope forwarding must not invoke source preparation");
    }
}

#[test]
fn source_scope_crosses_capability_loans_without_replacing_sticky_owner_stop() {
    let scope = Arc::new(String::from("frozen source plan"));
    let canceled = std::cell::Cell::new(false);
    let mut checkpoint = || canceled.get().then_some(EffectProcessorStopReason::Canceled);
    let mut control = EffectProcessorControl::new(&mut checkpoint);
    let mut source = NoRequests;
    let mut domain = |_: &mut [[f32; 4]], _: EffectDomainTransition| Ok(());
    control.with_input_scope(scope.clone(), |control| {
        control.with_borrowed_input_service(&mut source, |control| {
            control.with_borrowed_domain_processor(&mut domain, |control| {
                assert!(control.uses_input_service());
                assert!(control.resolves_domain_processor());
                assert!(Arc::ptr_eq(
                    &scope,
                    &control.input_scope::<String>().unwrap()
                ));
                canceled.set(true);
                assert!(control.check().is_err());
            });
            assert!(Arc::ptr_eq(
                &scope,
                &control.input_scope::<String>().unwrap()
            ));
            assert_eq!(
                control.stop_reason(),
                Some(EffectProcessorStopReason::Canceled)
            );
        });
        assert!(Arc::ptr_eq(
            &scope,
            &control.input_scope::<String>().unwrap()
        ));
    });
    assert!(!control.has_input_scope());
    assert!(!control.uses_input_service());
    assert_eq!(
        control.stop_reason(),
        Some(EffectProcessorStopReason::Canceled)
    );
    assert_eq!(Arc::strong_count(&scope), 1);
}

#[test]
fn pass_raster_is_borrowed_only_by_its_original_scope() {
    let owner = Arc::new(String::from("adjustment"));
    let other = Arc::new(owner.as_ref().clone());
    let input = frame();
    let pixels = input.pixels().as_ptr();
    let mut control = EffectProcessorControl::uncancelled();
    let mut source = NoRequests;
    control.with_input_scope(owner.clone(), |control| {
        assert!(control.input_scope_raster(&owner).is_none());
        control.with_pass_input(input.view(), |control| {
            control.with_borrowed_input_service(&mut source, |control| {
                let raster = control.input_scope_raster(&owner).expect("current pass");
                assert_eq!(raster.pixels().as_ptr(), pixels);
                assert!(control.input_scope_raster(&other).is_none());
                control.with_input_scope(owner.clone(), |control| {
                    assert_eq!(
                        control.input_scope_raster(&owner).unwrap().pixels().as_ptr(),
                        pixels
                    );
                });
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    control.with_input_scope(other.clone(), |control| {
                        assert!(control.input_scope_raster(&owner).is_none());
                        assert!(control.input_scope_raster(&other).is_none());
                        panic!("nested source failed")
                    });
                }));
                assert!(result.is_err());
                assert_eq!(
                    control.input_scope_raster(&owner).unwrap().pixels().as_ptr(),
                    pixels
                );
            });
        });
        assert!(control.input_scope_raster(&owner).is_none());
    });
}

#[test]
fn source_scope_is_restored_before_temporary_host_payload_destruction() {
    struct PanickingDrop;
    impl Drop for PanickingDrop {
        fn drop(&mut self) {
            panic!("host scope destructor");
        }
    }
    let original = Arc::new(String::from("original"));
    let mut control = EffectProcessorControl::uncancelled();
    control.with_input_scope(original.clone(), |control| {
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            control.with_input_scope(Arc::new(PanickingDrop), |_| ());
        }));
        assert!(panic.is_err());
        assert!(Arc::ptr_eq(
            &original,
            &control.input_scope::<String>().unwrap()
        ));
    });
    assert!(!control.has_input_scope());
    assert_eq!(Arc::strong_count(&original), 1);
}
