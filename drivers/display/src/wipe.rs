//! Overwriting a texture whose frame must not be read (ARCHITECTURE.md, section 5).
//!
//! A file of its own, on the `windows` crate alone: `prostir-display-test` compiles it
//! too, so that the hardware test checks the code the driver runs.

use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_TEXTURE2D_DESC, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::core::BOOL;

/// The longest [`wipe`] waits for the GPU: as long as a frame thread waits for anything.
const WAIT: Duration = Duration::from_millis(100);
/// Rows written at a time, so that the zeros take little memory.
const ROWS: u32 = 64;

/// Writes zeros over `texture`, of 4 bytes a pixel and one level, which `context`'s
/// device holds, and waits until the GPU has done so, at most [`WAIT`].
///
/// The zeros are written as data, not with a clear: a GPU may note a clear beside the
/// texture and leave its memory as it was, which a reader on another device might see.
///
/// If the time runs out, the write is still queued behind the copy it covers, and runs
/// when the GPU gets to it. On a removed device nothing can be written, and the calls
/// return at once.
pub fn wipe(device: &ID3D11Device, context: &ID3D11DeviceContext, texture: &ID3D11Texture2D) {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: the texture is live; `desc` lives through the call.
    unsafe { texture.GetDesc(&raw mut desc) };
    let pitch = desc.Width.saturating_mul(4);
    let zeros = vec![0u8; pitch.saturating_mul(ROWS) as usize];
    for top in (0..desc.Height).step_by(ROWS as usize) {
        let rows = D3D11_BOX {
            left: 0,
            top,
            front: 0,
            right: desc.Width,
            bottom: desc.Height.min(top.saturating_add(ROWS)),
            back: 1,
        };
        // SAFETY: a live texture of the context's device; the box is inside it and at
        // most `ROWS` rows of `pitch` bytes, which `zeros` holds.
        unsafe {
            context.UpdateSubresource(
                texture,
                0,
                Some(&raw const rows),
                zeros.as_ptr().cast(),
                pitch,
                0,
            );
        }
    }
    finish(device, context);
}

/// Sends the context's commands to the GPU and waits until they have run, at most
/// [`WAIT`].
fn finish(device: &ID3D11Device, context: &ID3D11DeviceContext) {
    let desc = D3D11_QUERY_DESC {
        Query: D3D11_QUERY_EVENT,
        MiscFlags: 0,
    };
    let mut query = None;
    // SAFETY: the device is live; `desc` and the out place live through the call.
    let made = unsafe { device.CreateQuery(&raw const desc, Some(&raw mut query)) };
    let query = made.ok().and(query);
    if let Some(query) = &query {
        // SAFETY: a live query of this context's device.
        unsafe { context.End(query) };
    }
    // SAFETY: a live context. The commands go to the GPU even with no query to wait on.
    unsafe { context.Flush() };
    let Some(query) = &query else { return };
    let start = Instant::now();
    while start.elapsed() < WAIT {
        let mut done = BOOL(0);
        // SAFETY: an ended query of this context's device, whose data is one `BOOL`;
        // `done` lives through the call.
        let got = unsafe {
            context.GetData(
                query,
                Some((&raw mut done).cast()),
                size_of::<BOOL>() as u32,
                0,
            )
        };
        // "Not yet" is a success code too, and leaves `done` as it was. An error is a
        // removed device: there is nothing to wait for.
        if got.is_err() || done.as_bool() {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}
