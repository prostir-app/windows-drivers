# Prostir Display control interface, version 1.0

The key words "MUST", "MUST NOT", "REQUIRED", "SHALL", "SHALL NOT", "SHOULD", "SHOULD NOT",
"RECOMMENDED", "NOT RECOMMENDED", "MAY", and "OPTIONAL" in this document are to be
interpreted as described in BCP 14 ([RFC 2119](https://www.rfc-editor.org/rfc/rfc2119),
[RFC 8174](https://www.rfc-editor.org/rfc/rfc8174)) when, and only when, they appear in
all capitals, as shown here.

This document is the control interface between the Prostir program on Windows and
Prostir Display, the virtual monitor driver in this repository. It says how the program
finds the driver, every call and answer byte by byte, how two versions agree, the limits
and errors, and how frames and the cursor are handed over. How the driver works inside is
in [ARCHITECTURE.md](ARCHITECTURE.md).

The code that implements it is the `prostir-driver-interface` crate (`interface/`), which
both the driver and the program compile. Where the crate and this document disagree, the
crate has a bug. A change to the interface changes this document first (see
[AGENTS.md](AGENTS.md)).

Words used below:

- **program**: the Prostir program on the PC (`crates/prostir` in
  [prostir-app/prostir](https://github.com/prostir-app/prostir)).
- **driver**: Prostir Display, `prostir_display.dll`, running in a UMDF driver host.
- **handle**: one handle the program opened on the driver's device interface.
- **monitor**: one virtual monitor the driver made for a handle.
- **1.0 size**: the size of a structure in interface version 1.0. Its fields are
  required.
- **frozen**: kept byte for byte in every interface version, past and future.
- **console session**: the session `WTSGetActiveConsoleSessionId()` names, the one whose
  desktop the PC's displays show.

Statements about Windows behaviour that only a real PC can confirm are marked
"To check on a real PC" and are listed under "Open" in ARCHITECTURE.md.

## 1. Overview

The program opens the driver's device interface and sends calls with `DeviceIoControl`.
It first sends `VERSION`, which tells both sides which interface version the other
speaks. It then adds monitors (`ADD`), changes their mode (`UPDATE_MODE`), removes them
(`REMOVE`) and chooses the GPU that draws them (`SET_RENDER_ADAPTER`).

Everything the driver has to tell the program (new textures, a new frame, the cursor, a
lost monitor) comes as the answer to a `WAIT_EVENT` call that the program keeps pending.
Nothing polls. A cursor shape is fetched by id with `CURSOR_SHAPE`.

A monitor lives exactly as long as the handle that added it. When the handle closes,
because the program closed it, exited or crashed, the driver removes the handle's
monitors. A handle sees and changes only its own monitors.

## 2. Transport

### Device interface

- The driver registers one device interface with the GUID
  `{1A0EB958-043B-4444-8D5A-593E77292490}` (`display::INTERFACE_GUID`). This GUID is
  frozen.
- The program MUST find the interface with `CM_Get_Device_Interface_List` for that GUID,
  present devices only. The driver package makes one device. If there are several, the
  program SHOULD use the first and log the others.
- The program MUST open it with `CreateFileW`, `GENERIC_READ | GENERIC_WRITE`,
  `FILE_SHARE_READ | FILE_SHARE_WRITE`, `OPEN_EXISTING` and
  `FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION`, the path
  exactly as `CM_Get_Device_Interface_List` gives it. The driver refuses an open with
  anything after that path with `STATUS_OBJECT_NAME_NOT_FOUND` (`ERROR_FILE_NOT_FOUND`,
  2; section 11). Identification lets the driver read who calls,
  and nothing more.
- The program MUST bind the handle to an I/O completion port
  (`CreateIoCompletionPort`) before its first `WAIT_EVENT`. Windows cancels a thread's
  pending calls when that thread ends, unless the handle is bound to a completion port,
  and a cancelled `WAIT_EVENT` can mean "handle closed" to the driver (section 5).
- The program MUST register for notifications on the open handle
  (`CM_Register_Notification` with `CM_NOTIFY_FILTER_TYPE_DEVICEHANDLE`) and close the
  handle on `CM_NOTIFY_ACTION_DEVICEQUERYREMOVE`, so a driver update or repair does not
  need a restart. It SHOULD also register for the interface's arrival, to find the
  driver again after its host restarted.
- One program process SHOULD keep one handle. Several handles are allowed; each owns its
  own monitors.

### Calls

All calls use device type `FILE_DEVICE_UNKNOWN` (`0x22`) and functions from `0x800`, as
Windows' `CTL_CODE` builds them. The codes are those of `display::IOCTL_*`.

| Call | Function | Code | Method | Access | Input | Output |
|---|---|---|---|---|---|---|
| `VERSION` | `0x800` | `0x00222000` | buffered | any | `VersionRequest` | `VersionReply` |
| `ADD` | `0x801` | `0x0022E004` | buffered | read and write | `AddRequest` | `AddReply` |
| `UPDATE_MODE` | `0x802` | `0x0022E008` | buffered | read and write | `UpdateModeRequest` | `UpdateModeReply` |
| `REMOVE` | `0x803` | `0x0022E00C` | buffered | read and write | `RemoveRequest` | none |
| `SET_RENDER_ADAPTER` | `0x804` | `0x0022E010` | buffered | read and write | `SetRenderAdapterRequest` | none |
| `WAIT_EVENT` | `0x805` | `0x0022E014` | buffered | read and write | none | `Event` |
| `CURSOR_SHAPE` | `0x806` | `0x0022E018` | buffered | read and write | `CursorShapeRequest` | `CursorShapeReply` and pixels |

"Any" is `FILE_ANY_ACCESS`; "read and write" is `FILE_READ_DATA | FILE_WRITE_DATA`.
The code of `VERSION` is frozen. The driver MUST answer a code it does not know with
`STATUS_INVALID_DEVICE_REQUEST`.

### Order on a handle

- `VERSION` MUST be the first call on a handle. Any other call before a successful
  `VERSION` of the same major gets `STATUS_INVALID_DEVICE_STATE`.
- The first successful `VERSION` with a `VersionRequest` fixes the handle's version
  (section 4) and records the handle's user and session (section 11). Later `VERSION`
  calls are answered but change nothing. A `VERSION` with no input is answered and fixes
  nothing: the handle can still send a `VersionRequest` later.
- Calls on one handle MAY overlap. The driver handles each call on its own; only
  `WAIT_EVENT` stays pending.

## 3. Structures

### Encoding

- Every structure is little-endian and starts with `size: u32`, its own length in bytes,
  the size field included.
- Every field sits at a multiple of its own alignment, and every structure's length is a
  multiple of its largest alignment. The `#[repr(C)]` definitions below therefore have no
  hidden padding: the bytes of the `repr(C)` structure and the bytes on the wire are the
  same. Space that no field uses is an explicit `reserved` field.
- An implementation MAY read and write fields one by one or through the `repr(C)`
  structure. It MUST NOT read a structure in place from a buffer that is not aligned for
  it.
- A `Luid` is Windows' `LUID`: `low: u32`, then `high: i32`, 8 bytes, alignment 4.
- `reserved` fields MUST be written as zero and MUST be ignored when read.

### The append rule

Fields are only ever appended. A structure never loses, moves or changes the meaning of
a field within a major version. A field's zero value MUST mean what the structure meant
before the field existed.

A reader of a structure:

- MUST refuse it if `size` is smaller than the structure's 1.0 size, or larger than the
  bytes it was given (`STATUS_INVALID_PARAMETER` for a request).
- MUST read the fields it knows that `size` covers, MUST treat known fields past `size`
  as zero, and MUST ignore bytes past the fields it knows.

A writer of an answer (`VersionReply`, `AddReply`, `UpdateModeReply`, `Event`,
`CursorShapeReply`):

- MUST accept any output buffer at least as long as the answer's 1.0 size, and MUST
  refuse a shorter one with `STATUS_BUFFER_TOO_SMALL`. `WAIT_EVENT` and `CURSOR_SHAPE`
  also have a longest buffer (section 9); a longer one gets `STATUS_INVALID_PARAMETER`.
- MUST write whole fields only: the fields that fit whole, in order, with `size` set to
  the bytes written, reported as the call's output length. A field is never cut.

So an older program that passes the output buffer it knows gets the fields it knows, and
a newer program reads the fields an older driver does not have as zero.

A program whose minor is newer than the handle's minor MUST write zero in every request
field newer than the handle's minor, so that the driver sees the behaviour of that minor.

Decoding MUST NOT panic or read out of bounds for any input bytes, of any length; a test
of the interface crate MUST check this over arbitrary bytes.

### Definitions

```rust
#[repr(C)] pub struct Luid { pub low: u32, pub high: i32 }              // 8, align 4

#[repr(C)] pub struct VersionRequest {                                   // 1.0 size 8
    pub size: u32,              //  0  frozen
    pub interface_major: u16,   //  4  frozen: the program's INTERFACE_MAJOR
    pub interface_minor: u16,   //  6  frozen: the program's INTERFACE_MINOR
}

#[repr(C)] pub struct VersionReply {                                     // 1.0 size 32
    pub size: u32,              //  0  frozen
    pub interface_major: u16,   //  4  frozen: the driver's INTERFACE_MAJOR
    pub interface_minor: u16,   //  6  frozen: the driver's INTERFACE_MINOR
    pub driver_version: [u16; 3], //  8  the driver's own version: major, minor, patch
    pub reserved: u16,          // 14
    pub iddcx_version: u32,     // 16  as IddCxGetVersion gives it; 0 if unknown
    pub max_monitors: u32,      // 20  most monitors at once, all handles together
    pub features: u64,          // 24  FEATURE_* bits
}

#[repr(C)] pub struct AddRequest {                                       // 1.0 size 40
    pub size: u32,              //  0
    pub serial: u32,            //  4  EDID serial number: the program's screen id
    pub width: u32,             //  8  pixels
    pub height: u32,            // 12  pixels
    pub refresh_mhz: u32,       // 16  millihertz: 60 Hz is 60000
    pub flags: u32,             // 20  ADD_* bits
    pub name: [u8; 16],         // 24  printable ASCII, zero padded (see ADD)
}

#[repr(C)] pub struct AddReply {                                         // 1.0 size 20
    pub size: u32,              //  0
    pub monitor: u32,           //  4  the driver's id of the monitor, never 0
    pub adapter_luid: Luid,     //  8  the display adapter's LUID, for CCD
    pub target_id: u32,         // 16  the target id on that adapter, for CCD
}

#[repr(C)] pub struct UpdateModeRequest {                                // 1.0 size 20
    pub size: u32,              //  0
    pub monitor: u32,           //  4
    pub width: u32,             //  8
    pub height: u32,            // 12
    pub refresh_mhz: u32,       // 16
}

#[repr(C)] pub struct UpdateModeReply {                                  // 1.0 size 20
    pub size: u32,              //  0
    pub outcome: u32,           //  4  UPDATE_* number
    pub adapter_luid: Luid,     //  8  as in AddReply, now
    pub target_id: u32,         // 16  as in AddReply, now
}

#[repr(C)] pub struct RemoveRequest {                                    // 1.0 size 8
    pub size: u32,              //  0
    pub monitor: u32,           //  4
}

#[repr(C)] pub struct SetRenderAdapterRequest {                          // 1.0 size 12
    pub size: u32,              //  0
    pub luid: Luid,             //  4  a GPU's adapter LUID; zero for no preference
}

#[repr(C)] pub struct CursorShapeRequest {                               // 1.0 size 12
    pub size: u32,              //  0
    pub monitor: u32,           //  4
    pub id: u32,                //  8  shape id from a Cursor event
}

#[repr(C)] pub struct CursorShapeReply {                                 // 1.0 size 32
    pub size: u32,              //  0
    pub id: u32,                //  4
    pub kind: u32,              //  8  CURSOR_ALPHA or CURSOR_MASKED_COLOR
    pub width: u32,             // 12  pixels
    pub height: u32,            // 16  pixels
    pub pitch: u32,             // 20  bytes per row of the pixels
    pub x_hot: u32,             // 24  hot spot, from the top left
    pub y_hot: u32,             // 28
}

#[repr(C)] pub struct Event {                                            // 1.0 size 416
    pub size: u32,              //  0
    pub kind: u32,              //  4  EVENT_* number
    pub monitor: u32,           //  8
    pub reserved: u32,          // 12
    pub body: [u8; 400],        // 16  by kind, below; bytes no field uses are zero
}
```

An event's body is read field by field, by `kind`, into an enum; it is not a union read
in place (the interface crate has no `unsafe`). Offsets are from the start of the event.

| Kind | Offset | Type | Field | Meaning |
|---|---|---|---|---|
| Frame | 16 | `u32` | `generation` | The texture generation this frame is in. |
| | 20 | `u32` | `slot` | 0, 1 or 2: the texture of the ring. |
| | 24 | `u64` | `number` | Frame number in the generation, from 1; also the key (section 7). |
| | 32 | `u64` | `qpc` | When Windows presented it (`QueryPerformanceCounter`). |
| Cursor | 16 | `i32` | `x` | Where the cursor image's top left is, in the monitor's pixels. |
| | 20 | `i32` | `y` | |
| | 24 | `u32` | `visible` | 1 shown, 0 hidden. |
| | 28 | `u32` | `shape_id` | The current shape; 0 if there is none (none yet, or one the driver does not hand over), and `visible` is then 0. |
| Textures | 16 | `u32` | `generation` | Counts up from 1 for each new set. |
| | 20 | `u32` | `format` | The textures' `DXGI_FORMAT`. |
| | 24 | `Luid` | `adapter_luid` | The GPU the textures are on. |
| | 32 | `[[u16; 64]; 3]` | `names` | UTF-16, each zero terminated; ends at 416. |
| Gone | 16 | `u32` | `reason` | `GONE_*` number. |
| Arrived | 16 | `Luid` | `adapter_luid` | As in `AddReply`. |
| | 24 | `u32` | `target_id` | As in `AddReply`. |

Constants of 1.0:

| Name | Value | Meaning |
|---|---|---|
| `FEATURE_HARDWARE_CURSOR` | `1 << 0` | Cursor events and `CURSOR_SHAPE` work. |
| `FEATURE_FRAMES` | `1 << 1` | `Textures` and `Frame` events work. |
| `FEATURE_HDR10` | `1 << 2` | `ADD_HDR10` works (IddCx 1.10 and later). |
| `ADD_HDR10` | `1 << 0` | An HDR10 monitor. |
| `ADD_CURSOR_IN_FRAME` | `1 << 1` | No hardware cursor: Windows draws the cursor into the frames. |
| `UPDATE_IN_PLACE` | 1 | `UPDATE_MODE` changed the mode in place. |
| `UPDATE_MADE_AGAIN` | 2 | `UPDATE_MODE` made the monitor again with the new mode. |
| `UPDATE_OLD_MODE_RESTORED` | 3 | Windows refused the new mode; `UPDATE_MODE` made the monitor again with its old mode. |
| `EVENT_FRAME` | 1 | A new frame. |
| `EVENT_CURSOR` | 2 | The cursor moved or changed. |
| `EVENT_TEXTURES` | 3 | A new set of textures. |
| `EVENT_GONE` | 4 | The monitor is gone. |
| `EVENT_ARRIVED` | 5 | The monitor was made again, with new CCD ids. |
| `GONE_FAILED` | 1 | The driver could not keep the monitor or bring it back. |
| `GONE_SESSION` | 2 | The handle's session left the console. |
| `CURSOR_ALPHA` | 1 | 32-bit BGRA with alpha. |
| `CURSOR_MASKED_COLOR` | 2 | 32-bit BGRA where the alpha byte is a mask: 0 replaces the screen pixel, `0xFF` is XOR with it. |

## 4. Versions and compatibility

### What is frozen

So that any two versions can always tell each other apart, these never change in any
major version: the interface GUID, the code of `VERSION`, the first 8 bytes of
`VersionRequest` and of `VersionReply`, and the size rule of section 3.

### Numbers

- The interface has a major and a minor version (`display::INTERFACE_MAJOR`,
  `display::INTERFACE_MINOR`). This document is 1.1.
- Every addition raises the minor: a field, a call, a flag, a feature bit, an event kind,
  a reason, an outcome or an error a call may give.
- A change that the append rule cannot carry raises the major and sets the minor to 0:
  removing, moving or changing the meaning of a field, a code or a value, a new meaning
  for zero, or a new requirement on an old call.
- The driver's own version (`driver_version`) is separate. Many driver releases may
  speak the same interface version.

### The handshake

1. The program sends `VERSION` with its own major and minor.
2. The driver answers with its own. If the majors are equal, the handle now speaks
   that major, at the lower of the two minors (the handle's minor).
3. If the majors differ, the driver still answers, but every other call on the handle
   gets `STATUS_INVALID_DEVICE_STATE`.

`VERSION` with no input bytes is answered too and fixes nothing (section 2). A check
that only wants the driver's version (the repair check) MAY use it.

### What each side does

| Case | Driver | Program |
|---|---|---|
| Same major, same minor | Full behaviour. | Full behaviour. |
| Same major, driver's minor newer | Behaves as the handle's minor: it MUST NOT send an event kind, a reason, an outcome, a field or a feature bit newer than the handle's minor. New behaviour is opt-in per handle. | Works as usual. |
| Same major, program's minor newer | Reads the program's longer structures by the append rule. | MUST NOT use a call or flag newer than the driver's minor, and MUST work with what the driver offers (`features`, `minor`). Fields the driver does not send read as zero. |
| Driver's major older | Answers `VERSION` only. | Shows no virtual monitors, says "update the driver" and offers the update (physical screens keep working). |
| Driver's major newer | Answers `VERSION` only. | Shows no virtual monitors and says "update Prostir". |

Even within its minor, the program MUST skip an event kind it does not know (it reads
`size` and `kind` and goes on), MUST ignore feature bits it does not know, and MUST treat
an `UpdateModeReply::outcome` it does not know as `UPDATE_MADE_AGAIN`.

### Releases

- A driver release names the interface version it speaks, `MAJOR.MINOR`, in its release
  notes and in the update feed.
- The program installs a driver release only if the release's major equals its own. A
  driver whose interface major changes ships together with the program that speaks it.
- An installer or update MUST NOT replace an installed driver with an older driver
  version, whatever the interface versions say. The only exceptions are a rollback after
  a failed update and a repair: they first delete the failed package
  (`pnputil /delete-driver <oemNN.inf> /uninstall`), so that Plug and Play, which prefers
  the higher `DriverVer`, takes the package they install.

## 5. Calls

Each call's input is checked as section 3 says before anything else happens. A call that
fails changes nothing.

### VERSION

Input: `VersionRequest`, or none. Output: `VersionReply`, at least 32 bytes.

- `max_monitors` is the driver's limit for all handles together (16 in this driver).
- `features` says what works on this PC now, within the handle's minor. A feature may be
  missing because Windows' IddCx is too old (`FEATURE_HDR10` needs 1.10).
- `iddcx_version` is informational: the program uses `features`, not this number, to
  decide what to do.
- A handle opened for writing gets its state at its first successful
  `VersionRequest`. When 64 handles (`MAX_HANDLES`) already have one, or 8
  (`MAX_HANDLES_PER_USER`) of the caller's user, that `VERSION` gets
  `STATUS_QUOTA_EXCEEDED`. A handle opened for reading only, or whose caller the driver
  cannot read (section 11), gets the reply and no state.

### ADD

Input: `AddRequest`. Output: `AddReply`, at least 20 bytes.

The driver MUST refuse with `STATUS_INVALID_PARAMETER`, and make no monitor, when:

- `width` is outside 640 to 16384, or `height` is outside 480 to 16384;
- `refresh_mhz` is outside 1000 to 500000;
- no EDID timing can describe the mode (the pixel clock is too high);
- `name` is not 0 to 13 printable ASCII bytes (`0x20` to `0x7E`) followed only by zeros
  up to its 16th byte. The bytes come from the wire, so the driver MUST check them itself
  and MUST NOT rely on the program having used `MonitorName::new`.

It MUST also refuse:

- a flag it does not know, or `ADD_HDR10` when `FEATURE_HDR10` is not offered:
  `STATUS_NOT_SUPPORTED`;
- a `serial` that a live monitor of any handle already has:
  `STATUS_OBJECT_NAME_COLLISION`;
- an `ADD` when `max_monitors` monitors exist: `STATUS_QUOTA_EXCEEDED`;
- an `ADD` when the handle's event space is full (section 6): `STATUS_RETRY` on a handle
  of minor 1 or newer, `STATUS_QUOTA_EXCEEDED` on a handle of minor 0. The program reads
  its events, then tries again;
- an `ADD` that fails the session gate (section 11): `STATUS_ACCESS_DENIED`;
- an `ADD` while the adapter is not started (at start, during sleep):
  `STATUS_DEVICE_NOT_READY`. The program SHOULD try again after a pause, from 100 ms up
  to 5 s.

On success the monitor exists for Windows and the reply holds its id and its CCD ids.
`adapter_luid` is the driver's display adapter, which the program uses with the display
configuration calls (CCD) to place the monitor; it is not the GPU that renders it.
Windows shows the monitor only after the program adds it to the desktop through CCD.

Monitor ids are never 0 and are not used again while the driver host runs.

### UPDATE_MODE

Input: `UpdateModeRequest`. Output: `UpdateModeReply`, at least 20 bytes.

The same mode rules as `ADD` apply, with the same statuses, and a call refused for them
changes nothing. A monitor the handle does not own gets `STATUS_NOT_FOUND`; a call while
the adapter is not started, or during which it stops (sleep), gets
`STATUS_DEVICE_NOT_READY`, and the monitor comes back with its old mode when the adapter
starts (an `Arrived` event); the session gate (section 11) applies. A mode equal to the current one changes nothing and answers `UPDATE_IN_PLACE`.

A monitor lists to Windows, when it is made, its own mode and a fixed set of other sizes
at the same refresh rate (ARCHITECTURE.md, section 4, has the list). Windows takes that
list only then. So the change is one of three, and the reply's `outcome` says which:

- `UPDATE_IN_PLACE`: the new mode has a listed size and the same refresh rate. Windows
  changed the mode in place: the monitor keeps its target, its place on the desktop and
  its windows. Windows may keep the desktop's old size, scaled to the new mode, until
  the program sets the size through CCD (seen for a larger size on a real PC, and for
  a smaller one too on the CI runner). The refresh rate is the monitor's, read back
  from its EDID timing: it may differ from the one asked for by up to 0.1 % from 50 Hz,
  0.15 % from 30 Hz, 0.4 % from 10 Hz, and 3 % below 10 Hz (the slower and smaller the
  monitor's own mode, the further).
- `UPDATE_MADE_AGAIN`: any other mode. The monitor left Windows and came back with the
  new mode and the same id, serial and connector index, so Windows may have moved its
  windows, and it may come back off the desktop. Windows gave it the same target on a
  real PC and on the CI runner; that is Windows' choice, not a promise: the program
  places it again through CCD with the reply's `adapter_luid` and `target_id`. Its
  listed sizes are now at the new refresh rate.
- `UPDATE_OLD_MODE_RESTORED`: as `UPDATE_MADE_AGAIN`, but Windows refused the new mode,
  so the monitor came back with its old mode. The mode did not change; the monitor left
  Windows and came back all the same, so the program places it again with the reply's
  ids. The call succeeds, so that the reply arrives: a buffered call that fails returns
  no output.

The id and serial always stay; the place and the windows stay only when the reply says
`UPDATE_IN_PLACE`. The call returns when Windows has the new mode; new textures follow
as a `Textures` event once Windows uses it. A program reads an outcome it does not know
as `UPDATE_MADE_AGAIN` (section 4).

The call fails in two cases. An in-place change that Windows refuses changes nothing.
When neither the new mode nor the old one can be made again, the monitor is gone: the
call fails, the id is dead, and a `Gone` event with `GONE_FAILED` says so.

### REMOVE

Input: `RemoveRequest`. Output: none.

The driver removes the monitor from Windows. A monitor the handle does not own, or one
already gone, gets `STATUS_NOT_FOUND`. The driver queues no event for that monitor
after `REMOVE`, but calls that completed just before it can still reach the program
afterwards. The program MUST ignore events for a monitor id it does not know.

### SET_RENDER_ADAPTER

Input: `SetRenderAdapterRequest`. Output: none.

Asks Windows to render all of the driver's monitors on the GPU with this LUID (laptops
with two GPUs). It applies to the whole driver, not one handle; the last call wins, and
it lasts until the driver host stops. A zero LUID removes the preference (To check on a
real PC). Windows MAY render elsewhere; the `Textures` event always says where the
textures are. The session gate applies (section 11). The program SHOULD send it before
its first `ADD` on a new handle.

### WAIT_EVENT

Input: none. Output: `Event`, at least 416 bytes and at most 4096
(`WAIT_EVENT_OUTPUT_MAX`), since a waiting call's buffer is held in the driver host; a
longer one gets `STATUS_INVALID_PARAMETER`.

The call stays pending until the handle has an event, then completes with one event
(section 6). The program MUST keep at least two `WAIT_EVENT` calls pending while it has
monitors, and send a new one before it handles a completed one. A handle may have at
most 8 pending; one more gets `STATUS_QUOTA_EXCEEDED`. Closing the handle completes the
pending calls with `STATUS_CANCELLED`. The program MUST NOT cancel them otherwise, and
MUST bind the handle to a completion port (section 2) so that a thread ending does not
cancel them: a cancelled `WAIT_EVENT` MAY be taken as the handle closing
(ARCHITECTURE.md, "When IddCx does not pass the file cleanup"). A handle's event space
is made at its first `ADD`.

Under UMDF every call is pending at first, so a `WAIT_EVENT` that is refused (the 9th,
for example) may fail through the completion port rather than at once; the program
treats both alike.

### CURSOR_SHAPE

Input: `CursorShapeRequest`. Output: `CursorShapeReply` followed by the pixels,
`pitch * height` bytes. The call is buffered like the others: for at most 256 KiB, a
direct buffer gains nothing under UMDF, which copies the data between processes anyway.

- The output buffer MUST be at least `CURSOR_SHAPE_BUFFER` bytes: 32 plus
  256 * 256 * 4, which holds the largest shape the driver accepts. A shorter one gets
  `STATUS_BUFFER_TOO_SMALL`, and one longer than 512 KiB (`CURSOR_SHAPE_OUTPUT_MAX`)
  `STATUS_INVALID_PARAMETER`.
- The driver keeps only the current shape of each monitor. An `id` that is not the
  current one, or a monitor the handle does not own, gets `STATUS_NOT_FOUND`; the
  program waits for the next `Cursor` event.

## 6. Events

### Kinds

- **Textures** (`EVENT_TEXTURES`): the monitor has a new set of three textures. It comes
  with the first frame of each swap chain Windows gives the monitor (at the start, after
  a mode change, a GPU reset or a change of GPU), before that frame's `Frame`, since the
  frame gives the size; and with a frame of another size. `generation` counts up. The program MUST open the new
  textures and close those of older generations (section 7).
- **Frame** (`EVENT_FRAME`): a new frame is in texture `slot` of generation
  `generation`, with key `number` (section 7).
- **Cursor** (`EVENT_CURSOR`): the cursor moved, changed shape, appeared or hid. The
  position comes with every event; a new `shape_id` means a new shape, fetched with
  `CURSOR_SHAPE`.
- **Arrived** (`EVENT_ARRIVED`): the driver made the monitor again after its adapter
  restarted (after sleep, for example). The id, serial, mode and name are the same; the
  CCD ids may be new. The program places the monitor again with them.
- **Gone** (`EVENT_GONE`): the monitor is gone and will not come back; its id is dead.
  `GONE_FAILED`: the driver could not keep it or make it again. `GONE_SESSION`: the
  handle's session left the console (section 11).

### Order and merging

The driver keeps a handle's events in a fixed space and never waits for the program:

- For one monitor, a `Textures` or `Arrived` event comes before any `Frame` of its
  generation, and nothing comes after `Gone`.
- At most one undelivered `Frame` per monitor: a newer frame replaces it.
- At most one undelivered `Cursor` per monitor: a newer one replaces it, with the
  newest position and shape id.
- A newer `Textures` replaces an undelivered older one of the same monitor, and drops
  its undelivered `Frame`.
- A newer `Arrived` replaces an undelivered older one of the same monitor: the newest
  CCD ids count.
- `Textures`, `Arrived` and `Gone` are never dropped otherwise.
- A monitor's events can reach the program before its `ADD` answers: Windows may give
  the monitor a swap chain while it makes it, and then its first events are released
  and complete waiting `WAIT_EVENT` calls just before the `ADD` completes, so they
  normally arrive first; a completion port keeps no order either way. The program MUST
  hold events for a monitor id it does not know yet until that `ADD` answers (the
  owner's decision on #10).
- The space has 32 places (twice `max_monitors`). A monitor takes one from its `ADD`
  until it is removed, or until its `Gone` is delivered. A program that reads no events
  while its monitors fail fills them, and its next `ADD` gets `STATUS_RETRY` (on a
  handle of minor 0, `STATUS_QUOTA_EXCEEDED`) until it reads them.
- Events of different monitors take turns. `Gone`, `Arrived` and `Textures` go before
  `Cursor`, and `Cursor` before `Frame`.

Pending calls MAY complete in a different order than the program sees them complete.
The program MUST therefore use `generation` and `number`, not arrival order, to tell an
old frame from a new one.

## 7. Frames

- Each monitor's frames go through a ring of three textures (`TEXTURE_RING`), made by the
  driver on the GPU Windows renders the monitor on, with the monitor's size and the
  format in `Textures.format`. In 1.0 the format is `DXGI_FORMAT_B8G8R8A8_UNORM` (87).
- The textures are shared with named NT handles and a keyed mutex
  (`D3D11_RESOURCE_MISC_SHARED_NTHANDLE | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX`), and
  can at least be bound as a shader resource.
- The names are opaque to the program: at most 63 UTF-16 units and a zero. Each starts
  with `Global\`, because the driver host runs in session 0 and the program in the
  user's session. The driver makes them hard to guess (a random part of at least 64
  bits), but a name is not a secret: the barrier is each texture's security descriptor,
  which gives only the handle's user read and write of the shared resource, and its
  Medium mandatory label (section 11). Such names open in the
  user's session: seen on a real PC (#4).
- The program opens each texture with `ID3D11Device1::OpenSharedResourceByName`, read
  and write access, on a D3D11 device made on the adapter with `Textures.adapter_luid`.

### Keys

The keyed mutex's key says who may use a texture:

- Key 0 means free. The driver writes a frame into a texture it acquired with key 0, and
  releases it with the frame's `number` as the key. Then it sends the `Frame` event.
- The program acquires the texture with the event's `number` and a timeout of 0, reads
  or copies it, and releases it with key 0.
- If the program got `WAIT_TIMEOUT`, the driver has taken the texture back for a newer
  frame: the program MUST skip this frame. It MUST NOT wait with a longer timeout.
- `AcquireSync` returns `WAIT_TIMEOUT` and `WAIT_ABANDONED` as success codes, so a
  wrapper that turns failures into errors (Rust's `?`) passes both as success. Both sides
  MUST compare the returned code with `S_OK` themselves. On `WAIT_ABANDONED`, or a device
  removed error, the side MUST stop using the textures of that generation and wait for
  the next `Textures` event (the program) or the next swap chain (the driver).
- The driver takes a free texture first. If none is free, it MAY take back the texture
  of the oldest frame the program has not acquired, by acquiring it with that frame's
  `number` and a timeout of 0. If the program holds all three, the driver drops the
  frame.
- The program SHOULD release a texture within one frame time, after copying it.

So a frame is never read while it is written, the driver never waits for the program,
and the newest frame wins.

## 8. Cursor

Unless the monitor was added with `ADD_CURSOR_IN_FRAME`, the driver asks Windows for a
hardware cursor on the monitor, and Windows then leaves the cursor out of the frames.
The program draws it from `Cursor` events and shapes.

- `x` and `y` are where the cursor image's top left is on the monitor, as IddCx gives
  them in `IDARG_OUT_QUERY_HWCURSOR`; they can be negative. The hot spot is in the shape.
- Shapes are at most 256 by 256 pixels. A larger shape is not handed over, and the old
  one is dropped: until a shape that fits comes, `Cursor` events say hidden, with
  `shape_id` 0, so that no stale shape is drawn. What Windows does with a larger cursor
  (draw it into the frames) is To check on a real PC.
- `CURSOR_ALPHA` pixels are 32-bit BGRA with alpha. `CURSOR_MASKED_COLOR` pixels are
  32-bit BGRA whose alpha byte is a mask (section 3, constants). The driver converts
  IddCx's shape types to these two numbers: it maps each type by its name and does not
  copy IddCx's numbers.

## 9. Limits

| Limit | Value | Constant |
|---|---|---|
| Monitors, all handles together | 16 | `MAX_MONITORS` (driver), `max_monitors` |
| Pending `WAIT_EVENT` per handle | 8 | `WAIT_EVENT_MAX_PENDING` |
| Handles with a version, all users together | 64 | `MAX_HANDLES` |
| Handles with a version, one user | 8 | `MAX_HANDLES_PER_USER` |
| Width | 640 to 16384 px | `MIN_WIDTH`, `MAX_SIDE` |
| Height | 480 to 16384 px | `MIN_HEIGHT`, `MAX_SIDE` |
| Refresh rate | 1000 to 500000 mHz | `MIN_REFRESH_MHZ`, `MAX_REFRESH_MHZ` |
| Monitor name | 13 printable ASCII bytes | `NAME_MAX` |
| Textures per monitor | 3 | `TEXTURE_RING` |
| Texture name | 64 UTF-16 units, the zero included | `TEXTURE_NAME_MAX` |
| Cursor shape | 256 x 256 px | `CURSOR_MAX_SIDE` |
| `CURSOR_SHAPE` output buffer | at least 262176 bytes | `CURSOR_SHAPE_BUFFER` |
| `CURSOR_SHAPE` output buffer | at most 524288 bytes | `CURSOR_SHAPE_OUTPUT_MAX` |
| `WAIT_EVENT` output buffer | at most 4096 bytes | `WAIT_EVENT_OUTPUT_MAX` |

The program keeps its own, lower limits (6 monitors, or 10 with "No limits"). Raising
`MAX_MONITORS` needs a driver release, because IddCx fixes it when the adapter starts.

## 10. Errors

The driver completes a failed call with an `NTSTATUS`. The program sees it from
`DeviceIoControl` or `GetOverlappedResult` as the Win32 error in the last column.

| Status | Win32 error | When |
|---|---|---|
| `STATUS_INVALID_PARAMETER` | `ERROR_INVALID_PARAMETER` (87) | Malformed input: a wrong `size`, a value out of range, a bad name, an output buffer longer than the call's limit (section 9). |
| `STATUS_BUFFER_TOO_SMALL` | `ERROR_INSUFFICIENT_BUFFER` (122) | The output buffer is shorter than the answer's 1.0 size. |
| `STATUS_INVALID_DEVICE_REQUEST` | `ERROR_INVALID_FUNCTION` (1) | An unknown call code. |
| `STATUS_INVALID_DEVICE_STATE` | `ERROR_BAD_COMMAND` (22) | No successful `VERSION` of the same major on this handle. |
| `STATUS_NOT_SUPPORTED` | `ERROR_NOT_SUPPORTED` (50) | An unknown flag, or a feature not offered. |
| `STATUS_NOT_FOUND` | `ERROR_NOT_FOUND` (1168) | A monitor id this handle does not own, or a cursor shape id that is not current. |
| `STATUS_OBJECT_NAME_COLLISION` | `ERROR_ALREADY_EXISTS` (183) | The serial number is in use. |
| `STATUS_QUOTA_EXCEEDED` | `ERROR_NOT_ENOUGH_QUOTA` (1816) | Too many monitors, pending `WAIT_EVENT` or handles. |
| `STATUS_ACCESS_DENIED` | `ERROR_ACCESS_DENIED` (5) | The caller is not the handle's user and session, or that session is not the console session. |
| `STATUS_DEVICE_NOT_READY` | `ERROR_NOT_READY` (21) | The adapter is not started. |
| `STATUS_CANCELLED` | `ERROR_OPERATION_ABORTED` (995) | A pending `WAIT_EVENT` ended because the handle closed. |
| `STATUS_UNSUCCESSFUL` | `ERROR_GEN_FAILURE` (31) | Windows refused the monitor. |
| `STATUS_RETRY` | `ERROR_RETRY` (1237) | Since 1.1: `ADD` on a handle whose event space is full; read the events, then try again. |

Any other error means the driver host stopped or the device went away. The program MUST
then treat the handle as lost: close it, wait for the interface to come back, and add its
monitors again.

## 11. Security considerations

The driver runs in a UMDF driver host as LocalService. The interface is reachable by
every interactive user of the PC, so it MUST NOT trust the program. These measures
apply; ARCHITECTURE.md, "Security", says how the code keeps them.

- **Who can open it.** The INF's SDDL, `D:P(A;;GA;;;SY)(A;;GRGW;;;IU)`, lets in SYSTEM
  and interactive users only, and the INF sets `DeviceCharacteristics` to `0x100`
  (`FILE_DEVICE_SECURE_OPEN`), so the same check applies to any name below the device.
  The driver refuses an open with a name after the interface's path
  (`STATUS_OBJECT_NAME_NOT_FOUND`); seen on a real PC (#9). Per caller:

  | Caller | Outcome |
  |---|---|
  | A process of the console user, medium integrity or higher | Opens for reading and writing; every call. |
  | A low integrity process | The device's default integrity label refuses writing up, so it opens for reading only and can call `VERSION` alone; it gets no state. |
  | An AppContainer or a restricted token | The SDDL grants no AppContainer SID or restricting SID: the open is refused. |
  | A user of another session (Remote Desktop, a user switched away) | Opens, but the session gate leaves `VERSION` and `WAIT_EVENT`, which brings nothing without monitors. |
  | A service other than SYSTEM, a network logon | The open is refused. |

  How UMDF applies `FILE_DEVICE_SECURE_OPEN` and the low integrity case are To check on
  a real PC.
- **Who calls.** The INF sets `UmdfImpersonationLevel = Identification`, and the program
  opens the handle with `SECURITY_IDENTIFICATION` (section 2). On every gated call the
  driver calls `WdfRequestImpersonate` at `SecurityIdentification` and reads `TokenUser`
  and `TokenSessionId` from the token. This is the only way the driver learns who calls;
  it does not look the calling process up by its id, which LocalService could not open.
- **The session gate (fast user switching).** Several users can be logged on at once, and
  only the console session's desktop is shown on the displays, the driver's monitors
  included. A process in another session MUST NOT get frames of the console user's
  desktop. The handle's user and session are recorded at its first successful
  `VersionRequest`, which comes before `SET_RENDER_ADAPTER` and `ADD`. The driver refuses
  `ADD`, `UPDATE_MODE` and `SET_RENDER_ADAPTER` with `STATUS_ACCESS_DENIED` unless the
  caller is the handle's user, in the handle's session, and that session equals
  `WTSGetActiveConsoleSessionId()`. It checks the console session again before it writes
  a frame into a texture or makes textures, and before every `Frame`, `Cursor` and
  `Textures` event: when the handle's session is no longer the console session, it
  writes no more frames into the textures it shared (a process of the old session may
  still have them open), overwrites a frame it was copying at that moment as far as the
  GPU allows (the keyed mutex does not stop every reader; ARCHITECTURE.md, section 5,
  has the limits), sends no more of those events, removes the handle's monitors
  and sends `Gone` with `GONE_SESSION`. The program also removes its monitors itself when its
  session leaves the console and adds them back on return; the driver's check holds even
  when a program does not. To check on a real PC: identification gives the token's user
  and session, and the console session changes before the next user's desktop reaches
  the monitors.
- **One handle, its own monitors.** A monitor id of another handle gets
  `STATUS_NOT_FOUND`, the same answer as an id that never existed. Only the serial
  number check (`STATUS_OBJECT_NAME_COLLISION`) shows that some live monitor has a
  serial; serial numbers are screen ids, not secrets.
- **Textures.** A texture's name is not a secret: it travels in events, and a process
  that learns it must still pass the texture's security descriptor. The descriptor's
  DACL has one ACE, for the handle's user, read from the token as above, granting
  `DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE` and nothing more (no
  `WRITE_DAC`, no `DELETE`). Its SACL has a Medium mandatory label with no-read-up and
  no-write-up, so a process of the same user at Low integrity (a sandboxed browser tab,
  for example) cannot open the texture, not even for reading. Seen on a real PC (#10,
  #12): a Medium integrity process of the user opens a texture, a Low integrity one is
  refused. The name's random part keeps another process from making an object of that name first
  (the owner's decision on #10).
- **Input.** Every length is checked against the buffer before a byte is read, every
  field against its range, and the name byte by byte. Nothing is allocated from a size
  the program sent.
- **Denial of service.** Only a handle opened for writing, whose caller the driver can
  read, gets state, made at its first `VersionRequest`: at most 64 such handles in all,
  and 8 of one user (the user read from the token, as above). Windows itself refuses
  every call but `VERSION` on a handle without write access, by the access bits of the
  codes. So a low integrity process
  cannot use up the places, and one user cannot take them all from another. Eight
  leaves Prostir room for a restart that overlaps the old process, and for a test tool
  beside it. A handle's event space, of fixed size, is made only at its first
  `ADD`, which only the console session can do. One console user can make up to 16
  monitors and keep up to 8 calls pending per handle. A user who fills the 16 monitors
  keeps other handles of the same session from adding more; other sessions cannot add
  monitors at all. Opening many handles without `VERSION` costs the driver nothing.
- **A crash.** A bug in the driver ends the driver host, not Windows. The driver never
  lets a panic cross into Windows (ARCHITECTURE.md, "Security").

Out of scope: a process of the console user with the same rights as the program can open
its own handle and add its own monitors; it gets frames of the same user's desktop,
which it could already capture. An administrator can do anything on the PC.

## 12. Versions of this document

- 1.0 (not released yet): the first version. Amended before release: only a handle
  opened for writing, whose caller the driver can read, gets state, and one user gets at
  most 8 (`MAX_HANDLES_PER_USER`); `UPDATE_MODE` answers `UpdateModeReply`, whose
  outcome says whether the mode changed in place, the monitor was made again with the
  new mode, or it was made again with its old mode after Windows refused the new one
  (`UPDATE_OLD_MODE_RESTORED`, a success); the monitor keeps its place only in place;
  an unknown outcome reads as `UPDATE_MADE_AGAIN`.

  Amended again before release: a newer `Arrived` replaces an undelivered older one; the
  program holds events of a monitor id it does not know yet until that `ADD` answers; a
  handle's event space has 32 places, and an `ADD` that finds them full gets
  `STATUS_QUOTA_EXCEEDED`; a texture's security descriptor grants read and write of the
  shared resource only, with a Medium mandatory label. `WAIT_EVENT`
  and `CURSOR_SHAPE` refuse an output buffer longer than 4096 bytes and 512 KiB; a
  cursor shape larger than 256 by 256 gives `Cursor` events with no shape, hidden; the
  session gate also stops frames being written into the textures.
- 1.1 (not released yet): `STATUS_RETRY` for an `ADD` whose handle's event space is
  full, on a handle of minor 1 or newer; a handle of minor 0 keeps getting
  `STATUS_QUOTA_EXCEEDED` there.
