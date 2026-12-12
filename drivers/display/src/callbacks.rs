//! IddCx's callbacks, the power callbacks and the handle cleanup.
//!
//! Every callback is `extern "C"`, the ABI of the function pointer types that bindgen
//! makes from the WDK's headers (`wdk-sys` for WDF, `build.rs` for IddCx): Rust does
//! not convert an `extern "system"` function to an `extern "C"` pointer. On x64 and
//! ARM64, the driver's only targets, the two are the same calling convention: the
//! headers' `__stdcall` (`NTAPI`) exists only on 32-bit x86, so clang drops it. No
//! callback may panic: each returns an `NTSTATUS`, except `file_cleanup`, which
//! returns nothing.

use prostir_display_core::{HandleId, MAX_MONITORS, listed_timings};
use wdk_sys::{
    FILE_WRITE_DATA, GENERIC_ALL, GENERIC_WRITE, NT_SUCCESS, NTSTATUS, STATUS_INVALID_PARAMETER,
    STATUS_OBJECT_NAME_NOT_FOUND, STATUS_SUCCESS, WDF_POWER_DEVICE_STATE, WDF_REQUEST_PARAMETERS,
    WDFDEVICE, WDFFILEOBJECT, WDFREQUEST, WDFWORKITEM, call_unsafe_wdf_function_binding,
};

use crate::device::{self, ADAPTER_CONTEXT, Adapter, FILE_CONTEXT, monitor_mode, target_mode};
use crate::iddcx::{
    _IDDSTRUCTENUM, IDARG_IN_ADAPTER_INIT, IDARG_IN_ADAPTER_INIT_FINISHED, IDARG_IN_COMMITMODES,
    IDARG_IN_GETDEFAULTDESCRIPTIONMODES, IDARG_IN_PARSEMONITORDESCRIPTION,
    IDARG_IN_QUERYTARGETMODES, IDARG_IN_SETSWAPCHAIN, IDARG_OUT_ADAPTER_INIT,
    IDARG_OUT_GETDEFAULTDESCRIPTIONMODES, IDARG_OUT_PARSEMONITORDESCRIPTION,
    IDARG_OUT_QUERYTARGETMODES, IDDCX_ADAPTER, IDDCX_ADAPTER_CAPS, IDDCX_ADAPTER_FLAGS,
    IDDCX_ENDPOINT_DIAGNOSTIC_INFO, IDDCX_ENDPOINT_VERSION, IDDCX_FEATURE_IMPLEMENTATION,
    IDDCX_MONITOR, IDDCX_TRANSMISSION_TYPE, call_iddcx, structure_size,
};

/// A wide string with its closing zero, from ASCII, at compile time.
#[allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "used only at compile time, where a panic is a build error"
)]
const fn wide<const N: usize>(text: &str) -> [u16; N] {
    let bytes = text.as_bytes();
    let mut out = [0; N];
    let mut i = 0;
    while i < bytes.len() && i + 1 < N {
        out[i] = bytes[i] as u16;
        i += 1;
    }
    out
}

/// What Windows shows about the adapter's "end point" in its diagnostics.
static NAME: [u16; 16] = wide("Prostir Display");
static MANUFACTURER: [u16; 8] = wide("Prostir");
/// What D0Exit logs when [`prostir_display_core::STOP_WAIT`] runs out; zero-terminated
/// (`wide` leaves the last element 0).
static STOP_LOG: [u16; 96] =
    wide("Prostir Display: D0Exit stopped waiting for calls into IddCx (O19)\n");

