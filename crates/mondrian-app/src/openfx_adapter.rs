//! Isolated OpenFX binary identity discovery.
//!
//! This is an ABI entry-point inspection boundary, not image-effect admission:
//! discovery calls the optional early `OfxSetHost` with the actual native host,
//! then inspects headers without `OfxActionLoad` or a render action. Native
//! code runs only in the supervised child dispatched by the product executable.

use std::collections::BTreeSet;
use std::ffi::{c_char, c_int, c_uint, c_void, OsStr};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(crate) mod child_supervision;
use child_supervision::{wait_for_child, ChildWaitError};

use libloading::Library;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod apple_sha256;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use apple_sha256::ResidentSha256;
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
use sha2::Sha256 as ResidentSha256;

/// Hidden product executable mode for native OpenFX binary inspection.
pub const OPENFX_DISCOVERY_WORKER_ARGUMENT: &str = "--internal-openfx-discovery-v1";
const REQUEST_ENV: &str = "MONDRIAN_INTERNAL_OPENFX_DISCOVERY_REQUEST";
const RESPONSE_ENV: &str = "MONDRIAN_INTERNAL_OPENFX_DISCOVERY_RESPONSE";
const DEADLINE: Duration = Duration::from_secs(10);
const MAX_MESSAGE_BYTES: u64 = 256 * 1024;
const MAX_PLUGINS: c_int = 1024;
const MAX_IDENTIFIER_BYTES: usize = 256;
const IMAGE_EFFECT_API: &str = "OfxImageEffectPluginAPI";

/// One exact image-effect plugin header exported from an installed OFX binary.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenFxPluginDescriptor {
    /// Globally unique plugin identifier supplied by the native binary.
    pub identifier: String,
    /// Image-effect API version; the current specified version is one.
    pub api_version: i32,
    /// Breaking plugin version component.
    pub version_major: u32,
    /// Compatible plugin version component.
    pub version_minor: u32,
}

/// Byte identity and exported OFX image-effect headers from one binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenFxBinaryInspection {
    /// Canonical native binary selected for inspection.
    pub binary_path: PathBuf,
    binary_sha256: String,
    binary_content: VerifiedBinaryContent,
    /// Image-effect API v1 descriptors; no render contract is implied.
    pub plugins: Vec<OpenFxPluginDescriptor>,
}

impl OpenFxPluginDescriptor {
    pub(crate) fn validate(&self) -> Result<(), OpenFxDiscoveryError> {
        if self.api_version != 1 || !valid_identifier(&self.identifier) {
            return Err(invalid("invalid OpenFX image-effect descriptor"));
        }
        Ok(())
    }
}

impl OpenFxBinaryInspection {
    /// SHA-256 identity established at discovery and used by project bindings.
    pub fn binary_sha256(&self) -> &str {
        &self.binary_sha256
    }

    pub(crate) fn binary_content(&self) -> VerifiedBinaryContent {
        self.binary_content
    }

    #[cfg(test)]
    pub(crate) fn metadata_fixture(
        binary_path: PathBuf,
        binary_sha256: String,
        plugins: Vec<OpenFxPluginDescriptor>,
    ) -> Self {
        Self {
            binary_path,
            binary_sha256,
            binary_content: VerifiedBinaryContent::empty_fixture(),
            plugins,
        }
    }

    /// Identifier-only callers must never silently choose a major/minor version.
    pub(crate) fn unique_plugin(
        &self,
        identifier: &str,
    ) -> Result<&OpenFxPluginDescriptor, OpenFxDiscoveryError> {
        let mut matches = self.plugins.iter().filter(|p| p.identifier == identifier);
        let plugin = matches
            .next()
            .ok_or_else(|| invalid("selected plugin is absent from the pinned binary"))?;
        if matches.next().is_some() {
            return Err(invalid(
                "plugin identifier has multiple versions; an exact descriptor is required",
            ));
        }
        plugin.validate()?;
        Ok(plugin)
    }

    pub(crate) fn require_plugin(
        &self,
        plugin: &OpenFxPluginDescriptor,
    ) -> Result<(), OpenFxDiscoveryError> {
        plugin.validate()?;
        if self.plugins.iter().filter(|p| *p == plugin).count() != 1 {
            return Err(invalid(
                "exact plugin descriptor is absent or duplicated in the pinned binary",
            ));
        }
        Ok(())
    }
}

