//! The rules behind a fake [`Idd`].

use std::cell::RefCell;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;

use prostir_driver_interface::display::{
    ADD_CURSOR_IN_FRAME, ADD_HDR10, CURSOR_SHAPE_OUTPUT_MAX, FEATURE_HDR10, MAX_HANDLES,
    MAX_HANDLES_PER_USER, MonitorName, TEXTURE_NAME_MAX, TEXTURE_RING,
};

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Call {
    Create {
        adapter: u32,
        id: u32,
        serial: u32,
        connector: u32,
        mode: Mode,
    },
    Depart(u32),
    Update(u32, Mode),
    Render(u32, Luid),
}

/// Windows, faked. The adapter is a number counting its starts; a monitor is
/// `adapter * 1000 + id`.
#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<Call>>,
    console: Mutex<Option<u32>>,
    refuse: Mutex<bool>,
    /// A mode `create_monitor` refuses.
    refuse_mode: Mutex<Option<Mode>>,
    /// Refuses `update_mode`.
    refuse_update: Mutex<bool>,
    /// When set, `create_monitor` says it started, then waits to be let go.
    pause: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    /// The handles `wake` was called for.
    woken: Mutex<Vec<HandleId>>,
    /// How often `session_left` was called.
    left: Mutex<usize>,
}

const LUID: Luid = Luid { low: 0x77, high: 0 };

impl Idd for Fake {
    type Adapter = u32;
    type Monitor = u32;

    fn create_monitor(&self, adapter: u32, m: &NewMonitor<'_>) -> Result<Arrival<u32>, Status> {
        // The EDID holds the mode and the serial.
        let timing = prostir_display_edid::preferred_timing(m.edid).unwrap();
        assert_eq!(timing, Timing::for_mode(m.mode).unwrap());
        assert_eq!(&m.edid[12..16], &m.serial.to_le_bytes());
        assert_eq!(m.container_id, container_id(m.serial));
        if let Some((started, go)) = self.pause.lock().unwrap().take() {
            started.send(()).unwrap();
            go.recv().unwrap();
        }
        self.calls.lock().unwrap().push(Call::Create {
            adapter,
            id: m.id,
            serial: m.serial,
            connector: m.connector,
            mode: m.mode,
        });
        if *self.refuse.lock().unwrap() || *self.refuse_mode.lock().unwrap() == Some(m.mode) {
            return Err(Status::Unsuccessful);
        }
        Ok(Arrival {
            monitor: adapter * 1000 + m.id,
            adapter_luid: LUID,
            target_id: 0x100 + m.id,
        })
    }

    fn depart(&self, monitor: u32) {
        self.calls.lock().unwrap().push(Call::Depart(monitor));
    }

    fn update_mode(&self, monitor: u32, mode: Mode) -> Result<(), Status> {
        self.calls.lock().unwrap().push(Call::Update(monitor, mode));
        if *self.refuse_update.lock().unwrap() {
            return Err(Status::Unsuccessful);
        }
        Ok(())
    }

    fn set_render_adapter(&self, adapter: u32, luid: Luid) -> Result<(), Status> {
        self.calls.lock().unwrap().push(Call::Render(adapter, luid));
        Ok(())
    }

    fn console_session(&self) -> Option<u32> {
        *self.console.lock().unwrap()
    }

    fn wake(&self, handle: HandleId) {
        self.woken.lock().unwrap().push(handle);
    }

    fn session_left(&self) {
        *self.left.lock().unwrap() += 1;
    }
}

const A: HandleId = HandleId(0xA);
const B: HandleId = HandleId(0xB);

fn user(n: u8) -> Sid {
    // S-1-5-21-n
    Sid::new(&[1, 2, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, n, 0, 0, 0]).unwrap()
}

fn caller(n: u8, session: u32) -> Caller {
    Caller {
        user: user(n),
        session,
    }
}

const ME: Caller = Caller {
    user: Sid {
        bytes: {
            let mut b = [0; SID_MAX];
            let s = [1, 2, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, 1, 0, 0, 0];
            let mut i = 0;
            while i < s.len() {
                b[i] = s[i];
                i += 1;
            }
            b
        },
        len: 16,
    },
    session: 1,
};

fn v1() -> VersionRequest {
    VersionRequest {
        interface_major: INTERFACE_MAJOR,
        interface_minor: INTERFACE_MINOR,
    }
}

fn add(serial: u32) -> AddRequest {
    AddRequest {
        serial,
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        flags: 0,
        name: MonitorName::new("Prostir").unwrap(),
    }
}

/// A started driver with handle `A` (and `B`) of the console user, session 1.
fn driver() -> Driver<Fake> {
    let d = Driver::new(Fake::default(), 0);
    *d.idd().console.lock().unwrap() = Some(1);
    d.adapter_started(1);
    d.version(A, true, &v1(), Some(ME)).unwrap();
    d.version(B, true, &v1(), Some(ME)).unwrap();
    d
}

fn calls(d: &Driver<Fake>) -> Vec<Call> {
    std::mem::take(&mut *d.idd().calls.lock().unwrap())
}

fn count(d: &Driver<Fake>) -> usize {
    lock(&d.table).monitors.len()
}

#[test]
fn sid_parses_and_refuses() {
    assert_eq!(ME.user, user(1));
    assert_eq!(user(1).as_bytes().len(), 16);
    // Extra bytes after the SID are left out.
    let mut long = user(2).as_bytes().to_vec();
    long.extend([9, 9, 9]);
    assert_eq!(Sid::new(&long), Some(user(2)));
    assert_eq!(Sid::new(&[]), None);
    assert_eq!(Sid::new(&[2, 0, 0, 0, 0, 0, 0, 5]), None, "revision 2");
    assert_eq!(Sid::new(&[1, 16]), None, "16 sub-authorities");
    assert_eq!(Sid::new(&[1, 1, 0, 0, 0, 0, 0, 5, 1]), None, "cut short");
    let largest = [[1u8, 15].as_slice(), &[0; 66]].concat();
    assert_eq!(Sid::new(&largest).unwrap().as_bytes().len(), SID_MAX);
}

#[test]
fn version_fixes_the_handle_once() {
    let d = Driver::new(Fake::default(), 0);
    *d.idd().console.lock().unwrap() = Some(1);
    d.adapter_started(1);
    // Before VERSION, every other call is refused.
    assert_eq!(
        d.add(A, Some(&ME), &add(1)),
        Err(Status::InvalidDeviceState)
    );
    assert_eq!(
        d.remove(A, &RemoveRequest { monitor: 1 }),
        Err(Status::InvalidDeviceState)
    );
    // Another major: answered, but the handle stays unusable, and a later VERSION
    // changes nothing.
    let v2 = VersionRequest {
        interface_major: INTERFACE_MAJOR + 1,
        interface_minor: 0,
    };
    assert_eq!(d.version(A, true, &v2, Some(ME)), Ok(()));
    assert_eq!(d.version(A, true, &v1(), Some(ME)), Ok(()));
    assert_eq!(
        d.add(A, Some(&ME), &add(1)),
        Err(Status::InvalidDeviceState)
    );
    // An older major too.
    let v0 = VersionRequest {
        interface_major: 0,
        interface_minor: 9,
    };
    d.version(B, true, &v0, Some(ME)).unwrap();
    assert_eq!(
        d.add(B, Some(&ME), &add(1)),
        Err(Status::InvalidDeviceState)
    );
    // The same major with a newer minor works, at the driver's minor.
    let c = HandleId(0xC);
    let newer = VersionRequest {
        interface_major: INTERFACE_MAJOR,
        interface_minor: INTERFACE_MINOR + 3,
    };
    d.version(c, true, &newer, Some(ME)).unwrap();
    assert_eq!(lock(&d.table).handles[&c].minor, INTERFACE_MINOR);
    assert!(d.add(c, Some(&ME), &add(1)).is_ok());
    // The first VERSION's caller stays.
    d.version(c, true, &v1(), Some(caller(2, 1))).unwrap();
    assert_eq!(lock(&d.table).handles[&c].caller, Some(ME));
}

#[test]
fn at_most_max_handles_get_a_version() {
    let d = Driver::new(Fake::default(), 0);
    // Eight users with eight handles each.
    let of = |h: usize| Some(caller(u8::try_from(h / 8).unwrap(), 1));
    for h in 0..MAX_HANDLES as usize {
        d.version(HandleId(h), true, &v1(), of(h)).unwrap();
    }
    let extra = HandleId(MAX_HANDLES as usize);
    assert_eq!(
        d.version(extra, true, &v1(), Some(caller(99, 1))),
        Err(Status::QuotaExceeded)
    );
    // A handle that has one is answered as before.
    assert_eq!(d.version(HandleId(0), true, &v1(), of(0)), Ok(()));
    // A closed handle frees its place.
    d.cleanup(HandleId(3));
    assert_eq!(d.version(extra, true, &v1(), Some(caller(99, 1))), Ok(()));
}

#[test]
fn one_user_gets_at_most_max_handles_per_user() {
    let d = Driver::new(Fake::default(), 0);
    let per_user = MAX_HANDLES_PER_USER as usize;
    for h in 0..per_user {
        d.version(HandleId(h), true, &v1(), Some(ME)).unwrap();
    }
    assert_eq!(
        d.version(HandleId(per_user), true, &v1(), Some(ME)),
        Err(Status::QuotaExceeded)
    );
    // Another user still gets one, and so does this user after a close.
    d.version(HandleId(100), true, &v1(), Some(caller(2, 1)))
        .unwrap();
    d.close(HandleId(0));
    d.version(HandleId(per_user), true, &v1(), Some(ME))
        .unwrap();
    // A caller that could not be read gets no state, so takes no slot.
    for h in 200..200 + MAX_HANDLES as usize {
        assert_eq!(d.version(HandleId(h), true, &v1(), None), Ok(()));
    }
    assert_eq!(
        d.add(HandleId(200), None, &add(1)),
        Err(Status::InvalidDeviceState)
    );
    assert_eq!(lock(&d.table).handles.len(), per_user + 1);
}

