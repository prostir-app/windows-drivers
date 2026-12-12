//! The rules of Prostir Display without Windows: the monitor table, which handle owns
//! which monitor, the checks of every call, the limits, the session gate and the
//! `ConnectorIndex` (ARCHITECTURE.md, section 2).
//!
//! Everything Windows does reaches this crate through the [`Idd`] trait: the driver
//! implements it over IddCx, and the tests fake it. So the rules are tested on any OS,
//! and the driver crate keeps only the calls into Windows.
//!
//! Locks. The table has one `Mutex`. Each monitor has one more, its *cell*, which holds
//! its IddCx object and is taken by the calls that change that monitor in Windows
//! (create, update, depart), so that a monitor is never updated after it departed.
//! The order is always cell, then table. No callback from IddCx takes either lock, and
//! the table lock is never held while calling [`Idd`].
//!
//! Power. Every call into [`Idd`] that uses the adapter or a monitor checks, under the
//! table lock, that the adapter it was made on still runs, and counts itself in flight
//! until it returns. [`Driver::adapter_stopped`] waits for that count to reach zero, so
//! Windows never gets an adapter or a monitor it has already destroyed.
//!
//! Code here runs inside the driver's callbacks: it never panics.

#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        clippy::arithmetic_side_effects
    )
)]

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError};

pub use prostir_display_edid::{Mode, Timing};
use prostir_driver_interface::display::{
    ADD_HDR10, AddReply, AddRequest, FEATURE_HDR10, INTERFACE_MAJOR, INTERFACE_MINOR, MAX_HANDLES,
    MAX_HANDLES_PER_USER, MonitorName, RemoveRequest, SetRenderAdapterRequest, UPDATE_IN_PLACE,
    UPDATE_MADE_AGAIN, UPDATE_OLD_MODE_RESTORED, UpdateModeReply, UpdateModeRequest,
    VersionRequest,
};
use prostir_driver_interface::{Guid, Luid, Message, Status};

#[cfg(test)]
mod tests;

/// The most monitors the driver offers Windows, all handles together: 16.
///
/// IddCx fixes the number when the adapter starts (`MaxMonitorsSupported`), so a
/// larger one needs a driver update; 16 leaves room above what any headset decodes
/// today. The Prostir program keeps its own, lower limits (6, or 10 with "No limits"),
/// which follow what the GPU and the headset's decoder can do.
pub const MAX_MONITORS: u32 = 16;

/// The longest security identifier, in bytes (`SECURITY_MAX_SID_SIZE`).
pub const SID_MAX: usize = 68;

/// One handle to the control interface: the driver's `WDFFILEOBJECT`, as a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HandleId(pub usize);

/// A user's security identifier, as Windows lays it out.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Sid {
    bytes: [u8; SID_MAX],
    len: usize,
}

impl Sid {
    /// The SID at the start of `bytes`: revision 1, the count of sub-authorities, the
    /// 6-byte authority and 4 bytes per sub-authority. `None` if they hold no SID.
    #[must_use]
    pub fn new(bytes: &[u8]) -> Option<Self> {
        let count = usize::from(*bytes.get(1)?);
        if *bytes.first()? != 1 || count > 15 {
            return None;
        }
        // At most 8 + 4 * 15 = 68 bytes.
        let len = count.checked_mul(4)?.checked_add(8)?;
        let mut sid = Self {
            bytes: [0; SID_MAX],
            len,
        };
        sid.bytes.get_mut(..len)?.copy_from_slice(bytes.get(..len)?);
        Some(sid)
    }

    /// The SID's bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.bytes.get(..self.len).unwrap_or_default()
    }
}

impl core::fmt::Debug for Sid {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Sid({:02x?})", self.as_bytes())
    }
}

/// Who sent a call, from the token of the calling thread (INTERFACE.md, section 11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caller {
    /// The token's user.
    pub user: Sid,
    /// The token's session.
    pub session: u32,
}

/// A monitor to make in Windows.
#[derive(Debug, Clone, Copy)]
pub struct NewMonitor<'a> {
    /// The driver's id of the monitor.
    pub id: u32,
    /// The EDID serial number: the program's screen id.
    pub serial: u32,
    /// IddCx's `ConnectorIndex`, 0 to 15 ([`connector_index`]).
    pub connector: u32,
    /// IddCx's `MonitorContainerId` ([`container_id`]).
    pub container_id: Guid,
    /// The mode it shows now.
    pub mode: Mode,
    /// The EDID, made from the serial, the name and the mode.
    pub edid: &'a [u8],
    /// `ADD_*` bits.
    pub flags: u32,
}

/// What Windows says about a monitor that arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arrival<M> {
    /// The driver's handle to the monitor (`IDDCX_MONITOR`).
    pub monitor: M,
    /// The display adapter's LUID, for CCD.
    pub adapter_luid: Luid,
    /// The target id on that adapter, for CCD.
    pub target_id: u32,
}

/// What the driver asks of Windows: IddCx in the driver, a fake in the tests.
///
/// The calls are made without the table's lock. [`Idd::create_monitor`] and
/// [`Idd::depart`] are made while the monitor's own cell is
/// locked, never two at a time for one monitor, and never on a monitor that departed
/// or whose adapter stopped.
pub trait Idd {
    /// The adapter (`IDDCX_ADAPTER`).
    type Adapter: Copy + Send;
    /// A monitor (`IDDCX_MONITOR`).
    type Monitor: Copy + Send;

