//! Cross-platform single-instance mutex/lock guard for daemon and settings windows.

pub struct InstanceGuard {
    #[cfg(target_os = "windows")]
    handle: isize,
    #[cfg(not(target_os = "windows"))]
    _file: std::fs::File,
}

#[cfg(target_os = "windows")]
mod imp {
    use super::InstanceGuard;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    const ERROR_ALREADY_EXISTS: u32 = 183;

    unsafe extern "system" {
        fn CreateMutexW(
            lp_mutex_attributes: *const core::ffi::c_void,
            b_initial_owner: i32,
            lp_name: *const u16,
        ) -> isize;
        fn GetLastError() -> u32;
        fn CloseHandle(h_object: isize) -> i32;
    }

    pub fn try_acquire(name: &str) -> Option<InstanceGuard> {
        let wide: Vec<u16> = OsStr::new(name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is NUL-terminated UTF-16; returned handle is closed on error or in `Drop`.
        unsafe {
            let h = CreateMutexW(core::ptr::null(), 0, wide.as_ptr());
            if h == 0 {
                return None;
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(h);
                return None;
            }
            Some(InstanceGuard { handle: h })
        }
    }

    impl Drop for InstanceGuard {
        fn drop(&mut self) {
            if self.handle != 0 {
                // SAFETY: `self.handle` was acquired by `CreateMutexW` and is closed once on drop.
                unsafe {
                    let _ = CloseHandle(self.handle);
                }
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use super::InstanceGuard;
    use std::{
        io::{Seek, SeekFrom, Write},
        os::unix::io::AsRawFd,
    };

    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;

    unsafe extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }

    pub(super) fn try_acquire_at(path: &std::path::Path) -> Option<InstanceGuard> {
        if let Some(parent) = path.parent() {
            mi_core::common::ensure_private_dir_sync(parent).ok()?;
        }
        if let Ok(meta) = std::fs::symlink_metadata(path)
            && meta.file_type().is_symlink()
        {
            return None;
        }
        use std::os::unix::fs::OpenOptionsExt;
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600);
        #[cfg(target_os = "macos")]
        {
            const O_NOFOLLOW: i32 = 0x0000_0100;
            const O_CLOEXEC: i32 = 0x0100_0000;
            opts.custom_flags(O_NOFOLLOW | O_CLOEXEC);
        }
        #[cfg(target_os = "linux")]
        {
            const O_NOFOLLOW: i32 = 0o400000;
            const O_CLOEXEC: i32 = 0o2000000;
            opts.custom_flags(O_NOFOLLOW | O_CLOEXEC);
        }
        let mut file = opts.open(path).ok()?;
        // SAFETY: `file.as_raw_fd()` is an open descriptor owned by `file` for the duration of the call.
        let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
        if rc != 0 {
            return None;
        }
        // Keep the lock file on disk across restarts to avoid unlink/recreate inode races;
        // the kernel automatically releases the flock when `file` closes or the process exits.
        let _ = file.set_len(0);
        let _ = file.seek(SeekFrom::Start(0));
        let _ = write!(file, "{}", std::process::id());
        let _ = file.flush();
        Some(InstanceGuard { _file: file })
    }

    pub fn try_acquire(name: &str) -> Option<InstanceGuard> {
        let dir = mi_core::paths::data_dir();
        let safe: String = name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let path = dir.join(format!("{safe}.lock"));
        try_acquire_at(&path)
    }

    #[cfg(test)]
    mod tests {
        use super::try_acquire_at;

        #[test]
        fn unix_flock_is_exclusive_and_ignores_stale_pid_file() {
            let dir = std::env::temp_dir().join(format!("mhc-flock-{}", uuid::Uuid::new_v4()));
            let lock = dir.join("test.lock");
            std::fs::create_dir_all(&dir).unwrap();
            // Simulate a stale PID file left behind after crash (even using our live PID).
            std::fs::write(&lock, format!("{}", std::process::id())).unwrap();
            let g1 = try_acquire_at(&lock);
            assert!(g1.is_some());
            assert!(try_acquire_at(&lock).is_none());
            drop(g1);
            assert!(try_acquire_at(&lock).is_some());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

pub fn acquire_daemon() -> Option<InstanceGuard> {
    imp::try_acquire("Local\\MiHyperConnectLite_DaemonMutex")
}

pub fn acquire_settings() -> Option<InstanceGuard> {
    imp::try_acquire("Local\\MiHyperConnectLite_SettingsMutex")
}

pub fn acquire_send() -> Option<InstanceGuard> {
    imp::try_acquire("Local\\MiHyperConnectLite_SendMutex")
}

pub fn acquire_update() -> Option<InstanceGuard> {
    imp::try_acquire("Local\\MiHyperConnectLite_UpdateMutex")
}
