//! The control interface: calls from the Prostir program (`prostir-driver-interface`).

use prostir_display_core::HandleId;
use prostir_driver_interface::display::{
    self as interface, AddReply, AddRequest, RemoveRequest, SetRenderAdapterRequest,
    UpdateModeReply, UpdateModeRequest, VersionReply, VersionRequest,
};
use prostir_driver_interface::{Message, Status};
use wdk_sys::{
    NT_SUCCESS, NTSTATUS, PVOID, STATUS_INVALID_DEVICE_REQUEST, STATUS_NOT_IMPLEMENTED,
    STATUS_SUCCESS, ULONG, ULONG_PTR, WDFDEVICE, WDFREQUEST, call_unsafe_wdf_function_binding,
};

use crate::caller::caller;
use crate::device::{self, FILE_CONTEXT, ProstirDriver};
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

/// A call on the device interface. IddCx owns the device's queue and passes the calls
/// on here; each is completed before this returns (`WAIT_EVENT`, which stays pending,
/// comes with #4). `extern "C"` like every callback (see `callbacks.rs`).
pub(crate) extern "C" fn device_io_control(
    device: WDFDEVICE,
    request: WDFREQUEST,
    _output_length: usize,
    input_length: usize,
    code: ULONG,
) {
    // SAFETY: a callback of the live device.
    let (status, written) = match unsafe { device::driver(device) } {
        Some(driver) => match dispatch(driver, request, input_length, code) {
            Ok(written) => (STATUS_SUCCESS, written),
            Err(status) => (status, 0),
        },
        None => (Status::DeviceNotReady.ntstatus(), 0),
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

/// Runs one call; the bytes written into the output buffer, or the status it fails
/// with.
fn dispatch(
    driver: &ProstirDriver,
    request: WDFREQUEST,
    input_length: usize,
    code: ULONG,
) -> Result<usize, NTSTATUS> {
    let fail = |s: Status| s.ntstatus();
    match code {
        interface::IOCTL_VERSION => version(driver, request, input_length),
        interface::IOCTL_ADD => {
            let add = read::<AddRequest>(request)?;
            // Before the monitor is made: a call that fails changes nothing.
            room::<AddReply>(request)?;
            let handle = handle(request)?;
            let reply = driver
                .add(handle, caller(request).as_ref(), &add)
                .map_err(fail)?;
            write(request, &reply)
        }
        interface::IOCTL_UPDATE_MODE => {
            let update = read::<UpdateModeRequest>(request)?;
            // Before the mode changes: a call that fails changes nothing.
            room::<UpdateModeReply>(request)?;
            let handle = handle(request)?;
            let reply = driver
                .update_mode(handle, caller(request).as_ref(), &update)
                .map_err(fail)?;
            write(request, &reply)
        }
        interface::IOCTL_REMOVE => {
            let remove = read::<RemoveRequest>(request)?;
            driver.remove(handle(request)?, &remove).map_err(fail)?;
            Ok(0)
        }
        interface::IOCTL_SET_RENDER_ADAPTER => {
            let render = read::<SetRenderAdapterRequest>(request)?;
            let handle = handle(request)?;
            driver
                .set_render_adapter(handle, caller(request).as_ref(), &render)
                .map_err(fail)?;
            Ok(0)
        }
        // TODO(#4): events kept pending until there is one; cursor shapes.
        interface::IOCTL_WAIT_EVENT | interface::IOCTL_CURSOR_SHAPE => Err(STATUS_NOT_IMPLEMENTED),
        _ => Err(STATUS_INVALID_DEVICE_REQUEST),
    }
}

/// The handle a call came on: its file object. Without one, the call cannot be tied to
/// a handle and fails as if `VERSION` had not been sent.
fn handle(request: WDFREQUEST) -> Result<HandleId, NTSTATUS> {
    // SAFETY: `request` is a live request WDF gave the driver, not completed.
    let file = unsafe { call_unsafe_wdf_function_binding!(WdfRequestGetFileObject, request) };
    if file.is_null() {
        Err(Status::InvalidDeviceState.ntstatus())
    } else {
        Ok(HandleId(file as usize))
    }
}

/// Whether the call's handle was opened for writing (`callbacks::file_create`).
fn writer(request: WDFREQUEST) -> bool {
    // SAFETY: `request` is a live request WDF gave the driver, not completed.
    let file = unsafe { call_unsafe_wdf_function_binding!(WdfRequestGetFileObject, request) };
    if file.is_null() {
        return false;
    }
    // SAFETY: the file object lives while its request does; only `file_create` writes
    // its context, before any call on the handle.
    !unsafe { FILE_CONTEXT.get(file.cast()) }.is_null()
}

/// The call's input bytes: what WDF gives, of any length (`decode` checks it).
fn input<'a>(request: WDFREQUEST) -> Result<&'a [u8], NTSTATUS> {
    let mut buffer: PVOID = core::ptr::null_mut();
    let mut length: usize = 0;
    // SAFETY: `request` is the one WDF gave this call, not completed yet. Any length
    // is taken.
    let status = unsafe {
        call_unsafe_wdf_function_binding!(
            WdfRequestRetrieveInputBuffer,
            request,
            0,
            &mut buffer,
            &mut length,
        )
    };
    if !NT_SUCCESS(status) {
        // No input buffer at all reads as no bytes, which `decode` refuses.
        return Ok(&[]);
    }
    if buffer.is_null() {
        return Ok(&[]);
    }
    // SAFETY: WDF gave `length` readable bytes at `buffer`, the request's until it
    // completes; the slice is read whole before anything is written to the shared
    // buffer (METHOD_BUFFERED), and dropped before the request completes.
    Ok(unsafe { core::slice::from_raw_parts(buffer.cast::<u8>().cast_const(), length) })
}

/// The call's input as a structure, checked against the buffer and its size field.
fn read<T: Message>(request: WDFREQUEST) -> Result<T, NTSTATUS> {
    T::decode(input(request)?)
        .map(|(value, _)| value)
        .map_err(|e| e.status().ntstatus())
}

/// Checks that the call's output buffer holds the answer's 1.0 size, without touching
/// it.
fn room<T: Message>(request: WDFREQUEST) -> Result<(), NTSTATUS> {
    let mut buffer: PVOID = core::ptr::null_mut();
    let mut length: usize = 0;
    // SAFETY: `request` is the one WDF gave this call, not completed yet.
    let status = unsafe {
        call_unsafe_wdf_function_binding!(
            WdfRequestRetrieveOutputBuffer,
            request,
            T::MIN_SIZE,
            &mut buffer,
            &mut length,
        )
    };
    if NT_SUCCESS(status) && !buffer.is_null() && length >= T::MIN_SIZE {
        Ok(())
    } else {
        Err(Status::BufferTooSmall.ntstatus())
    }
}

/// Writes an answer into the call's output buffer, by the append rule.
fn write<T: Message>(request: WDFREQUEST, reply: &T) -> Result<usize, NTSTATUS> {
    let mut buffer: PVOID = core::ptr::null_mut();
    let mut length: usize = 0;
    // SAFETY: `request` is the one WDF gave this call, not completed yet.
    let status = unsafe {
        call_unsafe_wdf_function_binding!(
            WdfRequestRetrieveOutputBuffer,
            request,
            T::MIN_SIZE,
            &mut buffer,
            &mut length,
        )
    };
    if !NT_SUCCESS(status) || buffer.is_null() {
        return Err(Status::BufferTooSmall.ntstatus());
    }
    // SAFETY: WDF gave `length` writable bytes at `buffer` (at least the size asked
    // for), the request's until it completes.
    let out = unsafe { core::slice::from_raw_parts_mut(buffer.cast::<u8>(), length) };
    reply.encode(out).map_err(|e| e.status().ntstatus())
}

/// Answers `IOCTL_VERSION`: a `VersionRequest` or no input. The first request on a
/// handle fixes its version and records its caller (INTERFACE.md, sections 2 and 11).
fn version(
    driver: &ProstirDriver,
    request: WDFREQUEST,
    input_length: usize,
) -> Result<usize, NTSTATUS> {
    // Before the version is fixed: a call that fails changes nothing.
    room::<VersionReply>(request)?;
    if input_length > 0 {
        let asked = read::<VersionRequest>(request)?;
        let handle = handle(request)?;
        driver
            .version(handle, writer(request), &asked, caller(request))
            .map_err(|s| s.ntstatus())?;
    }
    let reply = VersionReply {
        interface_major: interface::INTERFACE_MAJOR,
        interface_minor: interface::INTERFACE_MINOR,
        driver_version: crate::DRIVER_VERSION,
        iddcx_version: iddcx_version(),
        max_monitors: prostir_display_core::MAX_MONITORS,
        features: driver.features(),
    };
    write(request, &reply)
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
