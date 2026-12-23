//! The rules of Prostir Display without Windows: the monitor table, which handle owns
//! which monitor, the checks of every call, the limits, the session gate, each handle's
//! events, the texture ring's keys, the cursor shape and the `ConnectorIndex`
//! (ARCHITECTURE.md, section 2).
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
    ADD_HDR10, AddReply, AddRequest, CURSOR_SHAPE_BUFFER, CURSOR_SHAPE_OUTPUT_MAX,
    CursorShapeRequest, Event, FEATURE_HDR10, GONE_FAILED, GONE_SESSION, INTERFACE_MAJOR,
    INTERFACE_MINOR, MAX_HANDLES, MAX_HANDLES_PER_USER, MonitorName, RemoveRequest,
    SetRenderAdapterRequest, UPDATE_IN_PLACE, UPDATE_MADE_AGAIN, UPDATE_OLD_MODE_RESTORED,
    UpdateModeReply, UpdateModeRequest, VersionRequest, WAIT_EVENT_MAX_PENDING,
};
use prostir_driver_interface::{Guid, Luid, Message, Status};

mod events;
#[cfg(test)]
mod tests;

pub use events::{Cursor, EVENT_PLACES, Events, Frame, NewShape, Ring, Shape, Textures, Try};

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

    /// `handle` has events and pending `WAIT_EVENT` calls: complete them, each with
    /// [`Driver::take_event`]. Called without any lock held.
    fn wake(&self, handle: HandleId);

    /// The session of a handle with monitors left the console: run
    /// [`Driver::sweep_sessions`] soon, on a thread that is not a frame thread (it
    /// departs monitors, which stops their frame threads). Called without any lock held.
    fn session_left(&self);
}

/// What [`Driver::textures_begin`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Begin {
    /// Make the set: its generation, and the only user its security descriptor lets in.
    Make {
        /// The set's generation.
        generation: u32,
        /// The user of the monitor's handle.
        user: Sid,
    },
    /// The monitor is gone or departing: make nothing.
    Gone,
    /// The session gate is closed: make nothing now. Not a failure of the swap chain;
    /// the gate may open again.
    GateClosed,
}

/// A frame thread's ring of textures, for [`Driver::write_frame`]: the keyed mutexes
/// and the GPU copy in the driver, a fake in the tests.
pub trait Slots {
    /// Acquires texture `slot` with `key` and a timeout of 0 (`AcquireSync`).
    fn acquire(&mut self, slot: usize, key: u64) -> Acquired;

    /// Copies the frame into texture `slot`, which this thread has acquired.
    fn copy(&mut self, slot: usize);

    /// Overwrites texture `slot`, which this thread has acquired and copied a frame
    /// into, so that nothing of the frame can be read from it. Returns in bounded time,
    /// also when the GPU is slow or lost.
    fn wipe(&mut self, slot: usize);

    /// Releases texture `slot` with `key` (`ReleaseSync`); `false` if that failed.
    fn release(&mut self, slot: usize, key: u64) -> bool;
}

/// What [`Slots::acquire`] got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Acquired {
    /// The texture is this thread's until it is released.
    Taken,
    /// Not with that key now (`WAIT_TIMEOUT`).
    Busy,
    /// Abandoned, or the device is lost: this set is done.
    Lost,
}

/// What [`Driver::write_frame`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    /// The frame is in texture `slot`, released with key `number`.
    Into {
        /// The texture.
        slot: usize,
        /// The frame number, also its key.
        number: u64,
    },
    /// No texture was free: the frame is dropped.
    Dropped,
    /// The set is lost: the frame thread stops.
    Lost,
    /// The session gate is closed: the caller drops the set, which may still hold an
    /// acquired texture, and writes no more frames into it.
    GateClosed,
}

/// The set of textures the frame thread of one swap chain writes into: when a new one is
/// made, and when it is dropped. `S` is the set, the textures themselves in the driver.
#[derive(Debug)]
pub struct Current<S> {
    /// The set and the size of its textures.
    set: Option<((u32, u32), S)>,
    /// The textures could not be made for this swap chain: its frames are only drained.
    failed: bool,
}

