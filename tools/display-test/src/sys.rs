//! The few Windows functions and structures the test uses, declared by hand from the
//! Windows SDK's headers (`cfgmgr32.h`, `fileapi.h`, `ioapiset.h`, `wingdi.h`,
//! `winuser.h`, `dxgi.h`, `d3d11.h`, `processthreadsapi.h`, `securitybaseapi.h`), so the
//! test needs no dependency.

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
    pub fn CreateIoCompletionPort(
        file: HANDLE,
        existing: HANDLE,
        key: usize,
        threads: u32,
    ) -> HANDLE;
    pub fn GetQueuedCompletionStatus(
        port: HANDLE,
        transferred: *mut u32,
        key: *mut usize,
        overlapped: *mut *mut OVERLAPPED,
        milliseconds: u32,
    ) -> BOOL;
}

pub const WAIT_TIMEOUT: u32 = 258;
pub const ERROR_OPERATION_ABORTED: u32 = 995;
/// `STATUS_OBJECT_NAME_NOT_FOUND` as a Win32 error.
pub const ERROR_FILE_NOT_FOUND: u32 = 2;

// A child process at Low integrity.

#[repr(C)]
pub struct STARTUPINFOW {
    pub cb: u32,
    pub lpReserved: *mut u16,
    pub lpDesktop: *mut u16,
    pub lpTitle: *mut u16,
    pub dwX: u32,
    pub dwY: u32,
    pub dwXSize: u32,
    pub dwYSize: u32,
    pub dwXCountChars: u32,
    pub dwYCountChars: u32,
    pub dwFillAttribute: u32,
    pub dwFlags: u32,
    pub wShowWindow: u16,
    pub cbReserved2: u16,
    pub lpReserved2: *mut u8,
    pub hStdInput: HANDLE,
    pub hStdOutput: HANDLE,
    pub hStdError: HANDLE,
}

#[repr(C)]
pub struct PROCESS_INFORMATION {
    pub hProcess: HANDLE,
    pub hThread: HANDLE,
    pub dwProcessId: u32,
    pub dwThreadId: u32,
}

#[repr(C)]
pub struct SID_AND_ATTRIBUTES {
    pub Sid: *mut c_void,
    pub Attributes: u32,
}

#[repr(C)]
pub struct TOKEN_MANDATORY_LABEL {
    pub Label: SID_AND_ATTRIBUTES,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    pub fn GetCurrentProcess() -> HANDLE;
    pub fn WaitForSingleObject(handle: HANDLE, milliseconds: u32) -> u32;
    pub fn GetExitCodeProcess(process: HANDLE, code: *mut u32) -> BOOL;
    pub fn TerminateProcess(process: HANDLE, code: u32) -> BOOL;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    pub fn OpenProcessToken(process: HANDLE, access: u32, token: *mut HANDLE) -> BOOL;
    pub fn DuplicateTokenEx(
        existing: HANDLE,
        access: u32,
        attributes: *mut c_void,
        level: i32,
        kind: i32,
        token: *mut HANDLE,
    ) -> BOOL;
    pub fn SetTokenInformation(
        token: HANDLE,
        class: i32,
        information: *const c_void,
        length: u32,
    ) -> BOOL;
    pub fn CreateProcessAsUserW(
        token: HANDLE,
        application: *const u16,
        command_line: *mut u16,
        process_attributes: *mut c_void,
        thread_attributes: *mut c_void,
        inherit: BOOL,
        flags: u32,
        environment: *mut c_void,
        directory: *const u16,
        startup: *const STARTUPINFOW,
        information: *mut PROCESS_INFORMATION,
    ) -> BOOL;
}

/// `TOKEN_ASSIGN_PRIMARY | TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT`.
pub const TOKEN_FOR_CHILD: u32 = 0x1 | 0x2 | 0x8 | 0x80;
/// `SecurityImpersonation`.
pub const SECURITY_IMPERSONATION: i32 = 2;
/// `TokenPrimary`.
pub const TOKEN_PRIMARY: i32 = 1;
/// `TokenIntegrityLevel`.
pub const TOKEN_INTEGRITY_LEVEL: i32 = 25;
pub const SE_GROUP_INTEGRITY: u32 = 0x20;
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// The Medium mandatory label, `S-1-16-8192`.
pub const MEDIUM_LABEL: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 16, 0x00, 0x20, 0, 0];
/// The Low mandatory label, `S-1-16-4096`.
pub const LOW_LABEL: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 16, 0x00, 0x10, 0, 0];

// Windows and the cursor.

pub type HWND = *mut c_void;
pub const WS_POPUP: u32 = 0x8000_0000;
pub const WS_VISIBLE: u32 = 0x1000_0000;
pub const WS_EX_TOPMOST: u32 = 0x8;
pub const WS_EX_TOOLWINDOW: u32 = 0x80;
pub const PM_REMOVE: u32 = 1;
pub const GCLP_HBRBACKGROUND: i32 = -10;
pub const IDC_ARROW: usize = 32512;
/// `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`.
pub const PER_MONITOR_AWARE_V2: isize = -4;

pub type WndProc = unsafe extern "system" fn(HWND, u32, usize, isize) -> isize;

