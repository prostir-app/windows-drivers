//! A handle's undelivered events, the texture ring's keys and the cursor shape
//! (INTERFACE.md, sections 6 to 8).
//!
//! The event space is fixed: one place per monitor of the handle, made at its first
//! `ADD`, and events of one monitor merge into that place, so nothing grows while the
//! program reads nothing.

use prostir_driver_interface::display::{
    CURSOR_MAX_SIDE, CURSOR_SHAPE_BUFFER, CursorShapeReply, Event, TEXTURE_NAME_MAX, TEXTURE_RING,
};
use prostir_driver_interface::{Luid, Message, Status};

use crate::MAX_MONITORS;

/// Places in one handle's event space: twice [`MAX_MONITORS`]. A place belongs to a
/// monitor of the handle from its `ADD` until it is removed, or until its `Gone` is
/// delivered; so a program that reads no events while its monitors fail cannot make the
/// space grow, and its `ADD` is refused once every place is taken.
pub const EVENT_PLACES: usize = 2 * MAX_MONITORS as usize;

/// A `Textures` event's body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Textures {
    /// Counts up from 1 for each new set of the monitor.
    pub generation: u32,
    /// The textures' `DXGI_FORMAT`.
    pub format: u32,
    /// The GPU they are on.
    pub adapter_luid: Luid,
    /// Their names, UTF-16, each zero terminated.
    pub names: [[u16; TEXTURE_NAME_MAX]; TEXTURE_RING],
}

/// A `Frame` event's body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    /// The texture generation it is in.
    pub generation: u32,
    /// The texture of the ring.
    pub slot: u32,
    /// Its number in the generation, from 1: the key it was released with.
    pub number: u64,
    /// When Windows presented it.
    pub qpc: u64,
}

/// A `Cursor` event's body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    /// The cursor image's top left, in the monitor's pixels.
    pub x: i32,
    /// The cursor image's top left, in the monitor's pixels.
    pub y: i32,
    /// Whether it shows.
    pub visible: bool,
    /// The current shape, 0 if none yet.
    pub shape_id: u32,
}

/// What one monitor has undelivered.
#[derive(Debug, Clone)]
struct Place {
    monitor: u32,
    /// The monitor is the handle's still; after `Gone` the place waits only for its
    /// delivery.
    live: bool,
    /// Its `ADD` answered: its events may go out (a swap chain can come while Windows
    /// makes the monitor, before the program knows its id).
    ready: bool,
    gone: Option<u32>,
    arrived: Option<(Luid, u32)>,
    textures: Option<Box<Textures>>,
    cursor: Option<Cursor>,
    frame: Option<Frame>,
}

impl Place {
    fn empty(&self) -> bool {
        self.gone.is_none()
            && self.arrived.is_none()
            && self.textures.is_none()
            && self.cursor.is_none()
            && self.frame.is_none()
    }
}

/// One handle's undelivered events.
#[derive(Debug)]
pub struct Events {
    places: Vec<Place>,
    /// Where the next search starts, so that monitors take turns.
    turn: usize,
}

/// The order events go out in: `Gone`, `Arrived` and `Textures`, then `Cursor`, then
/// `Frame`.
#[derive(Clone, Copy)]
enum Rank {
    First,
    Cursor,
    Frame,
}

impl Events {
    /// An empty space, with room for [`EVENT_PLACES`] monitors.
    pub fn new() -> Self {
        Self {
            places: Vec::with_capacity(EVENT_PLACES),
            turn: 0,
        }
    }

    /// Takes a place for a new monitor; `false` if every place is taken.
    pub fn reserve(&mut self, monitor: u32) -> bool {
        if self.places.len() >= EVENT_PLACES {
            return false;
        }
        self.places.push(Place {
            monitor,
            live: true,
            ready: false,
            gone: None,
            arrived: None,
            textures: None,
            cursor: None,
            frame: None,
        });
        true
    }

    /// The monitor's `ADD` answered: its events may go out.
    pub fn ready(&mut self, monitor: u32) {
        if let Some(p) = self.live(monitor) {
            p.ready = true;
        }
    }

    /// Gives a monitor's place back, with whatever it had undelivered: the monitor was
    /// removed on request, or never made.
    pub fn release(&mut self, monitor: u32) {
        self.places.retain(|p| p.monitor != monitor);
    }

    fn live(&mut self, monitor: u32) -> Option<&mut Place> {
        self.places
            .iter_mut()
            .find(|p| p.monitor == monitor && p.live)
    }

