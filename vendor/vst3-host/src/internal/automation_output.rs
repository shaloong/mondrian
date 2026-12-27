//! Native output parameter queues with one bounded, process-scoped point arena.
//!
//! Each prebuilt COM queue addresses a lane in the arena. Appending ordered
//! points is constant time, including when the plugin interleaves many lanes.
//! Retained COM references remain valid after processing but expose no points.

use crate::{
    audio::processing_resources::{add, array, mul},
    error::{Error, NativeOutputError, Result},
    host_storage::{HostStorageError, HostStorageRef, HostStorageVisitor},
};
use crossbeam_queue::ArrayQueue;
use std::sync::{
    atomic::{AtomicBool, AtomicU8, Ordering},
    Arc, Mutex, MutexGuard, TryLockError,
};
use vst3::{
    Class, ComWrapper,
    Steinberg::{
        kResultFalse, kResultOk,
        Vst::{IParamValueQueue, IParamValueQueueTrait, IParameterChanges, IParameterChangesTrait},
    },
};

const NONE: usize = usize::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OutputBounds {
    lanes: usize,
    points: usize,
    max_frames: usize,
}

impl OutputBounds {
    pub fn new(lanes: usize, points: usize, max_frames: usize) -> Result<Self> {
        if lanes > points || points > i32::MAX as usize || max_frames > i32::MAX as usize {
            return Err(Error::NativeOutput(NativeOutputError::ParameterCapacity));
        }
        let bounds = Self {
            lanes,
            points,
            max_frames,
        };
        bounds.bytes()?;
        Ok(bounds)
    }

    pub fn bytes(self) -> Result<usize> {
        use super::automation_input::com_payload_bytes;
        add(
            add(array::<Point>(self.points)?, array::<Lane>(self.lanes)?)?,
            add(
                add(
                    mul(self.lanes, com_payload_bytes::<ValueQueue>()?)?,
                    array::<ComWrapper<ValueQueue>>(self.lanes)?,
                )?,
                add(
                    com_payload_bytes::<AutomationOutput>()?,
                    std::mem::size_of::<Window>(),
                )?,
            )?,
        )
    }
}

#[derive(Clone, Copy)]
struct Point {
    offset: i32,
    value: f64,
    next: usize,
}

struct Lane {
    id: u32,
    first: usize,
    last: usize,
    count: usize,
}

struct Storage {
    frames: usize,
    lanes: Vec<Lane>,
    points: Vec<Point>,
}

impl Storage {
    fn insert(&mut self, slot: usize, offset: i32, value: f64) -> Option<usize> {
        let lane = self.lanes.get(slot)?;
        let mut previous = NONE;
        let mut next = lane.first;
        let mut index = 0;
        // Native processors ordinarily append increasing sample offsets.
        // Preserve insertion order for equal offsets and support out-of-order
        // writes without moving other lanes' point storage.
        if lane.last != NONE && self.points[lane.last].offset <= offset {
            previous = lane.last;
            next = NONE;
            index = lane.count;
        } else {
            while next != NONE && self.points[next].offset <= offset {
                previous = next;
                next = self.points[next].next;
                index += 1;
            }
        }
        let node = self.points.len();
        self.points.push(Point {
            offset,
            value,
            next,
        });
        if previous == NONE {
            self.lanes[slot].first = node;
        } else {
            self.points[previous].next = node;
        }
        if next == NONE {
            self.lanes[slot].last = node;
        }
        self.lanes[slot].count += 1;
        Some(index)
    }

    fn point(&self, slot: usize, index: usize) -> Option<Point> {
        let lane = self.lanes.get(slot)?;
        if index >= lane.count {
            return None;
        }
        let mut node = lane.first;
        for _ in 0..index {
            node = self.points[node].next;
        }
        self.points.get(node).copied()
    }

    fn clear(&mut self) {
        self.points.clear();
        self.lanes.clear();
    }
}

#[repr(u8)]
enum Refusal {
    Capacity = 1,
    Invalid = 2,
    Busy = 3,
    Poisoned = 4,
}

struct Window {
    exposed: AtomicBool,
    refused: AtomicU8,
    bounds: OutputBounds,
    storage: Mutex<Storage>,
}

