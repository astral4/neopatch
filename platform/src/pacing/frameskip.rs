//! Rewrites of the game's reads of its frameskip setting.
//!
//! A game decides whether to draw a tick by comparing its tick count with its frameskip setting. As each tick ends,
//! the pacer plans the drawing of the next one and leaves answers for the game's reads of the setting.
//! The reads are rewritten to thunks that return these answers:
//!
//! - The draw test (see [`Frameskip::test`]) gets a value that makes the game draw or skip the tick as planned.
//! - The frame counter (see [`Frameskip::count`]), which is used for the game's displayed frame rate and slowdown,
//!   gets the number of undrawn ticks before the frame.
//! - The drawing of a spell card's background in th06 (see [`undrawn_read_site`]) gets the same number.
//!
//! An answer can only be read once. A read without an answer gets 0, which makes the game draw every tick,
//! so ticks without a plan are drawn. Photo games also draw a tick if they have a picture to capture (see [`CaptureQueue`]).

use crate::fnptr::exposed_addr;
use crate::game_addr::GameAddr;
use crate::hooks::patch::Site;
use neopatch_policy::pacer::Drawing;
use neopatch_policy::x86::patch::{ByteLoad, PatchSite, Register, addr32};
use std::arch::naked_asm;
use std::cmp::min;
use std::num::NonZero;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

/// The distance between two capture requests in bytes.
const CAPTURE_STRIDE: usize = 0x28;

/// Where a photo game keeps its requests to capture a picture.
///
/// The game's logic creates a request when a photo is taken. After the next frame is drawn, the game copies part of it
/// into the photo's texture. The tick must therefore be drawn even if the plan skips it.
/// Otherwise, the photo would have a later picture or none at all.
///
/// The requests are in an object that the game has a pointer to. The first word of a request is negative if it is unused.
#[derive(Clone, Copy)]
pub(crate) struct CaptureQueue {
    /// The game's pointer to the object. Null if the object does not exist yet.
    pub(crate) object: GameAddr<u32>,
    /// The offset of the first request in the object.
    pub(crate) first: usize,
    /// The number of requests in the object.
    pub(crate) slots: u32,
}

/// A read of a game's frameskip setting. Addresses assume that the image is at its preferred base.
#[derive(Clone, Copy)]
pub(crate) struct FrameskipRead {
    at: usize,
    load: ByteLoad,
}

impl FrameskipRead {
    /// A read into the register `into`.
    pub(crate) const fn new(at: usize, into: Register) -> Self {
        Self { at, load: ByteLoad::Movzx(into) }
    }

    /// A read in th06's form, which clears `eax` first. The rewrite covers both instructions.
    pub(crate) const fn cleared_al(at: usize) -> Self {
        Self { at, load: ByteLoad::ClearedAl }
    }

    /// The rewrite of the read to `thunk`. `setting` is the address of the frameskip setting.
    const fn site(self, setting: usize, thunk: usize, name: &'static str) -> PatchSite {
        PatchSite::byte_load(self.at, self.load, setting, thunk, name)
    }
}

/// A game's frameskip setting and the reads of it that are rewritten. Addresses assume that the image is at its preferred base.
#[derive(Clone, Copy)]
pub(crate) struct Frameskip {
    /// The address of the setting, which is the drawing interval - 1.
    pub(crate) setting: usize,
    /// The read for the test of whether to draw a tick.
    pub(crate) test: FrameskipRead,
    /// The read for counting the ticks that a drawn frame stands for.
    pub(crate) count: FrameskipRead,
    /// The capture requests of a photo game. `None` for other games.
    pub(crate) captures: Option<CaptureQueue>,
}

impl Frameskip {
    /// The rewrites of both reads.
    pub(crate) fn sites(self) -> [Site; 2] {
        let test = match self.test.load.register() {
            Register::Eax => exposed_addr(test_into_eax),
            Register::Ecx => exposed_addr(test_into_ecx),
            Register::Edx => exposed_addr(test_into_edx),
        };
        let count = match self.count.load.register() {
            Register::Eax => exposed_addr(count_into_eax),
            Register::Ecx => exposed_addr(count_into_ecx),
            Register::Edx => exposed_addr(count_into_edx),
        };
        [
            self.test.site(self.setting, test, "frameskip read rewrite (draw test)"),
            self.count
                .site(self.setting, count, "frameskip read rewrite (frame count)"),
        ]
        .map(Site::from)
    }
}

