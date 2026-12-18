//! A single immutable validation chunk. The native dispatcher joins every
//! accepted lane before returning, even if one part rejects its samples.
use std::{
    ffi::c_void,
    sync::atomic::{AtomicUsize, Ordering},
};

unsafe extern "C" {
    fn mondrian_openfx_scan_source(
        scan: unsafe extern "C" fn(u32, u32, *mut c_void),
        context: *mut c_void,
    ) -> bool;
}

struct Scan<'a, P, F> {
    pixels: &'a [P],
    valid: &'a F,
    accepted: AtomicUsize,
}

impl<P: Sync, F: Fn(&[P]) -> bool + Sync> Scan<'_, P, F> {
    unsafe extern "C" fn lane(index: u32, width: u32, context: *mut c_void) {
        // SAFETY: only check supplies this pointer. Its shared borrow and the
        // mapped pixels outlive every lane. Only the atomic count is mutated.
        let scan = unsafe { &*context.cast::<Self>() };
        let part = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let n = scan.pixels.len();
            let start = n * index as usize / width as usize;
            let end = n * (index as usize + 1) / width as usize;
            (scan.valid)(&scan.pixels[start..end]).then_some(end - start)
        }));
        match part {
            Ok(Some(len)) => {
                scan.accepted.fetch_add(len, Ordering::Relaxed);
            }
            Ok(None) => {}
            // No unwind (including an unknown payload destructor) may cross
            // back into the suite. The missing samples fail the whole scan.
            Err(payload) => std::mem::forget(payload),
        }
    }
}

/// None leaves the caller responsible for checking every sample serially.
pub(super) fn check<P: Sync, F: Fn(&[P]) -> bool + Sync>(pixels: &[P], valid: &F) -> Option<bool> {
    let scan = Scan { pixels, valid, accepted: AtomicUsize::new(0) };
    // SAFETY: the synchronous dispatcher issues one call per index in
    // 0..width. The context never escapes, including on a declined batch.
    let ran = unsafe {
        mondrian_openfx_scan_source(
            Scan::<P, F>::lane,
            std::ptr::from_ref(&scan).cast_mut().cast(),
        )
    };
    ran.then(|| scan.accepted.load(Ordering::Relaxed) == pixels.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_action_never_supplies_a_validation_result() {
        assert_eq!(check(&[1u32], &|_| panic!("no action")), None);
    }

    #[test]
    fn split_scan_covers_each_sample_and_rejects_any_invalid_lane() {
        fn run<F: Fn(&[usize]) -> bool + Sync>(pixels: &[usize], width: u32, valid: &F) -> bool {
            let scan = Scan { pixels, valid, accepted: AtomicUsize::new(0) };
            for index in (0..width).rev() {
                // SAFETY: the same synchronous loan as the native batch.
                unsafe {
                    Scan::<usize, F>::lane(
                        index,
                        width,
                        std::ptr::from_ref(&scan).cast_mut().cast(),
                    );
                }
            }
            scan.accepted.into_inner() == pixels.len()
        }

        let pixels: Vec<_> = (0..17).collect();
        for width in 2..=crate::openfx_effect::OPENFX_CALLBACK_LIMIT.get() as u32 {
            for rejected in 0..=pixels.len() {
                let seen: Vec<_> = pixels.iter().map(|_| AtomicUsize::new(0)).collect();
                let accepted = run(&pixels, width, &|part| {
                    for &index in part {
                        seen[index].fetch_add(1, Ordering::Relaxed);
                    }
                    !part.contains(&rejected)
                });
                assert!(seen.into_iter().all(|count| count.into_inner() == 1));
                assert_eq!(accepted, rejected == pixels.len());
            }
        }
    }
}
