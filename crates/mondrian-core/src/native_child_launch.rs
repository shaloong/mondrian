//! Coordinate the process-wide Windows handle table during child creation.
//! Owners still configure, start and supervise their own children. Never
//! include a handshake, pipe I/O or a child wait in this critical section.

#[cfg(windows)]
static INHERITANCE: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// An ordinary launch may inherit *all* handles marked inheritable by the
/// parent. It must not overlap a private launch exposing its pipe ends.
/// Other ordinary launches still use the standard library's serialization.
pub fn ordinary<T>(spawn: impl FnOnce() -> T) -> T {
    #[cfg(windows)]
    let _guard = INHERITANCE.read().unwrap_or_else(std::sync::PoisonError::into_inner);
    spawn()
}

/// Acquire before exposing the first private handle. Close every exposed
/// handle before releasing this guard, including on error and unwind.
#[cfg(windows)]
pub fn private_handles() -> std::sync::RwLockWriteGuard<'static, ()> {
    INHERITANCE.write().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(all(windows, test))]
#[test]
fn ordinary_launch_and_exposed_private_handles_are_mutually_exclusive() {
    use std::sync::TryLockError;
    ordinary(|| {
        std::thread::spawn(|| {
            assert!(matches!(
                INHERITANCE.try_write(),
                Err(TryLockError::WouldBlock)
            ));
        })
        .join()
        .unwrap();
    });
    let _private = private_handles();
    std::thread::spawn(|| {
        assert!(matches!(
            INHERITANCE.try_read(),
            Err(TryLockError::WouldBlock)
        ));
    })
    .join()
    .unwrap();
}
