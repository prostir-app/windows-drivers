//! Draining a monitor's swap chain into shared textures, and its hardware cursor
//! (ARCHITECTURE.md, section 5; INTERFACE.md, sections 7 and 8).
//!
//! Windows gives each monitor on the desktop a swap chain, and the driver must take
//! every frame from it: a swap chain that is not drained stalls the desktop, and IddCx
//! ends the driver host when the driver refuses one. Each assigned swap chain gets a
//! thread of its own, which makes a D3D11 device on the GPU Windows renders on, gives
//! it to the swap chain, and takes and releases frames until it is told to stop. Each
//! frame is copied on the GPU into a texture of the monitor's ring of three, shared
//! with a named NT handle and a keyed mutex, and posted as a `Frame` event. The thread
//! never waits for the program: with no texture to take, the frame is dropped.
//!
//! D3D11 and DXGI are COM: the few methods used are called through their vtables, at
//! the places the Windows SDK's headers give them (`dxgi.h`, `dxgi1_2.h`, `dxgi1_4.h`,
//! `d3d11.h`).

use core::ffi::c_void;
use std::thread::JoinHandle;

use prostir_display_core::{
    Acquired, Begin, Frame, NewShape, Ring, SID_MAX, Sid, Slots, Textures, Written,
};
use prostir_driver_interface::Luid;
use prostir_driver_interface::display::{
    ADD_CURSOR_IN_FRAME, CURSOR_ALPHA, CURSOR_MASKED_COLOR, CURSOR_MAX_SIDE, TEXTURE_NAME_MAX,
    TEXTURE_RING,
};
use wdk_sys::windows::{
    AddAccessAllowedAce, AddMandatoryAce, CloseHandle, CreateEventW, InitializeAcl,
    InitializeSecurityDescriptor, SetEvent, SetSecurityDescriptorDacl, SetSecurityDescriptorSacl,
    WaitForMultipleObjects, WaitForSingleObject,
};
use wdk_sys::{
    ACL, ACL_REVISION, GUID, HANDLE, LUID, NT_SUCCESS, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR,
    SECURITY_DESCRIPTOR_REVISION, SYSTEM_MANDATORY_LABEL_NO_READ_UP,
    SYSTEM_MANDATORY_LABEL_NO_WRITE_UP, WDFDEVICE, call_unsafe_wdf_function_binding,
};

use crate::device::{self, ProstirDriver};
use crate::iddcx::{
    _IDDSTRUCTENUM, IDARG_IN_QUERY_HWCURSOR, IDARG_IN_SETSWAPCHAIN, IDARG_IN_SETUP_HWCURSOR,
    IDARG_IN_SWAPCHAINSETDEVICE, IDARG_OUT_QUERY_HWCURSOR, IDARG_OUT_QUERY_HWCURSOR2,
    IDARG_OUT_RELEASEANDACQUIREBUFFER, IDDCX_CURSOR_CAPS, IDDCX_CURSOR_SHAPE_INFO,
    IDDCX_CURSOR_SHAPE_TYPE, IDDCX_MONITOR, IDDCX_SWAPCHAIN, IDDCX_XOR_CURSOR_SUPPORT, MISSING,
    call_iddcx, structure_size,
};

