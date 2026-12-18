//! Parent-owned backing for one supervised native output.

use super::*;

#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, OwnedFd as OutputHandle};
#[cfg(target_os = "windows")]
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle as OutputHandle};

#[cfg(any(target_os = "linux", target_os = "windows"))]
#[derive(Debug)]
pub(super) struct OpenClAttachment([OutputHandle; 2]);

#[cfg(any(target_os = "linux", target_os = "windows"))]
impl OpenClAttachment {
    pub(super) fn raw_handles(&self) -> [usize; 2] {
        #[cfg(target_os = "linux")]
        return self.0.each_ref().map(|handle| handle.as_raw_fd() as usize);
        #[cfg(target_os = "windows")]
        self.0.each_ref().map(|handle| handle.as_raw_handle().addr())
    }

    #[cfg(target_os = "windows")]
    unsafe fn admit_win32(values: [u64; 2]) -> Result<Self, OpenFxHostError> {
        use windows_sys::Win32::Foundation::{
            GetHandleInformation, HANDLE_FLAG_INHERIT, HANDLE_FLAG_PROTECT_FROM_CLOSE,
        };

        if values[0] == values[1] {
            return Err(invalid(
                "OpenCL memory and semaphore refer to the same handle",
            ));
        }
        let adopt = |value| {
            let address = usize::try_from(value).map_err(|_| invalid("OpenCL handle overflows"))?;
            let handle = std::ptr::with_exposed_provenance_mut(address);
            let mut flags = 0;
            // SAFETY: the checked reply protocol transfers two local NT handles.
            // Inspecting a handle does not acquire its ownership.
            if address == 0
                || (-16..0).contains(&(address as isize))
                || unsafe { GetHandleInformation(handle, &mut flags) } == 0
                || flags & (HANDLE_FLAG_INHERIT | HANDLE_FLAG_PROTECT_FROM_CLOSE) != 0
            {
                return Err(invalid("OpenCL output requires a private NT handle"));
            }
            // SAFETY: only this exact reply may adopt the parent-issued handle.
            Ok(unsafe { OutputHandle::from_raw_handle(handle) })
        };
        Ok(Self([adopt(values[0])?, adopt(values[1])?]))
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum TargetReply {
    #[cfg(not(target_os = "macos"))]
    File {
        path: PathBuf,
    },
    #[cfg(target_os = "macos")]
    Fileport {
        ticket: u64,
    },
    #[cfg(target_os = "macos")]
    MetalSurface {
        ticket: u64,
    },
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    OpenCl {
        allocation_bytes: usize,
        dedicated: bool,
        #[cfg(target_os = "windows")]
        handles: [u64; 2],
        #[serde(skip)]
        admitted: Option<OpenClAttachment>,
    },
    Refused,
}

impl TargetReply {
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    fn check_opencl_loan(
        &self,
        spec: output_image::ImageSpec,
        retain_device: bool,
    ) -> Result<(), OpenFxHostError> {
        if let Self::OpenCl { allocation_bytes, admitted, .. } = self {
            if retain_device || admitted.is_some() {
                return Err(invalid(
                    "OpenCL output loan cannot be retained or readmitted",
                ));
            }
            spec.validate_opencl_allocation(*allocation_bytes)?;
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub(super) fn admit_opencl(
        &mut self,
        spec: output_image::ImageSpec,
        retain_device: bool,
        sequence: u64,
        receiver: Option<&descriptor_channel::Receiver>,
    ) -> Result<(), OpenFxHostError> {
        self.check_opencl_loan(spec, retain_device)?;
        if let Self::OpenCl { admitted, .. } = self {
            let receiver = receiver.ok_or_else(|| invalid("unbound OpenCL output descriptors"))?;
            *admitted = Some(OpenClAttachment(receiver.receive_output(sequence)?));
        }
        Ok(())
    }

    /// The original parent must relinquish the duplicated handles to this
    /// exact, authenticated, outstanding reply before sending it.
    #[cfg(target_os = "windows")]
    pub(super) unsafe fn admit_opencl(
        &mut self,
        spec: output_image::ImageSpec,
        retain_device: bool,
    ) -> Result<(), OpenFxHostError> {
        self.check_opencl_loan(spec, retain_device)?;
        if let Self::OpenCl { handles, admitted, .. } = self {
            // SAFETY: this caller has verified the original owner and invocation.
            *admitted = Some(unsafe { OpenClAttachment::admit_win32(*handles) }?);
        }
        Ok(())
    }

    pub(super) fn claim(
        self,
        bytes: usize,
        #[cfg(target_os = "macos")] transfer: Option<&source_transfer::Receiver>,
    ) -> Result<Option<std::fs::File>, OpenFxHostError> {
        match self {
            Self::Refused => Ok(None),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            Self::OpenCl { .. } => Err(invalid("OpenCL output loan cannot be mapped as raster")),
            #[cfg(target_os = "macos")]
            Self::MetalSurface { .. } => Err(invalid("surface grant cannot be used as a file")),
            #[cfg(target_os = "macos")]
            Self::Fileport { ticket } => {
                let transfer =
                    transfer.ok_or_else(|| invalid("unbound writable attachment descriptor"))?;
                let file = transfer.receive(ticket, source_transfer::Access::ReadWrite)?;
                if file.metadata().map_err(control_error)?.len() != extent(bytes)? as u64 {
                    return Err(invalid("output backing extent changed"));
                }
                Ok(Some(file))
            }
            #[cfg(not(target_os = "macos"))]
            Self::File { path } => {
                if !path.is_absolute() || path.as_os_str().as_encoded_bytes().len() > 4096 {
                    return Err(invalid("invalid writable backing path"));
                }
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(path)
                    .map_err(control_error)?;
                let metadata = file.metadata().map_err(control_error)?;
                if !metadata.is_file() || metadata.len() != bytes as u64 {
                    return Err(invalid("output backing size or type changed"));
                }
                Ok(Some(file))
            }
        }
    }
}

pub(super) fn extent(bytes: usize) -> Result<usize, OpenFxHostError> {
    #[cfg(target_os = "macos")]
    return anonymous_frame::physical_extent(bytes).map_err(control_error);
    #[cfg(not(target_os = "macos"))]
    Ok(bytes)
}

/// Logical mapping plus optional file-path and shared-owner storage.
pub(super) fn retained_charge(bytes: usize) -> Result<usize, OpenFxHostError> {
    let owner = std::mem::size_of::<WritableAttachment>() + 2 * std::mem::size_of::<usize>();
    let path = if cfg!(target_os = "macos") { 0 } else { 4096 };
    extent(bytes)?
        .checked_add(owner + path)
        .ok_or_else(|| invalid("writable attachment charge overflows"))
}

#[derive(Debug)]
pub(super) struct WritableAttachment {
    mapping: memmap2::MmapMut,
    #[cfg(not(target_os = "macos"))]
    file: tempfile::NamedTempFile,
    #[cfg(target_os = "macos")]
    file: fs::File,
}

impl WritableAttachment {
    pub(super) fn acquire(bytes: usize) -> Result<Self, OpenFxHostError> {
        #[cfg(not(target_os = "macos"))]
        let file = {
            let file = tempfile::NamedTempFile::new().map_err(control_error)?;
            if file.path().as_os_str().as_encoded_bytes().len() > 4096 {
                return Err(invalid("writable backing path is too long"));
            }
            file.as_file().set_len(bytes as u64).map_err(control_error)?;
            file
        };
        #[cfg(target_os = "macos")]
        let file = anonymous_frame::create(bytes).map_err(control_error)?;
        #[cfg(target_os = "macos")]
        let handle = &file;
        #[cfg(not(target_os = "macos"))]
        let handle = file.as_file();
        // SAFETY: fresh exclusively owned backing with a fixed logical range.
        // No identity is published yet. The parent forms no read slice while
        // the worker writes.
        let mapping = unsafe { memmap2::MmapOptions::new().len(bytes).map_mut(handle) }
            .map_err(control_error)?;
        Ok(Self { mapping, file })
    }

    pub(super) fn logical_bytes(&self) -> usize {
        self.mapping.len()
    }

    // The parent only reads after the matching terminal reply.
    pub(super) fn contents(&self) -> &[u8] {
        &self.mapping
    }

    #[cfg(test)]
    pub(super) fn contents_mut(&mut self) -> &mut [u8] {
        &mut self.mapping
    }

    pub(super) fn reply(
        &self,
        #[cfg(target_os = "macos")] transfer: &mut source_transfer::Sender,
    ) -> Result<TargetReply, OpenFxHostError> {
        #[cfg(target_os = "macos")]
        {
            let ticket = transfer.reserve()?;
            transfer.send(&self.file, ticket)?;
            Ok(TargetReply::Fileport { ticket })
        }
        #[cfg(not(target_os = "macos"))]
        Ok(TargetReply::File { path: self.file.path().to_owned() })
    }
}
