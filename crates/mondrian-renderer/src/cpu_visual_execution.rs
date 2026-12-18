//! Owner-local parallel and runtime-vectorized CPU visual kernels.
//!
//! This Module deliberately keeps Rayon behind the renderer Interface. Preview
//! and Export owners each retain one bounded pool through their
//! `TimelineCompositeScratch`; no work enters Rayon's process-global pool.

use crate::timeline_composite::TimelineCpuExecutionPolicy;
use pulp::{Arch, Simd, WithSimd};
use rayon::prelude::*;
use std::num::NonZeroUsize;
use std::sync::{Arc, OnceLock};

const DEFAULT_SIMD_PIXEL_THRESHOLD: usize = 4 * 1024;
pub(crate) const MAX_OWNER_WORKERS: usize = 8;

fn source_color_partitions(
    pixels: usize,
    lanes: usize,
    pool_width: usize,
    policy: TimelineCpuExecutionPolicy,
) -> usize {
    // A borrowed input can use only the lanes left by the native callback.
    // Each runnable partition can occupy one worker, so only a full owner
    // may offer extra work for faster cores to steal.
    if lanes < pool_width || pool_width <= 1 || pixels < policy.parallel_pixel_threshold() {
        return lanes.min(pool_width);
    }
    // Amortize each CPU processor acquisition and bound the partition list
    // even for UHD+ frames. Core retains the exact OCIO tile boundaries.
    (pixels / 8192).clamp(pool_width, pool_width * 12)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CpuVisualKernelEvidence {
    pub(crate) parallel_dispatches: u64,
    pub(crate) runtime_vectorized_pixels: u64,
}

pub(crate) struct CpuVisualExecutionSession {
    lease: TimelineCpuVisualExecutionLease,
}

/// Read-only execution resources loaned by a compositor owner for frame work.
/// Clones share the same lazy pool and frozen policy. They cannot reconfigure
/// that owner or create an independent worker budget. Work must retain the
/// original frame attempt's cancellation/generation authority separately.
#[derive(Clone)]
pub struct TimelineCpuVisualExecutionLease {
    resources: Arc<CpuVisualExecutionResources>,
    parallel_dispatch: bool,
}

struct CpuVisualExecutionResources {
    pool: OnceLock<Option<rayon::ThreadPool>>,
    policy: TimelineCpuExecutionPolicy,
    simd_pixel_threshold: usize,
}

impl Default for CpuVisualExecutionSession {
    fn default() -> Self {
        Self {
            lease: TimelineCpuVisualExecutionLease::new(TimelineCpuExecutionPolicy::default()),
        }
    }
}

impl CpuVisualExecutionSession {
    pub(crate) fn reconfigure(&mut self, policy: TimelineCpuExecutionPolicy) {
        self.lease = TimelineCpuVisualExecutionLease::new(policy);
    }

    pub(crate) fn lease(&self) -> TimelineCpuVisualExecutionLease {
        self.lease.clone()
    }

    pub(crate) fn lease_ref(&self) -> &TimelineCpuVisualExecutionLease {
        &self.lease
    }

    pub(crate) fn color_workers(&self) -> (TimelineCpuVisualExecutionLease, usize) {
        (self.lease(), self.lease.resources.policy.worker_threads())
    }
}

impl TimelineCpuVisualExecutionLease {
    fn new(policy: TimelineCpuExecutionPolicy) -> Self {
        Self {
            parallel_dispatch: true,
            resources: Arc::new(CpuVisualExecutionResources {
                pool: OnceLock::new(),
                policy,
                simd_pixel_threshold: DEFAULT_SIMD_PIXEL_THRESHOLD,
            }),
        }
    }

    pub(crate) fn processor_parallelism(&self) -> NonZeroUsize {
        if self.parallel_dispatch {
            self.resources.policy.processor_threads()
        } else {
            NonZeroUsize::MIN
        }
    }

    // The original plugin is waiting for the borrowed input in one callback
    // lane. Run its input kernels inline while other callback lanes may run.
    pub(crate) fn inline_input_work(&self) -> Self {
        Self {
            resources: Arc::clone(&self.resources),
            parallel_dispatch: false,
        }
    }

    /// A processor may still be running callbacks while waiting for a source.
    /// Use only lanes outside its entire grant for static input conversion.
    /// Neither the original color session nor its mutable processors are borrowed.
    pub fn processor_input_color_session(&self) -> crate::RenderCpuColorExecutionSession {
        let mut session = crate::RenderCpuColorExecutionSession::new(0);
        let policy = self.resources.policy;
        let spare = policy.worker_threads().saturating_sub(policy.processor_threads().get());
        if self.parallel_dispatch && spare > 1 {
            session.input_workers = Some((self.clone(), spare));
        }
        session
    }

    fn ensure_pool(&self) -> Option<&rayon::ThreadPool> {
        if !self.parallel_dispatch || self.resources.policy.worker_threads() == 1 {
            return None;
        }
        self.resources
            .pool
            .get_or_init(|| {
                rayon::ThreadPoolBuilder::new()
                    .num_threads(self.resources.policy.worker_threads())
                    .thread_name(|index| format!("mondrian-cpu-visual-{index}"))
                    .build()
                    .ok()
            })
            .as_ref()
    }

    pub(crate) fn convert_source_color(
        &self,
        lanes: usize,
        session: &mut mondrian_core::OcioCpuProcessorSession,
        engine: &mondrian_core::ColorEngine,
        data: &mut [f32],
        src: mondrian_core::OcioColorSpaceIdentity,
        dst: mondrian_core::OcioColorSpaceIdentity,
    ) -> Result<(), String> {
        let pixels = data.len() / 4;
        if pixels >= self.resources.policy.source_color_pixel_threshold()
            && let Some(pool) = self.ensure_pool()
        {
            return session.convert_identity_float_partitioned(
                engine,
                data,
                src,
                dst,
                source_color_partitions(
                    pixels,
                    lanes,
                    pool.current_num_threads(),
                    self.resources.policy,
                ),
                |parts| pool.install(|| parts.par_iter_mut().for_each(|part| part.execute())),
            );
        }
        session.convert_identity_float(engine, data, src, dst)
    }

    /// Pull independent frame items on demand, without buffering batches.
    /// The iterator may advance on any worker. Completion order and which
    /// concurrent error wins are unspecified. All work settles before return.
    /// Use `try_for_each_ordered` for writes and other ordered side effects.
    pub fn try_for_each_unordered<I, E>(
        &self,
        frame_pixels: usize,
        mut items: I,
        compute: impl Fn(I::Item) -> Result<(), E> + Send + Sync,
    ) -> Result<(), E>
    where
        I: Iterator + Send,
        I::Item: Send,
        E: Send,
    {
        if frame_pixels >= self.resources.policy.parallel_pixel_threshold()
            && let Some(pool) = self.ensure_pool()
        {
            pool.install(|| items.par_bridge().try_for_each(compute))
        } else {
            items.try_for_each(compute)
        }
    }

    /// Compute independent pieces of one frame on the owner's existing pool
    /// and consume results in input order on the calling thread.
    ///
    /// Each batch holds at most one item per admitted worker. A batch
    /// settles before any result is consumed or the next batch is admitted.
    pub fn try_for_each_ordered<I, T, E>(
        &self,
        frame_pixels: usize,
        items: I,
        compute: impl Fn(I::Item) -> Result<T, E> + Send + Sync,
        mut consume: impl FnMut(T) -> Result<(), E>,
    ) -> Result<(), E>
    where
        I: IntoIterator,
        I::Item: Send,
        T: Send,
        E: Send,
    {
        let mut items = items.into_iter();
        if frame_pixels >= self.resources.policy.parallel_pixel_threshold()
            && let Some(pool) = self.ensure_pool()
        {
            let batch_size = pool.current_num_threads();
            loop {
                let batch: Vec<_> = items.by_ref().take(batch_size).collect();
                if batch.is_empty() {
                    break;
                }
                let results: Vec<_> =
                    pool.install(|| batch.into_par_iter().map(&compute).collect());
                for result in results {
                    consume(result?)?;
                }
            }
        } else {
            for item in items {
                consume(compute(item)?)?;
            }
        }
        Ok(())
    }

    pub(crate) fn blend_normal_full_frame(
        &self,
        destination: &mut [[f32; 4]],
        source: &[[f32; 4]],
        opacity: f32,
    ) -> CpuVisualKernelEvidence {
        debug_assert_eq!(destination.len(), source.len());
        if destination.len() >= self.resources.policy.parallel_pixel_threshold()
            && let Some(pool) = self.ensure_pool()
        {
            let chunk_pixels = parallel_chunk_pixels(destination.len(), pool.current_num_threads());
            pool.install(|| {
                destination
                    .par_chunks_mut(chunk_pixels)
                    .zip(source.par_chunks(chunk_pixels))
                    .for_each(|(destination, source)| {
                        blend_normal_scalar(destination, source, opacity);
                    });
            });
            return CpuVisualKernelEvidence {
                parallel_dispatches: 1,
                runtime_vectorized_pixels: 0,
            };
        }
        blend_normal_scalar(destination, source, opacity);
        CpuVisualKernelEvidence::default()
    }

    pub(crate) fn cross_dissolve(
        &self,
        output: &mut [[f32; 4]],
        left: &[[f32; 4]],
        right: &[[f32; 4]],
        progress: f32,
    ) -> CpuVisualKernelEvidence {
        debug_assert_eq!(output.len(), left.len());
        debug_assert_eq!(output.len(), right.len());
        let progress = progress.clamp(0.0, 1.0);
        let arch = Arch::new();
        let vectorized = !matches!(arch, Arch::Scalar)
            && progress.is_finite()
            && output.len() >= self.resources.simd_pixel_threshold
            && left.iter().all(|pixel| pixel[3] == 1.0)
            && right.iter().all(|pixel| pixel[3] == 1.0);
        if output.len() >= self.resources.policy.parallel_pixel_threshold()
            && let Some(pool) = self.ensure_pool()
        {
            let chunk_pixels = parallel_chunk_pixels(output.len(), pool.current_num_threads());
            pool.install(|| {
                output
                    .par_chunks_mut(chunk_pixels)
                    .zip(left.par_chunks(chunk_pixels))
                    .zip(right.par_chunks(chunk_pixels))
                    .for_each(|((output, left), right)| {
                        cross_dissolve_chunk(arch, output, left, right, progress, vectorized);
                    });
            });
            return CpuVisualKernelEvidence {
                parallel_dispatches: 1,
                runtime_vectorized_pixels: if vectorized { output.len() as u64 } else { 0 },
            };
        }
        cross_dissolve_chunk(arch, output, left, right, progress, vectorized);
        CpuVisualKernelEvidence {
            parallel_dispatches: 0,
            runtime_vectorized_pixels: if vectorized { output.len() as u64 } else { 0 },
        }
    }
}

fn parallel_chunk_pixels(pixel_count: usize, workers: usize) -> usize {
    pixel_count.div_ceil(workers.saturating_mul(4).max(1)).max(1024)
}

fn blend_normal_scalar(destination: &mut [[f32; 4]], source: &[[f32; 4]], opacity: f32) {
    for (destination, source) in destination.iter_mut().zip(source) {
        *destination = blend_normal_pixel(*destination, *source, opacity);
    }
}

#[inline]
pub(crate) fn blend_normal_pixel(base: [f32; 4], blend: [f32; 4], opacity: f32) -> [f32; 4] {
    let base_alpha = base[3].clamp(0.0, 1.0);
    let blend_alpha = (blend[3] * opacity).clamp(0.0, 1.0);
    if !mondrian_effects::has_positive_coverage(blend_alpha) {
        return base;
    }
    if !mondrian_effects::has_positive_coverage(base_alpha) {
        return [blend[0], blend[1], blend[2], blend_alpha];
    }

    let inverse_blend_alpha = 1.0 - blend_alpha;
    let output_alpha = blend_alpha + base_alpha * inverse_blend_alpha;
    if !mondrian_effects::has_positive_coverage(output_alpha) {
        return [0.0; 4];
    }
    let base_weight = base_alpha * inverse_blend_alpha;
    [
        (blend[0] * blend_alpha + base[0] * base_weight) / output_alpha,
        (blend[1] * blend_alpha + base[1] * base_weight) / output_alpha,
        (blend[2] * blend_alpha + base[2] * base_weight) / output_alpha,
        output_alpha,
    ]
}

fn cross_dissolve_chunk(
    arch: Arch,
    output: &mut [[f32; 4]],
    left: &[[f32; 4]],
    right: &[[f32; 4]],
    progress: f32,
    vectorized: bool,
) {
    if vectorized {
        arch.dispatch(OpaqueCrossDissolve {
            output: output.as_flattened_mut(),
            left: left.as_flattened(),
            right: right.as_flattened(),
            progress,
        });
    } else {
        for ((output, left), right) in output.iter_mut().zip(left).zip(right) {
            *output = mondrian_effects::mix_straight_rgba(*left, *right, progress);
        }
    }
}

struct OpaqueCrossDissolve<'a> {
    output: &'a mut [f32],
    left: &'a [f32],
    right: &'a [f32],
    progress: f32,
}

