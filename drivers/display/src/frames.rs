//! Draining a monitor's swap chain (ARCHITECTURE.md, section 5).
//!
//! Windows gives each monitor on the desktop a swap chain, and the driver must take
//! every frame from it: a swap chain that is not drained stalls the desktop, and IddCx
//! ends the driver host when the driver refuses one. Each assigned swap chain gets a
//! thread of its own, which makes a D3D11 device on the GPU Windows renders on, gives
//! it to the swap chain, and takes and releases frames until it is told to stop.
//!
//! For now a frame is released untouched. TODO(#4): copy it into a texture of the
//! monitor's ring and send `Textures` and `Frame` events.
//!
//! D3D11 and DXGI are COM: the few methods used are called through their vtables, at
//! the places the Windows SDK's headers give them (`dxgi1_4.h`, `d3d11.h`).

use core::ffi::c_void;
use std::thread::JoinHandle;

use wdk_sys::windows::{
    CloseHandle, CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use wdk_sys::{GUID, HANDLE, LUID, call_unsafe_wdf_function_binding};

use crate::iddcx::{
    IDARG_IN_SETSWAPCHAIN, IDARG_IN_SWAPCHAINSETDEVICE, IDARG_OUT_RELEASEANDACQUIREBUFFER,
    IDDCX_SWAPCHAIN, call_iddcx,
};

/// `E_PENDING`: no new frame yet.
const E_PENDING: i32 = 0x8000_000A_u32 as i32;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 0x102;
/// The longest the thread waits before it looks at its stop event again.
const WAIT_MS: u32 = 100;
/// `D3D11_SDK_VERSION`.
const D3D11_SDK_VERSION: u32 = 7;
/// `D3D11_CREATE_DEVICE_BGRA_SUPPORT`.
const D3D11_CREATE_DEVICE_BGRA_SUPPORT: u32 = 0x20;
/// `D3D_DRIVER_TYPE_UNKNOWN`: the device is made on the adapter given.
const D3D_DRIVER_TYPE_UNKNOWN: i32 = 0;

/// `IID_IDXGIFactory4`, `{1bc6ea02-ef36-464f-bf0c-21ca39e5168a}`.
const IID_IDXGI_FACTORY4: GUID = GUID {
    Data1: 0x1BC6_EA02,
    Data2: 0xEF36,
    Data3: 0x464F,
    Data4: [0xBF, 0x0C, 0x21, 0xCA, 0x39, 0xE5, 0x16, 0x8A],
};
/// `IID_IDXGIAdapter`, `{2411e7e1-12ac-4ccf-bd14-9798e8534dc0}`.
const IID_IDXGI_ADAPTER: GUID = GUID {
    Data1: 0x2411_E7E1,
    Data2: 0x12AC,
    Data3: 0x4CCF,
    Data4: [0xBD, 0x14, 0x97, 0x98, 0xE8, 0x53, 0x4D, 0xC0],
};
/// `IID_IDXGIDevice`, `{54ec77fa-1377-44e6-8c32-88fd5f44c84c}`.
const IID_IDXGI_DEVICE: GUID = GUID {
    Data1: 0x54EC_77FA,
    Data2: 0x1377,
    Data3: 0x44E6,
    Data4: [0x8C, 0x32, 0x88, 0xFD, 0x5F, 0x44, 0xC8, 0x4C],
};

/// `IUnknown::QueryInterface`, slot 0.
type QueryInterface = unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32;
/// `IUnknown::Release`, slot 2.
type Release = unsafe extern "system" fn(*mut c_void) -> u32;
/// `IDXGIFactory4::EnumAdapterByLuid`, slot 26: after `IUnknown` (3), `IDXGIObject`
/// (4), `IDXGIFactory` (5), `IDXGIFactory1` (2), `IDXGIFactory2` (11) and
/// `IDXGIFactory3` (1).
type EnumAdapterByLuid =
    unsafe extern "system" fn(*mut c_void, LUID, *const GUID, *mut *mut c_void) -> i32;
const ENUM_ADAPTER_BY_LUID: usize = 26;

#[link(name = "dxgi")]
unsafe extern "system" {
    fn CreateDXGIFactory2(flags: u32, iid: *const GUID, factory: *mut *mut c_void) -> i32;
}

#[link(name = "d3d11")]
unsafe extern "system" {
    fn D3D11CreateDevice(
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

#[link(name = "avrt")]
unsafe extern "system" {
    fn AvSetMmThreadCharacteristicsW(task: *const u16, index: *mut u32) -> HANDLE;
    fn AvRevertMmThreadCharacteristics(handle: HANDLE) -> i32;
}

/// The method in slot `index` of a COM object's vtable.
///
/// # Safety
///
/// `object` is a live COM object whose vtable has more than `index` slots.
unsafe fn method(object: *mut c_void, index: usize) -> *const c_void {
    // SAFETY: a COM object starts with its vtable's address (the caller vouches for
    // the object).
    let vtable = unsafe { object.cast::<*const *const c_void>().read() };
    // SAFETY: the vtable has more than `index` slots (the caller vouches).
    unsafe { vtable.add(index).read() }
}

/// One reference to a COM object, released when dropped.
struct Com(*mut c_void);

impl Com {
    /// Takes over a reference; `None` for null.
    fn new(object: *mut c_void) -> Option<Self> {
        (!object.is_null()).then_some(Self(object))
    }

    /// The object's interface `iid`, if it has it.
    fn query(&self, iid: &GUID) -> Option<Self> {
        // SAFETY: slot 0 of every COM object is `QueryInterface`.
        let query = unsafe { method(self.0, 0) };
        // SAFETY: slot 0 has the type of `IUnknown::QueryInterface`.
        let query = unsafe { core::mem::transmute::<*const c_void, QueryInterface>(query) };
        let mut out = core::ptr::null_mut();
        // SAFETY: the object is live; `iid` and `out` live through the call.
        let hr = unsafe { query(self.0, iid, &raw mut out) };
        if hr < 0 { None } else { Self::new(out) }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: slot 2 of every COM object is `Release`.
        let release = unsafe { method(self.0, 2) };
        // SAFETY: slot 2 has the type of `IUnknown::Release`.
        let release = unsafe { core::mem::transmute::<*const c_void, Release>(release) };
        // SAFETY: this reference is ours and given back once, here.
        unsafe { release(self.0) };
    }
}

/// A D3D11 device and its immediate context, on one GPU.
struct Direct3D {
    device: Com,
    /// For the copies of #4.
    _context: Com,
}

impl Direct3D {
    /// A device on the adapter with this LUID.
    fn new(luid: LUID) -> Option<Self> {
        let mut factory = core::ptr::null_mut();
        // SAFETY: an IID and an out pointer that live through the call.
        let hr = unsafe { CreateDXGIFactory2(0, &IID_IDXGI_FACTORY4, &raw mut factory) };
        if hr < 0 {
            return None;
        }
        let factory = Com::new(factory)?;
        // SAFETY: the factory is an `IDXGIFactory4`, which has `EnumAdapterByLuid` in
        // that slot.
        let enumerate = unsafe { method(factory.0, ENUM_ADAPTER_BY_LUID) };
        // SAFETY: the slot has the type of `IDXGIFactory4::EnumAdapterByLuid`.
        let enumerate =
            unsafe { core::mem::transmute::<*const c_void, EnumAdapterByLuid>(enumerate) };
        let mut adapter = core::ptr::null_mut();
        // SAFETY: the factory is live; the IID and out pointer live through the call.
        let hr = unsafe { enumerate(factory.0, luid, &IID_IDXGI_ADAPTER, &raw mut adapter) };
        if hr < 0 {
            return None;
        }
        let adapter = Com::new(adapter)?;
        let (mut device, mut context) = (core::ptr::null_mut(), core::ptr::null_mut());
        // SAFETY: a live adapter, no software module or feature level list, and out
        // pointers that live through the call.
        let hr = unsafe {
            D3D11CreateDevice(
                adapter.0,
                D3D_DRIVER_TYPE_UNKNOWN,
                core::ptr::null_mut(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                core::ptr::null(),
                0,
                D3D11_SDK_VERSION,
                &raw mut device,
                core::ptr::null_mut(),
                &raw mut context,
            )
        };
        if hr < 0 {
            return None;
        }
        Some(Self {
            device: Com::new(device)?,
            _context: Com::new(context)?,
        })
    }
}

/// A handle or IddCx object that the swap chain's thread uses.
#[derive(Clone, Copy)]
struct Shared<T>(T);

// SAFETY: an event handle may be used from any thread.
unsafe impl Send for Shared<HANDLE> {}
// SAFETY: IddCx's swap chain may be used from any thread; the thread that drains it is
// the only one that calls IddCx with it.
unsafe impl Send for Shared<IDDCX_SWAPCHAIN> {}

/// The thread that drains one swap chain. Dropping it stops the thread and waits for
/// it.
pub struct Drain {
    stop: Shared<HANDLE>,
    thread: Option<JoinHandle<()>>,
}

impl Drain {
    /// Starts draining the swap chain of `IDARG_IN_SETSWAPCHAIN`. `None` if no thread
    /// could start; the swap chain is then deleted, so that Windows makes a new one.
    pub fn start(args: &IDARG_IN_SETSWAPCHAIN) -> Option<Self> {
        let swap_chain = Shared(args.hSwapChain);
        let next = Shared(args.hNextSurfaceAvailable);
        let luid = args.RenderAdapterLuid;
        // SAFETY: a new manual-reset event, not signalled, unnamed.
        let stop = unsafe { CreateEventW(core::ptr::null_mut(), 1, 0, core::ptr::null()) };
        if stop.is_null() {
            delete(swap_chain.0);
            return None;
        }
        let stop = Shared(stop);
        let thread = std::thread::Builder::new()
            .name("prostir swap chain".into())
            .spawn(move || run(swap_chain, next, stop, luid));
        match thread {
            Ok(thread) => Some(Self {
                stop,
                thread: Some(thread),
            }),
            Err(_) => {
                // SAFETY: the event is ours, and no thread uses it.
                unsafe { CloseHandle(stop.0) };
                delete(swap_chain.0);
                None
            }
        }
    }
}

impl Drop for Drain {
    fn drop(&mut self) {
        // SAFETY: the event is ours and open until below.
        unsafe { SetEvent(self.stop.0) };
        if let Some(thread) = self.thread.take() {
            // The thread looks at the event at least every `WAIT_MS`.
            let _ = thread.join();
        }
        // SAFETY: the event is ours, and the thread that used it has ended.
        unsafe { CloseHandle(self.stop.0) };
    }
}

/// Deletes a swap chain: Windows makes a new one if the monitor still needs it.
fn delete(swap_chain: IDDCX_SWAPCHAIN) {
    // SAFETY: the swap chain is the one IddCx assigned, deleted once.
    unsafe { call_unsafe_wdf_function_binding!(WdfObjectDelete, swap_chain.cast()) };
}

/// The thread's body, as in Microsoft's IddCx sample.
fn run(
    swap_chain: Shared<IDDCX_SWAPCHAIN>,
    next: Shared<HANDLE>,
    stop: Shared<HANDLE>,
    luid: LUID,
) {
    let task: Vec<u16> = "Distribution\0".encode_utf16().collect();
    let mut index = 0u32;
    // SAFETY: a zero-terminated task name and an out index. MMCSS gives the thread a
    // higher priority when the CPU is busy.
    let mmcss = unsafe { AvSetMmThreadCharacteristicsW(task.as_ptr(), &raw mut index) };
    drain(swap_chain.0, next.0, stop.0, luid);
    // Whatever ended the loop, the swap chain goes; Windows makes a new one if needed.
    delete(swap_chain.0);
    if !mmcss.is_null() {
        // SAFETY: the handle came from `AvSetMmThreadCharacteristicsW` on this thread.
        unsafe { AvRevertMmThreadCharacteristics(mmcss) };
    }
}

fn drain(swap_chain: IDDCX_SWAPCHAIN, next: HANDLE, stop: HANDLE, luid: LUID) {
    let Some(d3d) = Direct3D::new(luid) else {
        return;
    };
    let Some(dxgi) = d3d.device.query(&IID_IDXGI_DEVICE) else {
        return;
    };
    let args = IDARG_IN_SWAPCHAINSETDEVICE {
        pDevice: dxgi.0.cast(),
    };
    // SAFETY: the swap chain is this thread's; `args` lives through the call.
    let hr = unsafe { call_iddcx!(IddCxSwapChainSetDevice, swap_chain, &args) };
    if hr < 0 {
        return;
    }
    let events = [next, stop];
    loop {
        let mut buffer = IDARG_OUT_RELEASEANDACQUIREBUFFER::default();
        // SAFETY: the swap chain is this thread's, with its device set.
        let hr = unsafe {
            call_iddcx!(
                IddCxSwapChainReleaseAndAcquireBuffer,
                swap_chain,
                &mut buffer
            )
        };
        if hr == E_PENDING {
            // SAFETY: two open events, waited for at most `WAIT_MS`.
            let woke = unsafe { WaitForMultipleObjects(2, events.as_ptr(), 0, WAIT_MS) };
            match woke {
                WAIT_OBJECT_0 | WAIT_TIMEOUT => continue,
                _ => break,
            }
        }
        if hr < 0 {
            // The swap chain is lost (a mode change, a GPU reset): Windows unassigns it.
            break;
        }
        // The driver holds a reference to the surface: given back now. TODO(#4): copy
        // it first.
        drop(Com::new(buffer.MetaData.pSurface.cast()));
        // SAFETY: the swap chain is this thread's, and a frame was acquired.
        let hr = unsafe { call_iddcx!(IddCxSwapChainFinishedProcessingFrame, swap_chain) };
        // SAFETY: an open event, not waited for.
        if hr < 0 || unsafe { WaitForSingleObject(stop, 0) } == WAIT_OBJECT_0 {
            break;
        }
    }
}
