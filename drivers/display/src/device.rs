//! The driver's state in WDF objects, and [`Windows`], the [`Idd`] of
//! `prostir-display-core` over IddCx.
//!
//! - The WDF device's context owns the [`Driver`] (the monitor table and its rules).
//! - The adapter's context points back to the WDF device, so that IddCx's adapter
//!   callbacks find the driver.
//! - Each monitor's context owns a [`Monitor`]: its mode, for IddCx's mode callbacks,
//!   behind a lock of its own, and its EDID, which IddCx reads back.

use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use prostir_display_core::{
    Arrival, Driver, HandleId, Idd, Mode, NewMonitor, Signal, Timing, listed_timing,
};
use prostir_driver_interface::{Luid, Status};
use wdk_sys::{
    DISPLAYCONFIG_2DREGION, DISPLAYCONFIG_RATIONAL, DISPLAYCONFIG_SCANLINE_ORDERING,
    DISPLAYCONFIG_TARGET_MODE, DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY,
    DISPLAYCONFIG_VIDEO_SIGNAL_INFO, GUID, LUID, NT_SUCCESS, WDFDEVICE, WDFOBJECT, WDFQUEUE,
    WDFWORKITEM, call_unsafe_wdf_function_binding,
};

use crate::context::ContextType;
use crate::frames::{Drain, Owner};
use crate::iddcx::{
    _IDDSTRUCTENUM, IDARG_IN_ADAPTERSETRENDERADAPTER, IDARG_IN_MONITORCREATE,
    IDARG_IN_SETSWAPCHAIN, IDARG_IN_UPDATEMODES, IDARG_OUT_MONITORARRIVAL, IDARG_OUT_MONITORCREATE,
    IDDCX_ADAPTER, IDDCX_MONITOR, IDDCX_MONITOR_DESCRIPTION, IDDCX_MONITOR_DESCRIPTION_TYPE,
    IDDCX_MONITOR_INFO, IDDCX_MONITOR_MODE, IDDCX_MONITOR_MODE_ORIGIN, IDDCX_TARGET_MODE,
    IDDCX_UPDATE_REASON, call_iddcx, call_iddcx_void, structure_size,
};

/// The WDF device's context: a `Box<Driver<Windows>>`.
pub static DEVICE_CONTEXT: ContextType = ContextType::new(c"ProstirDevice", &DEVICE_CONTEXT);
/// The adapter's context: its `WDFDEVICE`.
pub static ADAPTER_CONTEXT: ContextType = ContextType::new(c"ProstirAdapter", &ADAPTER_CONTEXT);
/// A handle's (file object's) context: non-null if it was opened for writing. No
/// memory behind it.
pub static FILE_CONTEXT: ContextType = ContextType::new(c"ProstirFile", &FILE_CONTEXT);
/// A monitor's context: an `Arc<Monitor>`.
pub static MONITOR_CONTEXT: ContextType = ContextType::new(c"ProstirMonitor", &MONITOR_CONTEXT);

/// The driver's rules over IddCx.
pub type ProstirDriver = Driver<Windows>;

/// The driver of a WDF device, or `None` if it is not set.
///
/// # Safety
///
/// `device` is the driver's live WDF device; the reference is used only inside a
/// callback of that device or of its children, which WDF makes only while the device
/// lives.
pub unsafe fn driver<'a>(device: WDFDEVICE) -> Option<&'a ProstirDriver> {
    // SAFETY: the device is live (the caller vouches); its context is written once, in
    // `EvtDriverDeviceAdd` before any callback can run, and freed only when WDF
    // destroys the device.
    let driver = unsafe { DEVICE_CONTEXT.get(device.cast()) };
    // SAFETY: a non-null pointer there is a `Box<ProstirDriver>`, alive until the
    // device is destroyed (see above).
    unsafe { driver.cast::<ProstirDriver>().as_ref() }
}

/// Gives the device its driver. `false` if WDF made it without the context.
///
/// # Safety
///
/// `device` was just made with [`DEVICE_CONTEXT`], and no callback has run yet.
pub unsafe fn set_driver(device: WDFDEVICE, driver: Box<ProstirDriver>) -> bool {
    let driver = Box::into_raw(driver);
    // SAFETY: the device is new and live (the caller vouches); nothing else uses the
    // context yet.
    if unsafe { DEVICE_CONTEXT.set(device.cast(), driver.cast()) } {
        return true;
    }
    // SAFETY: `driver` came from `Box::into_raw` just above and was not stored.
    drop(unsafe { Box::from_raw(driver) });
    false
}

