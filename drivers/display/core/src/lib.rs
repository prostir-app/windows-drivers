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
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

pub use prostir_display_edid::{Mode, Timing};
use prostir_driver_interface::display::{
    ADD_HDR10, AddReply, AddRequest, FEATURE_HDR10, INTERFACE_MAJOR, INTERFACE_MINOR, MAX_HANDLES,
    MAX_HANDLES_PER_USER, MonitorName, RemoveRequest, SetRenderAdapterRequest, UpdateModeRequest,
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
    /// The one mode.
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
}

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
    /// nothing. A handle opened for reading only gets no state: it can make no other
    /// call. The reply is the same either way.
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
        if !writer || t.handles.contains_key(&handle) {
            return Ok(());
        }
        let user = caller.as_ref().map(|c| c.user);
        let users = t
            .handles
            .values()
            .filter(|h| h.caller.as_ref().map(|c| c.user) == user)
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
                state: State::Creating,
                orphan: false,
                made_on: generation,
                cell: Arc::clone(&cell),
            });
            (id, connector, edid, generation, cell)
        };

        let mut slot = lock(&cell);
        let (adapter, flight) = {
            let mut t = lock(&self.table);
            let orphan = t.entry(id).is_none_or(|e| e.orphan);
            match (orphan, self.begin(&mut t, generation)) {
                (false, Some(started)) => started,
                (orphan, _) => {
                    t.monitors.retain(|e| e.id != id);
                    return Err(if orphan {
                        Status::Cancelled
                    } else {
                        Status::DeviceNotReady
                    });
                }
            }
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

    /// `UPDATE_MODE`: gives a monitor of `handle` a new mode; it keeps its id, serial
    /// and place.
    ///
    /// # Errors
    ///
    /// The statuses of INTERFACE.md, section 5, "UPDATE_MODE".
    pub fn update_mode(
        &self,
        handle: HandleId,
        caller: Option<&Caller>,
        request: &UpdateModeRequest,
    ) -> Result<(), Status> {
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
                return Ok(());
            }
            let cell = Arc::clone(&entry.cell);
            t.current(request.monitor).ok_or(Status::DeviceNotReady)?;
            cell
        };

        let mut slot = lock(&cell);
        let (monitor, adapter, generation, again, flight) = {
            let mut t = lock(&self.table);
            let found = t
                .entry(request.monitor)
                .filter(|e| e.state == State::Live)
                .map(|e| Again {
                    id: e.id,
                    serial: e.serial,
                    connector: e.connector,
                    name: e.name,
                    flags: e.flags,
                    mode: e.mode,
                });
            let current = t.current(request.monitor).is_some();
            let generation = t.generation;
            match (*slot, found, current) {
                (Some(monitor), Some(again), true) => match self.begin(&mut t, generation) {
                    Some((adapter, flight)) => (monitor, adapter, generation, again, flight),
                    None => return Err(Status::DeviceNotReady),
                },
                (_, Some(_), false) => return Err(Status::DeviceNotReady),
                _ => return Err(Status::NotFound),
            }
        };
        // `IddCxMonitorUpdateModes` changes only the target's modes, and Windows does not
        // use one outside the EDID's (O5, seen on a real PC): the monitor leaves and comes
        // back with a new EDID and the same id, serial, connector index and container id,
        // so its target id stays.
        // TODO(#4): no `Gone` or `Arrived` event for this: the id and target stay.
        self.idd.depart(monitor);
        *slot = None;
        let made = self.create(adapter, &Again { mode, ..again });
        let result = match made {
            Ok(arrival) => Ok((arrival, mode)),
            // The old mode again, so that a refused mode leaves the monitor as it was.
            Err(status) => match self.create(adapter, &again) {
                Ok(arrival) => Err((Some((arrival, again.mode)), status)),
                Err(_) => Err((None, status)),
            },
        };
        drop(flight);
        let mut t = lock(&self.table);
        let (made, status) = match result {
            Ok(made) => (Some(made), Ok(())),
            Err((made, status)) => (made, Err(status)),
        };
        match made {
            Some((arrival, now)) => {
                *slot = Some(arrival.monitor);
                if let Some(e) = t.entry_mut(request.monitor) {
                    e.mode = now;
                    e.made_on = generation;
                }
            }
            None => {
                t.monitors.retain(|e| e.id != request.monitor);
                // TODO(#4): a `Gone` event with `GONE_FAILED`.
            }
        }
        status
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
        let mut slot = lock(&cell);
        let Some((again, adapter, flight)) = ({
            let mut t = lock(&self.table);
            let again = t
                .entry(id)
                .filter(|e| e.state == State::Live)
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
        match made {
            Ok(arrival) => {
                *slot = Some(arrival.monitor);
                if let Some(e) = t.entry_mut(id) {
                    e.made_on = generation;
                }
                // TODO(#4): an `Arrived` event with the new CCD ids.
            }
            Err(_) => {
                *slot = None;
                t.monitors.retain(|e| e.id != id);
                // TODO(#4): a `Gone` event with `GONE_FAILED`.
            }
        }
    }

    /// The adapter stopped (`EvtDeviceD0Exit`): its monitors are gone from Windows, and
    /// the table keeps them to make again when it starts. Returns once every call into
    /// Windows that started before has ended, since Windows destroys the adapter after.
    pub fn adapter_stopped(&self) {
        let mut t = lock(&self.table);
        t.adapter = None;
        let _idle = self
            .idle
            .wait_while(t, |t| t.in_flight > 0)
            .unwrap_or_else(PoisonError::into_inner);
    }

    /// A handle is closed for good (`EvtFileClose`, after every call on it ended): as
    /// [`Driver::cleanup`], again, for what a call still running at cleanup added.
    pub fn close(&self, handle: HandleId) {
        self.cleanup(handle);
    }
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
