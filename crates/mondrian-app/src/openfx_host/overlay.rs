//! Overlay commands own their data on both sides of the supervised channel.

use std::ffi::{c_char, c_int, c_void};

use serde::{Deserialize, Serialize};

use mondrian_effects::EffectProcessorFeedbackSnapshot;

use super::{
    valid_parameter_name, NativeFeedback, NativeSession, OpenFxParameterValue,
    MAX_PARAMETER_NAME_BYTES, MAX_STR_CHOICE_KEY_BYTES, OPENFX_MAX_STRING_BYTES,
};

const COMMANDS: usize = 256;
const POINTS: usize = 2048;
const TEXT_BYTES: usize = 16 * 1024;
// Capture owns the request's declared maxima. The complete response decoder
// may grow its command/point vectors geometrically, including short vectors.
pub(super) const TEMPORARY_COMMAND_BYTES: usize =
    3 * COMMANDS * std::mem::size_of::<OverlayCommand>()
        + (3 * POINTS + 3 * COMMANDS) * std::mem::size_of::<[f64; 2]>()
        + 2 * TEXT_BYTES;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum OverlayContent {
    None,
    Commands,
    LegacyRaster,
}

#[repr(C)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayGeometry {
    pub pixel_scale: [f64; 2],
    pub viewport_size: [f64; 2],
    /// OFX standard colours in OfxStandardColour order, in RGBA.
    pub palette: [[f32; 4]; 7],
}

impl OverlayGeometry {
    pub(crate) fn valid(&self) -> bool {
        self.pixel_scale
            .iter()
            .chain(&self.viewport_size)
            .all(|value| value.is_finite() && *value > 0.0)
            && Self::valid_palette(&self.palette)
    }

    pub(super) fn raster_extent(&self) -> Option<[u32; 2]> {
        self.viewport_size
            .iter()
            .all(|value| (1.0..=f64::from(u32::MAX)).contains(value) && value.fract() == 0.0)
            .then(|| self.viewport_size.map(|value| value as u32))
    }

    pub(crate) fn valid_palette(palette: &[[f32; 4]; 7]) -> bool {
        palette.iter().all(valid_colour)
    }
}