/// The rewrite of the read of the frameskip setting in th06's drawing of a stage.
/// The read is `xor edx, edx; mov dl, [setting]` at `at`. Nothing may jump to the second instruction.
///
/// The game only starts drawing a spell card's background while the spell's age in ticks is at most the setting.
/// If the pacer skipped all of those ticks, then the card would have no background and its bullets would leave trails.
/// The read therefore returns the number of undrawn ticks.
pub(crate) fn undrawn_read_site(at: usize, setting: usize) -> PatchSite {
    let [a, b, c, d] = addr32(setting);
    let read = [0x33, 0xd2, 0x8a, 0x15, a, b, c, d];
    PatchSite::splice(
        at,
        &read,
        exposed_addr(undrawn_into_edx),
        "frameskip read rewrite (undrawn ticks)",
    )
}

/// The value for a read without an answer. This is the setting for drawing every tick.
const NO_ANSWER: u32 = 0;

/// Answers that make the game draw or skip a tick regardless of its tick count.
/// Every game compares its count, which is a byte, with the setting or the setting + 1 as signed 32-bit numbers.
/// [`DRAW`] is below any count and [`PASS`] is above any count.
///
/// As shipped, th07 onward leaves its first few ticks undrawn by starting its count below 0. Here, they may be drawn.
/// The only visible effect under Wine is that these frames are black in the Direct3D 9 games.
const DRAW: u32 = 0xc000_0000;
const PASS: u32 = 0x3fff_ffff;

// The count is a signed byte except in th06, where it is unsigned.
const _: () = {
    let (draw, pass) = (DRAW.cast_signed(), PASS.cast_signed());
    // These sums fail the build if they overflow.
    let (drawn_with_one, passed_with_one) = (draw + 1, pass + 1);
    let mut count = i8::MIN as i32;
    while count <= u8::MAX as i32 {
        // `cmp setting, count; jge skip` (th06 after its frame function is reordered, th16–th19)
        assert!(draw < count && pass >= count);
        // `inc setting; cmp setting, count; jg skip` (th10–th15)
        assert!(drawn_with_one <= count && passed_with_one > count);
        count += 1;
    }
};

/// The maximum number of undrawn ticks reported to the game. This prevents an overflow when the game adds to it.
const MAX_UNDRAWN: u32 = 0x00ff_ffff;

/// The answer for the draw test: [`DRAW`], [`PASS`], or [`NO_ANSWER`].
static TEST_ANSWER: AtomicU32 = AtomicU32::new(NO_ANSWER);

/// The answer for the frame counter: the number of undrawn ticks before the frame, or [`NO_ANSWER`].
///
/// th07–th09 also call their frame counter while setting up a game. Whichever call comes first takes the answer
/// and the other counts one tick, so each tick is still counted once. This does not work for a skipped tick,
/// which the other call would count in addition to the next frame, so skipped ticks have no answer.
static COUNT_ANSWER: AtomicU32 = AtomicU32::new(NO_ANSWER);

/// The answer for the drawing of a spell card's background in th06. The same as [`COUNT_ANSWER`].
static UNDRAWN_ANSWER: AtomicU32 = AtomicU32::new(NO_ANSWER);

/// The address of the game's pointer to the object with its capture requests, the offset of the first request in the object,
/// and the number of requests. The address is 0 for a game without capture requests.
static CAPTURES: AtomicUsize = AtomicUsize::new(0);
static CAPTURE_FIRST: AtomicUsize = AtomicUsize::new(0);
static CAPTURE_SLOTS: AtomicU32 = AtomicU32::new(0);

/// The value for [`COUNT_ANSWER`] and [`UNDRAWN_ANSWER`] if the game draws a skipped tick for a capture.
static FORCED_ANSWER: AtomicU32 = AtomicU32::new(0);