/// `EvtDestroyCallback` of the device: frees its driver.
pub extern "C" fn device_destroyed(device: WDFOBJECT) {
    // SAFETY: WDF destroys the device: it is still valid here, and no callback of it
    // runs any more.
    let driver = unsafe { DEVICE_CONTEXT.get(device) };
    if !driver.is_null() {
        // SAFETY: the pointer is the `Box` that `set_driver` stored, freed only here.
        drop(unsafe { Box::from_raw(driver.cast::<ProstirDriver>()) });
    }
}

/// The driver of the device an adapter belongs to.
///
/// # Safety
///
/// `adapter` is the live adapter, in one of its callbacks.
pub unsafe fn adapter_driver<'a>(adapter: IDDCX_ADAPTER) -> Option<&'a ProstirDriver> {
    // SAFETY: the adapter is live (the caller vouches); its context is written right
    // after `IddCxAdapterInitAsync` and not changed after.
    let device = unsafe { ADAPTER_CONTEXT.get(adapter.cast()) };
    if device.is_null() {
        return None;
    }
    // SAFETY: the adapter is the device's child, so the device outlives this callback.
    unsafe { driver(device.cast()) }
}

/// What a monitor's WDF context holds.
pub struct Monitor {
    /// The driver's WDF device, whose driver gets the monitor's events.
    device: WDFDEVICE,
    /// The driver's id of the monitor.
    id: u32,
    /// Its `ADD_*` bits.
    flags: u32,
    /// The timing it shows now, for `EvtIddCxMonitorQueryTargetModes`: one of the
    /// timings it listed ([`prostir_display_core::listed_timings`]).
    timing: Mutex<Timing>,
    /// The EDID that IddCx was given, kept as long as the monitor lives.
    edid: Box<[u8]>,
    /// The thread that drains the monitor's swap chain, while it has one.
    drain: Mutex<Option<Drain>>,
}

// SAFETY: the device handle is only passed on to the monitor's frame thread, which WDF
// allows on any thread; the rest is `Send` and `Sync` by itself.
unsafe impl Send for Monitor {}
// SAFETY: as above; the mutable parts are behind locks.
unsafe impl Sync for Monitor {}