impl<S> Default for Current<S> {
    fn default() -> Self {
        Self {
            set: None,
            failed: false,
        }
    }
}

impl<S> Current<S> {
    /// The set, if there is one now.
    pub fn set(&self) -> Option<&S> {
        self.set.as_ref().map(|(_, set)| set)
    }

    /// Writes a frame of monitor `id`, `size` large, with `write`
    /// ([`Driver::write_frame`]). With no set, or one of another size, it is made first
    /// with `make`, from its generation and the only user it is for; the old one is
    /// dropped before.
    ///
    /// A set that cannot be made is not tried again for this swap chain. A closed
    /// session gate is no failure: the set is dropped, and a later frame makes a new one
    /// if the gate opens again.
    pub fn frame<I: Idd>(
        &mut self,
        driver: &Driver<I>,
        id: u32,
        size: (u32, u32),
        make: impl FnOnce(u32, &Sid) -> Option<S>,
        write: impl FnOnce(&mut S) -> Written,
    ) -> Written {
        if self.failed {
            return Written::Dropped;
        }
        if self.set.as_ref().is_some_and(|(s, _)| *s != size) {
            self.set = None;
        }
        if self.set.is_none() {
            let Begin::Make { generation, user } = driver.textures_begin(id) else {
                return Written::Dropped;
            };
            self.set = make(generation, &user).map(|set| (size, set));
            self.failed = self.set.is_none();
        }
        let Some((_, set)) = self.set.as_mut() else {
            return Written::Dropped;
        };
        let written = write(set);
        if written == Written::GateClosed {
            self.set = None;
        }
        written
    }
}

/// The queue of a handle's waiting `WAIT_EVENT` calls: WDF's manual queue in the
/// driver, a fake in the tests. [`Driver::deliver`] completes the calls.
pub trait Waiting {
    /// A waiting call.
    type Call;

    /// Takes one waiting call of `handle` out of the queue; `None` if it has none there.
    fn retrieve(&self, handle: HandleId) -> Option<Self::Call>;

    /// Puts a call taken by [`Waiting::retrieve`] back. On an error the call is given
    /// back, still to be finished.
    ///
    /// # Errors
    ///
    /// The call, if the queue does not take it back.
    fn requeue(&self, call: Self::Call) -> Result<(), Self::Call>;

    /// Completes a call with `event`, or as cancelled for `None`.
    fn finish(&self, call: Self::Call, event: Option<&Event>);
}

/// What [`Driver::take_event`] found for a pending `WAIT_EVENT`.
#[allow(
    clippy::large_enum_variant,
    reason = "one at a time, on the stack, as the interface's `Event`"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    /// Complete the call with this event.
    Event(Event),
    /// No event: the call waits again.
    Nothing,
    /// The handle is closed: complete the call as cancelled.
    Closed,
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
    /// Each handle's undelivered events, made at its first `ADD`.
    events: BTreeMap<HandleId, Events>,
    monitors: Vec<Entry<M>>,
    /// The last monitor id given; ids are never 0 and never given twice.
    last_id: u32,
    /// The calls into [`Idd`] that are running ([`InFlight`]).
    in_flight: usize,
}

#[derive(Debug, Clone, Copy)]
struct HandleState {
    /// `WAIT_EVENT` calls waiting for an event.
    pending: u32,
    major: u16,
    /// The handle's minor: the lower of the program's and the driver's. The driver
    /// behaves as that minor (INTERFACE.md, section 4).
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
    /// The generation of its newest set of textures; 0 before the first.
    textures: u32,
    /// Its current cursor shape, behind a lock of its own, taken after the table's.
    shape: Arc<Mutex<Shape>>,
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

    /// Removes a monitor that never was, or was removed on request: from the table, and
    /// its place in its handle's events with whatever it had undelivered.
    fn forget(&mut self, id: u32) {
        let owner = self.entry(id).map(|e| e.owner);
        self.monitors.retain(|e| e.id != id);
        if let Some(events) = owner.and_then(|o| self.events.get_mut(&o)) {
            events.release(id);
        }
    }

