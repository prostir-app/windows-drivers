//! `WAIT_EVENT`, frames in the shared textures, and the hardware cursor (INTERFACE.md,
//! sections 5 to 8), as the program uses them: a handle bound to a completion port,
//! two calls kept pending, the textures opened by name on a D3D11 device of their GPU.

use std::time::{Duration, Instant};

use prostir_driver_interface::display::{
    CURSOR_ALPHA, CURSOR_MASKED_COLOR, CURSOR_SHAPE_BUFFER, CURSOR_SHAPE_OUTPUT_MAX,
    CursorShapeReply, CursorShapeRequest, Event, IOCTL_CURSOR_SHAPE, IOCTL_WAIT_EVENT,
    TEXTURE_RING, WAIT_EVENT_MAX_PENDING, WAIT_EVENT_OUTPUT_MAX,
};
use prostir_driver_interface::{Luid, Message, Status};

use windows::Win32::Foundation::{HMODULE, LUID as AdapterLuid};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11Device1, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_SHARED_RESOURCE_READ,
    DXGI_SHARED_RESOURCE_WRITE, IDXGIAdapter, IDXGIFactory4, IDXGIKeyedMutex,
};
use windows::core::{Interface, PCWSTR};

mod gate;
mod raw;

use super::{Device, Report, encode, info, request, settle, target};
use crate::sys::*;

/// Bytes of one event.
const EVENT_BYTES: usize = 416;
/// How long to wait for a frame or an event that should come.
const WAIT: Duration = Duration::from_secs(10);

/// `DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE`.
const SHARED_ACCESS: u32 = DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0;

/// A failed call's `HRESULT`, in hex, as `open_texture` reads it back.
fn code(e: &windows::core::Error) -> String {
    format!("{:#x}", e.code().0)
}

/// A D3D11 device on one GPU, as the program makes it to open the textures.
struct D3d {
    device: ID3D11Device,
    device1: ID3D11Device1,
    context: ID3D11DeviceContext,
}

impl D3d {
    fn on(luid: Luid) -> Result<Self, String> {
        // SAFETY: no pointers; the factory comes back as a reference of its own.
        let factory = unsafe { CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)) }
            .map_err(|_| "no DXGI factory")?;
        let l = AdapterLuid {
            LowPart: luid.low,
            HighPart: luid.high,
        };
        // SAFETY: a live factory; the adapter comes back as a reference of its own.
        let adapter = unsafe { factory.EnumAdapterByLuid::<IDXGIAdapter>(l) }
            .map_err(|e| format!("no adapter with LUID {luid:?}: {}", code(&e)))?;
        let (mut device, mut context) = (None, None);
        // SAFETY: a live adapter (driver type unknown), BGRA support, out places that
        // live through the call.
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
        made.map_err(|e| format!("D3D11CreateDevice: {}", code(&e)))?;
        let device = device.ok_or("D3D11CreateDevice: no device")?;
        let context = context.ok_or("no context")?;
        let device1 = device
            .cast::<ID3D11Device1>()
            .map_err(|_| "no ID3D11Device1")?;
        Ok(Self {
            device,
            device1,
            context,
        })
    }

    /// Opens a texture by name, read and write, as INTERFACE.md, section 7, says.
    fn open(&self, name: &[u16]) -> Result<Shared, String> {
        // SAFETY: a live device and a zero-terminated name that lives through the call.
        let texture = unsafe {
            self.device1.OpenSharedResourceByName::<_, ID3D11Texture2D>(
                PCWSTR(name.as_ptr()),
                SHARED_ACCESS,
            )
        }
        .map_err(|e| format!("OpenSharedResourceByName: {}", code(&e)))?;
        Shared::new(texture)
    }

    /// The pixel at the middle of a texture: B, G, R, A. The texture must be acquired.
    fn middle(&self, shared: &Shared) -> Result<[u8; 4], String> {
        let desc = D3D11_TEXTURE2D_DESC {
            MipLevels: 1,
            ArraySize: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                ..shared.desc.SampleDesc
            },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0.cast_unsigned(),
            BindFlags: 0,
            MiscFlags: 0,
            ..shared.desc
        };
        let mut staging = None;
        // SAFETY: the device is live; `desc` and the out place live through the call.
        let made = unsafe {
            self.device
                .CreateTexture2D(&raw const desc, None, Some(&raw mut staging))
        };
        made.map_err(|e| format!("staging texture: {}", code(&e)))?;
        let staging: ID3D11Texture2D = staging.ok_or("staging texture: none")?;
        // SAFETY: two live textures of the same size and format, on this device.
        unsafe { self.context.CopyResource(&staging, &shared.texture) };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: a staging texture, mapped for reading; `mapped` lives through the call.
        let made = unsafe {
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped))
        };
        if made.is_err() || mapped.pData.is_null() {
            return Err(format!(
                "Map: {:#x}",
                made.map_or_else(|e| e.code().0, |()| 0)
            ));
        }
        let offset =
            (desc.Height / 2) as usize * mapped.RowPitch as usize + (desc.Width / 2) as usize * 4;
        let mut pixel = [0u8; 4];
        // SAFETY: the mapping holds `Height` rows of `RowPitch` bytes, and the offset is
        // inside it, four bytes from the end of the middle row at most.
        unsafe {
            core::ptr::copy_nonoverlapping(
                mapped.pData.cast::<u8>().add(offset),
                pixel.as_mut_ptr(),
                4,
            );
        }
        // SAFETY: mapped above, unmapped once.
        unsafe { self.context.Unmap(&staging, 0) };
        Ok(pixel)
    }
}