/// Failure to inspect a native OFX binary without trusting its process.
#[derive(Debug, thiserror::Error)]
pub enum OpenFxDiscoveryError {
    /// Caller request or returned metadata violates the discovery contract.
    #[error("invalid OpenFX discovery contract: {0}")]
    Invalid(String),
    /// Native binary or helper could not be used.
    #[error("OpenFX discovery unavailable: {0}")]
    Unavailable(String),
    /// Native discovery exceeded its supervised deadline.
    #[error("OpenFX discovery worker exceeded its deadline")]
    DeadlineExceeded,
    /// Child exited without a valid response, including native crashes.
    #[error("OpenFX discovery worker failed: {0}")]
    WorkerFailed(String),
    /// The catalog owner closed before metadata publication.
    #[error("OpenFX discovery was canceled")]
    Canceled,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiscoveryRequest {
    binary_path: PathBuf,
    binary_sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum DiscoveryResponse {
    Success {
        plugins: Vec<OpenFxPluginDescriptor>,
    },
    Rejected {
        reason: String,
    },
}

/// Inspect plugin headers in a deadline-bound child without loading the binary
/// into the editor process. No descriptor is admitted for rendering by this API.
pub fn inspect_openfx_binary(
    helper_executable: &Path,
    binary_path: &Path,
) -> Result<OpenFxBinaryInspection, OpenFxDiscoveryError> {
    inspect_openfx_binary_with_checkpoint(helper_executable, binary_path, &mut || Ok(()))
}

/// Inspect a binary while observing its owning catalog's cancellation authority.
pub fn inspect_openfx_binary_with_checkpoint(
    helper_executable: &Path,
    binary_path: &Path,
    checkpoint: &mut impl FnMut() -> Result<(), OpenFxDiscoveryError>,
) -> Result<OpenFxBinaryInspection, OpenFxDiscoveryError> {
    checkpoint()?;
    if !helper_executable.is_absolute() || !helper_executable.is_file() {
        return Err(invalid("OpenFX helper must be an absolute regular file"));
    }
    if !binary_path.is_absolute() {
        return Err(invalid("OpenFX binary path must be absolute"));
    }
    let binary_path = resolve_openfx_binary(binary_path)?;
    let (before, binary_content) = VerifiedBinaryContent::read(&binary_path, checkpoint)?;
    let directory = tempfile::tempdir()
        .map_err(|error| unavailable(format!("discovery staging failed: {error}")))?;
    let request_path = directory.path().join("request.json");
    let response_path = directory.path().join("response.json");
    let request = serde_json::to_vec(&DiscoveryRequest {
        binary_path: binary_path.clone(),
        binary_sha256: before.clone(),
    })
    .map_err(|error| invalid(format!("request encoding failed: {error}")))?;
    if request.len() as u64 > MAX_MESSAGE_BYTES {
        return Err(invalid("OpenFX discovery request exceeds the size limit"));
    }
    fs::write(&request_path, request)
        .map_err(|error| unavailable(format!("request write failed: {error}")))?;
    checkpoint()?;
    let mut child = mondrian_core::native_child_launch::ordinary(|| {
        child_supervision::worker_command(helper_executable)
            .arg(OPENFX_DISCOVERY_WORKER_ARGUMENT)
            .env(REQUEST_ENV, &request_path)
            .env(RESPONSE_ENV, &response_path)
            .spawn()
    })
    .map_err(|error| unavailable(format!("worker start failed: {error}")))?;
    let deadline = Instant::now() + DEADLINE;
    let status = wait_for_child(&mut child, deadline, checkpoint).map_err(|error| match error {
        ChildWaitError::Checkpoint(error) => error,
        ChildWaitError::Deadline => OpenFxDiscoveryError::DeadlineExceeded,
        ChildWaitError::Observation(error) => {
            unavailable(format!("worker observation failed: {error}"))
        }
        ChildWaitError::Settlement(error) => {
            tracing::error!(pid = child.id(), %error, "OpenFX discovery child settlement failed");
            unavailable(format!("worker settlement failed: {error}"))
        }
    })?;
    if !status.success() {
        return Err(OpenFxDiscoveryError::WorkerFailed(status.to_string()));
    }
    checkpoint()?;
    let bytes = read_bounded(&response_path)?;
    let response: DiscoveryResponse = serde_json::from_slice(&bytes)
        .map_err(|error| invalid(format!("worker response is malformed: {error}")))?;
    if sha256_file_with_checkpoint(&binary_path, checkpoint)? != before {
        return Err(unavailable("binary changed during OpenFX discovery"));
    }
    let mut plugins = match response {
        DiscoveryResponse::Success { plugins } => plugins,
        DiscoveryResponse::Rejected { reason } => return Err(unavailable(reason)),
    };
    if plugins.len() > MAX_PLUGINS as usize {
        return Err(invalid("OpenFX descriptor count exceeds the limit"));
    }
    let mut unique = BTreeSet::new();
    for plugin in &plugins {
        if plugin.api_version != 1
            || !valid_identifier(&plugin.identifier)
            || !unique.insert((
                plugin.identifier.clone(),
                plugin.version_major,
                plugin.version_minor,
            ))
        {
            return Err(invalid(
                "OpenFX image-effect descriptor is invalid or duplicated",
            ));
        }
    }
    plugins.sort_by(|left, right| {
        left.identifier
            .cmp(&right.identifier)
            .then(left.version_major.cmp(&right.version_major))
            .then(left.version_minor.cmp(&right.version_minor))
    });
    checkpoint()?;
    Ok(OpenFxBinaryInspection {
        binary_path,
        binary_sha256: before,
        binary_content,
        plugins,
    })
}

fn canonical_selection(selection: &Path) -> Result<PathBuf, OpenFxDiscoveryError> {
    fs::canonicalize(selection)
        .map_err(|error| unavailable(format!("binary path cannot be resolved: {error}")))
}

pub(crate) fn resolve_openfx_binary(selection: &Path) -> Result<PathBuf, OpenFxDiscoveryError> {
    let selection = canonical_selection(selection)?;
    if selection.is_file() {
        return Ok(selection);
    }
    resolve_canonical_bundle(&selection)
}

/// Native actions receive a bundle root even when discovery started from a file.
pub(crate) fn resolve_openfx_bundle(bundle: &Path) -> Result<PathBuf, OpenFxDiscoveryError> {
    resolve_canonical_bundle(&canonical_selection(bundle)?)
}

fn resolve_canonical_bundle(selection: &Path) -> Result<PathBuf, OpenFxDiscoveryError> {
    if !selection
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".ofx.bundle"))
    {
        return Err(invalid("OpenFX requires a .ofx.bundle directory"));
    }
    let architecture = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "Win64",
        ("windows", "x86") => "Win32",
        ("linux", "x86_64") => "Linux-x86-64",
        ("linux", "x86") => "Linux-x86",
        ("macos", _) => "MacOS",
        _ => return Err(invalid("OpenFX bundle architecture is unsupported")),
    };
    // Opening the native directory also verifies the root is a directory.
    let native_dir = selection.join("Contents").join(architecture);
    let mut binary = None;
    for entry in fs::read_dir(&native_dir)
        .map_err(|error| unavailable(format!("OpenFX bundle has no native directory: {error}")))?
    {
        let entry =
            entry.map_err(|error| unavailable(format!("OpenFX bundle entry failed: {error}")))?;
        if !entry
            .file_type()
            .map_err(|error| unavailable(format!("OpenFX bundle entry type failed: {error}")))?
            .is_file()
            || !entry
                .path()
                .extension()
                .and_then(OsStr::to_str)
                .is_some_and(|extension| extension.eq_ignore_ascii_case("ofx"))
        {
            continue;
        }
        if binary.replace(entry.path()).is_some() {
            return Err(invalid("OpenFX bundle has multiple native binaries"));
        }
    }
    let binary =
        binary.ok_or_else(|| invalid("OpenFX bundle has no binary for this architecture"))?;
    let binary = fs::canonicalize(binary).map_err(|error| {
        unavailable(format!("OpenFX bundle binary cannot be resolved: {error}"))
    })?;
    if !binary.starts_with(selection) || !binary.is_file() {
        return Err(invalid(
            "OpenFX bundle binary escapes the selected directory",
        ));
    }
    Ok(binary)
}