/// `EvtDeviceD0Entry`: the device is on; start the adapter
/// (`IddCxAdapterInitAsync`). It finishes in [`adapter_init_finished`]. Called again
/// after every power down (sleep), as in Microsoft's IddCx sample.
pub(crate) extern "C" fn d0_entry(
    device: WDFDEVICE,
    _previous: WDF_POWER_DEVICE_STATE,
) -> NTSTATUS {
    let sizes = (
        structure_size::<IDDCX_ADAPTER_CAPS>(_IDDSTRUCTENUM::INDEX_IDDCX_ADAPTER_CAPS),
        structure_size::<IDDCX_ENDPOINT_DIAGNOSTIC_INFO>(
            _IDDSTRUCTENUM::INDEX_IDDCX_ENDPOINT_DIAGNOSTIC_INFO,
        ),
        structure_size::<IDDCX_ENDPOINT_VERSION>(_IDDSTRUCTENUM::INDEX_IDDCX_ENDPOINT_VERSION),
    );
    let (Some(caps_size), Some(diagnostics_size), Some(version_size)) = sizes else {
        // An IddCx that does not know these structures cannot run the driver; the device
        // stays up so that `VERSION` still answers, and `ADD` says the adapter is not
        // ready.
        return STATUS_SUCCESS;
    };
    let mut version = IDDCX_ENDPOINT_VERSION {
        Size: version_size,
        MajorVer: crate::DRIVER_VERSION[0].into(),
        MinorVer: crate::DRIVER_VERSION[1].into(),
        Build: crate::DRIVER_VERSION[2].into(),
        SKU: 0,
    };
    let mut caps = IDDCX_ADAPTER_CAPS {
        Size: caps_size,
        Flags: IDDCX_ADAPTER_FLAGS::IDDCX_ADAPTER_FLAGS_NONE,
        MaxMonitorsSupported: MAX_MONITORS,
        EndPointDiagnostics: IDDCX_ENDPOINT_DIAGNOSTIC_INFO {
            Size: diagnostics_size,
            TransmissionType: IDDCX_TRANSMISSION_TYPE::IDDCX_TRANSMISSION_TYPE_WIRED_OTHER,
            pEndPointFriendlyName: NAME.as_ptr(),
            pEndPointModelName: NAME.as_ptr(),
            pEndPointManufacturerName: MANUFACTURER.as_ptr(),
            pHardwareVersion: &raw mut version,
            pFirmwareVersion: &raw mut version,
            GammaSupport: IDDCX_FEATURE_IMPLEMENTATION::IDDCX_FEATURE_IMPLEMENTATION_NONE,
        },
        ..IDDCX_ADAPTER_CAPS::default()
    };
    let mut attributes = ADAPTER_CONTEXT.attributes(None);
    let args = IDARG_IN_ADAPTER_INIT {
        WdfDevice: device,
        pCaps: &raw mut caps,
        ObjectAttributes: &raw mut attributes,
    };
    let mut out = IDARG_OUT_ADAPTER_INIT::default();
    // SAFETY: the device is the driver's, initialised for IddCx; `args` and what it
    // points to live through the call.
    let status = unsafe { call_iddcx!(IddCxAdapterInitAsync, &args, &mut out) };
    if NT_SUCCESS(status) && !out.AdapterObject.is_null() {
        // SAFETY: the adapter was just made with `ADAPTER_CONTEXT`. IddCx calls
        // `adapter_init_finished` later, as Microsoft's sample also assumes.
        unsafe { ADAPTER_CONTEXT.set(out.AdapterObject.cast(), device.cast()) };
    }
    STATUS_SUCCESS
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn OutputDebugStringW(text: *const u16);
}

/// `EvtDeviceD0Exit`: the device powers down (sleep); Windows takes the monitors with
/// the adapter.
pub(crate) extern "C" fn d0_exit(device: WDFDEVICE, _target: WDF_POWER_DEVICE_STATE) -> NTSTATUS {
    // SAFETY: a callback of the live device.
    if let Some(driver) = unsafe { device::driver(device) }
        && !driver.adapter_stopped()
    {
        // SAFETY: a zero-terminated UTF-16 string that lives for the whole program.
        unsafe { OutputDebugStringW(STOP_LOG.as_ptr()) };
    }
    STATUS_SUCCESS
}

/// The adapter is up (or failed to start).
pub(crate) extern "C" fn adapter_init_finished(
    adapter: IDDCX_ADAPTER,
    args: *const IDARG_IN_ADAPTER_INIT_FINISHED,
) -> NTSTATUS {
    // SAFETY: IddCx passes its own arguments, valid during the call.
    let Some(args) = (unsafe { args.as_ref() }) else {
        return STATUS_INVALID_PARAMETER;
    };
    if NT_SUCCESS(args.AdapterInitStatus) {
        // SAFETY: a callback of the live adapter.
        if let Some(driver) = unsafe { device::adapter_driver(adapter) } {
            driver.adapter_started(Adapter(adapter));
        }
    }
    STATUS_SUCCESS
}

