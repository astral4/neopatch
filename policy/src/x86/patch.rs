//! Byte patch sites in 32-bit x86 code.
//!
//! A site consists of an address, the exact bytes expected there, and what to overwrite them with.
//! The expected bytes distinguish a supported game build from an unsupported one.

/// The maximum length of a site in bytes.
pub const MAX_PATCH_LEN: usize = 24;

/// Length of a rel32 branch (opcode + `disp32`) and the offset of its `disp32`.
const REL32_LEN: usize = 5;
const REL32_OPERAND_AT: usize = 1;

const NOP: u8 = 0x90;

/// The opcode of a rel32 `call`.
const CALL_REL32: u8 = 0xe8;

/// The opcodes of `jmp rel8` and `jmp rel32`.
const JMP_REL8: u8 = 0xeb;
const JMP_REL32: u8 = 0xe9;

/// The opcodes of conditional jumps. A short jump is `7x rel8` and a near jump is `0F 8x rel32`, where `x` is the condition.
const JCC_SHORT: u8 = 0x70;
const JCC_NEAR: [u8; 2] = [0x0f, 0x80];
const CONDITION_BITS: u8 = 0x0f;

/// The opcode of `mov esi, imm32`.
const MOV_ESI_IMM32: u8 = 0xbe;

/// The opcodes and ModRM bytes of `call [disp32]` and `mov esi, [disp32]`.
const CALL_INDIRECT: [u8; 2] = [0xff, 0x15];
const MOV_ESI_INDIRECT: [u8; 2] = [0x8b, 0x35];

/// The length of one of these instructions and the offset of its `disp32`, which is an import's slot.
const SLOT_INSTRUCTION_LEN: usize = 6;
const SLOT_OPERAND_AT: usize = 2;

/// The opcode of `movzx r32, r/m8` and the ModRM byte for the operand `[disp32]`. The byte's `reg` field is the loaded register.
const MOVZX_R32_RM8: [u8; 2] = [0x0f, 0xb6];
const MODRM_DISP32: u8 = 0x05;

/// The length of a `movzx r32, [disp32]` and the offset of its `disp32`.
const BYTE_LOAD_LEN: usize = 7;
const BYTE_LOAD_OPERAND_AT: usize = 3;

/// `xor eax, eax` and the opcode of `mov al, [moffs32]`. This is th06's equivalent of the `movzx` into `eax`.
/// Its length and address offset are the same.
const CLEARED_AL_LOAD: [u8; 3] = [0x33, 0xc0, 0xa0];

/// A planned code edit. Addresses assume that the image is at its preferred base; use [`Self::rebase`] if it isn't.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PatchSite {
    addr: usize,
    /// The expected bytes, padded with zeros after the first `len`.
    expected: [u8; MAX_PATCH_LEN],
    /// The bytes to write, padded with zeros after the first `len`.
    replacement: [u8; MAX_PATCH_LEN],
    len: usize,
    /// The offset in `expected` of an absolute address in the game's image, which the loader relocates.
    absolute: Option<usize>,
    /// Whether the replacement starts with a rel32 `call` of a function in neopatch's own image.
    calls_hook: bool,
    name: &'static str,
}

impl PatchSite {
    /// A site that replaces `expected` with `replacement`.
    #[must_use]
    pub const fn replace<const N: usize>(
        addr: usize,
        expected: &[u8; N],
        replacement: &[u8; N],
        name: &'static str,
    ) -> Self {
        const { assert!(N >= 1, "a site expects at least one byte") };
        Self {
            addr,
            expected: padded(expected),
            replacement: padded(replacement),
            len: N,
            absolute: None,
            calls_hook: false,
            name,
        }
    }

    /// A site that replaces `expected` with NOPs.
    #[must_use]
    pub const fn nop<const N: usize>(addr: usize, expected: &[u8; N], name: &'static str) -> Self {
        Self::replace(addr, expected, &[NOP; N], name)
    }

    /// A site that replaces `call [slot]` with `replacement`.
    #[must_use]
    pub const fn replace_slot_call(
        addr: usize,
        slot: usize,
        replacement: &[u8; SLOT_INSTRUCTION_LEN],
        name: &'static str,
    ) -> Self {
        Self {
            absolute: Some(SLOT_OPERAND_AT),
            ..Self::replace(addr, &slot_instruction(CALL_INDIRECT, slot), replacement, name)
        }
    }