impl Window {
    fn lock(&self) -> std::result::Result<MutexGuard<'_, Storage>, NativeOutputError> {
        self.storage.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => NativeOutputError::StorageBusy,
            TryLockError::Poisoned(_) => NativeOutputError::StoragePoisoned,
        })
    }

    fn refuse(&self, reason: Refusal) {
        let _ = self
            .refused
            .compare_exchange(0, reason as u8, Ordering::AcqRel, Ordering::Relaxed);
    }

    fn callback(&self) -> Option<MutexGuard<'_, Storage>> {
        if !self.exposed.load(Ordering::Acquire) {
            return None;
        }
        match self.lock() {
            Ok(storage) if self.exposed.load(Ordering::Acquire) => Some(storage),
            Ok(_) => None,
            Err(NativeOutputError::StorageBusy) => {
                self.refuse(Refusal::Busy);
                None
            }
            Err(_) => {
                self.refuse(Refusal::Poisoned);
                None
            }
        }
    }

    fn refusal(&self) -> Option<NativeOutputError> {
        match self.refused.load(Ordering::Acquire) {
            0 => None,
            1 => Some(NativeOutputError::ParameterCapacity),
            2 => Some(NativeOutputError::ParameterRejected),
            3 => Some(NativeOutputError::StorageBusy),
            _ => Some(NativeOutputError::StoragePoisoned),
        }
    }
}

pub(crate) struct AutomationOutput {
    window: Arc<Window>,
    queues: Vec<ComWrapper<ValueQueue>>,
}

/// The SDK owner selected at setup. Bounded processing uses exactly one
/// prebuilt output owner; standalone callers without a resource request keep
/// the existing library behavior.
pub(super) enum NativeParameterOutput {
    Legacy(ComWrapper<super::com_implementations::ParameterChanges>),
    Prepared(ComWrapper<AutomationOutput>),
}

impl NativeParameterOutput {
    pub fn new(bounds: Option<OutputBounds>) -> Result<Self> {
        match bounds {
            Some(bounds) => Ok(Self::Prepared(AutomationOutput::new(bounds)?)),
            None => Ok(Self::Legacy(ComWrapper::new(
                super::com_implementations::ParameterChanges::default(),
            ))),
        }
    }
    pub fn as_ptr(&self) -> *mut IParameterChanges {
        match self {
            Self::Legacy(owner) => owner.as_com_ref::<IParameterChanges>().unwrap().as_ptr(),
            Self::Prepared(owner) => owner.as_com_ref::<IParameterChanges>().unwrap().as_ptr(),
        }
    }
    pub fn require_collected_output(&self) -> std::result::Result<(), NativeOutputError> {
        match self {
            Self::Legacy(owner) => owner.require_collected_output(),
            Self::Prepared(owner) => owner.require_collected(),
        }
    }
    pub fn prepare(&self, frames: usize) -> std::result::Result<(), NativeOutputError> {
        match self {
            Self::Legacy(owner) => {
                owner.clear_all();
                Ok(())
            }
            Self::Prepared(owner) => owner.prepare(frames),
        }
    }
    pub fn open(&self) {
        if let Self::Prepared(owner) = self {
            owner.open();
        }
    }
    pub fn close(&self) {
        if let Self::Prepared(owner) = self {
            owner.close();
        }
    }
    pub fn collect_process_output(
        &self,
        output: &ArrayQueue<(u32, f64)>,
        publish: bool,
    ) -> std::result::Result<(), NativeOutputError> {
        match self {
            Self::Legacy(owner) => owner.collect_process_output(output),
            Self::Prepared(owner) => owner.collect(output, publish),
        }
    }
    pub fn visit_owned_storage(
        &self,
        visitor: &mut dyn HostStorageVisitor,
    ) -> std::result::Result<(), HostStorageError> {
        match self {
            Self::Legacy(owner) => {
                visitor.visit(HostStorageRef::com(owner))?;
                owner.visit_owned_storage(visitor)
            }
            Self::Prepared(owner) => {
                visitor.visit(HostStorageRef::com(owner))?;
                owner.visit_owned_storage(visitor)
            }
        }
    }

    #[cfg(test)]
    pub(super) fn legacy(&self) -> &ComWrapper<super::com_implementations::ParameterChanges> {
        match self {
            Self::Legacy(owner) => owner,
            Self::Prepared(_) => panic!("fixture uses the standalone output owner"),
        }
    }
}

fn reserve<T>(count: usize) -> Result<Vec<T>> {
    let mut result = Vec::new();
    result
        .try_reserve_exact(count)
        .map_err(|_| Error::NativeOutput(NativeOutputError::ParameterCapacity))?;
    if result.capacity() > count {
        return Err(Error::NativeOutput(NativeOutputError::ParameterCapacity));
    }
    Ok(result)
}

