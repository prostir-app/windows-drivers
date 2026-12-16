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
//! D3D11 and DXGI are COM, called through the typed interfaces of Microsoft's `windows`
//! crate (`ID3D11Device`, `IDXGIKeyedMutex`, ...): a method by its name, a reference
//! released when its value is dropped. `AcquireSync` alone is called through its named
//! vtable entry, for its code (see [`acquire_sync`]).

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
    ACL, ACL_REVISION, HANDLE, LUID, NT_SUCCESS, SECURITY_DESCRIPTOR, SECURITY_DESCRIPTOR_REVISION,
    SYSTEM_MANDATORY_LABEL_NO_READ_UP, SYSTEM_MANDATORY_LABEL_NO_WRITE_UP, WDFDEVICE,
    call_unsafe_wdf_function_binding,
};
use windows::Win32::Foundation::{HMODULE, LUID as AdapterLuid};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX, D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_TYPELESS, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_SHARED_RESOURCE_READ,
    DXGI_SHARED_RESOURCE_WRITE, IDXGIAdapter, IDXGIDevice, IDXGIFactory4, IDXGIKeyedMutex,
    IDXGIResource, IDXGIResource1,
};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::core::{BOOL, HRESULT, Interface, PCWSTR};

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
const HR_WAIT_TIMEOUT: HRESULT = HRESULT(0x102);
const HR_WAIT_ABANDONED: HRESULT = HRESULT(0x80);
/// The longest the thread waits before it looks at its stop event again.
const WAIT_MS: u32 = 100;
/// The textures' format in interface 1.0.
const FORMAT: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;
/// A swap chain in these formats copies into [`FORMAT`] as it is.
const FORMATS_COPIED: [DXGI_FORMAT; 3] = [
    FORMAT,
    DXGI_FORMAT_B8G8R8A8_TYPELESS,
    DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
];
/// What the textures are bound as.
const BIND: u32 = (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0).cast_unsigned();
/// Shared with an NT handle and a keyed mutex.
const MISC: u32 = (D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0)
    .cast_unsigned();
/// `DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE`: what a texture's handle
/// is made with, and all its security descriptor grants the user.
const SHARED_ACCESS: u32 = DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0;
/// The Medium mandatory label, `S-1-16-8192` (`SECURITY_MANDATORY_MEDIUM_RID`): revision
/// 1, one sub-authority, authority 16.
const MEDIUM_LABEL: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 16, 0x00, 0x20, 0, 0];
/// `BCRYPT_USE_SYSTEM_PREFERRED_RNG`.
const SYSTEM_RNG: u32 = 2;
/// Bytes of a cursor shape of [`CURSOR_MAX_SIDE`] by [`CURSOR_MAX_SIDE`], 32 bits a
/// pixel.
const SHAPE_BYTES: usize = (CURSOR_MAX_SIDE * CURSOR_MAX_SIDE * 4) as usize;

#[link(name = "avrt")]
unsafe extern "system" {
    fn AvSetMmThreadCharacteristicsW(task: *const u16, index: *mut u32) -> HANDLE;
    fn AvRevertMmThreadCharacteristics(handle: HANDLE) -> i32;
}

#[link(name = "bcrypt")]
unsafe extern "system" {
    fn BCryptGenRandom(algorithm: *mut c_void, buffer: *mut u8, size: u32, flags: u32) -> i32;
}

/// `IDXGIKeyedMutex::AcquireSync`, with the code it returns. The crate's method gives
/// `Result<()>`, in which the success codes `WAIT_TIMEOUT` and `WAIT_ABANDONED` look
/// like `S_OK`; the key rules need the three apart.
fn acquire_sync(mutex: &IDXGIKeyedMutex, key: u64, timeout: u32) -> HRESULT {
    let acquire = mutex.vtable().AcquireSync;
    // SAFETY: the `AcquireSync` entry of the object's own vtable, typed by the crate from
    // Windows' metadata, called on that live object, as the crate's method calls it.
    unsafe { acquire(mutex.as_raw(), key, timeout) }
}

/// A D3D11 device and its immediate context, on one GPU.
struct Direct3D {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
}

