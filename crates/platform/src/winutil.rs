//! Small Win32 helpers shared by the Windows parts of NewHelp.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;

use windows_sys::Win32::Foundation::{
    LocalFree, ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, FILETIME, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyExW, RegEnumValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_WOW64_64KEY, REG_DWORD, REG_EXPAND_SZ,
    REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows_sys::Win32::System::SystemInformation::{GetSystemDirectoryW, GetSystemWindowsDirectoryW};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};

/// `s` as UTF-16 with a terminating NUL; a NUL inside is an error.
pub fn wide(s: impl AsRef<OsStr>) -> io::Result<Vec<u16>> {
    let mut w: Vec<u16> = s.as_ref().encode_wide().collect();
    if w.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "text contains a NUL character"));
    }
    w.push(0);
    Ok(w)
}

/// Turns the result of a call that returns BOOL into a Result.
pub fn check(ok: windows_sys::core::BOOL) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Runs `f`, which uses COM, on a thread of its own: COM is set up per thread,
/// and the caller's may already have it set up differently.
pub fn with_com<T: Send>(f: impl FnOnce() -> anyhow::Result<T> + Send) -> anyhow::Result<T> {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    std::thread::scope(|s| {
        let done = s.spawn(|| {
            // SAFETY: nothing on this thread has set COM up before.
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok()?;
            let result = f(); // its objects are released by now
                              // SAFETY: undoes the call above.
            unsafe { CoUninitialize() };
            result
        });
        done.join().unwrap_or_else(|_| Err(anyhow::anyhow!("panicked")))
    })
}

/// When the process `pid` was started, in Windows' own count; with its ID that
/// names a process for good. `None` if there is none or it has ended.
pub fn process_started(pid: u32) -> io::Result<Option<u64>> {
    // SAFETY: takes any process ID.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid) };
    if h.is_null() {
        let e = io::Error::last_os_error();
        return if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) { Ok(None) } else { Err(e) };
    }
    // SAFETY: a new handle nobody else owns.
    let h = unsafe { OwnedHandle::from_raw_handle(h) };
    let mut times = [FILETIME::default(); 4];
    let [start, exit, kernel, user] = &mut times;
    // SAFETY: h is open and the four times are valid places.
    check(unsafe { GetProcessTimes(h.as_raw_handle(), start, exit, kernel, user) })?;
    // SAFETY: h is open. An ended process stays as long as someone has a handle.
    if unsafe { WaitForSingleObject(h.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
        return Ok(None);
    }
    Ok(Some(u64::from(start.dwHighDateTime) << 32 | u64::from(start.dwLowDateTime)))
}

/// The string `p` points at, up to its NUL.
///
/// # Safety
/// `p` must point at a NUL-terminated UTF-16 string.
pub unsafe fn from_wide_ptr(p: *const u16) -> OsString {
    let mut n = 0;
    while *p.add(n) != 0 {
        n += 1;
    }
    OsString::from_wide(std::slice::from_raw_parts(p, n))
}

fn directory(get: unsafe extern "system" fn(*mut u16, u32) -> u32) -> io::Result<PathBuf> {
    let mut buf = [0u16; 512];
    // SAFETY: buf has the length given.
    let n = unsafe { get(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    match n {
        0 => Err(io::Error::last_os_error()),
        n if n >= buf.len() => Err(io::Error::other("folder name too long")),
        n => Ok(OsString::from_wide(&buf[..n]).into()),
    }
}

/// The System32 folder, not taken from the environment.
pub fn system_directory() -> io::Result<PathBuf> {
    directory(GetSystemDirectoryW)
}

/// The volume Windows is on ("C:"), not taken from the environment.
pub fn system_volume() -> String {
    let win = directory(GetSystemWindowsDirectoryW).unwrap_or_default();
    match win.to_string_lossy().get(..2) {
        Some(v) if v.as_bytes()[1] == b':' => v.to_string(),
        _ => "C:".to_string(),
    }
}

/// A security descriptor made from its SDDL text.
pub struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

// SAFETY: the descriptor is a block of memory that is never changed.
unsafe impl Send for SecurityDescriptor {}
// SAFETY: as above.
unsafe impl Sync for SecurityDescriptor {}

impl SecurityDescriptor {
    pub fn parse(sddl: &str) -> io::Result<SecurityDescriptor> {
        let text = wide(sddl)?;
        let mut sd = std::ptr::null_mut();
        // SAFETY: text is NUL-terminated, sd a valid place for the result.
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            )
        })?;
        Ok(SecurityDescriptor(sd))
    }

    /// Valid as long as `self` is.
    pub fn as_ptr(&self) -> PSECURITY_DESCRIPTOR {
        self.0
    }

    /// Attributes that give a new object this descriptor, not inheritable.
    /// They point at `self`.
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by the conversion with LocalAlloc and freed once.
        unsafe { LocalFree(self.0) };
    }
}

/// `sid` as text ("S-1-5-18").
///
/// # Safety
/// `sid` must point at a valid SID.
pub unsafe fn sid_to_string(sid: PSID) -> io::Result<String> {
    let mut p = std::ptr::null_mut();
    check(ConvertSidToStringSidW(sid, &mut p))?;
    let s = from_wide_ptr(p).to_string_lossy().into_owned();
    LocalFree(p.cast());
    Ok(s)
}