    /// The monitor is gone: everything else it had is dropped, and nothing comes after.
    pub fn gone(&mut self, monitor: u32, reason: u32) {
        if let Some(p) = self.live(monitor) {
            *p = Place {
                monitor,
                live: false,
                ready: true,
                gone: Some(reason),
                arrived: None,
                textures: None,
                cursor: None,
                frame: None,
            };
        }
    }

    /// The monitor was made again with these CCD ids; a newer `Arrived` replaces an
    /// undelivered older one.
    pub fn arrived(&mut self, monitor: u32, adapter_luid: Luid, target_id: u32) {
        if let Some(p) = self.live(monitor) {
            p.arrived = Some((adapter_luid, target_id));
        }
    }

    /// A new set of textures: it replaces an undelivered older one, and drops the
    /// undelivered frame, which is in an older set.
    pub fn textures(&mut self, monitor: u32, textures: Textures) {
        if let Some(p) = self.live(monitor) {
            match p.textures.as_mut() {
                Some(old) => **old = textures,
                None => p.textures = Some(Box::new(textures)),
            }
            p.frame = None;
        }
    }

    /// The cursor; a newer one replaces the undelivered one.
    pub fn cursor(&mut self, monitor: u32, cursor: Cursor) {
        if let Some(p) = self.live(monitor) {
            p.cursor = Some(cursor);
        }
    }

    /// A new frame; a newer one replaces the undelivered one.
    pub fn frame(&mut self, monitor: u32, frame: Frame) {
        if let Some(p) = self.live(monitor) {
            p.frame = Some(frame);
        }
    }

    /// Whether an event can go out.
    pub fn any(&self) -> bool {
        self.places.iter().any(|p| p.ready && !p.empty())
    }

    /// The next event to deliver, if any.
    pub fn take(&mut self) -> Option<Event> {
        let n = self.places.len();
        for rank in [Rank::First, Rank::Cursor, Rank::Frame] {
            for step in 0..n {
                let i = self.turn.wrapping_add(step).checked_rem(n)?;
                let Some(place) = self.places.get_mut(i).filter(|p| p.ready) else {
                    continue;
                };
                let Some(event) = take_from(place, rank) else {
                    continue;
                };
                // A place whose `Gone` went out is free again.
                if !place.live && place.empty() {
                    self.places.remove(i);
                    self.turn = i;
                } else {
                    self.turn = i.wrapping_add(1);
                }
                return Some(event);
            }
        }
        None
    }
}

impl Default for Events {
    fn default() -> Self {
        Self::new()
    }
}

/// A place's first event of `rank`.
fn take_from(p: &mut Place, rank: Rank) -> Option<Event> {
    let monitor = p.monitor;
    match rank {
        Rank::First => {
            if let Some(reason) = p.gone.take() {
                return Some(Event::Gone { monitor, reason });
            }
            if let Some((adapter_luid, target_id)) = p.arrived.take() {
                return Some(Event::Arrived {
                    monitor,
                    adapter_luid,
                    target_id,
                });
            }
            p.textures.take().map(|t| Event::Textures {
                monitor,
                generation: t.generation,
                format: t.format,
                adapter_luid: t.adapter_luid,
                names: t.names,
            })
        }
        Rank::Cursor => p.cursor.take().map(|c| Event::Cursor {
            monitor,
            x: c.x,
            y: c.y,
            visible: c.visible,
            shape_id: c.shape_id,
        }),
        Rank::Frame => p.frame.take().map(|f| Event::Frame {
            monitor,
            generation: f.generation,
            slot: f.slot,
            number: f.number,
            qpc: f.qpc,
        }),
    }
}

/// The keys of one monitor's ring of textures, as the frame thread sees them
/// (INTERFACE.md, section 7, "Keys"). Key 0 means free; the driver releases a texture
/// with the number of the frame it wrote, and the program releases it with 0 after
/// reading.
#[derive(Debug, Clone, Default)]
pub struct Ring {
    /// The number of the frame each texture got last; 0 if none yet.
    numbers: [u64; TEXTURE_RING],
}

/// One attempt to take a texture for a new frame: acquire texture `slot` with `key` and
/// a timeout of 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Try {
    /// The texture.
    pub slot: usize,
    /// The key to acquire it with.
    pub key: u64,
}

