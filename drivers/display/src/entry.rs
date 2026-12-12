//! Loading the driver and making its device.

use prostir_display_core::Driver;
use prostir_driver_interface::display::INTERFACE_GUID;
use wdk_sys::{
    _WDF_FILEOBJECT_CLASS, _WDF_TRI_STATE, GUID, NT_SUCCESS, NTSTATUS, PCUNICODE_STRING,
    PDRIVER_OBJECT, PWDFDEVICE_INIT, STATUS_INSUFFICIENT_RESOURCES, STATUS_NOT_SUPPORTED, ULONG,
    WDF_DRIVER_CONFIG, WDF_FILEOBJECT_CONFIG, WDF_NO_HANDLE, WDF_NO_OBJECT_ATTRIBUTES,
    WDF_PNPPOWER_EVENT_CALLBACKS, WDFDEVICE, WDFDRIVER, call_unsafe_wdf_function_binding,
};

use crate::callbacks;
use crate::device::{self, DEVICE_CONTEXT, FILE_CONTEXT, Windows};
use crate::iddcx::{self, _IDDSTRUCTENUM, IDD_CX_CLIENT_CONFIG, call_iddcx};
use crate::ioctl;

/// The driver's entry point, which WDF's stub calls when the driver host loads it.
///
/// # Safety
///
/// Called by WDF only, with its own valid arguments.
#[unsafe(export_name = "DriverEntry")]
pub unsafe extern "system" fn driver_entry(
    driver: PDRIVER_OBJECT,
    registry_path: PCUNICODE_STRING,
) -> NTSTATUS {
    let mut config = WDF_DRIVER_CONFIG {
        Size: size_of::<WDF_DRIVER_CONFIG>() as ULONG,
        EvtDriverDeviceAdd: Some(device_add),
        ..WDF_DRIVER_CONFIG::default()
    };
    // SAFETY: `driver` and `registry_path` come from WDF as they are; no attributes and
    // no handle wanted back are allowed.
    unsafe {
        call_unsafe_wdf_function_binding!(
            WdfDriverCreate,
            driver,
            registry_path,
            WDF_NO_OBJECT_ATTRIBUTES,
            &mut config,
            WDF_NO_HANDLE.cast::<WDFDRIVER>(),
        )
    }
}

/// Makes the device: WDF's device, set up for IddCx, with the control interface.
/// `extern "C"` like every callback (see `callbacks.rs`).
extern "C" fn device_add(_driver: WDFDRIVER, mut init: PWDFDEVICE_INIT) -> NTSTATUS {
    // A handle's monitors go when the handle closes: when the program exits or crashes,
    // Windows closes its handles and WDF calls `file_cleanup`.
    let mut files = WDF_FILEOBJECT_CONFIG {
        Size: size_of::<WDF_FILEOBJECT_CONFIG>() as ULONG,
        EvtDeviceFileCreate: Some(callbacks::file_create),
        EvtFileClose: Some(callbacks::file_close),
        EvtFileCleanup: Some(callbacks::file_cleanup),
        AutoForwardCleanupClose: _WDF_TRI_STATE::WdfUseDefault,
        FileObjectClass: _WDF_FILEOBJECT_CLASS::WdfFileObjectWdfCannotUseFsContexts,
    };
    // SAFETY: `init` comes from WDF, before the device is made.
    unsafe {
        call_unsafe_wdf_function_binding!(
            WdfDeviceInitSetFileObjectConfig,
            init,
            &mut files,
            &mut FILE_CONTEXT.attributes(None),
        );
    }

    // The adapter starts when the device powers up, and stops when it powers down.
    let mut power = WDF_PNPPOWER_EVENT_CALLBACKS {
        Size: size_of::<WDF_PNPPOWER_EVENT_CALLBACKS>() as ULONG,
        EvtDeviceD0Entry: Some(callbacks::d0_entry),
        EvtDeviceD0Exit: Some(callbacks::d0_exit),
        ..WDF_PNPPOWER_EVENT_CALLBACKS::default()
    };
    // SAFETY: `init` comes from WDF, before the device is made.
    unsafe {
        call_unsafe_wdf_function_binding!(WdfDeviceInitSetPnpPowerEventCallbacks, init, &mut power,);
    }

    let Some(size) =
        iddcx::structure_size::<IDD_CX_CLIENT_CONFIG>(_IDDSTRUCTENUM::INDEX_IDD_CX_CLIENT_CONFIG)
    else {
        return STATUS_NOT_SUPPORTED;
    };
    let config = IDD_CX_CLIENT_CONFIG {
        Size: size,
        EvtIddCxDeviceIoControl: Some(ioctl::device_io_control),
        EvtIddCxAdapterInitFinished: Some(callbacks::adapter_init_finished),
        EvtIddCxParseMonitorDescription: Some(callbacks::parse_monitor_description),
        EvtIddCxMonitorGetDefaultDescriptionModes: Some(callbacks::monitor_default_modes),
        EvtIddCxMonitorQueryTargetModes: Some(callbacks::monitor_query_target_modes),
        EvtIddCxAdapterCommitModes: Some(callbacks::adapter_commit_modes),
        EvtIddCxMonitorAssignSwapChain: Some(callbacks::monitor_assign_swap_chain),
        EvtIddCxMonitorUnassignSwapChain: Some(callbacks::monitor_unassign_swap_chain),
        ..IDD_CX_CLIENT_CONFIG::default()
    };
    // SAFETY: `init` comes from WDF, before the device is made; `config` is complete.
    let status = unsafe { call_iddcx!(IddCxDeviceInitConfig, init, &config) };
    if !NT_SUCCESS(status) {
        return status;
    }

    let mut device: WDFDEVICE = WDF_NO_HANDLE.cast();
    // The device's context owns the monitor table.
    let mut attributes = DEVICE_CONTEXT.attributes(Some(device::device_destroyed));
    // SAFETY: `init` is still WDF's, and set up above; `device` receives the device.
    let status = unsafe {
        call_unsafe_wdf_function_binding!(WdfDeviceCreate, &mut init, &mut attributes, &mut device,)
    };
    if !NT_SUCCESS(status) {
        return status;
    }
    // No feature yet: frames and the cursor come with #4.
    let driver = Box::new(Driver::new(Windows, 0));
    // SAFETY: the device was just made with `DEVICE_CONTEXT`; no callback ran yet.
    if !unsafe { device::set_driver(device, driver) } {
        return STATUS_INSUFFICIENT_RESOURCES;
    }

    let guid = GUID {
        Data1: INTERFACE_GUID.data1,
        Data2: INTERFACE_GUID.data2,
        Data3: INTERFACE_GUID.data3,
        Data4: INTERFACE_GUID.data4,
    };
    // SAFETY: `device` was just made; no reference string.
    let status = unsafe {
        call_unsafe_wdf_function_binding!(
            WdfDeviceCreateDeviceInterface,
            device,
            &guid,
            core::ptr::null(),
        )
    };
    if !NT_SUCCESS(status) {
        return status;
    }

    // SAFETY: `device` was made with `init` set up by `IddCxDeviceInitConfig`.
    unsafe { call_iddcx!(IddCxDeviceInitialize, device) }
}