impl Monitor {
    /// The timing it shows now.
    pub fn timing(&self) -> Timing {
        *self.timing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Shows `timing` from now on; returns the one before.
    fn set_timing(&self, timing: Timing) -> Timing {
        core::mem::replace(
            &mut *self.timing.lock().unwrap_or_else(PoisonError::into_inner),
            timing,
        )
    }

    /// Windows gave the monitor a swap chain: the old one's thread stops, a new one
    /// drains it.
    pub fn assign(&self, monitor: IDDCX_MONITOR, args: &IDARG_IN_SETSWAPCHAIN) {
        let mut drain = self.drain.lock().unwrap_or_else(PoisonError::into_inner);
        *drain = None;
        let owner = Owner {
            device: self.device,
            monitor,
            id: self.id,
            flags: self.flags,
        };
        *drain = Drain::start(args, owner);
    }

    /// Windows took the swap chain back: its thread stops.
    pub fn unassign(&self) {
        let old = self
            .drain
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        drop(old);
    }
}

/// The [`Monitor`] of an IddCx monitor, if its context is set.
///
/// # Safety
///
/// `monitor` is a live IddCx monitor.
pub unsafe fn monitor(monitor: IDDCX_MONITOR) -> Option<Arc<Monitor>> {
    // SAFETY: the monitor is live (the caller vouches); its context is written once,
    // right after `IddCxMonitorCreate` and before `IddCxMonitorArrival`, after which
    // IddCx first calls back with it.
    let state = unsafe { MONITOR_CONTEXT.get(monitor.cast()) };
    if state.is_null() {
        return None;
    }
    let state = state.cast::<Monitor>().cast_const();
    // SAFETY: the pointer is an `Arc<Monitor>` from `Arc::into_raw`, which the context
    // keeps until the monitor is destroyed; this adds a count for the copy returned.
    unsafe {
        Arc::increment_strong_count(state);
        Some(Arc::from_raw(state))
    }
}

/// `EvtDestroyCallback` of a monitor: drops its [`Monitor`].
extern "C" fn monitor_destroyed(monitor: WDFOBJECT) {
    // SAFETY: WDF destroys the monitor: it is still valid here, and no callback of it
    // runs any more.
    let state = unsafe { MONITOR_CONTEXT.get(monitor) };
    if !state.is_null() {
        // SAFETY: the context's count of the `Arc` stored in `create_monitor`.
        drop(unsafe { Arc::from_raw(state.cast::<Monitor>().cast_const()) });
    }
}

/// IddCx's description of a mode, from the same timing as the EDID.
/// `vSyncFreqDivider` is 0 for a monitor mode and 1 for a target mode.
pub fn signal_info(timing: &Timing, divider: u32) -> DISPLAYCONFIG_VIDEO_SIGNAL_INFO {
    let s = Signal::new(timing);
    let mut info = DISPLAYCONFIG_VIDEO_SIGNAL_INFO {
        pixelRate: s.pixel_rate,
        hSyncFreq: DISPLAYCONFIG_RATIONAL {
            Numerator: s.h_sync.numerator,
            Denominator: s.h_sync.denominator,
        },
        vSyncFreq: DISPLAYCONFIG_RATIONAL {
            Numerator: s.v_sync.numerator,
            Denominator: s.v_sync.denominator,
        },
        activeSize: DISPLAYCONFIG_2DREGION {
            cx: s.active.0,
            cy: s.active.1,
        },
        totalSize: DISPLAYCONFIG_2DREGION {
            cx: s.total.0,
            cy: s.total.1,
        },
        scanLineOrdering:
            DISPLAYCONFIG_SCANLINE_ORDERING::DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE,
        ..DISPLAYCONFIG_VIDEO_SIGNAL_INFO::default()
    };
    // `AdditionalSignalInfo`: `videoStandard` (bits 0 to 15) 255, "other";
    // `vSyncFreqDivider` (bits 16 to 21).
    info.__bindgen_anon_1.videoStandard = 255 | ((divider & 0x3F) << 16);
    info
}

/// A monitor mode for IddCx (`IDDCX_MONITOR_MODE`).
pub fn monitor_mode(timing: &Timing) -> IDDCX_MONITOR_MODE {
    IDDCX_MONITOR_MODE {
        Size: structure_size::<IDDCX_MONITOR_MODE>(_IDDSTRUCTENUM::INDEX_IDDCX_MONITOR_MODE)
            .unwrap_or(0),
        Origin: IDDCX_MONITOR_MODE_ORIGIN::IDDCX_MONITOR_MODE_ORIGIN_MONITORDESCRIPTOR,
        MonitorVideoSignalInfo: signal_info(timing, 0),
    }
}

/// A target mode for IddCx (`IDDCX_TARGET_MODE`).
pub fn target_mode(timing: &Timing) -> IDDCX_TARGET_MODE {
    IDDCX_TARGET_MODE {
        Size: structure_size::<IDDCX_TARGET_MODE>(_IDDSTRUCTENUM::INDEX_IDDCX_TARGET_MODE)
            .unwrap_or(0),
        TargetVideoSignalInfo: DISPLAYCONFIG_TARGET_MODE {
            targetVideoSignalInfo: signal_info(timing, 1),
        },
        RequiredBandwidth: 0,
    }
}

/// Windows, through IddCx: the [`Idd`] of the driver. It knows the device's objects
/// once the device is made ([`Windows::attach`]).
#[derive(Default)]
pub struct Windows {
    device: AtomicPtr<core::ffi::c_void>,
    /// The manual queue where `WAIT_EVENT` calls wait (`ioctl.rs`).
    waiting: AtomicPtr<core::ffi::c_void>,
    /// The work item that runs [`Driver::sweep_sessions`].
    sweep: AtomicPtr<core::ffi::c_void>,
}

impl Windows {
    /// The device's objects, set once right after they are made, before the interface
    /// opens.
    pub fn attach(&self, device: WDFDEVICE, waiting: WDFQUEUE, sweep: WDFWORKITEM) {
        self.device.store(device.cast(), Ordering::Release);
        self.waiting.store(waiting.cast(), Ordering::Release);
        self.sweep.store(sweep.cast(), Ordering::Release);
    }

