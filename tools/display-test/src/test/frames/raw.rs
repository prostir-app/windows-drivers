//! A reader that does not ask the keyed mutex: D3D12, which opens the same NT handle and
//! leaves the mutex to its caller. D3D11 checks it: a copy from a texture that is not
//! acquired gives zeros. A program that means to read a texture it may not is modelled
//! by this one.

use core::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use prostir_driver_interface::Luid;
use windows::Win32::Foundation::{HANDLE, LUID};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4,
};
use windows::core::Interface;

/// A D3D12 device with one command list.
pub(super) struct Raw {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    value: u64,
}

/// A texture opened on it, and a buffer to read it back through.
pub(super) struct RawTexture {
    texture: ID3D12Resource,
    back: ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
}

fn code(what: &str) -> impl Fn(windows::core::Error) -> String + '_ {
    move |e| format!("{what}: {:#x}", e.code().0)
}

impl Raw {
    pub(super) fn on(luid: Luid) -> Result<Self, String> {
        // SAFETY: no pointers; the factory comes back as a reference of its own.
        let factory = unsafe { CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)) }
            .map_err(code("no DXGI factory"))?;
        let luid = LUID {
            LowPart: luid.low,
            HighPart: luid.high,
        };
        // SAFETY: a live factory; the adapter comes back as a reference of its own.
        let adapter = unsafe { factory.EnumAdapterByLuid::<IDXGIAdapter>(luid) }
            .map_err(code("no adapter"))?;
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: a live adapter and an out place that lives through the call.
        unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &raw mut device) }
            .map_err(code("D3D12CreateDevice"))?;
        let device = device.ok_or("D3D12CreateDevice: no device")?;
        let desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        };
        // SAFETY: a live device; `desc` lives through the call.
        let queue = unsafe { device.CreateCommandQueue::<ID3D12CommandQueue>(&raw const desc) }
            .map_err(code("CreateCommandQueue"))?;
        // SAFETY: a live device.
        let allocator = unsafe {
            device.CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT)
        }
        .map_err(code("CreateCommandAllocator"))?;
        // SAFETY: a live device and allocator, no pipeline state.
        let list = unsafe {
            device.CreateCommandList::<_, _, ID3D12GraphicsCommandList>(
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                &allocator,
                None,
            )
        }
        .map_err(code("CreateCommandList"))?;
        // SAFETY: the list was just made, open.
        unsafe { list.Close() }.map_err(code("Close"))?;
        // SAFETY: a live device.
        let fence = unsafe { device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }
            .map_err(code("CreateFence"))?;
        Ok(Self {
            device,
            queue,
            allocator,
            list,
            fence,
            value: 0,
        })
    }

    /// Opens a texture by its NT handle.
    pub(super) fn open(&self, handle: HANDLE) -> Result<RawTexture, String> {
        let mut texture: Option<ID3D12Resource> = None;
        // SAFETY: the caller's open handle, and an out place that lives through the call.
        unsafe { self.device.OpenSharedHandle(handle, &raw mut texture) }
            .map_err(code("OpenSharedHandle"))?;
        let texture = texture.ok_or("OpenSharedHandle: no resource")?;
        // SAFETY: a live resource.
        let desc = unsafe { texture.GetDesc() };
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut bytes = 0u64;
        // SAFETY: a live device; `desc` and the out places live through the call.
        unsafe {
            self.device.GetCopyableFootprints(
                &raw const desc,
                0,
                1,
                0,
                Some(&raw mut footprint),
                None,
                None,
                Some(&raw mut bytes),
            );
        }
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let buffer = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut back: Option<ID3D12Resource> = None;
        // SAFETY: a live device; the descriptions and the out place live through the call.
        unsafe {
            self.device.CreateCommittedResource(
                &raw const heap,
                D3D12_HEAP_FLAG_NONE,
                &raw const buffer,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &raw mut back,
            )
        }
        .map_err(code("readback buffer"))?;
        Ok(RawTexture {
            texture,
            back: back.ok_or("readback buffer: none")?,
            footprint,
        })
    }

    /// Every pixel of the texture, B, G, R, A, row by row, whoever holds its mutex.
    pub(super) fn pixels(&mut self, t: &RawTexture) -> Result<Vec<[u8; 4]>, String> {
        // SAFETY: the last list made with this allocator has run (waited for below).
        unsafe { self.allocator.Reset() }.map_err(code("allocator"))?;
        // SAFETY: the list is closed, and its allocator was just reset.
        unsafe { self.list.Reset(&self.allocator, None) }.map_err(code("list"))?;
        let mut to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(t.back.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: t.footprint,
            },
        };
        let mut from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(t.texture.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        // SAFETY: an open list; the two locations name live resources of this device, and
        // the buffer was made for this footprint.
        unsafe {
            self.list
                .CopyTextureRegion(&raw const to, 0, 0, 0, &raw const from, None);
        }
        // SAFETY: set above, dropped once, here.
        unsafe { ManuallyDrop::drop(&mut to.pResource) };
        // SAFETY: as above.
        unsafe { ManuallyDrop::drop(&mut from.pResource) };
        // SAFETY: the list is open.
        unsafe { self.list.Close() }.map_err(code("Close"))?;
        let list = self
            .list
            .cast::<ID3D12CommandList>()
            .map_err(code("ID3D12CommandList"))?;
        // SAFETY: a closed list of this device; `t` keeps its resources alive until the
        // wait below ends.
        unsafe { self.queue.ExecuteCommandLists(&[Some(list)]) };
        self.value += 1;
        // SAFETY: a live queue and fence.
        unsafe { self.queue.Signal(&self.fence, self.value) }.map_err(code("Signal"))?;
        let start = Instant::now();
        // SAFETY: a live fence.
        while unsafe { self.fence.GetCompletedValue() } < self.value {
            if start.elapsed() > Duration::from_secs(5) {
                return Err("the GPU did not finish in 5 s".to_string());
            }
            std::thread::yield_now();
        }
        let mut data = core::ptr::null_mut();
        // SAFETY: a readback buffer the GPU is done with; `data` lives through the call.
        unsafe { t.back.Map(0, None, Some(&raw mut data)) }.map_err(code("Map"))?;
        if data.is_null() {
            return Err("Map: null".to_string());
        }
        let f = &t.footprint;
        let (width, height) = (f.Footprint.Width as usize, f.Footprint.Height as usize);
        let mut pixels = vec![[0u8; 4]; width * height];
        for (y, row) in pixels.chunks_exact_mut(width).enumerate() {
            let at = f.Offset as usize + y * f.Footprint.RowPitch as usize;
            // SAFETY: row `y` of the footprint is inside the buffer made for it.
            let from = unsafe { data.cast::<u8>().add(at) };
            // SAFETY: `width` mapped pixels of 4 bytes, and a row of our own of that size.
            unsafe { core::ptr::copy_nonoverlapping(from, row.as_mut_ptr().cast(), width * 4) };
        }
        // SAFETY: mapped above, unmapped once.
        unsafe { t.back.Unmap(0, None) };
        Ok(pixels)
    }
}
