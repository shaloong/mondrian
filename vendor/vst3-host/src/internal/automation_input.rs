//! Prepared VST3 processor input for a bounded, possibly dense automation block.
//!
//! A retained native queue owns a reference to the shared backing.
//! COM readers see an empty view outside the Process call.

use crate::audio::processing_resources::{add, array, mul};
use crate::error::{Error, NativeParameterError, Result};
use crate::host_storage::{HostStorageError, HostStorageRef, HostStorageVisitor};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, RwLock, RwLockWriteGuard,
};
use vst3::Steinberg::{
    kResultFalse, kResultOk,
    Vst::{IParamValueQueue, IParamValueQueueTrait, IParameterChanges, IParameterChangesTrait},
};
use vst3::{Class, ComWrapper};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AutomationBounds {
    // Host points may be joined by initial state and by editor points at zero.
    pub events: usize,
    lanes: usize,
    points: usize,
}

impl AutomationBounds {
    pub fn new(lanes: usize, events: usize) -> Result<Self> {
        let editor = super::com_implementations::MAX_EDITOR_FEEDBACK;
        let points = add(add(events, lanes)?, editor)?;
        if points > i32::MAX as usize {
            return Err(capacity());
        }
        // The full installed parameter directory, including editor-only lanes.
        let lanes = lanes.min(points);
        let bounds = Self {
            events,
            lanes,
            points,
        };
        bounds.bytes()?;
        Ok(bounds)
    }

    /// Includes the backing payloads of the COM owners, as in HostStorageRef.
    pub fn bytes(self) -> Result<usize> {
        let views = mul(self.lanes, com_payload_bytes::<ValueQueue>()?)?;
        add(
            add(array::<Point>(self.points)?, array::<Lane>(self.lanes)?)?,
            add(
                add(views, array::<ComWrapper<ValueQueue>>(self.lanes)?)?,
                add(
                    com_payload_bytes::<AutomationInput>()?,
                    std::mem::size_of::<Window>(),
                )?,
            )?,
        )
    }
}

pub(super) fn com_payload_bytes<C: Class>() -> Result<usize> {
    std::alloc::Layout::new::<vst3::com_scrape_types::Header<C>>()
        .extend(std::alloc::Layout::new::<C>())
        .map(|(layout, _)| layout.pad_to_align().size())
        .map_err(|_| capacity())
}

fn capacity() -> Error {
    Error::NativeParameter(NativeParameterError::InputCapacity)
}

#[derive(Clone, Copy)]
struct Point {
    id: u32,
    offset: i32,
    value: f64,
    order: usize,
}

struct Lane {
    id: u32,
    start: usize,
    end: usize,
    order: usize,
}

struct Storage {
    points: Vec<Point>,
    lanes: Vec<Lane>,
}

struct Window {
    exposed: AtomicBool,
    storage: RwLock<Storage>,
}

pub(crate) struct AutomationInput {
    window: Arc<Window>,
    queues: Vec<ComWrapper<ValueQueue>>,
    bounds: AutomationBounds,
}

pub(crate) struct AutomationWrite<'a> {
    input: &'a AutomationInput,
    storage: RwLockWriteGuard<'a, Storage>,
}

fn reserve<T>(count: usize) -> Result<Vec<T>> {
    let mut vec = Vec::new();
    vec.try_reserve_exact(count).map_err(|_| capacity())?;
    if vec.capacity() > count {
        return Err(capacity());
    }
    Ok(vec)
}

impl AutomationInput {
    pub fn new(bounds: AutomationBounds) -> Result<ComWrapper<Self>> {
        let window = Arc::new(Window {
            exposed: AtomicBool::new(false),
            storage: RwLock::new(Storage {
                points: reserve(bounds.points)?,
                lanes: reserve(bounds.lanes)?,
            }),
        });
        // Prepare the native synchronization storage on the control thread.
        drop(window.storage.write().expect("new automation input owner"));
        let mut queues = reserve(bounds.lanes)?;
        for slot in 0..bounds.lanes {
            queues.push(ComWrapper::new(ValueQueue {
                slot,
                window: Arc::clone(&window),
            }));
        }
        Ok(ComWrapper::new(Self {
            window,
            queues,
            bounds,
        }))
    }

