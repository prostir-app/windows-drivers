//! The checks, and the Windows calls behind them.

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write as _};
use std::process::{Command, ExitCode, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use prostir_driver_interface::display::{
    ADD_HDR10, AddReply, AddRequest, INTERFACE_GUID, INTERFACE_MAJOR, INTERFACE_MINOR, IOCTL_ADD,
    IOCTL_REMOVE, IOCTL_UPDATE_MODE, IOCTL_VERSION, MAX_HANDLES, MAX_HANDLES_PER_USER, MonitorName,
    RemoveRequest, UPDATE_IN_PLACE, UPDATE_MADE_AGAIN, UPDATE_OLD_MODE_RESTORED, UpdateModeReply,
    UpdateModeRequest, VersionReply, VersionRequest,
};
use prostir_driver_interface::{Luid, Message, Status};

use crate::sys::*;

mod frames;

/// Puts every connected monitor on the desktop, extended, as Win+P's Extend does.
/// The real monitors keep the modes Windows remembers for them.
fn place() {
    // SAFETY: no paths or modes are supplied; the flags ask for the extend topology.
    let result = unsafe {
        SetDisplayConfig(
            0,
            core::ptr::null_mut(),
            0,
            core::ptr::null_mut(),
            SDC_TOPOLOGY_EXTEND | SDC_APPLY,
        )
    };
    if result != 0 {
        info(format!("SetDisplayConfig: error {result}"));
    }
}

/// How long Windows may take to show or drop a monitor.
const SETTLE: Duration = Duration::from_secs(10);

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["all"] => all(),
        ["list"] => {
            list();
            Ok(())
        }
        ["open-texture", low, high, name] => return frames::open_texture(low, high, name),
        ["hold", serial] => serial
            .parse()
            .map_err(|_| "the serial is a number".to_string())
            .and_then(hold),
        _ => Err("usage: prostir-display-test all | list | hold SERIAL".to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            println!("ERROR {e}");
            ExitCode::FAILURE
        }
    }
}

// The device interface.

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn from_wide(s: &[u16]) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end])
}

