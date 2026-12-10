//! Folders only this user can open, on Windows.
//!
//! The temporary folder is usually the user's own, but `TEMP` can point at a
//! shared folder, whose access list a new folder would inherit. The print
//! folders are made with an access list of their own instead: owned by this
//! user, open to this user alone, inheriting nothing. Files made in them
//! inherit that.
//!
//! Update staging folders (`updates::install`) are made the same way, and
//! `copy_access` gives the installed program back the access its
//! predecessor had.

use std::ffi::{c_void, OsStr};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, ERROR_SUCCESS, HANDLE};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW, SetNamedSecurityInfoW,
    SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    AddAce, EqualSid, GetAce, GetSecurityDescriptorControl, GetTokenInformation, InitializeAcl, TokenUser, ACCESS_ALLOWED_ACE,
    ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, INHERITED_ACE, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
    UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
use windows_sys::Win32::System::SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// `s` as a null-terminated wide string.
fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

/// The user this process runs as (its token's `TOKEN_USER`).
struct User {
    /// Aligned for `TOKEN_USER`, which the SID follows.
    buf: Vec<u64>,
}

impl User {
    fn current() -> io::Result<Self> {
        let mut token: HANDLE = ptr::null_mut();
        // SAFETY: the pseudo handle of this process needs no closing; the
        // token handle is closed below.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut len = 0u32;
        // SAFETY: a null buffer of length 0 asks for the length needed.
        unsafe { GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut len) };
        let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
        let size = (buf.len() * 8) as u32;
        // SAFETY: `buf` holds `size` writable bytes.
        let read = unsafe { GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), size, &mut len) };
        let error = io::Error::last_os_error();
        // SAFETY: `token` was opened above and is not used after this.
        unsafe { CloseHandle(token) };
        if read == 0 {
            return Err(error);
        }
        Ok(Self { buf })
    }

    fn sid(&self) -> PSID {
        // SAFETY: GetTokenInformation filled the buffer with a TOKEN_USER,
        // whose SID points into the same buffer.
        unsafe { (*self.buf.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    /// The SID in its text form, `S-1-5-…`.
    fn sid_text(&self) -> io::Result<String> {
        let mut text: *mut u16 = ptr::null_mut();
        // SAFETY: the SID is valid while `self` lives; the text is freed below.
        if unsafe { ConvertSidToStringSidW(self.sid(), &mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the text is null-terminated.
        let len = (0..).take_while(|&i| unsafe { *text.add(i) } != 0).count();
        // SAFETY: `len` characters were just read.
        let out = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
        // SAFETY: ConvertSidToStringSidW allocated it with LocalAlloc.
        unsafe { LocalFree(text.cast()) };
        Ok(out)
    }
}

/// Make the folder `dir`, owned by this user and open to this user alone.
/// An existing folder is an `AlreadyExists` error, as with `fs::create_dir`.
pub(super) fn create_private_dir(dir: &Path) -> io::Result<()> {
    let sid = User::current()?.sid_text()?;
    // Owner; a protected list (nothing inherited) with one entry: full
    // access for this user, passed on to the folders and files made in it.
    create_dir_with(dir, &format!("O:{sid}D:P(A;OICI;FA;;;{sid})"))
}

/// Make the folder `dir` with the security descriptor written as `sddl`.
pub(super) fn create_dir_with(dir: &Path, sddl: &str) -> io::Result<()> {
    let sddl = wide(OsStr::new(sddl));
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `sddl` is null-terminated; the descriptor is freed below.
    let made = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut descriptor, ptr::null_mut())
    };
    if made == 0 {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let path = wide(dir.as_os_str());
    // SAFETY: `path` is null-terminated and `attributes` points at a valid
    // descriptor until it is freed below.
    let result = if unsafe { CreateDirectoryW(path.as_ptr(), &attributes) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    };
    // SAFETY: the conversion allocated it with LocalAlloc.
    unsafe { LocalFree(descriptor) };
    result
}

/// Give `to` the access list of `from`: the same entries of its own, and
/// inheritance from its folder exactly when `from` has it. (The two are in
/// the same folder, so `to` inherits what `from` did.)
pub(crate) fn copy_access(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (wide(from.as_os_str()), wide(to.as_os_str()));
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `from` is null-terminated; `dacl` points into `descriptor`,
    // which is freed below and not used after.
    let status = unsafe {
        GetNamedSecurityInfoW(
            from.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let (mut control, mut revision) = (0u16, 0u32);
    // SAFETY: `descriptor` is valid until freed below; `dacl` points into
    // it (or is null: no list, open to everyone, which is copied as is).
    let result = (|| unsafe {
        if GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) == 0 {
            return Err(io::Error::last_os_error());
        }
        // A protected list is set whole. Otherwise only the entries of its
        // own are set, and the folder's are inherited again, as for `from`.
        let own;
        let (list, inherit) = if control & SE_DACL_PROTECTED != 0 || dacl.is_null() {
            (dacl.cast_const(), PROTECTED_DACL_SECURITY_INFORMATION)
        } else {
            own = own_entries(dacl)?;
            (own.as_ptr().cast::<ACL>(), UNPROTECTED_DACL_SECURITY_INFORMATION)
        };
        let status = SetNamedSecurityInfoW(to.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION | inherit, ptr::null_mut(), ptr::null_mut(), list, ptr::null());
        if status == ERROR_SUCCESS { Ok(()) } else { Err(io::Error::from_raw_os_error(status as i32)) }
    })();
    // SAFETY: GetNamedSecurityInfoW allocated it with LocalAlloc.
    unsafe { LocalFree(descriptor) };
    result
}

/// A copy of `dacl` without its inherited entries.
///
/// # Safety
/// `dacl` must be a valid list.
unsafe fn own_entries(dacl: *const ACL) -> io::Result<Vec<u64>> {
    // SAFETY: the caller passes a valid list.
    let (size, revision, count) = unsafe { ((*dacl).AclSize, u32::from((*dacl).AclRevision), (*dacl).AceCount) };
    // Aligned for the list; never larger than the original.
    let mut buf = vec![0u64; usize::from(size).div_ceil(8).max(1)];
    let list = buf.as_mut_ptr().cast::<ACL>();
    // SAFETY: `buf` holds at least `size` writable bytes.
    if unsafe { InitializeAcl(list, u32::from(size), revision) } == 0 {
        return Err(io::Error::last_os_error());
    }
    for i in 0..u32::from(count) {
        let mut ace: *mut c_void = ptr::null_mut();
        // SAFETY: `i` is below the list's count.
        if unsafe { GetAce(dacl, i, &mut ace) } == 0 || ace.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: every entry starts with its header.
        let header = unsafe { &*ace.cast::<ACE_HEADER>() };
        if u32::from(header.AceFlags) & INHERITED_ACE != 0 {
            continue;
        }
        // SAFETY: `ace` is `AceSize` bytes long, and `list` has room: it is
        // as large as the list the entry comes from.
        if unsafe { AddAce(list, revision, u32::MAX, ace.cast_const(), u32::from(header.AceSize)) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(buf)
}

/// `path`'s access list as text (SDDL), to compare two in tests.
#[cfg(test)]
pub(crate) fn access_text(path: &Path) -> io::Result<String> {
    use windows_sys::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;
    let path = wide(path.as_os_str());
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: as in `copy_access`.
    let status = unsafe {
        GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let mut text: *mut u16 = ptr::null_mut();
    // SAFETY: `descriptor` is valid; `text` is freed below.
    let made = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(descriptor, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut text, ptr::null_mut())
    };
    let result = if made == 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: the text is null-terminated.
        let len = (0..).take_while(|&i| unsafe { *text.add(i) } != 0).count();
        // SAFETY: `len` characters were just read.
        let out = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
        // SAFETY: the conversion allocated it with LocalAlloc.
        unsafe { LocalFree(text.cast()) };
        Ok(out)
    };
    // SAFETY: GetNamedSecurityInfoW allocated it with LocalAlloc.
    unsafe { LocalFree(descriptor) };
    result
}

/// `dir` is owned by this user, and its access list lets no one else in.
pub(crate) fn private_to_this_user(dir: &Path) -> bool {
    let Ok(user) = User::current() else { return false };
    let path = wide(dir.as_os_str());
    let mut owner: PSID = ptr::null_mut();
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `path` is null-terminated; owner and dacl point into
    // `descriptor`, which is freed below and not used after.
    let status = unsafe {
        GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != ERROR_SUCCESS {
        return false;
    }
    // A missing list would let everyone in.
    // SAFETY: both SIDs and the list are valid while `descriptor` is.
    let private = !owner.is_null() && unsafe { EqualSid(owner, user.sid()) } != 0 && !dacl.is_null()
        && unsafe { only_allows(dacl, user.sid()) };
    // SAFETY: GetNamedSecurityInfoW allocated it with LocalAlloc.
    unsafe { LocalFree(descriptor) };
    private
}

/// Every entry of `dacl` that lets anyone in names `sid`. Entries that
/// refuse access can stay; any other kind of entry is not allowed.
///
/// # Safety
/// `dacl` and `sid` must be valid.
unsafe fn only_allows(dacl: *const ACL, sid: PSID) -> bool {
    // SAFETY: the caller passes a valid list.
    let count = unsafe { (*dacl).AceCount };
    for i in 0..u32::from(count) {
        let mut ace: *mut c_void = ptr::null_mut();
        // SAFETY: `i` is below the list's count.
        if unsafe { GetAce(dacl, i, &mut ace) } == 0 || ace.is_null() {
            return false;
        }
        // SAFETY: every entry starts with its header.
        let kind = u32::from(unsafe { (*ace.cast::<ACE_HEADER>()).AceType });
        if kind == ACCESS_DENIED_ACE_TYPE {
            continue;
        }
        if kind != ACCESS_ALLOWED_ACE_TYPE {
            return false;
        }
        // SAFETY: an allowing entry's SID starts at its `SidStart` field.
        let ace_sid = unsafe { ptr::addr_of_mut!((*ace.cast::<ACCESS_ALLOWED_ACE>()).SidStart) };
        // SAFETY: both are valid SIDs.
        if unsafe { EqualSid(ace_sid.cast(), sid) } == 0 {
            return false;
        }
    }
    true
}
