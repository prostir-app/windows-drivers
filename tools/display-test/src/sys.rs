//! The few Windows functions and structures the test uses, declared by hand from the
//! Windows SDK's headers (`cfgmgr32.h`, `fileapi.h`, `ioapiset.h`, `wingdi.h`,
//! `winuser.h`), so the test needs no dependency.

#![allow(
    non_snake_case,
    non_camel_case_types,
    dead_code,
    clippy::upper_case_acronyms,
    reason = "Windows' own names, declared as the headers have them"
)]

use core::ffi::c_void;

pub type HANDLE = *mut c_void;
pub type BOOL = i32;

pub const INVALID_HANDLE_VALUE: HANDLE = -1isize as HANDLE;
pub const GENERIC_READ: u32 = 0x8000_0000;
pub const GENERIC_WRITE: u32 = 0x4000_0000;
pub const FILE_SHARE_READ: u32 = 1;
pub const FILE_SHARE_WRITE: u32 = 2;
pub const OPEN_EXISTING: u32 = 3;
pub const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
pub const SECURITY_SQOS_PRESENT: u32 = 0x0010_0000;
/// `SECURITY_IDENTIFICATION`: `SecurityIdentification << 16`.
pub const SECURITY_IDENTIFICATION: u32 = 1 << 16;
pub const ERROR_IO_PENDING: u32 = 997;
pub const INFINITE: u32 = u32::MAX;

pub const CR_SUCCESS: u32 = 0;
pub const CM_GET_DEVICE_INTERFACE_LIST_PRESENT: u32 = 0;
pub const CM_GETIDLIST_FILTER_ENUMERATOR: u32 = 0x1;
pub const CM_GETIDLIST_FILTER_PRESENT: u32 = 0x100;

