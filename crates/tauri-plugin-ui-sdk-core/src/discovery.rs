//! Discovery files `<pid>.json` with `{app, pid, port, token, protocol}`.
//!
//! - Unix: `$XDG_RUNTIME_DIR/ui-sdk/` (or `/run/user/<uid>/ui-sdk/`, or `~/.cache/ui-sdk/`). Directory 0700 and
//!   file 0600 owned by the user; the reader rejects anything else.
//! - Windows: `%LOCALAPPDATA%\ui-sdk\`. Directory and file owned by the user with a protected DACL
//!   (no inheritance) only for them and SYSTEM; the reader rejects anything else.
//!
//! Publishing removes the files of processes that no longer exist.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

use serde::{Deserialize, Serialize};

pub const PROTOCOL: u32 = 2;

/// No `Debug` on purpose: it carries the token.
#[derive(Serialize, Deserialize, Clone)]
pub struct Entry {
    pub app: String,
    pub pid: u32,
    pub port: u16,
    pub token: String,
    pub protocol: u32,
}

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, msg)
}

/// `$XDG_RUNTIME_DIR`; if unset, `/run/user/<uid>` when it is ours (MCP clients often start
/// the server with a minimal environment, without `XDG_RUNTIME_DIR`, and the app and
/// `ui-sdk-mcp` have to reach the same place); failing that, `~/.cache`.
#[cfg(unix)]
fn base() -> io::Result<PathBuf> {
    if let Some(d) = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(d));
    }
    // SAFETY: getuid has no preconditions.
    let run = PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() }));
    if fs::symlink_metadata(&run).is_ok_and(|m| check(&run, &m, true, 0o700).is_ok()) {
        return Ok(run);
    }
    std::env::var_os("HOME")
        .filter(|d| !d.is_empty())
        .map(|h| PathBuf::from(h).join(".cache"))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "neither XDG_RUNTIME_DIR nor HOME is set",
            )
        })
}

#[cfg(windows)]
fn base() -> io::Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA is not set"))
}

/// Directory of the discovery files.
pub fn dir() -> io::Result<PathBuf> {
    Ok(base()?.join("ui-sdk"))
}

/// On Unix: owned by the user, not a symlink, of the expected type and with exactly `mode`.
#[cfg(unix)]
fn check(path: &Path, meta: &fs::Metadata, is_dir: bool, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let kind = if is_dir {
        meta.is_dir()
    } else {
        meta.is_file()
    };
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    if !kind || meta.uid() != uid || meta.mode() & 0o777 != mode {
        return Err(invalid(format!(
            "ui-sdk: {} is not a {} of this user with mode {mode:o}",
            path.display(),
            if is_dir { "directory" } else { "file" },
        )));
    }
    Ok(())
}

/// Creates the directory (0700 on Unix) or checks the existing one.
fn private_dir() -> io::Result<PathBuf> {
    let dir = dir()?;
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    let created =
        std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700).create(&dir);
    #[cfg(not(unix))]
    let created = fs::create_dir(&dir);
    match created {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    #[cfg(unix)]
    check(&dir, &fs::symlink_metadata(&dir)?, true, 0o700)?;
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{WRITE_DAC, WRITE_OWNER};
        // Also fixes a folder from an earlier version, which inherited the profile's ACL.
        let handle = win::open_dir(&dir, WRITE_DAC | WRITE_OWNER)?;
        if handle.metadata()?.is_dir() {
            win::secure(&handle)?;
        }
        win::check(&dir, &handle, true)?;
    }
    Ok(dir)
}