/// `E_PENDING`: no new frame yet.
const E_PENDING: i32 = 0x8000_000A_u32 as i32;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 0x102;
/// `AcquireSync`'s success codes besides `S_OK` (INTERFACE.md, section 7, "Keys").
const HR_WAIT_TIMEOUT: i32 = 0x102;
const HR_WAIT_ABANDONED: i32 = 0x80;
/// The longest the thread waits before it looks at its stop event again.
const WAIT_MS: u32 = 100;
/// `D3D11_SDK_VERSION`.
const D3D11_SDK_VERSION: u32 = 7;
/// `D3D11_CREATE_DEVICE_BGRA_SUPPORT`.
const D3D11_CREATE_DEVICE_BGRA_SUPPORT: u32 = 0x20;
/// `D3D_DRIVER_TYPE_UNKNOWN`: the device is made on the adapter given.
const D3D_DRIVER_TYPE_UNKNOWN: i32 = 0;
/// `DXGI_FORMAT_B8G8R8A8_UNORM`: the textures' format in interface 1.0.
const FORMAT: u32 = 87;
/// `DXGI_FORMAT_B8G8R8A8_TYPELESS` and `_UNORM_SRGB`: a swap chain in these copies
/// into [`FORMAT`] as it is.
const FORMATS_COPIED: [u32; 3] = [FORMAT, 90, 91];
/// `D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET`.
const BIND: u32 = 0x8 | 0x20;
/// `D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX | D3D11_RESOURCE_MISC_SHARED_NTHANDLE`.
const MISC: u32 = 0x100 | 0x800;
/// `DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE`: what a texture's handle
/// is made with, and all its security descriptor grants the user.
const SHARED_ACCESS: u32 = 0x8000_0000 | 1;
/// The Medium mandatory label, `S-1-16-8192` (`SECURITY_MANDATORY_MEDIUM_RID`): revision
/// 1, one sub-authority, authority 16.
const MEDIUM_LABEL: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 16, 0x00, 0x20, 0, 0];
/// `BCRYPT_USE_SYSTEM_PREFERRED_RNG`.
const SYSTEM_RNG: u32 = 2;
/// Bytes of a cursor shape of [`CURSOR_MAX_SIDE`] by [`CURSOR_MAX_SIDE`], 32 bits a
/// pixel.
const SHAPE_BYTES: usize = (CURSOR_MAX_SIDE * CURSOR_MAX_SIDE * 4) as usize;

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> GUID {
    GUID {
        Data1: d1,
        Data2: d2,
        Data3: d3,
        Data4: d4,
    }
}

/// `IID_IDXGIFactory4`.
const IID_IDXGI_FACTORY4: GUID = guid(
    0x1BC6_EA02,
    0xEF36,
    0x464F,
    [0xBF, 0x0C, 0x21, 0xCA, 0x39, 0xE5, 0x16, 0x8A],
);
/// `IID_IDXGIAdapter`.
const IID_IDXGI_ADAPTER: GUID = guid(
    0x2411_E7E1,
    0x12AC,
    0x4CCF,
    [0xBD, 0x14, 0x97, 0x98, 0xE8, 0x53, 0x4D, 0xC0],
);
/// `IID_IDXGIDevice`.
const IID_IDXGI_DEVICE: GUID = guid(
    0x54EC_77FA,
    0x1377,
    0x44E6,
    [0x8C, 0x32, 0x88, 0xFD, 0x5F, 0x44, 0xC8, 0x4C],
);
/// `IID_IDXGIResource1`.
const IID_IDXGI_RESOURCE1: GUID = guid(
    0x3096_1379,
    0x4609,
    0x4A41,
    [0x99, 0x8E, 0x54, 0xFE, 0x56, 0x7E, 0xE0, 0xC1],
);
/// `IID_IDXGIKeyedMutex`.
const IID_IDXGI_KEYED_MUTEX: GUID = guid(
    0x9D8E_1289,
    0xD7B3,
    0x465F,
    [0x81, 0x26, 0x25, 0x0E, 0x34, 0x9A, 0xF8, 0x5D],
);
/// `IID_ID3D11Texture2D`.
const IID_ID3D11_TEXTURE2D: GUID = guid(
    0x6F15_AAF2,
    0xD208,
    0x4E89,
    [0x9A, 0xB4, 0x48, 0x95, 0x35, 0xD3, 0x4F, 0x9C],
);

/// `IUnknown::QueryInterface`, slot 0.
type QueryInterface = unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32;
/// `IUnknown::Release`, slot 2.
type Release = unsafe extern "system" fn(*mut c_void) -> u32;
/// `IDXGIFactory4::EnumAdapterByLuid`.
type EnumAdapterByLuid =
    unsafe extern "system" fn(*mut c_void, LUID, *const GUID, *mut *mut c_void) -> i32;
const ENUM_ADAPTER_BY_LUID: usize = 26;
/// `ID3D11Device::CreateTexture2D`.
type CreateTexture2D = unsafe extern "system" fn(
    *mut c_void,
    *const TextureDesc,
    *const c_void,
    *mut *mut c_void,
) -> i32;
const CREATE_TEXTURE2D: usize = 5;
/// `ID3D11DeviceContext::CopyResource`.
type CopyResource = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void);
const COPY_RESOURCE: usize = 47;
/// `ID3D11Texture2D::GetDesc`.
type GetDesc = unsafe extern "system" fn(*mut c_void, *mut TextureDesc);
const GET_DESC: usize = 10;
/// `IDXGIResource1::CreateSharedHandle`.
type CreateSharedHandle = unsafe extern "system" fn(
    *mut c_void,
    *const SECURITY_ATTRIBUTES,
    u32,
    *const u16,
    *mut HANDLE,
) -> i32;
const CREATE_SHARED_HANDLE: usize = 13;
/// `IDXGIKeyedMutex::AcquireSync`.
type AcquireSync = unsafe extern "system" fn(*mut c_void, u64, u32) -> i32;
const ACQUIRE_SYNC: usize = 8;
/// `IDXGIKeyedMutex::ReleaseSync`.
type ReleaseSync = unsafe extern "system" fn(*mut c_void, u64) -> i32;
const RELEASE_SYNC: usize = 9;

