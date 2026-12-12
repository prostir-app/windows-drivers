use core::fmt::Debug;
use core::mem::{align_of, offset_of, size_of};

use super::*;
use crate::Error;

/// The `#[repr(C)]` definitions of INTERFACE.md, section 3, copied as they are, so that
/// the sizes and offsets below are checked against the document.
#[allow(dead_code, reason = "only their layout is used")]
mod doc {
    #[repr(C)]
    pub struct Luid {
        pub low: u32,
        pub high: i32,
    }

    #[repr(C)]
    pub struct VersionRequest {
        pub size: u32,
        pub interface_major: u16,
        pub interface_minor: u16,
    }

    #[repr(C)]
    pub struct VersionReply {
        pub size: u32,
        pub interface_major: u16,
        pub interface_minor: u16,
        pub driver_version: [u16; 3],
        pub reserved: u16,
        pub iddcx_version: u32,
        pub max_monitors: u32,
        pub features: u64,
    }

    #[repr(C)]
    pub struct AddRequest {
        pub size: u32,
        pub serial: u32,
        pub width: u32,
        pub height: u32,
        pub refresh_mhz: u32,
        pub flags: u32,
        pub name: [u8; 16],
    }

    #[repr(C)]
    pub struct AddReply {
        pub size: u32,
        pub monitor: u32,
        pub adapter_luid: Luid,
        pub target_id: u32,
    }

    #[repr(C)]
    pub struct UpdateModeReply {
        pub size: u32,
        pub outcome: u32,
        pub adapter_luid: Luid,
        pub target_id: u32,
    }

    #[repr(C)]
    pub struct UpdateModeRequest {
        pub size: u32,
        pub monitor: u32,
        pub width: u32,
        pub height: u32,
        pub refresh_mhz: u32,
    }

    #[repr(C)]
    pub struct RemoveRequest {
        pub size: u32,
        pub monitor: u32,
    }

    #[repr(C)]
    pub struct SetRenderAdapterRequest {
        pub size: u32,
        pub luid: Luid,
    }

    #[repr(C)]
    pub struct CursorShapeRequest {
        pub size: u32,
        pub monitor: u32,
        pub id: u32,
    }

    #[repr(C)]
    pub struct CursorShapeReply {
        pub size: u32,
        pub id: u32,
        pub kind: u32,
        pub width: u32,
        pub height: u32,
        pub pitch: u32,
        pub x_hot: u32,
        pub y_hot: u32,
    }