    pub fn begin(&self) -> Result<AutomationWrite<'_>> {
        self.close();
        let mut storage = self.window.storage.try_write().map_err(|_| capacity())?;
        storage.points.clear();
        storage.lanes.clear();
        Ok(AutomationWrite {
            input: self,
            storage,
        })
    }

    pub fn close(&self) {
        self.window.exposed.store(false, Ordering::Release);
    }

    fn get<R>(&self, f: impl FnOnce(&Storage) -> R) -> Option<R> {
        self.window.read(f)
    }

    pub fn visit_owned_storage(
        &self,
        visitor: &mut dyn HostStorageVisitor,
    ) -> std::result::Result<(), HostStorageError> {
        let storage = self
            .window
            .storage
            .try_read()
            .map_err(|_| HostStorageError::PoisonedOwner)?;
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

impl AutomationWrite<'_> {
    pub fn push(&mut self, id: u32, offset: i32, value: f64) -> Result<()> {
        let order = self.storage.points.len();
        if order == self.input.bounds.points {
            return Err(capacity());
        }
        self.storage.points.push(Point {
            id,
            offset,
            value,
            order,
        });
        Ok(())
    }

    pub fn publish(mut self) -> Result<()> {
        let Storage { points, lanes } = &mut *self.storage;
        points.sort_unstable_by_key(|point| (point.id, point.offset, point.order));
        points.dedup_by(|later, earlier| {
            let duplicate = (later.id, later.offset) == (earlier.id, earlier.offset);
            if duplicate {
                earlier.value = later.value;
            }
            duplicate
        });
        let mut start = 0;
        while start < points.len() {
            if lanes.len() == self.input.bounds.lanes {
                return Err(capacity());
            }
            let id = points[start].id;
            let mut end = start + 1;
            let mut order = points[start].order;
            while end < points.len() && points[end].id == id {
                order = order.min(points[end].order);
                end += 1;
            }
            lanes.push(Lane {
                id,
                start,
                end,
                order,
            });
            start = end;
        }
        // Match the first-appearance order of the ordinary SDK queue pool.
        lanes.sort_unstable_by_key(|lane| lane.order);
        drop(self.storage);
        self.input.window.exposed.store(true, Ordering::Release);
        Ok(())
    }
}

impl Window {
    fn read<R>(&self, f: impl FnOnce(&Storage) -> R) -> Option<R> {
        let storage = self.storage.try_read().ok()?;
        self.exposed.load(Ordering::Acquire).then(|| f(&storage))
    }
}

impl Class for AutomationInput {
    type Interfaces = (IParameterChanges,);
}

impl IParameterChangesTrait for AutomationInput {
    unsafe fn getParameterCount(&self) -> i32 {
        self.get(|storage| storage.lanes.len() as i32).unwrap_or(0)
    }

    unsafe fn getParameterData(&self, index: i32) -> *mut IParamValueQueue {
        self.get(|storage| (index as usize) < storage.lanes.len())
            .filter(|active| *active)
            .and_then(|_| self.queues.get(index as usize))
            .and_then(|queue| queue.as_com_ref::<IParamValueQueue>())
            .map_or(std::ptr::null_mut(), |queue| queue.as_ptr())
    }

    unsafe fn addParameterData(&self, _: *const u32, _: *mut i32) -> *mut IParamValueQueue {
        std::ptr::null_mut()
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
            .read(|s| s.lanes.get(self.slot).map(|lane| lane.id))
            .flatten()
            .unwrap_or(u32::MAX)
    }

    unsafe fn getPointCount(&self) -> i32 {
        self.window
            .read(|s| {
                s.lanes
                    .get(self.slot)
                    .map(|lane| (lane.end - lane.start) as i32)
            })
            .flatten()
            .unwrap_or(0)
    }