/// Execute the native-only discovery mode before graphics and media startup.
pub fn run_openfx_discovery_worker() -> Result<(), OpenFxDiscoveryError> {
    let mut args = std::env::args_os();
    let _executable = args.next();
    if args.next().as_deref() != Some(OsStr::new(OPENFX_DISCOVERY_WORKER_ARGUMENT))
        || args.next().is_some()
    {
        return Err(invalid("unexpected OpenFX discovery worker arguments"));
    }
    let request_path = std::env::var_os(REQUEST_ENV)
        .map(PathBuf::from)
        .ok_or_else(|| invalid("OpenFX discovery request path is missing"))?;
    let response_path = std::env::var_os(RESPONSE_ENV)
        .map(PathBuf::from)
        .ok_or_else(|| invalid("OpenFX discovery response path is missing"))?;
    let request: DiscoveryRequest = serde_json::from_slice(&read_bounded(&request_path)?)
        .map_err(|error| invalid(format!("OpenFX request is malformed: {error}")))?;
    let response = match inspect_loaded_binary(&request) {
        Ok(plugins) => DiscoveryResponse::Success { plugins },
        Err(error) => DiscoveryResponse::Rejected { reason: error.to_string() },
    };
    let bytes = serde_json::to_vec(&response)
        .map_err(|error| invalid(format!("OpenFX response encoding failed: {error}")))?;
    if bytes.len() as u64 > MAX_MESSAGE_BYTES {
        return Err(invalid("OpenFX response exceeds the size limit"));
    }
    fs::write(response_path, bytes)
        .map_err(|error| unavailable(format!("OpenFX response write failed: {error}")))
}

unsafe extern "C" {
    fn mondrian_openfx_discovery_host_create(
        owner: *mut *mut c_void,
        handle: *mut *const c_void,
    ) -> c_int;
    fn mondrian_openfx_discovery_host_destroy(owner: *mut c_void);
}

struct NativeDiscoveryHost {
    owner: std::ptr::NonNull<c_void>,
    handle: std::ptr::NonNull<c_void>,
}

impl NativeDiscoveryHost {
    fn create() -> Result<Self, OpenFxDiscoveryError> {
        let mut owner = std::ptr::null_mut();
        let mut handle = std::ptr::null();
        // SAFETY: Writable output pointers stay live; the native host never runs
        // installed code and returns one owned descriptor or clears both outputs.
        let status = unsafe { mondrian_openfx_discovery_host_create(&mut owner, &mut handle) };
        if status != 0 {
            return Err(unavailable(format!(
                "native discovery host failed ({status})"
            )));
        }
        let owner = std::ptr::NonNull::new(owner)
            .ok_or_else(|| unavailable("native discovery host has no owner"))?;
        let Some(handle) = std::ptr::NonNull::new(handle.cast_mut()) else {
            // SAFETY: The successful native call transferred this exact owner.
            unsafe { mondrian_openfx_discovery_host_destroy(owner.as_ptr()) };
            return Err(unavailable("native discovery host has no descriptor"));
        };
        Ok(Self { owner, handle })
    }
}

impl Drop for NativeDiscoveryHost {
    fn drop(&mut self) {
        // SAFETY: The guard exclusively owns this exact allocation and is dropped
        // after the selected library, including on every failed bootstrap path.
        unsafe { mondrian_openfx_discovery_host_destroy(self.owner.as_ptr()) };
    }
}