fn valid_colour(colour: &[f32; 4]) -> bool {
    colour.iter().all(|value| value.is_finite()) && (0.0..=1.0).contains(&colour[3])
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayCommand {
    pub colour: [f32; 4],
    pub line_width: f32,
    /// Discriminant of OfxDrawLineStipplePattern.
    pub stipple: i32,
    /// Discriminant of OfxDrawPrimitive. Text commands use Lines.
    pub primitive: i32,
    pub points: Vec<[f64; 2]>,
    pub text: Option<String>,
    pub text_alignment: i32,
}

impl OverlayCommand {
    fn valid(&self) -> bool {
        let count = self.points.len();
        valid_colour(&self.colour)
            && self.line_width.is_finite()
            && self.line_width >= 0.0
            && (0..=4).contains(&self.stipple)
            && self.points.iter().flatten().all(|value| value.is_finite())
            && if let Some(text) = &self.text {
                self.primitive == 0
                    && count == 1
                    && self.text_alignment & !0x1f == 0
                    && !text.contains('\0')
            } else {
                self.text_alignment == 0
                    && match self.primitive {
                        0 => count >= 2 && count.is_multiple_of(2),
                        1 | 2 => count >= 2,
                        3 | 5 => count == 2,
                        4 => count >= 3,
                        _ => false,
                    }
            }
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum OverlayResult {
    Drawn {
        commands: Vec<OverlayCommand>,
        redraw: bool,
    },
    RasterDrawn {
        redraw: bool,
    },
    LegacyPreparation {
        ready: bool,
    },
    Refused {
        status: i32,
    },
    Input {
        status: i32,
        redraw: bool,
        edits: Vec<OverlayParameterEdit>,
        edit_label: Option<String>,
        key_edit_group: Option<OverlayKeyEditGroup>,
    },
    Closed {
        status: i32,
    },
    Stale,
}

// Must match the native overlay return disposition in render.h.
pub(super) const PRIVATE_SYNC_FAILED: i32 = -120;
pub(super) const MAX_OVERLAY_EDITS: usize = 64;
const MAX_OVERLAY_PRIVATE_BYTES: usize = OPENFX_MAX_STRING_BYTES;
const MAX_OVERLAY_EDIT_LABEL_BYTES: usize = 256;
// The child keeps the latest offered typed values until the next render.
pub(super) const RETAINED_EDIT_PROPOSAL_BYTES: usize = MAX_OVERLAY_EDITS
    * (MAX_PARAMETER_NAME_BYTES
        + MAX_STR_CHOICE_KEY_BYTES
        + std::mem::size_of::<OverlayParameterEdit>())
    + MAX_OVERLAY_PRIVATE_BYTES;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayParameterEdit {
    pub name: String,
    pub(crate) change: OverlayParameterChange,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum OverlayParameterChange {
    Value {
        value: OpenFxParameterValue,
        key_frame: Option<f64>,
    },
    RemoveParametricKey {
        frame: f64,
    },
    ReplaceParametric {
        base: mondrian_core::ParametricCurves,
        keys: Vec<(f64, mondrian_core::ParametricCurves)>,
    },
}

impl OverlayParameterEdit {
    pub(crate) fn value(&self) -> Option<&OpenFxParameterValue> {
        match &self.change {
            OverlayParameterChange::Value { value, .. } => Some(value),
            _ => None,
        }
    }
}

impl OverlayParameterChange {
    fn key_frame(&self) -> Option<f64> {
        match self {
            Self::Value { key_frame, .. } => *key_frame,
            Self::RemoveParametricKey { frame } => Some(*frame),
            Self::ReplaceParametric { .. } => None,
        }
    }

    fn parametric_bytes(&self) -> usize {
        use super::parametric::proposal_bytes;
        match self {
            Self::Value {
                value: OpenFxParameterValue::ParametricCurves(value),
                ..
            } => proposal_bytes(value),
            Self::ReplaceParametric { base, keys } => {
                proposal_bytes(base)
                    + keys.iter().map(|(_, value)| proposal_bytes(value)).sum::<usize>()
            }
            _ => 0,
        }
    }

    fn valid(&self) -> bool {
        match self {
            Self::Value { value, key_frame } => {
                !matches!(value, OpenFxParameterValue::Bytes(_))
                    && value.valid_parameter_edit()
                    && key_frame.is_none_or(|frame| {
                        frame.is_finite()
                            && matches!(value, OpenFxParameterValue::ParametricCurves(_))
                    })
            }
            Self::RemoveParametricKey { frame } => frame.is_finite(),
            Self::ReplaceParametric { base, keys } => {
                super::parametric::admits(base)
                    && keys.windows(2).all(|pair| pair[0].0 < pair[1].0)
                    && keys.iter().all(|(time, shape)| {
                        time.is_finite()
                            && super::parametric::admits(shape)
                            && shape.domain() == base.domain()
                            && shape.channels().len() == base.channels().len()
                    })
            }
        }
    }
}

pub(super) fn valid_parameter_edits(edits: &[OverlayParameterEdit]) -> bool {
    edits.len() <= MAX_OVERLAY_EDITS
        && edits
            .iter()
            .filter_map(|edit| match edit.value() {
                Some(OpenFxParameterValue::String(value) | OpenFxParameterValue::Custom(value)) => {
                    Some(value.len())
                }
                _ => None,
            })
            .sum::<usize>()
            <= MAX_OVERLAY_PRIVATE_BYTES
        && edits.iter().map(|edit| edit.change.parametric_bytes()).sum::<usize>()
            <= super::parametric::MAX_PROPOSAL_BYTES
        && edits.iter().enumerate().all(|(index, edit)| {
            valid_parameter_name(&edit.name)
                && edit.change.valid()
                && edits[..index].iter().all(|prior| {
                    prior.name != edit.name
                        || (prior.change.key_frame() != edit.change.key_frame()
                            && !matches!(
                                prior.change,
                                OverlayParameterChange::ReplaceParametric { .. }
                            )
                            && !matches!(
                                edit.change,
                                OverlayParameterChange::ReplaceParametric { .. }
                            ))
                })
        })
}

fn valid_edit_label(label: &str) -> bool {
    !label.is_empty() && label.len() <= MAX_OVERLAY_EDIT_LABEL_BYTES && !label.contains('\0')
}

impl OverlayResult {
    pub(super) fn valid_for(&self, action: &OverlayAction, has_binary: bool) -> bool {
        match self {
            Self::Drawn { commands, .. } if matches!(action, OverlayAction::Draw { .. }) => {
                commands.len() <= COMMANDS
                    && commands.iter().map(|cmd| cmd.points.len()).sum::<usize>() <= POINTS
                    && commands
                        .iter()
                        .filter_map(|cmd| cmd.text.as_ref())
                        .map(String::len)
                        .sum::<usize>()
                        <= TEXT_BYTES
                    && commands.iter().all(OverlayCommand::valid)
            }
            Self::RasterDrawn { .. } => matches!(action, OverlayAction::DrawLegacy { .. }),
            Self::LegacyPreparation { .. } => matches!(action, OverlayAction::PrepareLegacy { .. }),
            Self::Refused { status } => {
                matches!(
                    action,
                    OverlayAction::Draw { .. }
                        | OverlayAction::DrawLegacy { .. }
                        | OverlayAction::PrepareLegacy { .. }
                ) && *status != 0
            }
            Self::Input { status, edits, edit_label, key_edit_group, .. } => match action {
                OverlayAction::Input { input, .. } => {
                    if key_edit_group.is_some()
                        && !matches!(
                            (status, input),
                            (0, OverlayInput::Key { gesture: Some(_), .. })
                        )
                    {
                        return false;
                    }
                    (!has_binary && edits.is_empty() && edit_label.is_none())
                        || ((has_binary || !edits.is_empty())
                            && edit_label.as_deref().is_none_or(valid_edit_label)
                            && matches!(status, 0 | 14)
                            && input.can_propose_edits(*status)
                            && valid_parameter_edits(edits)
                            && edits.iter().all(|edit| {
                                !matches!(edit.value(), Some(OpenFxParameterValue::String(_)))
                            })
                            && (matches!(
                                input,
                                OverlayInput::LivePen { phase: OverlayPenPhase::Up, .. }
                                    | OverlayInput::Key { .. }
                            ) || edits.iter().all(|edit| {
                                !matches!(edit.value(), Some(OpenFxParameterValue::Custom(_)))
                            })))
                }
                _ => false,
            },
            Self::Stale => action.frame_sequence().is_some(),
            Self::Closed { .. } => matches!(action, OverlayAction::Close),
            _ => false,
        }
    }
}

/// Position accompanying one OFX pen callback, in both OFX coordinate spaces.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayPen {
    pub canonical: [f64; 2],
    pub viewport: [i32; 2],
    pub pressure: f64,
}

/// Phase of an edit-producing gesture that can continue on a replacement frame.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayPenPhase {
    Down,
    Motion,
    Up,
}

/// The distinct key actions exposed by the OFX Interact suite.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayKeyPhase {
    Down,
    Repeat,
    Up,
}

/// Native parameter-suite edit transition across keyboard callbacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayKeyEditGroup {
    Begin,
    Continue,
    End,
}