    /// A site that makes the conditional jump at the start of `expected` unconditional. The jump's target is unchanged.
    ///
    /// # Panics
    ///
    /// Panics if `expected` does not start with a conditional jump.
    #[must_use]
    pub const fn unconditional<const N: usize>(addr: usize, expected: &[u8; N], name: &'static str) -> Self {
        const { assert!(N >= 1, "a jump has an opcode") };
        let near = N >= 2 && expected[0] == JCC_NEAR[0] && expected[1] & !CONDITION_BITS == JCC_NEAR[1];
        let short = expected[0] & !CONDITION_BITS == JCC_SHORT;
        assert!(near || short, "an unconditional rewrite starts at a conditional jump");
        let mut replacement = *expected;
        if near {
            // The displacement stays valid because `nop; jmp rel32` is as long as `jcc rel32`.
            [replacement[0], replacement[1]] = [NOP, JMP_REL32];
        } else {
            replacement[0] = JMP_REL8;
        }
        Self::replace(addr, expected, &replacement, name)
    }

    /// A site that makes a call of an import call `hook` instead. `hook` must match the import's ABI.
    #[must_use]
    pub const fn import_call(addr: usize, call: ImportCall, hook: usize, name: &'static str) -> Self {
        match call {
            ImportCall::Slot(slot) => Self {
                absolute: Some(SLOT_OPERAND_AT),
                ..Self::call(addr, &slot_instruction(CALL_INDIRECT, slot), hook, name)
            },
            ImportCall::Stub(stub) => DirectCall { at: addr, callee: stub }.rewrite(hook, name),
        }
    }

    /// A site that calls `hook` instead of executing `expected`.
    const fn call<const N: usize>(addr: usize, expected: &[u8; N], hook: usize, name: &'static str) -> Self {
        const { assert!(N >= REL32_LEN, "rel32 branch needs at least 5 bytes") };
        let mut replacement = [NOP; N];
        let (branch, _) = replacement.split_at_mut(REL32_LEN);
        branch.copy_from_slice(&call_rel32(addr, hook));
        Self {
            calls_hook: true,
            ..Self::replace(addr, expected, &replacement, name)
        }
    }

    /// A site that calls `trampoline`, which must execute the displaced instructions and end in `ret`.
    /// These instructions must not use `esp` because the call's return address is on the stack while the trampoline runs.
    #[must_use]
    pub const fn splice<const N: usize>(
        addr: usize,
        expected: &[u8; N],
        trampoline: usize,
        name: &'static str,
    ) -> Self {
        Self::call(addr, expected, trampoline, name)
    }

    /// A site that makes a load of an import's slot (`mov esi, [slot]`) load `hook` instead. `hook` must match the import's ABI.
    #[must_use]
    pub const fn slot_load(addr: usize, slot: usize, hook: usize, name: &'static str) -> Self {
        let expected = slot_instruction(MOV_ESI_INDIRECT, slot);
        let [a, b, c, d] = addr32(hook);
        Self {
            absolute: Some(SLOT_OPERAND_AT),
            ..Self::replace(addr, &expected, &[MOV_ESI_IMM32, a, b, c, d, NOP], name)
        }
    }

    /// A site that makes `load` of the byte at `from` call `trampoline` instead.
    /// `trampoline` must leave the byte's replacement in the loaded register and end in `ret`.
    #[must_use]
    pub const fn byte_load(addr: usize, load: ByteLoad, from: usize, trampoline: usize, name: &'static str) -> Self {
        let opcode = match load {
            ByteLoad::Movzx(register) => [
                MOVZX_R32_RM8[0],
                MOVZX_R32_RM8[1],
                MODRM_DISP32 | (register.number() << 3),
            ],
            ByteLoad::ClearedAl => CLEARED_AL_LOAD,
        };
        let mut expected = [0; BYTE_LOAD_LEN];
        let (start, operand) = expected.split_at_mut(BYTE_LOAD_OPERAND_AT);
        start.copy_from_slice(&opcode);
        operand.copy_from_slice(&addr32(from));
        Self {
            absolute: Some(BYTE_LOAD_OPERAND_AT),
            ..Self::splice(addr, &expected, trampoline, name)
        }
    }