/// Nonzero if a capture made the game draw a tick that the plan did not. Read by [`take_forced_draw`].
static FORCED_DRAW: AtomicU32 = AtomicU32::new(0);

/// Sets where the game keeps its requests to capture pictures. This must be called before the game runs.
pub(super) fn arm(captures: Option<CaptureQueue>) {
    if let Some(queue) = captures {
        CAPTURE_FIRST.store(queue.first, Ordering::Relaxed);
        CAPTURE_SLOTS.store(queue.slots, Ordering::Relaxed);
        CAPTURES.store(queue.object.addr(), Ordering::Relaxed);
    }
}

/// Leaves answers for the game's reads of its frameskip setting based on the plan for the tick that starts now.
pub(super) fn leave_answers(drawing: Drawing) {
    // The game adds 1 for the drawn tick itself.
    let undrawn_before = |ticks: NonZero<_>| min(ticks.get() - 1, MAX_UNDRAWN);
    let (test, before) = match drawing {
        Drawing::LeftToGame => (NO_ANSWER, NO_ANSWER),
        Drawing::Drawn { ticks } => (DRAW, undrawn_before(ticks)),
        Drawing::Skipped { ticks } => {
            FORCED_ANSWER.store(undrawn_before(ticks), Ordering::Relaxed);
            (PASS, NO_ANSWER)
        }
    };
    TEST_ANSWER.store(test, Ordering::Relaxed);
    COUNT_ANSWER.store(before, Ordering::Relaxed);
    UNDRAWN_ANSWER.store(before, Ordering::Relaxed);
}

/// Whether a capture made the game draw the last tick even though the plan did not. Resets to `false` after being read.
pub(super) fn take_forced_draw() -> bool {
    FORCED_DRAW.swap(0, Ordering::Relaxed) != 0
}

/// Defines a thunk that replaces a read of the setting into a register by the frame counter (or by the drawing in th06).
/// The register gets the answer, which is then reset. Nothing else is changed, including the flags.
macro_rules! answer_thunk {
    ($name:ident, $reg:literal, $answer:ident) => {
        /// # Safety
        ///
        /// This must only be reached through [`FrameskipRead::site`] or [`undrawn_read_site`].
        #[unsafe(naked)]
        unsafe extern "custom" fn $name() {
            naked_asm!(
                concat!("mov ", $reg, ", {none}"),
                concat!("xchg ", $reg, ", dword ptr [{answer}]"),
                "ret",
                none = const NO_ANSWER,
                answer = sym $answer,
            )
        }
    };
}

/// Defines a thunk that replaces a read of the setting into a register by the draw test. The register gets the answer,
/// which is then reset. If a capture request is waiting, then the register gets [`DRAW`] instead. In that case,
/// [`FORCED_DRAW`] is set unless the tick was planned to be drawn, and a tick planned to be skipped also gets its other answers
/// (see [`FORCED_ANSWER`]).
///
/// Nothing else is changed except for the flags, which no supported game reads before setting them again.
macro_rules! test_thunk {
    ($name:ident, $reg:literal) => {
        /// # Safety
        ///
        /// This must only be reached through [`FrameskipRead::site`].
        #[unsafe(naked)]
        unsafe extern "custom" fn $name() {
            naked_asm!(
                concat!("mov ", $reg, ", {none}"),
                concat!("xchg ", $reg, ", dword ptr [{answer}]"),
                // The tick is planned to be drawn.
                concat!("cmp ", $reg, ", {draw}"),
                "je 9f",
                "push esi",
                "push edi",
                // Look for a request whose first word is not negative. The object may not exist yet.
                "mov esi, dword ptr [{captures}]",
                "test esi, esi",
                "jz 7f",
                "mov esi, dword ptr [esi]",
                "test esi, esi",
                "jz 7f",
                "add esi, dword ptr [{first}]",
                "mov edi, dword ptr [{slots}]",
                "3:",
                "test edi, edi",
                "jz 7f",
                "cmp dword ptr [esi], 0",
                "jge 5f",
                "add esi, {stride}",
                "dec edi",
                "jmp 3b",
                // There is a request, so the tick is drawn. If it was planned to be skipped, set its other answers.
                "5:",
                concat!("cmp ", $reg, ", {pass}"),
                "jne 6f",
                "mov esi, dword ptr [{forced_answer}]",
                "mov dword ptr [{count}], esi",
                "mov dword ptr [{undrawn}], esi",
                "6:",
                "mov dword ptr [{forced_draw}], 1",
                concat!("mov ", $reg, ", {draw}"),
                "pop edi",
                "pop esi",
                "ret",
                // There is no request.
                "7:",
                "pop edi",
                "pop esi",
                "9:",
                "ret",
                none = const NO_ANSWER,
                draw = const DRAW,
                pass = const PASS,
                stride = const CAPTURE_STRIDE,
                answer = sym TEST_ANSWER,
                captures = sym CAPTURES,
                first = sym CAPTURE_FIRST,
                slots = sym CAPTURE_SLOTS,
                forced_answer = sym FORCED_ANSWER,
                count = sym COUNT_ANSWER,
                undrawn = sym UNDRAWN_ANSWER,
                forced_draw = sym FORCED_DRAW,
            )
        }
    };
}