/// One ordered Interact event for an already created Viewer overlay.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "event",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum OverlayInput {
    GainFocus,
    LoseFocus,
    PenDown {
        geometry: OverlayPen,
        authoring: bool,
    },
    PenMotion(OverlayPen),
    PenUp(OverlayPen),
    LivePen {
        phase: OverlayPenPhase,
        geometry: OverlayPen,
        gesture: std::num::NonZeroU64,
    },
    Key {
        phase: OverlayKeyPhase,
        symbol: i32,
        text: String,
        gesture: Option<std::num::NonZeroU64>,
    },
}

impl OverlayInput {
    fn pen(&self) -> Option<OverlayPen> {
        match self {
            Self::PenDown { geometry, .. } | Self::LivePen { geometry, .. } => Some(*geometry),
            Self::PenMotion(pen) | Self::PenUp(pen) => Some(*pen),
            Self::GainFocus | Self::LoseFocus | Self::Key { .. } => None,
        }
    }

    fn can_propose_edits(&self, status: i32) -> bool {
        match self {
            Self::Key { gesture: Some(_), .. } => status == 0,
            Self::LivePen { phase: OverlayPenPhase::Down, .. } => status == 0,
            Self::LivePen { .. } | Self::PenUp(_) => true,
            _ => false,
        }
    }

    pub(crate) fn allows_bytes_edits(&self) -> bool {
        matches!(
            self,
            Self::LivePen { .. } | Self::Key { gesture: Some(_), .. }
        )
    }

