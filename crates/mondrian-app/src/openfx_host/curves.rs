//! Worker-owned temporal sources behind the native read-only query ABI.

use super::*;
use mondrian_core::automation::{AnimationChannelValue, ParameterEnumDomain};
use mondrian_core::{
    AutomationQueryError, AutomationQueryTime, PreparedPropertyQuery, PropertyValue,
};

// Private query operation, distinct from animation key count (operation 3).
const CHOICE_ORDINAL_DOMAIN_SIZE_QUERY: c_int = 6;
const PARAMETRIC_BASE_QUERY: c_int = 7;

pub(super) type NativeQuery = unsafe extern "C" fn(
    *const c_void,
    c_int,
    f64,
    f64,
    c_int,
    c_int,
    *mut NativeQueryResult,
) -> c_int;

#[repr(C)]
pub(super) struct NativeQueryResult {
    pub value: [f64; 4],
    pub string_value: *const c_char,
    pub string_length: usize,
    pub bytes_value: *const u8,
    pub bytes_length: usize,
    pub parametric_value: *const mondrian_core::ParametricCurves,
    pub key_count: u32,
    pub key_time: f64,
    pub key_index: c_int,
}

impl NativeQueryResult {
    pub const fn empty() -> Self {
        Self {
            value: [0.0; 4],
            string_value: std::ptr::null(),
            string_length: 0,
            bytes_value: std::ptr::null(),
            bytes_length: 0,
            parametric_value: std::ptr::null(),
            key_count: 0,
            key_time: 0.0,
            key_index: -1,
        }
    }
}

enum PreparedQuery {
    Canonical(Box<PreparedPropertyQuery>),
    IdentityTime,
    TransitionProgress(progress::Progress),
    HeldBytes(HeldBytesQuery),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BytesCurveIdentity {
    pub digest: [u8; 32],
    pub time_scale: mondrian_core::TimeScale,
}

impl BytesCurveIdentity {
    pub fn frame_rate(self) -> mondrian_core::Rational {
        mondrian_core::Rational::new(self.time_scale.numerator(), self.time_scale.denominator())
    }
}

/// The worker owns all opaque storage exposed by a native query callback.
pub(super) struct HeldBytesQuery {
    pub identity: BytesCurveIdentity,
    pub times: Vec<f64>,
    pub values: Vec<Box<[u8]>>,
    pub bytes: usize,
}

impl HeldBytesQuery {
    pub fn value_at(&self, frame: f64) -> Result<&[u8], c_int> {
        let time = AutomationQueryTime::new(frame).map_err(query_error)?;
        let index = self.times.partition_point(|key| *key <= time.coordinate()).saturating_sub(1);
        self.values.get(index).map(AsRef::as_ref).ok_or(11)
    }
}

mod progress;

pub(super) struct QueryContext {
    pub source: Option<OpenFxParameterQueryMode>,
    pub kind: c_int,
    pub revision: u64,
    prepared: PreparedQuery,
    // SDK StringInstance copies the returned text. These immutable allocations
    // survive every callback and stay alive through native instance destruction.
    strings: BTreeMap<String, CString>,
}

impl QueryContext {
    pub fn prepare(
        binding: &OpenFxParameterBinding,
        revision: u64,
    ) -> Result<Self, OpenFxHostError> {
        let kind = binding.value.native_fields().0;
        if let OpenFxParameterQueryMode::TransitionProgress {
            at_frame,
            duration_frames,
            progress,
        } = binding.query_mode
        {
            if kind != 1 {
                return Err(invalid("host progress requires a scalar Double parameter"));
            }
            return Ok(Self {
                source: Some(binding.query_mode.clone()),
                kind,
                revision,
                prepared: PreparedQuery::TransitionProgress(progress::Progress::new(
                    at_frame,
                    duration_frames,
                    progress,
                )?),
                strings: BTreeMap::new(),
            });
        }
        if matches!(
            binding.query_mode,
            OpenFxParameterQueryMode::IdentityTime {}
        ) {
            if kind != 1 {
                return Err(invalid("identity time requires a scalar Double parameter"));
            }
            return Ok(Self {
                source: Some(binding.query_mode.clone()),
                kind,
                revision,
                prepared: PreparedQuery::IdentityTime,
                strings: BTreeMap::new(),
            });
        }
        let OpenFxParameterQueryMode::Curve { property, time_scale } = &binding.query_mode else {
            return Err(invalid("a read-only temporal query source is required"));
        };
        if !property.is_enabled() || !property.is_animated() {
            return Err(invalid("curve snapshot has no enabled animation"));
        }
        let prepared = PreparedPropertyQuery::prepare(property, *time_scale)
            .map_err(|error| invalid(error.to_string()))?;
        convert(property.static_value().clone(), kind)
            .map_err(|_| invalid("curve property does not match the SDK parameter kind"))?;
        if kind == 4 {
            let schema = &property.descriptor.schema;
            let options = &schema.enum_options;
            if options.is_empty()
                || options.len() > usize::from(super::MAX_CHOICE_OPTIONS)
                || options
                    .iter()
                    .enumerate()
                    .any(|(index, option)| option.key != index.to_string())
            {
                return Err(invalid(
                    "Choice curve domain must contain exact ordinal keys 0..N-1",
                ));
            }
            match schema.enum_domain {
                ParameterEnumDomain::Declared => {}
                ParameterEnumDomain::InstanceOrdinal { max_options }
                    if max_options <= super::MAX_CHOICE_OPTIONS => {}
                _ => return Err(invalid("incompatible Choice curve domain")),
            }
        }
        let strings = if kind == 5 {
            let mut keys = std::collections::BTreeSet::new();
            let schema = &property.descriptor.schema;
            if matches!(
                schema.enum_domain,
                ParameterEnumDomain::InstanceOrdinal { .. }
            ) {
                return Err(invalid(
                    "ordinal Choice domain cannot drive a StrChoice curve",
                ));
            }
            if schema.enum_domain == ParameterEnumDomain::Declared {
                keys.extend(schema.enum_options.iter().map(|option| option.key.as_str()));
            } else {
                // Instance keys live in the frozen curve. Keep the NUL-terminated
                // storage alive for the native callback without consulting a menu.
                for keyframe in property.channels()[0].keyframes() {
                    let AnimationChannelValue::Choice(key) = &keyframe.value else {
                        return Err(invalid("instance StrChoice curve has a non-choice key"));
                    };
                    keys.insert(key.as_str());
                }
            }
            keys.into_iter()
                .map(|key| {
                    if !super::valid_str_choice_key(key) {
                        return Err(invalid("curve StrChoice key is invalid"));
                    }
                    Ok((
                        key.to_owned(),
                        CString::new(key)
                            .map_err(|_| invalid("curve StrChoice key contains null"))?,
                    ))
                })
                .collect::<Result<BTreeMap<_, _>, _>>()?
        } else {
            BTreeMap::new()
        };
        Ok(Self {
            source: Some(binding.query_mode.clone()),
            kind,
            revision,
            prepared: PreparedQuery::Canonical(Box::new(prepared)),
            strings,
        })
    }