    /// Removes a monitor that is gone (`GONE_*` `reason`); its handle, if that handle
    /// now has an event for a pending call.
    fn gone(&mut self, id: u32, reason: u32) -> Option<HandleId> {
        let owner = self.entry(id).map(|e| e.owner)?;
        self.monitors.retain(|e| e.id != id);
        self.events.get_mut(&owner)?.gone(id, reason);
        self.waiting(owner).then_some(owner)
    }

    /// Whether `handle` has both an event and a pending `WAIT_EVENT`.
    fn waiting(&self, handle: HandleId) -> bool {
        self.handles.get(&handle).is_some_and(|h| h.pending > 0)
            && self.events.get(&handle).is_some_and(Events::any)
    }

    /// Whether monitor `id` may post and write frames: the session gate (INTERFACE.md,
    /// section 11), the handle's session still being the console's.
    fn gate_for(&self, id: u32, console: Option<u32>) -> Posting {
        let Some(owner) = self
            .entry(id)
            .filter(|e| e.state != State::Departing)
            .map(|e| e.owner)
        else {
            return Posting::Gone;
        };
        let session = self
            .handles
            .get(&owner)
            .and_then(|h| h.caller)
            .map(|c| c.session);
        if console.is_none() || session != console {
            Posting::Left
        } else {
            Posting::Open(owner)
        }
    }
}