    /// Makes the monitor and reports its arrival (`IddCxMonitorCreate`, then
    /// `IddCxMonitorArrival`). On an error nothing is left in Windows.
    ///
    /// # Errors
    ///
    /// The status the `ADD` fails with: [`Status::Unsuccessful`] when Windows refused.
    fn create_monitor(
        &self,
        adapter: Self::Adapter,
        monitor: &NewMonitor<'_>,
    ) -> Result<Arrival<Self::Monitor>, Status>;

    /// Removes the monitor from Windows (`IddCxMonitorDeparture`).
    fn depart(&self, monitor: Self::Monitor);

    /// Changes the monitor's mode in place (`IddCxMonitorUpdateModes`), to the timing
    /// of `mode`'s size that it listed when it was made ([`listed_timings`]).
    ///
    /// # Errors
    ///
    /// The status the `UPDATE_MODE` fails with; the monitor keeps its mode.
    fn update_mode(&self, monitor: Self::Monitor, mode: Mode) -> Result<(), Status>;

    /// Asks Windows to render on this GPU (`IddCxAdapterSetRenderAdapter`).
    ///
    /// # Errors
    ///
    /// The status the `SET_RENDER_ADAPTER` fails with.
    fn set_render_adapter(&self, adapter: Self::Adapter, luid: Luid) -> Result<(), Status>;

    /// The console session (`WTSGetActiveConsoleSessionId`), if there is one.
    fn console_session(&self) -> Option<u32>;
}

/// The driver's rules and state, over an [`Idd`].
pub struct Driver<I: Idd> {
    idd: I,
    features: u64,
    table: Mutex<Table<I::Adapter, I::Monitor>>,
    /// Signalled when the last call in flight ends (`Table::in_flight`).
    idle: Condvar,
    /// How long [`Driver::adapter_stopped`] waits: [`STOP_WAIT`], shorter in tests.
    stop_wait: std::time::Duration,
    /// Tests only: runs between `ADD`'s two table locks, to reach that window.
    #[cfg(test)]
    between_add: Mutex<Option<BetweenAdd<I>>>,
}

/// [`Driver::between_add`]: given the driver and the new monitor's id.
#[cfg(test)]
type BetweenAdd<I> = fn(&Driver<I>, u32);

/// A call into [`Idd`] on the running adapter: while one exists,
/// [`Driver::adapter_stopped`] waits.
struct InFlight<'a, I: Idd> {
    driver: &'a Driver<I>,
}

impl<I: Idd> Drop for InFlight<'_, I> {
    fn drop(&mut self) {
        let mut t = lock(&self.driver.table);
        t.in_flight = t.in_flight.saturating_sub(1);
        if t.in_flight == 0 {
            self.driver.idle.notify_all();
        }
    }
}

struct Table<A, M> {
    /// The started adapter, if any.
    adapter: Option<A>,
    /// Counts the adapter's starts: a monitor made on an earlier one is stale.
    generation: u64,
    /// The `SET_RENDER_ADAPTER` preference; zero for none.
    render: Luid,
    handles: BTreeMap<HandleId, HandleState>,
    monitors: Vec<Entry<M>>,
    /// The last monitor id given; ids are never 0 and never given twice.
    last_id: u32,
    /// The calls into [`Idd`] that are running ([`InFlight`]).
    in_flight: usize,
}

#[derive(Debug, Clone, Copy)]
struct HandleState {
    major: u16,
    /// The handle's minor: the lower of the program's and the driver's (#4 uses it).
    #[allow(
        dead_code,
        reason = "events and features follow the handle's minor (#4)"
    )]
    minor: u16,
    caller: Option<Caller>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// `ADD` is making it; the id is not given out yet.
    Creating,
    /// In Windows, or waiting to be made again after an adapter restart.
    Live,
    /// Being removed.
    Departing,
}

/// What makes a monitor of the table again in Windows.
#[derive(Clone, Copy)]
struct Again {
    id: u32,
    serial: u32,
    connector: u32,
    name: MonitorName,
    flags: u32,
    mode: Mode,
}