/// `D3D11_TEXTURE2D_DESC`.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
struct TextureDesc {
    width: u32,
    height: u32,
    mip_levels: u32,
    array_size: u32,
    format: u32,
    sample_count: u32,
    sample_quality: u32,
    usage: u32,
    bind_flags: u32,
    cpu_access_flags: u32,
    misc_flags: u32,
}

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

#[link(name = "bcrypt")]
unsafe extern "system" {
    fn BCryptGenRandom(algorithm: *mut c_void, buffer: *mut u8, size: u32, flags: u32) -> i32;
}

/// The method in slot `index` of a COM object's vtable, as a function of type `F`.
///
/// # Safety
///
/// `object` is a live COM object whose vtable has more than `index` slots, and slot
/// `index` has type `F`, a function pointer type.
unsafe fn method<F: Copy>(object: *mut c_void, index: usize) -> F {
    // SAFETY: a COM object starts with its vtable's address (the caller vouches for
    // the object).
    let vtable = unsafe { object.cast::<*const *const c_void>().read() };
    // SAFETY: the vtable has more than `index` slots (the caller vouches).
    let slot = unsafe { vtable.add(index).read() };
    // SAFETY: the slot holds a function of type `F` (the caller vouches), the size of
    // a pointer.
    unsafe { core::mem::transmute_copy::<*const c_void, F>(&slot) }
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
        let query: QueryInterface = unsafe { method(self.0, 0) };
        let mut out = core::ptr::null_mut();
        // SAFETY: the object is live; `iid` and `out` live through the call.
        let hr = unsafe { query(self.0, iid, &raw mut out) };
        if hr < 0 { None } else { Self::new(out) }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: slot 2 of every COM object is `Release`.
        let release: Release = unsafe { method(self.0, 2) };
        // SAFETY: this reference is ours and given back once, here.
        unsafe { release(self.0) };
    }
}

