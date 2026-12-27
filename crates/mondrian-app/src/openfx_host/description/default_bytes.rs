//! One parent-owned attachment per description worker. A catalog worker may
//! reuse it only after the parent acknowledges the corresponding JSON slot.

use super::*;
use mondrian_core::{ParameterBytes, MAX_PARAMETER_BYTES};
use std::io::{Seek, SeekFrom, Write};

const FILE_NAME: &str = "parameter-defaults.bin";
const READ_CHUNK: usize = 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BytesSpan {
    offset: usize,
    len: usize,
    sha256: [u8; 32],
}

pub(super) fn reserve(directory: &Path) -> Result<fs::File, OpenFxHostError> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(directory.join(FILE_NAME))
        .map_err(|error| unavailable(format!("OpenFX Bytes default reservation failed: {error}")))
}

pub(super) fn open_for_worker(directory: &Path) -> Result<fs::File, OpenFxHostError> {
    fs::OpenOptions::new()
        .write(true)
        .open(directory.join(FILE_NAME))
        .map_err(|error| {
            unavailable(format!(
                "OpenFX Bytes default attachment open failed: {error}"
            ))
        })
}

pub(super) fn write(
    file: &mut fs::File,
    response: DescribeResponse,
) -> Result<DescribeResponse<BytesSpan>, OpenFxHostError> {
    file.set_len(0).map_err(|error| unavailable(error.to_string()))?;
    file.seek(SeekFrom::Start(0)).map_err(|error| unavailable(error.to_string()))?;
    let mut offset: usize = 0;
    response.try_map_bytes(|value| {
        let len = value.as_slice().len();
        let end = offset
            .checked_add(len)
            .filter(|end| *end <= MAX_PARAMETER_BYTES)
            .ok_or_else(|| invalid("OpenFX Bytes defaults exceed their shared budget"))?;
        file.write_all(value.as_slice()).map_err(|error| {
            unavailable(format!(
                "OpenFX Bytes default attachment write failed: {error}"
            ))
        })?;
        let span = BytesSpan { offset, len, sha256: value.sha256() };
        offset = end;
        Ok(span)
    })
}

pub(super) fn read(
    file: &mut fs::File,
    response: DescribeResponse<BytesSpan>,
    checkpoint: &mut impl FnMut() -> Result<(), OpenFxHostError>,
) -> Result<DescribeResponse, OpenFxHostError> {
    let metadata = file.metadata().map_err(|error| unavailable(error.to_string()))?;
    if !metadata.is_file() || metadata.len() > MAX_PARAMETER_BYTES as u64 {
        return Err(invalid(
            "OpenFX Bytes default attachment exceeds its shared budget",
        ));
    }
    let attachment_len = metadata.len() as usize;
    file.seek(SeekFrom::Start(0)).map_err(|error| unavailable(error.to_string()))?;
    let mut offset: usize = 0;
    let result = response.try_map_bytes(|span| {
        if span.offset != offset {
            return Err(invalid("OpenFX Bytes default attachment is not contiguous"));
        }
        let end = offset
            .checked_add(span.len)
            .filter(|end| *end <= attachment_len)
            .ok_or_else(|| invalid("OpenFX Bytes default range exceeds its attachment"))?;
        checkpoint()?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(span.len)
            .map_err(|error| unavailable(error.to_string()))?;
        bytes.resize(span.len, 0);
        for chunk in bytes.chunks_mut(READ_CHUNK) {
            checkpoint()?;
            file.read_exact(chunk).map_err(|error| {
                unavailable(format!(
                    "OpenFX Bytes default attachment read failed: {error}"
                ))
            })?;
        }
        let value = ParameterBytes::new(bytes).map_err(|error| invalid(error.to_string()))?;
        if value.sha256() != span.sha256 {
            return Err(invalid("OpenFX Bytes default attachment digest differs"));
        }
        offset = end;
        Ok(value)
    })?;
    if offset != attachment_len {
        return Err(invalid(
            "OpenFX Bytes default attachment has unclaimed bytes",
        ));
    }
    Ok(result)
}