/// The modes in a monitor's EDID: the one mode it was made with, preferred.
pub(crate) extern "C" fn parse_monitor_description(
    args: *const IDARG_IN_PARSEMONITORDESCRIPTION,
    out: *mut IDARG_OUT_PARSEMONITORDESCRIPTION,
) -> NTSTATUS {
    // SAFETY: IddCx passes its own arguments, valid during the call.
    let (Some(args), Some(out)) = (unsafe { args.as_ref() }, unsafe { out.as_mut() }) else {
        return STATUS_INVALID_PARAMETER;
    };
    let description = &args.MonitorDescription;
    let length = usize::try_from(description.DataSize).unwrap_or(0);
    let edid: &[u8] = if description.pData.is_null() {
        &[]
    } else {
        // SAFETY: IddCx gives `DataSize` readable bytes at `pData`, the EDID the driver
        // made the monitor with.
        unsafe { core::slice::from_raw_parts(description.pData.cast::<u8>(), length) }
    };
    let Some(own) = prostir_display_edid::preferred_timing(edid) else {
        return STATUS_INVALID_PARAMETER;
    };
    // Its own timing first and preferred, then the other sizes, so that `UPDATE_MODE`
    // to one of them changes the mode in place.
    let timings = listed_timings(own);
    let Ok(count) = u32::try_from(timings.len()) else {
        return STATUS_INVALID_PARAMETER;
    };
    out.MonitorModeBufferOutputCount = count;
    out.PreferredMonitorModeIdx = 0;
    // With no buffer, or one too small, IddCx only asks how many there are.
    if args.MonitorModeBufferInputCount < count || args.pMonitorModes.is_null() {
        return STATUS_SUCCESS;
    }
    for (i, timing) in timings.iter().enumerate() {
        // SAFETY: IddCx gives room for `MonitorModeBufferInputCount` modes, at least
        // `count` (above), and `i` is below `count`.
        let slot = unsafe { args.pMonitorModes.add(i) };
        // SAFETY: `slot` is in that room, and IddCx reads it only after the call.
        unsafe { slot.write(monitor_mode(timing)) };
    }
    STATUS_SUCCESS
}

/// Modes of a monitor without an EDID: none, since every monitor has one.
pub(crate) extern "C" fn monitor_default_modes(
    _monitor: IDDCX_MONITOR,
    _args: *const IDARG_IN_GETDEFAULTDESCRIPTIONMODES,
    out: *mut IDARG_OUT_GETDEFAULTDESCRIPTIONMODES,
) -> NTSTATUS {
    // SAFETY: IddCx passes its own arguments, valid during the call.
    if let Some(out) = unsafe { out.as_mut() } {
        out.DefaultMonitorModeBufferOutputCount = 0;
        out.PreferredMonitorModeIdx = 0;
    }
    STATUS_SUCCESS
}

/// The modes the monitor's target can drive: its one mode, so Windows does not change
/// it by itself.
pub(crate) extern "C" fn monitor_query_target_modes(
    monitor: IDDCX_MONITOR,
    args: *const IDARG_IN_QUERYTARGETMODES,
    out: *mut IDARG_OUT_QUERYTARGETMODES,
) -> NTSTATUS {
    // SAFETY: IddCx passes its own arguments, valid during the call.
    let (Some(args), Some(out)) = (unsafe { args.as_ref() }, unsafe { out.as_mut() }) else {
        return STATUS_INVALID_PARAMETER;
    };
    // SAFETY: a callback of the live monitor.
    let Some(state) = (unsafe { device::monitor(monitor) }) else {
        return STATUS_INVALID_PARAMETER;
    };
    let timing = state.timing();
    out.TargetModeBufferOutputCount = 1;
    if args.TargetModeBufferInputCount == 0 || args.pTargetModes.is_null() {
        return STATUS_SUCCESS;
    }
    // SAFETY: IddCx gives room for `TargetModeBufferInputCount` modes, at least one.
    unsafe { args.pTargetModes.write(target_mode(&timing)) };
    STATUS_SUCCESS
}

/// Windows set the modes of the adapter's monitors; the textures follow the swap chain.
pub(crate) extern "C" fn adapter_commit_modes(
    _adapter: IDDCX_ADAPTER,
    _args: *const IDARG_IN_COMMITMODES,
) -> NTSTATUS {
    STATUS_SUCCESS
}

/// Windows gave a monitor a swap chain to drain (`frames.rs`).
pub(crate) extern "C" fn monitor_assign_swap_chain(
    monitor: IDDCX_MONITOR,
    args: *const IDARG_IN_SETSWAPCHAIN,
) -> NTSTATUS {
    // SAFETY: IddCx passes its own arguments, valid during the call.
    let Some(args) = (unsafe { args.as_ref() }) else {
        return STATUS_INVALID_PARAMETER;
    };
    // SAFETY: a callback of the live monitor.
    match unsafe { device::monitor(monitor) } {
        Some(state) => state.assign(monitor, args),
        // Not one of ours: refusing it would end the driver host, so the swap chain
        // is deleted and Windows makes a new one.
        None => {
            // SAFETY: the swap chain IddCx just assigned, used by nothing else.
            unsafe { call_unsafe_wdf_function_binding!(WdfObjectDelete, args.hSwapChain.cast()) };
        }
    }
    STATUS_SUCCESS
}

