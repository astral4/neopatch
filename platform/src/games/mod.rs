//! Game patches and detection.

/// Builds a `Vec` of [`Site`](crate::hooks::patch::Site)s.
macro_rules! sites {
    ($($site:expr),* $(,)?) => {
        vec![$($crate::hooks::patch::Site::from($site)),*]
    };
}

/// A [`PatchSite`](neopatch_policy::x86::patch::PatchSite) that executes extra instructions before or after the displaced ones,
/// whose bytes are `$byte`.
///
/// The site calls a trampoline, so while these instructions run, the return address is on the stack.
/// The displaced ones must not use `esp`, and offsets from `esp` in the extra ones are 4 bytes larger than in the game.
macro_rules! splice {
    (
        $addr:expr,
        $name:expr,
        [$($byte:literal),+ $(,)?]
        $(, before = [$($before:expr),+ $(,)?])?
        $(, after = [$($after:expr),+ $(,)?])?
        $(,)?
    ) => {{
        #[unsafe(naked)]
        unsafe extern "custom" fn trampoline() {
            ::std::arch::naked_asm!(
                $($($before,)+)?
                $(concat!(".byte ", $byte),)+
                $($($after,)+)?
                "ret",
            )
        }
        let to = $crate::fnptr::exposed_addr(trampoline);
        ::neopatch_policy::x86::patch::PatchSite::splice($addr, &[$($byte),+], to, $name)
    }};
}

pub(crate) mod descriptor;
mod detect;
mod sites;

mod th06;
mod th07;
mod th08;
mod th09;
mod th095;
mod th10;
mod th11;
mod th12;
mod th125;
mod th128;
mod th13;
mod th14;
mod th143;
mod th15;
mod th16;
mod th165;
mod th17;
mod th18;
mod th185;
mod th19;
mod th20;

pub(crate) use detect::{Host, detect, detect_wrapped};
pub(crate) use th06::config_tool_archive;

use descriptor::GameDescriptor;

/// Every supported game.
pub(crate) static ALL: &[&GameDescriptor] = &[
    &th06::DESCRIPTOR,
    &th07::DESCRIPTOR,
    &th08::DESCRIPTOR,
    &th09::DESCRIPTOR,
    &th095::DESCRIPTOR,
    &th10::DESCRIPTOR,
    &th11::DESCRIPTOR,
    &th12::DESCRIPTOR,
    &th125::DESCRIPTOR,
    &th128::DESCRIPTOR,
    &th13::DESCRIPTOR,
    &th14::DESCRIPTOR,
    &th143::DESCRIPTOR,
    &th15::DESCRIPTOR,
    &th16::DESCRIPTOR,
    &th165::DESCRIPTOR,
    &th17::DESCRIPTOR,
    &th18::DESCRIPTOR,
    &th185::DESCRIPTOR,
    &th19::DESCRIPTOR,
    &th20::DESCRIPTOR,
];