/// A D3D11 device and its immediate context, on one GPU.
struct Direct3D {
    device: Com,
    context: Com,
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
        let enumerate: EnumAdapterByLuid = unsafe { method(factory.0, ENUM_ADAPTER_BY_LUID) };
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
            context: Com::new(context)?,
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

/// Whose swap chain it is: the monitor in IddCx and in the driver's table.
#[derive(Clone, Copy)]
pub struct Owner {
    /// The driver's WDF device. It outlives the thread: the thread is joined when
    /// Windows takes the swap chain back, or when the monitor is destroyed, both before
    /// the device is.
    pub device: WDFDEVICE,
    /// The IddCx monitor.
    pub monitor: IDDCX_MONITOR,
    /// The driver's id of the monitor.
    pub id: u32,
    /// Its `ADD_*` bits.
    pub flags: u32,
}

// SAFETY: WDF and IddCx handles, used from any thread; see `Owner::device` for how long.
unsafe impl Send for Owner {}

/// The thread that drains one swap chain. Dropping it stops the thread and waits for
/// it.
pub struct Drain {
    stop: Shared<HANDLE>,
    thread: Option<JoinHandle<()>>,
}

impl Drain {
    /// Starts draining the swap chain of `IDARG_IN_SETSWAPCHAIN`. `None` if no thread
    /// could start; the swap chain is then deleted, so that Windows makes a new one.
    pub fn start(args: &IDARG_IN_SETSWAPCHAIN, owner: Owner) -> Option<Self> {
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
            .spawn(move || run(swap_chain, next, stop, luid, owner));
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
    owner: Owner,
) {
    let task: Vec<u16> = "Distribution\0".encode_utf16().collect();
    let mut index = 0u32;
    // SAFETY: a zero-terminated task name and an out index. MMCSS gives the thread a
    // higher priority when the CPU is busy.
    let mmcss = unsafe { AvSetMmThreadCharacteristicsW(task.as_ptr(), &raw mut index) };
    // SAFETY: the device outlives this thread (`Owner::device`).
    if let Some(driver) = unsafe { device::driver(owner.device) } {
        drain(driver, owner, swap_chain.0, next.0, stop.0, luid);
    }
    // Whatever ended the loop, the swap chain goes; Windows makes a new one if needed.
    delete(swap_chain.0);
    if !mmcss.is_null() {
        // SAFETY: the handle came from `AvSetMmThreadCharacteristicsW` on this thread.
        unsafe { AvRevertMmThreadCharacteristics(mmcss) };
    }
}

/// What became of one frame.
enum Copied {
    /// Into texture `slot`, as frame `number` of generation `generation`.
    Into {
        generation: u32,
        slot: usize,
        number: u64,
    },
    /// Not copied: no texture to take, or no textures.
    Dropped,
    /// The device was lost, or a keyed mutex abandoned: this swap chain is done.
    Lost,
}

fn drain(
    driver: &ProstirDriver,
    owner: Owner,
    swap_chain: IDDCX_SWAPCHAIN,
    next: HANDLE,
    stop: HANDLE,
    luid: LUID,
) {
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
    let mut cursor = if owner.flags & ADD_CURSOR_IN_FRAME == 0 {
        HardwareCursor::setup(owner.monitor)
    } else {
        None
    };
    let mut copier = Copier {
        luid: Luid {
            low: luid.LowPart,
            high: luid.HighPart,
        },
        set: None,
        failed: false,
    };
    let mut events = vec![next, stop];
    if let Some(c) = &cursor {
        events.push(c.event);
    }
    let count = u32::try_from(events.len()).unwrap_or(2);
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
            // SAFETY: open events, waited for at most `WAIT_MS`.
            let woke = unsafe { WaitForMultipleObjects(count, events.as_ptr(), 0, WAIT_MS) };
            match woke {
                WAIT_OBJECT_0 | WAIT_TIMEOUT => continue,
                2 => {
                    if let Some(c) = cursor.as_mut() {
                        c.query(driver, owner);
                    }
                    continue;
                }
                _ => break,
            }
        }
        if hr < 0 {
            // The swap chain is lost (a mode change, a GPU reset): Windows unassigns it.
            break;
        }
        // The driver holds a reference to the surface until it is given back, below.
        let surface = Com::new(buffer.MetaData.pSurface.cast());
        let copied = match &surface {
            Some(surface) => copier.copy(driver, owner.id, &d3d, surface),
            None => Copied::Dropped,
        };
        drop(surface);
        // SAFETY: the swap chain is this thread's, and a frame was acquired.
        let hr = unsafe { call_iddcx!(IddCxSwapChainFinishedProcessingFrame, swap_chain) };
        match copied {
            Copied::Into {
                generation,
                slot,
                number,
            } => driver.post_frame(
                owner.id,
                Frame {
                    generation,
                    slot: u32::try_from(slot).unwrap_or(0),
                    number,
                    qpc: buffer.MetaData.PresentDisplayQPCTime,
                },
            ),
            Copied::Dropped => {}
            Copied::Lost => break,
        }
        if let Some(c) = cursor.as_mut() {
            // SAFETY: an open event, not waited for.
            if unsafe { WaitForSingleObject(c.event, 0) } == WAIT_OBJECT_0 {
                c.query(driver, owner);
            }
        }
        // SAFETY: an open event, not waited for.
        if hr < 0 || unsafe { WaitForSingleObject(stop, 0) } == WAIT_OBJECT_0 {
            break;
        }
    }
}

/// One shared texture of the ring.
struct Texture {
    texture: Com,
    mutex: Com,
    /// The named NT handle: the name lives as long as a handle to it is open.
    handle: HANDLE,
}

impl Drop for Texture {
    fn drop(&mut self) {
        // SAFETY: the handle came from `CreateSharedHandle` and is closed once, here.
        unsafe { CloseHandle(self.handle) };
    }
}

/// A monitor's ring of textures, one generation.
struct Set {
    generation: u32,
    width: u32,
    height: u32,
    textures: Vec<Texture>,
    ring: Ring,
    /// The last frame number given.
    number: u64,
}

/// Copies frames into the monitor's textures.
struct Copier {
    luid: Luid,
    set: Option<Set>,
    /// Textures could not be made for this swap chain: frames are only drained.
    failed: bool,
}