    /// The site in an image loaded `slide` bytes from its preferred base. This moves the site's address and any absolute address
    /// in the expected bytes, which the loader relocates. The hook is unchanged since it is in neopatch's own image.
    #[must_use]
    pub const fn rebase(mut self, slide: usize) -> Self {
        self.addr = self.addr.wrapping_add(slide);
        if let Some(at) = self.absolute {
            add_at(&mut self.expected, at, slide);
        }
        if self.calls_hook {
            add_at(&mut self.replacement, REL32_OPERAND_AT, slide.wrapping_neg());
        }
        self
    }

    #[must_use]
    pub const fn addr(&self) -> usize {
        self.addr
    }

    /// The bytes expected at the site before it is patched.
    #[must_use]
    pub const fn expected(&self) -> &[u8] {
        self.expected.split_at(self.len).0
    }

    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// The bytes to write at the site.
    #[must_use]
    pub const fn replacement(&self) -> &[u8] {
        self.replacement.split_at(self.len).0
    }
}

/// A register loaded by a patched instruction.
#[derive(Clone, Copy)]
pub enum Register {
    Eax,
    Ecx,
    Edx,
}

impl Register {
    /// The register's number in a ModRM byte.
    const fn number(self) -> u8 {
        match self {
            Self::Eax => 0,
            Self::Ecx => 1,
            Self::Edx => 2,
        }
    }
}

/// A load of a byte at a fixed address into a whole register.
#[derive(Clone, Copy)]
pub enum ByteLoad {
    /// `movzx reg, byte [addr]`.
    Movzx(Register),
    /// `xor eax, eax; mov al, [addr]`. Nothing may jump to the second instruction.
    ClearedAl,
}

impl ByteLoad {
    /// The loaded register.
    #[must_use]
    pub const fn register(self) -> Register {
        match self {
            Self::Movzx(register) => register,
            Self::ClearedAl => Register::Eax,
        }
    }
}

/// How a game's code calls an import. Addresses assume that the image is at its preferred base.
#[derive(Clone, Copy)]
pub enum ImportCall {
    /// `call [slot]`, where the address is that of the import's slot.
    Slot(usize),
    /// `call stub`, where the address is that of a stub that jumps to the import (`jmp [slot]`).
    Stub(usize),
}

/// A direct call (`E8 disp32`) at `at` to `callee`. Addresses assume that the image is at its preferred base.
#[derive(Clone, Copy)]
pub struct DirectCall {
    pub at: usize,
    pub callee: usize,
}

impl DirectCall {
    /// A site that makes this call `hook` instead.
    #[must_use]
    pub const fn rewrite(self, hook: usize, name: &'static str) -> PatchSite {
        PatchSite::call(self.at, &call_rel32(self.at, self.callee), hook, name)
    }

    /// A site that removes this call. The callee must not pop stack arguments or return a value that the game uses.
    #[must_use]
    pub const fn skip(self, name: &'static str) -> PatchSite {
        PatchSite::nop(self.at, &call_rel32(self.at, self.callee), name)
    }
}

/// The bytes of a rel32 `call` at `from` to `to`.
const fn call_rel32(from: usize, to: usize) -> [u8; REL32_LEN] {
    let [a, b, c, d] = rel32(from, to);
    [CALL_REL32, a, b, c, d]
}

/// Adds `value` to the 32-bit operand at the offset `at` of `bytes`.
#[expect(clippy::cast_possible_truncation)]
const fn add_at(bytes: &mut [u8; MAX_PATCH_LEN], at: usize, value: usize) {
    let operand = u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]] = operand.wrapping_add(value as u32).to_le_bytes();
}

/// The bytes of the instruction that starts with `start` and has the operand `[slot]`.
const fn slot_instruction(start: [u8; SLOT_OPERAND_AT], slot: usize) -> [u8; SLOT_INSTRUCTION_LEN] {
    let ([opcode, modrm], [a, b, c, d]) = (start, addr32(slot));
    [opcode, modrm, a, b, c, d]
}