    pub fn prepare_held_bytes(prepared: HeldBytesQuery, revision: u64) -> Self {
        Self {
            source: None,
            kind: 14,
            revision,
            prepared: PreparedQuery::HeldBytes(prepared),
            strings: BTreeMap::new(),
        }
    }

    pub fn held_bytes(&self) -> Option<&HeldBytesQuery> {
        match &self.prepared {
            PreparedQuery::HeldBytes(source) => Some(source),
            _ => None,
        }
    }

    pub fn value_at(&self, frame: f64) -> Result<OpenFxParameterValue, OpenFxHostError> {
        self.value(frame)
            .map_err(|status| invalid(format!("parameter query failed with SDK status {status}")))
    }

    fn value(&self, frame: f64) -> Result<OpenFxParameterValue, c_int> {
        let time = AutomationQueryTime::new(frame).map_err(query_error)?;
        match &self.prepared {
            PreparedQuery::Canonical(prepared) => {
                convert(prepared.evaluate(time).map_err(query_error)?, self.kind)
            }
            PreparedQuery::IdentityTime => Ok(OpenFxParameterValue::Double(time.coordinate())),
            PreparedQuery::TransitionProgress(progress) => Ok(OpenFxParameterValue::Double(
                progress.value(time.coordinate()),
            )),
            PreparedQuery::HeldBytes(_) => Err(5),
        }
    }

    fn key_times(&self) -> &[f64] {
        match &self.prepared {
            PreparedQuery::Canonical(prepared) => prepared.key_times(),
            PreparedQuery::IdentityTime | PreparedQuery::TransitionProgress(_) => &[],
            PreparedQuery::HeldBytes(source) => &source.times,
        }
    }

