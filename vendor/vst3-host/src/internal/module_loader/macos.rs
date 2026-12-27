//! macOS-specific VST3 module loading using CoreFoundation CFBundle APIs
//!
//! According to VST3 specification:
//! - bundleEntry/bundleExit functions are REQUIRED on macOS
//! - Must call bundleEntry after CFBundleLoadExecutable and before GetPluginFactory
//! - Must call bundleExit before unloading or on program termination
//! - Host must reject plugins not exporting these functions

use super::VstModule;
use crate::error::{Error, Result};
use crate::internal::utils::{bundle_directory, has_vst3_extension};
use core_foundation::{
    base::{Boolean, CFRelease, CFRetain, CFTypeRef, TCFType},
    bundle::{
        CFBundle, CFBundleGetFunctionPointerForName, CFBundleLoadExecutable, CFBundleRef,
        CFBundleUnloadExecutable,
    },
    string::CFString,
    url::CFURL,
};
use std::path::{Path, PathBuf};
use vst3::Steinberg::IPluginFactory;

/// The architecture this host binary was built for (what the plugin must also provide).
#[cfg(target_arch = "aarch64")]
const HOST_ARCH: &str = "arm64";
#[cfg(target_arch = "x86_64")]
const HOST_ARCH: &str = "x86_64";
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
const HOST_ARCH: &str = "unknown";

/// Resolve the executable on the same Core Foundation bundle the loader will use.
/// An explicit binary selects that file only, even if the bundle has other executables.
pub(crate) fn resolve_bundle(selection: &Path) -> Result<(CFBundle, PathBuf)> {
    let selected = selection.canonicalize()?;
    let bundle_path = if selected.is_dir() {
        has_vst3_extension(&selected).then_some(selected.clone())
    } else {
        // Prefer the bundle that the caller named. An escaping file symlink must
        // not silently select the bundle containing its target.
        bundle_directory(selection)
            .or_else(|| bundle_directory(&selected))
            .map(Path::canonicalize)
            .transpose()?
            .filter(|parent| has_vst3_extension(parent) && parent.is_dir())
    }
    .ok_or_else(|| Error::PluginLoadFailed("VST3 selection requires a .vst3 bundle".into()))?;

    let bundle = CFURL::from_path(&bundle_path, true)
        .and_then(CFBundle::new)
        .ok_or_else(|| Error::PluginLoadFailed("Could not open the VST3 bundle".into()))?;
    let executable = bundle
        .executable_url()
        .and_then(|url| url.to_path())
        .ok_or_else(|| Error::PluginLoadFailed("VST3 bundle has no executable URL".into()))?
        .canonicalize()?;
    if !executable.is_file() || !executable.starts_with(&bundle_path) {
        return Err(Error::PluginLoadFailed(
            "VST3 bundle executable must be a regular file within the bundle".into(),
        ));
    }
    if selected != bundle_path && selected != executable {
        return Err(Error::PluginLoadFailed(
            "VST3 selection differs from the bundle executable".into(),
        ));
    }
    Ok((bundle, executable))
}

/// Parse Mach-O / fat-binary headers for CPU types we care about. Only x86_64 and arm64 are
/// mapped (the only relevant macOS targets); other/unknown CPU types are ignored.
fn parse_macho_archs(data: &[u8]) -> Vec<&'static str> {
    fn arch_name(cputype: u32) -> Option<&'static str> {
        match cputype {
            0x0100_0007 => Some("x86_64"),
            0x0100_000c => Some("arm64"),
            _ => None,
        }
    }
    if data.len() < 8 {
        return Vec::new();
    }
    let mut archs = Vec::new();
    let magic = [data[0], data[1], data[2], data[3]];
    if magic == [0xca, 0xfe, 0xba, 0xbe] {
        // Fat binary, big-endian header: nfat_arch then fat_arch[] (cputype is first u32).
        let nfat = u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as usize;
        for i in 0..nfat {
            let off = 8 + i * 20;
            if off + 4 > data.len() {
                break;
            }
            let cputype =
                u32::from_be_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]);
            if let Some(a) = arch_name(cputype) {
                if !archs.contains(&a) {
                    archs.push(a);
                }
            }
        }
    } else if magic == [0xcf, 0xfa, 0xed, 0xfe] {
        // Thin 64-bit Mach-O, little-endian: cputype is the u32 right after the magic.
        let cputype = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
        if let Some(a) = arch_name(cputype) {
            archs.push(a);
        }
    }
    archs
}