    /// The device, once attached.
    pub fn device(&self) -> WDFDEVICE {
        self.device.load(Ordering::Acquire).cast()
    }

    /// The queue of waiting `WAIT_EVENT` calls, once attached.
    pub fn waiting(&self) -> WDFQUEUE {
        self.waiting.load(Ordering::Acquire).cast()
    }
}

/// The adapter (`IDDCX_ADAPTER`).
#[derive(Debug, Clone, Copy)]
pub struct Adapter(pub IDDCX_ADAPTER);

// SAFETY: a handle IddCx gave; IddCx takes it on any thread.
unsafe impl Send for Adapter {}

/// A monitor (`IDDCX_MONITOR`).
#[derive(Debug, Clone, Copy)]
pub struct MonitorHandle(pub IDDCX_MONITOR);

// SAFETY: a handle IddCx gave; IddCx takes it on any thread.
unsafe impl Send for MonitorHandle {}

impl Idd for Windows {
    type Adapter = Adapter;
    type Monitor = MonitorHandle;

    fn create_monitor(
        &self,
        adapter: Adapter,
        new: &NewMonitor<'_>,
    ) -> Result<Arrival<MonitorHandle>, Status> {
        let timing = Timing::for_mode(new.mode).map_err(|_| Status::Unsuccessful)?;
        let state = Arc::new(Monitor {
            device: self.device(),
            id: new.id,
            flags: new.flags,
            timing: Mutex::new(timing),
            edid: new.edid.into(),
            drain: Mutex::new(None),
        });
        let (Some(info_size), Some(description_size)) = (
            structure_size::<IDDCX_MONITOR_INFO>(_IDDSTRUCTENUM::INDEX_IDDCX_MONITOR_INFO),
            structure_size::<IDDCX_MONITOR_DESCRIPTION>(
                _IDDSTRUCTENUM::INDEX_IDDCX_MONITOR_DESCRIPTION,
            ),
        ) else {
            return Err(Status::Unsuccessful);
        };
        let mut info = IDDCX_MONITOR_INFO {
            Size: info_size,
            MonitorType:
                DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY::DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI,
            ConnectorIndex: new.connector,
            MonitorDescription: IDDCX_MONITOR_DESCRIPTION {
                Size: description_size,
                Type: IDDCX_MONITOR_DESCRIPTION_TYPE::IDDCX_MONITOR_DESCRIPTION_TYPE_EDID,
                DataSize: u32::try_from(state.edid.len()).map_err(|_| Status::Unsuccessful)?,
                // IddCx only reads it.
                pData: state.edid.as_ptr().cast_mut().cast(),
            },
            MonitorContainerId: GUID {
                Data1: new.container_id.data1,
                Data2: new.container_id.data2,
                Data3: new.container_id.data3,
                Data4: new.container_id.data4,
            },
        };
        let mut attributes = MONITOR_CONTEXT.attributes(Some(monitor_destroyed));
        let args = IDARG_IN_MONITORCREATE {
            ObjectAttributes: &raw mut attributes,
            pMonitorInfo: &raw mut info,
        };
        let mut created = IDARG_OUT_MONITORCREATE::default();
        // SAFETY: the adapter is the started one (core makes no call on a stopped
        // adapter); `args` and what it points to live through the call.
        let status = unsafe { call_iddcx!(IddCxMonitorCreate, adapter.0, &args, &mut created) };
        if !NT_SUCCESS(status) || created.MonitorObject.is_null() {
            return Err(Status::Unsuccessful);
        }
        let monitor = created.MonitorObject;
        let raw = Arc::into_raw(state).cast_mut();
        // SAFETY: the monitor was just made with `MONITOR_CONTEXT`, and IddCx calls
        // back with it only after its arrival, below.
        if !unsafe { MONITOR_CONTEXT.set(monitor.cast(), raw.cast()) } {
            // SAFETY: `raw` came from `Arc::into_raw` just above and was not stored.
            drop(unsafe { Arc::from_raw(raw.cast_const()) });
            // SAFETY: the monitor was made above and has not arrived.
            unsafe { call_unsafe_wdf_function_binding!(WdfObjectDelete, monitor.cast()) };
            return Err(Status::Unsuccessful);
        }
        let mut arrived = IDARG_OUT_MONITORARRIVAL::default();
        // SAFETY: the monitor was made above and has its context.
        let status = unsafe { call_iddcx!(IddCxMonitorArrival, monitor, &mut arrived) };
        if !NT_SUCCESS(status) {
            // IddCx keeps a monitor whose arrival failed in its list: deleting it here
            // left a dangling entry that later crashed the driver host, and its
            // connector index unusable. A departure removes it (seen on a real PC, #3).
            // SAFETY: the monitor was made above and has not departed.
            let _ = unsafe { call_iddcx!(IddCxMonitorDeparture, monitor) };
            return Err(Status::Unsuccessful);
        }
        Ok(Arrival {
            monitor: MonitorHandle(monitor),
            adapter_luid: Luid {
                low: arrived.OsAdapterLuid.LowPart,
                high: arrived.OsAdapterLuid.HighPart,
            },
            target_id: arrived.OsTargetId,
        })
    }