impl Copier {
    fn copy(&mut self, driver: &ProstirDriver, id: u32, d3d: &Direct3D, surface: &Com) -> Copied {
        if self.failed {
            return Copied::Dropped;
        }
        let Some(source) = surface.query(&IID_ID3D11_TEXTURE2D) else {
            return Copied::Dropped;
        };
        let mut desc = TextureDesc::default();
        // SAFETY: an `ID3D11Texture2D` has `GetDesc` in that slot.
        let get: GetDesc = unsafe { method(source.0, GET_DESC) };
        // SAFETY: the texture is live; `desc` lives through the call.
        unsafe { get(source.0, &raw mut desc) };
        if !FORMATS_COPIED.contains(&desc.format) {
            return Copied::Dropped;
        }
        let stale = self
            .set
            .as_ref()
            .is_none_or(|s| (s.width, s.height) != (desc.width, desc.height));
        if stale {
            self.set = None;
            match make_set(driver, id, d3d, desc.width, desc.height) {
                Made::Set(set, names) => {
                    driver.post_textures(
                        id,
                        Textures {
                            generation: set.generation,
                            format: FORMAT,
                            adapter_luid: self.luid,
                            names,
                        },
                    );
                    self.set = Some(set);
                }
                // The gate is closed or the monitor is going: no set now, and a later
                // frame tries again if the gate opens.
                Made::Not => return Copied::Dropped,
                Made::Failed => {
                    self.failed = true;
                    return Copied::Dropped;
                }
            }
        }
        let Some(set) = self.set.as_mut() else {
            return Copied::Dropped;
        };
        let mut slots = Writing {
            textures: &set.textures,
            context: &d3d.context,
            source: &source,
        };
        match driver.write_frame(id, &mut set.ring, &mut set.number, &mut slots) {
            Written::Into { slot, number } => Copied::Into {
                generation: set.generation,
                slot,
                number,
            },
            Written::Dropped => Copied::Dropped,
            Written::Lost => Copied::Lost,
            // The session gate (INTERFACE.md, section 11): a program of a session that
            // left the console may still have the textures open. They are closed here,
            // a texture still acquired among them, which that program sees as
            // abandoned; a new set is made if the gate opens again.
            Written::GateClosed => {
                self.set = None;
                Copied::Dropped
            }
        }
    }
}

/// One frame's copy into a set's textures, for `core`'s `write_frame`.
struct Writing<'a> {
    textures: &'a [Texture],
    context: &'a Com,
    source: &'a Com,
}

impl Slots for Writing<'_> {
    fn acquire(&mut self, slot: usize, key: u64) -> Acquired {
        let Some(texture) = self.textures.get(slot) else {
            return Acquired::Busy;
        };
        // SAFETY: an `IDXGIKeyedMutex` has `AcquireSync` in that slot.
        let acquire: AcquireSync = unsafe { method(texture.mutex.0, ACQUIRE_SYNC) };
        // SAFETY: the keyed mutex is live; a timeout of 0 never blocks.
        let hr = unsafe { acquire(texture.mutex.0, key, 0) };
        match hr {
            0 => Acquired::Taken,
            // Checked by hand: `WAIT_TIMEOUT` and `WAIT_ABANDONED` are success codes.
            HR_WAIT_TIMEOUT => Acquired::Busy,
            HR_WAIT_ABANDONED => Acquired::Lost,
            hr if hr < 0 => Acquired::Lost,
            _ => Acquired::Busy,
        }
    }

    fn copy(&mut self, slot: usize) {
        let Some(texture) = self.textures.get(slot) else {
            return;
        };
        // SAFETY: an `ID3D11DeviceContext` has `CopyResource` in that slot.
        let copy: CopyResource = unsafe { method(self.context.0, COPY_RESOURCE) };
        // SAFETY: the immediate context of the device both textures are on (the swap
        // chain renders on it), used by this thread alone; the texture is acquired.
        unsafe { copy(self.context.0, texture.texture.0, self.source.0) };
    }

    fn release(&mut self, slot: usize, key: u64) -> bool {
        let Some(texture) = self.textures.get(slot) else {
            return false;
        };
        // SAFETY: an `IDXGIKeyedMutex` has `ReleaseSync` in that slot.
        let release: ReleaseSync = unsafe { method(texture.mutex.0, RELEASE_SYNC) };
        // SAFETY: the keyed mutex is live, and this thread acquired it.
        unsafe { release(texture.mutex.0, key) >= 0 }
    }
}