/// Function signature for bundleEntry
type BundleEntryFunc = unsafe extern "C" fn(bundle: CFBundleRef) -> Boolean;

/// Function signature for bundleExit
type BundleExitFunc = unsafe extern "C" fn() -> Boolean;

/// Function signature for GetPluginFactory
type GetPluginFactoryFunc = unsafe extern "C" fn() -> *mut IPluginFactory;

/// macOS VST3 module implementation using CFBundle APIs
pub struct MacOSModule {
    /// CoreFoundation bundle reference
    bundle: CFBundle,
    /// Path to the module (diagnostics / config record)
    #[allow(dead_code)]
    path: std::path::PathBuf,
    /// bundleExit function pointer (for cleanup)
    bundle_exit: Option<BundleExitFunc>,
    /// GetPluginFactory function pointer
    get_factory_fn: Option<GetPluginFactoryFunc>,
}

impl MacOSModule {
    /// Load a VST3 bundle using the correct macOS sequence
    pub(super) fn load(bundle_owner: CFBundle, executable: PathBuf) -> Result<Box<dyn VstModule>> {
        let bundle = bundle_owner.as_concrete_TypeRef();
        unsafe {
            log::debug!("Loading VST3 executable: {}", executable.display());

            // Step 2: Load the bundle executable
            log::debug!("Step 2: Loading bundle executable...");
            let load_result = CFBundleLoadExecutable(bundle);
            if load_result == 0 {
                // The most common cause on Apple Silicon is an architecture mismatch
                // (e.g. an x86_64-only plugin in an arm64 host). Diagnose it so the error
                // is actionable rather than just "failed to load".
                let detail = match std::fs::read(&executable)
                    .map_or_else(|_| Vec::new(), |data| parse_macho_archs(&data))
                {
                    archs if !archs.is_empty() && !archs.contains(&HOST_ARCH) => format!(
                        "Failed to load bundle executable: plugin is {}-only but this host \
                         is {HOST_ARCH}. Run the host under Rosetta or use a universal/{HOST_ARCH} \
                         build of the plugin.",
                        archs.join("+")
                    ),
                    _ => "Failed to load bundle executable".to_string(),
                };
                return Err(Error::PluginLoadFailed(detail));
            }

            log::debug!("Bundle executable loaded");

            // Step 3: Get bundleEntry function pointer (REQUIRED)
            log::debug!("Step 3: Getting bundleEntry function...");
            let bundle_entry_name = CFString::new("bundleEntry");
            let bundle_entry_ptr =
                CFBundleGetFunctionPointerForName(bundle, bundle_entry_name.as_concrete_TypeRef());

            if bundle_entry_ptr.is_null() {
                CFBundleUnloadExecutable(bundle);
                return Err(Error::PluginLoadFailed(
                    "Bundle does not export the required 'bundleEntry' function".to_string(),
                ));
            }

            let bundle_entry: BundleEntryFunc = std::mem::transmute(bundle_entry_ptr);
            log::debug!("bundleEntry function found");

            // Step 4: Get bundleExit function pointer (REQUIRED)
            log::debug!("Step 4: Getting bundleExit function...");
            let bundle_exit_name = CFString::new("bundleExit");
            let bundle_exit_ptr =
                CFBundleGetFunctionPointerForName(bundle, bundle_exit_name.as_concrete_TypeRef());

            if bundle_exit_ptr.is_null() {
                CFBundleUnloadExecutable(bundle);
                return Err(Error::PluginLoadFailed(
                    "Bundle does not export the required 'bundleExit' function".to_string(),
                ));
            }

            let bundle_exit: BundleExitFunc = std::mem::transmute(bundle_exit_ptr);
            log::debug!("bundleExit function found");

            // Step 5: Call bundleEntry (MUST be called before GetPluginFactory)
            log::debug!("Step 5: Calling bundleEntry...");
            CFRetain(bundle as CFTypeRef); // Retain for bundleEntry
            let entry_result = bundle_entry(bundle);
            if entry_result == 0 {
                CFRelease(bundle as CFTypeRef); // Release our retain
                CFBundleUnloadExecutable(bundle);
                return Err(Error::PluginLoadFailed(
                    "bundleEntry function returned false".to_string(),
                ));
            }

            log::debug!("bundleEntry called successfully");

            // Step 6: Get GetPluginFactory function pointer
            log::debug!("Step 6: Getting GetPluginFactory function...");
            let factory_name = CFString::new("GetPluginFactory");
            let factory_ptr =
                CFBundleGetFunctionPointerForName(bundle, factory_name.as_concrete_TypeRef());

            if factory_ptr.is_null() {
                // Cleanup on failure
                bundle_exit();
                CFRelease(bundle as CFTypeRef); // Release bundleEntry's retain
                CFBundleUnloadExecutable(bundle);
                return Err(Error::PluginLoadFailed(
                    "Bundle does not export 'GetPluginFactory' function".to_string(),
                ));
            }

            let get_factory_fn: GetPluginFactoryFunc = std::mem::transmute(factory_ptr);
            log::debug!("GetPluginFactory function found");

            log::info!("=== macOS VST3 MODULE LOADING COMPLETE ===");
            log::info!("Bundle loaded successfully: {}", executable.display());

            Ok(Box::new(Self {
                bundle: bundle_owner,
                path: executable,
                bundle_exit: Some(bundle_exit),
                get_factory_fn: Some(get_factory_fn),
            }))
        }
    }
}

