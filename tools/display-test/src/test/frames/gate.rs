//! What is left in a texture when the session gate closes while a frame is copied into
//! it (ARCHITECTURE.md, section 5). The driver then overwrites the texture and closes
//! it still acquired. The console cannot be made to change in the middle of a copy, so
//! this plays the driver's part on a device of its own, with the driver's own overwrite,
//! and reads the texture as a program that keeps none of the rules would.

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX,
    D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SUBRESOURCE_DATA, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIResource1;

use super::raw::Raw;
use super::*;

#[path = "../../../../../drivers/display/src/wipe.rs"]
mod wipe;

const WIDTH: u32 = 1280;
/// Not a multiple of the 64 rows the overwrite writes at a time, so that its last, shorter
/// strip is checked too.
const HEIGHT: u32 = 720;
const PIXELS: usize = (WIDTH * HEIGHT) as usize;
/// The frame's colour, B, G, R, A.
const FRAME: [u8; 4] = [20, 250, 10, 255];
/// `AcquireSync`'s `WAIT_ABANDONED` and `WAIT_TIMEOUT`.
const ABANDONED: i32 = 0x80;
const TIMEOUT: i32 = 0x102;

/// How many pixels of a whole texture are the frame's, and how many are zeros.
#[derive(Debug, PartialEq, Eq)]
struct Seen {
    frame: usize,
    zero: usize,
}

impl Seen {
    fn of(pixels: &[[u8; 4]]) -> Self {
        let count = |color| pixels.iter().filter(|&&p| p == color).count();
        Self {
            frame: count(FRAME),
            zero: count([0; 4]),
        }
    }
}

/// The whole frame, and nothing of it.
const ALL: Seen = Seen {
    frame: PIXELS,
    zero: 0,
};
const NOTHING: Seen = Seen {
    frame: 0,
    zero: PIXELS,
};

/// What readers that keep none of the rules see.
#[derive(Debug)]
struct Left {
    /// D3D12, which does not ask the keyed mutex, while the writer still holds it.
    held: Seen,
    /// The same after the writer's device is gone.
    gone: Seen,
    /// `AcquireSync`'s code on D3D11 then,
    code: i32,
    /// and the middle pixel D3D11 reads, whatever the code.
    acquired: [u8; 4],
}

/// Copies a frame into a shared texture, overwrites it if `wiped`, and closes the
/// texture and its device with the mutex still held; what the readers find.
fn left(luid: Luid, wiped: bool) -> Result<Left, String> {
    let writer = D3d::on(luid)?;
    let plain = D3D11_TEXTURE2D_DESC {
        Width: WIDTH,
        Height: HEIGHT,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0).cast_unsigned(),
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let pixels = FRAME.repeat(PIXELS);
    let data = D3D11_SUBRESOURCE_DATA {
        pSysMem: pixels.as_ptr().cast(),
        SysMemPitch: WIDTH * 4,
        SysMemSlicePitch: 0,
    };
    let frame = texture(&writer, &plain, Some(&data))?;
    let desc = D3D11_TEXTURE2D_DESC {
        MiscFlags: (D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0
            | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0)
            .cast_unsigned(),
        ..plain
    };
    let shared = texture(&writer, &desc, None)?;
    let resource = shared.cast::<IDXGIResource1>().map_err(|e| code(&e))?;
    let mutex = shared.cast::<IDXGIKeyedMutex>().map_err(|e| code(&e))?;
    // SAFETY: a live resource; no attributes and no name.
    let handle = unsafe { resource.CreateSharedHandle(None, SHARED_ACCESS, PCWSTR::null()) }
        .map_err(|e| format!("CreateSharedHandle: {}", code(&e)))?;
    drop(resource);
    let mut raw = Raw::on(luid)?;
    let reader = D3d::on(luid)?;
    let raw_texture = raw.open(handle);
    let opened = open(&reader, handle);
    // SAFETY: the handle is ours, closed once; what was opened from it stays open.
    let _ = unsafe { CloseHandle(handle) };
    let (raw_texture, opened) = (raw_texture?, opened?);

    let written = Shared {
        texture: shared,
        mutex,
        desc,
    };
    if written.acquire(0) != 0 {
        return Err("the writer could not acquire a new texture".to_string());
    }
    // SAFETY: two live textures of one size and format, on the writer's device; the
    // shared one is acquired.
    unsafe { writer.context.CopyResource(&written.texture, &frame) };
    if wiped {
        wipe::wipe(&writer.device, &writer.context, &written.texture);
    } else {
        // Reading it back waits for the copy.
        writer.middle(&written)?;
    }
    let held = Seen::of(&raw.pixels(&raw_texture)?);
    drop((written, frame, writer));
    let mut acquired = TIMEOUT;
    settle(|| {
        acquired = opened.acquire(0);
        acquired != TIMEOUT
    });
    Ok(Left {
        held,
        gone: Seen::of(&raw.pixels(&raw_texture)?),
        code: acquired,
        acquired: reader.middle(&opened)?,
    })
}

fn texture(
    d3d: &D3d,
    desc: &D3D11_TEXTURE2D_DESC,
    data: Option<&D3D11_SUBRESOURCE_DATA>,
) -> Result<ID3D11Texture2D, String> {
    let mut texture = None;
    // SAFETY: a live device; `desc`, the data (a whole texture's rows) and the out place
    // live through the call.
    unsafe {
        d3d.device
            .CreateTexture2D(desc, data.map(core::ptr::from_ref), Some(&raw mut texture))
    }
    .map_err(|e| format!("CreateTexture2D: {}", code(&e)))?;
    texture.ok_or_else(|| "CreateTexture2D: none".to_string())
}

fn open(d3d: &D3d, handle: HANDLE) -> Result<Shared, String> {
    // SAFETY: a live device and the caller's open handle.
    let texture = unsafe { d3d.device1.OpenSharedResource1::<ID3D11Texture2D>(handle) }
        .map_err(|e| format!("OpenSharedResource1: {}", code(&e)))?;
    Shared::new(texture)
}

/// A frame copied as the session gate closed cannot be read, not even by a program that
/// ignores `WAIT_ABANDONED` or never asks the keyed mutex.
pub(super) fn closed_mid_copy(r: &mut Report, luid: Luid) {
    // Without the overwrite the raw reader sees the frame: it can tell.
    let control = left(luid, false);
    r.check(
        "gate, control: a reader that skips the keyed mutex sees a frame left in a texture",
        control
            .as_ref()
            .is_ok_and(|l| l.held == ALL && l.gone == ALL),
        format!("{control:?}"),
    );
    let wiped = left(luid, true);
    r.check(
        "gate: overwritten, a reader that skips the keyed mutex finds nothing",
        wiped
            .as_ref()
            .is_ok_and(|l| l.held == NOTHING && l.gone == NOTHING),
        format!("{wiped:?}"),
    );
    // This one does not prove the overwrite: D3D11 gives no frame after WAIT_ABANDONED
    // without it either, as the control's values show. It records that D3D11 behaves so;
    // the check above, through D3D12, is the proof.
    r.check(
        "gate: overwritten, a reader that ignores WAIT_ABANDONED finds nothing",
        wiped
            .as_ref()
            .is_ok_and(|l| l.code == ABANDONED && l.acquired != FRAME),
        format!("{wiped:?}"),
    );
}
