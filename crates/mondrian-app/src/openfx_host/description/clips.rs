//! Copied declared Clip facts from the same cold native description as parameters.
use super::*;

// One Output and the domain's maximum nonzero u16 input-slot count. The existing
// whole-response byte budget remains independent of this traversal bound.
pub(super) const MAX_CLIP_DEFINITIONS: usize = u16::MAX as usize + 1;

/// OFX component family on a Clip descriptor or a native image view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(i32)]
pub enum OpenFxClipComponent {
    /// Four color/alpha components.
    Rgba = 4,
    /// Three color components.
    Rgb = 3,
    /// One alpha component.
    Alpha = 1,
}

impl OpenFxClipComponent {
    pub(crate) fn from_native(value: std::ffi::c_int) -> Option<Self> {
        match value {
            x if x == Self::Rgba as i32 => Some(Self::Rgba),
            x if x == Self::Rgb as i32 => Some(Self::Rgb),
            x if x == Self::Alpha as i32 => Some(Self::Alpha),
            _ => None,
        }
    }
}

/// Immutable descriptor facts; connection and image availability belong to execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenFxClipDescription {
    /// Exact SDK name used by clipGetHandle; display labels never select a port.
    pub name: String,
    /// Whether an input may remain disconnected.
    pub optional: bool,
    /// Whether this Clip declares historical/future image access.
    pub temporal_access: bool,
    /// Native mask declaration, independent of component negotiation.
    pub is_mask: bool,
    /// Supported standard components; unknown extensions are not negotiated.
    pub supported_components: Vec<OpenFxClipComponent>,
}

#[repr(C)]
pub(crate) struct NativeClipInfo {
    pub name: *const c_char,
    pub name_length: usize,
    pub optional: c_int,
    pub temporal_access: c_int,
    pub is_mask: c_int,
    pub supported_components: u32,
}

unsafe fn decode(raw: &NativeClipInfo) -> Result<OpenFxClipDescription, String> {
    if ![raw.optional, raw.temporal_access, raw.is_mask]
        .into_iter()
        .all(|v| matches!(v, 0 | 1))
        || raw.supported_components & !7 != 0
    {
        return Err("invalid OpenFX Clip capability flags".into());
    }
    // SAFETY: Native std::string storage remains live through this callback.
    let name = unsafe { copy_native_text(raw.name, raw.name_length, 256)? };
    if name.is_empty() || name.contains('\0') {
        return Err("invalid OpenFX Clip name".into());
    }
    let supported_components = [
        (1, OpenFxClipComponent::Rgba),
        (2, OpenFxClipComponent::Rgb),
        (4, OpenFxClipComponent::Alpha),
    ]
    .into_iter()
    .filter_map(|(bit, component)| (raw.supported_components & bit != 0).then_some(component))
    .collect();
    Ok(OpenFxClipDescription {
        name,
        optional: raw.optional == 1,
        temporal_access: raw.temporal_access == 1,
        is_mask: raw.is_mask == 1,
        supported_components,
    })
}

pub(super) unsafe extern "C" fn collect_native_clip(
    context: *mut c_void,
    clip: *const NativeClipInfo,
) -> c_int {
    if context.is_null() || clip.is_null() {
        return 1;
    }
    // SAFETY: The synchronous host call exclusively borrows this sink. It never
    // exposes the callback/context to plugin code or retains them after return.
    let sink = unsafe { &mut *context.cast::<DescriptionSink>() };
    if sink.error.is_some() {
        return 1;
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if sink.clips.len() >= MAX_CLIP_DEFINITIONS {
            return Err("too many OpenFX Clip definitions".to_owned());
        }
        // SAFETY: The host owns this POD and all pointed-to storage for the call.
        let value = unsafe { decode(&*clip) }?;
        sink.clips.push(value);
        Ok(())
    }));
    match result {
        Ok(Ok(())) => 0,
        Ok(Err(error)) => {
            sink.error = Some(error);
            1
        }
        Err(_) => {
            sink.error = Some("OpenFX Clip description callback panicked".into());
            1
        }
    }
}