/// `bytes` padded with zeros to the length of a site's buffer.
const fn padded<const N: usize>(bytes: &[u8; N]) -> [u8; MAX_PATCH_LEN] {
    const { assert!(N <= MAX_PATCH_LEN, "patch length exceeds MAX_PATCH_LEN") };
    let mut out = [0; MAX_PATCH_LEN];
    out.split_at_mut(N).0.copy_from_slice(bytes);
    out
}

/// The `disp32` of a rel32 branch at `from` to `to`.
#[expect(clippy::cast_possible_truncation)]
const fn rel32(from: usize, to: usize) -> [u8; 4] {
    let next = (from as u32).wrapping_add(REL32_LEN as u32);
    (to as u32).wrapping_sub(next).to_le_bytes()
}

/// The 4 bytes that represent `addr` in an instruction.
#[must_use]
#[expect(clippy::cast_possible_truncation)]
pub const fn addr32(addr: usize) -> [u8; 4] {
    (addr as u32).to_le_bytes()
}

/// The target of the direct call at `from` that `code` starts with. Returns `None` if `code` starts with another instruction.
#[must_use]
#[expect(clippy::cast_possible_truncation)]
pub fn call_target(from: usize, code: &[u8]) -> Option<usize> {
    let &[CALL_REL32, a, b, c, d, ..] = code else {
        return None;
    };
    let next = (from as u32).wrapping_add(REL32_LEN as u32);
    Some(next.wrapping_add(u32::from_le_bytes([a, b, c, d])) as usize)
}

#[cfg(test)]
mod tests {
    use super::{ByteLoad, DirectCall, ImportCall, NOP, PatchSite, Register, call_rel32, call_target, rel32};

    const HOOK: usize = 0x1000_2000;
    const SLIDE: usize = 0x0123_0000;

    /// The function called by the replacement of `site`.
    fn called(site: &PatchSite) -> usize {
        call_target(site.addr(), site.replacement()).unwrap()
    }

    #[test]
    fn replace_and_nop() {
        let site = PatchSite::replace(0x0047_27de, &[0x72, 0x08], &[0xeb, 0x4a], "skip");
        assert_eq!(site.replacement(), &[0xeb, 0x4a]);
        assert_eq!(site.expected(), &[0x72, 0x08]);

        let nop = PatchSite::nop(0x0047_354c, &[0x0f, 0x95, 0xc0], "ignore choice");
        assert_eq!(nop.replacement(), &[NOP, NOP, NOP]);
    }

    #[test]
    fn import_call_encoding() {
        // th15: `call [0x4be2b0]`
        let slot = PatchSite::import_call(0x0047_158c, ImportCall::Slot(0x004b_e2b0), HOOK, "slot");
        assert_eq!(slot.expected(), &[0xff, 0x15, 0xb0, 0xe2, 0x4b, 0x00]);
        assert_eq!(slot.replacement(), &[0xe8, 0x6f, 0x0a, 0xb9, 0x0f, NOP]);
        assert_eq!(called(&slot), HOOK);

        // th10: two calls of the stub at 0x452176
        let stub = |addr| PatchSite::import_call(addr, ImportCall::Stub(0x0045_2176), HOOK, "stub");
        assert_eq!(stub(0x0043_8bc3).expected(), &[0xe8, 0xae, 0x95, 0x01, 0x00]);
        assert_eq!(stub(0x0043_9702).expected(), &[0xe8, 0x6f, 0x8a, 0x01, 0x00]);
        assert_eq!(called(&stub(0x0043_8bc3)), HOOK);
    }

    #[test]
    fn skipped_call() {
        // th18
        let site = DirectCall { at: 0x0047_174d, callee: 0x0047_4850 }.skip("skip");
        for site in [site, site.rebase(SLIDE)] {
            assert_eq!(site.expected(), &[0xe8, 0xfe, 0x30, 0x00, 0x00]);
            assert_eq!(site.replacement(), &[NOP; 5]);
        }
    }

