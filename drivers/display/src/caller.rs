//! Who sent a call: the user and session of the calling thread's token, read while
//! impersonating it at the identification level (INTERFACE.md, section 11).
//!
//! The driver host runs as LocalService, which cannot open a user's process, so the
//! token is the only way the driver learns who calls. The INF allows identification
//! (`UmdfImpersonationLevel`), and the program opens its handle with
//! `SECURITY_IDENTIFICATION`.

use prostir_display_core::{Caller, SID_MAX, Sid};
use wdk_sys::{
    _SECURITY_IMPERSONATION_LEVEL, _TOKEN_INFORMATION_CLASS, DWORD, HANDLE, NT_SUCCESS, PVOID,
    TOKEN_QUERY, TOKEN_USER, WDFREQUEST, call_unsafe_wdf_function_binding,
};

/// The caller of `request`, or `None` if its token cannot be read.
pub fn caller(request: WDFREQUEST) -> Option<Caller> {
    let mut found: Option<Caller> = None;
    // SAFETY: `request` is a live request WDF gave the driver, not completed; the
    // callback gets `found`, which outlives the call, and runs before it returns.
    let status = unsafe {
        call_unsafe_wdf_function_binding!(
            WdfRequestImpersonate,
            request,
            _SECURITY_IMPERSONATION_LEVEL::SecurityIdentification,
            Some(impersonating),
            (&raw mut found).cast(),
        )
    };
    if NT_SUCCESS(status) { found } else { None }
}

/// Runs while the thread impersonates the caller: reads its token.
extern "C" fn impersonating(_request: WDFREQUEST, context: PVOID) {
    // SAFETY: `context` is the `Option<Caller>` that `caller` passed, alive and used by
    // nothing else during `WdfRequestImpersonate`.
    if let Some(found) = unsafe { context.cast::<Option<Caller>>().as_mut() } {
        *found = read_token();
    }
}

/// Closes a handle when dropped.
struct Token(HANDLE);

impl Drop for Token {
    fn drop(&mut self) {
        // SAFETY: the handle came from `OpenThreadToken` and is closed once, here.
        unsafe { wdk_sys::windows::CloseHandle(self.0) };
    }
}

fn read_token() -> Option<Caller> {
    let mut handle: HANDLE = core::ptr::null_mut();
    // SAFETY: the current thread's pseudo handle and an out pointer. `OpenAsSelf`: the
    // access check uses the driver host's own token, since an identification token
    // cannot open objects.
    let opened = unsafe {
        wdk_sys::windows::OpenThreadToken(
            wdk_sys::windows::GetCurrentThread(),
            TOKEN_QUERY,
            1,
            &raw mut handle,
        )
    };
    if opened == 0 || handle.is_null() {
        return None;
    }
    let token = Token(handle);

    // `TOKEN_USER` and the SID it points to, which follows it in the same buffer.
    let mut user = [0u64; (size_of::<TOKEN_USER>() + SID_MAX).div_ceil(8)];
    let size = size_of_val(&user);
    let mut written: DWORD = 0;
    // SAFETY: the buffer is writable for `size` bytes and aligned for `TOKEN_USER`.
    let ok = unsafe {
        wdk_sys::windows::GetTokenInformation(
            token.0,
            _TOKEN_INFORMATION_CLASS::TokenUser,
            user.as_mut_ptr().cast(),
            DWORD::try_from(size).ok()?,
            &raw mut written,
        )
    };
    if ok == 0 {
        return None;
    }
    let base = user.as_ptr().cast::<u8>();
    // SAFETY: Windows wrote a `TOKEN_USER` at the start of the aligned buffer.
    let sid = unsafe { user.as_ptr().cast::<TOKEN_USER>().read() }
        .User
        .Sid;
    // The SID must lie in the buffer; read from it to the buffer's end.
    let offset = (sid as usize).checked_sub(base as usize)?;
    let rest = size.checked_sub(offset)?;
    let start = base.wrapping_add(offset);
    // SAFETY: `start` is inside the buffer (checked above), and `rest` bytes follow it
    // there.
    let sid = unsafe { core::slice::from_raw_parts(start, rest) };
    let user = Sid::new(sid)?;

    let mut session: DWORD = 0;
    // SAFETY: a `DWORD` to write into, of the size given.
    let ok = unsafe {
        wdk_sys::windows::GetTokenInformation(
            token.0,
            _TOKEN_INFORMATION_CLASS::TokenSessionId,
            (&raw mut session).cast(),
            size_of::<DWORD>() as DWORD,
            &raw mut written,
        )
    };
    (ok != 0).then_some(Caller { user, session })
}
