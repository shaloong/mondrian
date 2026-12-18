use super::{invalid, OpenFxHostError, Path};
use crate::openfx_adapter::{BinaryContentRead, BinaryReference, VerifiedBinaryContent};
use std::path::PathBuf;

#[cfg(target_os = "linux")]
pub(super) mod linux;
#[cfg(windows)]
mod windows;

/// The startup reader keeps its exact file and digest cursor across cancellation.
pub(super) enum StartupBinaryVerification {
    Unstarted,
    Reading {
        reader: BinaryContentRead,
        #[cfg(windows)]
        held_revision: Option<windows::LocalRevision>,
        #[cfg(target_os = "linux")]
        parent_lease: Option<linux::ParentLease>,
    },
    Verified(ResidentBinary),
}

impl StartupBinaryVerification {
    #[cfg(target_os = "linux")]
    pub(super) fn start_monitor() {
        linux::ParentLease::initialize();
    }

    pub(super) fn advance(
        &mut self,
        path: &Path,
        expected: VerifiedBinaryContent,
        checkpoint: &mut impl FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<(), OpenFxHostError> {
        if matches!(self, Self::Unstarted) {
            checkpoint()?;
            *self = Self::start(path, expected)?;
        }
        let Self::Reading {
            reader,
            #[cfg(target_os = "linux")]
            parent_lease,
            ..
        } = self
        else {
            return Ok(());
        };
        if reader.complete(checkpoint)? != expected {
            return Err(invalid("selected OpenFX binary changed since discovery"));
        }
        let verified_len = reader.bytes_read();
        #[cfg(target_os = "linux")]
        if let Some(lease) = parent_lease.as_ref() {
            if !lease.matches(path)? {
                return Err(invalid(
                    "selected OpenFX binary lease was lost during verification",
                ));
            }
            checkpoint()?;
        }
        #[cfg(target_os = "linux")]
        let lease = parent_lease.take().map(linux::ReadProof::Parent);
        // Only the reader whose full digest matched can supply an owned file.
        #[cfg(windows)]
        let held = match std::mem::replace(self, Self::Unstarted) {
            Self::Reading { reader, held_revision: Some(revision) } => {
                windows::HeldBinary::bind(reader.into_file(), revision)
            }
            _ => None,
        };
        *self = Self::Verified(ResidentBinary {
            path: path.to_owned(),
            expected,
            verified_len,
            #[cfg(windows)]
            held,
            #[cfg(target_os = "linux")]
            lease,
        });
        Ok(())
    }

    fn start(path: &Path, expected: VerifiedBinaryContent) -> Result<Self, OpenFxHostError> {
        #[cfg(target_os = "linux")]
        {
            let file = crate::openfx_adapter::open_binary(path)?;
            let parent_lease = linux::ParentLease::try_acquire(&file);
            Ok(Self::Reading {
                reader: BinaryContentRead::from_file(file, expected)?,
                parent_lease,
            })
        }
        #[cfg(windows)]
        if let Some((file, revision)) = windows::open_for_verification(path) {
            return Ok(Self::Reading {
                reader: BinaryContentRead::from_file(file, expected)?,
                held_revision: Some(revision),
            });
        }
        #[cfg(not(target_os = "linux"))]
        Ok(Self::Reading {
            reader: BinaryContentRead::start(path, expected)?,
            #[cfg(windows)]
            held_revision: None,
        })
    }

    pub(super) fn into_verified(self) -> ResidentBinary {
        match self {
            Self::Verified(binary) => binary,
            _ => unreachable!("Ready requires the completed binary check"),
        }
    }
}

#[derive(Debug)]
pub(super) struct ResidentBinary {
    path: PathBuf,
    expected: VerifiedBinaryContent,
    verified_len: u64,
    #[cfg(windows)]
    held: Option<windows::HeldBinary>,
    #[cfg(target_os = "linux")]
    lease: Option<linux::ReadProof>,
}

impl ResidentBinary {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(test)]
    pub(super) fn without_held_proof(path: PathBuf, expected: VerifiedBinaryContent) -> Self {
        Self {
            path,
            expected,
            verified_len: 0,
            #[cfg(windows)]
            held: None,
            #[cfg(target_os = "linux")]
            lease: None,
        }
    }