fn inspect_loaded_binary(
    request: &DiscoveryRequest,
) -> Result<Vec<OpenFxPluginDescriptor>, OpenFxDiscoveryError> {
    let path = fs::canonicalize(&request.binary_path)
        .map_err(|error| unavailable(format!("binary cannot be resolved: {error}")))?;
    if path != request.binary_path
        || !path.is_file()
        || sha256_file(&path)? != request.binary_sha256
    {
        return Err(invalid(
            "OpenFX worker received a changed or noncanonical binary",
        ));
    }
    // SAFETY: The selected binary is loaded only in this short-lived worker.
    // All exported pointers remain borrowed while `library` is alive. A bad
    // plugin can still crash this process; the parent supervises that failure.
    let plugins = unsafe {
        let host = NativeDiscoveryHost::create()?;
        let library = Library::new(&path)
            .map_err(|error| unavailable(format!("OpenFX binary load failed: {error}")))?;
        let count = library
            .get::<unsafe extern "C" fn() -> c_int>(b"OfxGetNumberOfPlugins\0")
            .map_err(|error| invalid(format!("OpenFX count export is missing: {error}")))?;
        let get_plugin = library
            .get::<unsafe extern "C" fn(c_int) -> *const OfxPlugin>(b"OfxGetPlugin\0")
            .map_err(|error| invalid(format!("OpenFX descriptor export is missing: {error}")))?;
        // The optional export precedes all enumeration calls. A not-for-host
        // response is a successful empty discovery, not a native loading fault.
        let admitted =
            match library.get::<unsafe extern "C" fn(*const c_void) -> c_int>(b"OfxSetHost\0") {
                Ok(bootstrap) => match bootstrap(host.handle.as_ptr().cast_const()) {
                    0 => true,
                    1 => false,
                    status => return Err(invalid(format!("OpenFX bootstrap failed ({status})"))),
                },
                Err(_) => true,
            };
        let count = if admitted { count() } else { 0 };
        if !(0..=MAX_PLUGINS).contains(&count) {
            return Err(invalid("OpenFX plugin count is outside the admitted range"));
        }
        let mut plugins = Vec::new();
        for index in 0..count {
            let pointer = get_plugin(index);
            if pointer.is_null() {
                return Err(invalid(format!("OpenFX plugin {index} has no descriptor")));
            }
            let header = &*pointer;
            if header.api_version != 1 || !is_image_effect_api(header.plugin_api) {
                continue;
            }
            let identifier = read_ascii(header.plugin_identifier, MAX_IDENTIFIER_BYTES)?;
            if !valid_identifier(&identifier)
                || header.set_host.is_none()
                || header.main_entry.is_none()
            {
                return Err(invalid(format!(
                    "OpenFX image-effect plugin {index} has an invalid header"
                )));
            }
            plugins.push(OpenFxPluginDescriptor {
                identifier,
                api_version: header.api_version,
                version_major: header.version_major,
                version_minor: header.version_minor,
            });
        }
        plugins
    };
    if sha256_file(&path)? != request.binary_sha256 {
        return Err(unavailable("OpenFX binary changed while loaded"));
    }
    Ok(plugins)
}

#[repr(C)]
struct OfxPlugin {
    plugin_api: *const c_char,
    api_version: c_int,
    plugin_identifier: *const c_char,
    version_major: c_uint,
    version_minor: c_uint,
    set_host: Option<unsafe extern "C" fn(*mut c_void)>,
    main_entry: Option<
        unsafe extern "C" fn(*const c_char, *const c_void, *mut c_void, *mut c_void) -> c_int,
    >,
}

// Compare only the one admitted API, including its terminator. Unknown APIs
// have no product string-size/ASCII requirement and need no owned allocation.
unsafe fn is_image_effect_api(pointer: *const c_char) -> bool {
    if pointer.is_null() {
        return false;
    }
    for (index, expected) in IMAGE_EFFECT_API.bytes().chain(std::iter::once(0)).enumerate() {
        // SAFETY: A legal header contains a terminated C string. Stop at the
        // first differing byte (including an early NUL), so a short string is
        // never read beyond its terminator. Malformed plugins remain supervised.
        if unsafe { *pointer.add(index) } as u8 != expected {
            return false;
        }
    }
    true
}

unsafe fn read_ascii(
    pointer: *const c_char,
    capacity: usize,
) -> Result<String, OpenFxDiscoveryError> {
    if pointer.is_null() {
        return Err(invalid("OpenFX descriptor string pointer is null"));
    }
    let mut bytes = Vec::new();
    for index in 0..capacity {
        // SAFETY: A plugin-provided pointer may be malformed, but this read is
        // confined to the supervised worker and capped at `capacity` bytes.
        let byte = unsafe { *pointer.add(index) } as u8;
        if byte == 0 {
            return String::from_utf8(bytes)
                .map_err(|error| invalid(format!("OpenFX descriptor is not ASCII: {error}")));
        }
        if !(0x20..=0x7e).contains(&byte) {
            return Err(invalid(
                "OpenFX descriptor contains a non-ASCII or control byte",
            ));
        }
        bytes.push(byte);
    }
    Err(invalid("OpenFX descriptor string exceeds its size limit"))
}