/// What [`make_set`] made.
#[allow(
    clippy::large_enum_variant,
    reason = "made once per set and taken apart at once, on the stack"
)]
enum Made {
    Set(Set, [[u16; TEXTURE_NAME_MAX]; TEXTURE_RING]),
    /// Nothing now: the session gate is closed, or the monitor is going.
    Not,
    /// The textures could not be made.
    Failed,
}

/// Makes a new ring of textures for monitor `id`, and their names.
fn make_set(driver: &ProstirDriver, id: u32, d3d: &Direct3D, width: u32, height: u32) -> Made {
    let (generation, user) = match driver.textures_begin(id) {
        Begin::Make { generation, user } => (generation, user),
        Begin::Gone | Begin::GateClosed => return Made::Not,
    };
    match make_textures(d3d, generation, &user, width, height) {
        Some((set, names)) => Made::Set(set, names),
        None => Made::Failed,
    }
}

/// The textures of a set, generation `generation`, for `user` alone.
fn make_textures(
    d3d: &Direct3D,
    generation: u32,
    user: &Sid,
    width: u32,
    height: u32,
) -> Option<(Set, [[u16; TEXTURE_NAME_MAX]; TEXTURE_RING])> {
    let security = Security::for_user(user)?;
    let desc = TextureDesc {
        width,
        height,
        mip_levels: 1,
        array_size: 1,
        format: FORMAT,
        sample_count: 1,
        sample_quality: 0,
        usage: 0,
        bind_flags: BIND,
        cpu_access_flags: 0,
        misc_flags: MISC,
    };
    let mut names = [[0u16; TEXTURE_NAME_MAX]; TEXTURE_RING];
    let mut textures = Vec::with_capacity(TEXTURE_RING);
    for name in &mut names {
        *name = random_name()?;
        let mut texture = core::ptr::null_mut();
        // SAFETY: an `ID3D11Device` has `CreateTexture2D` in that slot.
        let create: CreateTexture2D = unsafe { method(d3d.device.0, CREATE_TEXTURE2D) };
        // SAFETY: the device is live; `desc` and the out pointer live through the call;
        // no initial data.
        let hr = unsafe { create(d3d.device.0, &desc, core::ptr::null(), &raw mut texture) };
        if hr < 0 {
            return None;
        }
        let texture = Com::new(texture)?;
        let resource = texture.query(&IID_IDXGI_RESOURCE1)?;
        let mutex = texture.query(&IID_IDXGI_KEYED_MUTEX)?;
        let mut handle: HANDLE = core::ptr::null_mut();
        let attributes = security.attributes();
        // SAFETY: an `IDXGIResource1` has `CreateSharedHandle` in that slot.
        let share: CreateSharedHandle = unsafe { method(resource.0, CREATE_SHARED_HANDLE) };
        // SAFETY: the resource is live; the attributes (and the descriptor they point
        // to), the zero-terminated name and the out handle live through the call.
        let hr = unsafe {
            share(
                resource.0,
                &raw const attributes,
                SHARED_ACCESS,
                name.as_ptr(),
                &raw mut handle,
            )
        };
        if hr < 0 || handle.is_null() {
            return None;
        }
        textures.push(Texture {
            texture,
            mutex,
            handle,
        });
    }
    Some((
        Set {
            generation,
            width,
            height,
            textures,
            ring: Ring::default(),
            number: 0,
        },
        names,
    ))
}

/// `Global\Prostir-` and 128 random bits in hex, zero terminated: a name nobody can
/// guess or take first (INTERFACE.md, section 11).
fn random_name() -> Option<[u16; TEXTURE_NAME_MAX]> {
    let mut bytes = [0u8; 16];
    // SAFETY: a buffer of the size given; the system's generator needs no handle.
    let status =
        unsafe { BCryptGenRandom(core::ptr::null_mut(), bytes.as_mut_ptr(), 16, SYSTEM_RNG) };
    if !NT_SUCCESS(status) {
        return None;
    }
    let mut name = [0u16; TEXTURE_NAME_MAX];
    let hex = b"0123456789abcdef";
    let text = "Global\\Prostir-".encode_utf16().chain(
        bytes
            .iter()
            .flat_map(|b| [b >> 4, b & 0xF])
            .filter_map(|n| hex.get(usize::from(n)).map(|&c| u16::from(c))),
    );
    // The last unit stays zero.
    for (slot, unit) in name.iter_mut().take(TEXTURE_NAME_MAX - 1).zip(text) {
        *slot = unit;
    }
    Some(name)
}

