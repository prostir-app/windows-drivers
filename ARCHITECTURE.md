# Prostir Display architecture

How Prostir's Windows virtual monitor driver is built, so that a new contributor can
change it in the same way. It names real crates, modules and Windows calls. It describes
the design that new code follows; where the code does not follow it yet, the code has a
defect.

Other documents: [INTERFACE.md](INTERFACE.md) (the control interface, the source for
every byte between the program and the driver), [AGENTS.md](AGENTS.md) (the rules for
changing this repository), [README.md](README.md) (building and testing) and
[CHANGELOG.md](CHANGELOG.md). The decisions behind this design, with their reasons, are
recorded in `design/windows-driver.md` of
[prostir-app/prostir](https://github.com/prostir-app/prostir); where the two say the same
thing, this repository is the source.

Statements about IddCx, UMDF or Windows behaviour that only a real PC can confirm are
marked "To check on a real PC" with a number from the [Open](#11-open) list.

## 1. What the driver is and is not

Prostir Display is a user-mode driver (UMDF 2) on IddCx, Windows' indirect display class
extension. It gives Windows virtual monitors that the Prostir program streams to a
headset. Device Manager shows it as "Prostir Display"; the DLL is `prostir_display.dll`.

It is:

- one root-enumerated display adapter (`Root\ProstirDisplay`), installed by Prostir's
  installer;
- monitors made and removed one at a time when the program asks, each with one mode and
  an EDID with the program's screen id as its serial number;
- the drain of every monitor's swap chain, with each frame copied into a texture the
  program can open, and the hardware cursor handed over as shape and position;
- Windows 11 22H2 and later (IddCx 1.9 and later), x64 and ARM64.

It is not:

- a kernel driver: a bug ends the driver host, not Windows;
- a capture of physical screens (the program uses Desktop Duplication for those);
- an encoder, a network service or a user interface;
- the owner of any policy: which monitors exist, their size, where they go, the scale,
  the limits and the choice of GPU are the program's;
- persistent: it keeps nothing on disk and makes no monitor by itself. Windows itself
  remembers each monitor's place and scale by its EDID;
- a general virtual display driver: the interface serves Prostir and promises only what
  INTERFACE.md says.

## 2. The parts

A Cargo workspace. Each driver is its own crate under `drivers/`; `interface/` holds what
the drivers share with the program.

| Crate | Path | Owns | Must not |
|---|---|---|---|
| `prostir-driver-interface` | `interface/` | The control interface: GUIDs, IOCTL codes, structures, constants, encoding and decoding by the append rule. `no_std`, no `unsafe`; the program compiles it too. | Know about IddCx, WDF, threads or the program. |
| `prostir-display-edid` | `drivers/display/edid/` | The EDID of one monitor from its serial, name and mode. `no_std`, no `unsafe`. | Allocate, or know about IddCx. |
| `prostir-display-core` | `drivers/display/core/` | The driver's rules without Windows: the monitor table, handle ownership, request validation, the session gate, the event space and its merging, the choice of texture and key, when a set of textures is made and dropped, `ConnectorIndex`. Everything Windows does reaches it through a trait (`Idd`), which tests fake. | Call Windows, or be `unsafe`. |
| `prostir-display` | `drivers/display/` | The `cdylib`: `DriverEntry`, the WDF device, the IddCx bindings (`build.rs`, `src/iddcx.rs`), the callbacks (`src/callbacks.rs`), the IOCTL dispatch (`src/ioctl.rs`), the frame threads and D3D11 (through the `windows` crate, section 5). It implements `Idd` over IddCx. | Hold rules that could live in `core`. |

### Who owns which state

| State | Owner | Who changes it |
|---|---|---|
| The adapter: started or not, its `IDDCX_ADAPTER`, its LUID | `core::Table`, in the WDF device context | `EvtDeviceD0Entry`, `EvtIddCxAdapterInitFinished`, `EvtDeviceD0Exit` |
| Monitors: id, owning handle, serial, mode, name, flags, `ConnectorIndex`, `IDDCX_MONITOR`, CCD ids | `core::Table` | The IOCTL dispatch (`ADD`, `UPDATE_MODE`, `REMOVE`), handle cleanup, the session gate, adapter restart |
| Handles: version and minor, user and session (from the first `VersionRequest`), pending `WAIT_EVENT` calls; only handles opened for writing whose caller was read, at most 64 and 8 per user | `core::Table`, keyed by `WDFFILEOBJECT` | The IOCTL dispatch, handle cleanup and close |
| Whether a handle was opened for writing | The `WDFFILEOBJECT`'s context, set by `EvtDeviceFileCreate` from the create request's desired access | Written once, before any call on the handle |
| Render GPU preference | `core::Table` | `SET_RENDER_ADAPTER` |
| A handle's undelivered events, and its waiting `WAIT_EVENT` count | `core::Events`, one per handle, in `core::Table` | Frame threads and the table write; `WAIT_EVENT`, its delivery and cleanup read |
| A handle's waiting `WAIT_EVENT` calls | The driver's manual queue (`WdfIoQueueDispatchManual`, not power managed) | `WAIT_EVENT` puts a call there; delivery, cancellation and cleanup take it out |
| A monitor's texture generation | `core::Table`, per monitor, kept when it is made again | Its frame thread, at each new set |
| A monitor's swap chain, D3D11 device, texture ring, frame numbers, keys | That monitor's frame thread, alone | The frame thread; others only signal its stop event |
| The current cursor shape of a monitor | `core::Shape` per monitor, behind a lock of its own | Its frame thread writes (through the session gate); `CURSOR_SHAPE` reads |
| A monitor's mode, for IddCx's mode callbacks | The `IDDCX_MONITOR`'s WDF context | Written once, before arrival (a new mode is a new `IDDCX_MONITOR`, section 4); read by `QueryTargetModes` |

One `Mutex` guards the table, the handles' events included. A cursor shape's lock is
taken after the table's and never the other way. No lock is held while calling IddCx, WDF or D3D11,
or while completing a request: the code takes what it needs under the lock, lets go,
then calls out. The one exception is each monitor's own lock in `core`, which holds its
`IDDCX_MONITOR`: it is taken before the table's and held across that monitor's
`IddCxMonitorCreate`, `IddCxMonitorArrival` and `IddCxMonitorDeparture`, so that two
calls on one monitor never overlap. No callback takes it. This matters because IddCx may call back into the driver from inside a
call (To check on a real PC: O4).

## 3. Threads and callbacks

All of the driver runs in a UMDF driver host (`WUDFHost.exe`) as LocalService. WDF and
IddCx call it on their own threads; the driver adds one thread per monitor with a swap
chain. Every callback is `extern "C"`, the ABI of the function pointer types bindgen
makes from the WDK's headers, since Rust does not convert an `extern "system"`
function to an `extern "C"` pointer. On x64 and ARM64 the two are the same calling
convention (`__stdcall` exists only on 32-bit x86). `DriverEntry`, exported by name, is
`extern "system"`.

| Callback | Thread | Does | May block |
|---|---|---|---|
| `DriverEntry`, `EvtDriverDeviceAdd` | WDF, once | Device, file object callbacks, IddCx config, device interface. | Short work only. |
| `EvtDeviceD0Entry` | WDF power | `IddCxAdapterInitAsync` with `MaxMonitorsSupported` = 16. | No. |
| `EvtIddCxAdapterInitFinished` | IddCx | Marks the adapter started; after a restart, makes the open handles' monitors again. | No. |
| `EvtDeviceD0Exit` | WDF power | Marks the adapter stopped, then waits for the calls into IddCx already running (`core`'s count of calls in flight): Windows destroys the adapter and its monitors after it returns. Each such call checks under the table lock that its adapter still runs. | Only for those calls, at most 10 s (`core::STOP_WAIT`, O19). |
| `EvtIddCxDeviceIoControl` | IddCx's queue | Validates and runs a call, or parks a `WAIT_EVENT`. | No: it completes or parks the request and returns. Whether IddCx calls it in parallel is To check (O4). |
| `EvtIddCxParseMonitorDescription` | IddCx | Reads the one mode from the EDID bytes it is given: the detailed timing, or for a mode the detailed timing cannot hold the DisplayID block. | No; it needs no lock. |
| `EvtIddCxMonitorGetDefaultDescriptionModes` | IddCx | None: every monitor has an EDID. | No. |
| `EvtIddCxMonitorQueryTargetModes` | IddCx | The monitor's one mode, from its WDF context. | No. |
| `EvtIddCxAdapterCommitModes` | IddCx | Accepts. | No. |
| `EvtIddCxMonitorAssignSwapChain` | IddCx | Starts the monitor's frame thread. | No. |
| `EvtIddCxMonitorUnassignSwapChain` | IddCx | Signals the frame thread to stop and joins it. | Only for the join, which is bounded: the frame thread waits at most 100 ms at a time. |
| `EvtDeviceFileCreate` | WDF, when a handle opens | Marks the handle if it was opened for writing. | No. |
| `EvtFileCleanup` | WDF, when a handle closes | Removes the handle's monitors and cancels its pending calls. | Only on `IddCxMonitorDeparture`. |
| `EvtFileClose` | WDF, after every call on the handle ended | The same as cleanup again, for what a call still running at cleanup added (a `VERSION`, an `ADD`). | Only on `IddCxMonitorDeparture`. |
| `EvtIoCanceledOnQueue` | WDF, when a waiting `WAIT_EVENT` is cancelled | Counts it out and completes it as cancelled. | No. |
| The session work item | WDF's, when a frame thread found its handle's session away from the console | Removes the monitors of every handle whose session is not the console's, and sends each `Gone` with `GONE_SESSION`. A frame thread cannot: departing its own monitor waits for it to end. | Only on `IddCxMonitorDeparture`. |
| Frame thread | The driver's, one per assigned swap chain, MMCSS "Distribution" | Drains the swap chain, copies frames, reads the cursor, posts events, and completes waiting `WAIT_EVENT` calls with them. | Waits on its stop event, the next-surface event and the cursor event, with a timeout. Never on the program. |

A panic anywhere aborts the driver host (`panic = "abort"`). That is the backstop, not a
way to handle errors: code on these threads returns an `NTSTATUS` or an `HRESULT` and
never panics (section 9).

## 4. The life of a monitor

1. **ADD.** The dispatch validates the request (INTERFACE.md, section 5), checks the
   session gate and the limits, builds the EDID and picks a `ConnectorIndex`.
2. **Create.** `IddCxMonitorCreate` with the EDID, the connector index and a container
   id derived from the serial; the mode's timing goes into the monitor's WDF context
   first.
3. **Arrival.** `IddCxMonitorArrival` gives the display adapter's LUID and the target id.
   During it Windows asks for the modes: `ParseMonitorDescription` lists the EDID's own
   mode and the other sizes (Listed modes, below), `QueryTargetModes` the current one.
   The table now holds the monitor and the call answers `AddReply`. Windows may assign a
   swap chain already during the arrival (a place it remembered for the serial); the
   monitor's events are then held until the `ADD` is about to answer, and released just
   before the reply completes, so they normally reach the program first; the program
   holds events of an id it does not know yet (the owner's decision on #10).
4. **Placed.** The program adds the monitor to the desktop through CCD. Windows commits
   the mode (`CommitModes`) and assigns a swap chain.
5. **Active.** `AssignSwapChain` starts the frame thread, which makes the textures and
   sends `Textures`, then a `Frame` for each new frame (section 5).
6. **Inactive.** `UnassignSwapChain` stops the frame thread: on a mode change, a GPU
   change or reset, sleep, or when the program takes the monitor off the desktop. The
   textures go with the frame thread; the program keeps those it has opened. A new swap
   chain brings a new generation.
7. **Mode change.** `IddCxMonitorUpdateModes` changes only the target's modes, and
   Windows uses only a mode the monitor listed when it arrived (O5). So `UPDATE_MODE`
   to a listed size at the same refresh rate calls `IddCxMonitorUpdateModes` with that
   size's listed timing: the mode changes in place, and the reply says
   `UPDATE_IN_PLACE`. Any other mode departs the monitor and makes it again with the new
   EDID and the same id, serial, `ConnectorIndex` and container id, and the reply says
   `UPDATE_MADE_AGAIN`. Windows may move its windows. It gave the monitor the same target
   id on a real PC and on the runner, but that is its choice, not a promise. If Windows refuses the new mode,
   the old one is made again and the call succeeds with `UPDATE_OLD_MODE_RESTORED`, so
   that the program learns to place it again; if that fails too, the call fails and the
   monitor is gone (`Gone` with `GONE_FAILED`).
8. **REMOVE.** `REMOVE`, handle cleanup, the session gate or a failure calls
   `IddCxMonitorDeparture`; Windows unassigns the swap chain first. The id is dead.

### EDID

- Manufacturer `PSR` (one constant, `MANUFACTURER`), product code `0x0001`, so Windows
  names the monitors `DISPLAY\PSR0001`; the serial number is the program's screen id, in
  the serial field and as text.
- One detailed timing in CVT reduced blanking version 2 (VESA CVT 1.2), horizontal and
  vertical: horizontal blanking 80, front porch 8, sync 32; vertical sync 8, back porch
  6, front porch the rest of at least 460 us of blanking, and at least 1 line. The code's
  comments name this standard and take no values from version 1.
- The pixel clock is rounded down to the EDID's 10 kHz step, and the mode given to IddCx
  (`QueryTargetModes`) is made from the same timing, so Windows and the EDID agree on the
  refresh rate.
- A mode a detailed timing cannot hold (over 4095 pixels, a pixel clock over
  655.35 MHz, or a vertical front porch over 63 lines, as at 2560 x 1440 and 144 Hz)
  goes into a DisplayID 1.3 extension block; the base block then keeps
  1920 x 1080 at 60 Hz for readers without DisplayID.
- Golden tests pin the whole 128-byte and 256-byte EDIDs for a few modes, byte for byte.

### Listed modes

Windows takes a monitor's modes once, when it arrives, and changes a mode in place only
to one of them (O5). So a monitor lists its own mode, preferred, and the sizes of
`core::SIZES`, the one list in the code, at the same refresh rate: 43 sizes, so at most
44 modes. IddCx failed `IddCxMonitorArrival` with about 200 modes on a real PC, and 176
worked (O5), so the list stays well under that. It holds the common sizes of each shape
a person picks for a second screen: 16:9 from 1280 x 720 to 5120 x 2880, 16:10 from
1280 x 800 to 3840 x 2400, 4:3 and 5:4 from 640 x 480 to 2048 x 1536, 3:2 (1920 x 1280,
2160 x 1440, 3000 x 2000), 21:9 and 32:9 ultrawides up to 7680 x 2160, three squares,
and portrait 9:16 and 10:16. A size that has no timing at the refresh rate is left out.

`ParseMonitorDescription` has only the EDID, so the list is made from the EDID's own
timing (`core::listed_timings`): the refresh rate is read back from it, and each size
gets the CVT-RB v2 timing at that rate. `UPDATE_MODE` takes the size's timing from the
same function, so the mode it gives `IddCxMonitorUpdateModes` is always one Windows was
given. The rate read back may differ from the one asked for, the more so the slower and
smaller the monitor's own mode: at most 0.1 % from 50 Hz, 0.15 % from 30 Hz, 0.4 % from
10 Hz, and 3 % below (a test sweeps every size from 1 to 500 Hz).

### ConnectorIndex

IddCx needs a connector index from 0 to 15 per monitor. Windows may remember a monitor's
place by it as well as by the EDID (To check: O15), and the driver keeps nothing on
disk, so the index follows from the serial alone: the driver takes `serial % 16`, or if
another live monitor has it, the next free index upward, wrapping at 16. A program that
uses fewer than 16 screen ids with distinct remainders gets the same index for each
monitor every time. The program adds its monitors in ascending screen id order, so that
when two remainders collide the same monitor gets the next index every time.

## 5. Frames and the cursor

The frame thread of a monitor:

1. Makes a D3D11 device on the GPU of the swap chain (`IDARG_IN_SETSWAPCHAIN`'s
   `RenderAdapterLuid`) and gives it to the swap chain (`IddCxSwapChainSetDevice`).
2. At the first frame, makes three textures of the frame's size in
   `DXGI_FORMAT_B8G8R8A8_UNORM`, shared with named NT handles and a keyed mutex, each with
   a security descriptor that lets in the handle's user alone (one ACE granting
   `DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE` only, and a Medium mandatory
   label with no-read-up and no-write-up that keeps out Low integrity processes; the
   owner's decision on #10) and a name `Global\Prostir-` and 128 random bits from `BCryptGenRandom`
   (INTERFACE.md, section 7). The user's SID is the one the handle recorded from its
   token at its first `VersionRequest` (section 9). It sends `Textures` with a new
   generation. A frame of another size makes a new set; a frame in a format that does
   not copy into it (not `B8G8R8A8`) is drained and not copied.
3. Waits for a new surface (`IddCxSwapChainReleaseAndAcquireBuffer`; on `E_PENDING` it
   waits on the next-surface event, the cursor event and its stop event).
4. Writes the frame through `core`'s `write_frame`: it checks the session gate, takes a
   texture by the key rules of INTERFACE.md, section 7 (a free one, or the oldest unread
   one; none means the frame is dropped), checking `AcquireSync`'s code against `S_OK`
   itself, since `WAIT_TIMEOUT` and `WAIT_ABANDONED` are success codes, and copies the
   surface into it on the GPU. It checks the gate again before it releases the texture
   with the frame's number as the key. When the gate is closed at the second check, it
   overwrites the copied texture (below) and does not release it. When it is closed at
   either check, the thread closes the textures; the session work item is queued, and if
   the gate opens again the next frame makes a new set. A closed gate
   when a set is to be made is not a failure: the swap chain goes on. Then it calls
   `IddCxSwapChainFinishedProcessingFrame` without waiting for the GPU.
5. Checks the session gate and posts a `Frame` event.

**A frame copied as the gate closes.** The keyed mutex alone does not keep that frame
from a process of the session that left, which may still have the texture open. Seen on
a real PC with an NVIDIA GPU (#14), with a driver built to close the gate at the second
check:

- D3D11 asks the mutex. A copy from a texture that is not acquired gives zeros, and
  after `WAIT_ABANDONED` it did not give the frame either.
- D3D12 does not. A process of the user that opens the texture's NT handle on a D3D12
  device reads it whoever holds the mutex: it got the frame, also after the monitor was
  removed.

So the driver writes zeros over the texture (`src/wipe.rs`) while it still holds it, and
waits for the GPU to finish, at most 100 ms, before it closes the set. The zeros are
written as data, since a GPU may note a clear without changing the memory. After that the
D3D12 reader found only zeros in that texture. What this does not promise:

- Between the copy and the overwrite, a reader that skips the mutex and looks at the
  right moment could still get the frame. It is a short time, and about 4600 reads in a
  loop, over five closings, never hit it. Such a frame was taken from the swap chain
  before the first check found the gate open, so it is the next user's only if their
  desktop can reach a monitor before the console session changes (O12).
- If the GPU takes longer than 100 ms, the set is closed with the overwrite still queued
  behind the copy. If the device is removed, nothing can be overwritten; what a removed
  device leaves in a shared texture is not checked.
- The other two textures keep the frames they had, which were written with the gate open.
- Other GPUs (AMD, Intel) are not checked.

It never waits for the program: a swap chain that is not drained stalls the desktop. The
program reads frames at its own pace, and only the newest counts.

**COM.** D3D11 and DXGI are called through the typed interfaces of Microsoft's `windows`
crate (`ID3D11Device`, `ID3D11DeviceContext`, `ID3D11Texture2D`, `IDXGIResource1`,
`IDXGIKeyedMutex`, ...), in the driver and in `prostir-display-test` alike: a method by
its name, `QueryInterface` as `cast`, and a reference released when its value drops.
There are no slot numbers or hand-written IIDs. The swap chain's surface is taken over
with `IDXGIResource::from_raw`, as IddCx hands the driver one reference to it. One call
does not go through the crate's method: `AcquireSync`, whose method answers
`Result<()>` and so cannot tell `S_OK` from `WAIT_TIMEOUT` and `WAIT_ABANDONED`; it is
called through the interface's named vtable entry to get its code. The crate follows
its newest release (0.101), with only the features used and no default ones (#27);
`wdk-build` still brings 0.62 for its build script, which costs about nothing (the same
DLL, a clean build within noise, measured on 2026-12-16), and the hardware tests pass on
0.101 too (#31).

**Cursor.** When the swap chain is assigned, the frame thread calls
`IddCxMonitorSetupHardwareCursor` (shapes up to 256 by 256, alpha and masked colour
cursors) unless the monitor was added with `ADD_CURSOR_IN_FRAME`. On the cursor event it
calls `IddCxMonitorQueryHardwareCursor2` (or the first version, where IddCx lacks the
second), keeps a changed shape as the monitor's current shape with a new id, and posts a
`Cursor` event. Its `X` and `Y` are the top left of the cursor image, passed on as they
are. A shape larger than 256 by 256 is not kept and drops the old one, and the events
say hidden with shape id 0 until a shape that fits comes. What Windows does with a
cursor larger than 256 by 256 is To check (O9).

**Events.** A frame thread posts through `core`, which checks the session gate and
merges the event into the handle's space under the table's lock (INTERFACE.md, section
6). If the handle has a `WAIT_EVENT` waiting in the driver's manual queue, the poster
then takes waiting calls out by the handle's file object
(`WdfIoQueueRetrieveRequestByFileObject`) and completes each with the next event, or
puts it back (`WdfRequestRequeue`) when none is left. A call outside the queue is not
found by a delivery on another thread, so after putting a call back delivery looks
again, and goes on while the handle has an event or has closed; the loop is `core`'s
`deliver`, over a `Waiting` queue that the tests fake. A `WAIT_EVENT` that finds no
event is forwarded into that queue (`WdfRequestForwardToIoQueue`), then delivery runs
once, for an event posted meanwhile. When the gate fails, the frame thread posts nothing and
queues the session work item (section 3).

**Desktop Duplication** stays the program's fallback and its path for physical screens;
which path runs is the program's choice, and measuring the two is part of the program's
work (prostir-app/prostir#473).

## 6. Failures

Each failure, what the driver does, what the program does, and how it is tested. "Unit"
means a test of `core` with the fake `Idd`, on any OS; "runner" means the IOCTL tests on
a GitHub Windows runner (section 7); "PC" means only a real PC shows it.

| Failure | Driver | Program | Tested by |
|---|---|---|---|
| **Prostir exits or crashes** | Windows closes the handle; `EvtFileCleanup` removes the handle's monitors and cancels its pending calls. Other handles keep theirs. | At its next start it restores the physical screens' modes (`SDC_USE_DATABASE_CURRENT`). | Unit: cleanup removes only that handle's monitors. Runner: add, end the process, CCD shows no target. PC: end Prostir while streaming. |
| **Prostir hangs** (reads no events) | Keeps draining, drops frames, merges events in the fixed space. Nothing grows. | Nothing. | Unit: the event space stays bounded under a flood. |
| **The driver host crashes** | UMDF restarts it a limited number of times (To check: O6); every monitor is gone. | Its calls fail; it waits for the interface to come back (`CM_Register_Notification`), opens it, sends `VERSION` and `SET_RENDER_ADAPTER`, and adds its monitors one by one. If it does not come back, physical screens only, and it says why. | Runner: end the driver host with `taskkill`, see the interface return and a new `ADD` work. PC: the same while streaming. |
| **Sleep, hibernation, Modern Standby** | Windows unassigns the swap chains; `EvtDeviceD0Exit`. On resume, if the adapter started again, the driver makes the open handles' monitors again with the same ids, serials and connector indexes, and sends `Arrived`, then `Textures` (To check: O7). A monitor it cannot make again gets `Gone` with `GONE_FAILED`. | Pauses the streams; on `Arrived` places the monitor again; on `Textures` opens them and starts with a keyframe. | Unit: an adapter stop and start keeps ids and serials and sends `Arrived` then `Textures`. PC only for the real thing. |
| **Fast user switching** | The session gate: no frames, cursor or textures for a handle whose session left the console; its monitors removed with `Gone` and `GONE_SESSION`. `ADD` from a session that is not the console's is refused. | Removes its monitors when its session leaves the console, adds them back on return. | Unit: the gate with a fake session source, no frame written or textures made once it closes, and a frame copied as it closes overwritten before its set is dropped, each time. Runner and PC: what readers find in a texture overwritten so (section 5). PC: switch users while streaming (O12). |
| **GPU reset or GPU driver update** | The device is lost: the frame thread stops on the first device error or `WAIT_ABANDONED`, Windows unassigns and assigns a new swap chain (To check: O13), and the driver makes new textures with a new generation, maybe on a new LUID. | Opens the new textures, restarts the encoder with a keyframe. | PC: `dxcap -forcetdr`; runner if the basic render adapter allows it. |
| **The GPU changes on a laptop with two GPUs** | `SET_RENDER_ADAPTER` calls `IddCxAdapterSetRenderAdapter`; Windows moves the swap chains (To check: O14). The next `Textures` names the GPU they are on, even if Windows chose another. | Opens the textures on a D3D11 device of that GPU. | Unit: the preference is kept and applied. PC: a laptop with two GPUs. |
| **Textures cannot be made** (out of memory, a GPU without shared NT handles) | The frame thread keeps draining the swap chain without copying, sends no `Textures` and no `Frame`, and tries again at the next swap chain. | With no `Textures` 2 s after placing a monitor, it uses Desktop Duplication for that monitor. | Not yet: it needs a GPU without shared NT handles, or a way to make the creation fail. |
| **A malformed request** | Refused with the status INTERFACE.md, section 10 names; nothing changes. Unknown codes get `STATUS_INVALID_DEVICE_REQUEST`. | Logs the error. | Unit: every rule of `validate()`, and decoding arbitrary bytes never panics. Runner: short, long, wrong `size`, unknown code, another handle's monitor id. |
| **The adapter is not started** | `ADD` gets `STATUS_DEVICE_NOT_READY`. | Tries again, from 100 ms up to 5 s. | Unit. |
| **A driver update or repair** | The device restarts with the new package. | Closes its handle on query-remove, then acts as after a host crash. | Runner: update the package with monitors added. PC: through the installer. |

### When IddCx does not pass the file cleanup

The design depends on `EvtFileCleanup` being called when a handle closes, and on a real
PC IddCx passes it (O2, seen in #3): the driver removes a handle's monitors there, and
cancels its waiting `WAIT_EVENT` calls. A `WAIT_EVENT` cancelled otherwise (its thread
ended without a completion port, or the program cancelled it) only stops counting as
pending; the driver does not take it as the handle closing. Each `WAIT_EVENT` is
forwarded from IddCx's queue into a manual queue that the driver owns
(`WdfRequestForwardToIoQueue`), which keeps IddCx's queue free. If a later IddCx kept the
file cleanup for itself, the fallback would be to take the cancellation of a handle's
`WAIT_EVENT` as the handle being gone and remove its monitors; that is why the program
keeps at least two `WAIT_EVENT` pending, never cancels one itself, and binds its handle
to an I/O completion port, since Windows cancels a thread's pending calls when the
thread ends unless the handle is bound to one. The forward and the cancellation work as
written (O3, seen in #4); a runner test sends `WAIT_EVENT` from a thread that then ends,
and checks that an event still comes on them.

## 7. Tests

**Any OS, in CI (Ubuntu and Windows).**

- `interface`: every structure's size and field offsets against INTERFACE.md, the codes,
  round trips, an older and a newer reader, refusing input shorter than the 1.0 size,
  writing an answer into a short buffer, and decoding arbitrary bytes without a panic.
- `edid`: golden 128-byte and 256-byte EDIDs, checksums, serial, name, timing,
  DisplayID.
- `core`: the table, ownership, validation, the limits, `ConnectorIndex`, the session
  gate, event merging and order, the key rules, an adapter restart, a handle closing in
  each state, all behind the fake `Idd`.

**The Windows runners** (`windows-latest`, and `windows-11-arm` for ARM64): build,
clippy and the tests above. IddCx loads on `windows-latest` (O1), so the job installs
the driver with a certificate made on the runner for that run only and runs
`prostir-display-test all` (README.md): `VERSION` with an equal, older and newer
major; add, update, remove; another handle's monitor; bad input; closing a handle and
ending its process, with CCD checked; `WAIT_EVENT` (its limit, calls sent from a thread
that then ends, cancellation when the handle closes); a frame drawn on a monitor and
read from the shared textures by name, and a held texture that gets no frame (seen on
`windows-latest`, #4); a texture opened by name from a Medium integrity process of the
user without administrator rights, and refused to one at Low integrity; a texture
overwritten by the driver's own code (`src/wipe.rs`, which the test compiles too) and
closed while held, read through D3D12 without the mutex and through D3D11 after
`WAIT_ABANDONED`; output buffers over the limits of `WAIT_EVENT` and
`CURSOR_SHAPE`; an open with a name after the interface's path (`\extra`, a lone `\`, `:x`), refused (#9); a cursor move that arrives with its shape and brings no frame,
only where Windows shows a cursor: on the runner it shows none. Still to add: end the driver host
and check that the interface returns; open from a low integrity process, an
AppContainer and a restricted token (INTERFACE.md, section 11); ARM64.

**Only a real PC:** frames and the cursor on a real GPU, sleep, hibernation and Modern Standby, a GPU
reset, fast user switching, a laptop with two GPUs, integrated graphics (Intel, AMD),
Snapdragon, other IddCx drivers present, and install, update, repair and uninstall
compared with a snapshot of the PC. Each of these is a written check list in the issue
that adds the feature.

## 8. Extension points

These are laid in now, so they need no change of structure later.

- **ARM64.** The same code, built natively for `aarch64-pc-windows-msvc`; the driver
  does not run under x64 emulation. The interface is little-endian on both. LLVM for
  bindgen comes from the runner image, with a CI step that prints its version and fails
  outside the supported range (17, or 19 and later; 18 breaks ARM64 bindings); it is
  pinned when the ARM64 job lands.
- **A newer IddCx.** The driver is built against the IddCx 1.10 headers of WDK
  10.0.26100 and runs down to 1.9 (`IddMinimumVersionRequired = 9`; To check: O17).
  `IddCxGetVersion` gives `0x1900` on 22H2, `0x1A00` on 23H2 and `0x1A80` on 24H2. Every call newer than
  1.9 goes through `function_available` first, and `features` reports what works on this
  PC. IddCx 1.11 (`0x1B00`: D3D12, descriptors in DisplayID only, I2C) needs WDK
  10.0.28000; it is taken only when a feature needs it, D3D12 only if measured faster.
- **More modes, HDR.** `ADD_HDR10`, `FEATURE_HDR10` and `Textures.format` exist in 1.0.
  HDR uses IddCx 1.10's `2` callbacks and an FP16 format, registered only where
  available. A monitor with a list of modes would be a new call in a new minor.
- **More monitors.** `MAX_MONITORS` (16) changes with a driver release.
- **The cursor in the frame.** `ADD_CURSOR_IN_FRAME` exists in 1.0.
- **More drivers.** Each is a crate under `drivers/`, with its own module in
  `interface/` (as `interface::display`), its own GUID and its own interface version.

## 9. Security

The interface's side is INTERFACE.md, section 11: SDDL, the session gate, handle
ownership, texture names, limits. How the code keeps it:

- **INF.** It sets the SDDL `D:P(A;;GA;;;SY)(A;;GRGW;;;IU)`, `DeviceCharacteristics`
  `0x100` (`FILE_DEVICE_SECURE_OPEN`) and `UmdfImpersonationLevel = Identification`.
  `EvtDeviceFileCreate` refuses an open with a name after the interface's path
  (`WdfFileObjectGetFileName` gives a name) with `STATUS_OBJECT_NAME_NOT_FOUND`; seen on
  a real PC and the runner (#9). Whether the rest works under UMDF and IddCx is To
  check (O10).
- **Who calls.** On every gated call and at the first `VersionRequest`, the driver calls
  `WdfRequestImpersonate` at `SecurityIdentification` and reads `TokenUser` and
  `TokenSessionId` from the token (To check: O11). It never looks up the calling process
  by its id: LocalService cannot open a user's process.
- **Session gate.** In `core`, with the token's answers and the console session behind
  `Idd`, so it is tested on any OS.
- **Input.** Every request goes through the interface crate's decode (lengths against
  the buffer, the size field) and its `validate()`, one per structure (each value's
  range, every name byte, unknown flags), then `core`'s checks against its state.
  Nothing is read from a buffer before its length is checked, and nothing is allocated
  from a length the program sent.
- **No panic across FFI.** Code reachable from a callback or a frame thread never
  panics: no `unwrap`, `expect`, unchecked indexing or overflowing arithmetic. Errors
  become an `NTSTATUS`. A missing IddCx function returns `STATUS_NOT_SUPPORTED`.
  `panic = "abort"` only ends the driver host if a bug slips through.
- **`unsafe`.** Only in `prostir-display`, each block with a `SAFETY:` comment;
  `interface`, `edid` and `core` forbid it.
- **Signing.** No test-signed driver is ever installed on a person's PC. For the beta the
  installer signs the catalog with a certificate made on that PC, whose private key it
  destroys at once; then SignPath Foundation, and an OV certificate as the fallback. No
  Microsoft attestation signing.

## 10. Releases and updates

- **Versions.** The driver has its own semantic version (the workspace's `version`,
  reported as `driver_version` and written into the INF's `DriverVer`), separate from the
  interface version (INTERFACE.md, section 4) and from Prostir's. Each release names
  both in [CHANGELOG.md](CHANGELOG.md) and in its notes.
- **Release.** A tag `display-vX.Y.Z` on `main` builds the signed package for x64 and
  ARM64 (INF, catalog, DLL) in CI and attaches it to a GitHub release.
- **Installing.** People install the driver only through Prostir's installer, which
  carries the newest driver at the time of the app's release. Nobody types a command.
- **Updates.** Prostir's signed update feed lists the app and the driver separately. The
  app installs a driver release only if it speaks the app's interface major, and never
  installs an older driver over a newer one. The install runs in Prostir's elevated
  helper, behind one Windows prompt: the program removes its monitors, the helper
  updates the driver package and the device, and the program adds them back. A failed
  update rolls back to the previous package, kept in the driver store.
- **Never older.** No install puts an older driver over a newer one. A rollback and a
  repair are the only exceptions: they first delete the failed package
  (`pnputil /delete-driver <oemNN.inf> /uninstall`), because Plug and Play prefers the
  higher `DriverVer`, then install theirs.
- **Repair.** When the driver is missing or broken, Prostir offers one button that runs
  the same helper (prostir-app/prostir#681). A driver with an older interface major is
  reported as needing an update, not as broken.
- **Uninstall.** Prostir's uninstaller removes the device, the driver package, the hidden
  `DISPLAY\PSR0001` monitors, what Windows saved about them, and the certificates it
  added.

## 11. Open

What only a real PC, or a runner, can confirm. Each is checked before the code that
depends on it is merged.

1. Whether IddCx loads on a CI runner without a real GPU (prostir-app/prostir#158).
   Seen on `windows-latest` (#3): yes. The test-signed device starts next to Hyper-V
   Video, and the hardware test passes there, monitors on the desktop included.
2. Whether IddCx passes the driver's own file object callbacks (`EvtFileCleanup`) and
   the request's file object in `EvtIddCxDeviceIoControl` (prostir-app/prostir#470).
   Seen on a real PC (#3): yes to both. Each handle owns its monitors, and closing a
   handle, or ending its process, removes them.
3. The cleanup fallback: a `WAIT_EVENT` forwarded from IddCx's queue into the driver's
   manual queue stays pending, is cancelled when its handle closes or its process ends,
   and is not cancelled when the thread that sent it ends on a handle bound to a
   completion port. Seen on a real PC (#4): the forward works, calls sent from a thread
   that ended stay pending and get their events, and closing the handle cancels them.
   Under UMDF every call is pending at first, so a refused `WAIT_EVENT` fails through
   the completion port. A process ended with calls waiting is not checked yet.
4. Whether IddCx calls `EvtIddCxDeviceIoControl` in parallel, and whether it calls the
   mode callbacks from inside `IddCxMonitorArrival` on the same thread.
5. Whether Windows takes a mode outside the EDID's list through
   `IddCxMonitorUpdateModes` (prostir-app/prostir#470). Seen on a real PC (#3): only a
   mode the monitor listed in `ParseMonitorDescription` when it arrived; the EDID's
   bytes and the mode's origin do not matter. A listed size changes in place, the same
   target in the same place. Any other succeeds, but Windows takes the monitor off the
   desktop, `SetDisplayConfig` with `SDC_TOPOLOGY_EXTEND` then fails with
   `ERROR_BAD_CONFIGURATION`, Windows does not ask for the modes again, and
   `SDC_FORCE_MODE_ENUMERATION` does not bring it back. A list of about 176 modes
   worked, about 200 failed `IddCxMonitorArrival`, and 7171 crashed IddCx. So a monitor
   lists a short set of sizes, and any other mode makes it again (section 4).
6. UMDF's rule for restarting a crashed driver host (prostir-app/prostir#470).
7. Sleep, hibernation and Modern Standby: whether the adapter restarts and the monitors
   must be made again (prostir-app/prostir#470).
8. Whether textures named in the `Global\` namespace, made by the driver host in
   session 0 with a security descriptor for the user, open in the user's session with
   `OpenSharedResourceByName` (prostir-app/prostir#472). Seen on a real PC (#4): yes,
   all three, read and write, on a D3D11 device of the GPU the event names; a frame
   drawn on the monitor is in them, and the keyed mutex keeps a held texture unwritten.
   The same on the CI runner's basic render adapter. With the Medium label (#10), a
   Medium integrity process of the user opens a texture and a Low integrity one is
   refused.
9. The hardware cursor: when it may be set up, and what happens to a cursor larger than
   256 by 256. Seen on a real PC (#4): set up when the swap chain is assigned, it works;
   a cursor move gives a position and no frame, and the position plus the shape's hot
   spot is where the cursor points. On the CI runner Windows shows no cursor, and no cursor
   event comes. A larger cursor is not checked yet.
10. The INF's security: whether the SDDL hinders IddCx or the display stack; whether
    UMDF applies `FILE_DEVICE_SECURE_OPEN`; `EvtDeviceFileCreate` refuses a trailing
    name (seen, #9); that a low integrity process opens for reading only, and an
    AppContainer and a restricted token are refused.
11. Whether `WdfRequestImpersonate` at `SecurityIdentification`, with
    `UmdfImpersonationLevel = Identification`, gives the caller's `TokenUser` and
    `TokenSessionId` on every call. Seen on a real PC (#3): yes, for a desktop user's
    process; the session gate lets its `ADD` and `UPDATE_MODE` through.
12. The session gate: whether `WTSGetActiveConsoleSessionId()` changes before the next
    user's desktop reaches the monitors on a switch. A frame copied as the gate closes is
    overwritten (section 5, seen with a gate closed on purpose, not with a real switch).
13. A GPU reset: the order in which the swap chain fails and Windows assigns a new one.
14. Whether `IddCxAdapterSetRenderAdapter` moves existing swap chains at once, and
    whether a zero LUID removes the preference.
15. Whether Windows remembers a monitor's place by its serial alone or by its serial and
    `ConnectorIndex`.
16. Whether the driver installs with no prompt with Smart App Control on
    (prostir-app/prostir#471).
17. Whether `IddMinimumVersionRequired = 9` lets the driver, built against the 1.10
    headers, load on 22H2's IddCx 1.9.
18. Whether Windows offers the common modes whose vertical front porch is over 63
    lines, such as 1440p at 120 and 144 Hz and 1080p at 165 Hz: their EDID describes
    them only in DisplayID, and the base block's detailed timing is 1080p at 60 Hz
    (#3). Seen on a real PC (#3): 2560x1440 at 144 Hz is on the desktop at 143.998 Hz;
    the other modes are not checked yet.
19. The I/O queue and power: whether IddCx's queue keeps dispatching calls while the
    device leaves D0 (sleep, a driver update), and whether a call into IddCx that is
    running then (`IddCxMonitorCreate`, `IddCxMonitorDeparture`) returns, so that
    `EvtDeviceD0Exit`'s wait ends. Not seen yet: a device restart with a handle open is
    vetoed (Windows asks for a reboot), so only sleep reaches `D0Exit` with monitors.
    Until then the wait is bounded (`core::STOP_WAIT`, 10 s), and when it runs out the
    driver writes a debug message (`OutputDebugString`) and lets the device go. A call
    that returns after that checks the adapter's generation before calling IddCx again
    (an `UPDATE_MODE` whose new mode failed does not make the old one on the destroyed
    adapter) and answers `STATUS_DEVICE_NOT_READY`. A call still stuck holds its
    monitor's lock, so when the adapter starts it skips that monitor, and the call makes
    it again when it ends. The count of calls in flight is one for the whole driver: while
    a call stays stuck, every later D0Exit waits the full 10 s.
20. Whether `EvtDeviceFileCreate`'s request gives the desired access under UMDF. Seen on
    a real PC (#3): yes; a handle opened with `GENERIC_READ` only gets no state, and
    Windows refuses its `ADD` with `ERROR_ACCESS_DENIED`.
