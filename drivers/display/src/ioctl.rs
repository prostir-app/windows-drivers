//! The control interface: calls from the Prostir program (`prostir-driver-interface`).

use prostir_driver_interface::Message;
use prostir_driver_interface::display::{self as interface, VersionReply};
use wdk_sys::{
    NT_SUCCESS, NTSTATUS, PVOID, STATUS_BUFFER_TOO_SMALL, STATUS_INVALID_DEVICE_REQUEST,
    STATUS_NOT_IMPLEMENTED, STATUS_SUCCESS, ULONG, ULONG_PTR, WDFDEVICE, WDFREQUEST,
    call_unsafe_wdf_function_binding,
};

use crate::iddcx::{self, IDARG_OUT_GETVERSION, call_iddcx, functions};

/// A call on the device interface. IddCx owns the device's queue and passes the calls
/// on here; each is completed before this returns, for now.
pub(crate) extern "C" fn device_io_control(
    _device: WDFDEVICE,
    request: WDFREQUEST,
    _output_length: usize,
    _input_length: usize,
    code: ULONG,
) {
    let (status, written) = match code {
        interface::IOCTL_VERSION => version(request),
        // TODO(#470): monitors, owned by the calling handle.
        interface::IOCTL_ADD
        | interface::IOCTL_UPDATE_MODE
        | interface::IOCTL_REMOVE
        | interface::IOCTL_SET_RENDER_ADAPTER => (STATUS_NOT_IMPLEMENTED, 0),
        // TODO(#472): events kept pending until there is one; cursor shapes.
        interface::IOCTL_WAIT_EVENT | interface::IOCTL_CURSOR_SHAPE => (STATUS_NOT_IMPLEMENTED, 0),
        _ => (STATUS_INVALID_DEVICE_REQUEST, 0),
    };
    // SAFETY: `request` is the one WDF gave this call, completed exactly once here.
    unsafe {
        call_unsafe_wdf_function_binding!(
            WdfRequestCompleteWithInformation,
            request,
            status,
            written as ULONG_PTR,
        );
    }
}

/// Answers `IOCTL_VERSION`.
fn version(request: WDFREQUEST) -> (NTSTATUS, usize) {
    let reply = VersionReply {
        interface_major: interface::INTERFACE_MAJOR,
        interface_minor: interface::INTERFACE_MINOR,
        driver_version: [
            number(env!("CARGO_PKG_VERSION_MAJOR")),
            number(env!("CARGO_PKG_VERSION_MINOR")),
            number(env!("CARGO_PKG_VERSION_PATCH")),
        ],
        iddcx_version: iddcx_version(),
        max_monitors: crate::MAX_MONITORS,
        // TODO(#472): FEATURE_HARDWARE_CURSOR and FEATURE_FRAMES once they work.
        features: 0,
    };
    let mut buffer: PVOID = core::ptr::null_mut();
    let mut length: usize = 0;
    // SAFETY: `request` is the one WDF gave this call, not completed yet.
    let status = unsafe {
        call_unsafe_wdf_function_binding!(
            WdfRequestRetrieveOutputBuffer,
            request,
            VersionReply::SIZE,
            &mut buffer,
            &mut length,
        )
    };
    if !NT_SUCCESS(status) {
        return (status, 0);
    }
    // SAFETY: WDF gave `length` writable bytes at `buffer` (at least the size asked
    // for), the request's until it completes.
    let out = unsafe { core::slice::from_raw_parts_mut(buffer.cast::<u8>(), length) };
    match reply.encode(out) {
        Ok(written) => (STATUS_SUCCESS, written),
        Err(_) => (STATUS_BUFFER_TOO_SMALL, 0),
    }
}

/// The IddCx version Windows runs (`0x1A80` is 1.10), or 0 if it cannot say.
fn iddcx_version() -> u32 {
    if !iddcx::function_available(functions::IddCxGetVersion::INDEX) {
        return 0;
    }
    let mut out = IDARG_OUT_GETVERSION::default();
    // SAFETY: IddCx loaded the driver; the function is in the table (checked above).
    let status = unsafe { call_iddcx!(IddCxGetVersion, &mut out) };
    if NT_SUCCESS(status) {
        out.IddCxVersion
    } else {
        0
    }
}

/// A decimal number from Cargo's version parts.
const fn number(digits: &str) -> u16 {
    let digits = digits.as_bytes();
    let mut n = 0;
    let mut i = 0;
    while i < digits.len() {
        n = n * 10 + (digits[i] - b'0') as u16;
        i += 1;
    }
    n
}