#[test]
fn a_handle_opened_for_reading_gets_no_state() {
    let d = Driver::new(Fake::default(), 0);
    *d.idd().console.lock().unwrap() = Some(1);
    d.adapter_started(1);
    for h in 0..(MAX_HANDLES as usize * 2) {
        assert_eq!(d.version(HandleId(h), false, &v1(), Some(ME)), Ok(()));
    }
    assert!(lock(&d.table).handles.is_empty());
    // Its other calls find no version (Windows refuses them before, by the codes'
    // access bits).
    assert_eq!(
        d.add(HandleId(0), Some(&ME), &add(1)),
        Err(Status::InvalidDeviceState)
    );
    // A handle opened for writing still gets its place.
    d.version(HandleId(1000), true, &v1(), Some(ME)).unwrap();
}

#[test]
fn add_makes_a_monitor() {
    let d = driver();
    let reply = d.add(A, Some(&ME), &add(42)).unwrap();
    assert_eq!(
        reply,
        AddReply {
            monitor: 1,
            adapter_luid: LUID,
            target_id: 0x101,
        }
    );
    assert_eq!(
        calls(&d),
        [Call::Create {
            adapter: 1,
            id: 1,
            serial: 42,
            connector: 42 % 16,
            mode: Mode {
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000
            },
        }]
    );
    // Ids count up and are never given twice, not even after a removal.
    d.remove(A, &RemoveRequest { monitor: 1 }).unwrap();
    assert_eq!(calls(&d), [Call::Depart(1001)]);
    assert_eq!(d.add(A, Some(&ME), &add(42)).unwrap().monitor, 2);
    assert_eq!(d.add(B, Some(&ME), &add(43)).unwrap().monitor, 3);
}

#[test]
fn bad_adds_are_refused_and_change_nothing() {
    let d = driver();
    let cases = [
        (
            AddRequest {
                width: 639,
                ..add(1)
            },
            Status::InvalidParameter,
        ),
        (
            AddRequest {
                height: 16385,
                ..add(1)
            },
            Status::InvalidParameter,
        ),
        (
            AddRequest {
                refresh_mhz: 999,
                ..add(1)
            },
            Status::InvalidParameter,
        ),
        (
            AddRequest {
                flags: 1 << 7,
                ..add(1)
            },
            Status::NotSupported,
        ),
        (
            AddRequest {
                flags: ADD_HDR10,
                ..add(1)
            },
            Status::NotSupported,
        ),
    ];
    for (request, status) in cases {
        assert_eq!(d.add(A, Some(&ME), &request), Err(status), "{request:?}");
    }
    // A name that is not printable ASCII, as the wire may carry.
    let mut bytes = add(1).to_bytes();
    bytes[24] = 0x07;
    let (bad_name, _) = AddRequest::decode(&bytes).unwrap();
    assert_eq!(
        d.add(A, Some(&ME), &bad_name),
        Err(Status::InvalidParameter)
    );
    assert_eq!(count(&d), 0);
    assert!(calls(&d).is_empty());
    // The cursor flag is known and taken.
    let cursor = AddRequest {
        flags: ADD_CURSOR_IN_FRAME,
        ..add(1)
    };
    assert!(d.add(A, Some(&ME), &cursor).is_ok());
}

/// Bytes of a request as the program sends them.
trait ToBytes: Message {
    fn to_bytes(&self) -> Vec<u8> {
        let mut b = vec![0; Self::SIZE];
        self.encode(&mut b).unwrap();
        b
    }
}
impl ToBytes for AddRequest {}

#[test]
fn hdr10_is_taken_when_offered() {
    let d = Driver::new(Fake::default(), FEATURE_HDR10);
    *d.idd().console.lock().unwrap() = Some(1);
    d.adapter_started(1);
    d.version(A, true, &v1(), Some(ME)).unwrap();
    let hdr = AddRequest {
        flags: ADD_HDR10,
        ..add(1)
    };
    assert!(d.add(A, Some(&ME), &hdr).is_ok());
}

#[test]
fn a_serial_is_one_monitor() {
    let d = driver();
    d.add(A, Some(&ME), &add(5)).unwrap();
    assert_eq!(
        d.add(B, Some(&ME), &add(5)),
        Err(Status::ObjectNameCollision)
    );
    assert_eq!(
        d.add(A, Some(&ME), &add(5)),
        Err(Status::ObjectNameCollision)
    );
}

#[test]
fn at_most_sixteen_monitors() {
    let d = driver();
    for serial in 0..MAX_MONITORS {
        let h = if serial % 2 == 0 { A } else { B };
        d.add(h, Some(&ME), &add(serial)).unwrap();
    }
    assert_eq!(d.add(A, Some(&ME), &add(99)), Err(Status::QuotaExceeded));
    // Every connector index is taken once.
    let mut connectors: Vec<_> = lock(&d.table)
        .monitors
        .iter()
        .map(|e| e.connector)
        .collect();
    connectors.sort_unstable();
    assert_eq!(connectors, (0..MAX_MONITORS).collect::<Vec<_>>());
    // One removed makes room for one.
    d.remove(A, &RemoveRequest { monitor: 1 }).unwrap();
    assert!(d.add(A, Some(&ME), &add(99)).is_ok());
}

