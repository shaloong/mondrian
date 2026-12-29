//! Return provisional private Bytes through a bounded parent-owned attachment.

use super::writable_attachment::{self, TargetReply, WritableAttachment};
use super::*;
use mondrian_core::{ParameterBytes, MAX_PARAMETER_BYTES};
use sha2::{Digest, Sha256};

/// Binary metadata on the control socket. Values use the same writable
/// attachment whether they update a static parameter or an explicit key.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum WriteReceipt {
    Set {
        entry: parameter_bytes::Entry,
        key_time: Option<f64>,
    },
    RemoveKey {
        name: String,
        frame: f64,
    },
    Replace {
        base: parameter_bytes::Entry,
        base_key: Option<f64>,
        keys: Vec<ReplacementKey>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReplacementKey {
    pub(super) frame: f64,
    pub(super) len: usize,
    pub(super) sha256: [u8; 32],
}

impl WriteReceipt {
    pub(super) fn name(&self) -> &str {
        match self {
            Self::Set { entry, .. } => &entry.name,
            Self::RemoveKey { name, .. } => name,
            Self::Replace { base, .. } => &base.name,
        }
    }

    pub(super) fn key_time(&self) -> Option<f64> {
        match self {
            Self::Set { key_time, .. } => *key_time,
            Self::RemoveKey { frame, .. } => Some(*frame),
            Self::Replace { .. } => None,
        }
    }

    pub(super) fn edits_curve(&self) -> bool {
        self.key_time().is_some() || matches!(self, Self::Replace { .. })
    }

    pub(super) fn may_install_static(&self) -> bool {
        !matches!(self, Self::Set { key_time: Some(_), .. })
    }

    fn key_count(&self) -> usize {
        match self {
            Self::Replace { keys, .. } => keys.len(),
            _ => usize::from(self.key_time().is_some()),
        }
    }

    fn conflicts(&self, name: &str, key_time: Option<f64>) -> bool {
        let own_time = self.key_time();
        self.name() == name && (own_time.is_none() || key_time.is_none() || own_time == key_time)
    }
}

pub(super) struct Readback {
    capacity: usize,
    backing: Option<WritableAttachment>,
}

impl Readback {
    pub(super) fn acquire(remaining: usize) -> Result<Self, OpenFxHostError> {
        // One shared backing plus one owned copy staged for the author. The
        // child already accounts for its native candidates in its instance grant.
        let padding = writable_attachment::extent(1)? - 1;
        let capacity = (remaining.saturating_sub(padding) / 2).min(MAX_PARAMETER_BYTES);
        let backing = (capacity != 0).then(|| WritableAttachment::acquire(capacity)).transpose()?;
        Ok(Self { capacity, backing })
    }

    pub(super) fn mapped_and_copy_bytes(&self) -> Result<usize, OpenFxHostError> {
        if self.capacity == 0 {
            return Ok(0);
        }
        writable_attachment::extent(self.capacity)?
            .checked_add(self.capacity)
            .ok_or_else(|| invalid("OpenFX parameter readback charge overflows"))
    }

    pub(super) fn target(
        &self,
        #[cfg(target_os = "macos")] transfer: Option<&mut source_transfer::Sender>,
    ) -> Result<Target, OpenFxHostError> {
        let backing = self
            .backing
            .as_ref()
            .map(|buffer| {
                buffer.reply(
                    #[cfg(target_os = "macos")]
                    transfer
                        .ok_or_else(|| invalid("OpenFX private Bytes has no descriptor sender"))?,
                )
            })
            .transpose()?;
        Ok(Target { capacity: self.capacity, backing })
    }

    pub(super) fn append_edits(
        &self,
        receipts: &[WriteReceipt],
        edits: &mut Vec<super::super::OverlayParameterEdit>,
        mut checkpoint: impl FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Vec<OpenFxKeyEdit>, OpenFxHostError> {
        if edits.len().saturating_add(receipts.len()) > super::super::overlay::MAX_OVERLAY_EDITS {
            return Err(invalid("OpenFX private edit count exceeds admission"));
        }
        let content = self.backing.as_ref().map_or(&[][..], WritableAttachment::contents);
        let mut content = content;
        let mut keys = Vec::new();
        let mut key_count = 0;
        for (index, receipt) in receipts.iter().enumerate() {
            checkpoint()?;
            let name = receipt.name();
            let key_time = receipt.key_time();
            key_count += receipt.key_count();
            if !valid_parameter_name(name)
                || key_count > MAX_OPENFX_BYTES_KEYS
                || key_time.is_some_and(|time| !time.is_finite())
                || edits.iter().any(|edit| edit.name == name)
                || receipts[..index].iter().any(|old| old.conflicts(name, key_time))
            {
                return Err(invalid(
                    "OpenFX private Bytes contains an invalid or duplicate edit",
                ));
            }
            match receipt {
                WriteReceipt::Set { entry, key_time } => {
                    let value = read_value(&mut content, entry.len, entry.sha256, &mut checkpoint)?;
                    if let Some(frame) = key_time {
                        keys.push(OpenFxKeyEdit::BytesKey {
                            name: entry.name.clone(),
                            frame: *frame,
                            value: Some(value),
                        });
                    } else {
                        edits.push(super::super::OverlayParameterEdit {
                            name: entry.name.clone(),
                            change: super::super::OverlayParameterChange::Value {
                                value: OpenFxParameterValue::Bytes(value),
                                key_frame: None,
                            },
                        });
                    }
                }
                WriteReceipt::RemoveKey { name, frame } => {
                    keys.push(OpenFxKeyEdit::BytesKey {
                        name: name.clone(),
                        frame: *frame,
                        value: None,
                    });
                }
                WriteReceipt::Replace { base, base_key, keys: replacement } => {
                    let mut previous = f64::NEG_INFINITY;
                    let mut value = if base_key.is_none() {
                        Some(read_value(
                            &mut content,
                            base.len,
                            base.sha256,
                            &mut checkpoint,
                        )?)
                    } else {
                        if base.len != 0 {
                            return Err(invalid(
                                "OpenFX Bytes replacement aliases an inline static value",
                            ));
                        }
                        None
                    };
                    let mut new_keys = Vec::with_capacity(replacement.len());
                    for key in replacement {
                        if !key.frame.is_finite() || key.frame <= previous {
                            return Err(invalid(
                                "OpenFX Bytes replacement key times are not ordered",
                            ));
                        }
                        previous = key.frame;
                        let bytes = read_value(&mut content, key.len, key.sha256, &mut checkpoint)?;
                        if *base_key == Some(key.frame) {
                            value = Some(bytes.clone());
                        }
                        new_keys.push((key.frame, bytes));
                    }
                    let value = value
                        .ok_or_else(|| invalid("OpenFX Bytes replacement lost its static key"))?;
                    keys.push(OpenFxKeyEdit::BytesReplace {
                        name: base.name.clone(),
                        base: value,
                        keys: new_keys,
                    });
                }
            }
        }
        checkpoint()?;
        Ok(keys)
    }
}

fn read_value(
    content: &mut &[u8],
    len: usize,
    digest: [u8; 32],
    checkpoint: &mut impl FnMut() -> Result<(), OpenFxHostError>,
) -> Result<ParameterBytes, OpenFxHostError> {
    let (value, rest) = content
        .split_at_checked(len)
        .ok_or_else(|| invalid("OpenFX private Bytes edit exceeds its writable grant"))?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).map_err(|error| unavailable(error.to_string()))?;
    for chunk in value.chunks(1024 * 1024) {
        checkpoint()?;
        bytes.extend_from_slice(chunk);
    }
    let value = ParameterBytes::new(bytes).map_err(|error| invalid(error.to_string()))?;
    if value.sha256() != digest {
        return Err(invalid("OpenFX private Bytes edit digest differs"));
    }
    *content = rest;
    Ok(value)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    capacity: usize,
    backing: Option<TargetReply>,
}

impl Target {
    pub(super) fn open(
        self,
        #[cfg(target_os = "macos")] receiver: Option<&source_transfer::Receiver>,
    ) -> Result<Writer, OpenFxHostError> {
        if self.capacity > MAX_PARAMETER_BYTES || (self.capacity != 0) != self.backing.is_some() {
            return Err(invalid("invalid OpenFX private Bytes grant"));
        }
        let mapping = self
            .backing
            .map(|backing| {
                let file = backing
                    .claim(
                        self.capacity,
                        #[cfg(target_os = "macos")]
                        receiver,
                    )?
                    .ok_or_else(|| invalid("OpenFX private Bytes grant has no writable backing"))?;
                // SAFETY: the authenticated supervisor reserved this fixed extent
                // and reads it only after this writer drops and sends its terminal.
                unsafe { memmap2::MmapOptions::new().len(self.capacity).map_mut(&file) }
                    .map_err(control_error)
            })
            .transpose()?;
        Ok(Writer {
            mapping,
            entries: Vec::new(),
            used: 0,
            key_count: 0,
        })
    }
}

pub(in crate::openfx_host) struct Writer {
    mapping: Option<memmap2::MmapMut>,
    entries: Vec<WriteReceipt>,
    used: usize,
    key_count: usize,
}

pub(in crate::openfx_host) enum CaptureEdit<'a> {
    Set {
        time: Option<f64>,
        value: &'a [u8],
    },
    RemoveKey(f64),
    Replace {
        value: &'a [u8],
        base_key: Option<f64>,
    },
    ReplacementKey {
        frame: f64,
        value: &'a [u8],
    },
}