/// A security descriptor that lets in one user alone: the handle's user, from its
/// token, with read and write of the shared resource only, and a Medium mandatory label
/// that keeps out a process of that user at a lower integrity level, for reading too
/// (INTERFACE.md, section 11; the owner's decision on #10).
struct Security {
    descriptor: Box<SECURITY_DESCRIPTOR>,
    /// The DACL that `descriptor` points to: 8 bytes of header, one ACE of 8 bytes and
    /// the SID, in `u32` units for its alignment.
    _dacl: Box<[u32; 24]>,
    /// The SACL: 8 bytes of header, the label ACE of 8 bytes and its SID of 12.
    _sacl: Box<[u32; 8]>,
}

impl Security {
    fn for_user(user: &Sid) -> Option<Self> {
        let mut sid = [0u8; SID_MAX];
        sid.get_mut(..user.as_bytes().len())?
            .copy_from_slice(user.as_bytes());
        let mut dacl = Box::new([0u32; 24]);
        let size = u32::try_from(size_of_val(&*dacl)).ok()?;
        let dacl_ptr = dacl.as_mut_ptr().cast::<ACL>();
        // SAFETY: a writable, aligned buffer of `size` bytes, made into an empty ACL.
        if unsafe { InitializeAcl(dacl_ptr, size, ACL_REVISION) } == 0 {
            return None;
        }
        // SAFETY: the ACL above, with room for one ACE and a SID of `SID_MAX` bytes; the
        // SID is copied into the ACE.
        if unsafe {
            AddAccessAllowedAce(
                dacl_ptr,
                ACL_REVISION,
                SHARED_ACCESS,
                sid.as_mut_ptr().cast(),
            )
        } == 0
        {
            return None;
        }
        let mut label = MEDIUM_LABEL;
        let mut sacl = Box::new([0u32; 8]);
        let size = u32::try_from(size_of_val(&*sacl)).ok()?;
        let sacl_ptr = sacl.as_mut_ptr().cast::<ACL>();
        // SAFETY: a writable, aligned buffer of `size` bytes, made into an empty ACL.
        if unsafe { InitializeAcl(sacl_ptr, size, ACL_REVISION) } == 0 {
            return None;
        }
        // SAFETY: the ACL above, with room for the label ACE and its 12-byte SID, which
        // is copied into the ACE.
        if unsafe {
            AddMandatoryAce(
                sacl_ptr,
                ACL_REVISION,
                0,
                SYSTEM_MANDATORY_LABEL_NO_WRITE_UP | SYSTEM_MANDATORY_LABEL_NO_READ_UP,
                label.as_mut_ptr().cast(),
            )
        } == 0
        {
            return None;
        }
        // SAFETY: an all-zero `SECURITY_DESCRIPTOR` is a valid value to initialise.
        let mut descriptor: Box<SECURITY_DESCRIPTOR> = Box::new(unsafe { core::mem::zeroed() });
        let pointer = (&raw mut *descriptor).cast::<c_void>();
        // SAFETY: a writable descriptor, made absolute and empty.
        if unsafe { InitializeSecurityDescriptor(pointer, SECURITY_DESCRIPTOR_REVISION) } == 0 {
            return None;
        }
        // SAFETY: the descriptor above, and the DACL, which lives as long as it does
        // (both in `Self`, boxed so they do not move).
        if unsafe { SetSecurityDescriptorDacl(pointer, 1, dacl_ptr, 0) } == 0 {
            return None;
        }
        // SAFETY: the descriptor above, and the SACL, which lives as long as it does
        // (both in `Self`, boxed so they do not move).
        if unsafe { SetSecurityDescriptorSacl(pointer, 1, sacl_ptr, 0) } == 0 {
            return None;
        }
        Some(Self {
            descriptor,
            _dacl: dacl,
            _sacl: sacl,
        })
    }

    /// The attributes for `CreateSharedHandle`; valid while `self` lives.
    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(0),
            lpSecurityDescriptor: (&raw const *self.descriptor).cast_mut().cast(),
            bInheritHandle: 0,
        }
    }
}

/// The monitor's hardware cursor (INTERFACE.md, section 8).
struct HardwareCursor {
    monitor: IDDCX_MONITOR,
    /// Signalled by IddCx when the cursor moved or changed.
    event: HANDLE,
    /// The last shape id IddCx gave.
    last: u32,
    /// Room for the largest shape.
    buffer: Vec<u8>,
}