struct Entry<M> {
    id: u32,
    owner: HandleId,
    serial: u32,
    connector: u32,
    name: MonitorName,
    flags: u32,
    mode: Mode,
    /// The mode it was made with: it lists [`listed_timings`] of this mode's timing.
    made_with: Mode,
    /// Where Windows shows it, as `ADD` and `UPDATE_MODE` answer.
    luid: Luid,
    target: u32,
    state: State,
    /// Its handle closed while `ADD` was making it.
    orphan: bool,
    /// The adapter generation it was made on.
    made_on: u64,
    /// The IddCx object, behind the monitor's own lock.
    cell: Arc<Mutex<Option<M>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic aborts the driver host, so a lock is never poisoned; this only avoids an
    // `unwrap`.
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<A: Copy, M> Table<A, M> {
    /// The state of a handle that may make calls other than `VERSION`.
    fn usable(&self, handle: HandleId) -> Result<HandleState, Status> {
        self.handles
            .get(&handle)
            .copied()
            .filter(|h| h.major == INTERFACE_MAJOR)
            .ok_or(Status::InvalidDeviceState)
    }

    fn entry(&self, id: u32) -> Option<&Entry<M>> {
        self.monitors.iter().find(|e| e.id == id)
    }

    fn entry_mut(&mut self, id: u32) -> Option<&mut Entry<M>> {
        self.monitors.iter_mut().find(|e| e.id == id)
    }

    /// A live monitor of this handle; any other id is [`Status::NotFound`].
    fn owned(&mut self, handle: HandleId, id: u32) -> Result<&mut Entry<M>, Status> {
        self.monitors
            .iter_mut()
            .find(|e| e.id == id && e.owner == handle && e.state == State::Live)
            .ok_or(Status::NotFound)
    }

    /// The adapter, if the monitor was made on the adapter that runs now.
    fn current(&self, id: u32) -> Option<A> {
        let entry = self.entry(id)?;
        self.adapter.filter(|_| entry.made_on == self.generation)
    }
}

impl<I: Idd> Driver<I> {
    /// The driver's rules over `idd`, offering the `FEATURE_*` bits in `features`.
    pub fn new(idd: I, features: u64) -> Self {
        Self {
            idd,
            features,
            table: Mutex::new(Table {
                adapter: None,
                generation: 0,
                render: Luid::default(),
                handles: BTreeMap::new(),
                monitors: Vec::with_capacity(MAX_MONITORS as usize),
                last_id: 0,
                in_flight: 0,
            }),
            idle: Condvar::new(),
            stop_wait: STOP_WAIT,
            #[cfg(test)]
            between_add: Mutex::new(None),
        }
    }

    /// Starts a call into Windows on the adapter of `generation`, if it still runs.
    /// The table lock is held by the caller; the call itself is made after it lets go.
    fn begin(
        &self,
        t: &mut Table<I::Adapter, I::Monitor>,
        generation: u64,
    ) -> Option<(I::Adapter, InFlight<'_, I>)> {
        let adapter = t.adapter.filter(|_| t.generation == generation)?;
        t.in_flight = t.in_flight.saturating_add(1);
        Some((adapter, InFlight { driver: self }))
    }

    /// The `FEATURE_*` bits this driver offers.
    pub const fn features(&self) -> u64 {
        self.features
    }

    /// The [`Idd`] the driver runs on.
    pub const fn idd(&self) -> &I {
        &self.idd
    }

    /// The session gate (INTERFACE.md, section 11): the caller is the handle's user,
    /// in the handle's session, and that session is the console's.
    fn gate(&self, handle: &HandleState, caller: Option<&Caller>) -> Result<(), Status> {
        match (handle.caller.as_ref(), caller) {
            (Some(known), Some(caller))
                if known == caller && self.idd.console_session() == Some(caller.session) =>
            {
                Ok(())
            }
            _ => Err(Status::AccessDenied),
        }
    }

    /// `VERSION` with a [`VersionRequest`]: the first one on a handle opened for
    /// writing fixes the handle's version and records its caller; later ones change
    /// nothing. A handle opened for reading only, or whose caller cannot be read, gets
    /// no state: it can make no other call. The reply is the same either way.
    ///
    /// # Errors
    ///
    /// [`Status::QuotaExceeded`] when [`MAX_HANDLES`] handles, or
    /// [`MAX_HANDLES_PER_USER`] of the caller's user, already have a version.
    pub fn version(
        &self,
        handle: HandleId,
        writer: bool,
        request: &VersionRequest,
        caller: Option<Caller>,
    ) -> Result<(), Status> {
        let mut t = lock(&self.table);
        // A caller the driver could not read could pass no session gate, and would
        // share one user's limit with every other such caller: it gets no state.
        let Some(user) = caller.as_ref().map(|c| c.user).filter(|_| writer) else {
            return Ok(());
        };
        if t.handles.contains_key(&handle) {
            return Ok(());
        }
        let users = t
            .handles
            .values()
            .filter(|h| h.caller.as_ref().map(|c| c.user) == Some(user))
            .count();
        if t.handles.len() >= MAX_HANDLES as usize || users >= MAX_HANDLES_PER_USER as usize {
            return Err(Status::QuotaExceeded);
        }
        t.handles.insert(
            handle,
            HandleState {
                major: request.interface_major,
                // The lower of the two; while the driver's minor is 0 that is always 0.
                #[allow(clippy::unnecessary_min_or_max, reason = "INTERFACE_MINOR is 0 now")]
                minor: request.interface_minor.min(INTERFACE_MINOR),
                caller,
            },
        );
        Ok(())
    }