/// What [`Table::gate_for`] found for a monitor.
enum Posting {
    /// The gate is open; the monitor's handle.
    Open(HandleId),
    /// The monitor is gone or departing.
    Gone,
    /// The handle's session left the console.
    Left,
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
                events: BTreeMap::new(),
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
                pending: 0,
                major: request.interface_major,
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
            // A place in the handle's events, made at its first ADD; taken only by
            // monitors whose `Gone` the program has not read (`EVENT_PLACES`). Its own
            // status from minor 1; a handle of minor 0 gets the 1.0 answer.
            if !t.events.entry(handle).or_default().reserve(id) {
                return Err(if state.minor >= 1 {
                    Status::Retry
                } else {
                    Status::QuotaExceeded
                });
            }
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
                textures: 0,
                shape: Arc::default(),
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
                t.forget(id);
                return Err(Status::Cancelled);
            }
            let Some(started) = self.begin(&mut t, generation) else {
                t.forget(id);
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
                // Events made while Windows made it (a swap chain at once, for a place
                // Windows remembered) go out now that the program learns the id. The
                // reply may still reach the program after them (a completion port keeps
                // no order), so the program holds events of an id it does not know yet.
                if let Some(events) = t.events.get_mut(&handle) {
                    events.ready(id);
                }
                let wake = t.waiting(handle);
                drop(t);
                if wake {
                    self.idd.wake(handle);
                }
                Ok(AddReply {
                    monitor: id,
                    adapter_luid: arrival.adapter_luid,
                    target_id: arrival.target_id,
                })
            }
            Ok(arrival) => {
                // The handle closed, or the adapter stopped, while Windows made it.
                t.forget(id);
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
                t.forget(id);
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
        // No `Arrived` for this: the reply carries the CCD ids.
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
                let wake = t.gone(id, GONE_FAILED);
                drop(t);
                if let Some(handle) = wake {
                    self.idd.wake(handle);
                }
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
        // Removed on request: its undelivered events go, and no `Gone` comes.
        if let Some(events) = lock(&self.table).events.get_mut(&handle) {
            events.release(request.monitor);
        }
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
            t.events.remove(&handle);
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
                let mut owner = None;
                if let Some(e) = t.entry_mut(id) {
                    e.made_on = generation;
                    e.made_with = e.mode;
                    e.luid = arrival.adapter_luid;
                    e.target = arrival.target_id;
                    owner = Some(e.owner);
                }
                let wake = owner.filter(|&o| {
                    if let Some(events) = t.events.get_mut(&o) {
                        events.arrived(id, arrival.adapter_luid, arrival.target_id);
                    }
                    t.waiting(o)
                });
                drop(t);
                drop(slot);
                if let Some(handle) = wake {
                    self.idd.wake(handle);
                }
            }
            Err(_) if fresh => {
                *slot = None;
                let wake = t.gone(id, GONE_FAILED);
                drop(t);
                drop(slot);
                if let Some(handle) = wake {
                    self.idd.wake(handle);
                }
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
    /// `WAIT_EVENT`: the handle's next event, or `None` when the call is to wait. A
    /// waiting call counts as pending until [`Driver::take_event`] gives it an event,
    /// or [`Driver::wait_cancelled`].
    ///
    /// # Errors
    ///
    /// [`Status::InvalidDeviceState`] before `VERSION`, [`Status::QuotaExceeded`] with
    /// [`WAIT_EVENT_MAX_PENDING`] calls pending.
    pub fn wait_event(&self, handle: HandleId) -> Result<Option<Event>, Status> {
        let mut t = lock(&self.table);
        t.usable(handle)?;
        if let Some(event) = t.events.get_mut(&handle).and_then(Events::take) {
            return Ok(Some(event));
        }
        let h = t
            .handles
            .get_mut(&handle)
            .ok_or(Status::InvalidDeviceState)?;
        if h.pending >= WAIT_EVENT_MAX_PENDING {
            return Err(Status::QuotaExceeded);
        }
        h.pending = h.pending.saturating_add(1);
        Ok(None)
    }

    /// The event for one pending `WAIT_EVENT` of `handle`, from [`Idd::wake`] or right
    /// after the call was put to wait.
    pub fn take_event(&self, handle: HandleId) -> Taken {
        let mut t = lock(&self.table);
        if !t.handles.contains_key(&handle) {
            return Taken::Closed;
        }
        match t.events.get_mut(&handle).and_then(Events::take) {
            Some(event) => {
                if let Some(h) = t.handles.get_mut(&handle) {
                    h.pending = h.pending.saturating_sub(1);
                }
                Taken::Event(event)
            }
            None => Taken::Nothing,
        }
    }

    /// Completes `handle`'s waiting `WAIT_EVENT` calls in `queue` while it has events
    /// ([`Idd::wake`], and right after a call was put to wait); a call of a handle
    /// that closed is cancelled.
    ///
    /// A call found with no event is outside the queue until it is put back, and a
    /// wake on another thread in that time finds no call to complete. So after putting
    /// it back this looks again, and goes on while there is an event to give or the
    /// handle closed.
    pub fn deliver(&self, queue: &impl Waiting, handle: HandleId) {
        while let Some(call) = queue.retrieve(handle) {
            match self.take_event(handle) {
                Taken::Event(event) => queue.finish(call, Some(&event)),
                Taken::Closed => queue.finish(call, None),
                Taken::Nothing => {
                    if let Err(call) = queue.requeue(call) {
                        self.wait_cancelled(handle);
                        queue.finish(call, None);
                        return;
                    }
                    if !self.deliverable(handle) {
                        return;
                    }
                }
            }
        }
    }

    /// Whether [`Driver::take_event`] would find something for `handle`: an event, or
    /// the handle closed.
    fn deliverable(&self, handle: HandleId) -> bool {
        let t = lock(&self.table);
        !t.handles.contains_key(&handle) || t.events.get(&handle).is_some_and(Events::any)
    }

    /// A pending `WAIT_EVENT` of `handle` ended without an event (cancelled).
    pub fn wait_cancelled(&self, handle: HandleId) {
        if let Some(h) = lock(&self.table).handles.get_mut(&handle) {
            h.pending = h.pending.saturating_sub(1);
        }
    }

    /// A frame thread is about to make a new set of textures for monitor `id`: the
    /// generation they get, and the user of the monitor's handle, the only one their
    /// security descriptor lets in; or why it makes none now (see [`Driver::may_copy`]).
    pub fn textures_begin(&self, id: u32) -> Begin {
        let console = self.idd.console_session();
        let mut t = lock(&self.table);
        let owner = match t.gate_for(id, console) {
            Posting::Open(owner) => owner,
            Posting::Gone => return Begin::Gone,
            Posting::Left => {
                drop(t);
                self.idd.session_left();
                return Begin::GateClosed;
            }
        };
        let Some(user) = t.handles.get(&owner).and_then(|h| h.caller).map(|c| c.user) else {
            return Begin::Gone;
        };
        let Some(e) = t.entry_mut(id) else {
            return Begin::Gone;
        };
        e.textures = match e.textures.wrapping_add(1) {
            0 => 1,
            g => g,
        };
        Begin::Make {
            generation: e.textures,
            user,
        }
    }

    /// Writes a frame of monitor `id` into its ring of textures: takes a texture by the
    /// key rules ([`Ring::tries`]), copies the frame into it and releases it with the
    /// next frame number, which `number` holds. The session gate is checked before a
    /// texture is taken and again before it is released, so that a frame copied while
    /// the console changed is never given a key a program could acquire it with. A keyed
    /// mutex does not stop every reader (ARCHITECTURE.md, section 5), so the frame is
    /// also overwritten; the texture stays acquired, and the caller drops the set.
    pub fn write_frame(
        &self,
        id: u32,
        ring: &mut Ring,
        number: &mut u64,
        slots: &mut impl Slots,
    ) -> Written {
        if !self.may_copy(id) {
            return Written::GateClosed;
        }
        let mut taken = None;
        for t in ring.tries() {
            match slots.acquire(t.slot, t.key) {
                Acquired::Taken => {
                    taken = Some(t.slot);
                    break;
                }
                Acquired::Busy => {}
                Acquired::Lost => return Written::Lost,
            }
        }
        // The program holds all three: the frame is dropped, the newest wins.
        let Some(slot) = taken else {
            return Written::Dropped;
        };
        slots.copy(slot);
        if !self.may_copy(id) {
            slots.wipe(slot);
            return Written::GateClosed;
        }
        let next = number.saturating_add(1);
        if !slots.release(slot, next) {
            return Written::Lost;
        }
        *number = next;
        ring.wrote(slot, next);
        Written::Into { slot, number: next }
    }

    /// Posts an event of monitor `id` to its handle, if the session gate lets it
    /// (INTERFACE.md, section 11): the handle's session is still the console's. If not,
    /// nothing is posted, and [`Idd::session_left`] has the handle's monitors removed.
    fn post(&self, id: u32, push: impl FnOnce(&mut Table<I::Adapter, I::Monitor>, HandleId)) {
        let console = self.idd.console_session();
        let wake = {
            let mut t = lock(&self.table);
            let owner = match t.gate_for(id, console) {
                Posting::Open(owner) => owner,
                Posting::Gone => return,
                Posting::Left => {
                    drop(t);
                    self.idd.session_left();
                    return;
                }
            };
            push(&mut t, owner);
            t.waiting(owner).then_some(owner)
        };
        if let Some(handle) = wake {
            self.idd.wake(handle);
        }
    }

    /// Whether a frame of monitor `id` may go into its textures: the monitor is live and
    /// the session gate is open (INTERFACE.md, section 11). The frame thread asks before
    /// it takes a texture, so that no frame is written where a program of a session
    /// that left the console can still read it. If the gate is closed,
    /// [`Idd::session_left`] has the handle's monitors removed.
    pub fn may_copy(&self, id: u32) -> bool {
        let console = self.idd.console_session();
        let gate = lock(&self.table).gate_for(id, console);
        match gate {
            Posting::Open(_) => true,
            Posting::Gone => false,
            Posting::Left => {
                self.idd.session_left();
                false
            }
        }
    }

    /// Monitor `id` has a new set of textures; posted only if it is still the newest.
    pub fn post_textures(&self, id: u32, textures: Textures) {
        self.post(id, |t, owner| {
            if t.entry(id)
                .is_some_and(|e| e.textures == textures.generation)
                && let Some(events) = t.events.get_mut(&owner)
            {
                events.textures(id, textures);
            }
        });
    }

    /// Monitor `id` has a new frame; posted only if its textures are the newest.
    pub fn post_frame(&self, id: u32, frame: Frame) {
        self.post(id, |t, owner| {
            if t.entry(id).is_some_and(|e| e.textures == frame.generation)
                && let Some(events) = t.events.get_mut(&owner)
            {
                events.frame(id, frame);
            }
        });
    }

    /// Monitor `id`'s cursor moved or changed; `shape` is a new shape, kept as the
    /// current one with a new id only if the session gate lets the event through. A
    /// shape larger than `CURSOR_MAX_SIDE` is not kept and drops the old one: while
    /// the monitor has no shape, the event says hidden, with shape id 0.
    pub fn post_cursor(
        &self,
        id: u32,
        x: i32,
        y: i32,
        visible: bool,
        shape: Option<&NewShape<'_>>,
    ) {
        self.post(id, |t, owner| {
            let Some(store) = t.entry(id).map(|e| Arc::clone(&e.shape)) else {
                return;
            };
            let shape_id = {
                let mut store = lock(&store);
                match shape {
                    Some(new) => store.set(new),
                    None => store.id(),
                }
            };
            if let Some(events) = t.events.get_mut(&owner) {
                events.cursor(
                    id,
                    Cursor {
                        x,
                        y,
                        visible: visible && shape_id != 0,
                        shape_id,
                    },
                );
            }
        });
    }

    /// `CURSOR_SHAPE`: writes the shape into `out`, the call's output buffer; the bytes
    /// written.
    ///
    /// # Errors
    ///
    /// [`Status::InvalidDeviceState`] before `VERSION`, [`Status::BufferTooSmall`] for
    /// a buffer shorter than [`CURSOR_SHAPE_BUFFER`], [`Status::InvalidParameter`] for
    /// one longer than [`CURSOR_SHAPE_OUTPUT_MAX`], [`Status::NotFound`] for a monitor
    /// the handle does not own or a shape that is not current.
    pub fn cursor_shape(
        &self,
        handle: HandleId,
        request: &CursorShapeRequest,
        out: &mut [u8],
    ) -> Result<usize, Status> {
        let shape = {
            let mut t = lock(&self.table);
            t.usable(handle)?;
            if out.len() < CURSOR_SHAPE_BUFFER {
                return Err(Status::BufferTooSmall);
            }
            if out.len() > CURSOR_SHAPE_OUTPUT_MAX {
                return Err(Status::InvalidParameter);
            }
            Arc::clone(&t.owned(handle, request.monitor)?.shape)
        };
        lock(&shape).write(request.id, out)
    }

    /// Removes the monitors of every handle whose session is not the console's, and
    /// sends each a `Gone` with `GONE_SESSION` (the session gate, INTERFACE.md,
    /// section 11). Run after [`Idd::session_left`], on a thread that is not a frame
    /// thread.
    pub fn sweep_sessions(&self) {
        let console = self.idd.console_session();
        let away: Vec<_> = {
            let mut t = lock(&self.table);
            let sessions: BTreeMap<HandleId, Option<u32>> = t
                .handles
                .iter()
                .map(|(&h, s)| (h, s.caller.map(|c| c.session)))
                .collect();
            t.monitors
                .iter_mut()
                .filter(|e| e.state == State::Live)
                .filter(|e| {
                    console.is_none() || sessions.get(&e.owner).copied().flatten() != console
                })
                .map(|e| {
                    e.state = State::Departing;
                    (e.owner, e.id, Arc::clone(&e.cell))
                })
                .collect()
        };
        for (_, id, cell) in &away {
            self.depart(*id, cell);
        }
        let mut wake: Vec<HandleId> = {
            let mut t = lock(&self.table);
            for (owner, id, _) in &away {
                if let Some(events) = t.events.get_mut(owner) {
                    events.gone(*id, GONE_SESSION);
                }
            }
            away.iter()
                .map(|&(owner, ..)| owner)
                .filter(|&o| t.waiting(o))
                .collect()
        };
        wake.sort_unstable();
        wake.dedup();
        for handle in wake {
            self.idd.wake(handle);
        }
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