/// A texture of the ring, opened.
struct Shared {
    texture: ID3D11Texture2D,
    mutex: IDXGIKeyedMutex,
    desc: D3D11_TEXTURE2D_DESC,
}

impl Shared {
    fn new(texture: ID3D11Texture2D) -> Result<Self, String> {
        let mutex = texture
            .cast::<IDXGIKeyedMutex>()
            .map_err(|_| "no keyed mutex")?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: the texture is live; `desc` lives through the call.
        unsafe { texture.GetDesc(&raw mut desc) };
        Ok(Self {
            texture,
            mutex,
            desc,
        })
    }

    /// `AcquireSync` with a timeout of 0; its code, compared with `S_OK` by the caller.
    /// Called through its named vtable entry: the crate's method gives `Result<()>`, in
    /// which the success code `WAIT_TIMEOUT` looks like `S_OK`.
    fn acquire(&self, key: u64) -> i32 {
        let acquire = self.mutex.vtable().AcquireSync;
        // SAFETY: the `AcquireSync` entry of the object's own vtable, typed by the crate
        // from Windows' metadata, called on that live object; a timeout of 0 never blocks.
        unsafe { acquire(self.mutex.as_raw(), key, 0) }.0
    }

    fn release(&self, key: u64) -> i32 {
        // SAFETY: the mutex is live and acquired by this process.
        unsafe { self.mutex.ReleaseSync(key) }.map_or_else(|e| e.code().0, |()| 0)
    }
}

/// One pending `WAIT_EVENT`: its `OVERLAPPED` first, so the completion port's pointer
/// leads back to it.
#[repr(C)]
struct Pending {
    overlapped: OVERLAPPED,
    buffer: [u8; EVENT_BYTES],
}

/// A handle's events through a completion port, as the program gets them.
struct Events<'a> {
    device: &'a Device,
    port: HANDLE,
    /// Boxed, so that each stays where Windows writes it while the list changes.
    #[allow(clippy::vec_box, reason = "the addresses must not move")]
    pending: Vec<Box<Pending>>,
}

impl Drop for Events<'_> {
    fn drop(&mut self) {
        // The pending calls end when the handle closes; their buffers must outlive it,
        // so they are kept for good.
        for p in self.pending.drain(..) {
            Box::leak(p);
        }
        // SAFETY: the port is ours and closed once.
        unsafe { CloseHandle(self.port) };
    }
}

// SAFETY: the port and the device handle may be used from any thread; the pending
// calls' buffers are boxed and owned here.
unsafe impl Send for Events<'_> {}

impl<'a> Events<'a> {
    /// Binds the handle to a new completion port.
    fn bind(device: &'a Device) -> Result<Self, String> {
        // SAFETY: the device handle is open and overlapped; a new port.
        let port = unsafe { CreateIoCompletionPort(device.0, core::ptr::null_mut(), 1, 0) };
        if port.is_null() {
            // SAFETY: no arguments.
            return Err(format!("CreateIoCompletionPort: {}", unsafe {
                GetLastError()
            }));
        }
        Ok(Self {
            device,
            port,
            pending: Vec::new(),
        })
    }

    /// Sends one `WAIT_EVENT`; the Win32 error if it failed at once.
    fn post(&mut self) -> Result<(), u32> {
        let mut p = Box::new(Pending {
            overlapped: OVERLAPPED {
                Internal: 0,
                InternalHigh: 0,
                Offset: 0,
                OffsetHigh: 0,
                hEvent: core::ptr::null_mut(),
            },
            buffer: [0; EVENT_BYTES],
        });
        let mut written = 0u32;
        // SAFETY: the buffer and `OVERLAPPED` are boxed and kept until the call
        // completes through the port (or for good, see `Drop`).
        let ok = unsafe {
            DeviceIoControl(
                self.device.0,
                IOCTL_WAIT_EVENT,
                core::ptr::null(),
                0,
                p.buffer.as_mut_ptr().cast(),
                EVENT_BYTES as u32,
                &mut written,
                &mut p.overlapped,
            )
        };
        if ok == 0 {
            // SAFETY: no arguments.
            let error = unsafe { GetLastError() };
            if error != ERROR_IO_PENDING {
                return Err(error);
            }
        }
        self.pending.push(p);
        Ok(())
    }