pub const QDC_ALL_PATHS: u32 = 1;
pub const QDC_ONLY_ACTIVE_PATHS: u32 = 2;
pub const DISPLAYCONFIG_PATH_ACTIVE: u32 = 1;
pub const DISPLAYCONFIG_PATH_MODE_IDX_INVALID: u32 = u32::MAX;
pub const DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE: u32 = 1;
pub const DISPLAYCONFIG_MODE_INFO_TYPE_TARGET: u32 = 2;
pub const DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME: u32 = 2;
pub const SDC_TOPOLOGY_EXTEND: u32 = 0x4;
pub const SDC_APPLY: u32 = 0x80;
pub const SDC_USE_SUPPLIED_DISPLAY_CONFIG: u32 = 0x20;
pub const SDC_ALLOW_CHANGES: u32 = 0x400;
pub const SDC_SAVE_TO_DATABASE: u32 = 0x200;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct GUID {
    pub Data1: u32,
    pub Data2: u16,
    pub Data3: u16,
    pub Data4: [u8; 8],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LUID {
    pub LowPart: u32,
    pub HighPart: i32,
}

#[repr(C)]
pub struct OVERLAPPED {
    pub Internal: usize,
    pub InternalHigh: usize,
    pub Offset: u32,
    pub OffsetHigh: u32,
    pub hEvent: HANDLE,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct DISPLAYCONFIG_RATIONAL {
    pub Numerator: u32,
    pub Denominator: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct DISPLAYCONFIG_PATH_SOURCE_INFO {
    pub adapterId: LUID,
    pub id: u32,
    pub modeInfoIdx: u32,
    pub statusFlags: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct DISPLAYCONFIG_PATH_TARGET_INFO {
    pub adapterId: LUID,
    pub id: u32,
    pub modeInfoIdx: u32,
    pub outputTechnology: u32,
    pub rotation: u32,
    pub scaling: u32,
    pub refreshRate: DISPLAYCONFIG_RATIONAL,
    pub scanLineOrdering: u32,
    pub targetAvailable: BOOL,
    pub statusFlags: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct DISPLAYCONFIG_PATH_INFO {
    pub sourceInfo: DISPLAYCONFIG_PATH_SOURCE_INFO,
    pub targetInfo: DISPLAYCONFIG_PATH_TARGET_INFO,
    pub flags: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct DISPLAYCONFIG_2DREGION {
    pub cx: u32,
    pub cy: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct DISPLAYCONFIG_VIDEO_SIGNAL_INFO {
    pub pixelRate: u64,
    pub hSyncFreq: DISPLAYCONFIG_RATIONAL,
    pub vSyncFreq: DISPLAYCONFIG_RATIONAL,
    pub activeSize: DISPLAYCONFIG_2DREGION,
    pub totalSize: DISPLAYCONFIG_2DREGION,
    pub videoStandard: u32,
    pub scanLineOrdering: u32,
}

/// `DISPLAYCONFIG_MODE_INFO`: its union read as a target mode or, through
/// [`DISPLAYCONFIG_MODE_INFO::source`], as a source mode.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct DISPLAYCONFIG_MODE_INFO {
    pub infoType: u32,
    pub id: u32,
    pub adapterId: LUID,
    pub targetMode: DISPLAYCONFIG_VIDEO_SIGNAL_INFO,
}

impl DISPLAYCONFIG_MODE_INFO {
    /// `sourceMode`: width, height, pixel format, then the position.
    pub fn source(&self) -> (u32, u32, i32, i32) {
        let t = &self.targetMode;
        // The union's first 20 bytes: width, height, pixelFormat, position.x, .y. In the
        // target mode's layout they are pixelRate (8), hSyncFreq (8) and vSyncFreq's
        // numerator.
        let width = t.pixelRate as u32;
        let height = (t.pixelRate >> 32) as u32;
        (
            width,
            height,
            t.hSyncFreq.Denominator as i32,
            t.vSyncFreq.Numerator as i32,
        )
    }

    /// Sets `sourceMode`'s width and height, keeping the rest.
    pub fn set_source_size(&mut self, width: u32, height: u32) {
        self.targetMode.pixelRate = u64::from(width) | (u64::from(height) << 32);
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct DISPLAYCONFIG_DEVICE_INFO_HEADER {
    pub r#type: u32,
    pub size: u32,
    pub adapterId: LUID,
    pub id: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DISPLAYCONFIG_TARGET_DEVICE_NAME {
    pub header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    pub flags: u32,
    pub outputTechnology: u32,
    pub edidManufactureId: u16,
    pub edidProductCodeId: u16,
    pub connectorInstance: u32,
    pub monitorFriendlyDeviceName: [u16; 64],
    pub monitorDevicePath: [u16; 128],
}

const _: () = {
    assert!(size_of::<DISPLAYCONFIG_PATH_INFO>() == 72);
    assert!(size_of::<DISPLAYCONFIG_MODE_INFO>() == 64);
    assert!(size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() == 420);
};

#[link(name = "kernel32")]
unsafe extern "system" {
    pub fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *mut c_void,
        disposition: u32,
        flags: u32,
        template: HANDLE,
    ) -> HANDLE;
    pub fn DeviceIoControl(
        device: HANDLE,
        code: u32,
        input: *const c_void,
        input_size: u32,
        output: *mut c_void,
        output_size: u32,
        returned: *mut u32,
        overlapped: *mut OVERLAPPED,
    ) -> BOOL;
    pub fn GetOverlappedResult(
        file: HANDLE,
        overlapped: *mut OVERLAPPED,
        transferred: *mut u32,
        wait: BOOL,
    ) -> BOOL;
    pub fn CreateEventW(
        security: *mut c_void,
        manual: BOOL,
        initial: BOOL,
        name: *const u16,
    ) -> HANDLE;
    pub fn CloseHandle(handle: HANDLE) -> BOOL;
    pub fn GetLastError() -> u32;
}

#[link(name = "cfgmgr32")]
unsafe extern "system" {
    pub fn CM_Get_Device_Interface_List_SizeW(
        len: *mut u32,
        class: *const GUID,
        device: *const u16,
        flags: u32,
    ) -> u32;
    pub fn CM_Get_Device_Interface_ListW(
        class: *const GUID,
        device: *const u16,
        buffer: *mut u16,
        len: u32,
        flags: u32,
    ) -> u32;
    pub fn CM_Get_Device_ID_List_SizeW(len: *mut u32, filter: *const u16, flags: u32) -> u32;
    pub fn CM_Get_Device_ID_ListW(
        filter: *const u16,
        buffer: *mut u16,
        len: u32,
        flags: u32,
    ) -> u32;
}

#[link(name = "user32")]
unsafe extern "system" {
    pub fn GetDisplayConfigBufferSizes(flags: u32, paths: *mut u32, modes: *mut u32) -> i32;
    pub fn QueryDisplayConfig(
        flags: u32,
        path_count: *mut u32,
        paths: *mut DISPLAYCONFIG_PATH_INFO,
        mode_count: *mut u32,
        modes: *mut DISPLAYCONFIG_MODE_INFO,
        topology: *mut u32,
    ) -> i32;
    pub fn SetDisplayConfig(
        path_count: u32,
        paths: *mut DISPLAYCONFIG_PATH_INFO,
        mode_count: u32,
        modes: *mut DISPLAYCONFIG_MODE_INFO,
        flags: u32,
    ) -> i32;
    pub fn DisplayConfigGetDeviceInfo(packet: *mut DISPLAYCONFIG_DEVICE_INFO_HEADER) -> i32;
}