impl Writer {
    pub(in crate::openfx_host) fn write(
        &mut self,
        name: &str,
        edit: CaptureEdit<'_>,
    ) -> Result<(), OpenFxHostError> {
        if let CaptureEdit::ReplacementKey { frame, value } = edit {
            if !frame.is_finite()
                || self.key_count == MAX_OPENFX_BYTES_KEYS
                || !matches!(self.entries.last(), Some(WriteReceipt::Replace { base, keys, .. })
                    if base.name == name && keys.last().is_none_or(|key| key.frame < frame))
            {
                return Err(invalid("invalid OpenFX Bytes replacement key"));
            }
            let key = self.write_value(value)?;
            let Some(WriteReceipt::Replace { keys, .. }) = self.entries.last_mut() else {
                unreachable!("replacement capture is synchronous")
            };
            keys.push(ReplacementKey { frame, len: value.len(), sha256: key });
            self.key_count += 1;
            return Ok(());
        }

        let key_time = match &edit {
            CaptureEdit::Set { time, .. } => *time,
            CaptureEdit::RemoveKey(frame) => Some(*frame),
            _ => None,
        };
        if !valid_parameter_name(name)
            || self.entries.len() >= super::super::overlay::MAX_OVERLAY_EDITS
            || key_time
                .is_some_and(|time| !time.is_finite() || self.key_count == MAX_OPENFX_BYTES_KEYS)
            || self.entries.iter().any(|entry| entry.conflicts(name, key_time))
        {
            return Err(invalid("invalid OpenFX private Bytes edit"));
        }
        let receipt = match edit {
            CaptureEdit::RemoveKey(frame) => {
                WriteReceipt::RemoveKey { name: name.to_owned(), frame }
            }
            CaptureEdit::Set { value, .. } => WriteReceipt::Set {
                entry: parameter_bytes::Entry {
                    name: name.to_owned(),
                    len: value.len(),
                    sha256: self.write_value(value)?,
                },
                key_time,
            },
            CaptureEdit::Replace { value, base_key } => WriteReceipt::Replace {
                base: parameter_bytes::Entry {
                    name: name.to_owned(),
                    len: value.len(),
                    sha256: self.write_value(value)?,
                },
                base_key,
                keys: Vec::new(),
            },
            CaptureEdit::ReplacementKey { .. } => unreachable!("handled replacement key"),
        };
        self.key_count += usize::from(key_time.is_some());
        self.entries.push(receipt);
        Ok(())
    }