    /// The next completed call within `timeout`: its event or its error. A new call
    /// is sent for each one that completes, so `keep` stay pending.
    fn next(&mut self, timeout: Duration, keep: bool) -> Option<Result<Event, u32>> {
        let mut transferred = 0u32;
        let mut key = 0usize;
        let mut overlapped: *mut OVERLAPPED = core::ptr::null_mut();
        // SAFETY: the port is ours; out pointers that live through the call.
        let ok = unsafe {
            GetQueuedCompletionStatus(
                self.port,
                &mut transferred,
                &mut key,
                &mut overlapped,
                timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32,
            )
        };
        if overlapped.is_null() {
            return None;
        }
        let error = if ok == 0 {
            // SAFETY: no arguments; read before any other call.
            unsafe { GetLastError() }
        } else {
            0
        };
        let at = self
            .pending
            .iter()
            .position(|p| core::ptr::eq(&p.overlapped, overlapped))?;
        let p = self.pending.swap_remove(at);
        if keep && error == 0 {
            let _ = self.post();
        }
        if error != 0 {
            return Some(Err(error));
        }
        Some(
            Event::decode(&p.buffer[..transferred as usize])
                .map(|(e, _)| e)
                .map_err(|_| u32::MAX),
        )
    }
}

/// A window over a monitor, in one colour, to draw a known frame.
struct Window {
    hwnd: HWND,
    brush: HANDLE,
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, w: usize, l: isize) -> isize {
    // SAFETY: the arguments Windows passed this window procedure.
    unsafe { DefWindowProcW(hwnd, message, w, l) }
}

impl Window {
    fn over(x: i32, y: i32, width: i32, height: i32, color: u32) -> Result<Self, String> {
        let class = super::wide("ProstirDisplayTestFrame");
        // SAFETY: a system cursor.
        let cursor = unsafe { LoadCursorW(core::ptr::null_mut(), IDC_ARROW) };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: core::ptr::null_mut(),
            hIcon: core::ptr::null_mut(),
            hCursor: cursor,
            hbrBackground: core::ptr::null_mut(),
            lpszMenuName: core::ptr::null(),
            lpszClassName: class.as_ptr(),
            hIconSm: core::ptr::null_mut(),
        };
        // SAFETY: a complete class description; registering it twice fails harmlessly.
        unsafe { RegisterClassExW(&wc) };
        // SAFETY: a colour.
        let brush = unsafe { CreateSolidBrush(color) };
        // SAFETY: the class registered above, a popup window with no parent.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class.as_ptr(),
                class.as_ptr(),
                WS_POPUP | WS_VISIBLE,
                x,
                y,
                width,
                height,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            )
        };
        if hwnd.is_null() {
            // SAFETY: no arguments.
            return Err(format!("CreateWindowExW: {}", unsafe { GetLastError() }));
        }
        let w = Self { hwnd, brush };
        w.paint(color);
        Ok(w)
    }

    /// Fills the window with `color` (a `COLORREF`, 0x00BBGGRR).
    fn paint(&self, color: u32) {
        // SAFETY: a colour.
        let brush = unsafe { CreateSolidBrush(color) };
        // SAFETY: our window, and a brush it keeps as its class background.
        let old = unsafe { SetClassLongPtrW(self.hwnd, GCLP_HBRBACKGROUND, brush as isize) };
        if old != 0 && old as HANDLE != self.brush {
            // SAFETY: a brush this window made before, no longer used.
            unsafe { DeleteObject(old as HANDLE) };
        }
        // SAFETY: our window; the whole of it is erased and painted again.
        unsafe { InvalidateRect(self.hwnd, core::ptr::null(), 1) };
        // SAFETY: our window.
        unsafe { UpdateWindow(self.hwnd) };
        pump();
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: our window and brush, each freed once.
        unsafe { DestroyWindow(self.hwnd) };
        // SAFETY: as above.
        unsafe { DeleteObject(self.brush) };
        pump();
    }
}