    pub(super) fn valid(&self) -> bool {
        if let Self::Key { symbol, text, .. } = self {
            return *symbol >= 0 && text.len() <= OPENFX_MAX_STRING_BYTES && !text.contains('\0');
        }
        self.pen().is_none_or(|pen| {
            pen.canonical.into_iter().all(f64::is_finite) && (0.0..=1.0).contains(&pen.pressure)
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum OverlayAction {
    Draw {
        frame_sequence: u64,
        geometry: OverlayGeometry,
    },
    DrawLegacy {
        frame_sequence: u64,
        geometry: OverlayGeometry,
        clip_projection: [f64; 6],
    },
    PrepareLegacy {
        frame_sequence: u64,
    },
    Input {
        frame_sequence: u64,
        geometry: OverlayGeometry,
        input: OverlayInput,
    },
    Close,
}

impl OverlayAction {
    pub(super) fn raster_layout(
        &self,
    ) -> Result<Option<([u32; 2], usize)>, super::OpenFxHostError> {
        let Self::DrawLegacy { geometry, clip_projection, .. } = self else {
            return Ok(None);
        };
        let [xx, xy, _, yx, yy, _] = *clip_projection;
        let determinant = xx * yy - xy * yx;
        let extent = geometry
            .raster_extent()
            .filter(|_| {
                geometry.valid()
                    && clip_projection.iter().all(|value| value.is_finite())
                    && determinant.is_finite()
                    && determinant != 0.0
            })
            .ok_or_else(|| super::invalid("legacy Viewer overlay projection is invalid"))?;
        let [width, height] = extent.map(|axis| axis as usize);
        let bytes = width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| super::invalid("legacy Viewer overlay byte size overflows"))?;
        Ok(Some((extent, bytes)))
    }

    pub(super) fn allows_bytes_edits(&self) -> bool {
        matches!(self, Self::Input { input, .. } if input.allows_bytes_edits())
    }

    pub(super) fn frame_sequence(&self) -> Option<u64> {
        match self {
            Self::Draw { frame_sequence, .. }
            | Self::DrawLegacy { frame_sequence, .. }
            | Self::PrepareLegacy { frame_sequence }
            | Self::Input { frame_sequence, .. } => Some(*frame_sequence),
            Self::Close => None,
        }
    }
}

#[repr(C)]
struct NativeOverlayCommand {
    colour: [f32; 4],
    line_width: f32,
    stipple: c_int,
    primitive: c_int,
    points: *const [f64; 2],
    point_count: usize,
    text: *const c_char,
    text_bytes: usize,
    text_alignment: c_int,
}

#[repr(C)]
struct NativeOverlayInput {
    canonical: [f64; 2],
    viewport: [c_int; 2],
    pressure: f64,
    kind: c_int,
    authoring: c_int,
    gesture: u64,
    key_symbol: c_int,
    key_text: *const c_char,
    key_text_bytes: usize,
}

type NativeBytesEditEmit = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    usize,
    *const f64,
    c_int,
    *const u8,
    usize,
) -> c_int;
type NativeOverlayEditEmit = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    usize,
    c_int,
    *const [f64; 4],
    *const c_void,
    usize,
    *const f64,
) -> c_int;

unsafe extern "C" {
    fn mondrian_openfx_session_overlay_content(session: *mut c_void) -> c_int;
    fn mondrian_openfx_session_input_overlay(
        session: *mut c_void,
        geometry: *const OverlayGeometry,
        input: *const NativeOverlayInput,
        context: *mut c_void,
        emit: NativeOverlayEditEmit,
        emit_bytes: Option<NativeBytesEditEmit>,
        emit_label: unsafe extern "C" fn(*mut c_void, *const c_char, usize) -> c_int,
        capture_keyframes: c_int,
        redraw: *mut c_int,
        key_edit_group: *mut c_int,
        feedback: *mut NativeFeedback,
        reported: *mut c_int,
    ) -> c_int;
    fn mondrian_openfx_session_draw_overlay(
        session: *mut c_void,
        geometry: *const OverlayGeometry,
        context: *mut c_void,
        emit: unsafe extern "C" fn(*mut c_void, *const NativeOverlayCommand) -> c_int,
        commands: usize,
        points: usize,
        text_bytes: usize,
        redraw: *mut c_int,
        feedback: *mut NativeFeedback,
        reported: *mut c_int,
    ) -> c_int;
    fn mondrian_openfx_session_prepare_legacy_overlay(session: *mut c_void) -> c_int;
    fn mondrian_openfx_session_draw_legacy_overlay(
        session: *mut c_void,
        geometry: *const OverlayGeometry,
        clip_projection: *const f64,
        width: u32,
        height: u32,
        rgba: *mut u8,
        bytes: usize,
        redraw: *mut c_int,
        feedback: *mut NativeFeedback,
        reported: *mut c_int,
    ) -> c_int;
    fn mondrian_openfx_session_capture_private_state(
        session: *mut c_void,
        context: *mut c_void,
        emit: NativeOverlayEditEmit,
        emit_bytes: Option<NativeBytesEditEmit>,
        feedback: *mut NativeFeedback,
        reported: *mut c_int,
    ) -> c_int;
    fn mondrian_openfx_session_press_button(
        session: *mut c_void,
        name: *const c_char,
        name_length: usize,
        context: *mut c_void,
        emit: NativeOverlayEditEmit,
        emit_bytes: Option<NativeBytesEditEmit>,
        feedback: *mut NativeFeedback,
        reported: *mut c_int,
    ) -> c_int;
    fn mondrian_openfx_session_close_overlay(
        session: *mut c_void,
        feedback: *mut NativeFeedback,
        reported: *mut c_int,
    ) -> c_int;
}

#[derive(Default)]
struct ParameterEditCapture<'a> {
    binary: Option<&'a mut super::resident::private_state_bytes::Writer>,
    private_bytes: usize,
    parametric_bytes: usize,
    edits: Vec<OverlayParameterEdit>,
    label: Option<String>,
}