/// Windows took a monitor's swap chain back: its thread stops, and its textures go
/// with it (the program keeps those it opened).
pub(crate) extern "C" fn monitor_unassign_swap_chain(monitor: IDDCX_MONITOR) -> NTSTATUS {
    // SAFETY: a callback of the live monitor.
    if let Some(state) = unsafe { device::monitor(monitor) } {
        state.unassign();
    }
    STATUS_SUCCESS
}

/// A handle to the control interface is closing: its process closed it, exited or
/// crashed. Its monitors leave Windows.
pub(crate) extern "C" fn file_cleanup(file: WDFFILEOBJECT) {
    // SAFETY: WDF passes a live file object of the driver's device.
    let device = unsafe { call_unsafe_wdf_function_binding!(WdfFileObjectGetDevice, file) };
    // SAFETY: the file object's device lives at least as long as this callback.
    if let Some(driver) = unsafe { device::driver(device) } {
        driver.cleanup(HandleId(file as usize));
        crate::ioctl::cancel_waiting(driver.idd().waiting(), file);
    }
}

/// The work item that removes the monitors of handles whose session left the console
/// (`Idd::session_left`): on a WDF thread, since a frame thread cannot depart its own
/// monitor.
pub(crate) extern "C" fn sweep_sessions(work: WDFWORKITEM) {
    // SAFETY: a callback of the live work item, whose parent is the device.
    let device = unsafe { call_unsafe_wdf_function_binding!(WdfWorkItemGetParentObject, work) };
    // SAFETY: WDF flushes the work item before it destroys its parent, the device.
    if let Some(driver) = unsafe { device::driver(device.cast()) } {
        driver.sweep_sessions();
    }
}

/// A handle to the control interface opens. An open with a name after the interface's
/// path is refused with `STATUS_OBJECT_NAME_NOT_FOUND`: the device has no names below
/// it (INTERFACE.md, sections 2 and 11). A handle is marked if it was opened for
/// writing: only such a handle gets state at `VERSION` (section 11). Windows itself
/// refuses the other calls on a handle without write access, by the access bits of
/// their codes.
pub(crate) extern "C" fn file_create(_device: WDFDEVICE, request: WDFREQUEST, file: WDFFILEOBJECT) {
    // SAFETY: the file object of this create, live while it is not completed.
    let name = unsafe { call_unsafe_wdf_function_binding!(WdfFileObjectGetFileName, file) };
    // SAFETY: WDF's string of the file object, or null for no name; only its length is
    // read.
    if unsafe { name.as_ref() }.is_some_and(|n| n.Length != 0) {
        // SAFETY: the request is completed once, here, and nothing else is done with it.
        unsafe {
            call_unsafe_wdf_function_binding!(
                WdfRequestComplete,
                request,
                STATUS_OBJECT_NAME_NOT_FOUND
            );
        };
        return;
    }
    let mut parameters = WDF_REQUEST_PARAMETERS {
        Size: size_of::<WDF_REQUEST_PARAMETERS>() as u16,
        ..WDF_REQUEST_PARAMETERS::default()
    };
    // SAFETY: a live create request WDF gave the driver, not completed.
    unsafe {
        call_unsafe_wdf_function_binding!(WdfRequestGetParameters, request, &mut parameters);
    };
    // SAFETY: a create request's parameters are its `Create` member.
    let security = unsafe { parameters.Parameters.Create.SecurityContext };
    // SAFETY: WDF's pointer for this request, valid while it is not completed; null
    // is read as no write access.
    let access = unsafe { security.as_ref() }.map_or(0, |s| s.DesiredAccess);
    if access & (FILE_WRITE_DATA | GENERIC_WRITE | GENERIC_ALL) != 0 {
        // SAFETY: the file object is new and nothing else uses its context yet.
        unsafe { FILE_CONTEXT.set(file.cast(), core::ptr::dangling_mut()) };
    }
    // SAFETY: the request is completed once, here.
    unsafe { call_unsafe_wdf_function_binding!(WdfRequestComplete, request, STATUS_SUCCESS) };
}

/// A handle to the control interface is closed for good: every call on it has ended.
/// What a call still running at cleanup added for it goes now.
pub(crate) extern "C" fn file_close(file: WDFFILEOBJECT) {
    // SAFETY: WDF passes a live file object of the driver's device.
    let device = unsafe { call_unsafe_wdf_function_binding!(WdfFileObjectGetDevice, file) };
    // SAFETY: the file object's device lives at least as long as this callback.
    if let Some(driver) = unsafe { device::driver(device) } {
        driver.close(HandleId(file as usize));
    }
}