    /// `ADD`: makes a monitor owned by `handle`.
    ///
    /// # Errors
    ///
    /// The statuses of INTERFACE.md, section 5, "ADD".
    pub fn add(
        &self,
        handle: HandleId,
        caller: Option<&Caller>,
        request: &AddRequest,
    ) -> Result<AddReply, Status> {
        let mode = Mode {
            width: request.width,
            height: request.height,
            refresh_mhz: request.refresh_mhz,
        };
        let (id, connector, edid, generation, cell) = {
            let mut t = lock(&self.table);
            let state = t.usable(handle)?;
            request.validate()?;
            if request.flags & ADD_HDR10 != 0 && self.features & FEATURE_HDR10 == 0 {
                return Err(Status::NotSupported);
            }
            let edid = prostir_display_edid::build(request.serial, request.name.as_bytes(), mode)
                .map_err(|_| Status::InvalidParameter)?;
            self.gate(&state, caller)?;
            if t.adapter.is_none() {
                return Err(Status::DeviceNotReady);
            }
            if t.monitors.len() >= MAX_MONITORS as usize {
                return Err(Status::QuotaExceeded);
            }
            if t.monitors.iter().any(|e| e.serial == request.serial) {
                return Err(Status::ObjectNameCollision);
            }
            let connector = connector_index(request.serial, |c| {
                t.monitors.iter().any(|e| e.connector == c)
            })
            .ok_or(Status::QuotaExceeded)?;
            let id = t.last_id.checked_add(1).ok_or(Status::Unsuccessful)?;
            t.last_id = id;
            let cell = Arc::new(Mutex::new(None));
            let generation = t.generation;
            t.monitors.push(Entry {
                id,
                owner: handle,
                serial: request.serial,
                connector,
                name: request.name,
                flags: request.flags,
                mode,
                made_with: mode,
                luid: Luid::default(),
                target: 0,
                state: State::Creating,
                orphan: false,
                made_on: generation,
                cell: Arc::clone(&cell),
            });
            (id, connector, edid, generation, cell)
        };

        #[cfg(test)]
        if let Some(between) = *lock(&self.between_add) {
            between(self, id);
        }
        let mut slot = lock(&cell);
        let (adapter, flight) = {
            let mut t = lock(&self.table);
            // Checked before `begin`: an `InFlight` dropped while `t` is held would lock
            // the table again on this thread.
            if t.entry(id).is_none_or(|e| e.orphan) {
                t.monitors.retain(|e| e.id != id);
                return Err(Status::Cancelled);
            }
            let Some(started) = self.begin(&mut t, generation) else {
                t.monitors.retain(|e| e.id != id);
                return Err(Status::DeviceNotReady);
            };
            started
        };
        let made = self.idd.create_monitor(
            adapter,
            &NewMonitor {
                id,
                serial: request.serial,
                connector,
                container_id: container_id(request.serial),
                mode,
                edid: edid.as_bytes(),
                flags: request.flags,
            },
        );
        drop(flight);
        let mut t = lock(&self.table);
        let fresh = t.adapter.is_some() && t.generation == generation;
        let orphan = t.entry(id).is_none_or(|e| e.orphan);
        match made {
            Ok(arrival) if fresh && !orphan => {
                *slot = Some(arrival.monitor);
                if let Some(e) = t.entry_mut(id) {
                    e.state = State::Live;
                    e.luid = arrival.adapter_luid;
                    e.target = arrival.target_id;
                }
                Ok(AddReply {
                    monitor: id,
                    adapter_luid: arrival.adapter_luid,
                    target_id: arrival.target_id,
                })
            }
            Ok(arrival) => {
                // The handle closed, or the adapter stopped, while Windows made it.
                t.monitors.retain(|e| e.id != id);
                let flight = self.begin(&mut t, generation);
                drop(t);
                match flight {
                    Some((_, _flight)) => {
                        self.idd.depart(arrival.monitor);
                        Err(Status::Cancelled)
                    }
                    None => Err(Status::DeviceNotReady),
                }
            }
            Err(status) => {
                t.monitors.retain(|e| e.id != id);
                Err(status)
            }
        }
    }

