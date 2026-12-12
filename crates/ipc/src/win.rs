//! Windows identity primitives: the current user's SID, and whether a kernel object
//! (the live-stream pipe) is owned by it.

use std::io;

use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetSecurityInfo, SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    EqualSid, GetTokenInformation, TokenUser, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    PSID, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// An owned kernel handle, closed exactly once on drop.
struct Owned(HANDLE);
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle was returned open by OpenProcessToken, is owned solely by
        // this wrapper, and is closed only here.
        unsafe { CloseHandle(self.0) };
    }
}

/// Run `f` with a pointer to the current user's SID. The SID lives inside a buffer owned
/// by this function, so `f` must not keep the pointer.
fn with_user_sid<R>(f: impl FnOnce(PSID) -> io::Result<R>) -> io::Result<R> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: GetCurrentProcess returns a pseudo-handle that needs no closing; `token` is
    // a valid out-pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = Owned(token);
    let mut len = 0u32;
    // SAFETY: a size query: null buffer with length 0 is the documented way to learn the
    // required size, which is written to `len`. Its expected "insufficient buffer" failure
    // is judged by `len` below.
    unsafe { GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut len) };
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    // u64 elements: TOKEN_USER contains pointers, so the buffer must be pointer-aligned.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buf` is at least `len` bytes, writable, and 8-byte aligned; `len` is its
    // usable size in bytes.
    if unsafe { GetTokenInformation(token.0, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: on success the buffer begins with a TOKEN_USER (aligned, see above) whose
    // `User.Sid` points INTO `buf`; `buf` outlives the call to `f`.
    let user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
    f(user.User.Sid)
}

/// The current user's SID as a string (`S-1-5-21-…`) — the pipe name's per-user part.
pub fn user_sid_string() -> io::Result<String> {
    with_user_sid(|sid| {
        let mut s: *mut u16 = std::ptr::null_mut();
        // SAFETY: `sid` is a valid SID for the duration of this closure; on success `s`
        // receives a LocalAlloc'd, NUL-terminated UTF-16 string we free below.
        if unsafe { ConvertSidToStringSidW(sid, &mut s) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut n = 0;
        // SAFETY: `s` is NUL-terminated (API contract), so the scan stops inside the
        // allocation, and the slice covers exactly the `n` code units before the NUL.
        let out = unsafe {
            while *s.add(n) != 0 {
                n += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(s, n))
        };
        // SAFETY: allocated by ConvertSidToStringSidW; freed exactly once, after its last
        // read above.
        unsafe { LocalFree(s.cast()) };
        Ok(out)
    })
}

/// Is the kernel object behind `obj` (an opened pipe) owned by the current user? (A
/// squatter — another user who created the pipe name first — owns its own pipe and
/// cannot make us its owner.) Borrowing an owner of the handle keeps it open for the call.
pub fn owned_by_current_user(obj: &impl std::os::windows::io::AsRawHandle) -> bool {
    let handle = obj.as_raw_handle() as HANDLE;
    with_user_sid(|sid| {
        let mut owner: PSID = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `handle` is open (borrowed from `obj` for this call); every out-pointer
        // is valid. On
        // success `owner` points into `sd`, a LocalAlloc'd descriptor freed below after
        // the last use of `owner`.
        let same = unsafe {
            let r = GetSecurityInfo(
                handle,
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut sd,
            );
            let same = r == 0 && !owner.is_null() && EqualSid(owner, sid) != 0;
            if !sd.is_null() {
                LocalFree(sd);
            }
            same
        };
        Ok(same)
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    /// The current user's SID renders in the `S-1-…` string form the pipe name and the
    /// owner check depend on — a failure here would make every endpoint unreachable.
    #[test]
    fn current_user_sid_is_a_string_sid() {
        let sid = super::user_sid_string().expect("the process token has a user SID");
        assert!(sid.starts_with("S-1-"), "{sid}");
        assert!(sid.split('-').count() >= 4, "{sid}");
    }
}
