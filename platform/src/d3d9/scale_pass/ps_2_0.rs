//! Tests of compliance with `ps_2_0` rules.

use crate::d3d9::shaders::{INTEGER_PS9, MAGNIFY_PS9, MINIFY_PS9};
use foldhash::fast::FixedState;
use std::collections::HashMap;
use std::iter::{from_fn as iter_from_fn, zip};
use windows::Win32::Graphics::Direct3D9::{
    D3DSHADER_INSTRUCTION_OPCODE_TYPE, D3DSIO_ADD, D3DSIO_DCL, D3DSIO_DEF, D3DSIO_END, D3DSIO_FRC, D3DSIO_MAD,
    D3DSIO_MOV, D3DSIO_MUL, D3DSIO_TEX,
};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Register {
    Temp(u32),
    Color(u32),
    Const(u32),
    Texture(u32),
    Output(u32),
    Sampler(u32),
    Other(u32),
}

impl Register {
    fn of(token: u32) -> Self {
        let number = token & 0x7ff;
        match ((token >> 28) & 7) | ((token >> 8) & 0x18) {
            0 => Self::Temp(number),
            1 => Self::Color(number),
            2 => Self::Const(number),
            3 => Self::Texture(number),
            8 => Self::Output(number),
            10 => Self::Sampler(number),
            _ => Self::Other(number),
        }
    }
}

/// The components that are declared or written by a token's register.
fn mask(token: u32) -> u32 {
    (token >> 16) & 0xf
}

/// The components of `source` that are read to write the components of `dst`.
fn read(source: u32, dst: u32) -> u32 {
    (0..4)
        .filter(|k| mask(dst) & (1 << k) != 0)
        .fold(0, |read, k| read | (1 << ((source >> (16 + 2 * k)) & 3)))
}

/// The opcode and parameters of each instruction in `tokens`.
fn instructions(mut tokens: &[u32]) -> impl Iterator<Item = (D3DSHADER_INSTRUCTION_OPCODE_TYPE, &[u32])> {
    iter_from_fn(move || {
        let (token, rest) = tokens.split_first()?;
        let opcode = D3DSHADER_INSTRUCTION_OPCODE_TYPE((token & 0xffff).cast_signed());
        let (params, rest) = rest.split_at(((token >> 24) & 0xf) as usize);
        tokens = rest;
        (opcode != D3DSIO_END).then_some((opcode, params))
    })
}

