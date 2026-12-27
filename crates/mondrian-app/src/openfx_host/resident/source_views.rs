//! The publisher can lend the first or last live raster again with a new
//! descriptor. Match the kernel backing, never a time, path or handle number.
//! Weak references leave ownership and retirement entirely with the original
//! images. The index lives under the invocation's existing callback lock.

use memmap2::Mmap;
use std::{
    fs::{File, Metadata},
    sync::{Arc, Weak},
};

#[derive(Default)]
pub(super) struct LiveViews {
    first: Option<View>,
    last: Option<View>,
}

struct View {
    mapping: Weak<Mmap>,
    #[cfg(windows)]
    file: File,
    #[cfg(unix)]
    identity: (u64, u64),
}

impl View {
    fn matches(&self, _file: &File, _metadata: &Metadata) -> bool {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Foundation::CompareObjectHandles;
            // SAFETY: both handles are borrowed from live files. The publisher
            // duplicates the same file object for every alias of a loan.
            unsafe { CompareObjectHandles(self.file.as_raw_handle(), _file.as_raw_handle()) != 0 }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            self.identity == (_metadata.dev(), _metadata.ino())
        }
    }
}

impl LiveViews {
    pub(super) fn find(&self, file: &File, metadata: &Metadata) -> Option<Arc<Mmap>> {
        [&self.last, &self.first].into_iter().flatten().find_map(|view| {
            let mapping = view.mapping.upgrade()?;
            (mapping.len() as u64 == metadata.len() && view.matches(file, metadata))
                .then_some(mapping)
        })
    }

    pub(super) fn remember(&mut self, _file: &File, _metadata: &Metadata, mapping: &Arc<Mmap>) {
        #[cfg(windows)]
        let Ok(file) = _file.try_clone() else {
            return;
        };
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let view = View {
            mapping: Arc::downgrade(mapping),
            #[cfg(windows)]
            file,
            #[cfg(unix)]
            identity: (_metadata.dev(), _metadata.ino()),
        };
        if self.first.is_none() {
            self.first = Some(view);
        } else {
            self.last = Some(view);
        }
    }
}