pub(crate) fn validate(clips: &[OpenFxClipDescription]) -> Result<(), OpenFxHostError> {
    if clips.is_empty() || clips.len() > MAX_CLIP_DEFINITIONS {
        return Err(invalid(
            "OpenFX Clip inventory is empty or exceeds its bound",
        ));
    }
    let mut names = std::collections::BTreeSet::new();
    let mut output = false;
    for clip in clips {
        if clip.name.is_empty()
            || clip.name.len() > 256
            || clip.name.contains('\0')
            || !names.insert(&clip.name)
        {
            return Err(invalid(
                "OpenFX Clip inventory has an invalid or duplicate name",
            ));
        }
        let mut components = 0;
        for component in &clip.supported_components {
            let bit = match component {
                OpenFxClipComponent::Rgba => 1,
                OpenFxClipComponent::Rgb => 2,
                OpenFxClipComponent::Alpha => 4,
            };
            if components & bit != 0 {
                return Err(invalid("OpenFX Clip component is repeated"));
            }
            components |= bit;
        }
        if clip.name == "Output" {
            if clip.supported_components.is_empty() {
                return Err(invalid(
                    "OpenFX Output has no supported Float32 component family",
                ));
            }
            output = true;
        }
    }
    if !output {
        return Err(invalid("OpenFX Clip inventory has no Output"));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn fixture() -> Vec<OpenFxClipDescription> {
    ["Source", "Output"]
        .into_iter()
        .map(|name| OpenFxClipDescription {
            name: name.into(),
            optional: false,
            temporal_access: false,
            is_mask: false,
            supported_components: vec![OpenFxClipComponent::Rgba],
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(name: &[u8]) -> NativeClipInfo {
        NativeClipInfo {
            name: name.as_ptr().cast(),
            name_length: name.len(),
            optional: 1,
            temporal_access: 1,
            is_mask: 1,
            supported_components: 4,
        }
    }

    fn collect(sink: &mut DescriptionSink, value: &NativeClipInfo) -> c_int {
        // SAFETY: Both values and name backing live exclusively through this call.
        unsafe { collect_native_clip((sink as *mut DescriptionSink).cast(), value) }
    }

    #[test]
    fn descriptor_callback_copies_names_without_retaining_native_storage() {
        let mut sink = DescriptionSink::default();
        let mut name = b"Optional matte".to_vec();
        assert_eq!(collect(&mut sink, &raw(&name)), 0);
        name.fill(b'?');
        drop(name);
        assert!(sink.error.is_none());
        assert_eq!(
            sink.clips,
            vec![OpenFxClipDescription {
                name: "Optional matte".into(),
                optional: true,
                temporal_access: true,
                is_mask: true,
                supported_components: vec![OpenFxClipComponent::Alpha]
            }]
        );
    }

    #[test]
    fn invalid_native_capabilities_and_names_never_append_or_resume_a_failed_sink() {
        for value in [
            NativeClipInfo { optional: 2, ..raw(b"Mask") },
            NativeClipInfo { temporal_access: -1, ..raw(b"Mask") },
            NativeClipInfo { is_mask: 2, ..raw(b"Mask") },
            NativeClipInfo { supported_components: 8, ..raw(b"Mask") },
            raw(b""),
            raw(b"A\0B"),
            raw(&[0xff]),
            NativeClipInfo { name: std::ptr::null(), ..raw(b"Mask") },
            NativeClipInfo { name_length: 257, ..raw(b"Mask") },
        ] {
            let mut sink = DescriptionSink::default();
            assert_eq!(collect(&mut sink, &raw(b"Valid prior descriptor")), 0);
            assert_eq!(collect(&mut sink, &value), 1);
            assert_eq!(
                collect(&mut sink, &raw(b"Cannot resume partial inventory")),
                1
            );
            assert!(sink.error.is_some());
            assert_eq!(sink.clips.len(), 1);
        }
        // SAFETY: Null arguments are refused before dereference.
        assert_eq!(
            unsafe { collect_native_clip(std::ptr::null_mut(), std::ptr::null()) },
            1
        );
    }

    #[test]
    fn complete_inventory_requires_unique_names_and_a_supported_output() {
        let mut clips = fixture();
        clips.push(OpenFxClipDescription {
            name: "Optional matte".into(),
            optional: true,
            temporal_access: true,
            is_mask: true,
            supported_components: vec![OpenFxClipComponent::Alpha],
        });
        validate(&clips).expect("RGBA Output and optional Alpha input are distinct declarations");
        let mut missing = clips.clone();
        missing.retain(|clip| clip.name != "Output");
        assert!(validate(&missing).is_err());
        let mut duplicate = clips.clone();
        duplicate.push(clips[0].clone());
        assert!(validate(&duplicate).is_err());
        let output = clips.iter().position(|clip| clip.name == "Output").unwrap();
        let mut packed = clips.clone();
        for components in [OpenFxClipComponent::Rgb, OpenFxClipComponent::Alpha] {
            packed[output].supported_components = vec![components];
            validate(&packed).unwrap();
        }
        packed[output].supported_components.clear();
        assert!(validate(&packed).is_err());
        let mut invalid = clips.clone();
        invalid[0].supported_components.push(OpenFxClipComponent::Rgba);
        assert!(validate(&invalid).is_err());
        assert!(validate(&[]).is_err());
    }

    #[test]
    fn description_wire_requires_the_complete_clip_inventory() {
        let description = OpenFxFilterDescription {
            backend: crate::openfx_host::OpenFxRenderBackend::Cpu,
            frame_order: crate::openfx_host::OpenFxFrameOrder::Independent,
            instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
            identifier: "fixture".into(),
            label: "Fixture".into(),
            parameters: vec![],
            buttons: Vec::new(),
            group_layout: Vec::new(),
            clips: fixture(),
        };
        let mut wire = serde_json::to_value(&description).unwrap();
        assert_eq!(
            serde_json::from_value::<OpenFxFilterDescription>(wire.clone()).unwrap(),
            description
        );
        wire.as_object_mut().unwrap().remove("clips");
        assert!(serde_json::from_value::<OpenFxFilterDescription>(wire).is_err());
    }
}