test_thunk!(test_into_eax, "eax");
test_thunk!(test_into_ecx, "ecx");
test_thunk!(test_into_edx, "edx");
answer_thunk!(count_into_eax, "eax", COUNT_ANSWER);
answer_thunk!(count_into_ecx, "ecx", COUNT_ANSWER);
answer_thunk!(count_into_edx, "edx", COUNT_ANSWER);
answer_thunk!(undrawn_into_edx, "edx", UNDRAWN_ANSWER);

#[cfg(test)]
pub(super) mod test_hooks {
    use super::{
        COUNT_ANSWER, DRAW, FORCED_ANSWER, NO_ANSWER, PASS, TEST_ANSWER, UNDRAWN_ANSWER, count_into_eax, test_into_eax,
    };
    use neopatch_policy::pacer::Drawing;
    use std::arch::asm;
    use std::num::NonZero;
    use std::sync::atomic::Ordering;

    /// The plan for drawing the current tick according to the answers. The answers are not reset.
    pub(in crate::pacing) fn planned() -> Drawing {
        let ticks = |undrawn| NonZero::<u32>::MIN.saturating_add(undrawn);
        match (
            TEST_ANSWER.load(Ordering::Relaxed),
            COUNT_ANSWER.load(Ordering::Relaxed),
            UNDRAWN_ANSWER.load(Ordering::Relaxed),
        ) {
            (NO_ANSWER, NO_ANSWER, NO_ANSWER) => Drawing::LeftToGame,
            (DRAW, undrawn, same) if undrawn == same => Drawing::Drawn { ticks: ticks(undrawn) },
            (PASS, NO_ANSWER, NO_ANSWER) => Drawing::Skipped {
                ticks: ticks(FORCED_ANSWER.load(Ordering::Relaxed)),
            },
            other => panic!("no plan leaves {other:x?}"),
        }
    }

    /// Whether the draw test makes the game draw the current tick. Resets the answer.
    pub(crate) fn test_read_draws() -> bool {
        let answer: u32;
        // SAFETY: The thunk has no arguments, returns in `eax`, and changes nothing but the flags.
        unsafe { asm!("call {thunk}", thunk = sym test_into_eax, out("eax") answer) };
        answer == DRAW
    }