#[test]
fn connector_index_follows_the_serial() {
    assert_eq!(connector_index(3, |_| false), Some(3));
    assert_eq!(connector_index(19, |c| c == 3), Some(4));
    assert_eq!(connector_index(15, |c| c == 15), Some(0));
    assert_eq!(connector_index(u32::MAX, |_| false), Some(15));
    assert_eq!(connector_index(0, |_| true), None);
    // In the driver: two serials with the same remainder.
    let d = driver();
    d.add(A, Some(&ME), &add(1)).unwrap();
    d.add(A, Some(&ME), &add(17)).unwrap();
    let c: Vec<_> = calls(&d)
        .into_iter()
        .map(|c| match c {
            Call::Create { connector, .. } => connector,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(c, [1, 2]);
}

#[test]
fn the_session_gate() {
    let d = driver();
    let other_handle = HandleId(0xD);
    // Another user's handle, in another session.
    d.version(other_handle, true, &v1(), Some(caller(9, 2)))
        .unwrap();
    assert_eq!(
        d.add(other_handle, Some(&caller(9, 2)), &add(1)),
        Err(Status::AccessDenied)
    );
    // The handle's own caller must call.
    assert_eq!(
        d.add(A, Some(&caller(9, 1)), &add(1)),
        Err(Status::AccessDenied)
    );
    assert_eq!(
        d.add(A, Some(&caller(1, 2)), &add(1)),
        Err(Status::AccessDenied)
    );
    assert_eq!(d.add(A, None, &add(1)), Err(Status::AccessDenied));
    // A handle whose caller could not be read has no state.
    let unknown = HandleId(0xE);
    d.version(unknown, true, &v1(), None).unwrap();
    assert_eq!(
        d.add(unknown, Some(&ME), &add(1)),
        Err(Status::InvalidDeviceState)
    );
    // The session left the console.
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    *d.idd().console.lock().unwrap() = Some(2);
    assert_eq!(d.add(A, Some(&ME), &add(2)), Err(Status::AccessDenied));
    let update = UpdateModeRequest {
        monitor: id,
        width: 1280,
        height: 720,
        refresh_mhz: 60_000,
    };
    assert_eq!(
        d.update_mode(A, Some(&ME), &update),
        Err(Status::AccessDenied)
    );
    let render = SetRenderAdapterRequest { luid: LUID };
    assert_eq!(
        d.set_render_adapter(A, Some(&ME), &render),
        Err(Status::AccessDenied)
    );
    *d.idd().console.lock().unwrap() = None;
    assert_eq!(d.add(A, Some(&ME), &add(2)), Err(Status::AccessDenied));
    // REMOVE is not gated.
    assert_eq!(d.remove(A, &RemoveRequest { monitor: id }), Ok(()));
}

#[test]
fn a_handle_sees_only_its_own_monitors() {
    let d = driver();
    let a = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    let update = UpdateModeRequest {
        monitor: a,
        width: 1280,
        height: 720,
        refresh_mhz: 60_000,
    };
    assert_eq!(d.update_mode(B, Some(&ME), &update), Err(Status::NotFound));
    assert_eq!(
        d.remove(B, &RemoveRequest { monitor: a }),
        Err(Status::NotFound)
    );
    assert_eq!(
        d.remove(B, &RemoveRequest { monitor: 99 }),
        Err(Status::NotFound)
    );
    assert_eq!(d.remove(A, &RemoveRequest { monitor: a }), Ok(()));
    assert_eq!(
        d.remove(A, &RemoveRequest { monitor: a }),
        Err(Status::NotFound)
    );
    assert_eq!(d.update_mode(A, Some(&ME), &update), Err(Status::NotFound));
}

#[test]
fn every_monitor_lists_its_timing_first_and_a_short_list() {
    let mode = Mode {
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
    };
    let own = Timing::for_mode(mode).unwrap();
    let timings = listed_timings(own);
    assert_eq!(timings[0], own);
    // `SIZES` without the monitor's own size, and well under the 176 that worked.
    assert_eq!(timings.len(), SIZES.len());
    assert!(timings.len() <= 64);
    let mut sizes = SIZES.to_vec();
    sizes.sort_unstable();
    sizes.dedup();
    assert_eq!(sizes.len(), SIZES.len(), "a size twice");
    // Each at the same refresh rate, and the same timing a mode of that size gets.
    for &(width, height) in &SIZES {
        let other = Mode {
            width,
            height,
            ..mode
        };
        assert_eq!(
            listed_timing(own, width, height),
            Some(Timing::for_mode(other).unwrap()),
            "{other:?}"
        );
        assert!(is_listed(mode, other));
    }
    assert!(!is_listed(
        mode,
        Mode {
            width: 2000,
            ..mode
        }
    ));
    assert!(!is_listed(
        mode,
        Mode {
            refresh_mhz: 59_000,
            ..mode
        }
    ));
    assert!(is_listed(mode, mode));
    // An odd size and refresh rate: the rate read back from the timing is close to the
    // one asked for, so each size gets its timing at nearly that rate.
    let mut worst = 0;
    for (width, height, refresh_mhz) in [
        (1234, 778, 23_976),
        (1234, 778, 59_940),
        (640, 480, 23_976),
        (800, 600, 30_000),
        (1234, 778, 90_000),
        (3840, 2160, 143_856),
        (1920, 1080, 240_000),
    ] {
        let odd = Mode {
            width,
            height,
            refresh_mhz,
        };
        let own = Timing::for_mode(odd).unwrap();
        let own_size_listed = usize::from(SIZES.contains(&(width, height)));
        assert_eq!(
            listed_timings(own).len(),
            SIZES.len() + 1 - own_size_listed,
            "{odd:?}"
        );
        for &(width, height) in SIZES.iter().filter(|&&s| s != (odd.width, odd.height)) {
            let listed = listed_timing(own, width, height).unwrap();
            let asked = Timing::for_mode(Mode {
                width,
                height,
                refresh_mhz,
            })
            .unwrap();
            assert_eq!(
                Timing {
                    clock_10khz: asked.clock_10khz,
                    ..listed
                },
                asked,
                "{odd:?}"
            );
            let off = refresh_mhz.abs_diff(super::refresh_mhz(&listed).unwrap());
            worst = worst.max(off * 100_000 / refresh_mhz);
        }
    }
    // In thousandths of a percent (`the_refresh_rate_read_back_is_close` sweeps them).
    assert!(worst <= 150, "{worst}");
}

#[test]
fn a_listed_size_changes_in_place() {
    let d = driver();
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    calls(&d);
    let mode = Mode {
        width: 2560,
        height: 1440,
        refresh_mhz: 60_000,
    };
    let update = UpdateModeRequest {
        monitor: id,
        width: mode.width,
        height: mode.height,
        refresh_mhz: mode.refresh_mhz,
    };
    let in_place = UpdateModeReply {
        outcome: UPDATE_IN_PLACE,
        adapter_luid: LUID,
        target_id: 0x100 + id,
    };
    assert_eq!(d.update_mode(A, Some(&ME), &update), Ok(in_place));
    assert_eq!(calls(&d), [Call::Update(1001, mode)]);
    assert_eq!(lock(&d.table).entry(id).unwrap().mode, mode);
    // And back: the monitor's own mode is listed too.
    let back = UpdateModeRequest {
        width: 1920,
        height: 1080,
        ..update
    };
    assert_eq!(d.update_mode(A, Some(&ME), &back), Ok(in_place));
    assert_eq!(
        calls(&d),
        [Call::Update(
            1001,
            Mode {
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000
            }
        )]
    );
    // Refused: the monitor keeps its mode.
    *d.idd().refuse_update.lock().unwrap() = true;
    assert_eq!(
        d.update_mode(A, Some(&ME), &update),
        Err(Status::Unsuccessful)
    );
    assert_eq!(lock(&d.table).entry(id).unwrap().mode.width, 1920);
}

#[test]
fn another_size_makes_the_monitor_again() {
    let d = driver();
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    calls(&d);
    let mode = Mode {
        width: 2560,
        height: 1440,
        refresh_mhz: 144_000,
    };
    let update = UpdateModeRequest {
        monitor: id,
        width: mode.width,
        height: mode.height,
        refresh_mhz: mode.refresh_mhz,
    };
    assert_eq!(
        d.update_mode(A, Some(&ME), &update),
        Ok(UpdateModeReply {
            outcome: UPDATE_MADE_AGAIN,
            adapter_luid: LUID,
            target_id: 0x100 + id,
        })
    );
    // It leaves and comes back with the new EDID, the same id, serial and connector.
    assert_eq!(
        calls(&d),
        [
            Call::Depart(1001),
            Call::Create {
                adapter: 1,
                id,
                serial: 1,
                connector: 1,
                mode,
            }
        ]
    );
    let t = lock(&d.table);
    let e = t.entry(id).unwrap();
    assert_eq!((e.mode, e.serial, e.connector), (mode, 1, 1));
    drop(t);
    // It now lists the sizes at 144 Hz: one of them changes in place.
    let listed = UpdateModeRequest {
        width: 1280,
        height: 720,
        ..update
    };
    assert_eq!(
        d.update_mode(A, Some(&ME), &listed).map(|r| r.outcome),
        Ok(UPDATE_IN_PLACE)
    );
    assert!(matches!(calls(&d).as_slice(), [Call::Update(1001, _)]));
    // The same rules as ADD.
    let bad = UpdateModeRequest {
        width: 100,
        ..update
    };
    assert_eq!(
        d.update_mode(A, Some(&ME), &bad),
        Err(Status::InvalidParameter)
    );
    assert!(calls(&d).is_empty());
}

#[test]
fn a_refused_mode_leaves_the_old_one() {
    let d = driver();
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    let old = lock(&d.table).entry(id).unwrap().mode;
    calls(&d);
    let update = UpdateModeRequest {
        monitor: id,
        width: 2000,
        height: 1000,
        refresh_mhz: 60_000,
    };
    *d.idd().refuse_mode.lock().unwrap() = Some(Mode {
        width: 2000,
        height: 1000,
        refresh_mhz: 60_000,
    });
    // A success: the monitor left and came back, with its old mode.
    assert_eq!(
        d.update_mode(A, Some(&ME), &update),
        Ok(UpdateModeReply {
            outcome: UPDATE_OLD_MODE_RESTORED,
            adapter_luid: LUID,
            target_id: 0x100 + id,
        })
    );
    let c = calls(&d);
    assert_eq!(c.len(), 3, "{c:?}");
    assert!(
        matches!(c[2], Call::Create { mode, .. } if mode == old),
        "{c:?}"
    );
    assert_eq!(lock(&d.table).entry(id).unwrap().mode, old);
    // Still there, and removable.
    assert_eq!(d.remove(A, &RemoveRequest { monitor: id }), Ok(()));
    assert_eq!(calls(&d), [Call::Depart(1001)]);

    // Neither mode can be made: the monitor is gone.
    let id = d.add(A, Some(&ME), &add(2)).unwrap().monitor;
    calls(&d);
    *d.idd().refuse.lock().unwrap() = true;
    let update = UpdateModeRequest {
        monitor: id,
        ..update
    };
    assert_eq!(
        d.update_mode(A, Some(&ME), &update),
        Err(Status::Unsuccessful)
    );
    assert_eq!(count(&d), 0);
    assert_eq!(
        d.remove(A, &RemoveRequest { monitor: id }),
        Err(Status::NotFound)
    );
}

#[test]
fn a_closed_handle_takes_only_its_monitors() {
    let d = driver();
    d.add(A, Some(&ME), &add(1)).unwrap();
    d.add(A, Some(&ME), &add(2)).unwrap();
    let b = d.add(B, Some(&ME), &add(3)).unwrap().monitor;
    calls(&d);
    d.cleanup(A);
    let mut departed = calls(&d);
    departed.sort_by_key(|c| format!("{c:?}"));
    assert_eq!(departed, [Call::Depart(1001), Call::Depart(1002)]);
    assert_eq!(count(&d), 1);
    // A's state is gone; B keeps its monitor.
    assert_eq!(
        d.add(A, Some(&ME), &add(4)),
        Err(Status::InvalidDeviceState)
    );
    assert_eq!(d.remove(B, &RemoveRequest { monitor: b }), Ok(()));
    // Closing a handle twice, or one never seen, does nothing.
    d.cleanup(A);
    d.cleanup(HandleId(0x99));
    assert_eq!(calls(&d), [Call::Depart(1003)]);
}

#[test]
fn a_handle_closed_while_add_runs() {
    let d = Arc::new(driver());
    let (started_tx, started_rx) = channel();
    let (go_tx, go_rx) = channel();
    *d.idd().pause.lock().unwrap() = Some((started_tx, go_rx));
    let adder = {
        let d = Arc::clone(&d);
        thread::spawn(move || d.add(A, Some(&ME), &add(1)))
    };
    started_rx.recv().unwrap();
    // The serial is taken while Windows makes the monitor.
    assert_eq!(
        d.add(B, Some(&ME), &add(1)),
        Err(Status::ObjectNameCollision)
    );
    // Cleanup does not wait for ADD.
    d.cleanup(A);
    go_tx.send(()).unwrap();
    assert_eq!(adder.join().unwrap(), Err(Status::Cancelled));
    let c = calls(&d);
    assert!(
        matches!(c.as_slice(), [Call::Create { .. }, Call::Depart(1001)]),
        "{c:?}"
    );
    assert_eq!(count(&d), 0);
}

#[test]
fn windows_refusing_leaves_nothing() {
    let d = driver();
    *d.idd().refuse.lock().unwrap() = true;
    assert_eq!(d.add(A, Some(&ME), &add(1)), Err(Status::Unsuccessful));
    assert_eq!(count(&d), 0);
    *d.idd().refuse.lock().unwrap() = false;
    assert!(d.add(A, Some(&ME), &add(1)).is_ok());
}

#[test]
fn adapter_not_started() {
    let d = Driver::new(Fake::default(), 0);
    *d.idd().console.lock().unwrap() = Some(1);
    d.version(A, true, &v1(), Some(ME)).unwrap();
    assert_eq!(d.add(A, Some(&ME), &add(1)), Err(Status::DeviceNotReady));
    // The render preference waits for the adapter.
    let render = SetRenderAdapterRequest { luid: LUID };
    assert_eq!(d.set_render_adapter(A, Some(&ME), &render), Ok(()));
    assert!(calls(&d).is_empty());
    d.adapter_started(1);
    assert_eq!(calls(&d), [Call::Render(1, LUID)]);
    assert!(d.add(A, Some(&ME), &add(1)).is_ok());
}

#[test]
fn set_render_adapter_with_the_adapter_started() {
    let d = driver();
    let render = SetRenderAdapterRequest { luid: LUID };
    assert_eq!(d.set_render_adapter(A, Some(&ME), &render), Ok(()));
    assert_eq!(calls(&d), [Call::Render(1, LUID)]);
    // Zero removes the preference: passed on, and not applied at a restart.
    let none = SetRenderAdapterRequest {
        luid: Luid::default(),
    };
    d.set_render_adapter(A, Some(&ME), &none).unwrap();
    assert!(d.adapter_stopped());
    d.adapter_started(2);
    assert_eq!(calls(&d), [Call::Render(1, Luid::default())]);
}

#[test]
fn an_adapter_restart_makes_the_monitors_again() {
    let d = driver();
    let a = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    let b = d.add(B, Some(&ME), &add(17)).unwrap().monitor;
    calls(&d);
    assert!(d.adapter_stopped());
    assert_eq!(d.add(A, Some(&ME), &add(2)), Err(Status::DeviceNotReady));
    let update = UpdateModeRequest {
        monitor: a,
        width: 1280,
        height: 720,
        refresh_mhz: 60_000,
    };
    assert_eq!(
        d.update_mode(A, Some(&ME), &update),
        Err(Status::DeviceNotReady)
    );
    d.adapter_started(2);
    // Same ids, serials and connector indexes, on the new adapter.
    let c = calls(&d);
    assert_eq!(c.len(), 2);
    for (call, (id, serial, connector)) in c.iter().zip([(a, 1, 1), (b, 17, 2)]) {
        assert!(
            matches!(call, Call::Create { adapter: 2, id: i, serial: s, connector: k, .. }
                if *i == id && *s == serial && *k == connector),
            "{call:?}"
        );
    }
    d.update_mode(A, Some(&ME), &update).unwrap();
    assert!(matches!(calls(&d).as_slice(), [Call::Update(2001, _)]));
    let other = UpdateModeRequest {
        width: 2000,
        height: 1000,
        ..update
    };
    d.update_mode(A, Some(&ME), &other).unwrap();
    assert!(matches!(
        calls(&d).as_slice(),
        [Call::Depart(2001), Call::Create { adapter: 2, .. }]
    ));
    d.cleanup(B);
    assert_eq!(calls(&d), [Call::Depart(2002)]);
}

#[test]
fn a_monitor_removed_while_the_adapter_is_stopped() {
    let d = driver();
    let a = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    calls(&d);
    assert!(d.adapter_stopped());
    // Its IddCx object went with the adapter: nothing to depart.
    assert_eq!(d.remove(A, &RemoveRequest { monitor: a }), Ok(()));
    d.adapter_started(2);
    assert!(calls(&d).is_empty());
    assert_eq!(count(&d), 0);
}

#[test]
fn a_monitor_that_cannot_be_made_again_is_dropped() {
    let d = driver();
    d.add(A, Some(&ME), &add(1)).unwrap();
    assert!(d.adapter_stopped());
    *d.idd().refuse.lock().unwrap() = true;
    d.adapter_started(2);
    assert_eq!(count(&d), 0);
}

#[test]
fn many_handles_at_once() {
    let d = Arc::new(Driver::new(Fake::default(), 0));
    *d.idd().console.lock().unwrap() = Some(1);
    d.adapter_started(1);
    let threads: Vec<_> = (0..8u32)
        .map(|t| {
            let d = Arc::clone(&d);
            thread::spawn(move || {
                let h = HandleId(t as usize);
                d.version(h, true, &v1(), Some(ME)).unwrap();
                for round in 0..200 {
                    let serial = t * 1000 + round;
                    if let Ok(r) = d.add(h, Some(&ME), &add(serial)) {
                        let other = HandleId(((t + 1) % 8) as usize);
                        let req = RemoveRequest { monitor: r.monitor };
                        // The other handle may not have its version yet, or be closed.
                        let theirs = d.remove(other, &req);
                        assert!(
                            matches!(theirs, Err(Status::NotFound | Status::InvalidDeviceState)),
                            "{theirs:?}"
                        );
                        if round % 3 == 0 {
                            d.remove(h, &req).unwrap();
                        }
                    }
                }
                d.cleanup(h);
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(count(&d), 0);
    // Every monitor made was departed exactly once.
    let c = calls(&d);
    let made = c
        .iter()
        .filter(|c| matches!(c, Call::Create { .. }))
        .count();
    let departed = c.iter().filter(|c| matches!(c, Call::Depart(_))).count();
    assert_eq!(made, departed);
}

#[test]
fn the_signal_matches_the_edid() {
    let t = Timing::for_mode(Mode {
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
    })
    .unwrap();
    let s = Signal::new(&t);
    assert_eq!(s.active, (1920, 1080));
    assert_eq!(s.total, (2000, 1111));
    assert_eq!(s.pixel_rate, u64::from(t.clock_10khz) * 10_000);
    let hz = f64::from(s.v_sync.numerator) / f64::from(s.v_sync.denominator);
    assert!((hz - 60.0).abs() < 0.01, "{hz}");
    // In lowest terms: pixel rate / (2000 * 1111).
    let total = 2000 * 1111;
    let g = gcd(s.pixel_rate, total);
    assert_eq!(
        (
            u64::from(s.v_sync.numerator),
            u64::from(s.v_sync.denominator)
        ),
        (s.pixel_rate / g, total / g)
    );
    // The largest mode fits 32 bits, close to its rate.
    let big = Timing::for_mode(Mode {
        width: 16384,
        height: 16384,
        refresh_mhz: 500_000,
    });
    if let Ok(big) = big {
        let s = Signal::new(&big);
        assert!(s.v_sync.denominator > 0 && s.h_sync.denominator > 0);
    }
    assert_eq!(
        Rational::new(0, 0),
        Rational {
            numerator: 0,
            denominator: 1
        }
    );
    assert_eq!(Rational::new(u64::MAX, 3), Rational::new(u64::MAX / 3, 1));
}

#[test]
fn container_ids_differ_by_serial() {
    assert_ne!(container_id(1), container_id(2));
    assert_eq!(container_id(7).data1, 7);
}

#[test]
fn a_version_after_cleanup_is_forgotten_at_close() {
    let d = driver();
    // A VERSION that was still running when the handle's cleanup came.
    for round in 0..(MAX_HANDLES * 2) {
        d.cleanup(A);
        d.version(A, true, &v1(), Some(ME)).unwrap();
        if round == 0 {
            // Even a monitor made after cleanup goes at close.
            d.add(A, Some(&ME), &add(1)).unwrap();
        }
        d.close(A);
        assert!(!lock(&d.table).handles.contains_key(&A));
    }
    assert_eq!(count(&d), 0);
    // The slots are free: a new handle gets a version.
    d.version(HandleId(0xC), true, &v1(), Some(ME)).unwrap();
}

#[test]
fn the_adapter_stops_after_the_calls_in_flight() {
    let d = Arc::new(driver());
    let (started_tx, started_rx) = channel();
    let (go_tx, go_rx) = channel();
    *d.idd().pause.lock().unwrap() = Some((started_tx, go_rx));
    let adder = {
        let d = Arc::clone(&d);
        thread::spawn(move || d.add(A, Some(&ME), &add(1)))
    };
    started_rx.recv().unwrap();
    let stopper = {
        let d = Arc::clone(&d);
        thread::spawn(move || d.adapter_stopped())
    };
    thread::sleep(std::time::Duration::from_millis(200));
    assert!(
        !stopper.is_finished(),
        "D0Exit returned while IddCx was called"
    );
    go_tx.send(()).unwrap();
    assert!(stopper.join().unwrap(), "D0Exit waited for the call");
    // The monitor was made on the adapter that stopped: nothing to depart.
    assert_eq!(adder.join().unwrap(), Err(Status::DeviceNotReady));
    assert!(matches!(calls(&d).as_slice(), [Call::Create { .. }]));
    // Nothing more reaches Windows until the adapter starts again.
    assert_eq!(d.add(A, Some(&ME), &add(2)), Err(Status::DeviceNotReady));
    assert!(calls(&d).is_empty());
}

#[test]
fn update_mode_to_the_same_mode_does_nothing() {
    let d = driver();
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    calls(&d);
    let same = UpdateModeRequest {
        monitor: id,
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
    };
    assert_eq!(
        d.update_mode(A, Some(&ME), &same)
            .map(|r| (r.outcome, r.target_id)),
        Ok((UPDATE_IN_PLACE, 0x100 + id))
    );
    assert!(calls(&d).is_empty());
}

/// Runs `f` on another thread and waits up to 5 s for it: a hang fails the test
/// instead of stopping it.
fn within_5_s<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = channel();
    thread::spawn(move || tx.send(f()).unwrap());
    rx.recv_timeout(std::time::Duration::from_secs(5))
        .expect("hung: a lock was taken twice")
}

fn in_flight(d: &Driver<Fake>) -> usize {
    lock(&d.table).in_flight
}

#[test]
fn a_handle_closed_between_the_two_table_locks_of_add() {
    let d = Arc::new(driver());
    // The handle's cleanup marks the monitor orphan after the first lock and before
    // the second.
    *lock(&d.between_add) = Some(|d, _| d.cleanup(A));
    let added = {
        let d = Arc::clone(&d);
        within_5_s(move || d.add(A, Some(&ME), &add(1)))
    };
    assert_eq!(added, Err(Status::Cancelled));
    *lock(&d.between_add) = None;
    // The table is free, nothing is in flight, and nothing reached Windows.
    assert_eq!(count(&d), 0);
    assert_eq!(in_flight(&d), 0);
    assert!(calls(&d).is_empty());
    // The adapter stopping between them is refused the same way.
    *lock(&d.between_add) = Some(|d, _| assert!(d.adapter_stopped()));
    let d2 = Arc::clone(&d);
    assert_eq!(
        within_5_s(move || d2.add(B, Some(&ME), &add(2))),
        Err(Status::DeviceNotReady)
    );
    assert_eq!((count(&d), in_flight(&d)), (0, 0));
}

/// A monitor of `A` whose made-again `UPDATE_MODE` (to 2000x1000, not listed) is
/// paused inside `create_monitor`; returns the update's thread and its go signal.
fn paused_update(
    d: &Arc<Driver<Fake>>,
) -> (
    u32,
    thread::JoinHandle<Result<UpdateModeReply, Status>>,
    Sender<()>,
) {
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    calls(d);
    let (started_tx, started_rx) = channel();
    let (go_tx, go_rx) = channel();
    *d.idd().pause.lock().unwrap() = Some((started_tx, go_rx));
    let update = UpdateModeRequest {
        monitor: id,
        width: 2000,
        height: 1000,
        refresh_mhz: 60_000,
    };
    let updater = {
        let d = Arc::clone(d);
        thread::spawn(move || d.update_mode(A, Some(&ME), &update))
    };
    started_rx.recv().unwrap();
    // Made again: departed, the new one being made, one call in flight.
    assert_eq!(in_flight(d), 1);
    (id, updater, go_tx)
}

#[test]
fn remove_during_a_made_again_update_mode() {
    let d = Arc::new(driver());
    let (id, updater, go) = paused_update(&d);
    let remover = {
        let d = Arc::clone(&d);
        thread::spawn(move || d.remove(A, &RemoveRequest { monitor: id }))
    };
    thread::sleep(std::time::Duration::from_millis(100));
    assert!(
        !remover.is_finished(),
        "REMOVE waits for the monitor's lock"
    );
    go.send(()).unwrap();
    assert_eq!(
        updater.join().unwrap().map(|r| r.outcome),
        Ok(UPDATE_MADE_AGAIN)
    );
    assert_eq!(remover.join().unwrap(), Ok(()));
    // The new monitor departs; nothing is left, nothing in flight.
    let c = calls(&d);
    assert!(
        matches!(
            c.as_slice(),
            [Call::Depart(1001), Call::Create { .. }, Call::Depart(1001)]
        ),
        "{c:?}"
    );
    assert_eq!((count(&d), in_flight(&d)), (0, 0));
}

#[test]
fn cleanup_during_a_made_again_update_mode() {
    let d = Arc::new(driver());
    let (_, updater, go) = paused_update(&d);
    let cleaner = {
        let d = Arc::clone(&d);
        thread::spawn(move || d.cleanup(A))
    };
    thread::sleep(std::time::Duration::from_millis(100));
    assert!(
        !cleaner.is_finished(),
        "cleanup waits for the monitor's lock"
    );
    go.send(()).unwrap();
    assert!(updater.join().unwrap().is_ok());
    cleaner.join().unwrap();
    let c = calls(&d);
    assert!(
        matches!(
            c.as_slice(),
            [Call::Depart(1001), Call::Create { .. }, Call::Depart(1001)]
        ),
        "{c:?}"
    );
    assert_eq!((count(&d), in_flight(&d)), (0, 0));
}

#[test]
fn the_adapter_stops_during_a_made_again_update_mode() {
    let d = Arc::new(driver());
    let (_, updater, go) = paused_update(&d);
    let stopper = {
        let d = Arc::clone(&d);
        thread::spawn(move || d.adapter_stopped())
    };
    thread::sleep(std::time::Duration::from_millis(100));
    assert!(
        !stopper.is_finished(),
        "D0Exit waits for the call in flight"
    );
    go.send(()).unwrap();
    assert!(stopper.join().unwrap());
    // Made on the adapter that stopped: no ids to give.
    assert_eq!(updater.join().unwrap(), Err(Status::DeviceNotReady));
    assert_eq!(in_flight(&d), 0);
    // The monitor comes back with its old mode when the adapter starts.
    calls(&d);
    d.adapter_started(2);
    assert_eq!(
        calls(&d),
        [Call::Create {
            adapter: 2,
            id: 1,
            serial: 1,
            connector: 1,
            mode: Mode {
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000
            },
        }]
    );
}

#[test]
fn a_call_stuck_past_d0exit_does_not_block_the_next_start() {
    let mut d = driver();
    d.stop_wait = std::time::Duration::from_millis(100);
    let d = Arc::new(d);
    // The new mode will be refused, after the pause.
    *d.idd().refuse_mode.lock().unwrap() = Some(Mode {
        width: 2000,
        height: 1000,
        refresh_mhz: 60_000,
    });
    let (id, updater, go) = paused_update(&d);
    // D0Exit stops waiting for the stuck call.
    assert!(!within_5_s({
        let d = Arc::clone(&d);
        move || d.adapter_stopped()
    }));
    // The adapter starts while the call still holds the monitor: the start does not
    // wait for it.
    within_5_s({
        let d = Arc::clone(&d);
        move || d.adapter_started(2)
    });
    go.send(()).unwrap();
    // The refused mode is not followed by the old one on the destroyed adapter 1; the
    // call made it on adapter 2 instead, with its old mode, as the start would have.
    assert_eq!(updater.join().unwrap(), Err(Status::DeviceNotReady));
    let c = calls(&d);
    assert!(
        matches!(
            c.as_slice(),
            [
                Call::Depart(1001),
                Call::Create {
                    adapter: 1,
                    mode: Mode { width: 2000, .. },
                    ..
                },
                Call::Create {
                    adapter: 2,
                    mode: Mode { width: 1920, .. },
                    ..
                },
            ]
        ),
        "{c:?}"
    );
    assert_eq!(in_flight(&d), 0);
    // It is current again: a listed size changes in place on adapter 2.
    let update = UpdateModeRequest {
        monitor: id,
        width: 1280,
        height: 720,
        refresh_mhz: 60_000,
    };
    assert_eq!(
        d.update_mode(A, Some(&ME), &update).map(|r| r.outcome),
        Ok(UPDATE_IN_PLACE)
    );
    assert!(matches!(calls(&d).as_slice(), [Call::Update(2001, _)]));
}

#[test]
fn the_refresh_rate_read_back_is_close() {
    // Every size, at refresh rates over the whole allowed range: how far each listed
    // timing's rate is from the one asked for, in thousandths of a percent. The fewer
    // steps the monitor's own pixel clock has (small and slow modes), the further.
    let mut sizes = SIZES.to_vec();
    sizes.push((1234, 778));
    // (from this rate, at most this far): INTERFACE.md, section 5, "UPDATE_MODE".
    let bounds = [(1_000, 3_000), (10_000, 400), (30_000, 150), (50_000, 100)];
    let mut worst = [0; 4];
    for refresh_mhz in (1_000..=500_000)
        .step_by(997)
        .chain([1_000, 10_000, 30_000])
    {
        for &(width, height) in &sizes {
            let mode = Mode {
                width,
                height,
                refresh_mhz,
            };
            let Ok(own) = Timing::for_mode(mode) else {
                continue;
            };
            for t in listed_timings(own) {
                let off = u64::from(refresh_mhz.abs_diff(super::refresh_mhz(&t).unwrap()))
                    * 100_000
                    / u64::from(refresh_mhz);
                for (k, &(from, _)) in bounds.iter().enumerate() {
                    if refresh_mhz >= from {
                        worst[k] = worst[k].max(off);
                    }
                }
            }
        }
    }
    for (&(from, bound), worst) in bounds.iter().zip(worst) {
        assert!(worst <= bound, "from {from} mHz: {worst} over {bound}");
    }
}

// Events, textures and the cursor (#4).

fn names(seed: u16) -> [[u16; TEXTURE_NAME_MAX]; TEXTURE_RING] {
    let mut n = [[0; TEXTURE_NAME_MAX]; TEXTURE_RING];
    for (i, name) in n.iter_mut().enumerate() {
        name[0] = seed + i as u16;
    }
    n
}

fn textures(generation: u32) -> Textures {
    Textures {
        generation,
        format: 87,
        adapter_luid: LUID,
        names: names(generation as u16),
    }
}

fn frame(generation: u32, number: u64) -> Frame {
    Frame {
        generation,
        slot: (number % 3) as u32,
        number,
        qpc: number * 10,
    }
}

fn woken(d: &Driver<Fake>) -> Vec<HandleId> {
    std::mem::take(&mut *d.idd().woken.lock().unwrap())
}

fn next(d: &Driver<Fake>, h: HandleId) -> Option<Event> {
    match d.take_event(h) {
        Taken::Event(e) => Some(e),
        _ => None,
    }
}

/// Every event `h` has now, through calls that find one at once.
fn drain(d: &Driver<Fake>, h: HandleId) -> Vec<Event> {
    let mut out = Vec::new();
    while let Ok(Some(e)) = d.wait_event(h) {
        out.push(e);
    }
    // The last call waits: take it back.
    d.wait_cancelled(h);
    out
}

#[test]
fn wait_event_waits_and_counts() {
    let d = driver();
    assert_eq!(d.wait_event(HandleId(0xC)), Err(Status::InvalidDeviceState));
    for _ in 0..WAIT_EVENT_MAX_PENDING {
        assert_eq!(d.wait_event(A), Ok(None));
    }
    assert_eq!(d.wait_event(A), Err(Status::QuotaExceeded));
    // Each handle counts its own.
    assert_eq!(d.wait_event(B), Ok(None));
    d.wait_cancelled(A);
    assert_eq!(d.wait_event(A), Ok(None));
    assert_eq!(d.take_event(A), Taken::Nothing);
    d.cleanup(A);
    assert_eq!(d.take_event(A), Taken::Closed);
}

#[test]
fn textures_then_frames() {
    let d = driver();
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    assert_eq!(
        d.textures_begin(id),
        Begin::Make {
            generation: 1,
            user: ME.user
        }
    );
    // A call waits; the event wakes it.
    assert_eq!(d.wait_event(A), Ok(None));
    d.post_textures(id, textures(1));
    assert_eq!(woken(&d), [A]);
    assert!(matches!(
        next(&d, A),
        Some(Event::Textures { monitor, generation: 1, format: 87, .. }) if monitor == id
    ));
    // No call waits now: an event is kept, and no wake.
    d.post_frame(id, frame(1, 1));
    assert!(woken(&d).is_empty());
    assert_eq!(
        d.wait_event(A),
        Ok(Some(Event::Frame {
            monitor: id,
            generation: 1,
            slot: 1,
            number: 1,
            qpc: 10
        }))
    );
    // A frame of an older set is dropped.
    assert_eq!(
        d.textures_begin(id),
        Begin::Make {
            generation: 2,
            user: ME.user
        }
    );
    d.post_frame(id, frame(1, 2));
    d.post_textures(id, textures(1));
    assert!(drain(&d, A).is_empty());
    // A gone monitor gets no generation.
    assert_eq!(d.textures_begin(999), Begin::Gone);
}

#[test]
fn events_merge_and_take_turns() {
    let d = driver();
    let m1 = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    let m2 = d.add(A, Some(&ME), &add(2)).unwrap().monitor;
    for m in [m1, m2] {
        d.textures_begin(m);
        d.post_textures(m, textures(1));
    }
    for n in 1..=5 {
        d.post_frame(m1, frame(1, n));
        d.post_frame(m2, frame(1, n));
        d.post_cursor(m1, n as i32, 0, true, None);
    }
    let got = drain(&d, A);
    let kinds: Vec<_> = got.iter().map(|e| (e.kind(), e.monitor())).collect();
    use prostir_driver_interface::display::{EVENT_CURSOR, EVENT_FRAME, EVENT_TEXTURES};
    assert_eq!(
        kinds,
        [
            (EVENT_TEXTURES, m1),
            (EVENT_TEXTURES, m2),
            (EVENT_CURSOR, m1),
            // The next turn is the monitor after the last one served.
            (EVENT_FRAME, m2),
            (EVENT_FRAME, m1),
        ]
    );
    // Only the newest frame and cursor.
    assert!(matches!(got[2], Event::Cursor { x: 5, .. }));
    assert!(matches!(got[3], Event::Frame { number: 5, .. }));
    assert!(matches!(got[4], Event::Frame { number: 5, .. }));
    // A new set drops the undelivered frame.
    d.post_frame(m1, frame(1, 6));
    d.textures_begin(m1);
    d.post_textures(m1, textures(2));
    d.post_textures(m1, textures(2));
    let got = drain(&d, A);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(matches!(got[0], Event::Textures { generation: 2, .. }));
}

#[test]
fn events_of_a_monitor_wait_for_its_add() {
    let d = driver();
    // Windows gives the monitor a swap chain while ADD makes it.
    *lock(&d.between_add) = Some(|d, id| {
        assert_eq!(
            d.textures_begin(id),
            Begin::Make {
                generation: 1,
                user: ME.user
            }
        );
        d.post_textures(id, textures(1));
    });
    assert_eq!(d.wait_event(A), Ok(None));
    // `between_add` runs before the second lock; the post above is held until ADD
    // answers.
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    *lock(&d.between_add) = None;
    assert_eq!(woken(&d), [A]);
    assert!(matches!(next(&d, A), Some(Event::Textures { monitor, .. }) if monitor == id));
}

#[test]
fn remove_drops_undelivered_events() {
    let d = driver();
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    d.textures_begin(id);
    d.post_textures(id, textures(1));
    d.remove(A, &RemoveRequest { monitor: id }).unwrap();
    assert!(drain(&d, A).is_empty());
    // Events after the removal find no monitor.
    d.post_frame(id, frame(1, 1));
    assert!(drain(&d, A).is_empty());
}

#[test]
fn a_restart_sends_arrived_or_gone() {
    let d = driver();
    let a = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    let b = d.add(B, Some(&ME), &add(2)).unwrap().monitor;
    d.textures_begin(a);
    d.post_textures(a, textures(1));
    assert!(d.adapter_stopped());
    assert_eq!(d.wait_event(B), Ok(None));
    d.adapter_started(2);
    assert!(matches!(next(&d, B), Some(Event::Arrived { monitor, .. }) if monitor == b));
    let got = drain(&d, A);
    assert!(
        matches!(got.as_slice(), [
            Event::Arrived { monitor, adapter_luid: LUID, target_id },
            Event::Textures { generation: 1, .. },
        ] if *monitor == a && *target_id == 0x100 + a),
        "{got:?}"
    );
    // Now a restart in which both fail.
    assert!(d.adapter_stopped());
    *d.idd().refuse.lock().unwrap() = true;
    d.adapter_started(3);
    assert!(woken(&d).contains(&B));
    assert_eq!(
        next(&d, B),
        Some(Event::Gone {
            monitor: b,
            reason: GONE_FAILED
        })
    );
    // Nothing comes after `Gone`.
    d.post_frame(b, frame(1, 1));
    assert!(drain(&d, B).is_empty());
    let got = drain(&d, A);
    assert_eq!(
        got,
        [Event::Gone {
            monitor: a,
            reason: GONE_FAILED
        }]
    );
}

#[test]
fn an_update_that_fails_twice_sends_gone() {
    let d = driver();
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    *d.idd().refuse.lock().unwrap() = true;
    let update = UpdateModeRequest {
        monitor: id,
        width: 2000,
        height: 1000,
        refresh_mhz: 60_000,
    };
    assert_eq!(
        d.update_mode(A, Some(&ME), &update),
        Err(Status::Unsuccessful)
    );
    assert_eq!(
        drain(&d, A),
        [Event::Gone {
            monitor: id,
            reason: GONE_FAILED
        }]
    );
}

#[test]
fn the_session_gate_stops_events_and_removes_monitors() {
    let d = driver();
    let a = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    let b = d.add(B, Some(&ME), &add(2)).unwrap().monitor;
    d.textures_begin(a);
    calls(&d);
    // Another user's session is on the console now.
    *d.idd().console.lock().unwrap() = Some(2);
    d.post_textures(a, textures(1));
    d.post_cursor(a, 1, 1, true, None);
    assert_eq!(*d.idd().left.lock().unwrap(), 2);
    assert!(drain(&d, A).is_empty());
    assert_eq!(d.wait_event(A), Ok(None));
    d.sweep_sessions();
    let mut departed = calls(&d);
    departed.sort_by_key(|c| format!("{c:?}"));
    assert_eq!(departed, [Call::Depart(1000 + a), Call::Depart(1000 + b)]);
    assert_eq!(woken(&d), [A]);
    assert_eq!(
        next(&d, A),
        Some(Event::Gone {
            monitor: a,
            reason: GONE_SESSION
        })
    );
    assert_eq!(
        drain(&d, B),
        [Event::Gone {
            monitor: b,
            reason: GONE_SESSION
        }]
    );
    // Its session back on the console, the handle adds again.
    *d.idd().console.lock().unwrap() = Some(1);
    assert!(d.add(A, Some(&ME), &add(1)).is_ok());
    // A sweep with the session on the console removes nothing.
    calls(&d);
    d.sweep_sessions();
    assert!(calls(&d).is_empty());
}

/// Fills `h`'s event space with undelivered `Gone` events: 16 monitors fail at each
/// of two adapter restarts, and the program reads nothing.
fn fill_with_gones(d: &Driver<Fake>, h: HandleId) {
    let mut gone = 0;
    for round in 0..2u32 {
        for serial in 0..16 {
            d.add(h, Some(&ME), &add(round * 100 + serial)).unwrap();
        }
        assert!(d.adapter_stopped());
        *d.idd().refuse.lock().unwrap() = true;
        d.adapter_started(round + 2);
        *d.idd().refuse.lock().unwrap() = false;
        gone += 16;
        assert_eq!(count(d), 0);
    }
    assert_eq!(gone, EVENT_PLACES);
}

#[test]
fn undelivered_gones_fill_the_event_space() {
    let d = driver();
    fill_with_gones(&d, A);
    // Its own status from minor 1, not the monitor count's.
    assert_eq!(d.add(A, Some(&ME), &add(500)), Err(Status::Retry));
    // Another handle is not held up.
    assert!(d.add(B, Some(&ME), &add(500)).is_ok());
    // One `Gone` read frees one place.
    assert!(matches!(d.wait_event(A), Ok(Some(Event::Gone { .. }))));
    assert!(d.add(A, Some(&ME), &add(501)).is_ok());
}

#[test]
fn a_handle_of_minor_0_gets_the_1_0_answer_for_a_full_event_space() {
    let d = Driver::new(Fake::default(), 0);
    *d.idd().console.lock().unwrap() = Some(1);
    d.adapter_started(1);
    let v10 = VersionRequest {
        interface_major: INTERFACE_MAJOR,
        interface_minor: 0,
    };
    d.version(A, true, &v10, Some(ME)).unwrap();
    fill_with_gones(&d, A);
    assert_eq!(d.add(A, Some(&ME), &add(500)), Err(Status::QuotaExceeded));
}

fn shape(width: u32, height: u32, fill: u8) -> (Vec<u8>, NewShape<'static>) {
    let pixels = vec![fill; (width * height * 4) as usize];
    let leaked: &'static [u8] = Box::leak(pixels.clone().into_boxed_slice());
    (
        pixels,
        NewShape {
            kind: prostir_driver_interface::display::CURSOR_ALPHA,
            width,
            height,
            pitch: width * 4,
            x_hot: 1,
            y_hot: 2,
            pixels: leaked,
        },
    )
}

#[test]
fn cursor_shapes() {
    let d = driver();
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    let (pixels, new) = shape(32, 32, 7);
    d.post_cursor(id, -3, 4, true, Some(&new));
    assert_eq!(
        drain(&d, A),
        [Event::Cursor {
            monitor: id,
            x: -3,
            y: 4,
            visible: true,
            shape_id: 1
        }]
    );
    let mut out = vec![0u8; CURSOR_SHAPE_BUFFER];
    let request = CursorShapeRequest { monitor: id, id: 1 };
    let n = d.cursor_shape(A, &request, &mut out).unwrap();
    assert_eq!(n, 32 + pixels.len());
    let (reply, _) =
        prostir_driver_interface::display::CursorShapeReply::decode(&out[..32]).unwrap();
    assert_eq!(
        (
            reply.id,
            reply.width,
            reply.height,
            reply.pitch,
            reply.x_hot,
            reply.y_hot
        ),
        (1, 32, 32, 128, 1, 2)
    );
    assert_eq!(&out[32..n], pixels.as_slice());
    // A move keeps the shape id.
    d.post_cursor(id, 0, 0, false, None);
    assert!(matches!(
        drain(&d, A).as_slice(),
        [Event::Cursor {
            shape_id: 1,
            visible: false,
            ..
        }]
    ));
    // Refusals.
    assert_eq!(
        d.cursor_shape(A, &request, &mut out[..CURSOR_SHAPE_BUFFER - 1]),
        Err(Status::BufferTooSmall)
    );
    assert_eq!(
        d.cursor_shape(A, &CursorShapeRequest { monitor: id, id: 2 }, &mut out),
        Err(Status::NotFound)
    );
    assert_eq!(d.cursor_shape(B, &request, &mut out), Err(Status::NotFound));
    assert_eq!(
        d.cursor_shape(HandleId(0xC), &request, &mut out),
        Err(Status::InvalidDeviceState)
    );
    // An output buffer longer than any reply needs is refused.
    let mut long = vec![0u8; CURSOR_SHAPE_OUTPUT_MAX + 1];
    assert_eq!(
        d.cursor_shape(A, &request, &mut long),
        Err(Status::InvalidParameter)
    );
    assert!(
        d.cursor_shape(A, &request, &mut long[..CURSOR_SHAPE_OUTPUT_MAX])
            .is_ok()
    );
    // A shape larger than 256 by 256 is not kept, and the old one is not drawn: the
    // cursor is hidden, with no shape, until a shape that fits comes.
    let (_, big) = shape(257, 4, 1);
    d.post_cursor(id, 0, 0, true, Some(&big));
    assert!(matches!(
        drain(&d, A).as_slice(),
        [Event::Cursor {
            shape_id: 0,
            visible: false,
            ..
        }]
    ));
    assert_eq!(d.cursor_shape(A, &request, &mut out), Err(Status::NotFound));
    d.post_cursor(id, 5, 5, true, None);
    assert!(matches!(
        drain(&d, A).as_slice(),
        [Event::Cursor {
            shape_id: 0,
            visible: false,
            ..
        }]
    ));
    // A new shape gets a new id; the old one is no longer found.
    let (_, other) = shape(256, 256, 9);
    d.post_cursor(id, 0, 0, true, Some(&other));
    assert!(matches!(
        drain(&d, A).as_slice(),
        [Event::Cursor { shape_id: 2, .. }]
    ));
    assert_eq!(d.cursor_shape(A, &request, &mut out), Err(Status::NotFound));
    let n = d
        .cursor_shape(A, &CursorShapeRequest { monitor: id, id: 2 }, &mut out)
        .unwrap();
    assert_eq!(n, CURSOR_SHAPE_BUFFER);
}

#[test]
fn shape_sizes_are_checked() {
    let mut s = Shape::default();
    let (_, ok) = shape(4, 4, 1);
    for bad in [
        NewShape { width: 0, ..ok },
        NewShape { height: 0, ..ok },
        NewShape { pitch: 15, ..ok },
        NewShape { pitch: 32, ..ok },
        NewShape {
            pitch: u32::MAX,
            ..ok
        },
    ] {
        assert_eq!(s.set(&bad), 0, "{bad:?}");
    }
    assert_eq!(s.set(&ok), 1);
    assert_eq!(s.id(), 1);
    // A refused shape drops the current one; ids are not reused.
    assert_eq!(s.set(&NewShape { width: 0, ..ok }), 0);
    assert_eq!(s.id(), 0);
    let mut out = vec![0u8; CURSOR_SHAPE_BUFFER];
    assert_eq!(s.write(1, &mut out), Err(Status::NotFound));
    assert_eq!(s.set(&ok), 2);
}

#[test]
fn the_ring_takes_free_textures_first_then_the_oldest() {
    let mut ring = Ring::default();
    let keys = |r: &Ring| {
        r.tries()
            .iter()
            .map(|t| (t.slot, t.key))
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(&ring), [(0, 0), (1, 0), (2, 0)]);
    ring.wrote(0, 1);
    ring.wrote(1, 2);
    ring.wrote(2, 3);
    assert_eq!(
        keys(&ring),
        [(0, 0), (1, 0), (2, 0), (0, 1), (1, 2), (2, 3)]
    );
    ring.wrote(0, 4);
    assert_eq!(
        keys(&ring),
        [(0, 0), (1, 0), (2, 0), (1, 2), (2, 3), (0, 4)]
    );
    // Out of range is ignored.
    ring.wrote(3, 9);
    assert_eq!(keys(&ring).len(), 6);
}

#[test]
fn no_frame_is_written_after_the_session_gate_closes() {
    let d = driver();
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    assert!(d.may_copy(id));
    assert_eq!(
        d.textures_begin(id),
        Begin::Make {
            generation: 1,
            user: ME.user
        }
    );
    // Another session is on the console: the frame thread writes no frame and makes
    // no textures, even before the sweep removes the monitor.
    *d.idd().console.lock().unwrap() = Some(2);
    assert!(!d.may_copy(id));
    assert_eq!(d.textures_begin(id), Begin::GateClosed);
    assert_eq!(*d.idd().left.lock().unwrap(), 2);
    // No console session at all: the same.
    *d.idd().console.lock().unwrap() = None;
    assert!(!d.may_copy(id));
    d.sweep_sessions();
    // The monitor is gone: nothing to write, and no new sweep asked for.
    *d.idd().console.lock().unwrap() = Some(1);
    assert!(!d.may_copy(id));
    assert_eq!(*d.idd().left.lock().unwrap(), 3);
    assert!(!d.may_copy(999));
}

/// What runs while a call is outside the fake queue.
type Between<'a> = Option<Box<dyn FnOnce(&Queue<'a>) + 'a>>;

/// A fake queue of waiting calls, for one handle. `between` runs while a call is
/// outside the queue on its way back, as another thread would.
#[derive(Default)]
struct Queue<'a> {
    calls: std::cell::RefCell<Vec<u32>>,
    finished: std::cell::RefCell<Vec<(u32, Option<Event>)>>,
    between: std::cell::RefCell<Between<'a>>,
    refuse: std::cell::Cell<bool>,
}

impl Waiting for Queue<'_> {
    type Call = u32;

    fn retrieve(&self, _: HandleId) -> Option<u32> {
        self.calls.borrow_mut().pop()
    }

    fn requeue(&self, call: u32) -> Result<(), u32> {
        let between = self.between.borrow_mut().take();
        if let Some(between) = between {
            between(self);
        }
        if self.refuse.get() {
            return Err(call);
        }
        self.calls.borrow_mut().push(call);
        Ok(())
    }

    fn finish(&self, call: u32, event: Option<&Event>) {
        self.finished.borrow_mut().push((call, event.copied()));
    }
}

#[test]
fn an_event_posted_while_a_call_is_out_of_the_queue_is_delivered() {
    let d = driver();
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    drain(&d, A);
    assert_eq!(d.wait_event(A), Ok(None));
    let q = Queue::default();
    q.calls.borrow_mut().push(1);
    // While the call is out, an event comes and its wake finds no call.
    *q.between.borrow_mut() = Some(Box::new(|q: &Queue<'_>| {
        d.post_cursor(id, 1, 2, true, None);
        d.deliver(q, A);
        assert!(q.finished.borrow().is_empty());
    }));
    d.deliver(&q, A);
    assert_eq!(
        *q.finished.borrow(),
        [(
            1,
            Some(Event::Cursor {
                monitor: id,
                x: 1,
                y: 2,
                visible: false,
                shape_id: 0
            })
        )]
    );
    assert!(q.calls.borrow().is_empty());
    // With no event, the call goes back and waits.
    assert_eq!(d.wait_event(A), Ok(None));
    q.calls.borrow_mut().push(2);
    d.deliver(&q, A);
    assert_eq!(*q.calls.borrow(), [2]);
    assert_eq!(q.finished.borrow().len(), 1);
}

#[test]
fn a_handle_closed_while_a_call_is_out_of_the_queue_cancels_it() {
    let d = driver();
    d.add(A, Some(&ME), &add(1)).unwrap();
    drain(&d, A);
    assert_eq!(d.wait_event(A), Ok(None));
    let q = Queue::default();
    q.calls.borrow_mut().push(1);
    // The handle's cleanup runs while the call is out: it cancels no call.
    *q.between.borrow_mut() = Some(Box::new(|_: &Queue<'_>| d.cleanup(A)));
    d.deliver(&q, A);
    assert_eq!(*q.finished.borrow(), [(1, None)]);
    assert!(q.calls.borrow().is_empty());
}

#[test]
fn a_call_the_queue_does_not_take_back_is_cancelled() {
    let d = driver();
    d.add(A, Some(&ME), &add(1)).unwrap();
    drain(&d, A);
    assert_eq!(d.wait_event(A), Ok(None));
    let q = Queue::default();
    q.calls.borrow_mut().push(1);
    q.refuse.set(true);
    d.deliver(&q, A);
    assert_eq!(*q.finished.borrow(), [(1, None)]);
    // It no longer counts as pending.
    for _ in 0..WAIT_EVENT_MAX_PENDING {
        assert_eq!(d.wait_event(A), Ok(None));
    }
    assert_eq!(d.wait_event(A), Err(Status::QuotaExceeded));
}

/// Fake textures for `write_frame`, keyed mutexes that hold their last key; `busy`
/// ones the program holds, `held` ones the frame thread. `during_copy` runs while a
/// frame is copied. Like a real keyed mutex, it is wrong to acquire a texture already
/// held, and to copy into, wipe or release one that is not.
#[derive(Default)]
struct FakeSlots<'a> {
    keys: [u64; TEXTURE_RING],
    busy: [bool; TEXTURE_RING],
    held: [bool; TEXTURE_RING],
    /// Which textures have a frame's pixels in them.
    frame: [bool; TEXTURE_RING],
    lost: bool,
    refuse_release: bool,
    acquired: Vec<(usize, u64)>,
    copied: Vec<usize>,
    wiped: Vec<usize>,
    released: Vec<(usize, u64)>,
    during_copy: Option<Box<dyn FnMut() + 'a>>,
}

impl Slots for FakeSlots<'_> {
    fn acquire(&mut self, slot: usize, key: u64) -> Acquired {
        assert!(!self.held[slot], "texture {slot} acquired twice");
        self.acquired.push((slot, key));
        if self.lost {
            Acquired::Lost
        } else if self.busy[slot] || self.keys[slot] != key {
            Acquired::Busy
        } else {
            self.held[slot] = true;
            Acquired::Taken
        }
    }

    fn copy(&mut self, slot: usize) {
        assert!(self.held[slot], "texture {slot} written while not held");
        self.copied.push(slot);
        self.frame[slot] = true;
        if let Some(f) = self.during_copy.as_mut() {
            f();
        }
    }

    fn wipe(&mut self, slot: usize) {
        assert!(self.held[slot], "texture {slot} wiped while not held");
        self.wiped.push(slot);
        self.frame[slot] = false;
    }

    fn release(&mut self, slot: usize, key: u64) -> bool {
        assert!(self.held[slot], "texture {slot} released while not held");
        self.released.push((slot, key));
        if self.refuse_release {
            return false;
        }
        self.held[slot] = false;
        self.keys[slot] = key;
        true
    }
}

#[test]
fn frames_go_round_the_ring_with_counting_keys() {
    let d = driver();
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    let (mut ring, mut number) = (Ring::default(), 0);
    let mut slots = FakeSlots::default();
    let written: Vec<_> = (0..3)
        .map(|_| d.write_frame(id, &mut ring, &mut number, &mut slots))
        .collect();
    assert_eq!(
        written,
        [
            Written::Into { slot: 0, number: 1 },
            Written::Into { slot: 1, number: 2 },
            Written::Into { slot: 2, number: 3 },
        ]
    );
    assert_eq!(slots.released, [(0, 1), (1, 2), (2, 3)]);
    assert_eq!(slots.held, [false; TEXTURE_RING]);
    assert!(slots.wiped.is_empty());
    // The program holds every texture: the frame is dropped, nothing is copied.
    slots.busy = [true; TEXTURE_RING];
    assert_eq!(
        d.write_frame(id, &mut ring, &mut number, &mut slots),
        Written::Dropped
    );
    assert_eq!(slots.copied.len(), 3);
    assert_eq!(number, 3);
    // A lost device, and a release that fails, end the set.
    slots.busy = [false; TEXTURE_RING];
    slots.refuse_release = true;
    assert_eq!(
        d.write_frame(id, &mut ring, &mut number, &mut slots),
        Written::Lost
    );
    // The release that failed left its texture held; the next set has its own.
    let mut slots = FakeSlots {
        lost: true,
        ..FakeSlots::default()
    };
    assert_eq!(
        d.write_frame(id, &mut ring, &mut number, &mut slots),
        Written::Lost
    );
}

#[test]
fn a_frame_copied_while_the_gate_closes_is_never_released() {
    let d = driver();
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    let (mut ring, mut number) = (Ring::default(), 0);
    let mut slots = FakeSlots {
        during_copy: Some(Box::new(|| *d.idd().console.lock().unwrap() = Some(2))),
        ..FakeSlots::default()
    };
    assert_eq!(
        d.write_frame(id, &mut ring, &mut number, &mut slots),
        Written::GateClosed
    );
    // Copied, but not released: no key a program could acquire it with. A reader that
    // does not ask the keyed mutex finds no frame either: it is overwritten, once.
    assert_eq!(slots.copied, [0]);
    assert!(slots.released.is_empty());
    assert_eq!(slots.held, [true, false, false]);
    assert_eq!(slots.wiped, [0]);
    assert_eq!(slots.frame, [false; TEXTURE_RING]);
    assert_eq!(number, 0);
    assert_eq!(ring.tries()[0], Try { slot: 0, key: 0 });
    assert_eq!(ring.tries().len(), TEXTURE_RING);
    // With the gate closed, no texture is even taken.
    slots.during_copy = None;
    slots.acquired.clear();
    assert_eq!(
        d.write_frame(id, &mut ring, &mut number, &mut slots),
        Written::GateClosed
    );
    assert!(slots.acquired.is_empty());
    assert_eq!(slots.wiped, [0]);
}

/// A set for `Current`: fake textures, their ring, and a log of what became of it.
struct FakeSet<'a> {
    generation: u32,
    ring: Ring,
    number: u64,
    slots: FakeSlots<'a>,
    log: &'a RefCell<Vec<String>>,
}