    #[test]
    fn rel32_round_trip() {
        assert_eq!(rel32(0x1000, 0x0800), [0xfb, 0xf7, 0xff, 0xff]);
        assert_eq!(call_target(0x1000, &call_rel32(0x1000, 0x0800)), Some(0x0800));
        assert_eq!(call_target(0x0047_158c, &call_rel32(0x0047_158c, HOOK)), Some(HOOK));
        assert_eq!(call_target(0x1000, &[NOP; 5]), None);
    }

    #[test]
    fn slot_load_encoding() {
        // th16.5: `mov esi, [0x49625c]`
        let load = PatchSite::slot_load(0x0045_fbae, 0x0049_625c, HOOK, "joyGetPosEx");
        assert_eq!(load.expected(), &[0x8b, 0x35, 0x5c, 0x62, 0x49, 0x00]);
        for site in [load, load.rebase(SLIDE)] {
            assert_eq!(site.replacement(), &[0xbe, 0x00, 0x20, 0x00, 0x10, NOP]);
        }
    }

    #[test]
    fn rebase_without_absolute_address() {
        let site = PatchSite::call(0x0040_1000, &[0; 5], HOOK, "x").rebase(0x10_0000);
        assert_eq!(site.addr(), 0x0050_1000);
        assert_eq!(site.expected(), &[0; 5]);
        assert_eq!(called(&site), HOOK);
        assert_eq!(site.name(), "x");

        let skip = PatchSite::replace(0x0047_27de, &[0x72, 0x08], &[0xeb, 0x4a], "skip");
        assert_eq!(skip.rebase(0x10_0000).expected(), &[0x72, 0x08]);

        // `mov [esi + 0x9c], eax`
        let store = [0x89, 0x86, 0x9c, 0x00, 0x00, 0x00];
        let splice = PatchSite::splice(0x0040_7a1b, &store, HOOK, "splice");
        assert_eq!(splice.rebase(0x10_0000).expected(), &store);
    }

    #[test]
    fn rebase_with_import_slot() {
        // th20: `call [0x56c298]`
        let call = PatchSite::import_call(0x0041_cecf, ImportCall::Slot(0x0056_c298), HOOK, "call");
        assert_eq!(call.rebase(0), call);
        let moved = call.rebase(SLIDE);
        assert_eq!(moved.addr(), 0x0164_cecf);
        assert_eq!(moved.expected(), &[0xff, 0x15, 0x98, 0xc2, 0x79, 0x01]);
        assert_eq!(called(&moved), HOOK);

        // The slide wraps if the image is loaded below its preferred base.
        let down = call.rebase(0x0001_0000_usize.wrapping_sub(0x0040_0000));
        assert_eq!(down.addr(), 0x0002_cecf);
        assert_eq!(down.expected(), &[0xff, 0x15, 0x98, 0xc2, 0x17, 0x00]);

        // th19: `mov esi, [0x57b2d0]`
        let load = PatchSite::slot_load(0x004b_7252, 0x0057_b2d0, HOOK, "load").rebase(SLIDE);
        assert_eq!(load.expected(), &[0x8b, 0x35, 0xd0, 0xb2, 0x7a, 0x01]);
        assert_eq!(load.replacement()[0], 0xbe);

        // th19: `call [0x57b298]`
        let replaced = PatchSite::replace_slot_call(
            0x004b_6a88,
            0x0057_b298,
            &[0x83, 0xc4, 0x1c, 0x90, 0x90, 0x90],
            "replaced",
        );
        assert_eq!(replaced.rebase(SLIDE).expected(), &[0xff, 0x15, 0x98, 0xb2, 0x7a, 0x01]);
    }