    fn depart(&self, monitor: MonitorHandle) {
        // SAFETY: core departs a monitor once, only if it arrived on the running
        // adapter. Windows frees it afterwards; nothing uses it again.
        let _ = unsafe { call_iddcx!(IddCxMonitorDeparture, monitor.0) };
    }

    fn update_mode(&self, monitor: MonitorHandle, mode: Mode) -> Result<(), Status> {
        // SAFETY: core changes the mode only of a monitor that arrived on the running
        // adapter and has not departed.
        let state = unsafe { self::monitor(monitor.0) }.ok_or(Status::Unsuccessful)?;
        // The timing it listed for this size, as `EvtIddCxParseMonitorDescription` gave
        // it to Windows.
        let own =
            prostir_display_edid::preferred_timing(&state.edid).ok_or(Status::Unsuccessful)?;
        let timing = listed_timing(own, mode.width, mode.height).ok_or(Status::InvalidParameter)?;
        let old = state.set_timing(timing);
        let mut target = target_mode(&timing);
        let args = IDARG_IN_UPDATEMODES {
            Reason: IDDCX_UPDATE_REASON::IDDCX_UPDATE_REASON_OTHER,
            TargetModeCount: 1,
            pTargetModes: &raw mut target,
        };
        // SAFETY: the monitor is live (above); `args` and `target` live through the call.
        let status = unsafe { call_iddcx!(IddCxMonitorUpdateModes, monitor.0, &args) };
        if NT_SUCCESS(status) {
            Ok(())
        } else {
            state.set_timing(old);
            Err(Status::Unsuccessful)
        }
    }

    fn set_render_adapter(&self, adapter: Adapter, luid: Luid) -> Result<(), Status> {
        let args = IDARG_IN_ADAPTERSETRENDERADAPTER {
            PreferredRenderAdapter: LUID {
                LowPart: luid.low,
                HighPart: luid.high,
            },
        };
        // SAFETY: the adapter is the started one; `args` lives through the call.
        if unsafe { call_iddcx_void!(IddCxAdapterSetRenderAdapter, adapter.0, &args) } {
            Ok(())
        } else {
            Err(Status::Unsuccessful)
        }
    }

    fn console_session(&self) -> Option<u32> {
        // SAFETY: no arguments; it reads the console session.
        let session = unsafe { wdk_sys::windows::WTSGetActiveConsoleSessionId() };
        // 0xFFFFFFFF: no session is attached to the console (it is switching).
        (session != u32::MAX).then_some(session)
    }

    fn wake(&self, handle: HandleId) {
        let device = self.device();
        if device.is_null() {
            return;
        }
        // SAFETY: core calls this from a call or a callback of the live device, or from
        // a frame thread, which ends before the device does.
        if let Some(driver) = unsafe { driver(device) } {
            crate::ioctl::deliver(driver, self.waiting(), handle);
        }
    }

    fn session_left(&self) {
        let sweep: WDFWORKITEM = self.sweep.load(Ordering::Acquire).cast();
        if !sweep.is_null() {
            // SAFETY: the work item is the device's child, alive as long as the device;
            // enqueueing one already queued does nothing.
            unsafe { call_unsafe_wdf_function_binding!(WdfWorkItemEnqueue, sweep) };
        }
    }
}
