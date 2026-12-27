//! Local native adapter for the canonical parameter value. These pointers
//! stay inside the supervised worker and never cross an IPC message.

use std::collections::BTreeMap;
use std::ffi::{c_int, c_void};
use std::ptr;

use mondrian_core::automation::{AnimationChannelValue, Keyframe, PropertyValue};
use mondrian_core::{ParametricCurves, ParametricPoint};

use super::{
    invalid, OpenFxHostError, OpenFxParameterBinding, OpenFxParameterQueryMode,
    OpenFxParameterValue,
};

const MAX_CHANNELS: usize = 256;
pub(crate) const MAX_POINTS: usize = 16_384;
const BAD_HANDLE: c_int = 9;
const BAD_INDEX: c_int = 10;
const BAD_VALUE: c_int = 11;
const ERR_MEMORY: c_int = 8;
pub(super) const MAX_PROPOSAL_BYTES: usize = 300 * 1024;
pub(super) const PROPOSAL_SHAPE_OVERHEAD: usize = 128;

#[repr(C)]
struct NativeChannel {
    points: *const ParametricPoint,
    count: usize,
}

pub(super) fn proposal_bytes(curves: &ParametricCurves) -> usize {
    // Charge the logical snapshot. Wire decoding may allocate spare capacity,
    // which is covered separately by the temporary working reservation.
    PROPOSAL_SHAPE_OVERHEAD
        + std::mem::size_of_val(curves.channels())
        + curves.channels().iter().map(Vec::len).sum::<usize>()
            * std::mem::size_of::<ParametricPoint>()
}

pub(super) fn admits(curves: &ParametricCurves) -> bool {
    curves.channels().len() <= MAX_CHANNELS
        && curves
            .channels()
            .iter()
            .try_fold(0usize, |total, points| {
                total.checked_add(points.len()).filter(|total| *total <= MAX_POINTS)
            })
            .is_some()
}