/// Handles this thread's window messages.
fn pump() {
    let mut msg = MSG {
        hwnd: core::ptr::null_mut(),
        message: 0,
        wParam: 0,
        lParam: 0,
        time: 0,
        pt: POINT::default(),
        lPrivate: 0,
    };
    // SAFETY: `msg` lives through the calls; any window of this thread.
    while unsafe { PeekMessageW(&mut msg, core::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
        // SAFETY: a message just taken.
        unsafe { TranslateMessage(&msg) };
        // SAFETY: as above.
        unsafe { DispatchMessageW(&msg) };
    }
}

/// `COLORREF` of red, green and blue.
const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

/// Whether a BGRA pixel is this `COLORREF`.
fn is(pixel: [u8; 4], color: u32) -> bool {
    let [b, g, r, _] = pixel;
    rgb(r, g, b) == color
}

/// `WAIT_EVENT`'s refusals and its pending calls.
pub(super) fn wait_event_calls(r: &mut Report, path: &str) -> Result<(), String> {
    let d = Device::open_path(path)?;
    r.refused(
        "wait event before VERSION",
        d.call(IOCTL_WAIT_EVENT, &[], &mut [0; EVENT_BYTES]),
        Status::InvalidDeviceState,
    );
    d.version().map_err(|e| format!("VERSION: {e}"))?;
    r.refused(
        "wait event, output of 415 bytes",
        d.call(IOCTL_WAIT_EVENT, &[], &mut [0; EVENT_BYTES - 1]),
        Status::BufferTooSmall,
    );
    r.refused(
        "wait event, output longer than its limit",
        d.call(
            IOCTL_WAIT_EVENT,
            &[],
            &mut vec![0; WAIT_EVENT_OUTPUT_MAX + 1],
        ),
        Status::InvalidParameter,
    );
    r.refused(
        "cursor shape, output longer than its limit",
        d.call(
            IOCTL_CURSOR_SHAPE,
            &encode(&CursorShapeRequest { monitor: 0, id: 1 }),
            &mut vec![0; CURSOR_SHAPE_OUTPUT_MAX + 1],
        ),
        Status::InvalidParameter,
    );
    let mut events = Events::bind(&d)?;
    let mut sent = 0;
    for _ in 0..WAIT_EVENT_MAX_PENDING {
        if events.post().is_ok() {
            sent += 1;
        }
    }
    r.check(
        "wait event: 8 calls pending",
        sent == WAIT_EVENT_MAX_PENDING,
        format!("{sent} sent"),
    );
    // Under UMDF a call is always pending first, so the refusal of the 9th may come
    // through the port.
    let ninth = match events.post() {
        Ok(()) => match events.next(Duration::from_millis(2000), false) {
            Some(Err(e)) => Err(e),
            other => Ok(format!("{other:?}")),
        },
        Err(e) => Err(e),
    };
    r.refused("wait event: the 9th", ninth, Status::QuotaExceeded);
    r.check(
        "wait event: the 8 stay pending",
        events.next(Duration::from_millis(500), false).is_none() && events.pending.len() == 8,
        format!("{} pending", events.pending.len()),
    );
    // Closing the handle ends them, as cancelled.
    let port = events.port;
    let pending = std::mem::take(&mut events.pending);
    // The port is closed after the handle, below.
    core::mem::forget(events);
    drop(d);
    let mut aborted = 0;
    for _ in 0..pending.len() {
        let mut transferred = 0u32;
        let mut key = 0usize;
        let mut overlapped: *mut OVERLAPPED = core::ptr::null_mut();
        // SAFETY: the port is ours; out pointers that live through the call.
        let ok = unsafe {
            GetQueuedCompletionStatus(port, &mut transferred, &mut key, &mut overlapped, 5000)
        };
        // SAFETY: no arguments.
        if ok == 0 && !overlapped.is_null() && unsafe { GetLastError() } == ERROR_OPERATION_ABORTED
        {
            aborted += 1;
        }
    }
    r.check(
        "wait event: closing the handle cancels the 8",
        aborted == pending.len(),
        format!("{aborted} of {} ended as cancelled", pending.len()),
    );
    // SAFETY: the port is ours, closed once; no call uses it now.
    unsafe { CloseHandle(port) };
    drop(pending);
    Ok(())
}

/// A frame drawn on a virtual monitor arrives in a shared texture; a frame is never
/// read while the driver writes it; a cursor move arrives as a position without a new
/// frame.
pub(super) fn frames_and_cursor(r: &mut Report, path: &str) -> Result<(), String> {
    // SAFETY: no pointers; the window and cursor positions are then in pixels.
    unsafe { SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2) };
    let d = Device::open_path(path)?;
    let v = d.version().map_err(|e| format!("VERSION: {e}"))?;
    r.check(
        "frames and the cursor offered",
        v.features & 0b11 == 0b11,
        format!("features {:#x}", v.features),
    );
    let mut events = Events::bind(&d)?;
    // The program keeps two calls pending; these two are sent from a thread that ends
    // at once.
    std::thread::scope(|s| {
        s.spawn(|| {
            let _ = events.post();
            let _ = events.post();
        });
    });
    let added = d
        .add(&request(9400, 1280, 720, 60_000, "Prostir Frame"))
        .map_err(|e| format!("ADD: {e}"))?;
    let id = added.monitor;
    settle(|| target(added.adapter_luid, added.target_id).is_some_and(|t| t.active.is_some()));
    let Some((w, h, _, x, y)) = target(added.adapter_luid, added.target_id).and_then(|t| t.active)
    else {
        info("frames: Windows did not put the monitor on the desktop; no frames to check");
        return Ok(());
    };
    info(format!("frames: the monitor is at ({x}, {y}), {w}x{h}"));

    // The first textures.
    let start = Instant::now();
    let mut textures = None;
    while textures.is_none() && start.elapsed() < WAIT {
        match events.next(Duration::from_millis(200), true) {
            Some(Ok(e @ Event::Textures { monitor, .. })) if monitor == id => textures = Some(e),
            Some(Ok(_)) | None => {}
            Some(Err(e)) => info(format!("frames: a WAIT_EVENT failed with {e}")),
        }
    }
    r.check(
        "textures: the event comes, on calls sent from a thread that ended",
        textures.is_some(),
        format!("{textures:?}")
            .chars()
            .take(160)
            .collect::<String>(),
    );
    let Some(Event::Textures {
        generation,
        format,
        adapter_luid,
        names,
        ..
    }) = textures
    else {
        return Ok(());
    };
    let named: Vec<String> = names.iter().map(|n| super::from_wide(n)).collect();
    r.check(
        "textures: B8G8R8A8_UNORM, named in Global\\ with a random part",
        format == 87
            && named
                .iter()
                .all(|n| n.starts_with("Global\\") && n.len() >= 7 + 16),
        format!("format {format}, generation {generation}, names {named:?}"),
    );
    let d3d = D3d::on(adapter_luid)?;
    let mut ring = Vec::new();
    for name in &names {
        match d3d.open(name) {
            Ok(s) => ring.push(s),
            Err(e) => info(format!("open {}: {e}", super::from_wide(name))),
        }
    }
    r.check(
        "textures open by name in the user's session (O8)",
        ring.len() == TEXTURE_RING,
        format!(
            "{} of 3 opened, {}x{}",
            ring.len(),
            ring.first().map_or(0, |s| s.desc.Width),
            ring.first().map_or(0, |s| s.desc.Height)
        ),
    );
    if ring.len() != TEXTURE_RING {
        return Ok(());
    }

    gate::closed_mid_copy(r, adapter_luid);

    // The mandatory label: a Medium integrity process of the user, without administrator
    // rights even where this test has them, opens a texture by name; a Low integrity one
    // cannot, not even for reading.
    let name = super::from_wide(&names[0]);
    let medium = open_in_child(MEDIUM_LABEL, adapter_luid, &name);
    r.check(
        "a texture opens by name in a Medium integrity process of the user, no administrator",
        medium == Ok(OPENED),
        format!("{medium:?}"),
    );
    let low = open_in_child(LOW_LABEL, adapter_luid, &name);
    r.check(
        "a Low integrity process of the user cannot open a texture, even for reading",
        low == Ok(DENIED),
        format!("{low:x?} (0 opened, c0000022 access denied)"),
    );

    // A frame drawn on the monitor arrives in a texture.
    let first = rgb(200, 40, 90);
    let window = Window::over(x, y, w as i32, h as i32, first)?;
    let seen = wait_for_color(&mut events, &d3d, &ring, id, generation, first, false);
    r.check(
        "a frame drawn on the monitor arrives in a shared texture",
        seen.is_some(),
        format!("{seen:?}"),
    );

    // Synchronisation: a texture the program holds is never written; frames go to the
    // others meanwhile. The next frame of the same colour is acquired and held.
    window.paint(rgb(201, 40, 90));
    window.paint(first);
    let held = wait_for_color(&mut events, &d3d, &ring, id, generation, first, true);
    if let Some((slot, number)) = held {
        let held = &ring[slot];
        let still = {
            let mut other_slots = 0;
            let mut into_held = 0;
            for color in [rgb(20, 180, 60), rgb(30, 60, 220), rgb(240, 220, 10)] {
                window.paint(color);
                let until = Instant::now() + Duration::from_millis(700);
                while Instant::now() < until {
                    pump();
                    if let Some(Ok(Event::Frame {
                        monitor, slot: s, ..
                    })) = events.next(Duration::from_millis(50), true)
                        && monitor == id
                    {
                        if s as usize == slot {
                            into_held += 1;
                        } else {
                            other_slots += 1;
                        }
                    }
                }
            }
            let pixel = d3d.middle(held);
            held.release(0);
            r.check(
                "a held texture gets no frame; the others do",
                into_held == 0 && other_slots > 0,
                format!("{into_held} frames into the held texture, {other_slots} into the others"),
            );
            pixel
        };
        r.check(
            "a held texture keeps its frame",
            still.as_ref().is_ok_and(|p| is(*p, first)),
            format!("frame {number} in texture {slot}: {still:?}"),
        );
        let last = rgb(240, 220, 10);
        window.paint(rgb(240, 220, 11));
        window.paint(last);
        let after = wait_for_color(&mut events, &d3d, &ring, id, generation, last, false);
        r.check(
            "released, the textures get new frames again",
            after.is_some(),
            format!("{after:?}"),
        );
    }

    // The cursor: a move gives a position, without a new frame.
    let quiet = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < quiet {
        pump();
        events.next(Duration::from_millis(50), true);
    }
    let (cx, cy) = (x + w as i32 / 2, y + h as i32 / 2);
    let mut cursors = Vec::new();
    let mut frames = 0;
    for (i, step) in [0, 40, 80].into_iter().enumerate() {
        // SAFETY: no pointers.
        unsafe { SetCursorPos(cx + step, cy + step) };
        let until = Instant::now() + Duration::from_millis(if i == 2 { 800 } else { 150 });
        while Instant::now() < until {
            pump();
            match events.next(Duration::from_millis(50), true) {
                Some(Ok(e @ Event::Cursor { monitor, .. })) if monitor == id => cursors.push(e),
                Some(Ok(Event::Frame { monitor, .. })) if monitor == id => frames += 1,
                _ => {}
            }
        }
    }
    let last = cursors.last().copied();
    let mut shown = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..CURSORINFO::default()
    };
    // SAFETY: `shown` is a CURSORINFO with its size set, alive for the call.
    let got = unsafe { GetCursorInfo(&mut shown) } != 0;
    if cursors.is_empty() && !(got && shown.flags & CURSOR_SHOWING != 0) {
        // Where Windows draws no cursor (as on a CI runner) there is none to hand
        // over.
        info(format_args!(
            "cursor: Windows shows no cursor here (flags {:#x}); not checked",
            shown.flags
        ));
        drop(window);
        r.check("frames: remove", d.remove(id).is_ok(), "");
        return Ok(());
    }
    r.check(
        "a cursor move arrives as a Cursor event",
        matches!(last, Some(Event::Cursor { visible: true, shape_id, .. }) if shape_id != 0),
        format!("{} events, last {last:?}", cursors.len()),
    );
    r.check(
        "a cursor move brings no new frame",
        frames == 0,
        format!("{frames} frames"),
    );
    if let Some(Event::Cursor {
        x: left,
        y: top,
        shape_id,
        ..
    }) = last
    {
        let mut out = vec![0u8; CURSOR_SHAPE_BUFFER];
        let asked = encode(&CursorShapeRequest {
            monitor: id,
            id: shape_id,
        });
        let got = d.call(IOCTL_CURSOR_SHAPE, &asked, &mut out);
        let shape = got.as_ref().ok().and_then(|&n| {
            CursorShapeReply::decode(&out[..n])
                .ok()
                .map(|(s, _)| (s, n))
        });
        r.check(
            "cursor shape: fetched by its id",
            shape.is_some_and(|(s, n)| {
                (s.kind == CURSOR_ALPHA || s.kind == CURSOR_MASKED_COLOR)
                    && s.width <= 256
                    && s.height <= 256
                    && n == 32 + (s.pitch * s.height) as usize
            }),
            format!("{shape:?}"),
        );
        if let Some((s, _)) = shape {
            // The image's top left plus the hot spot is where the cursor points.
            let (px, py) = (left + s.x_hot as i32 + x, top + s.y_hot as i32 + y);
            r.check(
                "cursor: the position and hot spot point where the cursor is",
                px.abs_diff(cx + 80) <= 1 && py.abs_diff(cy + 80) <= 1,
                format!("({px}, {py}), the cursor at ({}, {})", cx + 80, cy + 80),
            );
        }
        r.refused(
            "cursor shape, output one byte short",
            d.call(
                IOCTL_CURSOR_SHAPE,
                &asked,
                &mut out[..CURSOR_SHAPE_BUFFER - 1],
            ),
            Status::BufferTooSmall,
        );
        r.refused(
            "cursor shape, an id that is not current",
            d.call(
                IOCTL_CURSOR_SHAPE,
                &encode(&CursorShapeRequest {
                    monitor: id,
                    id: shape_id.wrapping_add(1000),
                }),
                &mut out,
            ),
            Status::NotFound,
        );
    }
    drop(window);
    r.check("frames: remove", d.remove(id).is_ok(), "");
    drop(ring);
    drop(d3d);
    drop(events);
    Ok(())
}