unsafe extern "C" fn emit_private_state_bytes(
    context: *mut c_void,
    name: *const c_char,
    name_bytes: usize,
    key_time: *const f64,
    kind: c_int,
    data: *const u8,
    len: usize,
) -> c_int {
    if context.is_null()
        || name.is_null()
        || !(1..=MAX_PARAMETER_NAME_BYTES).contains(&name_bytes)
        || len > mondrian_core::MAX_PARAMETER_BYTES
        || (data.is_null() && len != 0)
    {
        return 0;
    }
    // SAFETY: the serial capture callback lends a stationary context and the
    // host-owned native candidate borrows through this callback only.
    let capture = unsafe { &mut *context.cast::<ParameterEditCapture<'_>>() };
    let name = unsafe { std::slice::from_raw_parts(name.cast::<u8>(), name_bytes) };
    let Ok(name) = std::str::from_utf8(name) else {
        return 0;
    };
    let Some(writer) = capture.binary.as_deref_mut() else {
        return 0;
    };
    let contents = if len == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(data, len) }
    };
    // SAFETY: an optional key coordinate lives with the native edit.
    let key_time = unsafe { key_time.as_ref() }.copied();
    use super::resident::private_state_bytes::CaptureEdit;
    let edit = match (kind, key_time) {
        (0, time) => CaptureEdit::Set { time, value: contents },
        (1, Some(frame)) if data.is_null() && len == 0 => CaptureEdit::RemoveKey(frame),
        (2, None) => CaptureEdit::Replace { value: contents, base_key: None },
        (2, Some(frame)) if frame.is_finite() && len == 0 && data.is_null() => {
            CaptureEdit::Replace { value: contents, base_key: Some(frame) }
        }
        (3, Some(frame)) => CaptureEdit::ReplacementKey { frame, value: contents },
        _ => return 0,
    };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| writer.write(name, edit)))
        .is_ok_and(|result| result.is_ok()) as c_int
}