/// Removes the `<pid>.json` of processes that no longer exist and those the reader would reject
/// for owner or permissions (from earlier versions, for example), even if their pid is alive: they
/// are of no use. The folder belongs only to the user, so the pid in the name is the publisher's.
fn prune(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for path in entries.flatten().map(|e| e.path()) {
        let pid = path
            .file_name()
            .and_then(|n| n.to_str()?.strip_suffix(".json")?.parse::<u32>().ok());
        // Only a rejection by the check: a half-written file (empty JSON) does not count.
        let rejected =
            || open_checked(&path).is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied);
        if pid.is_some_and(|pid| !alive(pid) || rejected()) {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Writes `<pid>.json` (0600 on Unix, `create_new`: never follows a link or overwrites anything
/// except an old file with the same pid, which is removed first). Returns its path.
pub fn publish(entry: &Entry) -> io::Result<PathBuf> {
    let dir = private_dir()?;
    prune(&dir);
    let path = dir.join(format!("{}.json", entry.pid));
    #[cfg(unix)]
    let open = || {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(&path)
    };
    // On Windows it is born with its owner and its DACL: nobody else gets to open it.
    #[cfg(windows)]
    let open = || win::create_new(&path);
    let mut file = match open() {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            // From an earlier process with the same pid: removes the entry, not what it points to.
            fs::remove_file(&path)?;
            open()?
        }
        other => other?,
    };
    let written = serde_json::to_vec(entry)
        .map_err(io::Error::other)
        .and_then(|json| file.write_all(&json));
    if let Err(e) = written {
        let _ = fs::remove_file(&path);
        return Err(e);
    }
    Ok(path)
}

/// Opens without following links and checks the already open file (no race between check and
/// read).
fn open_checked(path: &Path) -> io::Result<(File, fs::Metadata)> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        libc::O_NOFOLLOW | libc::O_NONBLOCK,
    );
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(
        &mut options,
        windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
    );
    let file: File = options.open(path)?;
    let meta = file.metadata()?;
    #[cfg(unix)]
    check(path, &meta, false, 0o600)?;
    #[cfg(windows)]
    win::check(path, &file, false)?;
    Ok((file, meta))
}

fn read(path: &Path) -> io::Result<(Entry, SystemTime)> {
    let (file, meta) = open_checked(path)?;
    let mut json = Vec::new();
    file.take(64 * 1024).read_to_end(&mut json)?;
    let entry: Entry = serde_json::from_slice(&json)
        .map_err(|e| invalid(format!("ui-sdk: {}: {e}", path.display())))?;
    Ok((entry, meta.modified()?))
}

/// Is the process still alive? On Unix, `kill(pid, 0)`: a pid of another user (EPERM) means ours
/// died and the number was reused. On Windows, `OpenProcess` and its exit code; without
/// permission to open it (another user or our own elevated one) it is taken as alive: the file
/// of a live process is never removed, and connecting still requires the token.
fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // 0 is no process: `kill(0, 0)` would ask about our own process group.
        let Ok(pid @ 1..) = libc::pid_t::try_from(pid) else {
            return false;
        };
        // SAFETY: signal 0 only checks whether the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GetLastError, STILL_ACTIVE},
            System::Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        };
        // SAFETY: OpenProcess returns a handle of our own or null; it is closed before returning.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return GetLastError() == ERROR_ACCESS_DENIED;
            }
            let mut code = 0;
            let running = GetExitCodeProcess(handle, &mut code) != 0 && code == STILL_ACTIVE as u32;
            CloseHandle(handle);
            running
        }
    }
}

/// Apps published in `dir`, from newest to oldest. Silently discards those of dead processes,
/// those of another protocol and those not owned by the user or that give access to others.
pub fn list_in(dir: &Path) -> Vec<Entry> {
    #[cfg(unix)]
    if fs::symlink_metadata(dir)
        .and_then(|m| check(dir, &m, true, 0o700))
        .is_err()
    {
        return Vec::new();
    }
    #[cfg(windows)]
    if win::open_dir(dir, 0)
        .and_then(|d| win::check(dir, &d, true))
        .is_err()
    {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(Entry, SystemTime)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| read(&p).ok())
        .filter(|(e, _)| e.protocol == PROTOCOL && alive(e.pid))
        .collect();
    found.sort_by_key(|(_, modified)| std::cmp::Reverse(*modified));
    found.into_iter().map(|(e, _)| e).collect()
}

pub fn list() -> Vec<Entry> {
    dir().map(|d| list_in(&d)).unwrap_or_default()
}