/// Splits a list of zero-terminated wide strings that ends with an empty one.
fn wide_list(buffer: &[u16]) -> Vec<String> {
    buffer
        .split(|&c| c == 0)
        .take_while(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

fn interface_guid() -> GUID {
    GUID {
        Data1: INTERFACE_GUID.data1,
        Data2: INTERFACE_GUID.data2,
        Data3: INTERFACE_GUID.data3,
        Data4: INTERFACE_GUID.data4,
    }
}

/// The paths of the driver's device interface, present devices only.
fn interface_paths() -> Result<Vec<String>, String> {
    let guid = interface_guid();
    let mut len = 0u32;
    // SAFETY: out pointer and a GUID that live through the call.
    let cr = unsafe {
        CM_Get_Device_Interface_List_SizeW(
            &mut len,
            &guid,
            std::ptr::null(),
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    };
    if cr != CR_SUCCESS {
        return Err(format!(
            "CM_Get_Device_Interface_List_SizeW: CONFIGRET {cr}"
        ));
    }
    let mut buffer = vec![0u16; len as usize];
    // SAFETY: the buffer holds `len` wide characters.
    let cr = unsafe {
        CM_Get_Device_Interface_ListW(
            &guid,
            std::ptr::null(),
            buffer.as_mut_ptr(),
            len,
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    };
    if cr != CR_SUCCESS {
        return Err(format!("CM_Get_Device_Interface_ListW: CONFIGRET {cr}"));
    }
    Ok(wide_list(&buffer))
}

/// One handle to the driver, opened as INTERFACE.md, section 2, says.
struct Device(HANDLE);

// SAFETY: a file handle may be used from any thread.
unsafe impl Sync for Device {}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and closed once.
        unsafe { CloseHandle(self.0) };
    }
}

impl Device {
    fn open() -> Result<Self, String> {
        Self::open_path(&first_path()?)
    }

    fn open_path(path: &str) -> Result<Self, String> {
        Self::open_with(path, GENERIC_READ | GENERIC_WRITE)
    }

    fn open_with(path: &str, access: u32) -> Result<Self, String> {
        let name = wide(path);
        // SAFETY: a zero-terminated name; no security attributes, no template.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            // SAFETY: no arguments.
            return Err(format!("open {path}: error {}", unsafe { GetLastError() }));
        }
        Ok(Self(handle))
    }

    /// One call; the bytes the driver wrote, or the Win32 error.
    fn call(&self, code: u32, input: &[u8], output: &mut [u8]) -> Result<usize, u32> {
        // SAFETY: a new manual-reset event, unnamed.
        let event = unsafe { CreateEventW(std::ptr::null_mut(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            // SAFETY: no arguments.
            return Err(unsafe { GetLastError() });
        }
        let mut overlapped = OVERLAPPED {
            Internal: 0,
            InternalHigh: 0,
            Offset: 0,
            OffsetHigh: 0,
            // The low bit keeps the completion off a completion port the handle may be
            // bound to (`frames.rs`); the call is waited for here.
            hEvent: (event as usize | 1) as HANDLE,
        };
        let mut written = 0u32;
        // SAFETY: the buffers and `overlapped` live until the call completes, waited for
        // below.
        let ok = unsafe {
            DeviceIoControl(
                self.0,
                code,
                if input.is_empty() {
                    std::ptr::null()
                } else {
                    input.as_ptr().cast()
                },
                input.len() as u32,
                if output.is_empty() {
                    std::ptr::null_mut()
                } else {
                    output.as_mut_ptr().cast()
                },
                output.len() as u32,
                &mut written,
                &mut overlapped,
            )
        };
        let mut result = Ok(());
        if ok == 0 {
            // SAFETY: no arguments.
            let error = unsafe { GetLastError() };
            if error == ERROR_IO_PENDING {
                // SAFETY: the call above is pending on this handle and `overlapped`.
                let done = unsafe { GetOverlappedResult(self.0, &mut overlapped, &mut written, 1) };
                if done == 0 {
                    // SAFETY: no arguments.
                    result = Err(unsafe { GetLastError() });
                }
            } else {
                result = Err(error);
            }
        }
        // SAFETY: the event is ours and no call uses it any more.
        unsafe { CloseHandle(event) };
        result.map(|()| written as usize)
    }

    fn version_with(&self, major: u16, minor: u16) -> Result<VersionReply, u32> {
        let request = encode(&VersionRequest {
            interface_major: major,
            interface_minor: minor,
        });
        let mut out = [0u8; 64];
        let n = self.call(IOCTL_VERSION, &request, &mut out)?;
        VersionReply::decode(&out[..n])
            .map(|(r, _)| r)
            .map_err(|_| u32::MAX)
    }

    fn version(&self) -> Result<VersionReply, u32> {
        self.version_with(INTERFACE_MAJOR, INTERFACE_MINOR)
    }

    fn add(&self, request: &AddRequest) -> Result<AddReply, u32> {
        let mut out = [0u8; 64];
        let n = self.call(IOCTL_ADD, &encode(request), &mut out)?;
        AddReply::decode(&out[..n])
            .map(|(r, _)| r)
            .map_err(|_| u32::MAX)
    }

    fn update(
        &self,
        monitor: u32,
        width: u32,
        height: u32,
        refresh_mhz: u32,
    ) -> Result<UpdateModeReply, u32> {
        let request = UpdateModeRequest {
            monitor,
            width,
            height,
            refresh_mhz,
        };
        let mut out = [0u8; 64];
        let n = self.call(IOCTL_UPDATE_MODE, &encode(&request), &mut out)?;
        UpdateModeReply::decode(&out[..n])
            .map(|(r, _)| r)
            .map_err(|_| u32::MAX)
    }

    fn remove(&self, monitor: u32) -> Result<(), u32> {
        self.call(IOCTL_REMOVE, &encode(&RemoveRequest { monitor }), &mut [])
            .map(drop)
    }
}

fn first_path() -> Result<String, String> {
    interface_paths()?
        .into_iter()
        .next()
        .ok_or_else(|| "the driver's interface is not there".to_string())
}

fn encode<T: Message>(m: &T) -> Vec<u8> {
    let mut b = vec![0; T::SIZE];
    let n = m.encode(&mut b).unwrap_or(0);
    b.truncate(n);
    b
}

fn request(serial: u32, width: u32, height: u32, refresh_mhz: u32, name: &str) -> AddRequest {
    AddRequest {
        serial,
        width,
        height,
        refresh_mhz,
        flags: 0,
        name: MonitorName::new(name).unwrap_or_default(),
    }
}

// What Windows shows.

/// The device ids of Prostir's monitors that Plug and Play has now.
fn pnp_monitors() -> Vec<String> {
    let filter = wide("DISPLAY");
    let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
    let mut len = 0u32;
    // SAFETY: out pointer and a zero-terminated filter.
    if unsafe { CM_Get_Device_ID_List_SizeW(&mut len, filter.as_ptr(), flags) } != CR_SUCCESS {
        return Vec::new();
    }
    let mut buffer = vec![0u16; len as usize];
    // SAFETY: the buffer holds `len` wide characters.
    let cr = unsafe { CM_Get_Device_ID_ListW(filter.as_ptr(), buffer.as_mut_ptr(), len, flags) };
    if cr != CR_SUCCESS {
        return Vec::new();
    }
    wide_list(&buffer)
        .into_iter()
        .filter(|id| id.to_ascii_uppercase().starts_with("DISPLAY\\PSR0001\\"))
        .collect()
}

fn query(flags: u32) -> (Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>) {
    for _ in 0..5 {
        let (mut np, mut nm) = (0u32, 0u32);
        // SAFETY: out pointers.
        if unsafe { GetDisplayConfigBufferSizes(flags, &mut np, &mut nm) } != 0 {
            continue;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        // SAFETY: the buffers hold the counts given.
        let r = unsafe {
            QueryDisplayConfig(
                flags,
                &mut np,
                paths.as_mut_ptr(),
                &mut nm,
                modes.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        };
        if r == 0 {
            paths.truncate(np as usize);
            modes.truncate(nm as usize);
            return (paths, modes);
        }
    }
    (Vec::new(), Vec::new())
}

#[derive(Debug, Clone, Default)]
struct Target {
    /// The EDID's name, as Windows read it.
    name: String,
    manufacturer: u16,
    product: u16,
    /// A monitor is connected to the target.
    available: bool,
    /// On the desktop: width, height, refresh rate in mHz, and the position.
    active: Option<(u32, u32, u32, i32, i32)>,
    /// On the desktop: the target mode's width and height (Windows may scale the
    /// desktop to it).
    signal: Option<(u32, u32)>,
}

fn luid(l: Luid) -> LUID {
    LUID {
        LowPart: l.low,
        HighPart: l.high,
    }
}

/// What CCD knows of a target, if any path has it.
fn target(adapter: Luid, id: u32) -> Option<Target> {
    let adapter = luid(adapter);
    let (all, _) = query(QDC_ALL_PATHS);
    let mine =
        |p: &&DISPLAYCONFIG_PATH_INFO| p.targetInfo.adapterId == adapter && p.targetInfo.id == id;
    let paths: Vec<_> = all.iter().filter(mine).collect();
    if paths.is_empty() {
        return None;
    }
    let mut t = Target {
        available: paths.iter().any(|p| p.targetInfo.targetAvailable != 0),
        ..Target::default()
    };
    let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: adapter,
            id,
        },
        flags: 0,
        outputTechnology: 0,
        edidManufactureId: 0,
        edidProductCodeId: 0,
        connectorInstance: 0,
        monitorFriendlyDeviceName: [0; 64],
        monitorDevicePath: [0; 128],
    };
    // SAFETY: a packet of the size its header says.
    if unsafe { DisplayConfigGetDeviceInfo(&mut name.header) } == 0 {
        t.name = from_wide(&name.monitorFriendlyDeviceName);
        t.manufacturer = name.edidManufactureId;
        t.product = name.edidProductCodeId;
    }
    let (active, modes) = query(QDC_ONLY_ACTIVE_PATHS);
    if let Some(p) = active.iter().find(mine) {
        let target = modes.get(p.targetInfo.modeInfoIdx as usize);
        let source = modes.get(p.sourceInfo.modeInfoIdx as usize);
        if let (Some(target), Some(source)) = (target, source) {
            let v = target.targetMode.vSyncFreq;
            let mhz = u64::from(v.Numerator) * 1000 / u64::from(v.Denominator.max(1));
            let (w, h, x, y) = source.source();
            t.active = Some((w, h, mhz as u32, x, y));
            let size = target.targetMode.activeSize;
            t.signal = Some((size.cx, size.cy));
        }
    }
    Some(t)
}

/// Sets the desktop size of a target on the desktop through CCD, as a program does
/// after a mode change; nothing else changes, and nothing is saved.
fn resize(adapter: Luid, id: u32, width: u32, height: u32) {
    let adapter = luid(adapter);
    let (mut paths, mut modes) = query(QDC_ONLY_ACTIVE_PATHS);
    let Some(path) = paths
        .iter()
        .find(|p| p.targetInfo.adapterId == adapter && p.targetInfo.id == id)
    else {
        info("resize: the target is not on the desktop");
        return;
    };
    let Some(source) = modes.get_mut(path.sourceInfo.modeInfoIdx as usize) else {
        info("resize: no source mode");
        return;
    };
    source.set_source_size(width, height);
    // SAFETY: the paths and modes Windows gave, with one source size changed; the
    // counts are theirs.
    let result = unsafe {
        SetDisplayConfig(
            paths.len() as u32,
            paths.as_mut_ptr(),
            modes.len() as u32,
            modes.as_mut_ptr(),
            SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
        )
    };
    if result != 0 {
        info(format!("resize: SetDisplayConfig error {result}"));
    }
}

/// `UPDATE_MODE` of a monitor made at 1920x1080 at 60 Hz: a size it listed changes in
/// place, another makes it again, and back. Windows may keep the desktop's old size,
/// scaled (INTERFACE.md, section 5); the program then sets the desktop size through
/// CCD, as here.
fn update_mode(r: &mut Report, a: &Device, first: &AddReply) {
    let (luid, id) = (first.adapter_luid, first.target_id);
    let place_of = |t: &Option<Target>| t.as_ref().and_then(|t| t.active).map(|a| (a.3, a.4));
    let place_before = place_of(&target(luid, id));
    let steps = [
        (
            "a smaller listed size, 1600x900",
            1600,
            900,
            UPDATE_IN_PLACE,
        ),
        ("another size, 1500x1000", 1500, 1000, UPDATE_MADE_AGAIN),
        (
            "a larger listed size, 2560x1440",
            2560,
            1440,
            UPDATE_IN_PLACE,
        ),
        ("back, 1920x1080", 1920, 1080, UPDATE_IN_PLACE),
    ];
    for (name, width, height, outcome) in steps {
        let name = format!("update to {name}");
        let reply = a.update(first.monitor, width, height, 60_000);
        let Ok(reply) = reply else {
            r.check(&name, false, format!("{reply:?}"));
            continue;
        };
        r.check(
            &format!("{name}: the reply says {}", said(outcome)),
            reply.outcome == outcome,
            said(reply.outcome),
        );
        r.check(
            &format!("{name}: the same target"),
            (reply.adapter_luid, reply.target_id) == (luid, id),
            format!("{reply:?}"),
        );
        let desktop = || {
            target(luid, id)
                .and_then(|t| t.active)
                .is_some_and(|(w, h, ..)| (w, h) == (width, height))
        };
        if reply.outcome == UPDATE_IN_PLACE {
            let signal = || target(luid, id).is_some_and(|t| t.signal == Some((width, height)));
            r.check(
                &format!("{name}: the signal, in place"),
                settle(signal),
                describe(&target(luid, id)),
            );
            sleep(Duration::from_secs(1));
            if !desktop() {
                info(format!(
                    "{name}: desktop size set, was {}",
                    describe(&target(luid, id))
                ));
                resize(luid, id, width, height);
            }
        } else if !settle(desktop) {
            // A monitor made again may come back off the desktop; the program then
            // places it again, as here.
            info(format!(
                "{name}: placed again, was {}",
                describe(&target(luid, id))
            ));
            place();
        }
        let ok = settle(desktop);
        let shown = target(luid, id);
        r.check(&format!("{name}: on the desktop"), ok, describe(&shown));
        if reply.outcome == UPDATE_IN_PLACE {
            r.check(
                &format!("{name}: the same place"),
                place_of(&shown) == place_before,
                format!("{} (was {place_before:?})", describe(&shown)),
            );
        }
    }
    r.refused(
        "update, output of 8 bytes",
        a.call(
            IOCTL_UPDATE_MODE,
            &encode(&UpdateModeRequest {
                monitor: first.monitor,
                width: 1280,
                height: 720,
                refresh_mhz: 60_000,
            }),
            &mut [0; 8],
        ),
        Status::BufferTooSmall,
    );
    sleep(Duration::from_secs(1));
    let shown = target(luid, id);
    r.check(
        "a refused update changes nothing",
        shown.as_ref().is_some_and(|t| {
            t.signal == Some((1920, 1080)) && t.active.is_some_and(|a| (a.0, a.1) == (1920, 1080))
        }),
        describe(&shown),
    );
}

fn said(outcome: u32) -> &'static str {
    match outcome {
        UPDATE_IN_PLACE => "in place",
        UPDATE_MADE_AGAIN => "made again",
        UPDATE_OLD_MODE_RESTORED => "old mode restored",
        _ => "something else",
    }
}

/// Waits until `f` holds, up to [`SETTLE`].
fn settle(mut f: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < SETTLE {
        if f() {
            return true;
        }
        sleep(Duration::from_millis(250));
    }
    f()
}

fn present(reply: &AddReply) -> bool {
    target(reply.adapter_luid, reply.target_id).is_some_and(|t| t.available)
}

// The checks.

#[derive(Default)]
struct Report {
    failed: usize,
    passed: usize,
}

impl Report {
    fn check(&mut self, name: &str, ok: bool, detail: impl std::fmt::Display) {
        if ok {
            self.passed += 1;
            println!("PASS {name}: {detail}");
        } else {
            self.failed += 1;
            println!("FAIL {name}: {detail}");
        }
    }

    /// Checks that a call failed with `status`.
    fn refused<T: std::fmt::Debug>(&mut self, name: &str, got: Result<T, u32>, status: Status) {
        let want = status.win32_error();
        self.check(
            name,
            matches!(got, Err(e) if e == want),
            format!("{got:?}, want error {want} ({status:?})"),
        );
    }
}

fn info(text: impl std::fmt::Display) {
    println!("INFO {text}");
}

fn describe(t: &Option<Target>) -> String {
    match t {
        None => "no CCD target".to_string(),
        Some(t) => {
            let mut s = format!(
                "name {:?}, EDID id {:04X}/{:04X}, connected {}",
                t.name, t.manufacturer, t.product, t.available
            );
            match t.active {
                Some((w, h, mhz, x, y)) => {
                    let _ = write!(s, ", on the desktop {w}x{h} at {mhz} mHz, at ({x}, {y})");
                    if let Some((sw, sh)) = t.signal {
                        let _ = write!(s, ", signal {sw}x{sh}");
                    }
                }
                None => s.push_str(", not on the desktop"),
            }
            s
        }
    }
}

fn all() -> Result<(), String> {
    let mut r = Report::default();
    let paths = interface_paths()?;
    info(format!("interface: {paths:?}"));
    let before = pnp_monitors();
    info(format!("Prostir monitors before: {before:?}"));
    let path = paths
        .first()
        .ok_or("the driver's interface is not there")?
        .clone();

    // Any name after the interface's path is refused (INTERFACE.md, section 11).
    for name in ["\\extra", "\\", ":x"] {
        let named = Device::open_path(&format!("{path}{name}"));
        r.check(
            &format!("an open with {name} after the interface's path is refused"),
            named
                .as_ref()
                .err()
                .is_some_and(|e| e.ends_with(&format!("error {ERROR_FILE_NOT_FOUND}"))),
            match &named {
                Ok(_) => "opened".to_string(),
                Err(e) => e.clone(),
            },
        );
    }

    // VERSION.
    let a = Device::open_path(&path)?;
    let mut out = [0u8; 64];
    let n = a.call(IOCTL_VERSION, &[], &mut out);
    let bare = n.ok().and_then(|n| VersionReply::decode(&out[..n]).ok());
    r.check(
        "version without input",
        bare.is_some_and(|(v, size)| v.interface_major == INTERFACE_MAJOR && size == 32),
        format!("{bare:?}"),
    );
    r.refused(
        "ADD before VERSION",
        a.add(&request(9100, 1920, 1080, 60_000, "x")),
        Status::InvalidDeviceState,
    );
    let reply = a.version();
    r.check(
        "version 1.1",
        reply.is_ok_and(|v| {
            v.interface_major == 1 && v.interface_minor == 1 && v.max_monitors == 16
        }),
        format!("{reply:?}"),
    );
    r.refused(
        "version, output of 16 bytes",
        a.call(
            IOCTL_VERSION,
            &encode(&VersionRequest::default()),
            &mut [0; 16],
        ),
        Status::BufferTooSmall,
    );
    r.refused(
        "version, 4 input bytes",
        a.call(IOCTL_VERSION, &[8, 0, 0, 0], &mut [0; 64]),
        Status::InvalidParameter,
    );
    r.refused(
        "version, size field 4",
        a.call(IOCTL_VERSION, &[4, 0, 0, 0, 1, 0, 0, 0], &mut [0; 64]),
        Status::InvalidParameter,
    );
    r.refused(
        "version, size field past the buffer",
        a.call(IOCTL_VERSION, &[100, 0, 0, 0, 1, 0, 0, 0], &mut [0; 64]),
        Status::InvalidParameter,
    );
    r.refused(
        "unknown call",
        a.call(IOCTL_VERSION | (0x8FF << 2), &[], &mut [0; 64]),
        Status::InvalidDeviceRequest,
    );
    for (major, label) in [(INTERFACE_MAJOR + 1, "newer"), (0, "older")] {
        let other = Device::open_path(&path)?;
        let v = other.version_with(major, 0);
        r.check(
            &format!("version, {label} major, answered"),
            v.is_ok_and(|v| v.interface_major == INTERFACE_MAJOR),
            format!("{v:?}"),
        );
        r.refused(
            &format!("version, {label} major, then ADD"),
            other.add(&request(9101, 1920, 1080, 60_000, "x")),
            Status::InvalidDeviceState,
        );
    }

    // A VERSION refused for its output buffer fixes nothing: a newer major with 16
    // bytes of output, then 1.0, and ADD works.
    let fresh = Device::open_path(&path)?;
    r.refused(
        "version, newer major, output of 16 bytes",
        fresh.call(
            IOCTL_VERSION,
            &encode(&VersionRequest {
                interface_major: INTERFACE_MAJOR + 1,
                interface_minor: 0,
            }),
            &mut [0; 16],
        ),
        Status::BufferTooSmall,
    );
    // The reply always carries the driver's major; the ADD below is the real check.
    if let Err(e) = fresh.version() {
        info(format!("version 1.0 after a refused one: error {e}"));
    }
    let added = fresh.add(&request(9103, 1920, 1080, 60_000, "x"));
    r.check(
        "version 1.0 after a refused one, then ADD",
        added.is_ok(),
        format!("{added:?}"),
    );
    if let Ok(added) = added {
        r.check(
            "version 1.0 after a refused one, REMOVE",
            fresh.remove(added.monitor).is_ok(),
            "",
        );
    }
    drop(fresh);

    // ADD, and what Windows shows.
    let first = a.add(&request(9001, 1920, 1080, 60_000, "Prostir Test"));
    r.check(
        "add 1920x1080 at 60 Hz",
        first.is_ok(),
        format!("{first:?}"),
    );
    let first = first.map_err(|e| format!("ADD failed with {e}, the rest needs a monitor"))?;
    r.check(
        "add: Windows has the target",
        settle(|| present(&first)),
        describe(&target(first.adapter_luid, first.target_id)),
    );
    r.check(
        "add: Plug and Play has the monitor",
        settle(|| pnp_monitors().len() > before.len()),
        format!("{:?}", pnp_monitors()),
    );
    let shown = target(first.adapter_luid, first.target_id);
    r.check(
        "add: the EDID name",
        shown.as_ref().is_some_and(|t| t.name == "Prostir Test"),
        describe(&shown),
    );
    settle(|| target(first.adapter_luid, first.target_id).is_some_and(|t| t.active.is_some()));
    let shown = target(first.adapter_luid, first.target_id);
    match shown.as_ref().and_then(|t| t.active) {
        Some((w, h, mhz, ..)) => r.check(
            "add: the mode on the desktop",
            w == 1920 && h == 1080 && mhz.abs_diff(60_000) < 100,
            describe(&shown),
        ),
        None => info(format!(
            "add: Windows did not put it on the desktop: {}",
            describe(&shown)
        )),
    }

    // Bad requests: nothing is made.
    let count = pnp_monitors().len();
    let bad = [
        (
            "add, width 100",
            request(9102, 100, 1080, 60_000, "x"),
            Status::InvalidParameter,
        ),
        (
            "add, 0 Hz",
            request(9102, 1920, 1080, 0, "x"),
            Status::InvalidParameter,
        ),
        (
            "add, unknown flag",
            AddRequest {
                flags: 1 << 9,
                ..request(9102, 1920, 1080, 60_000, "x")
            },
            Status::NotSupported,
        ),
        (
            "add, HDR10 not offered",
            AddRequest {
                flags: ADD_HDR10,
                ..request(9102, 1920, 1080, 60_000, "x")
            },
            Status::NotSupported,
        ),
        (
            "add, the serial in use",
            request(9001, 1920, 1080, 60_000, "x"),
            Status::ObjectNameCollision,
        ),
    ];
    for (name, req, status) in bad {
        r.refused(name, a.add(&req), status);
    }
    let mut name = encode(&request(9102, 1920, 1080, 60_000, "x"));
    name[25] = 0x07;
    r.refused(
        "add, a name byte that is not printable",
        a.call(IOCTL_ADD, &name, &mut [0; 64]),
        Status::InvalidParameter,
    );
    r.refused(
        "add, 39 bytes",
        a.call(IOCTL_ADD, &name[..39], &mut [0; 64]),
        Status::InvalidParameter,
    );
    r.refused(
        "add, output of 8 bytes",
        a.call(
            IOCTL_ADD,
            &encode(&request(9102, 1920, 1080, 60_000, "x")),
            &mut [0; 8],
        ),
        Status::BufferTooSmall,
    );
    sleep(Duration::from_secs(1));
    r.check(
        "bad requests made no monitor",
        pnp_monitors().len() == count,
        format!("{:?}", pnp_monitors()),
    );

    // UPDATE_MODE.
    update_mode(&mut r, &a, &first);
    r.refused(
        "update, 100x100",
        a.update(first.monitor, 100, 100, 60_000),
        Status::InvalidParameter,
    );
    r.refused(
        "update, an unknown monitor",
        a.update(9999, 1920, 1080, 60_000),
        Status::NotFound,
    );

    // A mode only DisplayID can hold (the vertical front porch is over 63 lines).
    let hi = a.add(&request(9003, 2560, 1440, 144_000, "Prostir 144"));
    r.check("add 2560x1440 at 144 Hz", hi.is_ok(), format!("{hi:?}"));
    if let Ok(hi) = hi {
        settle(|| target(hi.adapter_luid, hi.target_id).is_some_and(|t| t.active.is_some()));
        let shown = target(hi.adapter_luid, hi.target_id);
        match shown.as_ref().and_then(|t| t.active) {
            Some((w, h, mhz, ..)) => r.check(
                "add 144 Hz: the mode on the desktop",
                (w, h) == (2560, 1440) && mhz.abs_diff(144_000) < 200,
                describe(&shown),
            ),
            None => info(format!(
                "add 144 Hz: not on the desktop: {}",
                describe(&shown)
            )),
        }
        r.check(
            "remove the 144 Hz monitor",
            a.remove(hi.monitor).is_ok(),
            "",
        );
    }

    // Two handles, each with its own monitors.
    let b = Device::open_path(&path)?;
    b.version()
        .map_err(|e| format!("VERSION on a second handle: {e}"))?;
    let second = b.add(&request(9002, 1280, 720, 60_000, "Prostir B"));
    r.check("second handle: add", second.is_ok(), format!("{second:?}"));
    if let Ok(second) = second {
        r.check(
            "second handle: Windows has the target",
            settle(|| present(&second)),
            describe(&target(second.adapter_luid, second.target_id)),
        );
        r.refused(
            "another handle's monitor: remove",
            a.remove(second.monitor),
            Status::NotFound,
        );
        r.refused(
            "another handle's monitor: update",
            a.update(second.monitor, 1920, 1080, 60_000),
            Status::NotFound,
        );
        drop(b);
        r.check(
            "closing a handle removes its monitor",
            settle(|| !present(&second)),
            describe(&target(second.adapter_luid, second.target_id)),
        );
        r.check(
            "closing a handle keeps the other's",
            present(&first),
            describe(&target(first.adapter_luid, first.target_id)),
        );
    }

    // A process ended without REMOVE.
    kill_test(&mut r)?;

    // Handle slots; `a` is this user's only handle with a version now.
    handle_slots(&mut r)?;

    // WAIT_EVENT, frames and the cursor (#4).
    frames::wait_event_calls(&mut r, &path)?;
    frames::frames_and_cursor(&mut r, &path)?;

    // The limit: 16 monitors, all handles together.
    let mut more = Vec::new();
    for serial in 9200..9216 {
        match a.add(&request(serial, 1280, 720, 60_000, "Prostir n")) {
            Ok(reply) => more.push(reply),
            Err(e) => {
                info(format!("add {serial}: error {e} after {} more", more.len()));
                break;
            }
        }
    }
    r.check(
        "16 monitors at once",
        more.len() == 15,
        format!("{} added besides the first", more.len()),
    );
    r.refused(
        "the 17th monitor",
        a.add(&request(9300, 1280, 720, 60_000, "x")),
        Status::QuotaExceeded,
    );
    settle(|| pnp_monitors().len() >= before.len() + 16);
    info(format!(
        "Plug and Play with 16: {} monitors",
        pnp_monitors().len()
    ));
    for m in &more {
        if let Err(e) = a.remove(m.monitor) {
            r.check("remove one of the 16", false, format!("error {e}"));
        }
    }

    // REMOVE.
    r.check("remove", a.remove(first.monitor).is_ok(), "");
    r.refused("remove twice", a.remove(first.monitor), Status::NotFound);
    r.check(
        "remove: Windows drops the target",
        settle(|| !present(&first)),
        describe(&target(first.adapter_luid, first.target_id)),
    );
    drop(a);
    r.check(
        "no Prostir monitor is left",
        settle(|| pnp_monitors().len() == before.len()),
        format!("{:?}", pnp_monitors()),
    );

    println!("{} passed, {} failed", r.passed, r.failed);
    if r.failed == 0 {
        Ok(())
    } else {
        Err(format!("{} checks failed", r.failed))
    }
}

/// A child process adds a monitor and is ended without closing its handle.
/// Handles opened for reading only get no slot; one user gets `MAX_HANDLES_PER_USER`
/// (INTERFACE.md, section 11). Expects one handle of this user with a version open.
fn handle_slots(r: &mut Report) -> Result<(), String> {
    let path = first_path()?;
    let readers = (0..MAX_HANDLES + 8)
        .map(|_| Device::open_with(&path, GENERIC_READ))
        .collect::<Result<Vec<_>, _>>()?;
    let answered = readers.iter().filter(|d| d.version().is_ok()).count();
    r.check(
        "handles opened for reading: VERSION answered, no slot taken",
        answered == readers.len(),
        format!("{answered} of {}", readers.len()),
    );
    if let Some(reader) = readers.first() {
        r.refused(
            "a handle opened for reading: ADD",
            reader.add(&request(9300, 1280, 720, 60_000, "Prostir r")),
            Status::AccessDenied,
        );
    }
    let mut writers = Vec::new();
    let refused = loop {
        let d = Device::open_path(&path)?;
        match d.version() {
            Ok(_) => writers.push(d),
            Err(e) => break Some(e),
        }
        if writers.len() > MAX_HANDLES as usize {
            break None;
        }
    };
    let want = Status::QuotaExceeded.win32_error();
    r.check(
        "one user's handles: the 9th refused",
        writers.len() + 1 == MAX_HANDLES_PER_USER as usize && refused == Some(want),
        format!(
            "{} more besides the first, then {refused:?}, want error {want}",
            writers.len()
        ),
    );
    writers.pop();
    let again = Device::open_path(&path)?.version();
    r.check(
        "a closed handle frees its slot",
        again.is_ok(),
        format!("{again:?}"),
    );
    info("handle slots: one user only; another user's handles were not tried");
    Ok(())
}

fn kill_test(r: &mut Report) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut child = Command::new(exe)
        .args(["hold", "9004"])
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("start the child: {e}"))?;
    let mut line = String::new();
    if let Some(out) = child.stdout.take() {
        let _ = BufReader::new(out).read_line(&mut line);
    }
    let words: Vec<_> = line.split_whitespace().collect();
    let held = match words.as_slice() {
        ["added", monitor, low, high, target] => {
            let n = |s: &str| s.parse::<i64>().ok();
            match (n(monitor), n(low), n(high), n(target)) {
                (Some(m), Some(l), Some(h), Some(t)) => Some(AddReply {
                    monitor: m as u32,
                    adapter_luid: Luid {
                        low: l as u32,
                        high: h as i32,
                    },
                    target_id: t as u32,
                }),
                _ => None,
            }
        }
        _ => None,
    };
    let Some(held) = held else {
        let _ = child.kill();
        let _ = child.wait();
        r.check(
            "killed process: the child added a monitor",
            false,
            line.trim(),
        );
        return Ok(());
    };
    r.check(
        "killed process: Windows has its target",
        settle(|| present(&held)),
        describe(&target(held.adapter_luid, held.target_id)),
    );
    child.kill().map_err(|e| format!("end the child: {e}"))?;
    let _ = child.wait();
    r.check(
        "killed process: its monitor is removed",
        settle(|| !present(&held)),
        describe(&target(held.adapter_luid, held.target_id)),
    );
    Ok(())
}