/// Waits for a frame of monitor `id` whose middle pixel is `color`; its texture and
/// number. Each frame is acquired with its number and a timeout of 0, read, and
/// released with 0, as the program does; one taken back by the driver is skipped.
/// With `hold`, the frame found stays acquired.
fn wait_for_color(
    events: &mut Events<'_>,
    d3d: &D3d,
    ring: &[Shared],
    id: u32,
    generation: u32,
    color: u32,
    hold: bool,
) -> Option<(usize, u64)> {
    let start = Instant::now();
    let mut last = None;
    while start.elapsed() < WAIT {
        pump();
        let Some(Ok(Event::Frame {
            monitor,
            generation: g,
            slot,
            number,
            ..
        })) = events.next(Duration::from_millis(100), true)
        else {
            continue;
        };
        if monitor != id || g != generation {
            continue;
        }
        let shared = ring.get(slot as usize)?;
        if shared.acquire(number) != 0 {
            // Taken back for a newer frame: skipped.
            continue;
        }
        let pixel = d3d.middle(shared);
        let found = pixel.as_ref().is_ok_and(|p| is(*p, color));
        if !(found && hold) {
            shared.release(0);
        }
        last = Some(pixel);
        if found {
            return Some((slot as usize, number));
        }
    }
    info(format!("frames: the last pixel read was {last:?}"));
    None
}