    #[repr(C)]
    pub struct Event {
        pub size: u32,
        pub kind: u32,
        pub monitor: u32,
        pub reserved: u32,
        pub body: [u8; 400],
    }
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn encoded<M: Message>(m: &M) -> [u8; 512] {
    let mut buf = [0xAA; 512];
    let n = m.encode(&mut buf).unwrap();
    assert_eq!(n, M::SIZE);
    buf
}

/// The sizes of INTERFACE.md, section 3: the 1.0 size, the size of the `repr(C)`
/// definition, and what the crate writes, all the same.
fn sizes<M: Message, D>(documented: usize) {
    assert_eq!(M::MIN_SIZE, documented);
    assert_eq!(M::SIZE, documented, "1.0 is the only version");
    assert_eq!(size_of::<D>(), documented, "hidden padding in the document");
}

#[test]
fn every_message_has_the_documented_size() {
    assert_eq!((size_of::<doc::Luid>(), align_of::<doc::Luid>()), (8, 4));
    sizes::<VersionRequest, doc::VersionRequest>(8);
    sizes::<VersionReply, doc::VersionReply>(32);
    sizes::<AddRequest, doc::AddRequest>(40);
    sizes::<AddReply, doc::AddReply>(20);
    sizes::<UpdateModeRequest, doc::UpdateModeRequest>(20);
    sizes::<UpdateModeReply, doc::UpdateModeReply>(20);
    sizes::<RemoveRequest, doc::RemoveRequest>(8);
    sizes::<SetRenderAdapterRequest, doc::SetRenderAdapterRequest>(12);
    sizes::<CursorShapeRequest, doc::CursorShapeRequest>(12);
    sizes::<CursorShapeReply, doc::CursorShapeReply>(32);
    sizes::<Event, doc::Event>(416);
    assert_eq!(offset_of!(doc::Event, body), EVENT_HEADER);
    assert_eq!(EVENT_HEADER, 16);
    assert_eq!(CURSOR_SHAPE_BUFFER, 262_176);
}

#[test]
fn fields_sit_at_the_documented_offsets() {
    let b = encoded(&VersionRequest {
        interface_major: 0x0102,
        interface_minor: 0x0304,
    });
    assert_eq!(le32(&b, 0), 8);
    assert_eq!(
        &b[offset_of!(doc::VersionRequest, interface_major)..][..4],
        &[2, 1, 4, 3]
    );

    let b = encoded(&VersionReply {
        interface_major: 1,
        interface_minor: 2,
        driver_version: [3, 4, 5],
        iddcx_version: 6,
        max_monitors: 7,
        features: 8,
    });
    assert_eq!(
        &b[offset_of!(doc::VersionReply, driver_version)..][..8],
        &[3, 0, 4, 0, 5, 0, 0, 0]
    );
    assert_eq!(le32(&b, offset_of!(doc::VersionReply, iddcx_version)), 6);
    assert_eq!(le32(&b, offset_of!(doc::VersionReply, max_monitors)), 7);
    assert_eq!(le64(&b, offset_of!(doc::VersionReply, features)), 8);

    let b = encoded(&AddRequest {
        serial: 1,
        width: 2,
        height: 3,
        refresh_mhz: 4,
        flags: 5,
        name: MonitorName::new("Name").unwrap(),
    });
    assert_eq!(le32(&b, offset_of!(doc::AddRequest, serial)), 1);
    assert_eq!(le32(&b, offset_of!(doc::AddRequest, refresh_mhz)), 4);
    assert_eq!(le32(&b, offset_of!(doc::AddRequest, flags)), 5);
    assert_eq!(
        &b[offset_of!(doc::AddRequest, name)..][..16],
        b"Name\0\0\0\0\0\0\0\0\0\0\0\0"
    );

    let b = encoded(&AddReply {
        monitor: 1,
        adapter_luid: Luid { low: 2, high: -3 },
        target_id: 4,
    });
    assert_eq!(le32(&b, offset_of!(doc::AddReply, adapter_luid)), 2);
    assert_eq!(
        le32(&b, offset_of!(doc::AddReply, adapter_luid) + 4),
        (-3i32) as u32
    );
    assert_eq!(le32(&b, offset_of!(doc::AddReply, target_id)), 4);

    let b = encoded(&UpdateModeReply {
        outcome: UPDATE_MADE_AGAIN,
        adapter_luid: Luid { low: 5, high: 6 },
        target_id: 7,
    });
    assert_eq!(le32(&b, offset_of!(doc::UpdateModeReply, outcome)), 2);
    assert_eq!(le32(&b, offset_of!(doc::UpdateModeReply, adapter_luid)), 5);
    assert_eq!(le32(&b, offset_of!(doc::UpdateModeReply, target_id)), 7);

    let b = encoded(&UpdateModeRequest {
        monitor: 1,
        width: 2,
        height: 3,
        refresh_mhz: 4,
    });
    assert_eq!(le32(&b, offset_of!(doc::UpdateModeRequest, refresh_mhz)), 4);

    let b = encoded(&SetRenderAdapterRequest {
        luid: Luid { low: 9, high: 10 },
    });
    assert_eq!(
        le32(&b, offset_of!(doc::SetRenderAdapterRequest, luid) + 4),
        10
    );

    let b = encoded(&CursorShapeRequest { monitor: 1, id: 2 });
    assert_eq!(le32(&b, offset_of!(doc::CursorShapeRequest, id)), 2);

    let b = encoded(&CursorShapeReply {
        id: 1,
        kind: CURSOR_MASKED_COLOR,
        width: 3,
        height: 4,
        pitch: 5,
        x_hot: 6,
        y_hot: 7,
    });
    assert_eq!(le32(&b, offset_of!(doc::CursorShapeReply, kind)), 2);
    assert_eq!(le32(&b, offset_of!(doc::CursorShapeReply, y_hot)), 7);
}

#[test]
fn event_bodies_sit_at_the_documented_offsets() {
    // INTERFACE.md, section 3, the table of event bodies; offsets from the event's start.
    let b = encoded(&Event::Frame {
        monitor: 9,
        generation: 1,
        slot: 2,
        number: 3,
        qpc: 4,
    });
    assert_eq!(
        (le32(&b, 0), le32(&b, 4), le32(&b, 8), le32(&b, 12)),
        (416, EVENT_FRAME, 9, 0)
    );
    assert_eq!(
        (le32(&b, 16), le32(&b, 20), le64(&b, 24), le64(&b, 32)),
        (1, 2, 3, 4)
    );
    assert!(b[40..416].iter().all(|&c| c == 0), "unused bytes are zero");

    let b = encoded(&Event::Cursor {
        monitor: 9,
        x: -1,
        y: 2,
        visible: true,
        shape_id: 3,
    });
    assert_eq!(le32(&b, 4), EVENT_CURSOR);
    assert_eq!(
        (le32(&b, 16), le32(&b, 20), le32(&b, 24), le32(&b, 28)),
        (u32::MAX, 2, 1, 3)
    );

    let mut names = [[0; TEXTURE_NAME_MAX]; TEXTURE_RING];
    names[0][0] = 0x41;
    names[2][TEXTURE_NAME_MAX - 1] = 0x42;
    let b = encoded(&Event::Textures {
        monitor: 9,
        generation: 1,
        format: 87,
        adapter_luid: Luid { low: 2, high: 3 },
        names,
    });
    assert_eq!(le32(&b, 4), EVENT_TEXTURES);
    assert_eq!(
        (le32(&b, 16), le32(&b, 20), le32(&b, 24), le32(&b, 28)),
        (1, 87, 2, 3)
    );
    assert_eq!(&b[32..34], &[0x41, 0]);
    assert_eq!(&b[414..416], &[0x42, 0], "the names end at 416");

    let b = encoded(&Event::Gone {
        monitor: 9,
        reason: GONE_SESSION,
    });
    assert_eq!((le32(&b, 4), le32(&b, 16)), (EVENT_GONE, 2));

    let b = encoded(&Event::Arrived {
        monitor: 9,
        adapter_luid: Luid { low: 1, high: 2 },
        target_id: 3,
    });
    assert_eq!(
        (le32(&b, 4), le32(&b, 16), le32(&b, 20), le32(&b, 24)),
        (EVENT_ARRIVED, 1, 2, 3)
    );
}

#[test]
fn constants_match_interface_md() {
    assert_eq!(
        [
            IOCTL_VERSION,
            IOCTL_ADD,
            IOCTL_UPDATE_MODE,
            IOCTL_REMOVE,
            IOCTL_SET_RENDER_ADAPTER,
            IOCTL_WAIT_EVENT,
            IOCTL_CURSOR_SHAPE,
        ],
        [
            0x0022_2000,
            0x0022_E004,
            0x0022_E008,
            0x0022_E00C,
            0x0022_E010,
            0x0022_E014,
            0x0022_E018,
        ]
    );
    assert_eq!(
        (FEATURE_HARDWARE_CURSOR, FEATURE_FRAMES, FEATURE_HDR10),
        (1, 2, 4)
    );
    assert_eq!((ADD_HDR10, ADD_CURSOR_IN_FRAME), (1, 2));
    assert_eq!(
        [
            EVENT_FRAME,
            EVENT_CURSOR,
            EVENT_TEXTURES,
            EVENT_GONE,
            EVENT_ARRIVED
        ],
        [1, 2, 3, 4, 5]
    );
    assert_eq!((GONE_FAILED, GONE_SESSION), (1, 2));
    assert_eq!(
        (UPDATE_IN_PLACE, UPDATE_MADE_AGAIN, UPDATE_OLD_MODE_RESTORED),
        (1, 2, 3)
    );
    assert_eq!((CURSOR_ALPHA, CURSOR_MASKED_COLOR), (1, 2));
    assert_eq!(
        (WAIT_EVENT_MAX_PENDING, MAX_HANDLES, MAX_HANDLES_PER_USER),
        (8, 64, 8)
    );
    assert_eq!((MIN_WIDTH, MIN_HEIGHT, MAX_SIDE), (640, 480, 16384));
    assert_eq!((MIN_REFRESH_MHZ, MAX_REFRESH_MHZ), (1000, 500_000));
    assert_eq!(
        (NAME_MAX, TEXTURE_RING, TEXTURE_NAME_MAX, CURSOR_MAX_SIDE),
        (13, 3, 64, 256)
    );
}

fn round_trip<M: Message + PartialEq + Debug>(m: &M) {
    let buf = encoded(m);
    let (back, size) = M::decode(&buf[..M::SIZE]).unwrap();
    assert_eq!(&back, m);
    assert_eq!(size, M::SIZE);
}

#[test]
fn every_message_survives_the_wire() {
    round_trip(&VersionRequest {
        interface_major: INTERFACE_MAJOR,
        interface_minor: INTERFACE_MINOR,
    });
    round_trip(&VersionReply {
        interface_major: INTERFACE_MAJOR,
        interface_minor: INTERFACE_MINOR,
        driver_version: [0, 1, 2],
        iddcx_version: 0x1A80,
        max_monitors: 16,
        features: FEATURE_HARDWARE_CURSOR | FEATURE_FRAMES,
    });
    round_trip(&AddRequest {
        serial: 7,
        width: 2560,
        height: 1440,
        refresh_mhz: 90_000,
        flags: ADD_CURSOR_IN_FRAME,
        name: MonitorName::new("Prostir-3").unwrap(),
    });
    round_trip(&AddReply {
        monitor: 2,
        adapter_luid: Luid {
            low: 0x1234,
            high: -1,
        },
        target_id: 257,
    });
    round_trip(&UpdateModeReply {
        outcome: UPDATE_IN_PLACE,
        adapter_luid: Luid { low: 9, high: 0 },
        target_id: 258,
    });
    round_trip(&UpdateModeRequest {
        monitor: 2,
        width: 3840,
        height: 2160,
        refresh_mhz: 72_000,
    });
    round_trip(&RemoveRequest { monitor: 2 });
    round_trip(&SetRenderAdapterRequest {
        luid: Luid { low: 9, high: 0 },
    });
    round_trip(&CursorShapeRequest { monitor: 1, id: 4 });
    round_trip(&CursorShapeReply {
        id: 4,
        kind: CURSOR_ALPHA,
        width: 32,
        height: 32,
        pitch: 128,
        x_hot: 1,
        y_hot: 2,
    });
}

#[test]
fn every_event_survives_the_wire() {
    let mut names = [[0; TEXTURE_NAME_MAX]; TEXTURE_RING];
    for (i, name) in names.iter_mut().enumerate() {
        for (unit, c) in name.iter_mut().zip("Global\\Prostir-0".encode_utf16()) {
            *unit = c;
        }
        name[15] = u16::from(b'0') + u16::try_from(i).unwrap();
    }
    for e in [
        Event::Frame {
            monitor: 1,
            generation: 2,
            slot: 2,
            number: 3,
            qpc: 4,
        },
        Event::Cursor {
            monitor: 1,
            x: -5,
            y: 6,
            visible: true,
            shape_id: 7,
        },
        Event::Textures {
            monitor: 1,
            generation: 2,
            format: 87,
            adapter_luid: Luid { low: 3, high: 4 },
            names,
        },
        Event::Gone {
            monitor: 1,
            reason: GONE_FAILED,
        },
        Event::Arrived {
            monitor: 1,
            adapter_luid: Luid { low: 5, high: -6 },
            target_id: 7,
        },
        Event::Unknown {
            kind: 99,
            monitor: 1,
        },
    ] {
        round_trip(&e);
    }
}

#[test]
fn short_input_is_refused() {
    fn refused<M: Message + Debug>() {
        let mut buf = [0u8; 512];
        // No size field, or part of one.
        for n in 0..4 {
            assert_eq!(M::decode(&buf[..n]).unwrap_err(), Error::TooShort);
        }
        // A size below the 1.0 size, even with the bytes there.
        for size in 0..M::MIN_SIZE {
            buf[..4].copy_from_slice(&u32::try_from(size).unwrap().to_le_bytes());
            assert_eq!(M::decode(&buf).unwrap_err(), Error::BadSize, "size {size}");
        }
        // A size larger than the bytes given.
        buf[..4].copy_from_slice(&u32::try_from(M::MIN_SIZE).unwrap().to_le_bytes());
        for n in 4..M::MIN_SIZE {
            assert_eq!(
                M::decode(&buf[..n]).unwrap_err(),
                Error::TooShort,
                "{n} bytes"
            );
        }
        assert!(M::decode(&buf[..M::MIN_SIZE]).is_ok());
        buf[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(M::decode(&buf).unwrap_err(), Error::TooShort);
    }
    refused::<VersionRequest>();
    refused::<VersionReply>();
    refused::<AddRequest>();
    refused::<AddReply>();
    refused::<UpdateModeRequest>();
    refused::<UpdateModeReply>();
    refused::<RemoveRequest>();
    refused::<SetRenderAdapterRequest>();
    refused::<CursorShapeRequest>();
    refused::<CursorShapeReply>();
    refused::<Event>();
    assert_eq!(Error::TooShort.status(), Status::InvalidParameter);
    assert_eq!(Error::BadSize.status(), Status::InvalidParameter);
}

#[test]
fn an_answer_needs_a_buffer_of_its_1_0_size() {
    let reply = VersionReply::default();
    let mut buf = [0xAA; 64];
    for n in 0..32 {
        let err = reply.encode(&mut buf[..n]).unwrap_err();
        assert_eq!(err, Error::BufferTooSmall { needed: 32 });
        assert_eq!(err.status(), Status::BufferTooSmall);
    }
    // A longer buffer gets the answer's size, and nothing past it is touched.
    assert_eq!(reply.encode(&mut buf).unwrap(), 32);
    assert_eq!(le32(&buf, 0), 32);
    assert!(buf[32..].iter().all(|&c| c == 0xAA));
    let event = Event::Gone {
        monitor: 1,
        reason: GONE_FAILED,
    };
    let mut big = [0xAA; 600];
    assert_eq!(
        event.encode(&mut big[..415]).unwrap_err(),
        Error::BufferTooSmall { needed: 416 }
    );
    assert_eq!(event.encode(&mut big).unwrap(), 416);
}

/// A structure of a later minor: a 1.0 field, then one appended, to check the append
/// rule on both sides.
#[derive(Debug, PartialEq, Eq)]
struct Later {
    old: u32,
    new: u64,
}

impl Message for Later {
    const MIN_SIZE: usize = 8;
    const SIZE: usize = 16;

    fn write_fields(&self, w: &mut Writer<'_>) {
        w.u32(self.old);
        w.u64(self.new);
    }

    fn read_fields(r: &mut Reader<'_>) -> Self {
        Self {
            old: r.u32(),
            new: r.u64(),
        }
    }
}

#[test]
fn an_older_sender_reads_as_zeros_past_its_size() {
    let mut buf = [0xFF; 32];
    buf[..4].copy_from_slice(&8u32.to_le_bytes());
    buf[4..8].copy_from_slice(&5u32.to_le_bytes());
    let (m, size) = Later::decode(&buf[..8]).unwrap();
    assert_eq!(m, Later { old: 5, new: 0 });
    assert_eq!(size, 8);
}

#[test]
fn a_field_the_size_cuts_reads_as_zero() {
    // A size of 12 ends inside the appended u64: the 1.0 field is read, the cut one is
    // zero, not its first bytes.
    let mut buf = [0xFF; 32];
    buf[..4].copy_from_slice(&12u32.to_le_bytes());
    buf[4..8].copy_from_slice(&5u32.to_le_bytes());
    let (m, size) = Later::decode(&buf).unwrap();
    assert_eq!(m, Later { old: 5, new: 0 });
    assert_eq!(size, 12);
}

#[test]
fn a_newer_sender_has_its_extra_fields_skipped() {
    let mut buf = [0; 64];
    RemoveRequest { monitor: 5 }.encode(&mut buf).unwrap();
    buf[..4].copy_from_slice(&12u32.to_le_bytes());
    buf[8..12].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    let (r, size) = RemoveRequest::decode(&buf[..12]).unwrap();
    assert_eq!(r, RemoveRequest { monitor: 5 });
    assert_eq!(size, 12);
}

#[test]
fn answers_are_written_in_whole_fields() {
    let m = Later {
        old: 5,
        new: u64::MAX,
    };
    // Room for the 1.0 field and half of the new one: the new one is left out, and the
    // size says so.
    let mut buf = [0xAA; 12];
    assert_eq!(m.encode(&mut buf).unwrap(), 8);
    assert_eq!(le32(&buf, 0), 8);
    assert_eq!(&buf[8..], &[0xAA; 4]);
    let (old, _) = Later::decode(&buf).unwrap();
    assert_eq!(old, Later { old: 5, new: 0 });
    let mut buf = [0xAA; 16];
    assert_eq!(m.encode(&mut buf).unwrap(), 16);
    assert_eq!(Later::decode(&buf).unwrap().0, m);
}

fn valid_add() -> AddRequest {
    AddRequest {
        serial: 1,
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        flags: 0,
        name: MonitorName::new("Prostir-1").unwrap(),
    }
}

#[test]
fn validate_add() {
    let ok = valid_add();
    assert_eq!(ok.validate(), Ok(()));
    let bad = Err(Status::InvalidParameter);
    for (width, height, refresh_mhz, want) in [
        (640, 480, 1000, Ok(())),
        (16384, 16384, 500_000, Ok(())),
        (639, 1080, 60_000, bad),
        (16385, 1080, 60_000, bad),
        (1920, 479, 60_000, bad),
        (1920, 16385, 60_000, bad),
        (1920, 1080, 999, bad),
        (1920, 1080, 500_001, bad),
        (0, 0, 0, bad),
    ] {
        let r = AddRequest {
            width,
            height,
            refresh_mhz,
            ..ok
        };
        assert_eq!(r.validate(), want, "{width}x{height}@{refresh_mhz}");
    }
    for flags in [
        ADD_HDR10,
        ADD_CURSOR_IN_FRAME,
        ADD_HDR10 | ADD_CURSOR_IN_FRAME,
    ] {
        assert_eq!(AddRequest { flags, ..ok }.validate(), Ok(()));
    }
    for flags in [1 << 2, 1 << 31, u32::MAX] {
        let r = AddRequest { flags, ..ok };
        assert_eq!(r.validate(), Err(Status::NotSupported), "{flags:#x}");
    }
    // Names as they come from the wire.
    let name = |b: &[u8]| {
        let mut v = [0; 16];
        v[..b.len()].copy_from_slice(b);
        AddRequest {
            name: MonitorName(v),
            ..ok
        }
        .validate()
    };
    assert_eq!(name(b""), Ok(()));
    assert_eq!(name(b"Thirteen-char"), Ok(()));
    assert_eq!(name(b" ~"), Ok(()));
    assert_eq!(name(b"Fourteen-chars"), bad);
    assert_eq!(name(b"0123456789abcdef"), bad);
    assert_eq!(name(b"a\0b"), bad, "a byte after the zeros");
    assert_eq!(name(b"tab\there"), bad);
    assert_eq!(name(b"del\x7F"), bad);
    assert_eq!(name("Простір".as_bytes()), bad);
}

#[test]
fn validate_update_mode() {
    let ok = UpdateModeRequest {
        monitor: 1,
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
    };
    assert_eq!(ok.validate(), Ok(()));
    let bad = Err(Status::InvalidParameter);
    assert_eq!(UpdateModeRequest { width: 639, ..ok }.validate(), bad);
    assert_eq!(
        UpdateModeRequest {
            height: 16385,
            ..ok
        }
        .validate(),
        bad
    );
    assert_eq!(
        UpdateModeRequest {
            refresh_mhz: 999,
            ..ok
        }
        .validate(),
        bad
    );
    assert_eq!(
        UpdateModeRequest {
            refresh_mhz: 500_001,
            ..ok
        }
        .validate(),
        bad
    );
}

#[test]
fn validate_the_others() {
    // Nothing in them is checked without the driver's state.
    let any = VersionRequest {
        interface_major: u16::MAX,
        interface_minor: u16::MAX,
    };
    assert_eq!(any.validate(), Ok(()));
    assert_eq!(RemoveRequest { monitor: 0 }.validate(), Ok(()));
    let zero = SetRenderAdapterRequest::default();
    assert_eq!(zero.validate(), Ok(()), "zero is no preference");
    assert_eq!(CursorShapeRequest { monitor: 1, id: 0 }.validate(), Ok(()));
}

#[test]
fn names_are_short_printable_ascii() {
    assert_eq!(
        MonitorName::new("Prostir-10").unwrap().as_bytes(),
        b"Prostir-10"
    );
    let full = MonitorName::new("Thirteen-char").unwrap();
    assert_eq!(full.as_bytes(), b"Thirteen-char");
    assert_eq!(&full.to_bytes()[13..], &[0, 0, 0]);
    assert!(MonitorName::new("Fourteen-chars").is_none());
    assert!(MonitorName::new("Простір").is_none());
    assert!(MonitorName::new("tab\there").is_none());
    assert!(MonitorName::new("a\0b").is_none());
}

/// A small deterministic generator (xorshift64), so the test needs no dependency.
struct Bytes(u64);

impl Bytes {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn fill(&mut self, buf: &mut [u8]) {
        for b in buf {
            *b = self.next() as u8;
        }
    }
}

fn decode_anything<M: Message>(bytes: &[u8]) {
    if let Ok((m, size)) = M::decode(bytes) {
        assert!(size >= M::MIN_SIZE && size <= bytes.len());
        let _ = m.validate();
        let mut out = [0; 512];
        let _ = m.encode(&mut out);
    }
}

fn decode_all(bytes: &[u8]) {
    decode_anything::<VersionRequest>(bytes);
    decode_anything::<VersionReply>(bytes);
    decode_anything::<AddRequest>(bytes);
    decode_anything::<AddReply>(bytes);
    decode_anything::<UpdateModeRequest>(bytes);
    decode_anything::<UpdateModeReply>(bytes);
    decode_anything::<RemoveRequest>(bytes);
    decode_anything::<SetRenderAdapterRequest>(bytes);
    decode_anything::<CursorShapeRequest>(bytes);
    decode_anything::<CursorShapeReply>(bytes);
    decode_anything::<Event>(bytes);
    decode_anything::<Later>(bytes);
}

#[test]
fn decoding_arbitrary_bytes_never_panics() {
    let mut rng = Bytes(0x9E37_79B9_7F4A_7C15);
    let mut buf = [0u8; 600];
    for len in 0..=buf.len() {
        for round in 0..8 {
            let bytes = &mut buf[..len];
            rng.fill(bytes);
            // Half the time, a size field that fits the bytes, to reach the fields.
            if round % 2 == 0 && len >= 4 {
                let size = u32::try_from(rng.next() as usize % (len + 1)).unwrap();
                bytes[..4].copy_from_slice(&size.to_le_bytes());
            }
            decode_all(bytes);
        }
    }
    // Every event kind, with random bodies.
    for kind in 0..8u32 {
        for _ in 0..64 {
            rng.fill(&mut buf);
            buf[..4].copy_from_slice(&416u32.to_le_bytes());
            buf[4..8].copy_from_slice(&kind.to_le_bytes());
            let (e, _) = Event::decode(&buf).unwrap();
            assert_eq!(e.kind(), kind);
        }
    }
}

#[test]
fn encoding_into_any_buffer_never_panics() {
    let e = Event::Cursor {
        monitor: 1,
        x: 2,
        y: 3,
        visible: false,
        shape_id: 4,
    };
    let mut buf = [0u8; 600];
    for len in 0..=buf.len() {
        let out = &mut buf[..len];
        assert_eq!(e.encode(out).is_ok(), len >= 416);
        assert_eq!(valid_add().encode(out).is_ok(), len >= 40);
        assert_eq!(VersionReply::default().encode(out).is_ok(), len >= 32);
        assert_eq!(
            Later { old: 1, new: 2 }.encode(out).ok(),
            match len {
                0..8 => None,
                8..16 => Some(8),
                _ => Some(16),
            }
        );
    }
}