impl Drop for FakeSet<'_> {
    fn drop(&mut self) {
        let frames = self.slots.frame.iter().filter(|&&f| f).count();
        let held = self.slots.held.iter().filter(|&&h| h).count();
        self.log.borrow_mut().push(format!(
            "drop {}: {held} held, {frames} with a frame",
            self.generation
        ));
    }
}

/// One frame through `Current`; the console leaves during the copy if `leaves`.
fn one_frame<'a>(
    d: &'a Driver<Fake>,
    current: &mut Current<FakeSet<'a>>,
    log: &'a RefCell<Vec<String>>,
    id: u32,
    size: (u32, u32),
    leaves: bool,
) -> Written {
    current.frame(
        d,
        id,
        size,
        |generation, user| {
            assert_eq!(*user, ME.user);
            log.borrow_mut().push(format!("make {generation}"));
            Some(FakeSet {
                generation,
                ring: Ring::default(),
                number: 0,
                slots: FakeSlots::default(),
                log,
            })
        },
        |set| {
            if leaves {
                set.slots.during_copy =
                    Some(Box::new(|| *d.idd().console.lock().unwrap() = Some(2)));
            }
            d.write_frame(id, &mut set.ring, &mut set.number, &mut set.slots)
        },
    )
}

#[test]
fn a_gate_that_closes_twice_drops_each_set_wiped_and_a_new_one_is_made() {
    let d = driver();
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    let log = RefCell::default();
    let mut current = Current::default();
    let size = (1280, 720);
    let console = |session| *d.idd().console.lock().unwrap() = Some(session);
    for generation in [1, 2] {
        assert_eq!(
            one_frame(&d, &mut current, &log, id, size, false),
            Written::Into { slot: 0, number: 1 }
        );
        assert_eq!(current.set().map(|s| s.generation), Some(generation));
        // The console leaves while the second frame is copied: the set goes, its copied
        // texture still held and with no pixel of that frame; the first frame stays.
        assert_eq!(
            one_frame(&d, &mut current, &log, id, size, true),
            Written::GateClosed
        );
        assert!(current.set().is_none());
        // While the gate is closed no set is made, and that is no failure.
        assert_eq!(
            one_frame(&d, &mut current, &log, id, size, false),
            Written::Dropped
        );
        assert!(current.set().is_none());
        console(1);
    }
    assert_eq!(
        *log.borrow(),
        [
            "make 1",
            "drop 1: 1 held, 1 with a frame",
            "make 2",
            "drop 2: 1 held, 1 with a frame",
        ]
    );
}