// SAFETY: CFBundleRef is not automatically Send, but VST3 modules are typically loaded
// and used on a single thread (usually the main thread), so this is safe in practice.
// The bundle loading and unloading happens in a controlled manner.
unsafe impl Send for MacOSModule {}

impl VstModule for MacOSModule {
    fn visit_owned_storage(
        &self,
        visitor: &mut dyn crate::host_storage::HostStorageVisitor,
    ) -> std::result::Result<(), crate::host_storage::HostStorageError> {
        visitor.visit(crate::host_storage::HostStorageRef::path(&self.path)?)
    }

    fn get_factory(&self) -> Result<*mut IPluginFactory> {
        match self.get_factory_fn {
            Some(factory_fn) => {
                let factory = unsafe { factory_fn() };
                if factory.is_null() {
                    Err(Error::PluginLoadFailed(
                        "GetPluginFactory returned null".to_string(),
                    ))
                } else {
                    Ok(factory)
                }
            }
            None => Err(Error::PluginLoadFailed(
                "GetPluginFactory function not available".to_string(),
            )),
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for MacOSModule {
    fn drop(&mut self) {
        unsafe {
            log::debug!("=== macOS VST3 MODULE CLEANUP START ===");

            let bundle = self.bundle.as_concrete_TypeRef();

            // Step 1: Call bundleExit if available
            if let Some(bundle_exit) = self.bundle_exit.take() {
                log::debug!("Calling bundleExit...");
                let exit_result = bundle_exit();
                if exit_result != 0 {
                    log::debug!("bundleExit called successfully");
                } else {
                    log::warn!("bundleExit returned false");
                }

                // Release the retain from bundleEntry
                CFRelease(bundle as CFTypeRef);
            }

            // Step 2: Unload the bundle executable
            log::debug!("Unloading bundle executable...");
            CFBundleUnloadExecutable(bundle);
            log::debug!("Bundle executable unloaded");

            log::debug!("=== macOS VST3 MODULE CLEANUP COMPLETE ===");
        }
    }
}

#[cfg(test)]
mod arch_tests {
    use super::*;

    #[test]
    fn parses_thin_x86_64() {
        // MH_MAGIC_64 on disk (LE): CF FA ED FE, then cputype x86_64 (0x01000007) LE.
        let mut data = vec![0xcf, 0xfa, 0xed, 0xfe, 0x07, 0x00, 0x00, 0x01];
        data.resize(64, 0);
        assert_eq!(parse_macho_archs(&data), vec!["x86_64"]);
    }

    #[test]
    fn parses_fat_universal() {
        // FAT_MAGIC (BE): CA FE BA BE, nfat=2, two fat_arch entries (cputype is first u32 BE).
        let mut data = vec![0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 2];
        data.extend_from_slice(&0x0100_0007u32.to_be_bytes()); // x86_64
        data.extend_from_slice(&[0u8; 16]);
        data.extend_from_slice(&0x0100_000cu32.to_be_bytes()); // arm64
        data.extend_from_slice(&[0u8; 16]);
        assert_eq!(parse_macho_archs(&data), vec!["x86_64", "arm64"]);
    }

    #[test]
    fn ignores_garbage() {
        assert!(parse_macho_archs(&[0, 1, 2]).is_empty());
    }
}