    unsafe fn getPoint(&self, index: i32, offset: *mut i32, value: *mut f64) -> i32 {
        let point = self
            .window
            .read(|s| {
                let lane = s.lanes.get(self.slot)?;
                s.points[lane.start..lane.end].get(index as usize).copied()
            })
            .flatten();
        let Some(point) = point else {
            return kResultFalse;
        };
        // The caller supplies the SDK's optional output pointers for this call.
        if !offset.is_null() {
            unsafe {
                offset.write(point.offset);
            }
        }
        if !value.is_null() {
            unsafe {
                value.write(point.value);
            }
        }
        kResultOk
    }

    unsafe fn addPoint(&self, _: i32, _: f64, _: *mut i32) -> i32 {
        kResultFalse
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::data_exchange::measure_host_allocator_operations_for_test;

    #[test]
    fn prepared_input_projects_dense_points_with_original_order_and_closes() {
        let input = AutomationInput::new(AutomationBounds::new(2, 9_602).unwrap()).unwrap();
        let mut write = input.begin().unwrap();
        write.push(8, 0, 0.125).unwrap();
        for offset in (0..9_600).rev() {
            write.push(2, offset, f64::from(offset % 8) / 8.0).unwrap();
        }
        write.push(2, 4, 0.875).unwrap();
        write.publish().unwrap();

        let external = input.to_com_ptr::<IParameterChanges>().unwrap();
        unsafe {
            assert_eq!(external.getParameterCount(), 2);
            let first =
                vst3::ComRef::<IParamValueQueue>::from_raw(external.getParameterData(0)).unwrap();
            assert_eq!(first.getParameterId(), 8);
            let queue =
                vst3::ComRef::<IParamValueQueue>::from_raw(external.getParameterData(1)).unwrap();
            assert_eq!(queue.getParameterId(), 2);
            assert_eq!(queue.getPointCount(), 9_600);
            for index in 0..9_600 {
                let (mut offset, mut value) = (0, 0.0);
                assert_eq!(queue.getPoint(index, &mut offset, &mut value), kResultOk);
                assert_eq!(offset, index);
                let expected = if index == 4 {
                    0.875
                } else {
                    f64::from(index % 8) / 8.0
                };
                assert_eq!(value, expected);
            }
            assert_eq!(queue.addPoint(4, 0.25, std::ptr::null_mut()), kResultFalse);
            input.close();
            assert_eq!(queue.getPointCount(), 0);
            assert_eq!(external.getParameterCount(), 0);
        }
    }

    #[test]
    fn lane_overflow_never_publishes_a_partial_view() {
        let input = AutomationInput::new(AutomationBounds::new(1, 2).unwrap()).unwrap();
        let mut write = input.begin().unwrap();
        write.push(10, 0, 0.25).unwrap();
        write.push(11, 0, 0.75).unwrap();
        assert!(write.publish().is_err());
        assert_eq!(unsafe { input.getParameterCount() }, 0);
        let mut next = input.begin().unwrap();
        next.push(11, 0, 0.5).unwrap();
        next.publish().unwrap();
        assert_eq!(unsafe { input.getParameterCount() }, 1);
    }

    #[test]
    fn dense_input_can_move_between_lanes_without_allocator_operations() {
        let input = AutomationInput::new(AutomationBounds::new(2, 9_600).unwrap()).unwrap();
        let ((), operations) = measure_host_allocator_operations_for_test(|| {
            for id in [1, 2] {
                let mut write = input.begin().unwrap();
                for sample in 0..9_600 {
                    write.push(id, sample, 0.5).unwrap();
                }
                write.publish().unwrap();
                unsafe {
                    let queue =
                        vst3::ComRef::<IParamValueQueue>::from_raw(input.getParameterData(0))
                            .unwrap();
                    assert_eq!(queue.getParameterId(), id);
                    assert_eq!(queue.getPointCount(), 9_600);
                }
                input.close();
            }
        });
        assert_eq!(operations, 0);
    }
}