#[test]
fn a_gate_closed_before_the_copy_drops_the_set_with_nothing_held() {
    let d = driver();
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    let log = RefCell::default();
    let mut current = Current::default();
    one_frame(&d, &mut current, &log, id, (1280, 720), false);
    *d.idd().console.lock().unwrap() = Some(2);
    assert_eq!(
        one_frame(&d, &mut current, &log, id, (1280, 720), false),
        Written::GateClosed
    );
    assert_eq!(*log.borrow(), ["make 1", "drop 1: 0 held, 1 with a frame"]);
}

#[test]
fn a_frame_of_another_size_drops_the_old_set_before_the_new_one_is_made() {
    let d = driver();
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    let log = RefCell::default();
    let mut current = Current::default();
    one_frame(&d, &mut current, &log, id, (1280, 720), false);
    one_frame(&d, &mut current, &log, id, (1280, 720), false);
    one_frame(&d, &mut current, &log, id, (720, 1280), false);
    assert_eq!(
        *log.borrow(),
        ["make 1", "drop 1: 0 held, 2 with a frame", "make 2"]
    );
}

#[test]
fn textures_that_cannot_be_made_are_not_tried_again() {
    let d = driver();
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    let mut current = Current::<()>::default();
    let mut tries = 0;
    for size in [(1280, 720), (1280, 720), (1920, 1080)] {
        let written = current.frame(
            &d,
            id,
            size,
            |_, _| {
                tries += 1;
                None
            },
            |()| panic!("no set to write into"),
        );
        assert_eq!(written, Written::Dropped);
    }
    assert_eq!(tries, 1);
}

#[test]
fn a_closed_gate_is_not_a_failure_to_make_textures() {
    let d = driver();
    let id = d.add(A, Some(&ME), &add(1)).unwrap().monitor;
    // A moment with no console session: no textures now, but the monitor is live.
    *d.idd().console.lock().unwrap() = None;
    assert_eq!(d.textures_begin(id), Begin::GateClosed);
    *d.idd().console.lock().unwrap() = Some(1);
    assert_eq!(
        d.textures_begin(id),
        Begin::Make {
            generation: 1,
            user: ME.user
        }
    );
    // A departing monitor is another answer.
    d.remove(A, &RemoveRequest { monitor: id }).unwrap();
    assert_eq!(d.textures_begin(id), Begin::Gone);
}