    fn write_value(&mut self, value: &[u8]) -> Result<[u8; 32], OpenFxHostError> {
        let storage = self.mapping.as_deref_mut().unwrap_or(&mut []);
        let end = self
            .used
            .checked_add(value.len())
            .filter(|end| *end <= storage.len())
            .ok_or_else(|| invalid("OpenFX private Bytes exceeded the idle working grant"))?;
        storage[self.used..end].copy_from_slice(value);
        self.used = end;
        Ok(Sha256::digest(value).into())
    }

    pub(super) fn finish(self) -> Vec<WriteReceipt> {
        self.entries
    }
}

#[cfg(test)]
#[test]
fn replacement_can_share_its_static_value_with_an_exact_key() {
    let mut readback = Readback::acquire(2 + writable_attachment::extent(1).unwrap() - 1).unwrap();
    assert_eq!(readback.capacity, 1);
    readback.backing.as_mut().unwrap().contents_mut()[0] = 31;
    let base = parameter_bytes::Entry {
        name: "destination".into(),
        len: 0,
        sha256: Sha256::digest([]).into(),
    };
    let keys = vec![ReplacementKey {
        frame: 4.5,
        len: 1,
        sha256: Sha256::digest([31]).into(),
    }];
    let decoded = readback
        .append_edits(
            &[WriteReceipt::Replace {
                base: base.clone(),
                base_key: Some(4.5),
                keys: keys.clone(),
            }],
            &mut Vec::new(),
            || Ok(()),
        )
        .unwrap();
    let [OpenFxKeyEdit::BytesReplace { base: value, keys: recovered, .. }] = decoded.as_slice()
    else {
        panic!("expected one atomic replacement");
    };
    assert_eq!(value.as_slice(), &[31]);
    assert_eq!(recovered[0].0, 4.5);
    assert_eq!(
        recovered[0].1.as_slice().as_ptr(),
        value.as_slice().as_ptr()
    );
    assert!(readback
        .append_edits(
            &[WriteReceipt::Replace { base, base_key: Some(4.0), keys }],
            &mut Vec::new(),
            || Ok(()),
        )
        .is_err());
}