    fn answer(
        &self,
        operation: c_int,
        start: f64,
        end: f64,
        index: c_int,
        direction: c_int,
    ) -> Result<(c_int, NativeQueryResult), c_int> {
        let mut result = NativeQueryResult::empty();
        match operation {
            0 if let Some(source) = self.held_bytes() => {
                let bytes = source.value_at(start)?;
                result.bytes_value = bytes.as_ptr();
                result.bytes_length = bytes.len();
            }
            0 if self.kind == NATIVE_PARAMETER_PARAMETRIC => {
                let PreparedQuery::Canonical(prepared) = &self.prepared else {
                    return Err(11);
                };
                let time = AutomationQueryTime::new(start).map_err(query_error)?;
                result.parametric_value =
                    std::ptr::from_ref(prepared.parametric_curves_at(time).map_err(query_error)?);
            }
            PARAMETRIC_BASE_QUERY if self.kind == NATIVE_PARAMETER_PARAMETRIC => {
                let Some(OpenFxParameterQueryMode::Curve { property, .. }) = &self.source else {
                    return Err(11);
                };
                let PropertyValue::ParametricCurves(base) = property.static_value() else {
                    return Err(11);
                };
                result.parametric_value = std::ptr::from_ref(base);
            }
            0 => {
                let value = self.value(start)?;
                result.value = value.native_fields().1;
                if let OpenFxParameterValue::StrChoice(key) = value {
                    let text = self.strings.get(&key).ok_or(11)?;
                    result.string_value = text.as_ptr();
                    result.string_length = text.as_bytes().len();
                }
            }
            1 | 2 => {
                let start = AutomationQueryTime::new(start).map_err(query_error)?;
                match &self.prepared {
                    PreparedQuery::Canonical(prepared) => {
                        let values = if operation == 1 {
                            prepared.derivatives(start)
                        } else {
                            prepared.integrals(
                                start,
                                AutomationQueryTime::new(end).map_err(query_error)?,
                            )
                        }
                        .map_err(query_error)?;
                        if values.len() > 4 {
                            return Err(11);
                        }
                        result.value[..values.len()].copy_from_slice(&values);
                    }
                    PreparedQuery::IdentityTime => {
                        result.value[0] = if operation == 1 {
                            1.0
                        } else {
                            identity_integral(
                                start.coordinate(),
                                AutomationQueryTime::new(end).map_err(query_error)?.coordinate(),
                            )?
                        };
                    }
                    PreparedQuery::TransitionProgress(progress) => {
                        result.value[0] = if operation == 1 {
                            progress.derivative(start.coordinate())
                        } else {
                            progress.integral(
                                start.coordinate(),
                                AutomationQueryTime::new(end).map_err(query_error)?.coordinate(),
                            )?
                        };
                    }
                    PreparedQuery::HeldBytes(_) => return Err(5),
                }
            }
            CHOICE_ORDINAL_DOMAIN_SIZE_QUERY => {
                if self.kind != 4 {
                    return Err(5);
                }
                let Some(OpenFxParameterQueryMode::Curve { property, .. }) = &self.source else {
                    return Err(11);
                };
                let schema = &property.descriptor.schema;
                match schema.enum_domain {
                    ParameterEnumDomain::Declared => {
                        result.key_count = schema.enum_options.len().try_into().map_err(|_| 11)?;
                    }
                    ParameterEnumDomain::InstanceOrdinal { max_options } => {
                        // Zero fixed options. key_index carries the instance
                        // domain ceiling for this private query only.
                        result.key_index = i32::from(max_options);
                    }
                    ParameterEnumDomain::Instance { .. } => return Err(11),
                }
            }
            3 => result.key_count = self.key_times().len().try_into().map_err(|_| 11)?,
            4 => {
                let index = usize::try_from(index).map_err(|_| 10)?;
                result.key_time = *self.key_times().get(index).ok_or(10)?;
            }
            5 => {
                AutomationQueryTime::new(start).map_err(query_error)?;
                let keys = self.key_times();
                let found = if direction < 0 {
                    keys.partition_point(|key| *key < start).checked_sub(1)
                } else if direction > 0 {
                    let position = keys.partition_point(|key| *key <= start);
                    (position < keys.len()).then_some(position)
                } else {
                    keys.binary_search_by(|key| {
                        if *key == start {
                            std::cmp::Ordering::Equal
                        } else {
                            key.total_cmp(&start)
                        }
                    })
                    .ok()
                };
                let Some(found) = found else {
                    return Ok((1, result));
                };
                result.key_index = found.try_into().map_err(|_| 11)?;
            }
            _ => return Err(5),
        }
        Ok((0, result))
    }
}

fn identity_integral(start: f64, end: f64) -> Result<f64, c_int> {
    // Use interval width and mean instead of squaring endpoints. Splitting a
    // nonfinite width also preserves cancellation for symmetric extreme times.
    let mean = start * 0.5 + end * 0.5;
    let width = end - start;
    let value = if width.is_finite() {
        width * mean
    } else {
        end * mean - start * mean
    };
    if value.is_finite() {
        Ok(value)
    } else {
        Err(11)
    }
}

fn query_error(error: AutomationQueryError) -> c_int {
    if error == AutomationQueryError::UnsupportedCalculus {
        5
    } else {
        11
    }
}

fn convert(value: PropertyValue, kind: c_int) -> Result<OpenFxParameterValue, c_int> {
    let value = match (kind, value) {
        (1, PropertyValue::Double(value)) => OpenFxParameterValue::Double(value),
        (2, PropertyValue::Bool(value)) => OpenFxParameterValue::Boolean(value),
        (3, PropertyValue::Int(value)) => {
            OpenFxParameterValue::Integer(value.try_into().map_err(|_| 11)?)
        }
        (4, PropertyValue::Enum(key)) => OpenFxParameterValue::Choice(key.parse().map_err(|_| 11)?),
        (5, PropertyValue::Enum(key)) => OpenFxParameterValue::StrChoice(key),
        (7, PropertyValue::DoubleVec2(value)) => OpenFxParameterValue::Double2(value),
        (8, PropertyValue::DoubleVec3(value)) => OpenFxParameterValue::Double3(value),
        (9, PropertyValue::DoubleRgb(value)) => OpenFxParameterValue::Rgb(value),
        (10, PropertyValue::DoubleColor(value)) => OpenFxParameterValue::Rgba(value),
        (11, PropertyValue::IntVec2(value)) => OpenFxParameterValue::Integer2(value),
        (12, PropertyValue::IntVec3(value)) => OpenFxParameterValue::Integer3(value),
        (NATIVE_PARAMETER_PARAMETRIC, PropertyValue::ParametricCurves(value)) => {
            OpenFxParameterValue::ParametricCurves(value)
        }
        _ => return Err(11),
    };
    if value.native_fields().1.iter().any(|channel| !channel.is_finite()) {
        return Err(11);
    }
    Ok(value)
}

/// Native context pointers are valid while the worker owns their Arc snapshot.
/// A panic cannot unwind into C++, and failed queries leave the output untouched.
pub(super) unsafe extern "C" fn query(
    context: *const c_void,
    operation: c_int,
    start: f64,
    end: f64,
    index: c_int,
    direction: c_int,
    output: *mut NativeQueryResult,
) -> c_int {
    if context.is_null() || output.is_null() {
        return 9;
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: the worker retains this immutable context through teardown.
        let context = unsafe { &*context.cast::<QueryContext>() };
        context.answer(operation, start, end, index, direction)
    }));
    match result {
        Ok(Ok((status, result))) => {
            // SAFETY: native callers supply a valid local result buffer.
            unsafe {
                output.write(result);
            }
            status
        }
        Ok(Err(status)) => status,
        Err(_) => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{
        AnimatedProperty, ExactBezierHandle, InterpolationType, KeyframeInterpolation,
        PropertyDescriptor, TimeScale, TimelineTime,
    };

    fn cubic() -> QueryContext {
        let mut property = AnimatedProperty::from_descriptor(PropertyDescriptor::new(
            "curve",
            "Curve",
            PropertyValue::Double(0.0),
        ));
        property.set_animation_enabled(true);
        for (time, value) in [(TimelineTime::ZERO, 0.0), (TimelineTime::ONE, 1.0)] {
            property
                .write_channels(time, &[(0, value)], InterpolationType::Linear)
                .expect("key");
        }
        property
            .update_channel_keyframe_handles(
                TimelineTime::ZERO,
                0,
                KeyframeInterpolation::Linear,
                KeyframeInterpolation::Bezier(ExactBezierHandle {
                    time_offset: TimelineTime::new(1, 3).expect("out"),
                    value_offset: 0.0,
                }),
            )
            .expect("outgoing");
        property
            .update_channel_keyframe_handles(
                TimelineTime::ONE,
                0,
                KeyframeInterpolation::Bezier(ExactBezierHandle {
                    time_offset: TimelineTime::new(-1, 3).expect("in"),
                    value_offset: 0.0,
                }),
                KeyframeInterpolation::Linear,
            )
            .expect("incoming");
        QueryContext::prepare(
            &OpenFxParameterBinding::curve(
                OpenFxParameterValue::Double(900.0),
                property,
                TimeScale::new(24, 1).expect("frame grid"),
            ),
            1,
        )
        .expect("snapshot")
    }

    #[test]
    fn native_callback_uses_canonical_curve_on_the_frame_grid() {
        let context = cubic();
        assert_eq!(
            context.value_at(6.0).expect("current value"),
            OpenFxParameterValue::Double(0.15625)
        );
        for (operation, start, end, expected) in [
            (0, 6.0, 0.0, 0.15625),
            (1, 6.0, 0.0, 1.125 / 24.0),
            (2, 0.0, 24.0, 12.0),
            (2, 24.0, 0.0, -12.0),
        ] {
            let mut result = NativeQueryResult::empty();
            // SAFETY: local immutable context and result live for the entire call.
            assert_eq!(
                unsafe {
                    query(
                        (&context as *const QueryContext).cast(),
                        operation,
                        start,
                        end,
                        0,
                        0,
                        &mut result,
                    )
                },
                0
            );
            if operation == 2 {
                assert!(
                    (result.value[0] - expected).abs()
                        <= 4.0 * f64::EPSILON * expected.abs().max(1.0)
                );
            } else {
                assert_eq!(result.value[0], expected);
            }
            assert_eq!(&result.value[1..], &[0.0; 3]);
        }
    }

    #[test]
    fn native_key_queries_preserve_signed_zero_and_failure_outputs() {
        let context = cubic();
        assert_eq!(
            context.answer(3, 0.0, 0.0, 0, 0).expect("count").1.key_count,
            2
        );
        for at in [0.0, -0.0] {
            assert_eq!(
                context.answer(5, at, 0.0, 0, 0).expect("first").1.key_index,
                0
            );
        }
        assert_eq!(
            context.answer(5, 0.0, 0.0, 0, 1).expect("after").1.key_index,
            1
        );
        let (status, result) = context.answer(5, 0.0, 0.0, 0, -1).expect("no earlier key");
        assert_eq!((status, result.key_index), (1, -1));
        for (operation, time, index, expected) in [
            (0, f64::NAN, 0, 11),
            (1, f64::INFINITY, 0, 11),
            (4, 0.0, -1, 10),
            (4, 0.0, 2, 10),
        ] {
            let mut result = NativeQueryResult::empty();
            result.value = [-999.0; 4];
            result.key_time = -999.0;
            // SAFETY: local immutable context and result live for the entire call.
            assert_eq!(
                unsafe {
                    query(
                        (&context as *const QueryContext).cast(),
                        operation,
                        time,
                        0.0,
                        index,
                        0,
                        &mut result,
                    )
                },
                expected
            );
            assert_eq!(result.value, [-999.0; 4]);
            assert_eq!(result.key_time, -999.0);
        }
    }

    #[test]
    fn native_boolean_hold_queries_preserve_keys_and_reject_nonhold() {
        use mondrian_core::Keyframe;
        let mut property = AnimatedProperty::from_descriptor(PropertyDescriptor::new(
            "boolean",
            "Boolean",
            PropertyValue::Bool(false),
        ));
        for (at, value) in [(TimelineTime::ZERO, false), (TimelineTime::ONE, true)] {
            property
                .set_exact_keyframe(Keyframe::from_preset(
                    at,
                    PropertyValue::Bool(value),
                    InterpolationType::Hold,
                ))
                .expect("canonical Hold key");
        }
        let before = property.clone();
        for interpolation in [InterpolationType::Linear, InterpolationType::Bezier] {
            assert!(
                property
                    .set_exact_keyframe(Keyframe::from_preset(
                        TimelineTime::ZERO,
                        PropertyValue::Bool(true),
                        interpolation,
                    ))
                    .is_err(),
                "non-Hold Boolean keys are unsupported"
            );
            assert_eq!(property, before);
        }
        let binding = OpenFxParameterBinding::curve(
            OpenFxParameterValue::Boolean(false),
            property.clone(),
            TimeScale::new(24, 1).expect("frame grid"),
        );
        let context = QueryContext::prepare(&binding, 7).expect("Boolean snapshot");
        assert_eq!((context.kind, context.revision), (2, 7));
        assert_eq!(context.answer(3, 0.0, 0.0, 0, 0).unwrap().1.key_count, 2);
        for (frame, value) in [
            (-6.0, false),
            (-0.0, false),
            (23.0, false),
            (24.0, true),
            (30.0, true),
        ] {
            assert_eq!(
                context.value_at(frame).unwrap(),
                OpenFxParameterValue::Boolean(value)
            );
        }
        assert_eq!(context.answer(4, 0.0, 0.0, 1, 0).unwrap().1.key_time, 24.0);
        assert_eq!(context.answer(5, 23.0, 0.0, 0, 1).unwrap().1.key_index, 1);
        for (operation, at, index, expected) in [
            (0, f64::NAN, 0, 11),
            (1, 6.0, 0, 5),
            (2, 0.0, 0, 5),
            (4, 0.0, 2, 10),
        ] {
            let mut output = NativeQueryResult::empty();
            output.value = [-999.0; 4];
            output.key_time = -999.0;
            // SAFETY: the immutable context and local ABI output outlive this call.
            assert_eq!(
                unsafe {
                    query(
                        (&context as *const QueryContext).cast(),
                        operation,
                        at,
                        24.0,
                        index,
                        0,
                        &mut output,
                    )
                },
                expected
            );
            assert_eq!(output.value, [-999.0; 4]);
            assert_eq!(output.key_time, -999.0);
        }
        property
            .set_exact_keyframe(Keyframe::from_preset(
                TimelineTime::ONE,
                PropertyValue::Bool(false),
                InterpolationType::Hold,
            ))
            .unwrap();
        let changed = QueryContext::prepare(
            &OpenFxParameterBinding::curve(
                OpenFxParameterValue::Boolean(false),
                property,
                TimeScale::new(24, 1).unwrap(),
            ),
            8,
        )
        .unwrap();
        assert_eq!(changed.revision, 8);
        assert_eq!(
            changed.value_at(24.0).unwrap(),
            OpenFxParameterValue::Boolean(false)
        );
        assert_eq!(
            context.value_at(24.0).unwrap(),
            OpenFxParameterValue::Boolean(true)
        );
        assert_eq!(
            context.source.as_ref(),
            Some(&binding.query_mode),
            "the native snapshot retained its original source"
        );
    }

    #[test]
    fn binding_wire_rejects_unknown_mode_fields() {
        let binding = serde_json::json!({"value":{"kind":"double","value":1.0},
            "query_mode":{"mode":"constant","extra":0}});
        assert!(serde_json::from_value::<OpenFxParameterBinding>(binding).is_err());
    }

    #[test]
    fn host_identity_time_preserves_frames_calculus_and_empty_authored_keys() {
        let binding = OpenFxParameterBinding::identity_time();
        let context = QueryContext::prepare(&binding, 7).expect("host temporal source");
        assert_eq!(context.kind, 1);
        for frame in [-f64::MAX, -3.25, -0.0, 0.0, 6.5, f64::MAX] {
            let value = context.answer(0, frame, 0.0, 0, 0).unwrap().1.value;
            assert_eq!(value[0].to_bits(), frame.to_bits());
            assert_eq!(&value[1..], &[0.0; 3]);
            assert_eq!(
                context.answer(1, frame, 0.0, 0, 0).unwrap().1.value,
                [1.0, 0.0, 0.0, 0.0]
            );
        }
        let large = 2_f64.powi(520);
        let delta = 2_f64.powi(469);
        for (start, end, area) in [
            (0.0, 2.0, 2.0),
            (2.0, 0.0, -2.0),
            (-3.0, -1.0, -4.0),
            (-2.0, 2.0, 0.0),
            (f64::MAX, f64::MAX, 0.0),
            (-f64::MAX, f64::MAX, 0.0),
            (f64::MAX, -f64::MAX, 0.0),
            (large, large + delta, 2_f64.powi(989) + 2_f64.powi(937)),
            (large + delta, large, -(2_f64.powi(989) + 2_f64.powi(937))),
        ] {
            assert_eq!(
                context.answer(2, start, end, 0, 0).unwrap().1.value,
                [area, 0.0, 0.0, 0.0]
            );
        }
        assert_eq!(context.answer(3, 0.0, 0.0, 0, 0).unwrap().1.key_count, 0);
        for direction in [-1, 0, 1] {
            let (status, result) = context.answer(5, -0.0, 0.0, 0, direction).unwrap();
            assert_eq!((status, result.key_index), (1, -1));
        }
        let encoded = serde_json::to_value(&binding).unwrap();
        assert_eq!(
            encoded["query_mode"],
            serde_json::json!({"mode":"identity_time"})
        );
        assert_eq!(
            serde_json::from_value::<OpenFxParameterBinding>(encoded).unwrap(),
            binding
        );
    }

    #[test]
    fn host_identity_time_refuses_invalid_queries_without_partial_output() {
        let context = QueryContext::prepare(&OpenFxParameterBinding::identity_time(), 1).unwrap();
        for (operation, start, end, index, expected) in [
            (0, f64::NAN, 0.0, 0, 11),
            (0, f64::INFINITY, 0.0, 0, 11),
            (1, f64::NEG_INFINITY, 0.0, 0, 11),
            (2, 0.0, f64::NAN, 0, 11),
            (2, 0.0, f64::MAX, 0, 11),
            (2, f64::MAX, 0.0, 0, 11),
            (4, 0.0, 0.0, -1, 10),
            (4, 0.0, 0.0, 0, 10),
            (5, f64::INFINITY, 0.0, 0, 11),
            (CHOICE_ORDINAL_DOMAIN_SIZE_QUERY, 0.0, 0.0, 0, 5),
            (-1, 0.0, 0.0, 0, 5),
        ] {
            let bytes_sentinel = b"unchanged".as_ptr();
            let mut output = NativeQueryResult {
                value: [-999.0; 4],
                string_value: c"unchanged".as_ptr(),
                string_length: 9,
                bytes_value: bytes_sentinel,
                bytes_length: 9,
                parametric_value: std::ptr::null(),
                key_count: 11,
                key_time: -999.0,
                key_index: -999,
            };
            // SAFETY: the immutable context and complete local ABI result remain live.
            assert_eq!(
                unsafe {
                    query(
                        (&context as *const QueryContext).cast(),
                        operation,
                        start,
                        end,
                        index,
                        0,
                        &mut output,
                    )
                },
                expected
            );
            assert_eq!(output.value, [-999.0; 4]);
            assert_eq!(output.string_value, c"unchanged".as_ptr());
            assert_eq!(output.bytes_value, bytes_sentinel);
            assert_eq!(output.bytes_length, 9);
            assert_eq!(
                (
                    output.string_length,
                    output.key_count,
                    output.key_time,
                    output.key_index
                ),
                (9, 11, -999.0, -999)
            );
        }
        for value in [
            OpenFxParameterValue::Boolean(false),
            OpenFxParameterValue::Integer(0),
            OpenFxParameterValue::Choice(0),
            OpenFxParameterValue::Double2([0.0; 2]),
            OpenFxParameterValue::String(String::new()),
        ] {
            let binding = OpenFxParameterBinding {
                value,
                query_mode: OpenFxParameterQueryMode::IdentityTime {},
            };
            assert!(QueryContext::prepare(&binding, 1).is_err());
            assert!(validate_parameters(&BTreeMap::from([("time".to_owned(), binding)])).is_err());
        }
        let extra = serde_json::json!({"value":{"kind":"double","value":0.0}, "query_mode":{"mode":"identity_time","time_scale":1}});
        assert!(serde_json::from_value::<OpenFxParameterBinding>(extra).is_err());
    }
    #[test]
    fn native_instance_ordinal_query_reports_a_bound_and_keeps_the_saved_index() {
        use mondrian_core::{automation::ParameterEnumOption, Keyframe};
        let mut descriptor =
            PropertyDescriptor::new("choice", "Choice", PropertyValue::Enum("0".into()))
                .with_enum_options(vec![ParameterEnumOption::new("0", "Initial", "choice.0")]);
        descriptor.schema.enum_domain = ParameterEnumDomain::InstanceOrdinal { max_options: 4 };
        let mut property = AnimatedProperty::from_descriptor(descriptor);
        property
            .set_exact_keyframe(Keyframe::from_preset(
                TimelineTime::ONE,
                PropertyValue::Enum("3".into()),
                InterpolationType::Hold,
            ))
            .unwrap();
        let binding = OpenFxParameterBinding::curve(
            OpenFxParameterValue::Choice(3),
            property,
            TimeScale::new(24, 1).unwrap(),
        );
        let query = QueryContext::prepare(&binding, 7).unwrap();
        let (_, domain) = query.answer(CHOICE_ORDINAL_DOMAIN_SIZE_QUERY, 0.0, 0.0, 0, 0).unwrap();
        assert_eq!((domain.key_count, domain.key_index), (0, 4));
        assert_eq!(
            query.value_at(24.0).unwrap(),
            OpenFxParameterValue::Choice(3)
        );
    }

    #[test]
    fn native_choice_hold_queries_preserve_indices_and_reject_nonhold() {
        use mondrian_core::{automation::ParameterEnumOption, Keyframe};
        let descriptor =
            PropertyDescriptor::new("choice", "Choice", PropertyValue::Enum("1".into()))
                .with_enum_options(
                    [
                        (0, "Same", i32::MAX),
                        (1, "Same", i32::MIN),
                        (2, "Third", 0),
                    ]
                    .map(|(index, label, rank)| {
                        ParameterEnumOption::new(
                            index.to_string(),
                            label,
                            format!("option.{index}"),
                        )
                        .with_display_rank(rank)
                    })
                    .to_vec(),
                );
        let mut property = AnimatedProperty::from_descriptor(descriptor);
        for (at, value) in [(TimelineTime::ZERO, "1"), (TimelineTime::ONE, "2")] {
            property
                .set_exact_keyframe(Keyframe::from_preset(
                    at,
                    PropertyValue::Enum(value.into()),
                    InterpolationType::Hold,
                ))
                .unwrap();
        }
        let before = property.clone();
        for interpolation in [InterpolationType::Linear, InterpolationType::Bezier] {
            assert!(property
                .set_exact_keyframe(Keyframe::from_preset(
                    TimelineTime::ZERO,
                    PropertyValue::Enum("0".into()),
                    interpolation
                ))
                .is_err());
            assert_eq!(property, before);
        }
        for key in ["-1", "3", "Same"] {
            assert!(property
                .set_exact_keyframe(Keyframe::from_preset(
                    TimelineTime::ZERO,
                    PropertyValue::Enum(key.into()),
                    InterpolationType::Hold
                ))
                .is_err());
            assert_eq!(property, before);
        }
        let binding = OpenFxParameterBinding::curve(
            OpenFxParameterValue::Choice(1),
            property.clone(),
            TimeScale::new(24, 1).unwrap(),
        );
        let context = QueryContext::prepare(&binding, 7).unwrap();
        assert_eq!((context.kind, context.revision), (4, 7));
        assert_eq!(
            context
                .answer(CHOICE_ORDINAL_DOMAIN_SIZE_QUERY, 0.0, 0.0, 0, 0)
                .unwrap()
                .1
                .key_count,
            3
        );
        // Generic Enum keys are broader than OFX ordinal Choice identity.
        for keys in [["0", "2", "3"], ["1", "0", "2"], ["0", "01", "2"]] {
            let mut descriptor = before.descriptor.clone();
            descriptor.schema.enum_options =
                keys.map(|key| ParameterEnumOption::new(key, key, key)).to_vec();
            descriptor.schema.default_value = PropertyValue::Enum(keys[0].into());
            let mut invalid = AnimatedProperty::from_descriptor(descriptor);
            for (at, key) in [(TimelineTime::ZERO, keys[0]), (TimelineTime::ONE, keys[2])] {
                invalid
                    .set_exact_keyframe(Keyframe::from_preset(
                        at,
                        PropertyValue::Enum(key.into()),
                        InterpolationType::Hold,
                    ))
                    .unwrap();
            }
            let invalid = OpenFxParameterBinding::curve(
                OpenFxParameterValue::Choice(0),
                invalid,
                TimeScale::new(24, 1).unwrap(),
            );
            let original = invalid.clone();
            assert!(QueryContext::prepare(&invalid, 9).is_err());
            assert_eq!(invalid, original);
        }

        for (frame, index) in [(-6.0, 1), (-0.0, 1), (23.0, 1), (24.0, 2), (30.0, 2)] {
            assert_eq!(
                context.value_at(frame).unwrap(),
                OpenFxParameterValue::Choice(index)
            );
        }
        assert_eq!(context.answer(3, 0.0, 0.0, 0, 0).unwrap().1.key_count, 2);
        assert_eq!(context.answer(4, 0.0, 0.0, 1, 0).unwrap().1.key_time, 24.0);
        assert_eq!(context.answer(5, 23.0, 0.0, 0, 1).unwrap().1.key_index, 1);
        for (operation, at, index, expected) in [
            (0, f64::NAN, 0, 11),
            (1, 6.0, 0, 5),
            (2, 0.0, 0, 5),
            (4, 0.0, 2, 10),
        ] {
            let mut output = NativeQueryResult::empty();
            output.value = [-999.0; 4];
            output.key_time = -999.0;
            // SAFETY: the immutable context and local ABI output outlive this query.
            assert_eq!(
                unsafe {
                    query(
                        (&context as *const QueryContext).cast(),
                        operation,
                        at,
                        24.0,
                        index,
                        0,
                        &mut output,
                    )
                },
                expected
            );
            assert_eq!(output.value, [-999.0; 4]);
            assert_eq!(output.key_time, -999.0);
        }
        property
            .set_exact_keyframe(Keyframe::from_preset(
                TimelineTime::ONE,
                PropertyValue::Enum("0".into()),
                InterpolationType::Hold,
            ))
            .unwrap();
        let changed = QueryContext::prepare(
            &OpenFxParameterBinding::curve(
                OpenFxParameterValue::Choice(1),
                property,
                TimeScale::new(24, 1).unwrap(),
            ),
            8,
        )
        .unwrap();
        assert_eq!(changed.revision, 8);
        assert_eq!(
            changed.value_at(24.0).unwrap(),
            OpenFxParameterValue::Choice(0)
        );
        assert_eq!(
            context.value_at(24.0).unwrap(),
            OpenFxParameterValue::Choice(2)
        );
        assert_eq!(context.source.as_ref(), Some(&binding.query_mode));
    }
}
