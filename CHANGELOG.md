# Changelog

Each release of a driver names its own version and the control interface version it
speaks (INTERFACE.md).

## Unreleased

- Prostir Display: the design ([ARCHITECTURE.md](ARCHITECTURE.md)) and the control
  interface 1.0 ([INTERFACE.md](INTERFACE.md)), before the driver's code.
- Prostir Display: the interface crate, the EDID (CVT-RB v2), the INF and CI match
  those documents.
- Prostir Display makes, changes and removes monitors: `VERSION`, `ADD`, `UPDATE_MODE`,
  `REMOVE` and `SET_RENDER_ADAPTER`, each monitor owned by the handle that added it and
  removed when that handle closes, up to 16. Windows shows each with the name and mode
  asked for.
- `prostir-display-test`, the manual hardware test of the driver.
- Control interface 1.0, amended before release: only a handle opened for writing, whose
  caller is known, gets state, and one user gets at most 8 (`MAX_HANDLES_PER_USER`).
- Control interface 1.0, amended before release: `UPDATE_MODE` answers
  `UpdateModeReply`. A monitor lists its own mode and 43 other sizes; a listed size
  changes in place, any other mode makes the monitor again, and the reply says which,
  or that Windows refused the new mode and the old one came back.
- Prostir Display hands each frame over in a ring of three shared textures (named NT
  handles for the handle's user alone, keyed mutexes), and the hardware cursor as its
  own layer: `WAIT_EVENT` with `Textures`, `Frame`, `Cursor`, `Arrived` and `Gone`
  events, and `CURSOR_SHAPE`. It offers `FEATURE_FRAMES` and `FEATURE_HARDWARE_CURSOR`.
- Control interface 1.0, amended before release: a newer `Arrived` replaces an
  undelivered older one; a monitor's events wait until its `ADD` has answered; a
  handle's event space has 32 places, and an `ADD` that finds them full gets
  `STATUS_QUOTA_EXCEEDED`.