/// Owner and DACL of the folder and the file on Windows: the equivalent of 0700/0600.
#[cfg(windows)]
mod win {
    use std::{
        fs::{File, OpenOptions},
        io,
        os::windows::{
            ffi::OsStrExt,
            fs::OpenOptionsExt,
            io::{AsRawHandle, FromRawHandle},
        },
        path::Path,
        ptr,
    };

    use windows_sys::Win32::{
        Foundation::{CloseHandle, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree},
        Security::{
            ACCESS_ALLOWED_ACE, ACL, Authorization, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
            GetSecurityDescriptorControl, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
            GetTokenInformation, IsWellKnownSid, OWNER_SECURITY_INFORMATION,
            PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED,
            SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser, WinLocalSystemSid,
        },
        Storage::FileSystem::{
            CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            READ_CONTROL,
        },
        System::{
            SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE},
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
    };

    /// The process's user. On the heap: `TOKEN_USER` points to its SID inside the same buffer.
    pub(super) struct User(Box<[usize; 64]>);

    impl User {
        pub(super) fn current() -> io::Result<Self> {
            let mut buf = Box::new([0usize; 64]);
            let mut token = ptr::null_mut();
            let mut len = 0;
            // SAFETY: the buffer is ours and of that size; the token handle is closed.
            unsafe {
                if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                    return Err(io::Error::last_os_error());
                }
                let ok = GetTokenInformation(
                    token,
                    TokenUser,
                    buf.as_mut_ptr().cast(),
                    size_of_val(&*buf) as u32,
                    &mut len,
                );
                let err = io::Error::last_os_error();
                CloseHandle(token);
                if ok == 0 {
                    return Err(err);
                }
            }
            Ok(Self(buf))
        }

        pub(super) fn sid(&self) -> PSID {
            // SAFETY: `current` filled the buffer with a TOKEN_USER.
            unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
        }