#[repr(C)]
pub struct WNDCLASSEXW {
    pub cbSize: u32,
    pub style: u32,
    pub lpfnWndProc: Option<WndProc>,
    pub cbClsExtra: i32,
    pub cbWndExtra: i32,
    pub hInstance: HANDLE,
    pub hIcon: HANDLE,
    pub hCursor: HANDLE,
    pub hbrBackground: HANDLE,
    pub lpszMenuName: *const u16,
    pub lpszClassName: *const u16,
    pub hIconSm: HANDLE,
}

#[repr(C)]
#[derive(Default)]
pub struct POINT {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
pub struct MSG {
    pub hwnd: HWND,
    pub message: u32,
    pub wParam: usize,
    pub lParam: isize,
    pub time: u32,
    pub pt: POINT,
    pub lPrivate: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    pub fn RegisterClassExW(class: *const WNDCLASSEXW) -> u16;
    pub fn CreateWindowExW(
        ex_style: u32,
        class: *const u16,
        name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: HWND,
        menu: HANDLE,
        instance: HANDLE,
        param: *mut c_void,
    ) -> HWND;
    pub fn DestroyWindow(window: HWND) -> BOOL;
    pub fn DefWindowProcW(window: HWND, message: u32, w: usize, l: isize) -> isize;
    pub fn PeekMessageW(msg: *mut MSG, window: HWND, min: u32, max: u32, remove: u32) -> BOOL;
    pub fn TranslateMessage(msg: *const MSG) -> BOOL;
    pub fn DispatchMessageW(msg: *const MSG) -> isize;
    pub fn SetCursorPos(x: i32, y: i32) -> BOOL;
    pub fn GetCursorPos(point: *mut POINT) -> BOOL;
    pub fn InvalidateRect(window: HWND, rect: *const c_void, erase: BOOL) -> BOOL;
    pub fn UpdateWindow(window: HWND) -> BOOL;
    pub fn SetClassLongPtrW(window: HWND, index: i32, value: isize) -> usize;
    pub fn SetProcessDpiAwarenessContext(context: isize) -> BOOL;
    pub fn LoadCursorW(instance: HANDLE, name: usize) -> HANDLE;
    pub fn GetCursorInfo(info: *mut CURSORINFO) -> BOOL;
}

#[repr(C)]
#[derive(Default)]
pub struct CURSORINFO {
    pub cbSize: u32,
    pub flags: u32,
    pub hCursor: usize,
    pub ptScreenPos: POINT,
}

pub const CURSOR_SHOWING: u32 = 1;

#[link(name = "gdi32")]
unsafe extern "system" {
    pub fn CreateSolidBrush(color: u32) -> HANDLE;
    pub fn DeleteObject(object: HANDLE) -> BOOL;
    /// `d3dkmthk.h`: opens a shared resource's NT handle by name; the access check of
    /// `OpenSharedResourceByName`, with its `NTSTATUS`.
    pub fn D3DKMTOpenNtHandleFromName(open: *mut D3DKMT_OPENNTHANDLEFROMNAME) -> i32;
}

#[repr(C)]
pub struct UNICODE_STRING {
    pub Length: u16,
    pub MaximumLength: u16,
    pub Buffer: *mut u16,
}

#[repr(C)]
pub struct OBJECT_ATTRIBUTES {
    pub Length: u32,
    pub RootDirectory: HANDLE,
    pub ObjectName: *mut UNICODE_STRING,
    pub Attributes: u32,
    pub SecurityDescriptor: *mut c_void,
    pub SecurityQualityOfService: *mut c_void,
}

#[repr(C)]
pub struct D3DKMT_OPENNTHANDLEFROMNAME {
    pub dwDesiredAccess: u32,
    pub pObjAttrib: *mut OBJECT_ATTRIBUTES,
    pub hNtHandle: HANDLE,
}

pub const OBJ_CASE_INSENSITIVE: u32 = 0x40;

// DXGI and D3D11, called through their vtables (`d3d.rs`).

#[link(name = "dxgi")]
unsafe extern "system" {
    pub fn CreateDXGIFactory2(flags: u32, iid: *const GUID, factory: *mut *mut c_void) -> i32;
}

#[link(name = "d3d11")]
unsafe extern "system" {
    pub fn D3D11CreateDevice(
        adapter: *mut c_void,
        driver_type: i32,
        software: *mut c_void,
        flags: u32,
        feature_levels: *const i32,
        count: u32,
        sdk_version: u32,
        device: *mut *mut c_void,
        feature_level: *mut i32,
        context: *mut *mut c_void,
    ) -> i32;
}

/// `D3D11_TEXTURE2D_DESC`.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct D3D11_TEXTURE2D_DESC {
    pub Width: u32,
    pub Height: u32,
    pub MipLevels: u32,
    pub ArraySize: u32,
    pub Format: u32,
    pub SampleCount: u32,
    pub SampleQuality: u32,
    pub Usage: u32,
    pub BindFlags: u32,
    pub CPUAccessFlags: u32,
    pub MiscFlags: u32,
}

/// `D3D11_MAPPED_SUBRESOURCE`.
#[repr(C)]
pub struct D3D11_MAPPED_SUBRESOURCE {
    pub pData: *mut c_void,
    pub RowPitch: u32,
    pub DepthPitch: u32,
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