fn valid_identifier(identifier: &str) -> bool {
    !identifier.is_empty()
        && identifier.len() < MAX_IDENTIFIER_BYTES
        && identifier.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

pub(crate) fn sha256_file(path: &Path) -> Result<String, OpenFxDiscoveryError> {
    sha256_file_with_checkpoint(path, &mut || Ok(()))
}

pub(crate) fn sha256_file_with_checkpoint<E: From<OpenFxDiscoveryError>>(
    path: &Path,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<String, E> {
    let mut digest = Sha256::new();
    read_binary_chunks(path, checkpoint, |bytes| digest.update(bytes))?;
    Ok(format!("{:x}", digest.finalize()))
}

/// Runtime content digest of the exact bytes identified by discovery's SHA-256.
/// When deriving a second digest, both cover the same chunks of one open file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "algorithm",
    content = "digest",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum VerifiedBinaryContent {
    Sha256([u8; 32]),
    Blake3([u8; 32]),
}

/// One admission read. A suspended startup keeps its original open file and
/// the digest of every completed chunk. This state never caches a path match.
pub(crate) struct BinaryContentRead {
    file: File,
    digest: BinaryContentDigest,
    bytes_read: u64,
}

enum BinaryContentDigest {
    Sha256(ResidentSha256),
    Blake3(Box<blake3::Hasher>),
}

impl BinaryContentRead {
    pub(crate) fn start(
        path: &Path,
        expected: VerifiedBinaryContent,
    ) -> Result<Self, OpenFxDiscoveryError> {
        Self::from_file(open_binary(path)?, expected)
    }

    pub(crate) fn from_file(
        file: File,
        expected: VerifiedBinaryContent,
    ) -> Result<Self, OpenFxDiscoveryError> {
        let digest = match expected {
            VerifiedBinaryContent::Sha256(_) => {
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                let digest = ResidentSha256::new()
                    .ok_or_else(|| unavailable("OpenFX SHA-256 context allocation failed"))?;
                #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
                let digest = ResidentSha256::new();
                BinaryContentDigest::Sha256(digest)
            }
            VerifiedBinaryContent::Blake3(_) => BinaryContentDigest::Blake3(Box::default()),
        };
        Ok(Self { file, digest, bytes_read: 0 })
    }

    pub(crate) fn bytes_read(&self) -> u64 {
        self.bytes_read
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub(crate) fn into_file(self) -> File {
        self.file
    }

    pub(crate) fn complete<E: From<OpenFxDiscoveryError>>(
        &mut self,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<VerifiedBinaryContent, E> {
        self.complete_observing(checkpoint, |_| {})
    }

    fn complete_observing<E: From<OpenFxDiscoveryError>>(
        &mut self,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
        mut observe: impl FnMut(&[u8]),
    ) -> Result<VerifiedBinaryContent, E> {
        scan_binary_chunks(&mut self.file, checkpoint, |bytes| {
            self.bytes_read = self.bytes_read.saturating_add(bytes.len() as u64);
            match &mut self.digest {
                BinaryContentDigest::Sha256(digest) => digest.update(bytes),
                BinaryContentDigest::Blake3(digest) => {
                    digest.update(bytes);
                }
            }
            observe(bytes);
        })?;
        Ok(match &self.digest {
            BinaryContentDigest::Sha256(digest) => {
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                let bytes = digest.digest();
                #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
                let bytes = digest.clone().finalize().into();
                VerifiedBinaryContent::Sha256(bytes)
            }
            BinaryContentDigest::Blake3(digest) => {
                VerifiedBinaryContent::Blake3(*digest.finalize().as_bytes())
            }
        })
    }
}

/// The bank reserves the full length before offering this slot. Build it only
/// from the very chunks whose digest matched. Each later check still opens
/// the selected path anew and reads it through EOF, including on rebinding.
#[derive(Debug)]
pub(crate) struct BinaryReference {
    expected: VerifiedBinaryContent,
    len: usize,
    bytes: std::sync::OnceLock<Vec<u8>>,
}

impl BinaryReference {
    #[cfg(test)]
    pub(crate) fn is_populated(&self) -> bool {
        self.bytes.get().is_some()
    }

    pub(crate) fn new(expected: VerifiedBinaryContent, len: usize) -> Self {
        Self { expected, len, bytes: Default::default() }
    }

    pub(crate) fn matches<E: From<OpenFxDiscoveryError>>(
        &self,
        expected: VerifiedBinaryContent,
        path: &Path,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        if self.expected != expected {
            return expected.matches_with_checkpoint(path, checkpoint);
        }
        if let Some(reference) = self.bytes.get() {
            let mut remaining = Some(reference.as_slice());
            read_binary_chunks(path, checkpoint, |chunk| {
                remaining = remaining.and_then(|tail| tail.strip_prefix(chunk));
            })?;
            return Ok(remaining == Some(&[]));
        }
        checkpoint()?;
        let mut reader = BinaryContentRead::start(path, expected)?;
        let mut copy = Vec::new();
        if copy.try_reserve_exact(self.len).is_err() || copy.capacity() != self.len {
            return Ok(reader.complete(checkpoint)? == expected);
        }
        let digest = reader.complete_observing(checkpoint, |chunk| {
            if chunk.len() <= self.len - copy.len() {
                copy.extend_from_slice(chunk);
            }
        })?;
        if digest == expected && reader.bytes_read() == self.len as u64 {
            let _ = self.bytes.set(copy);
        }
        Ok(digest == expected)
    }
}

impl VerifiedBinaryContent {
    #[cfg(test)]
    pub(crate) fn empty_fixture() -> Self {
        Self::Blake3(*blake3::hash(&[]).as_bytes())
    }

    fn read<E: From<OpenFxDiscoveryError>>(
        path: &Path,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(String, Self), E> {
        let mut sha256 = Sha256::new();
        let mut blake3 = (!prefer_apple_hardware_sha256()).then(blake3::Hasher::new);
        read_binary_chunks(path, checkpoint, |bytes| {
            sha256.update(bytes);
            if let Some(digest) = &mut blake3 {
                digest.update(bytes);
            }
        })?;
        let sha256 = sha256.finalize();
        let identity = format!("{sha256:x}");
        let content = match blake3 {
            Some(digest) => Self::Blake3(*digest.finalize().as_bytes()),
            None => Self::Sha256(sha256.into()),
        };
        Ok((identity, content))
    }

    #[cfg(test)]
    pub(crate) fn matches(&self, path: &Path) -> Result<bool, OpenFxDiscoveryError> {
        self.matches_with_checkpoint(path, &mut || Ok(()))
    }

    pub(crate) fn matches_with_checkpoint<E: From<OpenFxDiscoveryError>>(
        &self,
        path: &Path,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        checkpoint()?;
        Ok(BinaryContentRead::start(path, *self)?.complete(checkpoint)? == *self)
    }
}

// On Apple Silicon, retain the catalog's SHA-256 as the resident identity.
// Both the discovery and resident digest implementations use hardware SHA-2.
fn prefer_apple_hardware_sha256() -> bool {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        std::arch::is_aarch64_feature_detected!("sha2")
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        false
    }
}

fn read_binary_chunks<E: From<OpenFxDiscoveryError>>(
    path: &Path,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
    update: impl FnMut(&[u8]),
) -> Result<(), E> {
    checkpoint()?;
    scan_binary_chunks(&mut open_binary(path)?, checkpoint, update)
}

pub(crate) fn open_binary(path: &Path) -> Result<File, OpenFxDiscoveryError> {
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A path may have changed since selection. Open without waiting for
        // a stream peer, then validate the actual object behind the handle.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options
        .read(true)
        .open(path)
        .map_err(|error| unavailable(format!("OpenFX binary cannot be read: {error}")))?;
    let metadata = file
        .metadata()
        .map_err(|error| unavailable(format!("OpenFX binary type cannot be read: {error}")))?;
    if !metadata.is_file() {
        return Err(invalid("OpenFX binary must be a regular file"));
    }
    Ok(file)
}

fn scan_binary_chunks<E: From<OpenFxDiscoveryError>>(
    file: &mut File,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
    mut update: impl FnMut(&[u8]),
) -> Result<(), E> {
    let mut buffer = [0u8; 64 * 1024];
    loop {
        checkpoint()?;
        let count = file
            .read(&mut buffer)
            .map_err(|error| unavailable(format!("OpenFX binary read failed: {error}")))?;
        if count == 0 {
            break;
        }
        update(&buffer[..count]);
    }
    Ok(())
}

pub(crate) fn read_bounded(path: &Path) -> Result<Vec<u8>, OpenFxDiscoveryError> {
    let metadata = fs::metadata(path)
        .map_err(|error| unavailable(format!("OpenFX worker message is unavailable: {error}")))?;
    if !metadata.is_file() || metadata.len() > MAX_MESSAGE_BYTES {
        return Err(invalid("OpenFX worker message exceeds its size limit"));
    }
    let bytes = fs::read(path)
        .map_err(|error| unavailable(format!("OpenFX worker message cannot be read: {error}")))?;
    if bytes.len() as u64 > MAX_MESSAGE_BYTES {
        return Err(invalid(
            "OpenFX worker message changed beyond its size limit",
        ));
    }
    Ok(bytes)
}

fn invalid(reason: impl Into<String>) -> OpenFxDiscoveryError {
    OpenFxDiscoveryError::Invalid(reason.into())
}

fn unavailable(reason: impl Into<String>) -> OpenFxDiscoveryError {
    OpenFxDiscoveryError::Unavailable(reason.into())
}

#[cfg(test)]
pub(crate) fn fixture_native_directory(bundle: &Path) -> Option<PathBuf> {
    let architecture = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "Win64",
        ("windows", "x86") => "Win32",
        ("linux", "x86_64") => "Linux-x86-64",
        ("linux", "x86") => "Linux-x86",
        ("macos", _) => "MacOS",
        _ => return None,
    };
    let native = bundle.join("Contents").join(architecture);
    fs::create_dir_all(&native).expect("native directory");
    Some(native)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_versions_are_independent_of_export_order_and_id_only_refuses_ambiguity() {
        let plugin = |major, minor| OpenFxPluginDescriptor {
            identifier: "test.versioned".into(),
            api_version: 1,
            version_major: major,
            version_minor: minor,
        };
        let mut inspection = OpenFxBinaryInspection::metadata_fixture(
            PathBuf::from("must-not-load.ofx"),
            "a".repeat(64),
            vec![plugin(2, 0), plugin(3, 0), plugin(1, 0)],
        );
        assert!(inspection.unique_plugin("test.versioned").is_err());
        for major in [1, 2, 3] {
            inspection.require_plugin(&plugin(major, 0)).unwrap();
        }
        assert!(inspection.require_plugin(&plugin(4, 0)).is_err());
        assert!(inspection.require_plugin(&plugin(1, 1)).is_err());
        inspection.plugins.push(plugin(1, 0));
        assert!(inspection.require_plugin(&plugin(1, 0)).is_err());
        inspection.plugins = vec![plugin(u32::MAX, u32::MAX)];
        assert_eq!(
            inspection.unique_plugin("test.versioned").unwrap(),
            &plugin(u32::MAX, u32::MAX)
        );
    }

    #[test]
    fn canceled_discovery_never_resolves_or_spawns_an_invalid_selection() {
        assert!(matches!(
            inspect_openfx_binary_with_checkpoint(
                Path::new("invalid-helper"),
                Path::new("invalid-plugin"),
                &mut || Err(OpenFxDiscoveryError::Canceled),
            ),
            Err(OpenFxDiscoveryError::Canceled)
        ));
    }

    #[test]
    fn binary_identity_hash_observes_cancellation_between_read_chunks() {
        let directory = tempfile::tempdir().expect("staging");
        let path = directory.path().join("binary.ofx");
        fs::write(&path, vec![0_u8; 128 * 1024]).expect("fixture bytes");
        let mut checkpoints = 0;
        let result = sha256_file_with_checkpoint(&path, &mut || {
            checkpoints += 1;
            if checkpoints == 3 {
                Err(OpenFxDiscoveryError::Canceled)
            } else {
                Ok(())
            }
        });
        assert!(matches!(result, Err(OpenFxDiscoveryError::Canceled)));
    }

    #[test]
    fn resident_content_is_bound_to_discovery_and_reads_complete_binary_on_recheck() {
        let directory = tempfile::tempdir().unwrap();
        let binary = directory.path().join("binary.ofx");
        let mut bytes = vec![0x5a; 128 * 1024 + 13];
        fs::write(&binary, &bytes).unwrap();
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        let read = || {
            VerifiedBinaryContent::read(&binary, &mut || Ok::<_, OpenFxDiscoveryError>(())).unwrap()
        };
        let (discovered, content) = read();
        assert_eq!(discovered, sha256);
        assert!(content.matches(&binary).unwrap());

        let mut checks = 0;
        let interrupted = content.matches_with_checkpoint(&binary, &mut || {
            checks += 1;
            if checks == 3 {
                Err(OpenFxDiscoveryError::Canceled)
            } else {
                Ok(())
            }
        });
        assert!(matches!(interrupted, Err(OpenFxDiscoveryError::Canceled)));

        // Change the last, partial block without changing length.
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&binary, &bytes).unwrap();
        assert!(!content.matches(&binary).unwrap());
        assert_ne!(read().0, discovered);
    }

    #[test]
    fn binary_reference_only_publishes_a_complete_authenticated_read() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("module.ofx");
        let bytes = vec![0x41; 128 * 1024 + 19];
        let mut changed = bytes.clone();
        changed[64 * 1024] ^= 1;
        let other = VerifiedBinaryContent::Blake3(*blake3::hash(&changed).as_bytes());
        for expected in [
            VerifiedBinaryContent::Sha256(Sha256::digest(&bytes).into()),
            VerifiedBinaryContent::Blake3(*blake3::hash(&bytes).as_bytes()),
        ] {
            let reference = BinaryReference::new(expected, bytes.len());
            let check = |identity| {
                reference
                    .matches(identity, &path, &mut || Ok::<_, OpenFxDiscoveryError>(()))
                    .unwrap()
            };
            let cancel = || {
                let mut checkpoints = 0;
                let result = reference.matches(expected, &path, &mut || {
                    checkpoints += 1;
                    if checkpoints == 3 {
                        Err(OpenFxDiscoveryError::Canceled)
                    } else {
                        Ok(())
                    }
                });
                assert!(matches!(result, Err(OpenFxDiscoveryError::Canceled)));
            };
            fs::write(&path, &changed).unwrap();
            assert!(!check(expected));
            fs::write(&path, &bytes).unwrap();
            cancel();
            assert!(reference.bytes.get().is_none());
            assert!(check(expected));
            assert_eq!(reference.bytes.get().unwrap(), &bytes);
            cancel();
            assert!(check(expected));
            assert!(!check(other));
            fs::remove_file(&path).unwrap();
            fs::write(&path, &changed).unwrap();
            assert!(!check(expected));
            assert!(check(other));
            fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
            assert!(!check(expected));
            fs::write(&path, [&bytes[..], &[0]].concat()).unwrap();
            assert!(!check(expected));
            fs::write(&path, &bytes).unwrap();
            assert!(check(expected));
        }
    }

    #[test]
    fn binary_reader_requires_a_regular_file() {
        let root = tempfile::tempdir().unwrap();
        let binary = root.path().join("candidate.ofx");
        fs::write(&binary, b"binary contents").unwrap();
        let file = open_binary(&binary).unwrap();
        assert!(file.metadata().unwrap().is_file());
        assert!(open_binary(root.path()).is_err());

        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // The live File owns this descriptor throughout the flag query.
            let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
            assert_ne!(flags, -1);
            assert_ne!(flags & libc::O_NONBLOCK, 0);
        }
    }

    #[test]
    fn interrupted_content_scan_resumes_the_same_reader_and_digest() {
        let directory = tempfile::tempdir().unwrap();
        let binary = directory.path().join("binary.ofx");
        let original = vec![0x5a; 128 * 1024 + 13];
        let algorithms = [
            VerifiedBinaryContent::Sha256(Sha256::digest(&original).into()),
            VerifiedBinaryContent::Blake3(*blake3::hash(&original).as_bytes()),
        ];
        for expected in algorithms {
            for change_tail in [false, true] {
                fs::write(&binary, &original).unwrap();
                let mut reader = BinaryContentRead::start(&binary, expected).unwrap();
                let mut checks = 0;
                let interrupted = reader.complete(&mut || {
                    checks += 1;
                    if checks == 3 {
                        Err(OpenFxDiscoveryError::Canceled)
                    } else {
                        Ok(())
                    }
                });
                assert!(matches!(interrupted, Err(OpenFxDiscoveryError::Canceled)));
                if change_tail {
                    use std::io::{Seek, SeekFrom, Write};
                    let mut writer = fs::OpenOptions::new().write(true).open(&binary).unwrap();
                    writer.seek(SeekFrom::End(-1)).unwrap();
                    writer.write_all(&[0x5b]).unwrap();
                }
                let mut remaining_checks = 0;
                let actual = reader
                    .complete(&mut || {
                        remaining_checks += 1;
                        Ok::<(), OpenFxDiscoveryError>(())
                    })
                    .unwrap();
                assert_eq!(
                    remaining_checks, 2,
                    "only the tail and EOF are still unread"
                );
                assert_eq!(actual == expected, !change_tail);
                assert_eq!(
                    reader.complete(&mut || Ok::<(), OpenFxDiscoveryError>(())).unwrap(),
                    actual,
                    "reading the digest preserves the state at EOF"
                );
            }
        }
    }

    #[test]
    fn descriptor_contract_rejects_controls_and_duplicates() {
        assert!(valid_identifier("org.openfx.Basic"));
        assert!(!valid_identifier("bad identifier"));
        assert!(!valid_identifier("bad\nidentifier"));
        assert!(!valid_identifier(""));
    }

    #[test]
    fn native_loading_is_not_attempted_for_invalid_parent_paths() {
        let helper = Path::new("relative-helper");
        assert!(matches!(
            inspect_openfx_binary(helper, Path::new("relative.ofx")),
            Err(OpenFxDiscoveryError::Invalid(_))
        ));
    }

    #[test]
    fn bundle_resolution_requires_one_native_binary_for_this_architecture() {
        let root = tempfile::tempdir().expect("bundle fixture");
        let bundle = root.path().join("Basic.ofx.bundle");
        let Some(native) = fixture_native_directory(&bundle) else {
            return;
        };
        let first = native.join("Basic.ofx");
        fs::write(&first, b"fixture").expect("first binary");
        let canonical = fs::canonicalize(&first).expect("canonical");
        assert_eq!(resolve_openfx_binary(&first).unwrap(), canonical);
        assert!(resolve_openfx_bundle(&first).is_err());
        assert_eq!(resolve_openfx_bundle(&bundle).unwrap(), canonical);
        assert_eq!(
            resolve_openfx_binary(&bundle).expect("one binary"),
            canonical
        );
        fs::write(native.join("Other.ofx"), b"fixture").expect("second binary");
        assert!(matches!(
            resolve_openfx_bundle(&bundle),
            Err(OpenFxDiscoveryError::Invalid(_))
        ));
        assert!(matches!(
            resolve_openfx_binary(&bundle),
            Err(OpenFxDiscoveryError::Invalid(_))
        ));
    }
    #[test]
    #[ignore = "requires the owned SessionProbe native bundle"]
    fn native_discovery_skips_long_unknown_apis_before_descriptor_validation() {
        const TEST: &str = "openfx_adapter::tests::native_discovery_skips_long_unknown_apis_before_descriptor_validation";
        if !crate::openfx_host::shared_frame_tests::qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "mixed_api_long")],
        ) {
            return;
        }
        let path = resolve_openfx_binary(&PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY")
                .expect("owned SessionProbe binary"),
        ))
        .expect("probe path");
        let request = DiscoveryRequest {
            binary_path: path.clone(),
            binary_sha256: sha256_file(&path).expect("probe fingerprint"),
        };
        for _ in 0..3 {
            let plugins = inspect_loaded_binary(&request)
                .expect("skip unknown long API without applying known-API metadata bounds");
            assert_eq!(plugins.len(), 1);
            assert_eq!(plugins[0].identifier, "uk.co.thefoundry.BasicGainPlugin");
            assert_eq!(plugins[0].api_version, 1);
        }
    }

    #[test]
    #[ignore = "requires the owned SessionProbe native bundle"]
    fn native_discovery_bootstrap_owns_image_memory_and_releases_host_binding() {
        const TEST: &str = "openfx_adapter::tests::native_discovery_bootstrap_owns_image_memory_and_releases_host_binding";
        if !crate::openfx_host::shared_frame_tests::qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "bootstrap_memory")],
        ) {
            return;
        }
        let path = resolve_openfx_binary(&PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY")
                .expect("owned SessionProbe binary"),
        ))
        .expect("probe path");
        let request = DiscoveryRequest {
            binary_path: path.clone(),
            binary_sha256: sha256_file(&path).expect("probe fingerprint"),
        };
        for _ in 0..3 {
            let plugins = inspect_loaded_binary(&request)
                .expect("host-owned image memory must work during early bootstrap");
            assert_eq!(plugins.len(), 1);
            assert_eq!(plugins[0].identifier, "uk.co.thefoundry.BasicGainPlugin");
        }
        // Sequential owners must fully release the native singleton binding.
        // The test uses the existing constructor, without exporting a test-only
        // global accessor or introducing another native bootstrap owner path.
        let first = NativeDiscoveryHost::create().expect("fresh owner after repeated bootstrap");
        drop(first);
        let second = NativeDiscoveryHost::create().expect("binding released before next owner");
        drop(second);
    }

    #[test]
    #[ignore = "requires the owned SessionProbe native bundle"]
    fn native_discovery_refuses_busy_owners_without_waiting_or_switching_host_callbacks() {
        const TEST: &str = "openfx_adapter::tests::native_discovery_refuses_busy_owners_without_waiting_or_switching_host_callbacks";
        if !crate::openfx_host::shared_frame_tests::qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "bootstrap_memory")],
        ) {
            return;
        }
        let path = resolve_openfx_binary(&PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY")
                .expect("owned SessionProbe binary"),
        ))
        .expect("probe path");
        let first = NativeDiscoveryHost::create().expect("first host owner");
        assert!(
            matches!(NativeDiscoveryHost::create(),
            Err(OpenFxDiscoveryError::Unavailable(reason)) if reason.ends_with("(9)")),
            "same-thread second owner must return native HostBusy immediately"
        );
        let other = std::thread::spawn(|| {
            matches!(NativeDiscoveryHost::create(),
            Err(OpenFxDiscoveryError::Unavailable(reason)) if reason.ends_with("(9)"))
        });
        assert!(
            other.join().expect("second owner thread"),
            "cross-thread owner must return HostBusy, without waiting for first drop"
        );
        crate::openfx_host::shared_frame_tests::native_canonical_geometry_overflow_refuses_before_binary_loading();
        // The first owner's live suite must remain usable after both refused
        // attempts. The fixture performs allocation/lock/write/read/free through
        // the exposed suite, rather than inspecting a vendor global pointer.
        // SAFETY: Library and its export remain live until after bootstrap; the
        // first owner remains live until the library has been unloaded.
        unsafe {
            let library = Library::new(path).expect("bootstrap fixture library");
            let bootstrap = library
                .get::<unsafe extern "C" fn(*const c_void) -> c_int>(b"OfxSetHost\0")
                .expect("owned optional bootstrap");
            assert_eq!(
                bootstrap(first.handle.as_ptr().cast_const()),
                0,
                "refused owners must not replace the first host's image-memory binding"
            );
        }
        drop(first);
        let next = NativeDiscoveryHost::create().expect("owner after first complete teardown");
        drop(next);
    }
}