impl AutomationOutput {
    pub fn new(bounds: OutputBounds) -> Result<ComWrapper<Self>> {
        let window = Arc::new(Window {
            exposed: AtomicBool::new(false),
            refused: AtomicU8::new(0),
            bounds,
            storage: Mutex::new(Storage {
                frames: 0,
                lanes: reserve(bounds.lanes)?,
                points: reserve(bounds.points)?,
            }),
        });
        // Some platform mutex implementations allocate their native backing
        // on first lock (Darwin). Initialize it on the control owner before
        // exposing the COM queues to the processor.
        drop(window.lock().map_err(Error::NativeOutput)?);
        let mut queues = reserve(bounds.lanes)?;
        for slot in 0..bounds.lanes {
            queues.push(ComWrapper::new(ValueQueue {
                slot,
                window: Arc::clone(&window),
            }));
        }
        Ok(ComWrapper::new(Self { window, queues }))
    }

    pub fn require_collected(&self) -> std::result::Result<(), NativeOutputError> {
        let storage = self.window.lock()?;
        if self.window.exposed.load(Ordering::Acquire)
            || !storage.lanes.is_empty()
            || !storage.points.is_empty()
        {
            return Err(NativeOutputError::Pending);
        }
        Ok(())
    }

    /// Admit the bounded write window before staging native input.
    pub fn prepare(&self, frames: usize) -> std::result::Result<(), NativeOutputError> {
        if frames > self.window.bounds.max_frames {
            return Err(NativeOutputError::ParameterCapacity);
        }
        let mut storage = self.window.lock()?;
        if self.window.exposed.load(Ordering::Acquire)
            || !storage.lanes.is_empty()
            || !storage.points.is_empty()
        {
            return Err(NativeOutputError::Pending);
        }
        storage.frames = frames;
        self.window.refused.store(0, Ordering::Release);
        Ok(())
    }

    pub fn open(&self) {
        self.window.exposed.store(true, Ordering::Release);
    }

    pub fn close(&self) {
        self.window.exposed.store(false, Ordering::Release);
    }