    /// `UPDATE_MODE`: gives a monitor of `handle` a new mode. A mode it listed when it
    /// was made ([`is_listed`]) changes in place; any other makes it again, with the
    /// same id, serial, connector index and container id (`IddCxMonitorUpdateModes`
    /// changes only the target's modes, and Windows does not use one the monitor did
    /// not list: O5, seen on a real PC).
    ///
    /// # Errors
    ///
    /// The statuses of INTERFACE.md, section 5, "UPDATE_MODE". When the new mode cannot
    /// be made, the old one is made again and the reply says
    /// [`UPDATE_OLD_MODE_RESTORED`]; when that fails too, the monitor is gone and the call
    /// fails.
    pub fn update_mode(
        &self,
        handle: HandleId,
        caller: Option<&Caller>,
        request: &UpdateModeRequest,
    ) -> Result<UpdateModeReply, Status> {
        let mode = Mode {
            width: request.width,
            height: request.height,
            refresh_mhz: request.refresh_mhz,
        };
        let cell = {
            let mut t = lock(&self.table);
            let state = t.usable(handle)?;
            request.validate()?;
            self.gate(&state, caller)?;
            let entry = t.owned(handle, request.monitor)?;
            prostir_display_edid::build(entry.serial, entry.name.as_bytes(), mode)
                .map_err(|_| Status::InvalidParameter)?;
            if entry.mode == mode {
                return Ok(UpdateModeReply {
                    outcome: UPDATE_IN_PLACE,
                    adapter_luid: entry.luid,
                    target_id: entry.target,
                });
            }
            let cell = Arc::clone(&entry.cell);
            t.current(request.monitor).ok_or(Status::DeviceNotReady)?;
            cell
        };

        let mut slot = lock(&cell);
        let (monitor, adapter, generation, again, made_with, at, flight) = {
            let mut t = lock(&self.table);
            let found = t
                .entry(request.monitor)
                .filter(|e| e.state == State::Live)
                .map(|e| {
                    let again = Again {
                        id: e.id,
                        serial: e.serial,
                        connector: e.connector,
                        name: e.name,
                        flags: e.flags,
                        mode: e.mode,
                    };
                    (again, e.made_with, (e.luid, e.target))
                });
            let current = t.current(request.monitor).is_some();
            let generation = t.generation;
            match (*slot, found, current) {
                (Some(monitor), Some((again, made_with, at)), true) => {
                    match self.begin(&mut t, generation) {
                        Some((adapter, flight)) => {
                            (monitor, adapter, generation, again, made_with, at, flight)
                        }
                        None => return Err(Status::DeviceNotReady),
                    }
                }
                (_, Some(_), false) => return Err(Status::DeviceNotReady),
                _ => return Err(Status::NotFound),
            }
        };

        let id = request.monitor;
        let result = if is_listed(made_with, mode) {
            let changed = self.idd.update_mode(monitor, mode);
            drop(flight);
            let mut t = lock(&self.table);
            if t.adapter.is_none() || t.generation != generation {
                // The adapter stopped meanwhile: the monitor is made again, with its
                // old mode, when it starts.
                Err(Status::DeviceNotReady)
            } else {
                changed.map(|()| {
                    if let Some(e) = t.entry_mut(id) {
                        e.mode = mode;
                    }
                    UpdateModeReply {
                        outcome: UPDATE_IN_PLACE,
                        adapter_luid: at.0,
                        target_id: at.1,
                    }
                })
            }
        } else {
            self.make_with_mode(&mut slot, (adapter, flight), generation, &again, mode)
        };
        drop(slot);
        if result == Err(Status::DeviceNotReady) {
            self.make_missed(id);
        }
        result
    }