    fn has_native_proof(&self) -> bool {
        #[cfg(windows)]
        if self.held.is_some() {
            return true;
        }
        #[cfg(target_os = "linux")]
        if self.lease.is_some() {
            return true;
        }
        false
    }

    pub(super) fn offer_reference(
        &self,
        resources: &mut mondrian_effects::EffectProcessorResources<'_>,
    ) {
        if !self.has_native_proof()
            && self.verified_len != 0
            && let Ok(len) = usize::try_from(self.verified_len)
        {
            resources.offer_shared_backing(len, || BinaryReference::new(self.expected, len));
        }
    }

    pub(super) fn matches_parent(
        &self,
        reference: Option<&BinaryReference>,
        checkpoint: &mut impl FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<bool, OpenFxHostError> {
        if let Some(reference) = reference
            && !self.has_native_proof()
        {
            return reference.matches(self.expected, &self.path, checkpoint);
        }
        self.matches(checkpoint)
    }

    pub(super) fn matches(
        &self,
        checkpoint: &mut impl FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<bool, OpenFxHostError> {
        #[cfg(target_os = "linux")]
        if let Some(lease) = &self.lease {
            checkpoint()?;
            let matches = lease.matches(&self.path)?;
            checkpoint()?;
            return Ok(matches);
        }
        #[cfg(windows)]
        if let Some(held) = &self.held {
            checkpoint()?;
            if held.matches_path(&self.path) {
                checkpoint()?;
                return Ok(true);
            }
        }
        // A failed observation cannot authorize reuse. This also covers file
        // rebinding, an unsupported volume, and other operating systems.
        self.expected.matches_with_checkpoint(&self.path, checkpoint)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::{fs, fs::OpenOptions, io::Write};

    fn digest(bytes: &[u8]) -> VerifiedBinaryContent {
        VerifiedBinaryContent::Blake3(*blake3::hash(bytes).as_bytes())
    }

    #[test]
    fn startup_binds_only_the_exact_hashed_local_file() {
        let directory = tempfile::tempdir().unwrap();
        let selected = directory.path().join("selected.ofx");
        let copy = directory.path().join("copy.ofx");
        let bytes = b"selected native file";
        fs::write(&selected, bytes).unwrap();
        fs::write(&copy, bytes).unwrap();
        let mut startup = StartupBinaryVerification::Unstarted;
        assert!(startup.advance(&selected, digest(b"wrong digest"), &mut || Ok(())).is_err());
        assert!(matches!(startup, StartupBinaryVerification::Reading { .. }));
        drop(startup);

        let mut startup = StartupBinaryVerification::Unstarted;
        startup.advance(&selected, digest(bytes), &mut || Ok(())).unwrap();
        let proof = startup.into_verified();
        let held = proof.held.as_ref().expect("fixed local NTFS/ReFS qualification volume");
        assert!(held.matches_path(&selected));
        assert!(!held.matches_path(&copy));
        assert!(proof.matches(&mut || Ok(())).unwrap());
        assert!(matches!(
            proof.matches(&mut || Err(OpenFxHostError::Canceled)),
            Err(OpenFxHostError::Canceled)
        ));
        assert_eq!(
            OpenOptions::new().write(true).open(&selected).unwrap_err().raw_os_error(),
            Some(32) // ERROR_SHARING_VIOLATION
        );
        drop(proof);
        OpenOptions::new().write(true).open(&selected).unwrap();
    }

    #[test]
    fn existing_writer_keeps_full_proof_and_detects_changed_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("selected.ofx");
        let before = b"one";
        let after = b"two";
        fs::write(&path, before).unwrap();
        let mut writer = OpenOptions::new().write(true).open(&path).unwrap();
        let mut startup = StartupBinaryVerification::Unstarted;
        startup.advance(&path, digest(before), &mut || Ok(())).unwrap();
        let proof = startup.into_verified();
        assert!(proof.held.is_none());
        assert!(proof.matches(&mut || Ok(())).unwrap());
        writer.write_all(after).unwrap();
        writer.flush().unwrap();
        assert!(!proof.matches(&mut || Ok(())).unwrap());
    }
}