    /// Collect exactly the closed window. Failed native calls or rejected
    /// writes never publish partial parameter display feedback.
    pub fn collect(
        &self,
        output: &ArrayQueue<(u32, f64)>,
        publish: bool,
    ) -> std::result::Result<(), NativeOutputError> {
        if self.window.exposed.load(Ordering::Acquire) {
            return Err(NativeOutputError::Pending);
        }
        let mut storage = self.window.lock()?;
        let refusal = self.window.refusal();
        if publish && refusal.is_none() {
            // The native queue keeps every exact point during Process; the
            // display handoff only needs the last value of each active lane.
            for lane in &storage.lanes {
                if lane.last != NONE {
                    let point = storage.points[lane.last];
                    output.force_push((lane.id, point.value));
                }
            }
        }
        storage.clear();
        match refusal {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub fn visit_owned_storage(
        &self,
        visitor: &mut dyn HostStorageVisitor,
    ) -> std::result::Result<(), HostStorageError> {
        let storage = self
            .window
            .storage
            .try_lock()
            .map_err(|error| match error {
                TryLockError::WouldBlock => HostStorageError::NonExclusiveSharedOwner,
                TryLockError::Poisoned(_) => HostStorageError::PoisonedOwner,
            })?;
        visitor.visit(HostStorageRef::arc(&self.window))?;
        visitor.visit(HostStorageRef::vector(&storage.points)?)?;
        visitor.visit(HostStorageRef::vector(&storage.lanes)?)?;
        visitor.visit(HostStorageRef::vector(&self.queues)?)?;
        for queue in &self.queues {
            visitor.visit(HostStorageRef::com(queue))?;
        }
        Ok(())
    }
}

impl Class for AutomationOutput {
    type Interfaces = (IParameterChanges,);
}

impl IParameterChangesTrait for AutomationOutput {
    unsafe fn getParameterCount(&self) -> i32 {
        self.window
            .callback()
            .map_or(0, |storage| storage.lanes.len() as i32)
    }

    unsafe fn getParameterData(&self, index: i32) -> *mut IParamValueQueue {
        let Some(storage) = self.window.callback() else {
            return std::ptr::null_mut();
        };
        let Ok(index) = usize::try_from(index) else {
            return std::ptr::null_mut();
        };
        if index >= storage.lanes.len() {
            return std::ptr::null_mut();
        }
        self.queues[index]
            .as_com_ref::<IParamValueQueue>()
            .unwrap()
            .as_ptr()
    }

    unsafe fn addParameterData(&self, id: *const u32, index: *mut i32) -> *mut IParamValueQueue {
        let Some(mut storage) = self.window.callback() else {
            return std::ptr::null_mut();
        };
        let Some(id) = id.as_ref().copied().filter(|&id| id != u32::MAX) else {
            self.window.refuse(Refusal::Invalid);
            return std::ptr::null_mut();
        };
        let slot = match storage.lanes.iter().position(|lane| lane.id == id) {
            Some(slot) => slot,
            None => {
                if storage.lanes.len() == self.window.bounds.lanes {
                    self.window.refuse(Refusal::Capacity);
                    return std::ptr::null_mut();
                }
                let slot = storage.lanes.len();
                storage.lanes.push(Lane {
                    id,
                    first: NONE,
                    last: NONE,
                    count: 0,
                });
                slot
            }
        };
        if let Some(index) = index.as_mut() {
            *index = slot as i32;
        }
        self.queues[slot]
            .as_com_ref::<IParamValueQueue>()
            .unwrap()
            .as_ptr()
    }
}

struct ValueQueue {
    slot: usize,
    window: Arc<Window>,
}

impl Class for ValueQueue {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for ValueQueue {
    unsafe fn getParameterId(&self) -> u32 {
        self.window
            .callback()
            .and_then(|storage| storage.lanes.get(self.slot).map(|lane| lane.id))
            .unwrap_or(u32::MAX)
    }

    unsafe fn getPointCount(&self) -> i32 {
        self.window
            .callback()
            .and_then(|storage| storage.lanes.get(self.slot).map(|lane| lane.count as i32))
            .unwrap_or(0)
    }

    unsafe fn getPoint(&self, index: i32, offset: *mut i32, value: *mut f64) -> i32 {
        let Some(storage) = self.window.callback() else {
            return kResultFalse;
        };
        let Ok(index) = usize::try_from(index) else {
            return kResultFalse;
        };
        let Some(point) = storage.point(self.slot, index) else {
            return kResultFalse;
        };
        if offset.is_null() || value.is_null() {
            return kResultFalse;
        }
        *offset = point.offset;
        *value = point.value;
        kResultOk
    }

    unsafe fn addPoint(&self, offset: i32, value: f64, index: *mut i32) -> i32 {
        let Some(mut storage) = self.window.callback() else {
            return kResultFalse;
        };
        let valid_offset = usize::try_from(offset)
            .ok()
            .is_some_and(|offset| offset < storage.frames.max(1));
        if !valid_offset || !value.is_finite() || !(0.0..=1.0).contains(&value) {
            self.window.refuse(Refusal::Invalid);
            return kResultFalse;
        }
        if storage.points.len() == self.window.bounds.points {
            self.window.refuse(Refusal::Capacity);
            return kResultFalse;
        }
        let Some(position) = storage.insert(self.slot, offset, value) else {
            self.window.refuse(Refusal::Invalid);
            return kResultFalse;
        };
        if let Some(index) = index.as_mut() {
            *index = position as i32;
        }
        kResultOk
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::data_exchange::measure_host_allocator_operations_for_test;
    use vst3::ComRef;

    #[test]
    fn interleaved_native_output_retains_offsets_and_recycles_without_allocation() {
        let output = AutomationOutput::new(OutputBounds::new(2, 8, 4).unwrap()).unwrap();
        let feedback = ArrayQueue::new(8);
        let ((), operations) = measure_host_allocator_operations_for_test(|| {
            for _ in 0..2 {
                output.prepare(4).unwrap();
                output.open();
                unsafe {
                    let (mut left_index, mut right_index) = (-1, -1);
                    let left = ComRef::<IParamValueQueue>::from_raw(
                        output.addParameterData(&17, &mut left_index),
                    )
                    .unwrap();
                    let right = ComRef::<IParamValueQueue>::from_raw(
                        output.addParameterData(&24, &mut right_index),
                    )
                    .unwrap();
                    assert_eq!((left_index, right_index), (0, 1));
                    assert_eq!(
                        output.addParameterData(&17, std::ptr::null_mut()),
                        left.as_ptr()
                    );
                    assert_eq!(output.getParameterCount(), 2);
                    let mut index = -1;
                    for (queue, offset, value, expected) in [
                        (&left, 3, 0.75, 0),
                        (&right, 1, 0.125, 0),
                        (&left, 0, 0.25, 0),
                        (&right, 2, 0.5, 1),
                        (&left, 2, 0.625, 1),
                        (&left, 2, 0.875, 2),
                    ] {
                        assert_eq!(queue.addPoint(offset, value, &mut index), kResultOk);
                        assert_eq!(index, expected);
                    }
                    for (index, expected) in [
                        (0, (0, 0.25)),
                        (1, (2, 0.625)),
                        (2, (2, 0.875)),
                        (3, (3, 0.75)),
                    ] {
                        let (mut offset, mut value) = (-1, -1.0);
                        assert_eq!(left.getPoint(index, &mut offset, &mut value), kResultOk);
                        assert_eq!((offset, value), expected);
                    }
                    output.close();
                    assert_eq!(output.getParameterCount(), 0);
                    assert_eq!(left.getPointCount(), 0);
                    assert_eq!(left.addPoint(1, 0.5, &mut index), kResultFalse);
                }
                output.collect(&feedback, true).unwrap();
                for expected in [(17, 0.75), (24, 0.5)] {
                    assert_eq!(feedback.pop(), Some(expected));
                }
                assert!(feedback.is_empty());
            }
        });
        assert_eq!(operations, 0);
    }

    #[test]
    fn output_refusals_and_failed_calls_do_not_publish_partial_feedback() {
        let output = AutomationOutput::new(OutputBounds::new(1, 2, 4).unwrap()).unwrap();
        let feedback = ArrayQueue::new(4);
        for case in 0..5 {
            output.prepare(if case == 4 { 0 } else { 4 }).unwrap();
            output.open();
            unsafe {
                let queue = ComRef::<IParamValueQueue>::from_raw(
                    output.addParameterData(&17, std::ptr::null_mut()),
                )
                .unwrap();
                assert_eq!(queue.addPoint(0, 0.25, std::ptr::null_mut()), kResultOk);
                match case {
                    0 => assert!(output.addParameterData(&24, std::ptr::null_mut()).is_null()),
                    1 => {
                        assert_eq!(queue.addPoint(1, 0.75, std::ptr::null_mut()), kResultOk);
                        assert_eq!(queue.addPoint(2, 0.75, std::ptr::null_mut()), kResultFalse);
                    }
                    2 => assert_eq!(queue.addPoint(4, 0.75, std::ptr::null_mut()), kResultFalse),
                    3 => assert_eq!(
                        queue.addPoint(1, f64::NAN, std::ptr::null_mut()),
                        kResultFalse
                    ),
                    4 => assert_eq!(queue.getPointCount(), 1),
                    _ => unreachable!(),
                }
            }
            output.close();
            let result = output.collect(&feedback, case != 4);
            match case {
                0 | 1 => assert_eq!(result, Err(NativeOutputError::ParameterCapacity)),
                2 | 3 => assert_eq!(result, Err(NativeOutputError::ParameterRejected)),
                4 => assert_eq!(result, Ok(())),
                _ => unreachable!(),
            }
            assert!(feedback.is_empty());
            output.require_collected().unwrap();
        }
    }

    #[test]
    fn dense_output_points_interleave_lanes_with_fixed_host_storage() {
        let frames = 2_048;
        let output =
            AutomationOutput::new(OutputBounds::new(2, frames * 2, frames).unwrap()).unwrap();
        let feedback = ArrayQueue::new(2);
        let ((), operations) = measure_host_allocator_operations_for_test(|| {
            for _ in 0..3 {
                output.prepare(frames).unwrap();
                output.open();
                unsafe {
                    let first = ComRef::<IParamValueQueue>::from_raw(
                        output.addParameterData(&1, std::ptr::null_mut()),
                    )
                    .unwrap();
                    let second = ComRef::<IParamValueQueue>::from_raw(
                        output.addParameterData(&2, std::ptr::null_mut()),
                    )
                    .unwrap();
                    for offset in 0..frames as i32 {
                        assert_eq!(
                            first.addPoint(offset, 0.25, std::ptr::null_mut()),
                            kResultOk
                        );
                        assert_eq!(
                            second.addPoint(offset, 0.75, std::ptr::null_mut()),
                            kResultOk
                        );
                    }
                    assert_eq!(first.getPointCount(), frames as i32);
                    assert_eq!(second.getPointCount(), frames as i32);
                }
                output.close();
                output.collect(&feedback, true).unwrap();
                assert_eq!(feedback.pop(), Some((1, 0.25)));
                assert_eq!(feedback.pop(), Some((2, 0.75)));
            }
        });
        assert_eq!(operations, 0);
    }
}
