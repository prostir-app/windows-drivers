//! IddCx's callbacks and the handle cleanup. Stubs for now: each says what it will do
//! and which issue does it.

use wdk_sys::{NTSTATUS, STATUS_NOT_IMPLEMENTED, WDFFILEOBJECT};

use crate::iddcx::{
    IDARG_IN_ADAPTER_INIT_FINISHED, IDARG_IN_COMMITMODES, IDARG_IN_GETDEFAULTDESCRIPTIONMODES,
    IDARG_IN_PARSEMONITORDESCRIPTION, IDARG_IN_QUERYTARGETMODES, IDARG_IN_SETSWAPCHAIN,
    IDARG_OUT_GETDEFAULTDESCRIPTIONMODES, IDARG_OUT_PARSEMONITORDESCRIPTION,
    IDARG_OUT_QUERYTARGETMODES, IDDCX_ADAPTER, IDDCX_MONITOR,
};

/// The adapter is up (or failed to start).
pub(crate) extern "C" fn adapter_init_finished(
    _adapter: IDDCX_ADAPTER,
    _args: *const IDARG_IN_ADAPTER_INIT_FINISHED,
) -> NTSTATUS {
    // TODO(#470): note the adapter's LUID for `AddReply`; monitors can be made now.
    STATUS_NOT_IMPLEMENTED
}

/// The modes in a monitor's EDID (ours, from `prostir-display-edid`).
pub(crate) extern "C" fn parse_monitor_description(
    _args: *const IDARG_IN_PARSEMONITORDESCRIPTION,
    _out: *mut IDARG_OUT_PARSEMONITORDESCRIPTION,
) -> NTSTATUS {
    // TODO(#470): the one mode the monitor was added with, preferred.
    STATUS_NOT_IMPLEMENTED
}

/// Modes of a monitor without an EDID; ours always have one.
pub(crate) extern "C" fn monitor_default_modes(
    _monitor: IDDCX_MONITOR,
    _args: *const IDARG_IN_GETDEFAULTDESCRIPTIONMODES,
    _out: *mut IDARG_OUT_GETDEFAULTDESCRIPTIONMODES,
) -> NTSTATUS {
    // TODO(#470): none; every monitor is made with an EDID.
    STATUS_NOT_IMPLEMENTED
}

/// The modes the monitor's target can drive.
pub(crate) extern "C" fn monitor_query_target_modes(
    _monitor: IDDCX_MONITOR,
    _args: *const IDARG_IN_QUERYTARGETMODES,
    _out: *mut IDARG_OUT_QUERYTARGETMODES,
) -> NTSTATUS {
    // TODO(#470): the monitor's one mode, so Windows does not change it by itself.
    STATUS_NOT_IMPLEMENTED
}

/// Windows set the modes of the adapter's monitors.
pub(crate) extern "C" fn adapter_commit_modes(
    _adapter: IDDCX_ADAPTER,
    _args: *const IDARG_IN_COMMITMODES,
) -> NTSTATUS {
    // TODO(#470): nothing to do but accept; the textures follow the swap chain.
    STATUS_NOT_IMPLEMENTED
}

/// Windows gave a monitor a swap chain to drain.
pub(crate) extern "C" fn monitor_assign_swap_chain(
    _monitor: IDDCX_MONITOR,
    _args: *const IDARG_IN_SETSWAPCHAIN,
) -> NTSTATUS {
    // TODO(#472): drain it on the monitor's own thread, copy each frame into a free
    // texture of the ring, send `Textures` and `Frame` events.
    STATUS_NOT_IMPLEMENTED
}

/// Windows took a monitor's swap chain back.
pub(crate) extern "C" fn monitor_unassign_swap_chain(_monitor: IDDCX_MONITOR) -> NTSTATUS {
    // TODO(#472): stop the monitor's thread; the textures stay until the next one.
    STATUS_NOT_IMPLEMENTED
}

/// A handle to the control interface is closing: its process closed it, exited or
/// crashed.
pub(crate) extern "C" fn file_cleanup(_file: WDFFILEOBJECT) {
    // TODO(#470): remove every monitor this handle added and cancel its pending
    // `WAIT_EVENT` calls.
}
