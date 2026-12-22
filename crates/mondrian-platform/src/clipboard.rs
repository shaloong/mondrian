//! Serialize the editor's desktop and worker operations without blocking
//! input behind the OS clipboard. Reserve at dispatch, including the gap
//! before the worker starts, so an older write cannot overtake a newer one.
use super::{ClipboardError, ClipboardRead, ClipboardWrite};
use std::sync::atomic::{AtomicBool, Ordering};

static BUSY: AtomicBool = AtomicBool::new(false);

struct Reservation;

impl Reservation {
    fn acquire() -> Result<Self, ClipboardError> {
        BUSY.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map(|_| Self)
            .map_err(|_| ClipboardError::Unavailable)
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

pub(super) fn reader() -> Result<ClipboardRead, ClipboardError> {
    let reservation = Reservation::acquire()?;
    Ok(Box::new(move || {
        let _reservation = reservation;
        let mut clipboard = arboard::Clipboard::new().map_err(|_| ClipboardError::Unavailable)?;
        match clipboard.get_text() {
            Ok(text) => Ok(Some(text)),
            Err(arboard::Error::ContentNotAvailable) => Ok(None),
            Err(_) => Err(ClipboardError::ReadFailed),
        }
    }))
}

pub(super) fn writer() -> Result<ClipboardWrite, ClipboardError> {
    let reservation = Reservation::acquire()?;
    // Linux serves selection requests while a handle is alive. The calling
    // desktop thread retains the owner even after a short-lived worker exits.
    #[cfg(target_os = "linux")]
    let owner = {
        use std::sync::{Arc, Mutex};
        thread_local! {
            static OWNER: Arc<Mutex<Option<arboard::Clipboard>>> = Arc::default();
        }
        OWNER.with(Arc::clone)
    };
    Ok(Box::new(move |text| {
        let _reservation = reservation;
        let mut clipboard = arboard::Clipboard::new().map_err(|_| ClipboardError::Unavailable)?;
        clipboard.set_text(text).map_err(|_| ClipboardError::WriteFailed)?;
        #[cfg(target_os = "linux")]
        {
            // Keep the most recent backend alive, including a Wayland to
            // XWayland fallback after a display/session change.
            let previous =
                owner.lock().map_err(|_| ClipboardError::WriteFailed)?.replace(clipboard);
            drop(previous);
        }
        Ok(())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_operations_reserve_access_until_used_or_discarded() {
        let pending = writer().unwrap();
        assert!(matches!(reader(), Err(ClipboardError::Unavailable)));
        assert!(matches!(writer(), Err(ClipboardError::Unavailable)));
        std::thread::spawn(move || drop(pending)).join().unwrap();
        let pending = reader().unwrap();
        assert!(matches!(writer(), Err(ClipboardError::Unavailable)));
        drop(pending);
        drop(writer().unwrap());
    }
}