impl Ring {
    /// The attempts, in order, until one succeeds: each texture with key 0 (free: never
    /// written, or read and released by the program), then the texture of the oldest
    /// frame the program has not acquired, by that frame's number, then the next
    /// oldest. If all fail, the program holds all three, and the frame is dropped.
    pub fn tries(&self) -> Vec<Try> {
        let mut tries: Vec<Try> = (0..TEXTURE_RING).map(|slot| Try { slot, key: 0 }).collect();
        let mut written: Vec<Try> = self
            .numbers
            .iter()
            .enumerate()
            .filter(|&(_, &n)| n != 0)
            .map(|(slot, &key)| Try { slot, key })
            .collect();
        written.sort_by_key(|t| t.key);
        tries.extend(written);
        tries
    }

    /// Texture `slot` now holds frame `number`, released with it as the key.
    pub fn wrote(&mut self, slot: usize, number: u64) {
        if let Some(n) = self.numbers.get_mut(slot) {
            *n = number;
        }
    }
}

/// A cursor shape as Windows gave it, before it is kept.
#[derive(Debug, Clone, Copy)]
pub struct NewShape<'a> {
    /// `CURSOR_ALPHA` or `CURSOR_MASKED_COLOR`.
    pub kind: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bytes per row.
    pub pitch: u32,
    /// The hot spot, from the top left.
    pub x_hot: u32,
    /// The hot spot, from the top left.
    pub y_hot: u32,
    /// The pixels: at least `pitch * height` bytes.
    pub pixels: &'a [u8],
}

/// A monitor's current cursor shape, which `CURSOR_SHAPE` reads.
#[derive(Debug, Default)]
pub struct Shape {
    reply: CursorShapeReply,
    pixels: Vec<u8>,
    /// The last id given; ids are not reused when a shape is dropped.
    last: u32,
}

impl Shape {
    /// The current shape's id; 0 if there is none.
    pub const fn id(&self) -> u32 {
        self.reply.id
    }

    /// Keeps `new` as the current shape with the next id, and returns the id. A shape
    /// larger than [`CURSOR_MAX_SIDE`], or whose sizes do not fit its pixels, is not
    /// kept, and the old one is dropped too, so that no stale shape is drawn: 0.
    pub fn set(&mut self, new: &NewShape<'_>) -> u32 {
        let id = self.keep(new).unwrap_or(0);
        if id == 0 {
            self.reply = CursorShapeReply::default();
            self.pixels.clear();
        }
        id
    }

    fn keep(&mut self, new: &NewShape<'_>) -> Option<u32> {
        let row = new.width.checked_mul(4)?;
        let len = usize::try_from(new.pitch.checked_mul(new.height)?).ok()?;
        if new.width == 0
            || new.height == 0
            || new.width > CURSOR_MAX_SIDE
            || new.height > CURSOR_MAX_SIDE
            || new.pitch < row
            || len > CURSOR_SHAPE_BUFFER.checked_sub(CursorShapeReply::SIZE)?
        {
            return None;
        }
        let pixels = new.pixels.get(..len)?;
        let id = match self.last.wrapping_add(1) {
            0 => 1,
            id => id,
        };
        self.last = id;
        self.pixels.clear();
        self.pixels.extend_from_slice(pixels);
        self.reply = CursorShapeReply {
            id,
            kind: new.kind,
            width: new.width,
            height: new.height,
            pitch: new.pitch,
            x_hot: new.x_hot,
            y_hot: new.y_hot,
        };
        Some(id)
    }

    /// Writes shape `id` into a `CURSOR_SHAPE` output buffer: the reply, then the
    /// pixels. The bytes written.
    ///
    /// # Errors
    ///
    /// [`Status::BufferTooSmall`] for a buffer shorter than [`CURSOR_SHAPE_BUFFER`],
    /// [`Status::NotFound`] if `id` is not the current shape.
    pub fn write(&self, id: u32, out: &mut [u8]) -> Result<usize, Status> {
        if out.len() < CURSOR_SHAPE_BUFFER {
            return Err(Status::BufferTooSmall);
        }
        if id == 0 || id != self.reply.id {
            return Err(Status::NotFound);
        }
        let head = self.reply.encode(out).map_err(|e| e.status())?;
        let end = head
            .checked_add(self.pixels.len())
            .ok_or(Status::BufferTooSmall)?;
        out.get_mut(head..end)
            .ok_or(Status::BufferTooSmall)?
            .copy_from_slice(&self.pixels);
        Ok(end)
    }
}