impl WithSimd for OpaqueCrossDissolve<'_> {
    type Output = ();

    #[inline(always)]
    fn with_simd<S: Simd>(self, simd: S) {
        let (output, output_tail) = S::as_mut_simd_f32s(self.output);
        let (left, left_tail) = S::as_simd_f32s(self.left);
        let (right, right_tail) = S::as_simd_f32s(self.right);
        let right_weight = simd.splat_f32s(self.progress);
        let left_weight = simd.splat_f32s(1.0 - self.progress);
        for ((output, left), right) in output.iter_mut().zip(left).zip(right) {
            *output = simd.add_f32s(
                simd.mul_f32s(*left, left_weight),
                simd.mul_f32s(*right, right_weight),
            );
        }
        for ((output, left), right) in output_tail.iter_mut().zip(left_tail).zip(right_tail) {
            *output = *left * (1.0 - self.progress) + *right * self.progress;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_work_settles_the_admitted_batch_before_refusing_more() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let lease = TimelineCpuVisualExecutionLease::new(TimelineCpuExecutionPolicy::new(2, 1));
        let caller = std::thread::current().id();
        let computed = AtomicUsize::new(0);
        let mut consumed = Vec::new();
        let result = lease.try_for_each_ordered(
            4,
            0..4,
            |index| {
                assert_ne!(std::thread::current().id(), caller);
                computed.fetch_add(1, Ordering::Relaxed);
                Ok(index)
            },
            |index| {
                assert_eq!(std::thread::current().id(), caller);
                if index == 1 {
                    return Err("stop");
                }
                consumed.push(index);
                Ok(())
            },
        );
        assert_eq!(result, Err("stop"));
        assert_eq!(consumed, [0]);
        assert_eq!(computed.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn unordered_items_stay_within_the_lease_and_settle_on_error() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let caller = std::thread::current().id();
        for workers in [1, 2] {
            let policy = TimelineCpuExecutionPolicy::new(workers, 1);
            let lease = TimelineCpuVisualExecutionLease::new(policy);
            let pending = AtomicUsize::new(0);
            let seen = [const { AtomicUsize::new(0) }; 13];
            let items = || {
                (0..seen.len()).inspect(|_| {
                    assert!(pending.fetch_add(1, Ordering::Relaxed) < workers);
                })
            };
            lease
                .try_for_each_unordered(4, items(), |index| {
                    assert_eq!(std::thread::current().id() == caller, workers == 1);
                    seen[index].fetch_add(1, Ordering::Relaxed);
                    pending.fetch_sub(1, Ordering::Relaxed);
                    Ok::<_, ()>(())
                })
                .unwrap();
            assert!(seen.iter().all(|count| count.load(Ordering::Relaxed) == 1));
            let result = lease.try_for_each_unordered(4, items(), |_| {
                pending.fetch_sub(1, Ordering::Relaxed);
                Err("decode failed")
            });
            assert_eq!(result, Err("decode failed"));
            assert_eq!(pending.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn only_full_color_grants_can_offer_extra_partitions() {
        let policy = TimelineCpuExecutionPolicy::for_available_parallelism(MAX_OWNER_WORKERS + 1);
        let partitions =
            |pixels, grant, width| source_color_partitions(pixels, grant, width, policy);
        for width in 2..=MAX_OWNER_WORKERS {
            for grant in 1..width {
                assert_eq!(partitions(usize::MAX, grant, width), grant);
            }
            assert_eq!(
                partitions(policy.parallel_pixel_threshold() - 1, width, width),
                width
            );
            let limit = partitions(usize::MAX, width, width);
            assert!(limit > width);
            assert_eq!(partitions(usize::MAX / 2, width, width), limit);
        }
        assert_eq!(partitions(usize::MAX, 1, 1), 1);
    }

    #[test]
    fn source_conversion_follows_the_current_compositor_pool_and_inline_limit() {
        use mondrian_core::{ColorEngine, ColorSpace, OcioColorSpaceIdentity, WorkingColorSpace};

        let mut scratch = crate::TimelineCompositeScratch::default();
        let engine = ColorEngine::mondrian_standard();
        let src = OcioColorSpaceIdentity::Color(ColorSpace::Rec709);
        let dst = OcioColorSpaceIdentity::Working(WorkingColorSpace::LinearRec709);
        let pixels = 8193;
        let standard = TimelineCpuExecutionPolicy::for_available_parallelism(4);
        for (pixels, policy, parallel) in [
            (pixels, TimelineCpuExecutionPolicy::new(3, pixels), true),
            (pixels, TimelineCpuExecutionPolicy::new(1, 1), false),
            (
                pixels,
                TimelineCpuExecutionPolicy::new(2, pixels + 1),
                false,
            ),
            (320 * 180, standard, true),
            (1280 * 720 + 1, standard, true),
            (standard.source_color_pixel_threshold() - 1, standard, false),
        ] {
            let original: Vec<_> = (0..pixels)
                .flat_map(|i| {
                    let v = i as f32 / pixels as f32;
                    [v, 1.0 - v, -v, v]
                })
                .collect();
            let mut expected = original.clone();
            crate::RenderCpuColorExecutionSession::new(0)
                .convert_identity_float_for_renderer(&engine, &mut expected, src, dst)
                .unwrap();
            scratch.reconfigure_cpu_execution(policy);
            let lease = scratch.cpu_visual_execution_lease();
            let mut actual = original.clone();
            scratch
                .color_execution_mut()
                .convert_identity_float_for_renderer(&engine, &mut actual, src, dst)
                .unwrap();
            assert_eq!(
                lease.resources.pool.get().is_some_and(Option::is_some),
                parallel
            );
            assert!(actual.iter().zip(&expected).all(|(a, b)| a.to_bits() == b.to_bits()));
            assert!(lease.inline_input_work().ensure_pool().is_none());
        }
    }

    #[test]
    fn borrowed_source_color_uses_only_unreserved_lanes_and_keeps_serial_pixels() {
        use mondrian_core::{ColorEngine, ColorSpace, OcioColorSpaceIdentity, WorkingColorSpace};

        let engine = ColorEngine::mondrian_standard();
        let src = OcioColorSpaceIdentity::Color(ColorSpace::Rec709);
        let dst = OcioColorSpaceIdentity::Working(WorkingColorSpace::LinearRec709);
        let pixels = 320 * 180 + 1;
        let original: Vec<_> = (0..pixels)
            .flat_map(|i| {
                let v = i as f32 / pixels as f32;
                [v, 1.25 - v, -v, v]
            })
            .collect();
        let mut serial = original.clone();
        mondrian_core::OcioCpuProcessorSession::new(0)
            .convert_identity_float(&engine, &mut serial, src, dst)
            .unwrap();
        for (workers, reserved, spare) in [(4, 4, 0), (4, 3, 1), (5, 3, 2), (8, 4, 4)] {
            let policy = TimelineCpuExecutionPolicy::new(workers, 1)
                .with_processor_thread_limit(NonZeroUsize::new(reserved).unwrap());
            let lease = TimelineCpuVisualExecutionLease::new(policy);
            let mut session = lease.processor_input_color_session();
            assert_eq!(
                session.input_workers.as_ref().map(|(_, lanes)| *lanes),
                (spare > 1).then_some(spare)
            );
            assert!(lease
                .inline_input_work()
                .processor_input_color_session()
                .input_workers
                .is_none());
            assert!(lease.resources.pool.get().is_none());
            let mut actual = original.clone();
            session
                .convert_identity_float_for_renderer(&engine, &mut actual, src, dst)
                .unwrap();
            assert_eq!(
                lease.resources.pool.get().is_some_and(Option::is_some),
                spare > 1
            );
            assert!(actual.iter().zip(&serial).all(|(a, b)| a.to_bits() == b.to_bits()));
            assert_eq!(lease.processor_parallelism().get(), reserved);
        }
    }

    #[test]
    fn limiting_workers_preserves_input_dispatch_and_processor_limits() {
        let policy = TimelineCpuExecutionPolicy::for_available_parallelism(8)
            .with_processor_thread_limit(NonZeroUsize::MIN);
        let lane = policy.with_worker_limit(3);
        assert_eq!(lane.worker_threads(), 3);
        assert_eq!(lane.processor_threads(), NonZeroUsize::MIN);
        assert_eq!(
            lane.source_color_pixel_threshold(),
            policy.source_color_pixel_threshold()
        );
        assert_eq!(
            lane.parallel_pixel_threshold(),
            policy.parallel_pixel_threshold()
        );
        assert_eq!(lane.with_worker_limit(usize::MAX), lane);
        let serial = TimelineCpuExecutionPolicy::new(4, 9).with_worker_limit(0);
        assert_eq!(serial, TimelineCpuExecutionPolicy::new(1, 9));
    }

    #[test]
    fn input_leases_use_the_same_lazy_pool_and_canonical_pixels() {
        let mut owner = CpuVisualExecutionSession::default();
        owner.reconfigure(
            TimelineCpuExecutionPolicy::new(2, 1).with_processor_thread_limit(NonZeroUsize::MIN),
        );
        let first = owner.lease();
        let second = owner.lease();
        assert_eq!(first.processor_parallelism(), NonZeroUsize::MIN);
        assert!(Arc::ptr_eq(&first.resources, &second.resources));
        assert!(
            first.resources.pool.get().is_none(),
            "loaning resources does no worker work"
        );
        let left = vec![[0.25, -0.5, 1.5, 0.75]; 3073];
        let right = vec![[1.5, 0.5, -0.25, 0.25]; left.len()];
        let expected = left
            .iter()
            .zip(&right)
            .map(|(a, b)| mondrian_effects::mix_straight_rgba(*a, *b, 0.37))
            .collect::<Vec<_>>();
        std::thread::scope(|scope| {
            let tasks = [&first, &second].map(|lease| {
                let (left, right, expected) = (&left, &right, &expected);
                scope.spawn(move || {
                    let mut output = vec![[0.0; 4]; left.len()];
                    assert_eq!(
                        lease.cross_dissolve(&mut output, left, right, 0.37).parallel_dispatches,
                        1
                    );
                    assert_eq!(&output, expected);
                    lease.ensure_pool().unwrap() as *const rayon::ThreadPool as usize
                })
            });
            let [a, b] = tasks.map(|task| task.join().unwrap());
            assert_eq!(a, b, "concurrent loans initialize exactly the same pool");
        });
        let pool = first.ensure_pool().unwrap();
        assert_eq!(pool.current_num_threads(), 2);
        assert!(std::ptr::eq(pool, owner.lease.ensure_pool().unwrap()));
    }

    #[test]
    fn reconfiguration_retires_the_owner_without_mutating_an_admitted_lease() {
        let mut owner = CpuVisualExecutionSession::default();
        owner.reconfigure(TimelineCpuExecutionPolicy::new(2, 1));
        let admitted = owner.lease();
        let weak = Arc::downgrade(&admitted.resources);
        let old_pool = admitted.ensure_pool().unwrap() as *const rayon::ThreadPool;
        owner.reconfigure(TimelineCpuExecutionPolicy::new(1, 7));
        let next = owner.lease();
        assert!(!Arc::ptr_eq(&admitted.resources, &next.resources));
        assert_eq!(
            admitted.ensure_pool().unwrap() as *const rayon::ThreadPool,
            old_pool
        );
        assert_eq!(admitted.resources.policy.worker_threads(), 2);
        assert_eq!(next.resources.policy.worker_threads(), 1);
        assert_eq!(admitted.processor_parallelism().get(), 2);
        assert_eq!(next.processor_parallelism(), NonZeroUsize::MIN);
        assert!(next.ensure_pool().is_none());
        let source = vec![[0.5, 1.5, -0.25, 0.5]; 37];
        let mut old = vec![[0.0; 4]; source.len()];
        let mut new = old.clone();
        assert_eq!(
            admitted.blend_normal_full_frame(&mut old, &source, 0.75).parallel_dispatches,
            1
        );
        assert_eq!(
            next.blend_normal_full_frame(&mut new, &source, 0.75).parallel_dispatches,
            0
        );
        assert_eq!(old, new);
        drop(owner);
        assert!(
            weak.upgrade().is_some(),
            "input retains only its admitted resources"
        );
        drop(admitted);
        assert!(weak.upgrade().is_none(), "last loan releases the old pool");
    }

    #[test]
    fn runtime_vectorized_opaque_dissolve_matches_canonical_scalar() {
        let left = (0..4103)
            .map(|index| [index as f32 * 0.0001, -0.25, 1.5, 1.0])
            .collect::<Vec<_>>();
        let right = (0..4103)
            .map(|index| [1.0 - index as f32 * 0.00003, 0.75, -0.5, 1.0])
            .collect::<Vec<_>>();
        let mut expected = vec![[0.0; 4]; left.len()];
        for ((output, left), right) in expected.iter_mut().zip(&left).zip(&right) {
            *output = mondrian_effects::mix_straight_rgba(*left, *right, 0.37);
        }
        let mut actual = vec![[0.0; 4]; left.len()];
        cross_dissolve_chunk(Arch::new(), &mut actual, &left, &right, 0.37, true);
        for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
            for channel in 0..4 {
                assert!(
                    (actual[channel] - expected[channel]).abs() <= 1.0e-6,
                    "pixel {index} channel {channel}: actual={} expected={}",
                    actual[channel],
                    expected[channel]
                );
            }
        }
    }
}