        /// `S-1-5-21-…`, for the SDDL.
        pub(super) fn sid_string(&self) -> io::Result<String> {
            let mut s = ptr::null_mut();
            // SAFETY: the SID is valid; the string is freed with LocalFree.
            unsafe {
                if Authorization::ConvertSidToStringSidW(self.sid(), &mut s) == 0 {
                    return Err(io::Error::last_os_error());
                }
                let out = String::from_utf16_lossy(std::slice::from_raw_parts(s, wcslen(s)));
                LocalFree(s.cast());
                Ok(out)
            }
        }
    }

    /// SAFETY: `s` ends in NUL.
    pub(super) unsafe fn wcslen(s: *const u16) -> usize {
        let mut n = 0;
        while unsafe { *s.add(n) } != 0 {
            n += 1;
        }
        n
    }

    /// Opens the folder without following links or junctions, with `READ_CONTROL | access`.
    pub(super) fn open_dir(path: &Path, access: u32) -> io::Result<File> {
        OpenOptions::new()
            .access_mode(READ_CONTROL | access)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }

    /// Security descriptor made from SDDL; freed when dropped.
    pub(super) struct Descriptor(pub(super) PSECURITY_DESCRIPTOR);

    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
            unsafe { LocalFree(self.0) };
        }
    }

    impl Descriptor {
        pub(super) fn from_sddl(sddl: &str) -> io::Result<Self> {
            let wide: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
            let mut sd = ptr::null_mut();
            // SAFETY: NUL-terminated string.
            let ok = unsafe {
                Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    wide.as_ptr(),
                    Authorization::SDDL_REVISION_1,
                    &mut sd,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(sd))
        }

        /// Owner = the user; protected DACL (no inheritance) with full control only for them and
        /// SYSTEM, inheritable by what is created inside.
        fn ours(user: &User) -> io::Result<Self> {
            let sid = user.sid_string()?;
            Self::from_sddl(&format!("O:{sid}D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)"))
        }

        pub(super) fn parts(&self) -> (PSID, *const ACL, bool) {
            // SAFETY: descriptor valid while `self` lives.
            unsafe { parts(self.0) }
        }
    }

    /// `(owner, DACL, protected DACL)`; the DACL is null if the descriptor has none or has a
    /// null one, and the owner, if it has none.
    ///
    /// SAFETY: `sd` is a valid descriptor.
    unsafe fn parts(sd: PSECURITY_DESCRIPTOR) -> (PSID, *const ACL, bool) {
        let (mut owner, mut defaulted) = (ptr::null_mut(), 0);
        let (mut present, mut dacl) = (0, ptr::null_mut());
        let (mut control, mut revision) = (0, 0);
        // SAFETY: if they fail, the pointers stay null and the DACL does not count as protected.
        unsafe {
            if GetSecurityDescriptorOwner(sd, &mut owner, &mut defaulted) == 0 {
                owner = ptr::null_mut();
            }
            if GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) == 0
                || present == 0
            {
                dacl = ptr::null_mut();
            }
            if GetSecurityDescriptorControl(sd, &mut control, &mut revision) == 0 {
                control = 0;
            }
        }
        (owner, dacl, control & SE_DACL_PROTECTED != 0)
    }

    /// Sets our own descriptor on what already exists (the folder). Needs `WRITE_DAC | WRITE_OWNER`.
    pub(super) fn secure(file: &File) -> io::Result<()> {
        let user = User::current()?;
        let sd = Descriptor::ours(&user)?;
        let (_, dacl, _) = sd.parts();
        // Without a DACL, SetSecurityInfo would leave access to everyone.
        if dacl.is_null() {
            return Err(io::Error::other(
                "ui-sdk: security descriptor without a DACL",
            ));
        }
        // SAFETY: our own handle; SID and DACL live as long as `user` and `sd`.
        let err = unsafe {
            Authorization::SetSecurityInfo(
                file.as_raw_handle(),
                Authorization::SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION
                    | DACL_SECURITY_INFORMATION
                    | PROTECTED_DACL_SECURITY_INFORMATION,
                user.sid(),
                ptr::null_mut(),
                dacl,
                ptr::null(),
            )
        };
        if err != 0 {
            return Err(io::Error::from_raw_os_error(err as i32));
        }
        Ok(())
    }

    /// Creates the file (fails if it already exists, even as a link) with our own descriptor from
    /// the first moment.
    pub(super) fn create_new(path: &Path) -> io::Result<File> {
        let user = User::current()?;
        let sd = Descriptor::ours(&user)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: 0,
        };
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: NUL-terminated path; `attributes` and `sd` live during the call.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: new handle, ours alone.
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    /// Of the expected type (not a link), owned by the user, and giving access to nobody but them
    /// and SYSTEM. Needs `READ_CONTROL`.
    pub(super) fn check(path: &Path, file: &File, is_dir: bool) -> io::Result<()> {
        let meta = file.metadata()?;
        let kind = if is_dir {
            meta.is_dir()
        } else {
            meta.is_file()
        };
        let user = User::current()?;
        let mut sd = ptr::null_mut();
        // SAFETY: handle opened with READ_CONTROL; the descriptor is freed with LocalFree.
        let ok = unsafe {
            let err = Authorization::GetSecurityInfo(
                file.as_raw_handle(),
                Authorization::SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut sd,
            );
            if err != 0 {
                return Err(io::Error::from_raw_os_error(err as i32));
            }
            let ok = kind && allowed(sd, &user);
            LocalFree(sd);
            ok
        };
        if !ok {
            return Err(super::invalid(format!(
                "ui-sdk: {} is not a {} that only this user can access",
                path.display(),
                if is_dir { "directory" } else { "file" },
            )));
        }
        Ok(())
    }

    /// Is it owned by the user, with a protected DACL and access only for them and SYSTEM?
    /// Without protection it is from an earlier version (which let the profile's ACL be
    /// inherited): its token may have been read.
    ///
    /// SAFETY: `sd` is a valid descriptor.
    pub(super) unsafe fn allowed(sd: PSECURITY_DESCRIPTOR, user: &User) -> bool {
        let (owner, dacl, protected) = unsafe { parts(sd) };
        // A null DACL gives access to everyone.
        if !protected
            || owner.is_null()
            || dacl.is_null()
            || unsafe { EqualSid(owner, user.sid()) } == 0
        {
            return false;
        }
        (0..u32::from(unsafe { (*dacl).AceCount })).all(|i| {
            let mut ace = ptr::null_mut();
            if unsafe { GetAce(dacl, i, &mut ace) } == 0 {
                return false;
            }
            let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
            match u32::from(unsafe { (*ace).Header.AceType }) {
                ACCESS_DENIED_ACE_TYPE => true,
                ACCESS_ALLOWED_ACE_TYPE => {
                    let sid: PSID = unsafe { (&raw const (*ace).SidStart) }.cast_mut().cast();
                    unsafe {
                        EqualSid(sid, user.sid()) != 0
                            || IsWellKnownSid(sid, WinLocalSystemSid) != 0
                    }
                }
                // Any other type (object, conditional…) is not understood: rejected.
                _ => false,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> Entry {
        Entry {
            app: "test".into(),
            pid: std::process::id(),
            port: 1,
            token: "t".into(),
            protocol: PROTOCOL,
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_created_0600_and_the_client_rejects_one_with_other_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let base = std::env::temp_dir().join(format!("ui-sdk-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir(&base).unwrap();
        // SAFETY: it is the only test that touches the environment in this binary.
        unsafe { std::env::set_var("XDG_RUNTIME_DIR", &base) };

        let entry = entry();
        let path = publish(&entry).unwrap();
        let dir = dir().unwrap();
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&path), 0o600);
        let found = list_in(&dir);
        assert_eq!(found.iter().map(|e| e.pid).collect::<Vec<_>>(), [entry.pid]);

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(list_in(&dir).is_empty(), "a 0644 file is not accepted");

        fs::remove_dir_all(&base).unwrap();
    }

    /// The folder and the file have a protected DACL with only the user and SYSTEM (read with
    /// `GetNamedSecurityInfoW`, not with the code that checks it), and the client rejects a
    /// folder or a file that gives access to another SID, and a file with a null DACL.
    #[cfg(windows)]
    #[test]
    fn on_windows_only_the_user_and_system_have_access_and_the_client_rejects_another_acl() {
        use std::{collections::BTreeSet, os::windows::ffi::OsStrExt, ptr};
        use windows_sys::Win32::{
            Foundation::LocalFree,
            Security::{
                Authorization::*, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
            },
        };
        let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() };
        let sddl = |p: &Path| -> String {
            let (mut dacl, mut sd, mut s) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            // SAFETY: NUL-terminated path; what Windows returns is freed with LocalFree.
            unsafe {
                let path = wide(p);
                assert_eq!(
                    GetNamedSecurityInfoW(
                        path.as_ptr(),
                        SE_FILE_OBJECT,
                        DACL_SECURITY_INFORMATION,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        &mut dacl,
                        ptr::null_mut(),
                        &mut sd,
                    ),
                    0
                );
                assert_ne!(
                    ConvertSecurityDescriptorToStringSecurityDescriptorW(
                        sd,
                        SDDL_REVISION_1,
                        DACL_SECURITY_INFORMATION,
                        &mut s,
                        ptr::null_mut(),
                    ),
                    0
                );
                let out = String::from_utf16_lossy(std::slice::from_raw_parts(s, win::wcslen(s)));
                LocalFree(s.cast());
                LocalFree(sd);
                out
            }
        };
        // Changes the DACL of `p`; with `D:NO_ACCESS_CONTROL` it becomes null (access for all).
        let set_dacl = |p: &Path, sddl: &str| {
            let sd = win::Descriptor::from_sddl(sddl).unwrap();
            let (_, dacl, _) = sd.parts();
            // SAFETY: NUL-terminated path; the DACL lives as long as `sd`.
            let err = unsafe {
                SetNamedSecurityInfoW(
                    wide(p).as_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    dacl,
                    ptr::null(),
                )
            };
            assert_eq!(err, 0, "{sddl}");
        };
        let base = std::env::temp_dir().join(format!("ui-sdk-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir(&base).unwrap();
        // SAFETY: it is the only test that touches the environment in this binary.
        unsafe { std::env::set_var("LOCALAPPDATA", &base) };

        let path = publish(&entry()).unwrap();
        let dir = dir().unwrap();
        let user = win::User::current().unwrap().sid_string().unwrap();
        for p in [&dir, &path] {
            let sddl = sddl(p);
            assert!(sddl.starts_with("D:P"), "{sddl}: inherits permissions");
            let who: BTreeSet<&str> = sddl
                .split('(')
                .skip(1)
                .map(|ace| ace.trim_end_matches(')').rsplit(';').next().unwrap())
                .collect();
            assert_eq!(who, BTreeSet::from([user.as_str(), "SY"]), "{sddl}");
        }
        assert_eq!(list_in(&dir).len(), 1);

        let other_sid = format!("D:P(A;OICI;FA;;;{user})(A;OICI;FR;;;BU)");
        set_dacl(&dir, &other_sid);
        assert!(
            list_in(&dir).is_empty(),
            "a folder that gives access to Users is not accepted"
        );
        private_dir().unwrap();
        assert_eq!(list_in(&dir).len(), 1, "on startup the folder is fixed");

        set_dacl(&path, "D:NO_ACCESS_CONTROL");
        assert!(
            list_in(&dir).is_empty(),
            "a file with a null DACL is not accepted"
        );
        set_dacl(&path, &other_sid);
        assert!(
            list_in(&dir).is_empty(),
            "a file that gives access to Users is not accepted"
        );

        fs::remove_dir_all(&base).unwrap();
    }

    /// The reader requires the owner, the protection and the DACL at once: a foreign owner cannot
    /// be created without privileges, so it is tested with in-memory descriptors.
    #[cfg(windows)]
    #[test]
    fn on_windows_the_reader_rejects_unprotected_foreign_owner_other_sid_and_null_dacl() {
        let me = win::User::current().unwrap();
        let u = me.sid_string().unwrap();
        for (sddl, expected) in [
            (format!("O:{u}D:P(A;;FA;;;{u})(A;;FA;;;SY)"), true),
            (format!("O:{u}D:(A;;FA;;;{u})(A;;FA;;;SY)"), false),
            (format!("O:SYD:P(A;;FA;;;{u})"), false),
            (format!("O:{u}D:P(A;;FA;;;{u})(A;;FR;;;BU)"), false),
            (format!("O:{u}D:NO_ACCESS_CONTROL"), false),
        ] {
            let sd = win::Descriptor::from_sddl(&sddl).unwrap();
            // SAFETY: valid descriptor that lives in `sd`.
            assert_eq!(unsafe { win::allowed(sd.0, &me) }, expected, "{sddl}");
        }
    }

    /// A process that lasts as long as asked.
    fn process(seconds: u32) -> std::process::Child {
        #[cfg(unix)]
        let mut command = std::process::Command::new("sleep");
        #[cfg(unix)]
        command.arg(seconds.to_string());
        #[cfg(windows)]
        let mut command = std::process::Command::new("ping");
        #[cfg(windows)]
        command.args(["-n", &(seconds + 1).to_string(), "127.0.0.1"]);
        command.stdout(std::process::Stdio::null()).spawn().unwrap()
    }

    #[test]
    fn prune_removes_dead_and_rejected_files_but_not_good_ones_of_live_processes() {
        let dir = std::env::temp_dir().join(format!("ui-sdk-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        let file = |pid: u32| dir.join(format!("{pid}.json"));
        // As `publish` writes it: 0600 on Unix; our own owner and DACL on Windows.
        let good = |pid: u32| {
            #[cfg(unix)]
            let mut f = {
                use std::os::unix::fs::OpenOptionsExt;
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(file(pid))
                    .unwrap()
            };
            #[cfg(windows)]
            let mut f = win::create_new(&file(pid)).unwrap();
            f.write_all(b"{}").unwrap();
        };
        let mut dead = process(0);
        dead.wait().unwrap();
        let (mut live, mut live_bad) = (process(60), process(60));
        good(dead.id());
        good(live.id());
        // pid 0 is no process (`kill(0, 0)` would ask about our own group).
        good(0);
        // Permissions the reader rejects: 0644 on Unix (set explicitly, not umask-dependent);
        // inherited ACL on Windows.
        fs::write(file(live_bad.id()), "{}").unwrap();
        #[cfg(unix)]
        fs::set_permissions(
            file(live_bad.id()),
            std::os::unix::fs::PermissionsExt::from_mode(0o644),
        )
        .unwrap();

        prune(&dir);
        let left = [dead.id(), live.id(), live_bad.id(), 0].map(|pid| file(pid).exists());
        for child in [&mut live, &mut live_bad] {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        fs::remove_dir_all(&dir).unwrap();
        assert!(!left[0], "the one of a dead process is removed");
        assert!(left[1], "the good one of a live process is left alone");
        assert!(
            !left[2],
            "the one the reader rejects is removed even if its process is alive"
        );
        assert!(!left[3], "the one of pid 0 is removed");
    }

    /// Exhaustively checks all 512 Unix permission modes (000..=777): only 0600 files inside a
    /// 0700 directory are accepted by `list_in`, and every non-0600 file is removed by `prune`.
    #[cfg(unix)]
    #[test]
    fn unix_rejects_every_non_0600_file_mode_and_non_0700_dir_mode() {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
        let dir = std::env::temp_dir().join(format!("ui-sdk-acl-all-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let entry = entry();
        let payload = serde_json::to_vec(&entry).unwrap();
        let path = dir.join(format!("{}.json", entry.pid));
        let write_entry = || {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .unwrap();
            f.write_all(&payload).unwrap();
        };

        write_entry();
        for dir_mode in 0u32..=0o777 {
            fs::set_permissions(&dir, fs::Permissions::from_mode(dir_mode)).unwrap();
            let got = list_in(&dir);
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(
                got.len(),
                usize::from(dir_mode == 0o700),
                "dir_mode={dir_mode:o}"
            );
        }

        for file_mode in 0u32..=0o777 {
            if !path.exists() {
                write_entry();
            }
            fs::set_permissions(&path, fs::Permissions::from_mode(file_mode)).unwrap();
            let got = list_in(&dir);
            assert_eq!(
                got.len(),
                usize::from(file_mode == 0o600),
                "file_mode={file_mode:o}"
            );
            prune(&dir);
            assert_eq!(
                path.exists(),
                file_mode == 0o600,
                "prune file_mode={file_mode:o}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    /// A FIFO with mode 0600 never hangs `list_in` or `prune` (`O_NONBLOCK`), and a symlink to a
    /// valid 0600 file is never followed (`O_NOFOLLOW`).
    #[cfg(unix)]
    #[test]
    fn unix_fifo_and_symlink_do_not_hang_or_follow() {
        use std::{
            ffi::CString,
            os::unix::{
                ffi::OsStrExt,
                fs::{DirBuilderExt, OpenOptionsExt},
            },
            sync::mpsc,
            time::Duration,
        };
        let base = std::env::temp_dir().join(format!("ui-sdk-fifo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir(&base).unwrap();
        let dir = base.join("ui-sdk");
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();

        let entry = entry();
        let outside = base.join("outside.json");
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&outside)
            .unwrap();
        f.write_all(&serde_json::to_vec(&entry).unwrap()).unwrap();
        drop(f);

        // Symlink to a valid 0600 file with a live pid.
        let link = dir.join(format!("{}.json", entry.pid));
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        // FIFO with mode 0600 and a live child pid.
        let mut live = process(60);
        let fifo = dir.join(format!("{}.json", live.id()));
        let c_fifo = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: valid NUL-terminated path and mode 0600.
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);

        let (tx, rx) = mpsc::channel();
        let dir_for_thread = dir.clone();
        std::thread::spawn(move || {
            let found = list_in(&dir_for_thread);
            prune(&dir_for_thread);
            let _ = tx.send(found.len());
        });
        let result = rx.recv_timeout(Duration::from_secs(2));
        let fifo_left = fifo.exists();
        live.kill().unwrap();
        live.wait().unwrap();
        let _ = fs::remove_dir_all(&base);

        assert_eq!(
            result.expect("list_in/prune hung on FIFO"),
            0,
            "neither FIFO nor symlink may be accepted"
        );
        assert!(!fifo_left, "prune must remove a 0600 FIFO");
    }
}