/// `ps_2_0` rules enforced by Direct3D on Windows but not checked by Wine.
///
/// According to Microsoft's assembly reference and the validator in its `d3dcompiler_47.dll`:
/// - `dcl` and `def` must come before other instructions and can only specify a register once
/// - Texture coordinate registers must be declared with a mask of `.x`, `.xy`, `.xyz`, or `.xyzw`
/// - Components of registers other than constants must be declared or written before they are read
/// - A source's swizzle must be `.xyzw`, `.yzxw`, `.zxyw`, `.wzyx`, or replicate one component
/// - An instruction can read at most 1 texture coordinate or color register, and 1 constant register at most twice
/// - `texld` must write a whole temporary register, take coordinates from a temporary or texture coordinate register,
///   and read a sampler, with no swizzle or modifier on either source
/// - `texld` can be at most a third-order dependent read. Its order is 1 above the highest order of the temporary registers
///   that it reads or overwrites, and arithmetic instructions never lower a register's order
/// - `oC0` must be written once, by a `mov` without a mask, swizzle, or source modifier
/// - `frc`, `texld`, and writes to `oC0` cannot use `_sat`
/// - A shader can have at most 64 arithmetic and 32 texture instructions, and only has the temporary registers r0 to r11
///
/// Only `mad`, the scaling shaders' opcodes, and writes to `oC0` are supported. Others have their own rules,
/// so they are reported even though Direct3D may accept them. `texld` is reported unless all 4 of its coordinates can be read,
/// but Direct3D only needs those that the sampler uses.
fn problems(tokens: &[u32]) -> Vec<String> {
    const SWIZZLES: [u32; 8] = [0xe4, 0x00, 0x55, 0xaa, 0xff, 0xc9, 0xd2, 0x1b];
    const IDENTITY: u32 = 0xe4;
    const SATURATE: u32 = 1 << 20;

    let [0xffff_0200, tokens @ ..] = tokens else {
        return vec!["not a ps_2_0 shader".to_owned()];
    };
    let mut problems = Vec::new();
    let (mut arithmetic, mut texture, mut outputs) = (0, 0, 0);
    // Each register's readable components and order of dependent reads.
    let mut registers = HashMap::<_, _, FixedState>::default();
    for (index, (opcode, params)) in instructions(tokens).enumerate() {
        let mut flag = |broken, rule| {
            if broken {
                problems.push(format!("instruction {index}: {rule}"));
            }
        };

        match opcode {
            D3DSIO_DCL | D3DSIO_DEF => {
                let token = if opcode == D3DSIO_DCL { params[1] } else { params[0] };
                let (register, mask) = (Register::of(token), mask(token));
                let gaps = matches!(register, Register::Texture(_)) && !(mask + 1).is_power_of_two();
                flag(gaps, "texture coordinate declaration with gaps in its mask");
                flag(arithmetic + texture > 0, "declaration after other instructions");
                let earlier = registers.insert(register, (mask, 0));
                flag(earlier.is_some(), "second declaration of a register");
                continue;
            }
            D3DSIO_MOV | D3DSIO_ADD | D3DSIO_MAD | D3DSIO_MUL | D3DSIO_FRC | D3DSIO_TEX => {}
            _ => {
                flag(true, "no rules for its opcode");
                return problems;
            }
        }

        let (dst, sources) = (params[0], &params[1..]);
        let target = Register::of(dst);
        let named: Vec<_> = sources.iter().map(|&source| Register::of(source)).collect();
        let samples = opcode == D3DSIO_TEX;
        let colors = target == Register::Output(0);
        // These instructions only take whole registers.
        let whole = samples || colors;
        texture += u32::from(samples);
        arithmetic += u32::from(!samples);
        outputs += u32::from(colors);

        let writable = matches!(target, Register::Temp(0..12)) || colors && opcode == D3DSIO_MOV;
        flag(!writable, "writes other than r0 to r11, or oC0 with mov");
        flag(whole && mask(dst) != 0xf, "writes only a part of its register");
        let unsaturated = whole || opcode == D3DSIO_FRC;
        flag(unsaturated && dst & SATURATE != 0, "cannot use _sat");

        for (position, (&source, name)) in zip(sources, &named).enumerate() {
            // The bits above the swizzle are the modifier.
            let changed = (source >> 16) & 0xfff != IDENTITY;
            let refused = !SWIZZLES.contains(&((source >> 16) & 0xff));
            flag(whole && changed || refused, "swizzle or modifier");
            let allowed = match (samples, position) {
                (true, 0) => matches!(name, Register::Temp(_) | Register::Texture(_)),
                (true, _) => matches!(name, Register::Sampler(_)),
                (false, _) => matches!(
                    name,
                    Register::Temp(_) | Register::Color(_) | Register::Const(_) | Register::Texture(_)
                ),
            };
            flag(!allowed, "reads the wrong type of register");
            let (readable, _) = registers.get(name).copied().unwrap_or_default();
            let unwritten = !matches!(name, Register::Const(_)) && read(source, dst) & !readable != 0;
            flag(allowed && unwritten, "reads an undeclared or unwritten register");
        }

        let differ = |names: &[_]| names.windows(2).any(|pair| pair[0] != pair[1]);
        let constants: Vec<_> = named.iter().filter(|name| matches!(name, Register::Const(_))).collect();
        let inputs: Vec<_> = named
            .iter()
            .filter(|name| matches!(name, Register::Color(_) | Register::Texture(_)))
            .collect();
        let excess = differ(&inputs) || differ(&constants) || constants.len() > 2;
        flag(excess, "reads too many inputs or constants");

        let order = named
            .iter()
            .chain([&target])
            .filter(|name| matches!(name, Register::Temp(_)))
            .filter_map(|name| registers.get(name))
            .map(|(_, order)| order + u32::from(samples))
            .max()
            .unwrap_or(0);
        flag(samples && order > 3, "dependent read above the third order");
        let (readable, highest) = registers.entry(target).or_default();
        *readable |= mask(dst);
        *highest = order;
    }
    if outputs != 1 {
        problems.push(format!("{outputs} writes to oC0"));
    }
    if arithmetic > 64 || texture > 32 {
        problems.push(format!("{arithmetic} arithmetic and {texture} texture instructions"));
    }
    problems
}

/// A shader that breaks no rules, as its instructions.
#[rustfmt::skip]
const VALID: [&[u32]; 11] = [
    &[0xffff0200],                                                 // ps_2_0
    &[0x0200001f, 0x80000000, 0xb00f0000],                         // dcl t0
    &[0x0200001f, 0x80000000, 0xb00f0001],                         // dcl t1
    &[0x0200001f, 0x80000000, 0x900f0000],                         // dcl v0
    &[0x0200001f, 0x90000000, 0xa00f0800],                         // dcl_2d s0
    &[0x04000004, 0x800f0000, 0xb0e40000, 0xa0e40002, 0xa0e40002], // mad r0, t0, c2, c2
    &[0x02000013, 0x80030001, 0x90e40000],                         // frc r1.xy, v0
    &[0x03000005, 0x80030001, 0x80e40001, 0xa0e40002],             // mul r1.xy, r1, c2
    &[0x03000042, 0x800f0000, 0x80e40000, 0xa0e40800],             // texld r0, r0, s0
    &[0x02000001, 0x800f0800, 0x80e40000],                         // mov oC0, r0
    &[0x0000ffff],
];