unsafe extern "C" fn emit_edit_label(
    context: *mut c_void,
    name: *const c_char,
    name_bytes: usize,
) -> c_int {
    if name.is_null() || !(1..=MAX_OVERLAY_EDIT_LABEL_BYTES).contains(&name_bytes) {
        return 0;
    }
    // SAFETY: the names and exclusive capture are borrowed only during the
    // synchronous call while the native gesture and its label are live.
    let capture = unsafe { &mut *context.cast::<ParameterEditCapture<'_>>() };
    let bytes = unsafe { std::slice::from_raw_parts(name.cast::<u8>(), name_bytes) };
    let Ok(label) = std::str::from_utf8(bytes) else {
        return 0;
    };
    if capture.label.is_some() || !valid_edit_label(label) {
        return 0;
    }
    capture.label = Some(label.to_owned());
    1
}

unsafe extern "C" fn emit_parameter_edit(
    context: *mut c_void,
    name: *const c_char,
    name_bytes: usize,
    kind: c_int,
    values: *const [f64; 4],
    payload: *const c_void,
    key_bytes: usize,
    key_frame: *const f64,
) -> c_int {
    if context.is_null()
        || name.is_null()
        || values.is_null()
        || !(1..=MAX_PARAMETER_NAME_BYTES).contains(&name_bytes)
    {
        return 0;
    }
    // SAFETY: the caller owns the validated host descriptor name for the
    // synchronous callback and supplies the exclusive capture context.
    let capture = unsafe { &mut *context.cast::<ParameterEditCapture<'_>>() };
    let bytes = unsafe { std::slice::from_raw_parts(name.cast::<u8>(), name_bytes) };
    let Ok(name) = std::str::from_utf8(bytes) else {
        return 0;
    };
    if capture.edits.len() >= MAX_OVERLAY_EDITS || !valid_parameter_name(name) {
        return 0;
    }
    // SAFETY: the native staging entry owns the optional coordinate for this call.
    let key_frame = unsafe { key_frame.as_ref() }.copied();
    if key_frame.is_some_and(|frame| !frame.is_finite()) {
        return 0;
    }
    if matches!(
        kind,
        super::NATIVE_PARAMETER_PARAMETRIC | PARAMETRIC_REMOVE_KEY | PARAMETRIC_REPLACE
    ) {
        if key_bytes != 0 {
            return 0;
        }
        // SAFETY: These discriminants are emitted only by the matched host
        // adapter, which owns the typed shape/table for this synchronous call.
        let Some(change) = (unsafe { capture_parametric(capture, kind, payload, key_frame) })
        else {
            return 0;
        };
        capture.edits.push(OverlayParameterEdit { name: name.to_owned(), change });
        return 1;
    }
    if key_frame.is_some() {
        return 0;
    }
    let key = payload.cast::<c_char>();
    let value = if kind == 5 {
        if key.is_null() || !(1..=MAX_STR_CHOICE_KEY_BYTES).contains(&key_bytes) {
            return 0;
        }
        // SAFETY: The native emitter borrows the staged key bytes for the
        // duration of the synchronous callback. Copy before returning.
        let key = unsafe { std::slice::from_raw_parts(key.cast::<u8>(), key_bytes) };
        let Ok(key) = std::str::from_utf8(key) else {
            return 0;
        };
        if !super::valid_str_choice_key(key) {
            return 0;
        }
        OpenFxParameterValue::StrChoice(key.to_owned())
    } else if matches!(kind, 6 | 13) {
        let Some(total) = capture.private_bytes.checked_add(key_bytes) else {
            return 0;
        };
        if key.is_null() || total > MAX_OVERLAY_PRIVATE_BYTES {
            return 0;
        }
        // SAFETY: The native C++ instance retains the bounded staged UTF-8
        // candidate for the duration of this synchronous copy.
        let contents = unsafe { std::slice::from_raw_parts(key.cast::<u8>(), key_bytes) };
        let Ok(contents) = std::str::from_utf8(contents) else {
            return 0;
        };
        if contents.contains('\0') {
            return 0;
        }
        capture.private_bytes = total;
        if kind == 13 {
            OpenFxParameterValue::Custom(contents.to_owned())
        } else {
            OpenFxParameterValue::String(contents.to_owned())
        }
    } else {
        if !key.is_null() || key_bytes != 0 {
            return 0;
        }
        // SAFETY: The native emitter borrows four components from the staged edit.
        let Some(value) = OpenFxParameterValue::from_native_numeric(kind, unsafe { *values })
        else {
            return 0;
        };
        value
    };
    capture.edits.push(OverlayParameterEdit {
        name: name.to_owned(),
        change: OverlayParameterChange::Value { value, key_frame: None },
    });
    1
}

// The remaining Parametric edit discriminants in render.h.
const PARAMETRIC_REMOVE_KEY: c_int = 18;
const PARAMETRIC_REPLACE: c_int = 19;

#[repr(C)]
struct NativeParametricKey {
    time: f64,
    shape: *const mondrian_core::ParametricCurves,
}

#[repr(C)]
struct NativeParametricReplacement {
    base: *const mondrian_core::ParametricCurves,
    keys: *const NativeParametricKey,
    key_count: usize,
}

unsafe fn capture_parametric(
    capture: &mut ParameterEditCapture<'_>,
    kind: c_int,
    payload: *const c_void,
    key_frame: Option<f64>,
) -> Option<OverlayParameterChange> {
    use super::parametric::{admits, proposal_bytes, MAX_PROPOSAL_BYTES, PROPOSAL_SHAPE_OVERHEAD};
    let mut retain = |shape: *const mondrian_core::ParametricCurves| {
        // SAFETY: Every opaque value is a Rust-owned snapshot lent by C++.
        let shape = unsafe { shape.as_ref() }.filter(|shape| admits(shape))?;
        capture.parametric_bytes = capture
            .parametric_bytes
            .checked_add(proposal_bytes(shape))
            .filter(|bytes| *bytes <= MAX_PROPOSAL_BYTES)?;
        Some(shape.clone())
    };
    match (kind, key_frame) {
        (super::NATIVE_PARAMETER_PARAMETRIC, key_frame) => Some(OverlayParameterChange::Value {
            key_frame,
            value: OpenFxParameterValue::ParametricCurves(retain(payload.cast())?),
        }),
        (PARAMETRIC_REMOVE_KEY, Some(frame)) if payload.is_null() => {
            Some(OverlayParameterChange::RemoveParametricKey { frame })
        }
        (PARAMETRIC_REPLACE, None) => {
            // SAFETY: The native emitter owns the complete view for this call.
            let replacement = unsafe { payload.cast::<NativeParametricReplacement>().as_ref() }?;
            let base = retain(replacement.base)?;
            if replacement.key_count == 0 {
                return Some(OverlayParameterChange::ReplaceParametric { base, keys: Vec::new() });
            }
            // Every shape costs at least the fixed metadata included in proposal_bytes.
            if replacement.key_count > MAX_PROPOSAL_BYTES / PROPOSAL_SHAPE_OVERHEAD
                || replacement.keys.is_null()
            {
                return None;
            }
            // SAFETY: The native emitter lends exactly key_count entries.
            let input =
                unsafe { std::slice::from_raw_parts(replacement.keys, replacement.key_count) };
            let keys = input
                .iter()
                .map(|key| Some((key.time, retain(key.shape)?)))
                .collect::<Option<Vec<_>>>()?;
            let change = OverlayParameterChange::ReplaceParametric { base, keys };
            change.valid().then_some(change)
        }
        _ => None,
    }
}

struct Capture {
    commands: Vec<OverlayCommand>,
    points_left: usize,
    bytes_left: usize,
}

unsafe extern "C" fn capture(context: *mut c_void, command: *const NativeOverlayCommand) -> c_int {
    if context.is_null() || command.is_null() {
        return 0;
    }
    // SAFETY: the host bridge calls synchronously with this function's unique
    // Capture and a live command. The command payloads last through the call.
    let (batch, cmd) = unsafe { (&mut *context.cast::<Capture>(), &*command) };
    if batch.commands.len() >= COMMANDS
        || cmd.point_count == 0
        || cmd.point_count > batch.points_left
        || cmd.text_bytes > batch.bytes_left
        || cmd.points.is_null()
    {
        return 0;
    }
    // SAFETY: the C++ bridge checks the OfxPointD layout and its Draw suite
    // supplies a non-null array of the declared count, bounded above.
    let native_points = unsafe { std::slice::from_raw_parts(cmd.points, cmd.point_count) };
    let mut points = Vec::new();
    if points.try_reserve_exact(native_points.len()).is_err() {
        return 0;
    }
    points.extend_from_slice(native_points);

    let text = if cmd.text.is_null() {
        if cmd.text_bytes != 0 {
            return 0;
        }
        None
    } else {
        // SAFETY: the Draw suite bounds and measures these live text bytes.
        let bytes = unsafe { std::slice::from_raw_parts(cmd.text.cast::<u8>(), cmd.text_bytes) };
        let Ok(value) = std::str::from_utf8(bytes) else {
            return 0;
        };
        let mut owned = String::new();
        if owned.try_reserve_exact(value.len()).is_err() {
            return 0;
        }
        owned.push_str(value);
        Some(owned)
    };
    let owned = OverlayCommand {
        colour: cmd.colour,
        line_width: cmd.line_width,
        stipple: cmd.stipple,
        primitive: cmd.primitive,
        points,
        text,
        text_alignment: cmd.text_alignment,
    };
    if !owned.valid() || batch.commands.try_reserve(1).is_err() {
        return 0;
    }
    batch.points_left -= cmd.point_count;
    batch.bytes_left -= cmd.text_bytes;
    batch.commands.push(owned);
    1
}

pub(super) struct NativeOverlayCompletion {
    pub result: OverlayResult,
    pub feedback: Option<EffectProcessorFeedbackSnapshot>,
}

impl NativeSession {
    pub(super) fn overlay_content(&self) -> Result<OverlayContent, super::OpenFxHostError> {
        // SAFETY: the native handle belongs to this worker thread, and the
        // query borrows only its selected description during this call.
        let content = unsafe { mondrian_openfx_session_overlay_content(self.handle.as_ptr()) };
        match content {
            0 => Ok(OverlayContent::None),
            1 => Ok(OverlayContent::Commands),
            2 => Ok(OverlayContent::LegacyRaster),
            _ => Err(super::invalid("native Viewer overlay content is invalid")),
        }
    }

    pub(super) fn draw_overlay(
        &mut self,
        geometry: &OverlayGeometry,
    ) -> Result<NativeOverlayCompletion, c_int> {
        let mut batch = Capture {
            commands: Vec::new(),
            points_left: POINTS,
            bytes_left: TEXT_BYTES,
        };
        let mut redraw = 0;
        let mut reported = 0;
        // SAFETY: this native handle is on its owner thread. Both borrows and
        // the callback are scoped to the serial Draw action.
        let status = unsafe {
            mondrian_openfx_session_draw_overlay(
                self.handle.as_ptr(),
                geometry,
                (&mut batch as *mut Capture).cast(),
                capture,
                COMMANDS,
                POINTS,
                TEXT_BYTES,
                &mut redraw,
                &raw mut self.report.feedback,
                &mut reported,
            )
        };
        let result = if status == 0 {
            OverlayResult::Drawn { commands: batch.commands, redraw: redraw != 0 }
        } else {
            OverlayResult::Refused { status }
        };
        self.complete_overlay(result, reported)
    }

    pub(super) fn prepare_legacy_overlay(&mut self) -> NativeOverlayCompletion {
        // SAFETY: this is the serial native owner. Preparation lends no image
        // or plugin callback to the driver initialization worker.
        let status =
            unsafe { mondrian_openfx_session_prepare_legacy_overlay(self.handle.as_ptr()) };
        let result = match status {
            0 | 14 => OverlayResult::LegacyPreparation { ready: status == 0 },
            status => OverlayResult::Refused { status },
        };
        NativeOverlayCompletion { result, feedback: None }
    }

    pub(super) fn draw_legacy_overlay(
        &mut self,
        geometry: &OverlayGeometry,
        clip_projection: &[f64; 6],
        [width, height]: [u32; 2],
        rgba: &mut [u8],
    ) -> Result<NativeOverlayCompletion, c_int> {
        let mut redraw = 0;
        let mut reported = 0;
        // SAFETY: the selected native owner is on this thread. Geometry and
        // the exact writable mapping remain borrowed until native Draw returns.
        let status = unsafe {
            mondrian_openfx_session_draw_legacy_overlay(
                self.handle.as_ptr(),
                geometry,
                clip_projection.as_ptr(),
                width,
                height,
                rgba.as_mut_ptr(),
                rgba.len(),
                &mut redraw,
                &raw mut self.report.feedback,
                &mut reported,
            )
        };
        let result = if status == 0 {
            OverlayResult::RasterDrawn { redraw: redraw != 0 }
        } else {
            OverlayResult::Refused { status }
        };
        self.complete_overlay(result, reported)
    }

    pub(super) fn input_overlay(
        &mut self,
        geometry: &OverlayGeometry,
        input: OverlayInput,
        binary: Option<&mut super::resident::private_state_bytes::Writer>,
        capture_keyframes: bool,
    ) -> Result<NativeOverlayCompletion, c_int> {
        let pen = input.pen().unwrap_or(OverlayPen {
            canonical: [0.0; 2],
            viewport: [0; 2],
            pressure: 0.0,
        });
        let (key_symbol, key_text) = match &input {
            OverlayInput::Key { symbol, text, .. } => (*symbol, text.as_str()),
            _ => (0, ""),
        };
        let event = NativeOverlayInput {
            canonical: pen.canonical,
            viewport: pen.viewport,
            pressure: pen.pressure,
            kind: match input {
                OverlayInput::GainFocus => 0,
                OverlayInput::LoseFocus => 1,
                OverlayInput::PenDown { .. } => 2,
                OverlayInput::PenMotion(_) => 3,
                OverlayInput::PenUp(_) => 4,
                OverlayInput::LivePen { phase, .. } => match phase {
                    OverlayPenPhase::Down => 2,
                    OverlayPenPhase::Motion => 3,
                    OverlayPenPhase::Up => 4,
                },
                OverlayInput::Key { phase, .. } => match phase {
                    OverlayKeyPhase::Down => 5,
                    OverlayKeyPhase::Repeat => 6,
                    OverlayKeyPhase::Up => 7,
                },
            },
            authoring: i32::from(matches!(
                input,
                OverlayInput::PenDown { authoring: true, .. }
                    | OverlayInput::Key { gesture: Some(_), .. }
            )),
            gesture: match input {
                OverlayInput::LivePen { gesture, .. }
                | OverlayInput::Key { gesture: Some(gesture), .. } => gesture.get(),
                _ => 0,
            },
            key_symbol,
            key_text: key_text.as_ptr().cast(),
            key_text_bytes: key_text.len(),
        };
        let emit_bytes = binary.is_some().then_some(emit_private_state_bytes as _);
        let mut capture = ParameterEditCapture { binary, ..Default::default() };
        let mut redraw = 0;
        let mut key_edit_group = 0;
        let mut reported = 0;
        // SAFETY: the serial native owner retains the live handle and report.
        // The view and event are valid only during this synchronous call.
        let status = unsafe {
            mondrian_openfx_session_input_overlay(
                self.handle.as_ptr(),
                geometry,
                &event,
                (&raw mut capture).cast(),
                emit_parameter_edit,
                emit_bytes,
                emit_edit_label,
                i32::from(capture_keyframes),
                &mut redraw,
                &mut key_edit_group,
                &raw mut self.report.feedback,
                &mut reported,
            )
        };
        if !matches!(status, 0 | 14) {
            capture = ParameterEditCapture::default();
        }
        let key_edit_group = match key_edit_group {
            0 => None,
            1 => Some(OverlayKeyEditGroup::Begin),
            2 => Some(OverlayKeyEditGroup::Continue),
            3 => Some(OverlayKeyEditGroup::End),
            _ => return Err(11), // kOfxStatErrValue
        };
        self.complete_overlay(
            OverlayResult::Input {
                status,
                redraw: redraw != 0,
                edits: capture.edits,
                edit_label: capture.label,
                key_edit_group,
            },
            reported,
        )
    }

    pub(super) fn capture_private_state(
        &mut self,
        button: Option<&str>,
        binary: Option<&mut super::resident::private_state_bytes::Writer>,
    ) -> Result<
        (
            c_int,
            Vec<OverlayParameterEdit>,
            mondrian_effects::EffectProcessorFeedbackSnapshot,
        ),
        c_int,
    > {
        let emit_bytes = binary.is_some().then_some(emit_private_state_bytes as _);
        let mut capture = ParameterEditCapture { binary, ..Default::default() };
        let mut reported = 0;
        // SAFETY: this serial worker exclusively borrows the native owner,
        // callback capture and feedback storage for this synchronous action.
        let status = unsafe {
            if let Some(name) = button {
                mondrian_openfx_session_press_button(
                    self.handle.as_ptr(),
                    name.as_ptr().cast(),
                    name.len(),
                    (&raw mut capture).cast(),
                    emit_parameter_edit,
                    emit_bytes,
                    &raw mut self.report.feedback,
                    &mut reported,
                )
            } else {
                mondrian_openfx_session_capture_private_state(
                    self.handle.as_ptr(),
                    (&raw mut capture).cast(),
                    emit_parameter_edit,
                    emit_bytes,
                    &raw mut self.report.feedback,
                    &mut reported,
                )
            }
        };
        if reported != 1 {
            return Err(status);
        }
        if status != 0 {
            capture.edits.clear();
        }
        Ok((status, capture.edits, self.report.feedback.decode()?))
    }

    pub(super) fn close_overlay(&mut self) -> Result<NativeOverlayCompletion, c_int> {
        let mut reported = 0;
        // SAFETY: the worker owns the live handle and its preallocated report.
        let status = unsafe {
            mondrian_openfx_session_close_overlay(
                self.handle.as_ptr(),
                &raw mut self.report.feedback,
                &mut reported,
            )
        };
        self.complete_overlay(OverlayResult::Closed { status }, reported)
    }

    fn complete_overlay(
        &self,
        result: OverlayResult,
        reported: c_int,
    ) -> Result<NativeOverlayCompletion, c_int> {
        let feedback = match reported {
            0 => None,
            1 => Some(self.report.feedback.decode()?),
            _ => return Err(6),
        };
        Ok(NativeOverlayCompletion { result, feedback })
    }
}