/// Adds a monitor, says so on one line, and waits to be ended.
fn hold(serial: u32) -> Result<(), String> {
    let device = Device::open()?;
    device.version().map_err(|e| format!("VERSION: {e}"))?;
    let reply = device
        .add(&request(serial, 1280, 720, 60_000, "Prostir hold"))
        .map_err(|e| format!("ADD: {e}"))?;
    println!(
        "added {} {} {} {}",
        reply.monitor, reply.adapter_luid.low, reply.adapter_luid.high, reply.target_id
    );
    let _ = std::io::stdout().flush();
    loop {
        sleep(Duration::from_secs(3600));
    }
}

/// Prints Prostir's monitors as Plug and Play and CCD see them.
fn list() {
    println!("interface: {:?}", interface_paths());
    println!("Plug and Play: {:?}", pnp_monitors());
    let (paths, _) = query(QDC_ALL_PATHS);
    let mut seen = Vec::new();
    for p in &paths {
        let key = (p.targetInfo.adapterId, p.targetInfo.id);
        if p.targetInfo.targetAvailable == 0 || seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let l = Luid {
            low: key.0.LowPart,
            high: key.0.HighPart,
        };
        let t = target(l, key.1);
        println!(
            "target {:08X}:{:08X} {}: {}",
            key.0.HighPart,
            key.0.LowPart,
            key.1,
            describe(&t)
        );
    }
}