    /// The made-again half of `UPDATE_MODE`: departs the monitor and makes it with
    /// `mode`, or else with its old mode, on the adapter of `generation` while it runs.
    fn make_with_mode(
        &self,
        slot: &mut Option<I::Monitor>,
        (adapter, flight): (I::Adapter, InFlight<'_, I>),
        generation: u64,
        again: &Again,
        mode: Mode,
    ) -> Result<UpdateModeReply, Status> {
        let id = again.id;
        // TODO(#4): no `Gone` or `Arrived` event for this: the id and target stay.
        if let Some(monitor) = slot.take() {
            self.idd.depart(monitor);
        }
        let first = self.create(adapter, &Again { mode, ..*again });
        drop(flight);
        // The new mode, or else the old one again, so that a refused mode leaves the
        // monitor as it was; or else nothing, and the monitor is gone. The old mode is
        // made only if the adapter still runs: the first call may have returned after
        // D0Exit stopped waiting for it, with the adapter destroyed.
        let made = match first {
            Ok(arrival) => Ok((arrival, mode, UPDATE_MADE_AGAIN)),
            Err(status) => {
                let flight = self.begin(&mut lock(&self.table), generation);
                match flight {
                    Some((adapter, _flight)) => self
                        .create(adapter, again)
                        .map(|arrival| (arrival, again.mode, UPDATE_OLD_MODE_RESTORED))
                        .map_err(|_| status),
                    None => Err(Status::DeviceNotReady),
                }
            }
        };
        let mut t = lock(&self.table);
        if t.adapter.is_none() || t.generation != generation {
            // Made, if at all, on an adapter that is gone, and Windows took it with
            // the adapter. The entry keeps its old mode and is made again when the
            // adapter starts.
            return Err(Status::DeviceNotReady);
        }
        match made {
            Ok((arrival, now, outcome)) => {
                *slot = Some(arrival.monitor);
                if let Some(e) = t.entry_mut(id) {
                    e.mode = now;
                    e.made_with = now;
                    e.made_on = generation;
                    e.luid = arrival.adapter_luid;
                    e.target = arrival.target_id;
                }
                // A success even when the old mode came back: the program must place the
                // monitor again, and a buffered call that fails returns no output.
                Ok(UpdateModeReply {
                    outcome,
                    adapter_luid: arrival.adapter_luid,
                    target_id: arrival.target_id,
                })
            }
            Err(status) => {
                t.monitors.retain(|e| e.id != id);
                // TODO(#4): a `Gone` event with `GONE_FAILED`.
                Err(status)
            }
        }
    }

    /// A call that held the monitor's lock found the adapter changed: if a newer one
    /// runs, `adapter_started` may have passed this monitor by while the lock was held,
    /// so it is made again now (once: `make_again` skips a monitor already made on it).
    fn make_missed(&self, id: u32) {
        let running = {
            let t = lock(&self.table);
            t.adapter.map(|_| t.generation)
        };
        if let Some(generation) = running {
            self.make_again(id, generation);
        }
    }

    /// Builds the EDID and makes the monitor in Windows.
    fn create(&self, adapter: I::Adapter, m: &Again) -> Result<Arrival<I::Monitor>, Status> {
        let edid = prostir_display_edid::build(m.serial, m.name.as_bytes(), m.mode)
            .map_err(|_| Status::Unsuccessful)?;
        self.idd.create_monitor(
            adapter,
            &NewMonitor {
                id: m.id,
                serial: m.serial,
                connector: m.connector,
                container_id: container_id(m.serial),
                mode: m.mode,
                edid: edid.as_bytes(),
                flags: m.flags,
            },
        )
    }

    /// `REMOVE`: removes a monitor of `handle` from Windows.
    ///
    /// # Errors
    ///
    /// [`Status::InvalidDeviceState`] before `VERSION`, [`Status::NotFound`] for a
    /// monitor the handle does not own or that is gone.
    pub fn remove(&self, handle: HandleId, request: &RemoveRequest) -> Result<(), Status> {
        let cell = {
            let mut t = lock(&self.table);
            t.usable(handle)?;
            let entry = t.owned(handle, request.monitor)?;
            entry.state = State::Departing;
            Arc::clone(&entry.cell)
        };
        self.depart(request.monitor, &cell);
        Ok(())
    }

    /// `SET_RENDER_ADAPTER`: the GPU that renders every monitor, kept until the driver
    /// host stops and applied again when the adapter restarts.
    ///
    /// # Errors
    ///
    /// [`Status::InvalidDeviceState`], [`Status::AccessDenied`], or what Windows said.
    pub fn set_render_adapter(
        &self,
        handle: HandleId,
        caller: Option<&Caller>,
        request: &SetRenderAdapterRequest,
    ) -> Result<(), Status> {
        let flight = {
            let mut t = lock(&self.table);
            let state = t.usable(handle)?;
            self.gate(&state, caller)?;
            t.render = request.luid;
            let generation = t.generation;
            self.begin(&mut t, generation)
        };
        match flight {
            Some((adapter, _flight)) => self.idd.set_render_adapter(adapter, request.luid),
            None => Ok(()),
        }
    }

    /// A handle closed (`EvtFileCleanup`): its monitors leave Windows and its state is
    /// forgotten. A monitor that `ADD` is still making departs when `ADD` ends.
    pub fn cleanup(&self, handle: HandleId) {
        let departing: Vec<_> = {
            let mut t = lock(&self.table);
            t.handles.remove(&handle);
            t.monitors
                .iter_mut()
                .filter(|e| e.owner == handle)
                .filter_map(|e| match e.state {
                    State::Creating => {
                        e.orphan = true;
                        None
                    }
                    State::Live => {
                        e.state = State::Departing;
                        Some((e.id, Arc::clone(&e.cell)))
                    }
                    State::Departing => None,
                })
                .collect()
        };
        for (id, cell) in departing {
            self.depart(id, &cell);
        }
    }

    /// Removes a monitor already marked [`State::Departing`]: from Windows if it is
    /// there, then from the table.
    fn depart(&self, id: u32, cell: &Mutex<Option<I::Monitor>>) {
        let mut slot = lock(cell);
        let flight = {
            let mut t = lock(&self.table);
            let generation = t.generation;
            t.current(id).and_then(|_| self.begin(&mut t, generation))
        };
        if let (Some(monitor), Some(_flight)) = (slot.take(), flight) {
            self.idd.depart(monitor);
        }
        lock(&self.table).monitors.retain(|e| e.id != id);
    }

    /// The adapter started (`EvtIddCxAdapterInitFinished` with success). After a
    /// restart, the open handles' monitors are made again with the same ids, serials
    /// and connector indexes; one that cannot be made again is dropped.
    pub fn adapter_started(&self, adapter: I::Adapter) {
        let (generation, render, again) = {
            let mut t = lock(&self.table);
            t.generation = t.generation.wrapping_add(1);
            t.adapter = Some(adapter);
            let again: Vec<_> = t
                .monitors
                .iter()
                .filter(|e| e.state == State::Live)
                .map(|e| e.id)
                .collect();
            let generation = t.generation;
            let render = (t.render != Luid::default())
                .then(|| {
                    self.begin(&mut t, generation)
                        .map(|(_, flight)| (t.render, flight))
                })
                .flatten();
            (generation, render, again)
        };
        if let Some((luid, _flight)) = render {
            // Only a preference: Windows may render elsewhere.
            let _ = self.idd.set_render_adapter(adapter, luid);
        }
        for id in again {
            self.make_again(id, generation);
        }
    }

    fn make_again(&self, id: u32, generation: u64) {
        let Some(cell) = lock(&self.table).entry(id).map(|e| Arc::clone(&e.cell)) else {
            return;
        };
        // A call still holding the monitor (stuck in Windows across a D0Exit that
        // stopped waiting) would block the adapter's start: that monitor is left to the
        // call, which makes it again when it ends (`make_missed`).
        let mut slot = match cell.try_lock() {
            Ok(slot) => slot,
            Err(TryLockError::Poisoned(slot)) => slot.into_inner(),
            Err(TryLockError::WouldBlock) => return,
        };
        let Some((again, adapter, flight)) = ({
            let mut t = lock(&self.table);
            let again = t
                .entry(id)
                .filter(|e| e.state == State::Live && e.made_on != generation)
                .map(|e| Again {
                    id,
                    serial: e.serial,
                    connector: e.connector,
                    name: e.name,
                    flags: e.flags,
                    mode: e.mode,
                });
            again.and_then(|again| {
                self.begin(&mut t, generation)
                    .map(|(adapter, flight)| (again, adapter, flight))
            })
        }) else {
            return;
        };
        let made = self.create(adapter, &again);
        drop(flight);
        let mut t = lock(&self.table);
        let fresh = t.adapter.is_some() && t.generation == generation;
        match made {
            Ok(arrival) if fresh => {
                *slot = Some(arrival.monitor);
                if let Some(e) = t.entry_mut(id) {
                    e.made_on = generation;
                    e.made_with = e.mode;
                    e.luid = arrival.adapter_luid;
                    e.target = arrival.target_id;
                }
                // TODO(#4): an `Arrived` event with the new CCD ids.
            }
            Err(_) if fresh => {
                *slot = None;
                t.monitors.retain(|e| e.id != id);
                // TODO(#4): a `Gone` event with `GONE_FAILED`.
            }
            // The adapter stopped again meanwhile: the monitor waits for its next start.
            _ => {
                *slot = None;
                drop(t);
                drop(slot);
                self.make_missed(id);
            }
        }
    }

    /// The adapter stopped (`EvtDeviceD0Exit`): its monitors are gone from Windows, and
    /// the table keeps them to make again when it starts. Returns once every call into
    /// Windows that started before has ended, since Windows destroys the adapter after,
    /// or after [`STOP_WAIT`]; then it returns `false` and the caller logs it. A call
    /// into IddCx that never returns would otherwise hold the device in D0Exit for good
    /// (ARCHITECTURE.md, O19).
    #[must_use]
    pub fn adapter_stopped(&self) -> bool {
        let mut t = lock(&self.table);
        t.adapter = None;
        let (_idle, waited) = self
            .idle
            .wait_timeout_while(t, self.stop_wait, |t| t.in_flight > 0)
            .unwrap_or_else(PoisonError::into_inner);
        !waited.timed_out()
    }

    /// A handle is closed for good (`EvtFileClose`, after every call on it ended): as
    /// [`Driver::cleanup`], again, for what a call still running at cleanup added.
    pub fn close(&self, handle: HandleId) {
        self.cleanup(handle);
    }
}

/// How long [`Driver::adapter_stopped`] waits for calls into Windows to end: far
/// longer than a call into IddCx should take, and short enough not to hold sleep up
/// for long. Not measured yet (O19).
pub const STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The sizes every monitor lists to Windows besides its own, at its own refresh rate,
/// so that `UPDATE_MODE` to one of them changes the mode in place (ARCHITECTURE.md,
/// section 4). Windows takes a monitor's list only when it arrives, and IddCx refused
/// a list of about 200 modes on a real PC (176 worked), so the list is short: the
/// common desktop and laptop sizes of each aspect ratio (16:9, 16:10, 4:3 and 5:4, 3:2),
/// ultrawide and super-ultrawide, square, and portrait, at most 7680 wide and 3840 high.
/// With the monitor's own mode, at most 44 ([`listed_timings`]).
pub const SIZES: [(u32, u32); 43] = [
    // 16:9
    (1280, 720),
    (1366, 768),
    (1600, 900),
    (1920, 1080),
    (2048, 1152),
    (2560, 1440),
    (2880, 1620),
    (3200, 1800),
    (3840, 2160),
    (5120, 2880),
    // 16:10
    (1280, 800),
    (1440, 900),
    (1680, 1050),
    (1920, 1200),
    (2560, 1600),
    (2880, 1800),
    (3840, 2400),
    // 4:3 and 5:4
    (640, 480),
    (800, 600),
    (1024, 768),
    (1280, 960),
    (1280, 1024),
    (1600, 1200),
    (2048, 1536),
    // 3:2
    (1920, 1280),
    (2160, 1440),
    (3000, 2000),
    // 21:9 and 64:27
    (2560, 1080),
    (3440, 1440),
    (3840, 1600),
    (5120, 2160),
    // 32:9
    (3840, 1080),
    (5120, 1440),
    (7680, 2160),
    // 1:1
    (1080, 1080),
    (1440, 1440),
    (2160, 2160),
    // Portrait
    (720, 1280),
    (1080, 1920),
    (1440, 2560),
    (2160, 3840),
    (1200, 1920),
    (1600, 2560),
];

/// The timings a monitor lists to Windows (`EvtIddCxParseMonitorDescription`), from
/// the timing of its EDID: that one first, then each of [`SIZES`] of another size, at
/// the same refresh rate. The driver has only the EDID there, so the list comes from
/// the timing, and `UPDATE_MODE` takes a size's timing from this same list.
#[must_use]
pub fn listed_timings(own: Timing) -> Vec<Timing> {
    let mut timings = Vec::with_capacity(SIZES.len().saturating_add(1));
    timings.push(own);
    let Some(refresh_mhz) = refresh_mhz(&own) else {
        return timings;
    };
    for &(width, height) in &SIZES {
        if (width, height) == (own.h_active, own.v_active) {
            continue;
        }
        let mode = Mode {
            width,
            height,
            refresh_mhz,
        };
        if let Ok(timing) = Timing::for_mode(mode) {
            timings.push(timing);
        }
    }
    timings
}

/// The listed timing of a size, for a monitor whose EDID has `own` ([`listed_timings`]).
#[must_use]
pub fn listed_timing(own: Timing, width: u32, height: u32) -> Option<Timing> {
    listed_timings(own)
        .into_iter()
        .find(|t| (t.h_active, t.v_active) == (width, height))
}

/// Whether a monitor made with `made_with` listed `mode`: the same refresh rate, and a
/// size of [`listed_timings`].
#[must_use]
pub fn is_listed(made_with: Mode, mode: Mode) -> bool {
    mode.refresh_mhz == made_with.refresh_mhz
        && Timing::for_mode(made_with)
            .is_ok_and(|own| listed_timing(own, mode.width, mode.height).is_some())
}

/// A timing's refresh rate in millihertz, rounded; `None` for an empty timing.
fn refresh_mhz(t: &Timing) -> Option<u32> {
    let h_total = u64::from(t.h_active.checked_add(t.h_blank)?);
    let v_total = u64::from(t.v_active.checked_add(t.v_blank)?);
    let pixels = h_total.checked_mul(v_total).filter(|&p| p > 0)?;
    // 10 kHz is 10^7 millihertz per pixel of a frame.
    let rate = u64::from(t.clock_10khz).checked_mul(10_000_000)?;
    let rounded = rate
        .checked_add(pixels.checked_div(2)?)?
        .checked_div(pixels)?;
    u32::try_from(rounded).ok().filter(|&r| r > 0)
}

/// The `ConnectorIndex` of a new monitor (ARCHITECTURE.md, section 4): `serial % 16`,
/// or the next index upward that `used` says is free, wrapping at 16.
pub fn connector_index(serial: u32, used: impl Fn(u32) -> bool) -> Option<u32> {
    let start = serial % MAX_MONITORS;
    (0..MAX_MONITORS)
        .map(|k| (start.wrapping_add(k)) % MAX_MONITORS)
        .find(|&c| !used(c))
}

/// The container id of the monitor with this serial: the same for the same serial in
/// every run, so Windows keeps the monitor's device node.
#[must_use]
pub const fn container_id(serial: u32) -> Guid {
    // A namespace of Prostir's own: `{xxxxxxxx-4bfc-4cca-aa3f-a7023db6921f}`, with the
    // serial in the first part.
    Guid {
        data1: serial,
        data2: 0x4BFC,
        data3: 0x4CCA,
        data4: [0xAA, 0x3F, 0xA7, 0x02, 0x3D, 0xB6, 0x92, 0x1F],
    }
}

/// A fraction, as `DISPLAYCONFIG_RATIONAL` holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rational {
    /// Numerator.
    pub numerator: u32,
    /// Denominator, never 0.
    pub denominator: u32,
}

impl Rational {
    /// `numerator / denominator` in lowest terms, made smaller (and inexact) only if
    /// it does not fit 32 bits.
    #[must_use]
    pub fn new(numerator: u64, denominator: u64) -> Self {
        let g = gcd(numerator, denominator).max(1);
        let (mut n, mut d) = (
            numerator.checked_div(g).unwrap_or(0),
            denominator.checked_div(g).unwrap_or(1),
        );
        while n > u64::from(u32::MAX) || d > u64::from(u32::MAX) {
            n >>= 1;
            d >>= 1;
        }
        Self {
            numerator: u32::try_from(n).unwrap_or(u32::MAX),
            denominator: u32::try_from(d.max(1)).unwrap_or(u32::MAX),
        }
    }
}

const fn gcd(mut a: u64, mut b: u64) -> u64 {
    while let Some(r) = a.checked_rem(b) {
        a = b;
        b = r;
    }
    a
}

/// A mode as IddCx describes it (`DISPLAYCONFIG_VIDEO_SIGNAL_INFO`), from the same
/// timing as the EDID, so that Windows and the EDID agree on the refresh rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signal {
    /// Pixels per second.
    pub pixel_rate: u64,
    /// Lines per second.
    pub h_sync: Rational,
    /// Frames per second.
    pub v_sync: Rational,
    /// Visible width and height.
    pub active: (u32, u32),
    /// Width and height with blanking.
    pub total: (u32, u32),
}

impl Signal {
    /// The signal of a timing.
    #[must_use]
    pub fn new(t: &Timing) -> Self {
        let pixel_rate = u64::from(t.clock_10khz).saturating_mul(10_000);
        let h_total = t.h_active.saturating_add(t.h_blank);
        let v_total = t.v_active.saturating_add(t.v_blank);
        Self {
            pixel_rate,
            h_sync: Rational::new(pixel_rate, u64::from(h_total)),
            v_sync: Rational::new(
                pixel_rate,
                u64::from(h_total).saturating_mul(u64::from(v_total)),
            ),
            active: (t.h_active, t.v_active),
            total: (h_total, v_total),
        }
    }
}
