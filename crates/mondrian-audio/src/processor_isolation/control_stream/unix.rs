//! Local audio control connections for the original parent and launched child.

use std::fs::Permissions;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::{
    fs::PermissionsExt,
    net::{UnixListener, UnixStream},
};

pub(super) const ENDPOINT_PREFIX: &str = "unix:";

pub(in crate::processor_isolation) struct LocalListener {
    listener: UnixListener,
    endpoint: String,
    _directory: tempfile::TempDir,
}

impl LocalListener {
    pub(in crate::processor_isolation) fn bind() -> io::Result<Self> {
        // The socket needs a short path even when the project's temporary
        // directory exceeds sockaddr_un. No PCM resides in this directory.
        let directory = tempfile::Builder::new()
            .prefix("mondrian-audio-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let path = directory.path().join("c");
        let name = path.to_str().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "audio control socket path is not UTF-8",
            )
        })?;
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            endpoint: format!("{ENDPOINT_PREFIX}{name}"),
            _directory: directory,
        })
    }

    pub(in crate::processor_isolation) fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub(in crate::processor_isolation) fn try_accept(
        &self,
        child_pid: u32,
    ) -> io::Result<Option<UnixStream>> {
        let (peer, _) = self.listener.accept()?;
        if peer_pid(&peer)? != child_pid {
            return Ok(None);
        }
        peer.set_nonblocking(false)?;
        Ok(Some(peer))
    }
}

pub(super) fn connect_to_parent(path: &str) -> io::Result<UnixStream> {
    let stream = UnixStream::connect(path)?;
    // SAFETY: getppid queries this process without borrowing any memory.
    let parent_pid = u32::try_from(unsafe { libc::getppid() }).unwrap_or(0);
    if parent_pid <= 1 || peer_pid(&stream)? != parent_pid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "audio control peer is not the parent",
        ));
    }
    Ok(stream)
}

fn peer_pid(stream: &UnixStream) -> io::Result<u32> {
    #[cfg(target_os = "linux")]
    let (level, option, mut credentials) = (
        libc::SOL_SOCKET,
        libc::SO_PEERCRED,
        libc::ucred { pid: 0, uid: 0, gid: 0 },
    );
    #[cfg(target_os = "macos")]
    let (level, option, mut credentials) = (libc::SOL_LOCAL, libc::LOCAL_PEERPID, 0 as libc::pid_t);

    let expected = std::mem::size_of_val(&credentials) as libc::socklen_t;
    let mut size = expected;
    // SAFETY: the connected stream keeps the fd open. Each platform option
    // receives its exact writable credential type and size for this call.
    let status = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            level,
            option,
            std::ptr::from_mut(&mut credentials).cast(),
            &mut size,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    #[cfg(target_os = "linux")]
    let pid = credentials.pid;
    #[cfg(target_os = "macos")]
    let pid = credentials;
    if size != expected || pid <= 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid audio control peer identity",
        ));
    }
    Ok(pid as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_expected_process_can_open_the_local_audio_channel() -> io::Result<()> {
        let listener = LocalListener::bind()?;
        let path = listener.endpoint().strip_prefix(ENDPOINT_PREFIX).unwrap().to_owned();
        let pid = std::process::id();
        let _wrong = UnixStream::connect(&path)?;
        assert!(listener.try_accept(0)?.is_none());
        let peer = UnixStream::connect(&path)?;
        let accepted = listener.try_accept(pid)?.unwrap();
        assert_eq!(peer_pid(&accepted)?, pid);
        assert_eq!(peer_pid(&peer)?, pid);
        drop(listener);
        assert!(!std::path::Path::new(&path).exists());
        Ok(())
    }
}