impl Drop for HardwareCursor {
    fn drop(&mut self) {
        // SAFETY: the event is ours and closed once, here; IddCx stops using it when
        // the swap chain goes, and this is dropped as the swap chain's thread ends.
        unsafe { CloseHandle(self.event) };
    }
}

impl HardwareCursor {
    /// Asks Windows for a hardware cursor on the monitor
    /// (`IddCxMonitorSetupHardwareCursor`); `None` if it refuses, and Windows then draws
    /// the cursor into the frames.
    fn setup(monitor: IDDCX_MONITOR) -> Option<Self> {
        let size = structure_size::<IDDCX_CURSOR_CAPS>(_IDDSTRUCTENUM::INDEX_IDDCX_CURSOR_CAPS)?;
        // SAFETY: a new auto-reset event, not signalled, unnamed.
        let event = unsafe { CreateEventW(core::ptr::null_mut(), 0, 0, core::ptr::null()) };
        if event.is_null() {
            return None;
        }
        let cursor = Self {
            monitor,
            event,
            last: 0,
            buffer: vec![0; SHAPE_BYTES],
        };
        let args = IDARG_IN_SETUP_HWCURSOR {
            CursorInfo: IDDCX_CURSOR_CAPS {
                Size: size,
                ColorXorCursorSupport: IDDCX_XOR_CURSOR_SUPPORT::IDDCX_XOR_CURSOR_SUPPORT_FULL,
                AlphaCursorSupport: 1,
                MaxX: CURSOR_MAX_SIDE,
                MaxY: CURSOR_MAX_SIDE,
            },
            hNewCursorDataAvailable: event,
        };
        // SAFETY: the monitor has a swap chain (this is its thread); `args` lives
        // through the call.
        let status = unsafe { call_iddcx!(IddCxMonitorSetupHardwareCursor, monitor, &args) };
        NT_SUCCESS(status).then_some(cursor)
    }

    /// Reads the cursor from IddCx and posts a `Cursor` event, with the shape if it is
    /// new.
    fn query(&mut self, driver: &ProstirDriver, owner: Owner) {
        let args = IDARG_IN_QUERY_HWCURSOR {
            LastShapeId: self.last,
            ShapeBufferSizeInBytes: u32::try_from(self.buffer.len()).unwrap_or(0),
            pShapeBuffer: self.buffer.as_mut_ptr(),
        };
        let mut out = IDARG_OUT_QUERY_HWCURSOR2::default();
        // SAFETY: the monitor's cursor was set up; `args`, the buffer it points to and
        // `out` live through the call.
        let mut status = unsafe {
            call_iddcx!(
                IddCxMonitorQueryHardwareCursor2,
                self.monitor,
                &args,
                &mut out
            )
        };
        if status == MISSING {
            let mut old = IDARG_OUT_QUERY_HWCURSOR::default();
            // SAFETY: as above, with the first version's output.
            status = unsafe {
                call_iddcx!(
                    IddCxMonitorQueryHardwareCursor,
                    self.monitor,
                    &args,
                    &mut old
                )
            };
            out.IsCursorVisible = old.IsCursorVisible;
            out.X = old.X;
            out.Y = old.Y;
            out.IsCursorShapeUpdated = old.IsCursorShapeUpdated;
            out.CursorShapeInfo = old.CursorShapeInfo;
        }
        if !NT_SUCCESS(status) {
            return;
        }
        let info: &IDDCX_CURSOR_SHAPE_INFO = &out.CursorShapeInfo;
        let shape = if out.IsCursorShapeUpdated == 0 {
            None
        } else {
            self.last = info.ShapeId;
            // IddCx's shape types by name; their numbers are not the interface's.
            let kind = match info.CursorType {
                IDDCX_CURSOR_SHAPE_TYPE::IDDCX_CURSOR_SHAPE_TYPE_ALPHA => Some(CURSOR_ALPHA),
                IDDCX_CURSOR_SHAPE_TYPE::IDDCX_CURSOR_SHAPE_TYPE_MASKED_COLOR => {
                    Some(CURSOR_MASKED_COLOR)
                }
                _ => None,
            };
            kind.map(|kind| NewShape {
                kind,
                width: info.Width,
                height: info.Height,
                pitch: info.Pitch,
                x_hot: info.XHot,
                y_hot: info.YHot,
                pixels: &self.buffer,
            })
        };
        driver.post_cursor(
            owner.id,
            out.X,
            out.Y,
            out.IsCursorVisible != 0,
            shape.as_ref(),
        );
    }
}