impl<Bytes> DescribeResponse<Bytes> {
    fn try_map_bytes<Other>(
        self,
        mut convert: impl FnMut(Bytes) -> Result<Other, OpenFxHostError>,
    ) -> Result<DescribeResponse<Other>, OpenFxHostError> {
        let map_parameter = |parameter: OpenFxParameterDescription<Bytes>|
            -> Result<OpenFxParameterDescription<Other>, OpenFxHostError> {
            let OpenFxParameterDescription {
                name, label, hint, default_value, choices, preferred_interpolation, double_type,
                spatial_defaults, string_mode, numeric_channels, parametric_channel_labels, parametric_background, can_animate, secret, persistent,
                enabled, show_time_marker,
            } = parameter;
            use OpenFxParameterValue as Value;
            let default_value = match default_value {
                Value::Double(v) => Value::Double(v),
                Value::Double2(v) => Value::Double2(v),
                Value::Double3(v) => Value::Double3(v),
                Value::Rgb(v) => Value::Rgb(v),
                Value::Rgba(v) => Value::Rgba(v),
                Value::Integer2(v) => Value::Integer2(v),
                Value::Integer3(v) => Value::Integer3(v),
                Value::Boolean(v) => Value::Boolean(v),
                Value::Integer(v) => Value::Integer(v),
                Value::Choice(v) => Value::Choice(v),
                Value::StrChoice(v) => Value::StrChoice(v),
                Value::String(v) => Value::String(v),
                Value::Custom(v) => Value::Custom(v),
                Value::Bytes(v) => Value::Bytes(convert(v)?),
                Value::ParametricCurves(v) => Value::ParametricCurves(v),
            };
            Ok(OpenFxParameterDescription {
                name, label, hint, default_value, choices, preferred_interpolation, double_type,
                spatial_defaults, string_mode, numeric_channels, parametric_channel_labels, parametric_background, can_animate, secret, persistent,
                enabled, show_time_marker,
            })
        };
        Ok(match self {
            Self::Success { schema_version, description, notices } => {
                let OpenFxFilterDescription {
                    identifier,
                    label,
                    frame_order,
                    instance_policy,
                    backend,
                    parameters,
                    buttons,
                    group_layout,
                    clips,
                } = description;
                DescribeResponse::Success {
                    schema_version,
                    description: OpenFxFilterDescription {
                        identifier,
                        label,
                        frame_order,
                        instance_policy,
                        backend,
                        clips,
                        buttons,
                        group_layout,
                        parameters: parameters
                            .into_iter()
                            .map(map_parameter)
                            .collect::<Result<_, _>>()?,
                    },
                    notices,
                }
            }
            Self::Rejected { schema_version, status, reason, notices } => {
                DescribeResponse::Rejected { schema_version, status, reason, notices }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::ParameterInterpolation;

    const PAYLOAD: usize = 10 * 1024 * 1024;

    fn description_with(value: ParameterBytes) -> DescribeResponse {
        DescribeResponse::Success {
            schema_version: DESCRIBE_SCHEMA,
            description: OpenFxFilterDescription {
                identifier: "test.binary-description".into(),
                label: "Binary Description".into(),
                frame_order: OpenFxFrameOrder::Independent,
                instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
                backend: OpenFxRenderBackend::Cpu,
                parameters: vec![OpenFxParameterDescription {
                    name: "payload".into(),
                    label: "Payload".into(),
                    hint: String::new(),
                    default_value: OpenFxParameterValue::Bytes(value),
                    choices: Vec::new(),
                    preferred_interpolation: ParameterInterpolation::Hold,
                    double_type: None,
                    spatial_defaults: None,
                    show_time_marker: false,
                    string_mode: None,
                    parametric_channel_labels: Vec::new(),
                    parametric_background: false,
                    numeric_channels: Vec::new(),
                    can_animate: false,
                    secret: true,
                    persistent: true,
                    enabled: true,
                }],
                buttons: Vec::new(),
                group_layout: Vec::new(),
                clips: crate::openfx_host::openfx_description_clips_fixture(),
            },
            notices: DescribeNoticeReport { complete: true, fatal: false, notices: vec![] },
        }
    }

    #[test]
    fn bytes_description_wire_checks_boundaries_digest_and_cancellation() {
        let staging = tempfile::tempdir().unwrap();
        let mut parent = reserve(staging.path()).unwrap();
        let mut worker = open_for_worker(staging.path()).unwrap();
        let value = ParameterBytes::new(vec![0, 0x81, 0xff]).unwrap();
        let metadata = write(&mut worker, description_with(value.clone())).unwrap();
        let json = serde_json::to_value(metadata).unwrap();

        let DescribeResponse::Success { description, .. } = read(
            &mut parent,
            serde_json::from_value(json.clone()).unwrap(),
            &mut || Ok(()),
        )
        .unwrap() else {
            panic!("valid Bytes describe response failed");
        };
        assert_eq!(
            description.parameters[0].default_value,
            OpenFxParameterValue::Bytes(value)
        );
        for (field, invalid) in [
            ("offset", serde_json::json!(1)),
            ("len", serde_json::json!(MAX_PARAMETER_BYTES + 1)),
            ("len", serde_json::json!(2)),
            ("sha256", serde_json::json!(vec![0; 32])),
        ] {
            let mut wrong = json.clone();
            wrong["description"]["parameters"][0]["default_value"]["value"][field] = invalid;
            assert!(read(
                &mut parent,
                serde_json::from_value(wrong).unwrap(),
                &mut || Ok(())
            )
            .is_err());
        }
        let canceled = read(
            &mut parent,
            serde_json::from_value(json.clone()).unwrap(),
            &mut || Err(OpenFxHostError::DeadlineExceeded),
        );
        assert!(matches!(canceled, Err(OpenFxHostError::DeadlineExceeded)));

        worker.write_all(&[7]).unwrap();
        assert!(read(
            &mut parent,
            serde_json::from_value(json).unwrap(),
            &mut || Ok(())
        )
        .is_err());
    }

    #[test]
    fn bytes_description_large_payload_uses_compact_control_packet() {
        let staging = tempfile::tempdir().unwrap();
        let mut parent = reserve(staging.path()).unwrap();
        let mut worker = open_for_worker(staging.path()).unwrap();
        let value =
            ParameterBytes::new((0..PAYLOAD).map(|offset| (offset % 251) as u8).collect()).unwrap();
        let response = write(&mut worker, description_with(value.clone())).unwrap();
        let control = serde_json::to_vec(&response).unwrap();
        assert!(control.len() < 4096, "control packet carried the payload");
        assert_eq!(parent.metadata().unwrap().len(), PAYLOAD as u64);
        let DescribeResponse::Success { description, .. } = read(
            &mut parent,
            serde_json::from_slice(&control).unwrap(),
            &mut || Ok(()),
        )
        .unwrap() else {
            panic!("valid Bytes describe response failed");
        };
        assert_eq!(
            description.parameters[0].default_value,
            OpenFxParameterValue::Bytes(value)
        );
    }

    #[test]
    #[ignore = "requires rebuilt standard product and BytesDefaultProbe bundle"]
    fn bytes_descriptor_uses_supervised_direct_and_catalog_workers() {
        let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
        let binary =
            PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_BYTES_DEFAULT_BINARY").unwrap());
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
        assert_eq!(inspection.plugins.len(), 2);
        let verify = |description: &OpenFxFilterDescription| {
            let seed = match description.identifier.as_str() {
                "org.mondrian.fixture.bytes-default-a" => 7,
                "org.mondrian.fixture.bytes-default-b" => 23,
                other => panic!("unexpected class {other}"),
            };
            let read_value = |name| {
                let parameter = description.parameters.iter().find(|p| p.name == name).unwrap();
                assert!(!parameter.can_animate);
                let OpenFxParameterValue::Bytes(value) = &parameter.default_value else {
                    panic!("expected a Bytes default");
                };
                value.as_slice()
            };
            assert!(read_value("empty").is_empty());
            let payload = read_value("payload");
            assert_eq!(payload.len(), PAYLOAD);
            assert!(payload
                .iter()
                .enumerate()
                .all(|(index, value)| *value == ((index + seed) % 251) as u8));
        };
        verify(
            &describe_openfx_filter(&product, &inspection, &inspection.plugins[0].identifier)
                .unwrap(),
        );
        let mut observed = Vec::new();
        observe_openfx_catalog_with_declarations(
            &product,
            &inspection,
            OpenFxContext::Filter,
            &mut || Ok(()),
            &mut |plugin, result, _| {
                let description = result.unwrap().outcome.unwrap();
                assert_eq!(description.identifier, plugin.identifier);
                verify(&description);
                observed.push(plugin.identifier.clone());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            observed,
            inspection
                .plugins
                .iter()
                .map(|plugin| plugin.identifier.clone())
                .collect::<Vec<_>>()
        );
    }
}