    /// The number of undrawn ticks that the frame counter reads. Resets the answer.
    pub(crate) fn count_read() -> u32 {
        let answer;
        // SAFETY: The thunk has no arguments, returns in `eax`, and changes nothing but the flags.
        unsafe { asm!("call {thunk}", thunk = sym count_into_eax, out("eax") answer) };
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CAPTURE_FIRST, CAPTURE_SLOTS, CAPTURES, COUNT_ANSWER, DRAW, FORCED_ANSWER, FORCED_DRAW, Frameskip,
        FrameskipRead, NO_ANSWER, PASS, Register, TEST_ANSWER, UNDRAWN_ANSWER, test_into_eax, undrawn_read_site,
    };
    use crate::fnptr::exposed_addr;
    use crate::games::ALL;
    use neopatch_policy::x86::patch::{PatchSite, call_target};
    use std::arch::asm;
    use std::sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering};

    /// The initial values of `eax`, `ecx`, `edx`, `esi`, and `edi` in [`call_read_thunk`].
    const MARKS: [u32; 5] = [0xaaaa_aaaa, 0xcccc_cccc, 0xdddd_dddd, 0x5151_5151, 0xd1d1_d1d1];

    /// The thunk to call in [`call_read_thunk`] and the values of `esi` and `edi` after the call.
    static CALLEE: AtomicUsize = AtomicUsize::new(0);
    static LEFT_ESI: AtomicU32 = AtomicU32::new(0);
    static LEFT_EDI: AtomicU32 = AtomicU32::new(0);

    /// Calls the thunk at `thunk` with registers set to [`MARKS`]. Returns the registers' values after the call.
    fn call_read_thunk(thunk: usize) -> [u32; 5] {
        CALLEE.store(thunk, Ordering::Relaxed);
        let (eax, ecx, edx);
        // SAFETY: The thunk has no arguments, returns in a register, and leaves the stack unchanged.
        // `esi` and `edi` are restored before the block ends.
        unsafe {
            asm!(
                "push esi",
                "push edi",
                "mov esi, 0x51515151",
                "mov edi, 0xd1d1d1d1",
                "call dword ptr [{callee}]",
                "mov dword ptr [{left_esi}], esi",
                "mov dword ptr [{left_edi}], edi",
                "pop edi",
                "pop esi",
                callee = sym CALLEE,
                left_esi = sym LEFT_ESI,
                left_edi = sym LEFT_EDI,
                inout("eax") MARKS[0] => eax,
                inout("ecx") MARKS[1] => ecx,
                inout("edx") MARKS[2] => edx,
            );
        }
        [
            eax,
            ecx,
            edx,
            LEFT_ESI.load(Ordering::Relaxed),
            LEFT_EDI.load(Ordering::Relaxed),
        ]
    }

    /// The thunk called by the rewritten `site`.
    fn thunk_of(site: &PatchSite) -> usize {
        call_target(site.addr(), site.replacement()).unwrap()
    }

    /// Checks that the thunk at `thunk` gives each `answer` once in the register at index `register` of [`MARKS`]
    /// and changes no other register.
    fn check_read_thunk(thunk: usize, register: usize, answer: &AtomicU32) {
        let read = |expected| {
            let mut after = MARKS;
            after[register] = expected;
            assert_eq!(call_read_thunk(thunk), after);
        };
        read(0);
        for planned in [DRAW, PASS, 7] {
            answer.store(planned, Ordering::Relaxed);
            read(planned);
            assert_eq!(answer.load(Ordering::Relaxed), NO_ANSWER);
            read(0);
        }
    }

    #[test]
    fn read_thunk_answers() {
        const AT: usize = 0x0044_f1f9;
        const SETTING: usize = 0x004d_0eb6;

        // Each read and the index in `MARKS` of the register it loads.
        let reads = [
            (FrameskipRead::new(AT, Register::Eax), 0),
            (FrameskipRead::new(AT, Register::Ecx), 1),
            (FrameskipRead::new(AT, Register::Edx), 2),
            (FrameskipRead::cleared_al(AT), 0),
        ];
        for (read, register) in reads {
            let frameskip = Frameskip {
                setting: SETTING,
                test: read,
                count: read,
                captures: None,
            };
            let [test, count] = frameskip.sites().map(|site| thunk_of(site.patch()));
            check_read_thunk(test, register, &TEST_ANSWER);
            check_read_thunk(count, register, &COUNT_ANSWER);
        }

        let undrawn = thunk_of(&undrawn_read_site(AT, SETTING));
        check_read_thunk(undrawn, 2, &UNDRAWN_ANSWER);
    }

    #[test]
    fn drawing_with_capture_request() {
        // There are 3 requests starting at offset 0x10; i.e. their first words are at indices 4, 14, and 24.
        static OBJECT: [AtomicI32; 34] = [const { AtomicI32::new(-1) }; 34];
        static POINTER: AtomicUsize = AtomicUsize::new(0);

        CAPTURE_FIRST.store(0x10, Ordering::Relaxed);
        CAPTURE_SLOTS.store(3, Ordering::Relaxed);
        CAPTURES.store((&raw const POINTER).expose_provenance(), Ordering::Relaxed);
        FORCED_ANSWER.store(5, Ordering::Relaxed);
        let read = |planned| {
            TEST_ANSWER.store(planned, Ordering::Relaxed);
            let [eax, ecx, edx, esi, edi] = call_read_thunk(exposed_addr(test_into_eax));
            assert_eq!([ecx, edx, esi, edi], [MARKS[1], MARKS[2], MARKS[3], MARKS[4]]);
            assert_eq!(TEST_ANSWER.load(Ordering::Relaxed), NO_ANSWER);
            eax
        };
        let forced = || FORCED_DRAW.swap(0, Ordering::Relaxed) != 0;

        assert_eq!(read(PASS), PASS);
        POINTER.store(OBJECT.as_ptr().expose_provenance(), Ordering::Relaxed);
        assert_eq!(read(PASS), PASS);
        assert_eq!(read(NO_ANSWER), NO_ANSWER);
        assert!(!forced());

        for word in [4, 14, 24] {
            OBJECT[word].store(0x1e, Ordering::Relaxed);

            COUNT_ANSWER.store(NO_ANSWER, Ordering::Relaxed);
            UNDRAWN_ANSWER.store(NO_ANSWER, Ordering::Relaxed);
            assert_eq!(read(PASS), DRAW);
            assert_eq!(COUNT_ANSWER.load(Ordering::Relaxed), 5);
            assert_eq!(UNDRAWN_ANSWER.load(Ordering::Relaxed), 5);
            assert!(forced());

            COUNT_ANSWER.store(NO_ANSWER, Ordering::Relaxed);
            assert_eq!(read(NO_ANSWER), DRAW);
            assert_eq!(COUNT_ANSWER.load(Ordering::Relaxed), NO_ANSWER);
            assert!(forced());

            COUNT_ANSWER.store(3, Ordering::Relaxed);
            assert_eq!(read(DRAW), DRAW);
            assert_eq!(COUNT_ANSWER.load(Ordering::Relaxed), 3);
            assert!(!forced());

            OBJECT[word].store(-1, Ordering::Relaxed);
        }
        assert_eq!(read(PASS), PASS);
    }

    #[test]
    fn rebased_read_sites() {
        const SLIDE: usize = 0x0123_0000;

        let moved = |read: FrameskipRead| FrameskipRead { at: read.at + SLIDE, ..read };
        for descriptor in ALL {
            let here = descriptor.frameskip;
            let there = Frameskip {
                setting: here.setting + SLIDE,
                test: moved(here.test),
                count: moved(here.count),
                ..here
            };
            let rebased = here.sites().map(|site| *site.rebase(SLIDE).patch());
            assert_eq!(rebased, there.sites().map(|site| *site.patch()), "{}", descriptor.id);
        }
    }

    #[test]
    fn read_site_addresses() {
        // th12.5
        let frameskip = Frameskip {
            setting: 0x004d_0eb6,
            test: FrameskipRead::new(0x0044_f1f9, Register::Edx),
            count: FrameskipRead::new(0x0041_ae5c, Register::Ecx),
            captures: None,
        };
        let [test, count] = frameskip.sites();
        let (test, count) = (test.patch(), count.patch());
        assert_eq!(test.addr(), 0x0044_f1f9);
        assert_eq!(test.expected(), &[0x0f, 0xb6, 0x15, 0xb6, 0x0e, 0x4d, 0x00]);
        assert_eq!(count.addr(), 0x0041_ae5c);
        assert_eq!(count.expected(), &[0x0f, 0xb6, 0x0d, 0xb6, 0x0e, 0x4d, 0x00]);
    }
}
