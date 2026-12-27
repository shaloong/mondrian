//! Optional lifecycle witness for the owned native VST3 fixtures.
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use vst3::Steinberg::{kInternalError, kResultFalse, kResultOk, tresult};

pub(super) struct RetirementAudit {
    path: PathBuf,
    refused_callback: &'static str,
    arm_on_start: bool,
    armed: AtomicBool,
}

impl RetirementAudit {
    pub(super) fn from_environment() -> Option<Self> {
        let directory = PathBuf::from(std::env::var_os("MONDRIAN_VST3_RETIREMENT_AUDIT")?);
        let (refused_callback, arm_on_start) =
            match std::env::var("MONDRIAN_VST3_RETIREMENT_REFUSAL").ok()?.as_str() {
                "stop" => ("stop", false),
                "deactivate" => ("deactivate", false),
                "startup-stop" => ("stop", true),
                _ => return None,
            };
        Some(Self {
            path: directory.join(format!("{}.audit", std::process::id())),
            refused_callback,
            arm_on_start,
            armed: AtomicBool::new(false),
        })
    }

    pub(super) fn arm(&self) {
        self.armed.store(true, Ordering::Release);
    }

    pub(super) fn arms_on_start(&self) -> bool {
        self.arm_on_start
    }

    pub(super) fn observe(&self, callback: &str) -> tresult {
        if callback == "start" && self.arms_on_start() {
            self.arm();
        }
        // Cold discovery probes the execution contract before starting DSP.
        if !self.armed.load(Ordering::Acquire) {
            return kResultOk;
        }
        match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut file| writeln!(file, "{callback}"))
        {
            Ok(()) if callback == self.refused_callback => kResultFalse,
            Ok(()) => kResultOk,
            Err(_) => kInternalError,
        }
    }
}