    #[test]
    fn byte_load_encoding_and_rebase() {
        // th20: `movzx eax, byte [0x5c4f84]`
        let eax = PatchSite::byte_load(0x0041_9f35, ByteLoad::Movzx(Register::Eax), 0x005c_4f84, HOOK, "read");
        assert_eq!(eax.expected(), &[0x0f, 0xb6, 0x05, 0x84, 0x4f, 0x5c, 0x00]);
        assert_eq!(called(&eax), HOOK);
        let moved = eax.rebase(SLIDE);
        assert_eq!(moved.addr(), 0x0164_9f35);
        assert_eq!(moved.expected(), &[0x0f, 0xb6, 0x05, 0x84, 0x4f, 0x7f, 0x01]);

        // th12.5: `movzx ecx, byte [0x4d0eb6]`
        let ecx = PatchSite::byte_load(0x0041_ae5c, ByteLoad::Movzx(Register::Ecx), 0x004d_0eb6, HOOK, "read");
        assert_eq!(ecx.expected(), &[0x0f, 0xb6, 0x0d, 0xb6, 0x0e, 0x4d, 0x00]);

        // th12.5: `movzx edx, byte [0x4d0eb6]`
        let edx = PatchSite::byte_load(0x0044_f1f9, ByteLoad::Movzx(Register::Edx), 0x004d_0eb6, HOOK, "read");
        assert_eq!(edx.expected(), &[0x0f, 0xb6, 0x15, 0xb6, 0x0e, 0x4d, 0x00]);
        assert_eq!(
            edx.rebase(SLIDE).expected(),
            &[0x0f, 0xb6, 0x15, 0xb6, 0x0e, 0x70, 0x01]
        );

        // th06: `xor eax, eax; mov al, [0x6c6e4b]`
        let al = PatchSite::byte_load(0x0042_0709, ByteLoad::ClearedAl, 0x006c_6e4b, HOOK, "read");
        assert_eq!(al.expected(), &[0x33, 0xc0, 0xa0, 0x4b, 0x6e, 0x6c, 0x00]);
        assert_eq!(al.rebase(SLIDE).expected(), &[0x33, 0xc0, 0xa0, 0x4b, 0x6e, 0x8f, 0x01]);

        // `movzx eax, byte [esi + 0x5c4f84]`
        let indirect = [0x0f, 0xb6, 0x86, 0x84, 0x4f, 0x5c, 0x00];
        let site = PatchSite::splice(0x0041_9f35, &indirect, HOOK, "read");
        assert_eq!(site.rebase(SLIDE).expected(), &indirect);
    }

    #[test]
    fn direct_call_rewrite() {
        let expected = |at, callee| DirectCall { at, callee }.rewrite(HOOK, "call").expected().to_vec();

        // th15: forward
        assert_eq!(expected(0x0047_1ab7, 0x0047_2790), [0xe8, 0xd4, 0x0c, 0x00, 0x00]);
        // th20: backward
        assert_eq!(expected(0x0041_eba3, 0x0041_9de0), [0xe8, 0x38, 0xb2, 0xff, 0xff]);
        // The displacement wraps at 32 bits.
        assert_eq!(expected(0xffff_fff0, 0x0000_0015), [0xe8, 0x20, 0x00, 0x00, 0x00]);
        assert_eq!(expected(0x0000_0010, 0xffff_fff5), [0xe8, 0xe0, 0xff, 0xff, 0xff]);

        assert_eq!(
            DirectCall { at: 0x0047_1ab7, callee: 0x0047_2790 }.rewrite(HOOK, "call"),
            PatchSite::call(0x0047_1ab7, &[0xe8, 0xd4, 0x0c, 0x00, 0x00], HOOK, "call")
        );
    }

    #[test]
    fn unconditional_jump_encoding() {
        let short = const { PatchSite::unconditional(0x0045_9f72, &[0x74, 0x0c], "short") };
        assert_eq!(short.replacement(), &[0xeb, 0x0c]);
        let short_opcode = const { PatchSite::unconditional(0x0045_9ae9, &[0x75], "short opcode") };
        assert_eq!(short_opcode.replacement(), &[0xeb]);

        let near = PatchSite::unconditional(0x0042_dc64, &[0x0f, 0x85, 0x0d, 0x01, 0x00, 0x00], "near");
        assert_eq!(near.replacement(), &[NOP, 0xe9, 0x0d, 0x01, 0x00, 0x00]);
        let near_opcode = const { PatchSite::unconditional(0x0045_a4bf, &[0x0f, 0x84], "near opcode") };
        assert_eq!(near_opcode.replacement(), &[NOP, 0xe9]);
    }

    #[test]
    #[should_panic(expected = "starts at a conditional jump")]
    fn unconditional_rewrite_of_unconditional_jump() {
        _ = PatchSite::unconditional(0x0045_9b1a, &[0xeb, 0x0c], "already unconditional");
    }
}
