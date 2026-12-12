//! The manual hardware test of Prostir Display: drives the installed driver through its
//! control interface (INTERFACE.md) and checks what Windows shows, through Plug and
//! Play and the display configuration API (CCD).
//!
//! It must run in the console user's session: the interface admits interactive users
//! only, and `ADD` only the console session. README.md says how to run it.
//!
//! ```text
//! prostir-display-test all            every check below; exit code 1 if one fails
//! prostir-display-test list           Prostir's monitors in Plug and Play and CCD
//! prostir-display-test hold SERIAL    add a monitor and wait (to be ended from outside)
//! ```

#![deny(clippy::undocumented_unsafe_blocks)]

#[cfg(windows)]
mod sys;
#[cfg(windows)]
mod test;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    test::main()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("prostir-display-test runs on Windows only, with Prostir Display installed.");
    std::process::ExitCode::FAILURE
}