/// Exit codes of `open-texture`: 0 opened, else the `NTSTATUS` of the open by name, or
/// `OpenSharedResourceByName`'s HRESULT.
const OPENED: u32 = 0;
/// `STATUS_ACCESS_DENIED`.
const DENIED: u32 = 0xC000_0022;
/// No D3D11 device, or bad arguments.
const NO_DEVICE: u32 = 5;
/// The process has administrator rights, so what it can open proves nothing.
const ADMINISTRATOR: u32 = 6;

/// `prostir-display-test open-texture LOW HIGH NAME`: opens the texture `NAME` by name
/// for reading (the kernel's access check, `D3DKMTOpenNtHandleFromName`), then on the
/// GPU of that LUID, read and write, as the program would; the exit code says how it
/// went.
pub fn open_texture(low: &str, high: &str, name: &str) -> std::process::ExitCode {
    let status = open_by_name(name);
    let code = if administrator() {
        ADMINISTRATOR
    } else if status != 0 {
        status
    } else {
        match (low.parse(), high.parse()) {
            (Ok(low), Ok(high)) => match D3d::on(Luid { low, high }) {
                Ok(d3d) => match d3d.open(&super::wide(name)) {
                    Ok(_) => OPENED,
                    Err(e) => e
                        .rsplit("0x")
                        .next()
                        .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                        .unwrap_or(NO_DEVICE),
                },
                Err(_) => NO_DEVICE,
            },
            _ => NO_DEVICE,
        }
    };
    #[allow(
        clippy::cast_possible_wrap,
        reason = "a status as the exit code, read back as a u32"
    )]
    std::process::exit(code as i32)
}

