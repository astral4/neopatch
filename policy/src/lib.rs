//! Logic without unsafe code or system calls.

#![forbid(unsafe_code)]

pub mod config;
pub mod dialog;
pub mod display;
pub mod logfmt;
pub mod mode_byte;
pub mod pacer;
pub mod pov;
pub mod replay;
pub mod stats;
pub mod x86;