/// Charge immutable shape data and the key table retained by the worker.
/// The parent and worker compute the same charge before admitting a replacement.
pub(super) fn temporal_storage(
    parameters: &BTreeMap<String, OpenFxParameterBinding>,
) -> Result<usize, OpenFxHostError> {
    let mut bytes = 0usize;
    let shape_bytes = |curves: &ParametricCurves| {
        admits(curves)
            .then(|| proposal_bytes(curves))
            .ok_or_else(|| invalid("OpenFX Parametric key shape exceeds its binding budget"))
    };
    let overflow = || invalid("OpenFX Parametric temporal storage overflows");
    for (name, binding) in parameters {
        let (
            OpenFxParameterValue::ParametricCurves(_),
            OpenFxParameterQueryMode::Curve { property, .. },
        ) = (&binding.value, &binding.query_mode)
        else {
            continue;
        };
        let (
            PropertyValue::ParametricCurves(default),
            PropertyValue::ParametricCurves(base),
            [channel],
        ) = (
            &property.descriptor.schema.default_value,
            property.static_value(),
            property.channels(),
        )
        else {
            return Err(invalid(
                "OpenFX Parametric binding requires one typed author lane",
            ));
        };
        // Includes context, map entry and immutable author descriptor overhead.
        let base = shape_bytes(default)?
            .checked_add(shape_bytes(base)?)
            .and_then(|value| value.checked_add(1024 + name.len()))
            .ok_or_else(overflow)?;
        bytes = bytes.checked_add(base).ok_or_else(overflow)?;
        for key in channel.keyframes() {
            let AnimationChannelValue::ParametricCurves(curves) = &key.value else {
                return Err(invalid("OpenFX Parametric binding has a non-curve key"));
            };
            bytes = bytes
                .checked_add(shape_bytes(curves)?)
                .and_then(|value| {
                    value.checked_add(
                        size_of::<Keyframe<AnimationChannelValue>>() + size_of::<f64>(),
                    )
                })
                .ok_or_else(overflow)?;
        }
    }
    Ok(bytes)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mondrian_openfx_parametric_new(
    min: f64,
    max: f64,
    channels: *const NativeChannel,
    count: usize,
) -> *mut c_void {
    if channels.is_null() || count == 0 || count > MAX_CHANNELS {
        return ptr::null_mut();
    }
    // SAFETY: The native descriptor owns this complete array and all of its
    // borrowed point ranges for the synchronous constructor.
    let inputs = unsafe { std::slice::from_raw_parts(channels, count) };
    let mut total = 0;
    let mut output = Vec::with_capacity(count);
    for channel in inputs {
        if channel.count > MAX_POINTS - total || (channel.count != 0 && channel.points.is_null()) {
            return ptr::null_mut();
        }
        total += channel.count;
        if channel.count == 0 {
            output.push(Vec::new());
            continue;
        }
        // SAFETY: The matched native descriptor retains this bounded range.
        let points = unsafe { std::slice::from_raw_parts(channel.points, channel.count) };
        output.push(points.to_vec());
    }
    ParametricCurves::new([min, max], output).map_or(ptr::null_mut(), |curves| {
        Box::into_raw(Box::new(curves)).cast()
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mondrian_openfx_parametric_channel(
    curves: *const c_void,
    channel: usize,
    out: *mut NativeChannel,
) -> c_int {
    // SAFETY: C++ retains the immutable handle until it has copied the view.
    let Some(curves) = (unsafe { curves.cast::<ParametricCurves>().as_ref() }) else {
        return BAD_HANDLE;
    };
    let Some(points) = curves.channels().get(channel) else {
        return BAD_INDEX;
    };
    if out.is_null() {
        return BAD_VALUE;
    }
    unsafe { out.write(NativeChannel { points: points.as_ptr(), count: points.len() }) };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mondrian_openfx_parametric_replace_channel(
    curves: *const c_void,
    channel: usize,
    replacement: NativeChannel,
    out: *mut *mut c_void,
) -> c_int {
    // SAFETY: The provisional native action lends the existing immutable
    // snapshot and owns the replacement vector for this synchronous call.
    let Some(curves) = (unsafe { curves.cast::<ParametricCurves>().as_ref() }) else {
        return BAD_HANDLE;
    };
    let Some(previous) = curves.channels().get(channel) else {
        return BAD_INDEX;
    };
    if out.is_null() || (replacement.count != 0 && replacement.points.is_null()) {
        return BAD_VALUE;
    }
    let rest = curves.channels().iter().map(Vec::len).sum::<usize>() - previous.len();
    if replacement.count > MAX_POINTS - rest {
        return ERR_MEMORY;
    }
    let replacement = if replacement.count == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(replacement.points, replacement.count) }.to_vec()
    };
    let mut channels = curves.channels().to_vec();
    channels[channel] = replacement;
    let Ok(updated) = ParametricCurves::new(curves.domain(), channels) else {
        return BAD_VALUE;
    };
    unsafe { out.write(Box::into_raw(Box::new(updated)).cast()) };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mondrian_openfx_parametric_proposal_bytes(curves: *const c_void) -> usize {
    // SAFETY: The edit batch owns this handle for the entire accounting call.
    unsafe { curves.cast::<ParametricCurves>().as_ref() }.map_or(0, proposal_bytes)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mondrian_openfx_parametric_clone(curves: *const c_void) -> *mut c_void {
    // SAFETY: A live native owner holds a heap handle or a Rust binding borrows
    // the original value for the duration of the assignment.
    unsafe { curves.cast::<ParametricCurves>().as_ref() }.map_or(ptr::null_mut(), |curves| {
        Box::into_raw(Box::new(curves.clone())).cast()
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mondrian_openfx_parametric_copy_for_definition(
    source: *const c_void,
    definition: *const c_void,
    out: *mut *mut c_void,
) -> c_int {
    // SAFETY: Both handles are immutable Rust snapshots lent by the native
    // host. The output slot belongs to the synchronous copy caller.
    let (Some(source), Some(definition)) = (
        unsafe { source.cast::<ParametricCurves>().as_ref() },
        unsafe { definition.cast::<ParametricCurves>().as_ref() },
    ) else {
        return BAD_HANDLE;
    };
    if out.is_null() || source.channels().len() != definition.channels().len() {
        return BAD_VALUE;
    }
    let value = if source.domain() == definition.domain() {
        source.clone()
    } else {
        // The nominal interval is metadata of the receiving parameter.
        // Control positions are in the plugin's x units, even outside it.
        let Ok(value) = ParametricCurves::new(definition.domain(), source.channels().to_vec())
        else {
            return BAD_VALUE;
        };
        value
    };
    unsafe { out.write(Box::into_raw(Box::new(value)).cast()) };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mondrian_openfx_parametric_free(curves: *mut c_void) {
    if !curves.is_null() {
        // SAFETY: The native unique_ptr retires exactly one constructor/clone handle.
        drop(unsafe { Box::from_raw(curves.cast::<ParametricCurves>()) });
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mondrian_openfx_parametric_matches(
    a: *const c_void,
    b: *const c_void,
    values: c_int,
) -> c_int {
    // SAFETY: The native session owns the first snapshot and borrows the
    // incoming validated binding for this synchronous comparison.
    let (Some(a), Some(b)) = (unsafe { a.cast::<ParametricCurves>().as_ref() }, unsafe {
        b.cast::<ParametricCurves>().as_ref()
    }) else {
        return 0;
    };
    i32::from(if values == 0 {
        a.domain() == b.domain() && a.channels().len() == b.channels().len()
    } else {
        a == b
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mondrian_openfx_parametric_evaluate(
    curves: *const c_void,
    channel: usize,
    x: f64,
    out: *mut f64,
) -> c_int {
    // SAFETY: The native descriptor or instance keeps its handle live
    // throughout the callback. SDK-supplied outputs must be writable.
    let Some(curves) = (unsafe { curves.cast::<ParametricCurves>().as_ref() }) else {
        return BAD_HANDLE;
    };
    if channel >= curves.channels().len() {
        return BAD_INDEX;
    }
    let Some(value) = curves.evaluate(channel, x) else {
        return BAD_VALUE;
    };
    if out.is_null() {
        return BAD_VALUE;
    }
    unsafe { out.write(value) };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mondrian_openfx_parametric_count(
    curves: *const c_void,
    channel: usize,
    out: *mut c_int,
) -> c_int {
    // SAFETY: The native caller holds a live snapshot and supplies a writable SDK output.
    let Some(curves) = (unsafe { curves.cast::<ParametricCurves>().as_ref() }) else {
        return BAD_HANDLE;
    };
    let Some(points) = curves.channels().get(channel) else {
        return BAD_INDEX;
    };
    let Ok(count) = c_int::try_from(points.len()) else {
        return BAD_VALUE;
    };
    if out.is_null() {
        return BAD_VALUE;
    }
    unsafe { out.write(count) };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mondrian_openfx_parametric_point(
    curves: *const c_void,
    channel: usize,
    index: usize,
    x: *mut f64,
    y: *mut f64,
) -> c_int {
    // SAFETY: The native caller holds a live snapshot and supplies writable SDK outputs.
    let Some(curves) = (unsafe { curves.cast::<ParametricCurves>().as_ref() }) else {
        return BAD_HANDLE;
    };
    let Some(point) = curves.channels().get(channel).and_then(|points| points.get(index)) else {
        return BAD_INDEX;
    };
    if x.is_null() || y.is_null() {
        return BAD_VALUE;
    }
    unsafe {
        x.write(point.x);
        y.write(point.y);
    }
    0
}