/// The text values of the key `path` in HKEY_LOCAL_MACHINE (64-bit view).
pub fn registry_strings(path: &str) -> io::Result<Vec<String>> {
    let key = RegKey::open(Root::LocalMachine, path, KEY_QUERY_VALUE)?;
    let mut values = Vec::new();
    let mut data = vec![0u16; 32 << 10];
    for i in 0.. {
        let mut name = [0u16; 16384];
        let (mut name_len, mut len, mut kind) = (name.len() as u32, 2 * data.len() as u32, 0);
        // SAFETY: the buffers have the lengths given.
        let err = unsafe {
            RegEnumValueW(
                key.0,
                i,
                name.as_mut_ptr(),
                &mut name_len,
                std::ptr::null(),
                &mut kind,
                data.as_mut_ptr().cast(),
                &mut len,
            )
        };
        match err {
            0 if kind == REG_SZ => values.push(reg_text(&data[..len as usize / 2])),
            0 | ERROR_MORE_DATA => {} // no text, or longer than any we look for
            ERROR_NO_MORE_ITEMS => break,
            err => return Err(io::Error::from_raw_os_error(err as i32)),
        }
    }
    Ok(values)
}

fn reg_text(w: &[u16]) -> String {
    let end = w.iter().position(|c| *c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end])
}

/// Where a registry path starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Root {
    LocalMachine,
    CurrentUser,
}

impl Root {
    fn key(self) -> HKEY {
        match self {
            Root::LocalMachine => HKEY_LOCAL_MACHINE,
            Root::CurrentUser => HKEY_CURRENT_USER,
        }
    }
}

/// An open registry key, always in the 64-bit view.
pub struct RegKey(HKEY);

impl RegKey {
    pub fn open(root: Root, path: &str, access: u32) -> io::Result<RegKey> {
        let path = wide(path)?;
        let mut key = std::ptr::null_mut();
        // SAFETY: path is NUL-terminated, key the place for the result.
        reg_check(unsafe { RegOpenKeyExW(root.key(), path.as_ptr(), 0, access | KEY_WOW64_64KEY, &mut key) })?;
        Ok(RegKey(key))
    }

    /// Opens the key, making it if it is missing.
    pub fn create(root: Root, path: &str, access: u32) -> io::Result<RegKey> {
        let path = wide(path)?;
        let mut key = std::ptr::null_mut();
        // SAFETY: as in open; everything optional is null.
        reg_check(unsafe {
            RegCreateKeyExW(
                root.key(),
                path.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                access | KEY_WOW64_64KEY,
                std::ptr::null(),
                &mut key,
                std::ptr::null_mut(),
            )
        })?;
        Ok(RegKey(key))
    }

    /// Deletes the key `path`, which must have no keys of its own.
    pub fn delete(root: Root, path: &str) -> io::Result<()> {
        let path = wide(path)?;
        // SAFETY: path is NUL-terminated.
        reg_check(unsafe { RegDeleteKeyExW(root.key(), path.as_ptr(), KEY_WOW64_64KEY, 0) })
    }

    fn set(&self, name: &str, kind: u32, data: &[u8]) -> io::Result<()> {
        let name = wide(name)?;
        // SAFETY: data has the length given.
        reg_check(unsafe { RegSetValueExW(self.0, name.as_ptr(), 0, kind, data.as_ptr(), data.len() as u32) })
    }

    pub fn set_string(&self, name: &str, value: &str) -> io::Result<()> {
        let bytes: Vec<u8> = wide(value)?.iter().flat_map(|c| c.to_ne_bytes()).collect();
        self.set(name, REG_SZ, &bytes)
    }

    pub fn set_dword(&self, name: &str, value: u32) -> io::Result<()> {
        self.set(name, REG_DWORD, &value.to_ne_bytes())
    }

    /// The text value `name`, not expanded; a value of another type is an
    /// error.
    pub fn get_string(&self, name: &str) -> io::Result<String> {
        let name = wide(name)?;
        let mut buf = vec![0u16; 256];
        loop {
            let (mut len, mut kind) = (2 * buf.len() as u32, 0);
            // SAFETY: buf has the length given.
            let err = unsafe {
                RegQueryValueExW(self.0, name.as_ptr(), std::ptr::null(), &mut kind, buf.as_mut_ptr().cast(), &mut len)
            };
            if err == ERROR_MORE_DATA {
                buf.resize(len as usize / 2 + 1, 0);
                continue;
            }
            reg_check(err)?;
            if kind != REG_SZ && kind != REG_EXPAND_SZ {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "registry value is not text"));
            }
            return Ok(reg_text(&buf[..len as usize / 2]));
        }
    }

    pub fn get_dword(&self, name: &str) -> io::Result<u32> {
        let name = wide(name)?;
        let (mut value, mut len, mut kind) = (0u32, 4u32, 0);
        // SAFETY: value has the length given.
        reg_check(unsafe {
            RegQueryValueExW(self.0, name.as_ptr(), std::ptr::null(), &mut kind, (&raw mut value).cast(), &mut len)
        })?;
        if kind != REG_DWORD {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "registry value is not a number"));
        }
        Ok(value)
    }
}

impl Drop for RegKey {
    fn drop(&mut self) {
        // SAFETY: opened by us and closed once.
        unsafe { RegCloseKey(self.0) };
    }
}

fn reg_check(err: u32) -> io::Result<()> {
    if err == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(err as i32))
    }
}

/// Wine has no owners and access lists of files and can't do everything
/// services can; tests skip those checks there.
#[cfg(test)]
pub(crate) fn is_wine() -> bool {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    // SAFETY: the names are NUL-terminated, and ntdll is always loaded.
    unsafe {
        GetProcAddress(GetModuleHandleA(c"ntdll.dll".as_ptr().cast()), c"wine_get_version".as_ptr().cast()).is_some()
    }
}