#[cfg(test)]
#[test]
#[ignore = "requires rebuilt standard Product and official SDK headers for BytesDefaultProbe"]
fn bytes_private_state_crosses_the_worker_boundary_and_replays_exactly() {
    const TEST: &str = "openfx_host::resident::private_state_bytes::bytes_private_state_crosses_the_worker_boundary_and_replays_exactly";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    use mondrian_core::{ColorFrameAlpha, ImageSampling, SampleAspectRatio};
    use mondrian_effects::{
        EffectColorDomain, EffectFloatFrame, EffectFrameExtent, EffectValueFormat,
        EffectWorkingPrecision,
    };
    const PAYLOAD: usize = 10 * 1024 * 1024;
    const STARTUP: u8 = 9;
    let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_BYTES_DEFAULT_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
    let plugin = inspection.unique_plugin("org.mondrian.fixture.bytes-default-a").unwrap();
    let description = describe_openfx_filter(&product, &inspection, &plugin.identifier).unwrap();
    assert!(description
        .buttons
        .iter()
        .any(|button| button.name == "apply-opaque" && button.enabled));
    assert!(description
        .buttons
        .iter()
        .any(|button| button.name == "disabled" && !button.enabled));
    assert!(description.parameters.iter().all(|parameter| parameter.name != "apply-opaque"));
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::PremultipliedFloat,
    );
    let geometry = EffectProjectGeometry::new(1, 1, SampleAspectRatio::SQUARE).unwrap();
    let source = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(1, 1),
        format,
        ImageSampling::UNIT_SQUARE,
        vec![[0.0, 0.0, 0.0, 1.0]],
    )
    .unwrap();
    let timing = OpenFxRenderTiming {
        frame: 0.0,
        frame_rate: 24.0,
        first_frame: 0.0,
        last_frame: 2.0,
    };
    let bind = |value| {
        BTreeMap::from([(
            "payload".to_owned(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Bytes(value)),
        )])
    };
    let initial = bind(ParameterBytes::new(vec![STARTUP; PAYLOAD]).unwrap());
    let open = || {
        let pending = OpenFxFilterSession::launch_selected_for_render(
            crate::openfx_host::OpenFxSessionRequest {
                helper: &product,
                inspection: &inspection,
                plugin,
                width: 1,
                height: 1,
                input_format: format,
                project_geometry: geometry,
                context: OpenFxContext::Filter,
                input_layout: OpenFxInputLayout::Source,
            },
            crate::openfx_host::OpenFxExecutionProfile {
                render_mode: OpenFxRenderMode::Independent,
                transport: OpenFxFrameTransport::Viewport,
                backend: OpenFxRenderBackend::Cpu,
                viewer_overlay: OpenFxOverlayMode::EFFECT_SCHEMA,
                callback_workers: 1,
                parameter_bytes_support: OpenFxBytesSupport::Static,
                opencl_device: None,
            },
            None,
            &mut || Ok(()),
        )
        .unwrap();
        let OpenFxStartup::Ready(mut session) = pending.advance(None, &mut || Ok(())).unwrap()
        else {
            panic!("private state worker did not become ready");
        };
        let output = session.render(&timing, &initial, &source, &mut || Ok(())).unwrap();
        assert_eq!(
            output.pixels(),
            &[[f32::from(STARTUP), 0.0, f32::from(STARTUP), 1.0]]
        );
        assert_eq!(session.retained_parameter_bytes(), 2 * PAYLOAD);
        let origin = OpenFxNativeFrameIdentity::from_feedback(&session.take_feedback().unwrap())
            .expect("startup pixels must have actual supervised provenance");
        (session, origin)
    };
    let deadline = || Instant::now() + DEADLINE;
    let native_headroom =
        OpenFxFilterSession::parameter_bytes_peak(OpenFxBytesSupport::Static) - 2 * PAYLOAD;
    let budget = native_headroom + 2 * PAYLOAD + writable_attachment::extent(1).unwrap() - 1;

    let (mut refused, origin) = open();
    assert!(refused.capture_private_state(origin, deadline(), budget - 2).is_err());
    assert!(
        !refused.has_published_invocation(origin),
        "a failed capture retires its publication"
    );

    let (mut session, origin) = open();
    let proposal = session.capture_private_state(origin, deadline(), budget).unwrap().unwrap();
    let [edit] = proposal.edits.as_slice() else {
        panic!("one private edit expected")
    };
    assert_eq!(edit.name, "payload");
    let Some(OpenFxParameterValue::Bytes(value)) = edit.value() else {
        panic!("typed private Bytes expected")
    };
    assert_eq!(value.as_slice().len(), PAYLOAD);
    assert!(value.as_slice().iter().enumerate().all(|(i, &v)| v == ((i + 17) % 251) as u8));
    let kind = crate::openfx_effect::register_selected_openfx_filter(
        &product,
        &inspection,
        &plugin.identifier,
    )
    .unwrap();
    let mut effect =
        mondrian_effects::instantiate_effect_node_with_project_geometry(kind, geometry).unwrap();
    effect.instantiate_for_clip("Bytes probe".into());
    let writes =
        crate::openfx_effect::lower_overlay_parameter_edits(&effect, proposal.edits.clone())
            .unwrap();
    let [write] = writes.as_slice() else {
        panic!("one authored value write expected")
    };
    let mutation = effect
        .properties
        .prepare_parameter_write(write, mondrian_core::TimelineTime::ZERO)
        .unwrap()
        .unwrap();
    effect.properties.apply_mutation(mutation).unwrap();
    let (_, property) = effect.properties.property_by_address(write.parameter()).unwrap();
    let mondrian_core::PropertyValue::Bytes(saved) = property.static_value() else {
        panic!("project must retain a typed Bytes value");
    };
    assert_eq!(saved, value);

    assert!(session.confirm_private_state(&proposal));
    let output = session.render(&timing, &bind(saved.clone()), &source, &mut || Ok(())).unwrap();
    // Four plugin-initiated notifications were observed during preparation.
    // The replay installs the bytes with no additional host notification.
    assert_eq!(
        output.pixels(),
        &[[17.0, 4.0 / 256.0, f32::from(STARTUP), 1.0]]
    );
    let committed =
        OpenFxNativeFrameIdentity::from_feedback(&session.take_feedback().unwrap()).unwrap();
    assert!(committed.same_instance(origin));
    assert!(session.capture_private_state(committed, deadline(), budget).unwrap().is_none());

    assert!(session
        .press_button(origin, deadline(), budget, "apply-opaque".to_owned())
        .is_err());
    let button = session
        .press_button(committed, deadline(), budget, "apply-opaque".to_owned())
        .unwrap()
        .expect("one button-side effect expected");
    let [edit] = button.edits.as_slice() else {
        panic!("one button edit expected")
    };
    let Some(OpenFxParameterValue::Bytes(button_value)) = edit.value() else {
        panic!("button must propose Bytes");
    };
    assert_eq!(button_value.as_slice(), &[42]);
    assert!(session.confirm_private_state(&button));
    let pressed = session
        .render(
            &timing,
            &bind(button_value.clone()),
            &source,
            &mut || Ok(()),
        )
        .unwrap();
    assert_eq!(
        pressed.pixels(),
        &[[42.0, 5.0 / 256.0, f32::from(STARTUP), 1.0]]
    );
    let pressed_owner =
        OpenFxNativeFrameIdentity::from_feedback(&session.take_feedback().unwrap()).unwrap();
    assert!(pressed_owner.same_instance(committed));
    assert_eq!(session.retained_parameter_bytes(), PAYLOAD + 1);

    let (mut stale, origin) = open();
    let proposal = stale.capture_private_state(origin, deadline(), budget).unwrap().unwrap();
    assert!(stale.confirm_private_state(&proposal));
    assert!(stale.render(&timing, &initial, &source, &mut || Ok(())).is_err());
    assert!(!stale.has_published_invocation(origin));
}