/// Whether this process has the Administrators group enabled; `true` if Windows does not
/// say.
fn administrator() -> bool {
    let mut group = ADMINISTRATORS;
    let mut member = 1;
    // SAFETY: no token (this process's own is asked); the SID and `member` live through
    // the call.
    let asked = unsafe {
        CheckTokenMembership(
            core::ptr::null_mut(),
            group.as_mut_ptr().cast(),
            &mut member,
        )
    };
    asked == 0 || member != 0
}

/// Opens a texture's NT handle by its `Global\` name for reading only, and closes it;
/// the `NTSTATUS`. Reading only: without the label's no-read-up, a Low integrity
/// process would pass, since the default label refuses writing up alone.
fn open_by_name(name: &str) -> u32 {
    let Some(rest) = name.strip_prefix("Global\\") else {
        return NO_DEVICE;
    };
    let mut path: Vec<u16> = format!("\\BaseNamedObjects\\{rest}")
        .encode_utf16()
        .collect();
    let bytes = u16::try_from(path.len() * 2).unwrap_or(0);
    let mut string = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: path.as_mut_ptr(),
    };
    let mut attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: core::ptr::null_mut(),
        ObjectName: &mut string,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: core::ptr::null_mut(),
        SecurityQualityOfService: core::ptr::null_mut(),
    };
    let mut open = D3DKMT_OPENNTHANDLEFROMNAME {
        dwDesiredAccess: 0x8000_0000,
        pObjAttrib: &mut attributes,
        hNtHandle: core::ptr::null_mut(),
    };
    // SAFETY: the structure, its attributes, the name string and its buffer all live
    // through the call; DXGI_SHARED_RESOURCE_READ.
    let status = unsafe { D3DKMTOpenNtHandleFromName(&mut open) };
    if status >= 0 {
        drop(Owned(open.hNtHandle));
    }
    #[allow(clippy::cast_sign_loss, reason = "an NTSTATUS, read as its bits")]
    let bits = status as u32;
    bits
}