/// Checks that `tokens` breaks one rule, which is described by `expected`.
fn check_problem(name: &str, tokens: &[u32], expected: &str) {
    let problems = problems(tokens);
    assert!(
        problems.len() == 1 && problems[0].contains(expected),
        "{name}: {problems:#?}"
    );
}

#[test]
fn scaling_shaders() {
    for shader in [&INTEGER_PS9[..], &MAGNIFY_PS9, &MINIFY_PS9, &VALID.concat()] {
        let problems = problems(shader);
        assert!(problems.is_empty(), "{problems:#?}");
    }
}

#[test]
fn replaced_tokens() {
    // The changed instruction, its index in `VALID`, and the index and value of its new token.
    for (instruction, at, index, token, expected) in [
        ("ps_2_x", 0, 0, 0xffff0201, "not a ps_2_0 shader"),
        ("dcl t1.yz", 2, 2, 0xb0060001, "gaps"),
        ("dcl t0", 2, 2, 0xb00f0000, "second declaration"),
        ("mad r0.x, t0, c2, c2", 5, 1, 0x80010000, "unwritten"),
        ("mad r0, t2, c2, c2", 5, 2, 0xb0e40002, "undeclared"),
        ("mad r0, t0.zwxy, c2, c2", 5, 2, 0xb04e0000, "swizzle"),
        ("mad r0, c2, c2, c2", 5, 2, 0xa0e40002, "too many"),
        ("mad r0, t0, t1, c2", 5, 3, 0xb0e40001, "too many"),
        ("mad r0, t0, v0, c2", 5, 3, 0x90e40000, "too many"),
        ("mad r0, t0, c2, c3", 5, 4, 0xa0e40003, "too many"),
        ("mad r0, t0, c2, s0", 5, 4, 0xa0e40800, "wrong type"),
        ("rcp r1.xy, v0", 6, 0, 0x02000006, "no rules"),
        ("frc_sat r1.xy, v0", 6, 1, 0x80130001, "_sat"),
        ("mul r12.xy, r1, c2", 7, 1, 0x8003000c, "other than r0 to r11"),
        ("mul r1.xy, r1.z, c2", 7, 2, 0x80aa0001, "unwritten"),
        ("texld r0.xyz, r0, s0", 8, 1, 0x80070000, "only a part"),
        ("texld_sat r0, r0, s0", 8, 1, 0x801f0000, "_sat"),
        ("texld r0, r0.yzxw, s0", 8, 2, 0x80c90000, "swizzle"),
        ("texld r0, -r0, s0", 8, 2, 0x81e40000, "modifier"),
        ("texld r0, c2, s0", 8, 2, 0xa0e40002, "wrong type"),
        ("texld r0, r0, r0", 8, 3, 0x80e40000, "wrong type"),
        ("texld r0, r0, s1", 8, 3, 0xa0e40801, "undeclared"),
        ("frc oC0, r0", 9, 0, 0x02000013, "oC0 with mov"),
        ("mov r0, r0", 9, 1, 0x800f0000, "0 writes to oC0"),
        ("mov oC0.xyz, r0", 9, 1, 0x80070800, "only a part"),
        ("mov_sat oC0, r0", 9, 1, 0x801f0800, "_sat"),
        ("mov oC0, r0.x", 9, 2, 0x80000000, "swizzle"),
        ("mov oC0, -r0", 9, 2, 0x81e40000, "modifier"),
    ] {
        let mut shader = VALID.map(<[_]>::to_vec);
        shader[at][index] = token;
        check_problem(instruction, &shader.concat(), expected);
    }
}

#[test]
fn added_instructions() {
    let (before, after) = VALID.split_at(9);
    let texld = |to: u32, from| [0x03000042, 0x800f0000 + to, from, 0xa0e40800];
    for (name, instructions, expected) in [
        (
            "declaration",
            vec![0x0200001f, 0x80000000, 0xb00f0002],
            "after other instructions",
        ),
        (
            "mov oC0, r0",
            vec![0x02000001, 0x800f0800, 0x80e40000],
            "2 writes to oC0",
        ),
        // Each `texld` takes its coordinates from the one before.
        (
            "chain",
            [texld(2, 0x80e40000), texld(3, 0x80e40002), texld(4, 0x80e40003)].concat(),
            "third order",
        ),
        // Each `texld` overwrites the result of the one before.
        ("overwrites", texld(2, 0xb0e40000).repeat(5), "third order"),
        (
            "mov r2, t0",
            [0x02000001, 0x800f0002, 0xb0e40000].repeat(61),
            "65 arithmetic",
        ),
        (
            "texld",
            (0..32).flat_map(|k| texld(2 + k % 8, 0xb0e40000)).collect(),
            "33 texture",
        ),
    ] {
        check_problem(
            name,
            &[&before.concat(), &instructions[..], &after.concat()].concat(),
            expected,
        );
    }
}
