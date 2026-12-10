//! The control interface: calls from the Prostir program (`prostir-driver-interface`).

use prostir_driver_interface::display::{self as interface, VersionReply, VersionRequest};
use prostir_driver_interface::{Message, Status};
use wdk_sys::{
    NT_SUCCESS, NTSTATUS, PVOID, STATUS_INVALID_DEVICE_REQUEST, STATUS_NOT_IMPLEMENTED,
    STATUS_SUCCESS, ULONG, ULONG_PTR, WDFDEVICE, WDFREQUEST, call_unsafe_wdf_function_binding,
};

use crate::iddcx::{IDARG_OUT_GETVERSION, call_iddcx};

// The interface crate's statuses are the Windows headers' (INTERFACE.md, section 10).
const _: () = {
    assert!(Status::InvalidParameter.ntstatus() == wdk_sys::STATUS_INVALID_PARAMETER);
    assert!(Status::BufferTooSmall.ntstatus() == wdk_sys::STATUS_BUFFER_TOO_SMALL);
    assert!(Status::InvalidDeviceRequest.ntstatus() == wdk_sys::STATUS_INVALID_DEVICE_REQUEST);
    assert!(Status::InvalidDeviceState.ntstatus() == wdk_sys::STATUS_INVALID_DEVICE_STATE);
    assert!(Status::NotSupported.ntstatus() == wdk_sys::STATUS_NOT_SUPPORTED);
    assert!(Status::NotFound.ntstatus() == wdk_sys::STATUS_NOT_FOUND);
    assert!(Status::ObjectNameCollision.ntstatus() == wdk_sys::STATUS_OBJECT_NAME_COLLISION);
    assert!(Status::QuotaExceeded.ntstatus() == wdk_sys::STATUS_QUOTA_EXCEEDED);
    assert!(Status::AccessDenied.ntstatus() == wdk_sys::STATUS_ACCESS_DENIED);
    assert!(Status::DeviceNotReady.ntstatus() == wdk_sys::STATUS_DEVICE_NOT_READY);
    assert!(Status::Cancelled.ntstatus() == wdk_sys::STATUS_CANCELLED);
    assert!(Status::Unsuccessful.ntstatus() == wdk_sys::STATUS_UNSUCCESSFUL);
};

/// The driver's own version, from the workspace's: major, minor, patch.
const DRIVER_VERSION: [u16; 3] = [
    number(env!("CARGO_PKG_VERSION_MAJOR")),
    number(env!("CARGO_PKG_VERSION_MINOR")),
    number(env!("CARGO_PKG_VERSION_PATCH")),
];

/// A call on the device interface. IddCx owns the device's queue and passes the calls
/// on here; each is completed before this returns, for now. `extern "C"` like every
/// callback (see `callbacks.rs`).
pub(crate) extern "C" fn device_io_control(
    _device: WDFDEVICE,
    request: WDFREQUEST,
    _output_length: usize,
    input_length: usize,
    code: ULONG,
) {
    let (status, written) = match code {
        interface::IOCTL_VERSION => version(request, input_length),
        // TODO(#3): monitors, owned by the calling handle.
        interface::IOCTL_ADD
        | interface::IOCTL_UPDATE_MODE
        | interface::IOCTL_REMOVE
        | interface::IOCTL_SET_RENDER_ADAPTER => (STATUS_NOT_IMPLEMENTED, 0),
        // TODO(#4): events kept pending until there is one; cursor shapes.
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

/// Answers `IOCTL_VERSION`: a `VersionRequest` or no input.
fn version(request: WDFREQUEST, input_length: usize) -> (NTSTATUS, usize) {
    // Input and output share one buffer (METHOD_BUFFERED): the request is read whole
    // before the reply is written.
    if input_length > 0 {
        let mut buffer: PVOID = core::ptr::null_mut();
        let mut length: usize = 0;
        // SAFETY: `request` is the one WDF gave this call, not completed yet. Any
        // length is taken; `decode` checks it.
        let status = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfRequestRetrieveInputBuffer,
                request,
                1,
                &mut buffer,
                &mut length,
            )
        };
        if !NT_SUCCESS(status) {
            return (status, 0);
        }
        if buffer.is_null() {
            return (Status::InvalidParameter.ntstatus(), 0);
        }
        // SAFETY: WDF gave `length` readable bytes at `buffer`, the request's until it
        // completes; nothing writes them while this slice lives.
        let input =
            unsafe { core::slice::from_raw_parts(buffer.cast::<u8>().cast_const(), length) };
        if let Err(e) = VersionRequest::decode(input) {
            return (e.status().ntstatus(), 0);
        }
        // TODO(#3): the first VersionRequest fixes the handle's version and records
        // its user and session (INTERFACE.md, sections 2 and 11).
    }
    let reply = VersionReply {
        interface_major: interface::INTERFACE_MAJOR,
        interface_minor: interface::INTERFACE_MINOR,
        driver_version: DRIVER_VERSION,
        iddcx_version: iddcx_version(),
        max_monitors: crate::MAX_MONITORS,
        // TODO(#4): FEATURE_HARDWARE_CURSOR and FEATURE_FRAMES once they work.
        features: 0,
    };
    let mut buffer: PVOID = core::ptr::null_mut();
    let mut length: usize = 0;
    // SAFETY: `request` is the one WDF gave this call, not completed yet.
    let status = unsafe {
        call_unsafe_wdf_function_binding!(
            WdfRequestRetrieveOutputBuffer,
            request,
            VersionReply::MIN_SIZE,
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
        Err(e) => (e.status().ntstatus(), 0),
    }
}

/// The IddCx version Windows runs (`0x1A80` is 1.10), or 0 if it cannot say.
fn iddcx_version() -> u32 {
    let mut out = IDARG_OUT_GETVERSION::default();
    // SAFETY: IddCx loaded the driver; `call_iddcx!` checks that the function is there.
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
