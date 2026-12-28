//! Platform-specific logic for Windows.

#![feature(fn_static)]
#![feature(nonpoison_mutex, sync_nonpoison)]
#![feature(thread_local)]
#![allow(dead_code, unused_features, unused_imports, unused_macros, unused_macro_rules)]

mod ansi;
mod clock;
mod com;
mod config_mode;
mod console;
mod crash;
mod d3d8;
mod d3d9;
mod dialog;
pub mod dinput8;
mod fnptr;
mod game_addr;
mod games;
mod hooks;
mod joystick;
mod log;
mod modules;
mod pacing;
mod render_entry;
mod screen;
mod session;
mod system;
#[cfg(test)]
mod test_support;
mod thread;
mod tunables;
mod untrusted;
mod window;

use foldhash::fast::FixedState;
use std::collections::HashMap;
use std::fmt::{Display, Formatter, LowerHex, Result as FmtResult};
use windows::core::{Error, HRESULT};

#[cfg(all(not(target_arch = "x86"), not(doc)))]
compile_error!("neopatch_platform targets x86 only");

#[cfg(all(not(panic = "abort"), not(test), not(doc)))]
compile_error!("neopatch_platform requires `panic = \"abort\"`");

// `.cargo/config.toml` sets `windows_slim_errors`, but the `RUSTFLAGS` environment variable overrides it.
const _: () = assert!(
    size_of::<Error>() == size_of::<HRESULT>(),
    "build with `--cfg=windows_slim_errors`"
);

/// Logs an event at the `$yes` level if `$cond` is true, else at the `$no` level.
macro_rules! log_at {
    ($cond:expr => $yes:ident / $no:ident, $($fields:tt)+) => {
        if $cond {
            ::tracing::$yes!($($fields)+);
        } else {
            ::tracing::$no!($($fields)+);
        }
    };
}

use log_at;

/// Runs the statements upon only the first time that this call site is reached.
macro_rules! log_once {
    ($($body:tt)+) => {{
        static DONE: ::std::sync::atomic::AtomicBool = ::std::sync::atomic::AtomicBool::new(false);
        if !DONE.load(::std::sync::atomic::Ordering::Relaxed)
            && !DONE.swap(true, ::std::sync::atomic::Ordering::Relaxed)
        {
            $($body)+
        }
    }};
}

use log_once;

/// The size of `T` as a `u32`.
#[expect(clippy::cast_possible_truncation)]
const fn size_u32<T>() -> u32 {
    size_of::<T>() as u32
}

/// A map from one address to another.
type AddrMap = HashMap<usize, usize, FixedState>;

/// Displays a 32-bit value as `0xNNNNNNNN`.
struct Hex<T>(T);

impl<T: LowerHex> Display for Hex<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        write!(f, "{:#010x}", self.0)
    }
}
