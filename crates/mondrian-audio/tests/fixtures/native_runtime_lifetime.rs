//! Runtime code used by the two owned Rust plugin fixtures.

fn main() {
    println!("cargo:rerun-if-changed=../native_runtime_lifetime.rs");
    if matches!(std::env::var("CARGO_CFG_TARGET_OS").as_deref(), Ok("linux")) {
        // Both fixtures use std::thread::current for native thread-contract
        // checks. Rust's pthread TLS guard can call into this cdylib after the
        // last instance and dlclose, when a host-owned thread finally exits.
        // Retain ELF code through process exit; normal instance destruction,
        // COM release and ModuleExit still run at their original boundaries.
        println!("cargo:rustc-link-arg-cdylib=-Wl,-z,nodelete");
    }
}