/// Runs `open-texture` in a child process of the same user, at the integrity level of
/// the mandatory label `level` (`MEDIUM_LABEL` or `LOW_LABEL`); its exit code. Medium is
/// set, and the Administrators group taken away, even where the test runs elevated (as
/// on the runner), so that the control child shows what a plain process of the user
/// gets.
fn open_in_child(level: [u8; 12], luid: Luid, name: &str) -> Result<u32, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let args = [
        "open-texture".to_string(),
        luid.low.to_string(),
        luid.high.to_string(),
        name.to_string(),
    ];
    let token = Token::at(level)?;
    let mut line = super::wide(&format!("\"{}\" {}", exe.display(), args.join(" ")));
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        lpReserved: core::ptr::null_mut(),
        lpDesktop: core::ptr::null_mut(),
        lpTitle: core::ptr::null_mut(),
        dwX: 0,
        dwY: 0,
        dwXSize: 0,
        dwYSize: 0,
        dwXCountChars: 0,
        dwYCountChars: 0,
        dwFillAttribute: 0,
        dwFlags: 0,
        wShowWindow: 0,
        cbReserved2: 0,
        lpReserved2: core::ptr::null_mut(),
        hStdInput: core::ptr::null_mut(),
        hStdOutput: core::ptr::null_mut(),
        hStdError: core::ptr::null_mut(),
    };
    let mut process = PROCESS_INFORMATION {
        hProcess: core::ptr::null_mut(),
        hThread: core::ptr::null_mut(),
        dwProcessId: 0,
        dwThreadId: 0,
    };
    // SAFETY: a primary token of this user, a writable zero-terminated command line,
    // and the structures, all living through the call.
    let made = unsafe {
        CreateProcessAsUserW(
            token.0,
            core::ptr::null(),
            line.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            0,
            CREATE_NO_WINDOW,
            core::ptr::null_mut(),
            core::ptr::null(),
            &startup,
            &mut process,
        )
    };
    if made == 0 {
        // SAFETY: no arguments.
        return Err(format!("CreateProcessAsUserW: error {}", unsafe {
            GetLastError()
        }));
    }
    let child = Owned(process.hProcess);
    drop(Owned(process.hThread));
    // SAFETY: the child's process handle, open.
    if unsafe { WaitForSingleObject(child.0, 30_000) } != 0 {
        // SAFETY: the child's process handle, open.
        unsafe { TerminateProcess(child.0, 1) };
        return Err("the child did not end in 30 s".to_string());
    }
    let mut code = 0;
    // SAFETY: the child's process handle, open; `code` lives through the call.
    if unsafe { GetExitCodeProcess(child.0, &mut code) } == 0 {
        return Err("no exit code".to_string());
    }
    Ok(code)
}

/// A handle closed when dropped.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a handle this owns, closed once, here.
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// A primary token of this process's user, without administrator rights.
struct Token(HANDLE);

impl Drop for Token {
    fn drop(&mut self) {
        // SAFETY: the token is this one's, closed once, here.
        unsafe { CloseHandle(self.0) };
    }
}

impl Token {
    /// This process's token as a normal user's (the Administrators group only denies), at
    /// the integrity level of `label`, which is not above this process's own. Windows'
    /// Safer API makes it: a child of an elevated process, given a token with that group
    /// merely disabled by `CreateRestrictedToken`, did not start.
    fn at(label: [u8; 12]) -> Result<Self, String> {
        let mut own = core::ptr::null_mut();
        // SAFETY: this process's pseudo handle; `own` lives through the call.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_FOR_CHILD, &mut own) } == 0 {
            return Err("OpenProcessToken failed".to_string());
        }
        let own = Owned(own);
        let mut level = core::ptr::null_mut();
        // SAFETY: Windows' own level of a normal user; `level` lives through the call.
        let opened = unsafe {
            SaferCreateLevel(
                SAFER_SCOPEID_USER,
                SAFER_LEVELID_NORMALUSER,
                SAFER_LEVEL_OPEN,
                &mut level,
                core::ptr::null_mut(),
            )
        };
        if opened == 0 {
            return Err("SaferCreateLevel failed".to_string());
        }
        let mut copy = core::ptr::null_mut();
        // SAFETY: the level just opened, an open primary token with TOKEN_DUPLICATE, and
        // `copy`, which lives through the call.
        let filtered = unsafe {
            SaferComputeTokenFromLevel(level, own.0, &mut copy, 0, core::ptr::null_mut())
        };
        // SAFETY: the level opened above, closed once.
        unsafe { SaferCloseLevel(level) };
        if filtered == 0 {
            return Err("SaferComputeTokenFromLevel failed".to_string());
        }
        let token = Self(copy);
        let mut sid = label;
        let label = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES {
                Sid: sid.as_mut_ptr().cast(),
                Attributes: SE_GROUP_INTEGRITY,
            },
        };
        // SAFETY: a token opened with TOKEN_ADJUST_DEFAULT; the label and its SID live
        // through the call.
        let set = unsafe {
            SetTokenInformation(
                token.0,
                TOKEN_INTEGRITY_LEVEL,
                (&raw const label).cast(),
                (size_of::<TOKEN_MANDATORY_LABEL>() + sid.len()) as u32,
            )
        };
        if set == 0 {
            return Err("SetTokenInformation failed".to_string());
        }
        Ok(token)
    }
}
