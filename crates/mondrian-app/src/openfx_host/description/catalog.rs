//! Sequential cold metadata work, with one bounded completion slot.
//!
//! Only the process is reused. `describe_in_worker` still creates and retires
//! its entire native Host/cache/module graph for every selected class. A fault
//! loses the in-flight class, not prior unregistered results or later classes.
use super::*;

pub const OPENFX_CATALOG_DESCRIBE_WORKER_ARGUMENT: &str = "--internal-openfx-catalog-describe-v3";
const SCHEMA: u32 = 14;
const MAX_CLASSES: usize = 1024;

// Unsupported context/admission is an ordinary refusal. Other native faults,
// incomplete observation or fatal notices retire the process before any later
// class. Every outcome still retires its native Host through the original ABI.
fn retires_process<Bytes>(response: &DescribeResponse<Bytes>) -> bool {
    match response {
        DescribeResponse::Success { .. } => false,
        DescribeResponse::Rejected { status, notices, .. } => {
            *status != 7 || !notices.complete || notices.fatal
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogRequest {
    schema_version: u32,
    context: OpenFxContext,
    preferred_backend: OpenFxRenderBackend,
    binary_path: PathBuf,
    bundle_path: PathBuf,
    binary_sha256: String,
    plugins: Vec<OpenFxPluginDescriptor>,
}

impl CatalogRequest {
    fn validate(&self) -> Result<(), OpenFxHostError> {
        let mut unique = std::collections::BTreeSet::new();
        if self.schema_version != SCHEMA
            || self.plugins.is_empty()
            || self.plugins.len() > MAX_CLASSES
            || self.plugins.iter().any(|plugin| {
                plugin.validate().is_err()
                    || !unique.insert((
                        &plugin.identifier,
                        plugin.version_major,
                        plugin.version_minor,
                    ))
            })
        {
            return Err(invalid("invalid OpenFX catalog metadata request"));
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClassResponse<Bytes = mondrian_core::ParameterBytes> {
    schema_version: u32,
    context: OpenFxContext,
    index: usize,
    plugin: OpenFxPluginDescriptor,
    single_source_cpu_contexts: Option<u8>,
    response: DescribeResponse<Bytes>,
}

#[derive(Clone, Copy)]
pub(crate) struct OpenFxDeclaredCpuContexts(u8);

impl OpenFxDeclaredCpuContexts {
    /// Absence is usable only on the same Host profile. Each admitted
    /// definition still needs its exact DescribeInContext action.
    pub(crate) fn excludes(self, context: OpenFxContext) -> bool {
        let index = context.native();
        index <= 2
            && preferred_backend(context) == OpenFxRenderBackend::Cpu
            && self.0 & (1 << index) == 0
    }
}

impl<Bytes> ClassResponse<Bytes> {
    fn require_class(
        &self,
        context: OpenFxContext,
        index: usize,
        plugin: &OpenFxPluginDescriptor,
    ) -> Result<(), OpenFxHostError> {
        if self.schema_version != SCHEMA
            || self.context != context
            || self.index != index
            || self.plugin != *plugin
            || self
                .single_source_cpu_contexts
                .is_some_and(|mask| mask > 7 || context.native() > 2)
        {
            return Err(invalid(
                "OpenFX catalog completion does not match its class",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
impl ClassResponse {
    fn accept(
        self,
        inspection: &OpenFxBinaryInspection,
        context: OpenFxContext,
        index: usize,
        plugin: &OpenFxPluginDescriptor,
    ) -> Result<OpenFxDescriptionObservation, OpenFxHostError> {
        self.require_class(context, index, plugin)?;
        accept_response_for_plugin(self.response, inspection, plugin)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogComplete {
    schema_version: u32,
    context: OpenFxContext,
    completed: usize,
    retired_after_class: bool,
}

fn read_slot(
    path: &Path,
) -> Result<Option<ClassResponse<default_bytes::BytesSpan>>, OpenFxHostError> {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(unavailable(format!("catalog slot read failed: {error}"))),
    };
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_WORKER_RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| unavailable(format!("catalog slot read failed: {error}")))?;
    if bytes.len() as u64 > MAX_WORKER_RESPONSE_BYTES {
        return Err(invalid("catalog completion exceeds its size limit"));
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| invalid(format!("malformed catalog completion: {error}")))
}

/// Deliver exact-class observations to the existing unregistered preparation.
/// A completion does not itself authorize registry or preference publication.
pub(crate) fn observe_openfx_catalog_with_declarations(
    helper: &Path,
    inspection: &OpenFxBinaryInspection,
    context: OpenFxContext,
    checkpoint: &mut impl FnMut() -> Result<(), OpenFxHostError>,
    on_class: &mut impl FnMut(
        &OpenFxPluginDescriptor,
        Result<OpenFxDescriptionObservation, OpenFxHostError>,
        Option<OpenFxDeclaredCpuContexts>,
    ) -> Result<(), OpenFxHostError>,
) -> Result<(), OpenFxHostError> {
    checkpoint()?;
    if inspection.plugins.len() > MAX_CLASSES {
        return Err(invalid("OpenFX catalog exceeds its class limit"));
    }
    let mut next = 0;
    while next < inspection.plugins.len() {
        let start = next;
        let bundle = verified_plugin_selection(inspection, &inspection.plugins[next], checkpoint)?;
        let staging = tempfile::tempdir()
            .map_err(|error| unavailable(format!("catalog staging failed: {error}")))?;
        let slot = staging.path().join("class.json");
        let mut defaults = default_bytes::reserve(staging.path())?;
        let request = CatalogRequest {
            schema_version: SCHEMA,
            context,
            preferred_backend: preferred_backend(context),
            binary_path: inspection.binary_path.clone(),
            bundle_path: bundle,
            binary_sha256: inspection.binary_sha256().to_owned(),
            plugins: inspection.plugins[start..].to_vec(),
        };
        request.validate()?;
        // A completed, validated class alone advances this deadline. Neither
        // partial writes nor duplicate/wrong-class packets can keep it alive.
        let mut class_deadline = Instant::now() + DEADLINE;
        let mut class_timed_out = false;
        let mut expected_retirement = false;
        let response: Result<CatalogComplete, _> = invoke_worker_with_budget(
            helper,
            OPENFX_CATALOG_DESCRIBE_WORKER_ARGUMENT,
            staging.path(),
            &request,
            DEADLINE * request.plugins.len() as u32,
            &mut || {
                checkpoint()?;
                if Instant::now() >= class_deadline {
                    class_timed_out = true;
                    return Err(OpenFxHostError::DeadlineExceeded);
                }
                if let Some(packet) = read_slot(&slot)? {
                    if expected_retirement {
                        return Err(invalid("catalog continued after a metadata fault"));
                    }
                    let plugin = inspection
                        .plugins
                        .get(next)
                        .ok_or_else(|| invalid("unexpected trailing catalog completion"))?;
                    packet.require_class(context, next - start, plugin)?;
                    let retire = retires_process(&packet.response);
                    let response = default_bytes::read(&mut defaults, packet.response, checkpoint)?;
                    let observed = accept_response_for_plugin(response, inspection, plugin)?;
                    if !inspection
                        .binary_content()
                        .matches_with_checkpoint(&inspection.binary_path, checkpoint)?
                    {
                        return Err(invalid("OpenFX binary changed during catalog description"));
                    }
                    let declaration =
                        packet.single_source_cpu_contexts.map(OpenFxDeclaredCpuContexts);
                    on_class(plugin, Ok(observed), declaration)?;
                    checkpoint()?;
                    if let Some(following) = inspection.plugins.get(next + 1) {
                        verified_plugin_selection(inspection, following, checkpoint)?;
                    }
                    fs::remove_file(&slot).map_err(|error| {
                        unavailable(format!("catalog acknowledgement failed: {error}"))
                    })?;
                    next += 1;
                    expected_retirement = retire;
                    if next < inspection.plugins.len() && !retire {
                        class_deadline = Instant::now() + DEADLINE;
                    }
                }
                Ok(())
            },
        );
        match response {
            Ok(done)
                if done.schema_version == SCHEMA
                    && done.context == context
                    && done.completed == next - start
                    && done.retired_after_class == expected_retirement
                    && (next == inspection.plugins.len() || expected_retirement) =>
            {
                verified_plugin_selection(inspection, &inspection.plugins[next - 1], checkpoint)?;
            }
            Ok(_) => return Err(invalid("incomplete OpenFX catalog worker settlement")),
            Err(error)
                if next < inspection.plugins.len()
                    && !expected_retirement
                    && (matches!(error, OpenFxHostError::WorkerFailed(_))
                        || (class_timed_out
                            && matches!(error, OpenFxHostError::DeadlineExceeded))) =>
            {
                // The existing direct-child owner has already killed/reaped
                // this process. Do not replay completed native actions. Resume
                // later classes only, in a fresh process, exactly once.
                verified_plugin_selection(inspection, &inspection.plugins[next], checkpoint)?;
                on_class(&inspection.plugins[next], Err(error), None)?;
                next += 1;
            }
            Err(error) => return Err(error),
        }
    }
    checkpoint()
}

/// Native-only early entry point; each class uses the original C ABI lifetime.
pub fn run_openfx_catalog_describe_worker() -> Result<(), OpenFxHostError> {
    let (request, response_path): (CatalogRequest, PathBuf) =
        read_worker_request(OPENFX_CATALOG_DESCRIBE_WORKER_ARGUMENT)?;
    request.validate()?;
    let directory =
        response_path.parent().ok_or_else(|| invalid("catalog staging has no parent"))?;
    let slot = directory.join("class.json");
    let pending = directory.join("class.pending");
    let mut defaults = default_bytes::open_for_worker(directory)?;
    for (index, plugin) in request.plugins.iter().enumerate() {
        let (response, single_source_cpu_contexts) =
            describe_in_worker_with_declaration(&DescribeRequest {
                schema_version: DESCRIBE_SCHEMA,
                context: request.context,
                advertise_overlay_v2: OpenFxOverlayMode::EFFECT_SCHEMA.advertises_v2(),
                preferred_backend: request.preferred_backend,
                binary_path: request.binary_path.clone(),
                bundle_path: request.bundle_path.clone(),
                binary_sha256: request.binary_sha256.clone(),
                plugin: plugin.clone(),
            })?;
        let retire = retires_process(&response);
        let response = default_bytes::write(&mut defaults, response)?;
        // All native cleanup and its metadata notices precede this publication.
        // One slot is retained until the parent consumes and acknowledges it.
        write_worker_response(
            &pending,
            &ClassResponse {
                schema_version: SCHEMA,
                context: request.context,
                index,
                plugin: plugin.clone(),
                single_source_cpu_contexts,
                response,
            },
        )?;
        fs::rename(&pending, &slot).map_err(|error| {
            unavailable(format!("catalog completion publication failed: {error}"))
        })?;
        let deadline = Instant::now() + DEADLINE;
        while slot.try_exists().map_err(|error| unavailable(error.to_string()))? {
            if Instant::now() >= deadline {
                return Err(OpenFxHostError::DeadlineExceeded);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if retire {
            return write_worker_response(
                &response_path,
                &CatalogComplete {
                    schema_version: SCHEMA,
                    context: request.context,
                    completed: index + 1,
                    retired_after_class: true,
                },
            );
        }
    }
    write_worker_response(
        &response_path,
        &CatalogComplete {
            schema_version: SCHEMA,
            context: request.context,
            completed: request.plugins.len(),
            retired_after_class: false,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn plugin(major: u32, minor: u32) -> OpenFxPluginDescriptor {
        OpenFxPluginDescriptor {
            identifier: "test.generator".into(),
            api_version: 1,
            version_major: major,
            version_minor: minor,
        }
    }
    fn packet() -> ClassResponse {
        ClassResponse {
            schema_version: SCHEMA,
            context: OpenFxContext::Generator,
            index: 2,
            plugin: plugin(1, 0),
            single_source_cpu_contexts: Some(0b010),
            response: DescribeResponse::Success {
                schema_version: DESCRIBE_SCHEMA,
                description: OpenFxFilterDescription {
                    backend: OpenFxRenderBackend::Cpu,
                    frame_order: crate::openfx_host::OpenFxFrameOrder::Independent,
                    instance_policy:
                        crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
                    buttons: Vec::new(),
                    group_layout: Vec::new(),
                    clips: crate::openfx_host::openfx_description_clips_fixture(),
                    identifier: "test.generator".into(),
                    label: "Generator".into(),
                    parameters: vec![],
                },
                notices: DescribeNoticeReport { complete: true, fatal: false, notices: vec![] },
            },
        }
    }
    fn inspection() -> OpenFxBinaryInspection {
        OpenFxBinaryInspection::metadata_fixture(
            PathBuf::from("test.ofx"),
            "a".repeat(64),
            vec![plugin(1, 0), plugin(2, 0)],
        )
    }
    #[test]
    fn completions_require_exact_schema_context_order_and_full_version_identity() {
        assert!(packet()
            .accept(&inspection(), OpenFxContext::Generator, 2, &plugin(1, 0))
            .is_ok());
        for field in [
            "schema_version",
            "context",
            "index",
            "identifier",
            "version_major",
            "version_minor",
            "api_version",
            "description",
        ] {
            let mut value = serde_json::to_value(packet()).unwrap();
            match field {
                "schema_version" => value[field] = 0.into(),
                "context" => value[field] = "filter".into(),
                "index" => value[field] = 1.into(),
                "identifier" => value["plugin"][field] = "test.other".into(),
                "version_major" | "version_minor" | "api_version" => {
                    value["plugin"][field] = 9.into()
                }
                _ => value["response"]["description"]["identifier"] = "test.other".into(),
            }
            let wrong: ClassResponse = serde_json::from_value(value).unwrap();
            assert!(
                wrong.accept(&inspection(), OpenFxContext::Generator, 2, &plugin(1, 0)).is_err(),
                "{field}"
            );
        }
        for field in ["version_major", "version_minor"] {
            let mut value = serde_json::to_value(packet()).unwrap();
            value["plugin"].as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<ClassResponse>(value).is_err());
        }
        let mut value = serde_json::to_value(packet()).unwrap();
        value["single_source_cpu_contexts"] = 8.into();
        let bad_mask: ClassResponse = serde_json::from_value(value).unwrap();
        assert!(bad_mask
            .accept(&inspection(), OpenFxContext::Generator, 2, &plugin(1, 0))
            .is_err());
        let mut value = serde_json::to_value(packet()).unwrap();
        value["context"] = "unrecognized_context".into();
        assert!(serde_json::from_value::<ClassResponse>(value).is_err());
        let mut value = serde_json::to_value(packet()).unwrap();
        value["context"] = "general".into();
        let general: ClassResponse = serde_json::from_value(value).unwrap();
        assert!(
            general
                .accept(&inspection(), OpenFxContext::Generator, 2, &plugin(1, 0))
                .is_err(),
            "a known General description cannot impersonate the selected Generator"
        );
    }
    #[test]
    fn manifests_accept_legal_versions_and_refuse_exact_duplicates_or_malformed_headers() {
        let mut request = CatalogRequest {
            schema_version: SCHEMA,
            context: OpenFxContext::Filter,
            preferred_backend: OpenFxRenderBackend::Cpu,
            binary_path: PathBuf::from("test.ofx"),
            bundle_path: PathBuf::from("test.ofx.bundle"),
            binary_sha256: "a".repeat(64),
            plugins: vec![plugin(2, 0), plugin(3, 0), plugin(1, 0)],
        };
        assert!(request.validate().is_ok());
        for stale in (0..SCHEMA).chain([u32::MAX]) {
            request.schema_version = stale;
            assert!(
                request.validate().is_err(),
                "stale Catalog context schema is refused"
            );
        }
        request.schema_version = SCHEMA;
        let mut long = plugin(1, 0);
        long.identifier = "a".repeat(256);
        let mut bad = plugin(1, 0);
        bad.identifier = "bad id".into();
        let mut api = plugin(1, 0);
        api.api_version = 2;
        for plugins in [
            vec![],
            vec![plugin(1, 0), plugin(1, 0)],
            vec![long],
            vec![bad],
            vec![api],
            (0..=MAX_CLASSES).map(|i| plugin(i as u32, 0)).collect(),
        ] {
            request.plugins = plugins;
            assert!(request.validate().is_err());
        }
    }
    #[test]
    fn only_clean_metadata_and_ordinary_unsupported_refusals_reuse_a_process() {
        assert!(!retires_process(&packet().response));
        for (status, complete, fatal, retire) in [
            (7, true, false, false),
            (7, true, true, true),
            (7, false, false, true),
            (6, true, false, true),
            (8, true, false, true),
            (0, true, false, true),
        ] {
            let response: DescribeResponse = DescribeResponse::Rejected {
                schema_version: DESCRIBE_SCHEMA,
                status,
                reason: Some("refused".into()),
                notices: DescribeNoticeReport { complete, fatal, notices: vec![] },
            };
            assert_eq!(retires_process(&response), retire);
        }
    }
    #[test]
    fn slot_refuses_partial_json_before_any_completion_is_delivered() {
        let directory = tempfile::tempdir().unwrap();
        let slot = directory.path().join("class.json");
        assert!(read_slot(&slot).unwrap().is_none());
        fs::write(&slot, br#"{"schema_version":2"#).unwrap();
        assert!(read_slot(&slot).is_err());
    }
}
