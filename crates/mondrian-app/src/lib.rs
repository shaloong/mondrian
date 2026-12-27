// The Viewer retirement owner carries wgpu resources across the retirement
// worker boundary. Their nested backend types need a deeper Send proof.
#![recursion_limit = "256"]

/// mondrian-app — product state and the app UI editor shell.
pub mod app;
pub mod app_ui;
pub mod diagnostic_logging;
pub mod openfx_adapter;
pub mod openfx_effect;
pub mod openfx_host;
pub(crate) mod product_assets;
pub mod resource_inspection;

/// Both the installed companion and standalone editor speak the same private
/// protocols. Leave argument parsing to each mode, including the session nonce.
pub fn dispatch_openfx_worker(
    mode: &std::ffi::OsStr,
) -> Option<Result<(), Box<dyn std::error::Error>>> {
    use openfx_adapter::{run_openfx_discovery_worker, OPENFX_DISCOVERY_WORKER_ARGUMENT};
    use openfx_host::{
        run_openfx_catalog_describe_worker, run_openfx_describe_worker, run_openfx_resident_worker,
        OPENFX_CATALOG_DESCRIBE_WORKER_ARGUMENT, OPENFX_DESCRIBE_WORKER_ARGUMENT,
        OPENFX_RESIDENT_WORKER_ARGUMENT,
    };
    Some(match mode.to_str()? {
        OPENFX_DISCOVERY_WORKER_ARGUMENT => run_openfx_discovery_worker().map_err(Into::into),
        OPENFX_CATALOG_DESCRIBE_WORKER_ARGUMENT => {
            run_openfx_catalog_describe_worker().map_err(Into::into)
        }
        OPENFX_DESCRIBE_WORKER_ARGUMENT => run_openfx_describe_worker().map_err(Into::into),
        OPENFX_RESIDENT_WORKER_ARGUMENT => run_openfx_resident_worker().map_err(Into::into),
        _ => return None,
    })
}