impl Direct3D {
    /// A device on the adapter with this LUID.
    fn new(luid: LUID) -> Option<Self> {
        // SAFETY: no pointers; the factory comes back as a reference of its own.
        let factory = unsafe { CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)) };
        let factory = factory.ok()?;
        let luid = AdapterLuid {
            LowPart: luid.LowPart,
            HighPart: luid.HighPart,
        };
        // SAFETY: a live factory; the adapter comes back as a reference of its own.
        let adapter = unsafe { factory.EnumAdapterByLuid::<IDXGIAdapter>(luid) }.ok()?;
        let (mut device, mut context) = (None, None);
        // SAFETY: a live adapter, no software module or feature level list, and out
        // places that live through the call.
        let made = unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&raw mut device),
                None,
                Some(&raw mut context),
            )
        };
        made.ok()?;
        Some(Self {
            device: device?,
            context: context?,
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
    let Ok(dxgi) = d3d.device.cast::<IDXGIDevice>() else {
        return;
    };
    let args = IDARG_IN_SWAPCHAINSETDEVICE {
        pDevice: dxgi.as_raw().cast(),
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
        let surface = buffer.MetaData.pSurface.cast::<c_void>();
        let surface = (!surface.is_null()).then(|| {
            // SAFETY: IddCx hands over one reference to the frame's `IDXGIResource`,
            // which is the driver's to release, as Microsoft's sample does.
            unsafe { IDXGIResource::from_raw(surface) }
        });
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
    texture: ID3D11Texture2D,
    mutex: IDXGIKeyedMutex,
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
    fn copy(
        &mut self,
        driver: &ProstirDriver,
        id: u32,
        d3d: &Direct3D,
        surface: &IDXGIResource,
    ) -> Copied {
        if self.failed {
            return Copied::Dropped;
        }
        let Ok(source) = surface.cast::<ID3D11Texture2D>() else {
            return Copied::Dropped;
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: the texture is live; `desc` lives through the call.
        unsafe { source.GetDesc(&raw mut desc) };
        if !FORMATS_COPIED.contains(&desc.Format) {
            return Copied::Dropped;
        }
        let stale = self
            .set
            .as_ref()
            .is_none_or(|s| (s.width, s.height) != (desc.Width, desc.Height));
        if stale {
            self.set = None;
            match make_set(driver, id, d3d, desc.Width, desc.Height) {
                Made::Set(set, names) => {
                    driver.post_textures(
                        id,
                        Textures {
                            generation: set.generation,
                            format: FORMAT.0.cast_unsigned(),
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
    context: &'a ID3D11DeviceContext,
    source: &'a ID3D11Texture2D,
}

impl Slots for Writing<'_> {
    fn acquire(&mut self, slot: usize, key: u64) -> Acquired {
        let Some(texture) = self.textures.get(slot) else {
            return Acquired::Busy;
        };
        // A timeout of 0 never blocks.
        match acquire_sync(&texture.mutex, key, 0) {
            HRESULT(0) => Acquired::Taken,
            // Checked by hand: `WAIT_TIMEOUT` and `WAIT_ABANDONED` are success codes.
            HR_WAIT_TIMEOUT => Acquired::Busy,
            HR_WAIT_ABANDONED => Acquired::Lost,
            hr if hr.is_err() => Acquired::Lost,
            _ => Acquired::Busy,
        }
    }

    fn copy(&mut self, slot: usize) {
        let Some(texture) = self.textures.get(slot) else {
            return;
        };
        // SAFETY: the immediate context of the device both textures are on (the swap
        // chain renders on it), used by this thread alone; the texture is acquired.
        unsafe { self.context.CopyResource(&texture.texture, self.source) };
    }

    fn release(&mut self, slot: usize, key: u64) -> bool {
        let Some(texture) = self.textures.get(slot) else {
            return false;
        };
        // SAFETY: the keyed mutex is live, and this thread acquired it.
        unsafe { texture.mutex.ReleaseSync(key) }.is_ok()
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
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: FORMAT,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: BIND,
        CPUAccessFlags: 0,
        MiscFlags: MISC,
    };
    let mut names = [[0u16; TEXTURE_NAME_MAX]; TEXTURE_RING];
    let mut textures = Vec::with_capacity(TEXTURE_RING);
    for name in &mut names {
        *name = random_name()?;
        let mut texture = None;
        // SAFETY: the device is live; `desc` and the out place live through the call; no
        // initial data.
        let made = unsafe {
            d3d.device
                .CreateTexture2D(&raw const desc, None, Some(&raw mut texture))
        };
        made.ok()?;
        let texture = texture?;
        let resource = texture.cast::<IDXGIResource1>().ok()?;
        let mutex = texture.cast::<IDXGIKeyedMutex>().ok()?;
        let attributes = security.attributes();
        // SAFETY: the resource is live; the attributes (and the descriptor they point
        // to) and the zero-terminated name live through the call.
        let handle = unsafe {
            resource.CreateSharedHandle(
                Some(&raw const attributes),
                SHARED_ACCESS,
                PCWSTR(name.as_ptr()),
            )
        };
        let handle = handle.ok()?.0;
        if handle.is_null() {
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
            bInheritHandle: BOOL(0),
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
