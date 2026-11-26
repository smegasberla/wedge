//! AArch64 (ARM64) backend.
//!
//! All instructions are fixed-width 32-bit words. The backend implements:
//!
//! * `add`/`sub`/`adds`/`subs` in both immediate (with `lsl #12`) and shifted
//!   register forms, plus the `cmp`/`cmn` aliases.
//! * `and`/`orr`/`eor`/`ands` with shifted registers and with bitmask
//!   immediates (the N:immr:imms encoding), plus `tst`/`mov`/`mvn`/`neg`.
//! * `movz`/`movn`/`movk` and the `mov Xd, #imm` pseudo-instruction, which
//!   selects the same encoding sequence GNU `as` does.
//! * `ldr`/`str`/`ldrb`/`strb`/`ldrh`/`strh`/`ldrsw` in unsigned-offset,
//!   signed-offset (LDUR/STUR), pre-index, post-index, register-offset and
//!   literal forms; `ldp`/`stp` for the prologue shapes.
//! * `b`, `bl`, `b.cond`, `cbz`/`cbnz`, `tbz`/`tbnz`, `ret`, `br`, `blr`.
//! * `mul`/`madd`/`msub`, `sdiv`/`udiv`, `lsl`/`lsr`/`asr`, `adr`/`adrp`,
//!   `svc`, `nop`.

use crate::ast::{Expr, ExprKind, ModKind, Operand, ParsedInsn, Writeback};
use crate::diag::{Code, Diagnostic};
use crate::lexer::LexConfig;
use crate::limits::Limits;
use crate::source::Span;
use crate::target::{put_field, EncodeCtx, Encoded, RegClass, RegInfo, RelocKind, Target};

pub struct AArch64Backend;

#[allow(non_upper_case_globals)]
pub static AArch64: AArch64Backend = AArch64Backend;

pub fn parse_reg(name: &str) -> Option<RegInfo> {
    // Stack pointer and zero register share encoding 31 but differ in meaning,
    // so they are matched by name before the generic `x`/`w` forms.
    match name {
        "sp" => return Some(RegInfo { num: 31, size: 8, class: RegClass::Special }),
        "wsp" => return Some(RegInfo { num: 31, size: 4, class: RegClass::Special }),
        "xzr" => return Some(RegInfo { num: 31, size: 8, class: RegClass::Special }),
        "wzr" => return Some(RegInfo { num: 31, size: 4, class: RegClass::Special }),
        "lr" => return Some(RegInfo { num: 30, size: 8, class: RegClass::Gpr }),
        "fp" => return Some(RegInfo { num: 29, size: 8, class: RegClass::Gpr }),
        _ => {}
    }
    // Scalar floating-point and vector registers.
    let (size, rest, class) = if let Some(r) = name.strip_prefix('s') {
        (4u8, r, RegClass::Fp)
    } else if let Some(r) = name.strip_prefix('d') {
        (8u8, r, RegClass::Fp)
    } else if let Some(r) = name.strip_prefix('h') {
        (2u8, r, RegClass::Fp)
    } else if let Some(r) = name.strip_prefix('q') {
        (16u8, r, RegClass::Vector)
    } else if let Some(r) = name.strip_prefix('v') {
        (0u8, r, RegClass::Vector)
    } else if let Some(r) = name.strip_prefix('x') {
        (8u8, r, RegClass::Gpr)
    } else if let Some(r) = name.strip_prefix('w') {
        (4u8, r, RegClass::Gpr)
    } else {
        return None;
    };
    // Vector registers may carry a shape suffix such as `.4s`.
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let num: u8 = digits.parse().ok()?;
    if num > 31 || (class == RegClass::Gpr && num > 30) {
        return None;
    }
    Some(RegInfo { num, size, class })
}

impl Target for AArch64Backend {
    fn arch(&self) -> crate::target::Arch {
        crate::target::Arch::AArch64
    }

    fn elf_machine(&self) -> u16 {
        183 // EM_AARCH64
    }

    fn lex_config(&self, limits: &Limits) -> LexConfig {
        LexConfig {
            line_comments: &["//", "@"],
            hash_immediate: true,
            char_consts: false,
            max_line_len: limits.max_line_len,
            max_tokens: limits.max_tokens,
        }
    }

    fn word_size(&self) -> u8 {
        4
    }

    fn insn_align(&self) -> u64 {
        4
    }

    fn parse_reg(&self, name: &str) -> Option<RegInfo> {
        parse_reg(name)
    }

    fn encode(&self, ctx: &EncodeCtx<'_>, insn: &ParsedInsn) -> Result<Encoded, Diagnostic> {
        encode(ctx, insn)
    }

    fn reloc_type(&self, kind: RelocKind) -> Option<u32> {
        Some(match kind {
            RelocKind::A64Abs64 => 257,      // R_AARCH64_ABS64
            RelocKind::A64Abs32 => 258,      // R_AARCH64_ABS32
            RelocKind::A64Jump26 => 282,     // R_AARCH64_JUMP26
            RelocKind::A64Call26 => 283,     // R_AARCH64_CALL26
            RelocKind::A64AdrPrelPgHi21 => 275, // R_AARCH64_ADR_PREL_PG_HI21
            RelocKind::A64AddAbsLo12Nc => 277,  // R_AARCH64_ADD_ABS_LO12_NC
            RelocKind::A64Ldst8AbsLo12Nc => 278,
            RelocKind::A64Ldst16AbsLo12Nc => 284,
            RelocKind::A64Ldst32AbsLo12Nc => 285,
            RelocKind::A64Ldst64AbsLo12Nc => 286,
            RelocKind::A64Ldst128AbsLo12Nc => 299,
            RelocKind::A64CondBr19 => 280, // R_AARCH64_CONDBR19
            RelocKind::A64AdrPrelLo21 => 274, // R_AARCH64_ADR_PREL_LO21
            RelocKind::A64LdPrelLo19 => 273, // R_AARCH64_LD_PREL_LO19
            _ => return None,
        })
    }

    fn data_reloc(&self, bits: u32) -> Option<RelocKind> {
        match bits {
            64 => Some(RelocKind::A64Abs64),
            32 => Some(RelocKind::A64Abs32),
            _ => None,
        }
    }

    fn code_padding(&self, count: usize) -> Vec<u8> {
        // GNU `as` zero-fills the sub-instruction remainder first, then emits
        // as many NOPs (0xD503201F) as fit.
        let mut out = Vec::with_capacity(count);
        let nop = 0xD503201Fu32.to_le_bytes();
        for _ in 0..(count % 4) {
            out.push(0);
        }
        while out.len() + 4 <= count {
            out.extend_from_slice(&nop);
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Operand helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Gpr {
    num: u8,
    size: u8,
    is_sp: bool,
}

impl Gpr {
    fn is_64(self) -> bool {
        self.size == 8
    }
}

fn gpr(op: &Operand) -> Option<Gpr> {
    let name = match op {
        Operand::Reg(n) => n.as_str(),
        _ => return None,
    };
    let info = parse_reg(name)?;
    Some(Gpr {
        num: info.num,
        size: info.size,
        is_sp: matches!(name, "sp" | "wsp"),
    })
}

fn need_gpr(ctx: &EncodeCtx<'_>, op: &Operand, span: Span) -> Result<Gpr, Diagnostic> {
    gpr(op).ok_or_else(|| {
        ctx.err(
            Code::OPERAND_TYPE,
            span,
            format!("expected a general-purpose register, found {}", op.describe()),
        )
    })
}

fn imm_expr<'a>(op: &'a Operand) -> Option<&'a Expr> {
    match op {
        Operand::Expr(e) => Some(e),
        _ => None,
    }
}

fn word(w: u32) -> Encoded {
    Encoded::with_bytes(w.to_le_bytes().to_vec())
}

fn imm_value(ctx: &EncodeCtx<'_>, e: &Expr) -> Result<i128, Diagnostic> {
    ctx.require_abs(e)
}

fn shift_keyword(op: &Operand) -> Option<&str> {
    match op {
        Operand::Modifier(m) => Some(m.as_str()),
        _ => None,
    }
}

fn shift_type_name(s: &str) -> Option<u32> {
    Some(match s {
        "lsl" => 0,
        "lsr" => 1,
        "asr" => 2,
        "ror" => 3,
        _ => return None,
    })
}

/// Parse `{, lsl #n}` at `idx`. Returns `(type, amount)`.
fn parse_shift(
    ctx: &EncodeCtx<'_>,
    ops: &[Operand],
    idx: usize,
    span: Span,
) -> Result<(u32, u32), Diagnostic> {
    if ops.len() <= idx {
        return Ok((0, 0));
    }
    match shift_keyword(&ops[idx]) {
        Some(name) => {
            let ty = shift_type_name(name).ok_or_else(|| {
                ctx.err(Code::BAD_SHIFT, span, format!("invalid shift `{}`", name))
            })?;
            let amount = match ops.get(idx + 1).and_then(imm_expr) {
                Some(e) => imm_value(ctx, e)?,
                None => 0,
            };
            if !(0..64).contains(&amount) {
                return Err(ctx.err(
                    Code::BAD_SHIFT,
                    span,
                    format!("shift amount {} is out of range (0..63)", amount),
                ));
            }
            Ok((ty, amount as u32))
        }
        None => Err(ctx.err(
            Code::UNEXPECTED_TOKEN,
            span,
            "expected a shift such as `lsl #3`",
        )),
    }
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------


// ---------------------------------------------------------------------------
// Advanced SIMD (NEON) vector arithmetic
// ---------------------------------------------------------------------------

/// Split an Advanced SIMD register name into `(number, Q, element size code)`.
///
/// The size code is the encoding's `size` field: 0 = byte, 1 = halfword,
/// 2 = word, 3 = doubleword. `Q` selects the wide arrangement (`.16b`, `.8h`,
/// `.4s`, `.2d`) over the narrow one (`.8b`, `.4h`, `.2s`, `.1d`).
fn vec_shape(name: &str) -> Option<(u8, u32, u32)> {
    let rest = name.strip_prefix('v')?;
    let dot = rest.find('.')?;
    let num: u8 = rest[..dot].parse().ok()?;
    if num > 31 {
        return None;
    }
    let shape = &rest[dot + 1..];
    if shape.len() < 2 {
        return None;
    }
    let (lanes, elem) = shape.split_at(shape.len() - 1);
    let lanes: u32 = lanes.parse().ok()?;
    let (q, size) = match (lanes, elem) {
        (8, "b") => (0, 0),
        (16, "b") => (1, 0),
        (4, "h") => (0, 1),
        (8, "h") => (1, 1),
        (2, "s") => (0, 2),
        (4, "s") => (1, 2),
        (1, "d") => (0, 3),
        (2, "d") => (1, 3),
        _ => return None,
    };
    Some((num, q, size))
}

/// Encode the Advanced SIMD three-same and two-register forms. Returns `None`
/// when the mnemonic or the operand shape does not belong to this family, so
/// the scalar encoders still see their own instructions.
fn encode_vector(ctx: &EncodeCtx<'_>, insn: &ParsedInsn) -> Result<Option<Encoded>, Diagnostic> {
    let m = insn.mnemonic.as_str();
    let sp = insn.span;
    let two_reg = matches!(m, "fabs" | "fneg");
    let base = match m {
        "add" => 0x0E208400u32,
        "sub" => 0x2E208400,
        "mul" => 0x0E209C00,
        "and" => 0x0E201C00,
        "orr" => 0x0EA01C00,
        "eor" => 0x2E201C00,
        "fadd" => 0x0E20D400,
        "fsub" => 0x0EA0D400,
        "fmul" => 0x2E20DC00,
        "fdiv" => 0x2E20FC00,
        "fmax" => 0x0E20F400,
        "fmin" => 0x0EA0F400,
        "fabs" => 0x0EA0F800,
        "fneg" => 0x2EA0F800,
        _ => return Ok(None),
    };
    // Scalar forms such as `fabs d0, d1` are handled by the scalar encoder.
    let Some(Operand::Reg(first)) = insn.operands.first() else {
        return Ok(None);
    };
    let Some((_, q, size)) = vec_shape(first) else {
        return Ok(None);
    };
    let is_fp = m.starts_with('f');
    let lanes = if two_reg { 2 } else { 3 };
    if insn.operands.len() != lanes {
        return Err(expect_ops(ctx, insn, lanes));
    }
    let mut nums = [0u8; 3];
    for (i, op) in insn.operands.iter().enumerate() {
        let Operand::Reg(name) = op else {
            return Err(ctx.err(
                Code::OPERAND_TYPE,
                sp,
                format!("`{}` needs vector registers", m),
            ));
        };
        let Some((num, q2, size2)) = vec_shape(name) else {
            return Err(ctx.err(
                Code::OPERAND_TYPE,
                sp,
                format!("`{}` needs a shaped vector register such as `v0.4s`", m),
            ));
        };
        if (q2, size2) != (q, size) {
            return Err(ctx.err(
                Code::OPERAND_TYPE,
                sp,
                "all vector operands must have the same arrangement",
            ));
        }
        nums[i] = num;
    }
    let shape_ok = match m {
        "and" | "orr" | "eor" => size == 0,
        "mul" => size <= 2,
        _ if is_fp => size >= 2 && (size != 3 || q == 1),
        // `add` and `sub` cover every integer arrangement except `.1d`.
        _ => size != 3 || q == 1,
    };
    if !shape_ok {
        return Err(ctx.err(
            Code::UNSUPPORTED,
            sp,
            format!("`{}` does not support that vector arrangement", m),
        ));
    }
    // Floating-point arrangements encode their size in one bit: `.2s`/`.4s` are
    // single precision and `.1d`/`.2d` are double.
    let size_bits = if is_fp { size - 2 } else { size };
    let mut w = base | (q << 30) | (size_bits << 22);
    if two_reg {
        w |= ((nums[1] as u32) << 5) | nums[0] as u32;
    } else {
        w |= ((nums[2] as u32) << 16) | ((nums[1] as u32) << 5) | nums[0] as u32;
    }
    Ok(Some(word(w)))
}

fn encode(ctx: &EncodeCtx<'_>, insn: &ParsedInsn) -> Result<Encoded, Diagnostic> {
    let ops = &insn.operands;
    let mn = insn.mnemonic.as_str();
    if let Some(out) = encode_vector(ctx, insn)? {
        return Ok(out);
    }
    if let Some(out) = encode_fp(ctx, insn)? {
        return Ok(out);
    }
    match mn {
        "add" => enc_addsub(ctx, insn, ops, false, false),
        "sub" => enc_addsub(ctx, insn, ops, true, false),
        "adds" => enc_addsub(ctx, insn, ops, false, true),
        "subs" => enc_addsub(ctx, insn, ops, true, true),
        "cmp" => enc_alias_addsub(ctx, insn, ops, true),
        "cmn" => enc_alias_addsub(ctx, insn, ops, false),
        "and" => enc_logical(ctx, insn, ops, 0x0A000000, 0x12000000),
        "orr" => enc_logical(ctx, insn, ops, 0x2A000000, 0x32000000),
        "eor" => enc_logical(ctx, insn, ops, 0x4A000000, 0x52000000),
        "ands" => enc_logical(ctx, insn, ops, 0x6A000000, 0x72000000),
        "tst" => enc_alias_tst(ctx, insn, ops),
        "mov" => enc_mov(ctx, insn, ops),
        "mvn" => enc_mvn(ctx, insn, ops),
        "neg" => enc_neg(ctx, insn, ops),
        "movz" => enc_movwide(ctx, insn, ops, 0x52800000),
        "movn" => enc_movwide(ctx, insn, ops, 0x12800000),
        "movk" => enc_movwide(ctx, insn, ops, 0x72800000),
        "ldr" | "ldrb" | "ldrh" | "ldrsw" | "str" | "strb" | "strh" => {
            enc_loadstore(ctx, insn, ops)
        }
        "ldp" | "stp" => enc_pair(ctx, insn, ops),
        "b" => enc_branch(ctx, insn, ops, 0x14000000, RelocKind::A64Jump26),
        "bl" => enc_branch(ctx, insn, ops, 0x94000000, RelocKind::A64Call26),
        "ret" => enc_ret(ctx, insn, ops),
        "br" => enc_br(ctx, insn, ops, 0xD61F0000),
        "blr" => enc_br(ctx, insn, ops, 0xD63F0000),
        "cbz" => enc_cbz(ctx, insn, ops, false),
        "cbnz" => enc_cbz(ctx, insn, ops, true),
        "tbz" => enc_tbz(ctx, insn, ops, false),
        "tbnz" => enc_tbz(ctx, insn, ops, true),
        "mul" => enc_mul(ctx, insn, ops),
        "madd" => enc_madd(ctx, insn, ops, false),
        "msub" => enc_madd(ctx, insn, ops, true),
        "sdiv" => enc_div(ctx, insn, ops, 0x1AC00C00),
        "udiv" => enc_div(ctx, insn, ops, 0x1AC00800),
        "lsl" => enc_shift(ctx, insn, ops, ShiftKind::Lsl),
        "lsr" => enc_shift(ctx, insn, ops, ShiftKind::Lsr),
        "asr" => enc_shift(ctx, insn, ops, ShiftKind::Asr),
        "adr" => enc_adr(ctx, insn, ops, false),
        "adrp" => enc_adr(ctx, insn, ops, true),
        "nop" => no_operands(ctx, insn, word(0xD503201F)),
        "svc" => enc_svc(ctx, insn, ops),
        _ => {
            // `b.cond`
            if let Some(cond) = mn.strip_prefix("b.") {
                if let Some(cc) = cond_code(cond) {
                    return enc_bcond(ctx, insn, ops, cc);
                }
            }
            Err(ctx.err(
                Code::UNKNOWN_MNEMONIC,
                insn.span,
                format!("unknown AArch64 mnemonic `{}`", mn),
            ))
        }
    }
}

fn no_operands(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    e: Encoded,
) -> Result<Encoded, Diagnostic> {
    if !insn.operands.is_empty() {
        return Err(ctx.err(
            Code::TOO_MANY_OPERANDS,
            insn.span,
            format!("`{}` takes no operands", insn.mnemonic),
        ));
    }
    Ok(e)
}

fn cond_code(name: &str) -> Option<u32> {
    Some(match name {
        "eq" => 0,
        "ne" => 1,
        "cs" | "hs" => 2,
        "cc" | "lo" => 3,
        "mi" => 4,
        "pl" => 5,
        "vs" => 6,
        "vc" => 7,
        "hi" => 8,
        "ls" => 9,
        "ge" => 10,
        "lt" => 11,
        "gt" => 12,
        "le" => 13,
        "al" => 14,
        "nv" => 15,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// add / sub
// ---------------------------------------------------------------------------

fn enc_addsub(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[Operand],
    is_sub: bool,
    set_flags: bool,
) -> Result<Encoded, Diagnostic> {
    if ops.len() < 3 {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            format!("`{}` needs three operands", insn.mnemonic),
        ));
    }
    let rd = need_gpr(ctx, &ops[0], insn.span)?;
    let rn = need_gpr(ctx, &ops[1], insn.span)?;
    if rd.size != rn.size {
        return Err(ctx.err(
            Code::REGISTER_SIZE,
            insn.span,
            "destination and first source register widths differ",
        ));
    }
    let sf = rd.is_64();
    let sf_bit = if sf { 1u32 << 31 } else { 0 };
    // SP is encoded as 31 in add/sub (immediate) and add/sub (shifted);
    // for the flag-setting forms rd=31 means XZR, which is only an alias.
    let rd_num = rd.num as u32;
    let rn_num = rn.num as u32;

    if let Some(rm) = gpr(&ops[2]) {
        if rm.size != rd.size {
            return Err(ctx.err(
                Code::REGISTER_SIZE,
                insn.span,
                "all registers must have the same width",
            ));
        }
        let (shift, amount) = parse_shift(ctx, ops, 3, insn.span)?;
        if shift == 3 {
            return Err(ctx.err(
                Code::BAD_SHIFT,
                insn.span,
                "`ror` is not valid for `add`/`sub`",
            ));
        }
        let limit = if sf { 63 } else { 31 };
        if amount > limit {
            return Err(ctx.err(
                Code::BAD_SHIFT,
                insn.span,
                format!("shift amount {} exceeds {} bits", amount, limit + 1),
            ));
        }
        let base = match (is_sub, set_flags) {
            (false, false) => 0x0B000000,
            (true, false) => 0x4B000000,
            (false, true) => 0x2B000000,
            (true, true) => 0x6B000000,
        };
        let w = base
            | sf_bit
            | (shift << 22)
            | ((rm.num as u32) << 16)
            | (amount << 10)
            | (rn_num << 5)
            | rd_num;
        return Ok(word(w));
    }

    if let Some(e) = imm_expr(&ops[2]) {
        if matches!(e.kind, ExprKind::Mod { kind: ModKind::Lo12, .. }) {
            // `add Xd, Xn, :lo12:sym` — the low 12 bits of a page-based address,
            // pairing with `adrp`.
            let field = ctx.abs_field(e, 64)?;
            let mut enc = Encoded::new();
            let off = put_field(
                ctx,
                &mut enc,
                field,
                RelocKind::A64AddAbsLo12Nc,
                4,
                insn.span,
            )?;
            let imm12 = (off & 0xFFF) as u32;
            let base = match (is_sub, set_flags) {
                (false, false) => 0x11000000,
                (true, false) => 0x51000000,
                (false, true) => 0x31000000,
                (true, true) => 0x71000000,
            };
            let w = base | sf_bit | (imm12 << 10) | (rn_num << 5) | rd_num;
            enc.bytes = w.to_le_bytes().to_vec();
            return Ok(enc);
        }
        let value = imm_value(ctx, e)?;
        let mut sh = 0u32;
        let mut imm12 = value;
        if ops.len() > 3 {
            let (shift, amount) = parse_shift(ctx, ops, 3, insn.span)?;
            if shift != 0 {
                return Err(ctx.err(
                    Code::BAD_SHIFT,
                    insn.span,
                    "only `lsl` is valid on an immediate",
                ));
            }
            if amount != 12 {
                return Err(ctx.err(
                    Code::BAD_SHIFT,
                    insn.span,
                    format!("immediate shift must be 12, found {}", amount),
                ));
            }
            sh = 1;
        } else if value > 0xFFF && value % 0x1000 == 0 && value / 0x1000 <= 0xFFF {
            sh = 1;
            imm12 = value / 0x1000;
        }
        if sh == 1 && (value <= 0xFFF || value % 0x1000 != 0) {
            return Err(ctx.err(
                Code::IMM_RANGE,
                insn.span,
                format!("immediate {} cannot be encoded with a 12-bit shift", value),
            ));
        }
        if sh == 0 {
            imm12 = value;
        }
        if !(0..=0xFFF).contains(&imm12) {
            return Err(ctx.err(
                Code::IMM_RANGE,
                insn.span,
                format!(
                    "immediate {} does not fit in the 12-bit add/sub field",
                    value
                ),
            ));
        }
        let base = match (is_sub, set_flags) {
            (false, false) => 0x11000000,
            (true, false) => 0x51000000,
            (false, true) => 0x31000000,
            (true, true) => 0x71000000,
        };
        let w = base | sf_bit | (sh << 22) | ((imm12 as u32) << 10) | (rn_num << 5) | rd_num;
        return Ok(word(w));
    }

    Err(ctx.err(
        Code::OPERAND_TYPE,
        insn.span,
        "third operand of `add`/`sub` must be a register or an immediate",
    ))
}

/// `cmp Rn, op2`  ==  `subs XZR, Rn, op2`
/// `cmn Rn, op2`  ==  `adds XZR, Rn, op2`
fn enc_alias_addsub(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[Operand],
    is_sub: bool,
) -> Result<Encoded, Diagnostic> {
    if ops.len() < 2 {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            format!("`{}` needs two operands", insn.mnemonic),
        ));
    }
    let rn = need_gpr(ctx, &ops[0], insn.span)?;
    let zr = if rn.is_64() { "xzr" } else { "wzr" };
    let mut synth = Vec::with_capacity(ops.len() + 1);
    synth.push(Operand::Reg(zr.to_string()));
    synth.extend_from_slice(ops);
    enc_addsub(ctx, insn, &synth, is_sub, true)
}

// ---------------------------------------------------------------------------
// logical
// ---------------------------------------------------------------------------

fn enc_logical(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[Operand],
    reg_base: u32,
    imm_base: u32,
) -> Result<Encoded, Diagnostic> {
    if ops.len() < 3 {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            format!("`{}` needs three operands", insn.mnemonic),
        ));
    }
    let rd = need_gpr(ctx, &ops[0], insn.span)?;
    let rn = need_gpr(ctx, &ops[1], insn.span)?;
    if rd.size != rn.size {
        return Err(ctx.err(
            Code::REGISTER_SIZE,
            insn.span,
            "destination and first source register widths differ",
        ));
    }
    let sf = rd.is_64();
    let sf_bit = if sf { 1u32 << 31 } else { 0 };
    if let Some(rm) = gpr(&ops[2]) {
        if rm.size != rd.size {
            return Err(ctx.err(
                Code::REGISTER_SIZE,
                insn.span,
                "all registers must have the same width",
            ));
        }
        let (shift, amount) = parse_shift(ctx, ops, 3, insn.span)?;
        let w = reg_base
            | sf_bit
            | (shift << 22)
            | ((rm.num as u32) << 16)
            | (amount << 10)
            | ((rn.num as u32) << 5)
            | rd.num as u32;
        return Ok(word(w));
    }
    if let Some(e) = imm_expr(&ops[2]) {
        let value = imm_value(ctx, e)?;
        let enc = encode_bitmask(value as u64, sf).ok_or_else(|| {
            ctx.err(
                Code::IMM_RANGE,
                insn.span,
                format!("immediate {:#x} cannot be encoded as a bitmask", value),
            )
        })?;
        let w = imm_base | sf_bit | (enc << 10) | ((rn.num as u32) << 5) | rd.num as u32;
        return Ok(word(w));
    }
    Err(ctx.err(
        Code::OPERAND_TYPE,
        insn.span,
        "third operand must be a register or a bitmask immediate",
    ))
}

/// `tst Rn, op2` == `ands XZR, Rn, op2`
fn enc_alias_tst(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[Operand],
) -> Result<Encoded, Diagnostic> {
    if ops.len() < 2 {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            "`tst` needs two operands",
        ));
    }
    let rn = need_gpr(ctx, &ops[0], insn.span)?;
    let zr = if rn.is_64() { "xzr" } else { "wzr" };
    let mut synth = Vec::with_capacity(ops.len() + 1);
    synth.push(Operand::Reg(zr.to_string()));
    synth.extend_from_slice(ops);
    enc_logical(ctx, insn, &synth, 0x6A000000, 0x72000000)
}

fn enc_mov(ctx: &EncodeCtx<'_>, insn: &ParsedInsn, ops: &[Operand]) -> Result<Encoded, Diagnostic> {
    if ops.len() != 2 {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            "`mov` needs two operands",
        ));
    }
    let rd = need_gpr(ctx, &ops[0], insn.span)?;
    if let Some(rm) = gpr(&ops[1]) {
        if rm.size != rd.size {
            return Err(ctx.err(
                Code::REGISTER_SIZE,
                insn.span,
                "source and destination widths differ",
            ));
        }
        if rd.is_sp || rm.is_sp {
            // `mov sp, Xn` / `mov Xd, sp` are `add Xd, Xn, #0`.
            let base = 0x11000000 | if rd.is_64() { 1u32 << 31 } else { 0 };
            let w = base | ((rm.num as u32) << 5) | rd.num as u32;
            return Ok(word(w));
        }
        let base = 0x2A000000 | if rd.is_64() { 1u32 << 31 } else { 0 };
        let w = base | 0x03E0 | ((rm.num as u32) << 16) | rd.num as u32;
        return Ok(word(w));
    }
    if let Some(e) = imm_expr(&ops[1]) {
        let value = imm_value(ctx, e)?;
        return mov_immediate(ctx, insn, rd, value);
    }
    Err(ctx.err(
        Code::OPERAND_TYPE,
        insn.span,
        "`mov` takes a register or an immediate source",
    ))
}

fn enc_mvn(ctx: &EncodeCtx<'_>, insn: &ParsedInsn, ops: &[Operand]) -> Result<Encoded, Diagnostic> {
    if ops.len() < 2 {
        return Err(ctx.err(Code::MISSING_OPERAND, insn.span, "`mvn` needs two operands"));
    }
    let rd = need_gpr(ctx, &ops[0], insn.span)?;
    let rm = need_gpr(ctx, &ops[1], insn.span)?;
    if rm.size != rd.size {
        return Err(ctx.err(Code::REGISTER_SIZE, insn.span, "register widths differ"));
    }
    let (shift, amount) = parse_shift(ctx, ops, 2, insn.span)?;
    let base = 0x2A200000 | if rd.is_64() { 1u32 << 31 } else { 0 };
    let w = base
        | (shift << 22)
        | ((rm.num as u32) << 16)
        | (amount << 10)
        | 0x03E0
        | rd.num as u32;
    Ok(word(w))
}

fn enc_neg(ctx: &EncodeCtx<'_>, insn: &ParsedInsn, ops: &[Operand]) -> Result<Encoded, Diagnostic> {
    if ops.len() < 2 {
        return Err(ctx.err(Code::MISSING_OPERAND, insn.span, "`neg` needs two operands"));
    }
    let rd = need_gpr(ctx, &ops[0], insn.span)?;
    let rm = need_gpr(ctx, &ops[1], insn.span)?;
    if rm.size != rd.size {
        return Err(ctx.err(Code::REGISTER_SIZE, insn.span, "register widths differ"));
    }
    let (shift, amount) = parse_shift(ctx, ops, 2, insn.span)?;
    let base = 0x4B000000 | if rd.is_64() { 1u32 << 31 } else { 0 };
    let w = base
        | (shift << 22)
        | ((rm.num as u32) << 16)
        | (amount << 10)
        | 0x03E0
        | rd.num as u32;
    Ok(word(w))
}

// ---------------------------------------------------------------------------
// movz / movn / movk / mov immediate
// ---------------------------------------------------------------------------

fn enc_movwide(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[Operand],
    base: u32,
) -> Result<Encoded, Diagnostic> {
    if ops.len() < 2 {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            format!("`{}` needs a register and an immediate", insn.mnemonic),
        ));
    }
    let rd = need_gpr(ctx, &ops[0], insn.span)?;
    let e = imm_expr(&ops[1]).ok_or_else(|| {
        ctx.err(Code::OPERAND_TYPE, insn.span, "expected an immediate")
    })?;
    let value = imm_value(ctx, e)?;
    if !(0..=0xFFFF).contains(&value) {
        return Err(ctx.err(
            Code::IMM_RANGE,
            insn.span,
            format!("16-bit immediate expected, found {}", value),
        ));
    }
    let mut hw = 0u32;
    if ops.len() > 2 {
        let (shift, amount) = parse_shift(ctx, ops, 2, insn.span)?;
        if shift != 0 || amount % 16 != 0 || amount > 48 {
            return Err(ctx.err(
                Code::BAD_SHIFT,
                insn.span,
                "immediate shift must be `lsl #0`, `#16`, `#32` or `#48`",
            ));
        }
        hw = amount / 16;
    }
    if !rd.is_64() && hw > 1 {
        return Err(ctx.err(
            Code::IMM_RANGE,
            insn.span,
            "a 32-bit register can only shift by 0 or 16",
        ));
    }
    let w = base | if rd.is_64() { 1u32 << 31 } else { 0 } | (hw << 21)
        | ((value as u32) << 5)
        | rd.num as u32;
    Ok(word(w))
}

/// Emit the sequence GNU `as` uses for `mov Xd, #imm`.
fn mov_immediate(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    rd: Gpr,
    value: i128,
) -> Result<Encoded, Diagnostic> {
    let is64 = rd.is_64();
    let width = if is64 { 64u32 } else { 32 };
    let mask: u128 = if is64 { u64::MAX as u128 } else { 0xFFFF_FFFF };
    let v = (value as u128) & mask;
    let sf = if is64 { 1u32 << 31 } else { 0 };
    let rdw = rd.num as u32;

    // A single 16-bit chunk: MOVZ.
    if let Some(hw) = single_chunk(v, width) {
        let chunk = (v >> (hw * 16)) & 0xFFFF;
        return Ok(word(0x52800000 | sf | (hw << 21) | ((chunk as u32) << 5) | rdw));
    }
    // Complement is zero or a single chunk: MOVN.
    let inv = (!v) & mask;
    if inv == 0 {
        return Ok(word(0x12800000 | sf | rdw));
    }
    if let Some(hw) = single_chunk(inv, width) {
        let chunk = (inv >> (hw * 16)) & 0xFFFF;
        return Ok(word(0x12800000 | sf | (hw << 21) | ((chunk as u32) << 5) | rdw));
    }
    // Bitmask immediate: ORR Xd, XZR, #imm.
    if let Some(enc) = encode_bitmask(v as u64, is64) {
        let w = 0x32000000 | sf | (enc << 10) | (31u32 << 5) | rdw;
        return Ok(word(w));
    }
    // MOVZ + MOVK sequence, lowest chunk first.
    let chunks = width / 16;
    let mut out = Vec::new();
    let mut started = false;
    for hw in 0..chunks {
        let chunk = ((v >> (hw * 16)) & 0xFFFF) as u32;
        if chunk == 0 {
            continue;
        }
        if !started {
            out.push(0x52800000 | sf | (hw << 21) | (chunk << 5) | rdw);
            started = true;
        } else {
            out.push(0x72800000 | sf | (hw << 21) | (chunk << 5) | rdw);
        }
    }
    if out.is_empty() {
        out.push(0x52800000 | sf | rdw);
    }
    if out.len() > 4 {
        return Err(ctx.err(
            Code::UNSUPPORTED,
            insn.span,
            "immediate needs more than four instructions",
        ));
    }
    let mut bytes = Vec::with_capacity(out.len() * 4);
    for w in out {
        bytes.extend_from_slice(&w.to_le_bytes());
    }
    Ok(Encoded::with_bytes(bytes))
}

fn single_chunk(v: u128, width: u32) -> Option<u32> {
    let mut found = None;
    let chunks = width / 16;
    for hw in 0..chunks {
        let chunk = (v >> (hw * 16)) & 0xFFFF;
        if chunk != 0 {
            if found.is_some() {
                return None;
            }
            found = Some(hw);
        }
    }
    found
}

/// The N:immr:imms encoding of a logical (bitmask) immediate.
pub fn encode_bitmask(value: u64, is64: bool) -> Option<u32> {
    let width = if is64 { 64u32 } else { 32 };
    let v = if width == 64 { value } else { value & 0xFFFF_FFFF };
    let wmask: u128 = if width == 64 { u64::MAX as u128 } else { 0xFFFF_FFFF };
    let mut size = width;
    loop {
        let elem_mask: u64 = if size == 64 { u64::MAX } else { (1u64 << size) - 1 };
        let elem = v & elem_mask;
        if elem != 0 && elem != elem_mask {
            let mut rep: u128 = 0;
            let mut shift = 0u32;
            while shift < 64 {
                rep |= (elem as u128) << shift;
                shift += size;
            }
            if rep & wmask == v as u128 {
                for r in 0..size {
                    let rot = rotr(elem, r, size);
                    if rot != 0 && rot & rot.wrapping_add(1) == 0 {
                        let s = rot.count_ones();
                        if s > 0 && s < size {
                            let len = size.trailing_zeros();
                            let n = if size == 64 { 1u32 } else { 0 };
                            let imms = ((!((1u32 << (len + 1)) - 1)) & 0x3F) | (s - 1);
                            // `r` rotates the value onto a low run of ones, so
                            // the field that rotates the run back onto the value
                            // is the complement of `r`.
                            let immr = if r == 0 { 0 } else { size - r };
                            return Some((n << 12) | (immr << 6) | imms);
                        }
                    }
                }
            }
        }
        if size == 2 {
            break;
        }
        size /= 2;
    }
    None
}

fn rotr(x: u64, r: u32, size: u32) -> u64 {
    let m: u64 = if size == 64 { u64::MAX } else { (1u64 << size) - 1 };
    let x = x & m;
    if r == 0 {
        return x;
    }
    ((x >> r) | (x << (size - r))) & m
}

// ---------------------------------------------------------------------------
// Load / store
// ---------------------------------------------------------------------------

struct LsKind {
    /// 0 = byte, 1 = halfword, 2 = word, 3 = doubleword
    size: u32,
    /// true for loads
    load: bool,
    /// bit 22 of the encoding (opc)
    opc: u32,
}

fn ls_kind(mn: &str) -> Option<LsKind> {
    Some(match mn {
        "ldr" => LsKind { size: 3, load: true, opc: 1 },
        "str" => LsKind { size: 3, load: false, opc: 0 },
        "ldrb" => LsKind { size: 0, load: true, opc: 1 },
        "strb" => LsKind { size: 0, load: false, opc: 0 },
        "ldrh" => LsKind { size: 1, load: true, opc: 1 },
        "strh" => LsKind { size: 1, load: false, opc: 0 },
        "ldrsw" => LsKind { size: 2, load: true, opc: 2 },
        _ => return None,
    })
}

fn enc_loadstore(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[Operand],
) -> Result<Encoded, Diagnostic> {
    let kind = ls_kind(&insn.mnemonic).ok_or_else(|| {
        ctx.err(Code::UNKNOWN_MNEMONIC, insn.span, "unsupported load/store mnemonic")
    })?;
    if ops.len() < 2 {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            format!("`{}` needs a register and an address", insn.mnemonic),
        ));
    }
    let rt = need_gpr(ctx, &ops[0], insn.span)?;
    // Determine the transfer size from the register for the generic `ldr`/`str`.
    let (size, scale) = match insn.mnemonic.as_str() {
        "ldr" | "str" => {
            if rt.is_64() {
                (3u32, 8u32)
            } else {
                (2u32, 4u32)
            }
        }
        "ldrsw" => {
            if !rt.is_64() {
                return Err(ctx.err(
                    Code::REGISTER_SIZE,
                    insn.span,
                    "`ldrsw` requires an X register destination",
                ));
            }
            (2, 4)
        }
        "ldrb" | "strb" => (0, 1),
        "ldrh" | "strh" => (1, 2),
        _ => (size_from_reg(rt), 0),
    };
    let size = if insn.mnemonic == "ldr" || insn.mnemonic == "str" {
        size
    } else {
        kind.size
    };

    // Literal form: `ldr Xd, label`.
    if let Some(e) = imm_expr(&ops[1]) {
        if !kind.load {
            return Err(ctx.err(
                Code::OPERAND_TYPE,
                insn.span,
                "only loads have a PC-relative literal form",
            ));
        }
        let opc = match insn.mnemonic.as_str() {
            "ldr" => {
                if rt.is_64() {
                    1u32
                } else {
                    0
                }
            }
            "ldrsw" => 2,
            _ => {
                return Err(ctx.err(
                    Code::UNSUPPORTED,
                    insn.span,
                    format!("`{}` has no PC-relative literal form", insn.mnemonic),
                ))
            }
        };
        let field = ctx.pcrel_field(e, 21, 0)?;
        let mut enc = Encoded::new();
        let off = put_field(ctx, &mut enc, field, RelocKind::A64LdPrelLo19, 4, insn.span)?;
        if off % 4 != 0 {
            return Err(ctx.err(
                Code::ALIGNMENT,
                insn.span,
                "literal load target is not 4-byte aligned",
            ));
        }
        let imm19 = ((off >> 2) as u32) & 0x7FFFF;
        let w = (opc << 30) | (0b011 << 27) | (imm19 << 5) | rt.num as u32;
        enc.bytes = w.to_le_bytes().to_vec();
        return Ok(enc);
    }

    let (mem, post_imm) = match &ops[1] {
        Operand::Mem(m) => {
            if ops.len() > 2 {
                (m, imm_expr(&ops[2]))
            } else {
                (m, None)
            }
        }
        _ => {
            return Err(ctx.err(
                Code::BAD_ADDRESSING,
                insn.span,
                "expected a memory operand",
            ))
        }
    };
    let rn = mem
        .base
        .as_deref()
        .and_then(parse_reg)
        .ok_or_else(|| {
            ctx.err(
                Code::BAD_ADDRESSING,
                insn.span,
                "AArch64 memory operands need a base register",
            )
        })?;
    let rn_num = rn.num as u32;
    let rt_num = rt.num as u32;
    let opc = kind.opc;

    // Register offset: `ldr Xt, [Xn, Xm]`
    if let Some(index) = &mem.index {
        let rm = parse_reg(index).ok_or_else(|| {
            ctx.err(Code::UNKNOWN_REGISTER, insn.span, "unknown index register")
        })?;
        if mem.scale != 1 {
            return Err(ctx.err(
                Code::UNSUPPORTED,
                insn.span,
                "scaled register offsets are not supported; use `lsl` explicitly",
            ));
        }
        let option = if rm.size == 8 { 3u32 } else { 2 };
        let w = (size << 30)
            | (0b111 << 27)
            | (opc << 22)
            | (1 << 21)
            | ((rm.num as u32) << 16)
            | (option << 13)
            | (0b10 << 10)
            | (rn_num << 5)
            | rt_num;
        return Ok(word(w));
    }

    let disp = imm_value_expr(ctx, &mem.disp)?;
    match (post_imm, mem.writeback) {
        (Some(e), _) => {
            // Post-index: mode 01
            let off = imm_value(ctx, e)?;
            let imm9 = scaled_imm9(off, 1, ctx, insn.span)?;
            let w = (size << 30)
                | (0b111 << 27)
                | (opc << 22)
                | ((imm9 as u32 & 0x1FF) << 12)
                | (0b01 << 10)
                | (rn_num << 5)
                | rt_num;
            Ok(word(w))
        }
        (None, Writeback::Pre) => {
            let imm9 = scaled_imm9(disp, 1, ctx, insn.span)?;
            let w = (size << 30)
                | (0b111 << 27)
                | (opc << 22)
                | ((imm9 as u32 & 0x1FF) << 12)
                | (0b11 << 10)
                | (rn_num << 5)
                | rt_num;
            Ok(word(w))
        }
        (None, Writeback::None) => {
            if disp >= 0 && disp % scale as i128 == 0 && disp / scale as i128 <= 0xFFF {
                let imm12 = (disp / scale as i128) as u32;
                let w = (size << 30)
                    | (0b111 << 27)
                    | (opc << 22)
                    | (1 << 24)
                    | (imm12 << 10)
                    | (rn_num << 5)
                    | rt_num;
                return Ok(word(w));
            }
            // Unscaled (LDUR/STUR).
            let imm9 = scaled_imm9(disp, 1, ctx, insn.span)?;
            let w = (size << 30)
                | (0b111 << 27)
                | (opc << 22)
                | ((imm9 as u32 & 0x1FF) << 12)
                | (0b00 << 10)
                | (rn_num << 5)
                | rt_num;
            Ok(word(w))
        }
    }
}

fn size_from_reg(r: Gpr) -> u32 {
    if r.is_64() {
        3
    } else {
        2
    }
}

fn imm_value_expr(ctx: &EncodeCtx<'_>, e: &Expr) -> Result<i128, Diagnostic> {
    imm_value(ctx, e)
}

fn scaled_imm9(
    value: i128,
    scale: u32,
    ctx: &EncodeCtx<'_>,
    span: Span,
) -> Result<i128, Diagnostic> {
    if scale > 1 {
        if value % scale as i128 != 0 {
            return Err(ctx.err(
                Code::ALIGNMENT,
                span,
                format!("offset {} is not a multiple of {}", value, scale),
            ));
        }
        let scaled = value / scale as i128;
        if scaled > 255 || scaled < -256 {
            return Err(ctx.err(
                Code::IMM_RANGE,
                span,
                format!("offset {} does not fit in the 9-bit field", value),
            ));
        }
        return Ok(value / scale as i128);
    }
    if !(-256..=255).contains(&value) {
        return Err(ctx.err(
            Code::IMM_RANGE,
            span,
            format!("offset {} does not fit in the 9-bit field", value),
        ));
    }
    Ok(value)
}

fn enc_pair(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[Operand],
) -> Result<Encoded, Diagnostic> {
    if ops.len() < 3 {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            format!("`{}` needs two registers and an address", insn.mnemonic),
        ));
    }
    let rt = need_gpr(ctx, &ops[0], insn.span)?;
    let rt2 = need_gpr(ctx, &ops[1], insn.span)?;
    if rt.size != rt2.size {
        return Err(ctx.err(
            Code::REGISTER_SIZE,
            insn.span,
            "paired registers must have the same width",
        ));
    }
    let is64 = rt.is_64();
    let load = insn.mnemonic == "ldp";
    let scale = if is64 { 8 } else { 4 };
    let mem = match &ops[2] {
        Operand::Mem(m) => m,
        _ => {
            return Err(ctx.err(
                Code::BAD_ADDRESSING,
                insn.span,
                "expected a memory operand",
            ))
        }
    };
    let rn = mem.base.as_deref().and_then(parse_reg).ok_or_else(|| {
        ctx.err(Code::BAD_ADDRESSING, insn.span, "expected a base register")
    })?;
    let post = ops.get(3).and_then(imm_expr);
    let (offset, mode) = match (post, mem.writeback) {
        (Some(e), _) => (imm_value(ctx, e)?, 0b001u32),
        (None, Writeback::Pre) => (imm_value_expr(ctx, &mem.disp)?, 0b011u32),
        (None, Writeback::None) => (imm_value_expr(ctx, &mem.disp)?, 0b010u32),
    };
    if offset % scale as i128 != 0 {
        return Err(ctx.err(
            Code::ALIGNMENT,
            insn.span,
            format!("pair offset {} is not a multiple of {}", offset, scale),
        ));
    }
    let scaled = offset / scale as i128;
    if !(-64..=63).contains(&scaled) {
        return Err(ctx.err(
            Code::IMM_RANGE,
            insn.span,
            format!("pair offset {} does not fit in the 7-bit field", offset),
        ));
    }
    let opc = if is64 { 2u32 } else { 0 };
    let w = (opc << 30)
        | (0b101 << 27)
        | (mode << 23)
        | ((load as u32) << 22)
        | (((scaled as u32) & 0x7F) << 15)
        | ((rt2.num as u32) << 10)
        | ((rn.num as u32) << 5)
        | rt.num as u32;
    Ok(word(w))
}

// ---------------------------------------------------------------------------
// Branches
// ---------------------------------------------------------------------------

fn enc_branch(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[Operand],
    base: u32,
    kind: RelocKind,
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 1 {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            format!("`{}` needs one target", insn.mnemonic),
        ));
    }
    let e = imm_expr(&ops[0]).ok_or_else(|| {
        ctx.err(Code::OPERAND_TYPE, insn.span, "branch target must be a label")
    })?;
    let field = ctx.pcrel_field(e, 28, 0)?;
    let mut enc = Encoded::new();
    let off = put_field(ctx, &mut enc, field, kind, 4, insn.span)?;
    if off % 4 != 0 {
        return Err(ctx.err(
            Code::ALIGNMENT,
            insn.span,
            format!("branch target offset {} is not 4-byte aligned", off),
        ));
    }
    let imm26 = ((off >> 2) as u32) & 0x3FF_FFFF;
    enc.bytes = (base | imm26).to_le_bytes().to_vec();
    Ok(enc)
}

fn enc_bcond(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[Operand],
    cc: u32,
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 1 {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            "conditional branch needs one target",
        ));
    }
    let e = imm_expr(&ops[0]).ok_or_else(|| {
        ctx.err(Code::OPERAND_TYPE, insn.span, "branch target must be a label")
    })?;
    let field = ctx.pcrel_field(e, 21, 0)?;
    let mut enc = Encoded::new();
    let off = put_field(ctx, &mut enc, field, RelocKind::A64CondBr19, 4, insn.span)?;
    if off % 4 != 0 {
        return Err(ctx.err(Code::ALIGNMENT, insn.span, "branch target is not 4-byte aligned"));
    }
    let imm19 = ((off >> 2) as u32) & 0x7FFFF;
    enc.bytes = (0x54000000 | (imm19 << 5) | cc).to_le_bytes().to_vec();
    Ok(enc)
}

fn enc_cbz(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[Operand],
    nonzero: bool,
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 2 {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            format!("`{}` needs a register and a target", insn.mnemonic),
        ));
    }
    let rt = need_gpr(ctx, &ops[0], insn.span)?;
    let e = imm_expr(&ops[1]).ok_or_else(|| {
        ctx.err(Code::OPERAND_TYPE, insn.span, "branch target must be a label")
    })?;
    let field = ctx.pcrel_field(e, 21, 0)?;
    let mut enc = Encoded::new();
    let off = put_field(ctx, &mut enc, field, RelocKind::A64CondBr19, 4, insn.span)?;
    if off % 4 != 0 {
        return Err(ctx.err(Code::ALIGNMENT, insn.span, "branch target is not 4-byte aligned"));
    }
    let imm19 = ((off >> 2) as u32) & 0x7FFFF;
    // bit 31 is `sf` and bit 24 is `op` (0 = cbz, 1 = cbnz); the 32-bit form
    // must leave `sf` clear, so it cannot share the 0xB4/0xB5 base.
    let base = if nonzero { 0x35000000u32 } else { 0x34000000 };
    let sf = if rt.is_64() { 1u32 << 31 } else { 0 };
    enc.bytes = (base | sf | (imm19 << 5) | rt.num as u32).to_le_bytes().to_vec();
    Ok(enc)
}

fn enc_tbz(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[Operand],
    nonzero: bool,
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 3 {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            format!("`{}` needs a register, a bit number and a target", insn.mnemonic),
        ));
    }
    let rt = need_gpr(ctx, &ops[0], insn.span)?;
    let bit_e = imm_expr(&ops[1]).ok_or_else(|| {
        ctx.err(Code::OPERAND_TYPE, insn.span, "expected a bit number")
    })?;
    let bit = imm_value(ctx, bit_e)?;
    let limit = if rt.is_64() { 63 } else { 31 };
    if !(0..=limit).contains(&bit) {
        return Err(ctx.err(
            Code::IMM_RANGE,
            insn.span,
            format!("bit number {} out of range (0..{})", bit, limit),
        ));
    }
    let e = imm_expr(&ops[2]).ok_or_else(|| {
        ctx.err(Code::OPERAND_TYPE, insn.span, "branch target must be a label")
    })?;
    let field = ctx.pcrel_field(e, 16, 0)?;
    let mut enc = Encoded::new();
    let off = put_field(ctx, &mut enc, field, RelocKind::A64CondBr19, 4, insn.span)?;
    if off % 4 != 0 {
        return Err(ctx.err(Code::ALIGNMENT, insn.span, "branch target is not 4-byte aligned"));
    }
    let imm14 = ((off >> 2) as u32) & 0x3FFF;
    let b5 = ((bit >> 5) & 1) as u32;
    let b40 = (bit & 0x1F) as u32;
    let base = if nonzero { 0x37000000u32 } else { 0x36000000 };
    let w = base | (b5 << 31) | (b40 << 19) | (imm14 << 5) | rt.num as u32;
    enc.bytes = w.to_le_bytes().to_vec();
    Ok(enc)
}

fn enc_ret(ctx: &EncodeCtx<'_>, insn: &ParsedInsn, ops: &[Operand]) -> Result<Encoded, Diagnostic> {
    let rn = if ops.is_empty() {
        30u32
    } else {
        need_gpr(ctx, &ops[0], insn.span)?.num as u32
    };
    Ok(word(0xD65F0000 | (rn << 5)))
}

fn enc_br(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[Operand],
    base: u32,
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 1 {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            format!("`{}` needs one register", insn.mnemonic),
        ));
    }
    let rn = need_gpr(ctx, &ops[0], insn.span)?;
    Ok(word(base | ((rn.num as u32) << 5)))
}

// ---------------------------------------------------------------------------
// Arithmetic
// ---------------------------------------------------------------------------

fn enc_mul(ctx: &EncodeCtx<'_>, insn: &ParsedInsn, ops: &[Operand]) -> Result<Encoded, Diagnostic> {
    if ops.len() != 3 {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            "`mul` needs three registers",
        ));
    }
    let rd = need_gpr(ctx, &ops[0], insn.span)?;
    let rn = need_gpr(ctx, &ops[1], insn.span)?;
    let rm = need_gpr(ctx, &ops[2], insn.span)?;
    if rd.size != rn.size || rd.size != rm.size {
        return Err(ctx.err(Code::REGISTER_SIZE, insn.span, "register widths differ"));
    }
    let sf = if rd.is_64() { 1u32 << 31 } else { 0 };
    let w = 0x1B000000
        | sf
        | ((rm.num as u32) << 16)
        | (31 << 10)
        | ((rn.num as u32) << 5)
        | rd.num as u32;
    Ok(word(w))
}

fn enc_madd(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[Operand],
    sub: bool,
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 4 {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            format!("`{}` needs four registers", insn.mnemonic),
        ));
    }
    let rd = need_gpr(ctx, &ops[0], insn.span)?;
    let rn = need_gpr(ctx, &ops[1], insn.span)?;
    let rm = need_gpr(ctx, &ops[2], insn.span)?;
    let ra = need_gpr(ctx, &ops[3], insn.span)?;
    if rd.size != rn.size || rd.size != rm.size || rd.size != ra.size {
        return Err(ctx.err(Code::REGISTER_SIZE, insn.span, "register widths differ"));
    }
    let sf = if rd.is_64() { 1u32 << 31 } else { 0 };
    let base = if sub { 0x1B008000 } else { 0x1B000000 };
    let w = base
        | sf
        | ((rm.num as u32) << 16)
        | ((ra.num as u32) << 10)
        | ((rn.num as u32) << 5)
        | rd.num as u32;
    Ok(word(w))
}

// ---------------------------------------------------------------------------
// Floating point
// ---------------------------------------------------------------------------

/// Build the diagnostic for an operand count mismatch.
fn expect_ops(ctx: &EncodeCtx<'_>, insn: &ParsedInsn, n: usize) -> Diagnostic {
    let got = insn.operands.len();
    if got < n {
        ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            format!(
                "`{}` needs {} operand(s), found {}",
                insn.mnemonic, n, got
            ),
        )
    } else {
        ctx.err(
            Code::TOO_MANY_OPERANDS,
            insn.span,
            format!(
                "`{}` takes {} operand(s), found {}",
                insn.mnemonic, n, got
            ),
        )
    }
}

/// `(register number, width in bytes)` for a scalar FP register (`s`/`d`).
fn need_fp(ctx: &EncodeCtx<'_>, op: &Operand, span: Span) -> Result<(u8, u8), Diagnostic> {
    match op {
        Operand::Reg(name) => match parse_reg(name) {
            Some(r) if r.class == RegClass::Fp => Ok((r.num, r.size)),
            Some(_) => Err(ctx.err(
                Code::OPERAND_TYPE,
                span,
                format!("`{}` is not a floating-point register", name),
            )),
            None => Err(ctx.err(
                Code::UNKNOWN_REGISTER,
                span,
                format!("unknown register `{}`", name),
            )),
        },
        _ => Err(ctx.err(
            Code::OPERAND_TYPE,
            span,
            format!("expected a floating-point register, found {}", op.describe()),
        )),
    }
}

fn encode_fp(ctx: &EncodeCtx<'_>, insn: &ParsedInsn) -> Result<Option<Encoded>, Diagnostic> {
    let m = insn.mnemonic.as_str();
    let ops = &insn.operands;
    let sp = insn.span;

    // Two-source arithmetic sharing the `Fmop` layout.
    let three = match m {
        "fadd" => Some(0x1E202800u32),
        "fsub" => Some(0x1E203800),
        "fmul" => Some(0x1E200800),
        "fdiv" => Some(0x1E201800),
        "fmax" => Some(0x1E204800),
        "fmin" => Some(0x1E205800),
        _ => None,
    };
    if let Some(base) = three {
        if ops.len() != 3 {
            return Err(expect_ops(ctx, insn, 3));
        }
        let (rd, dsz) = need_fp(ctx, &ops[0], sp)?;
        let (rn, nsz) = need_fp(ctx, &ops[1], sp)?;
        let (rm, msz) = need_fp(ctx, &ops[2], sp)?;
        if dsz != nsz || dsz != msz {
            return Err(ctx.err(Code::REGISTER_SIZE, sp, "FP register widths differ"));
        }
        let w = base | if dsz == 8 { 0x0040_0000 } else { 0 };
        return Ok(Some(word(w | ((rm as u32) << 16) | ((rn as u32) << 5) | rd as u32)));
    }

    // One-source operations.
    let unary = match m {
        "fabs" => Some(0x1E20C000u32),
        "fneg" => Some(0x1E214000),
        "fsqrt" => Some(0x1E21C000),
        _ => None,
    };
    if let Some(base) = unary {
        if ops.len() != 2 {
            return Err(expect_ops(ctx, insn, 2));
        }
        let (rd, dsz) = need_fp(ctx, &ops[0], sp)?;
        let (rn, nsz) = need_fp(ctx, &ops[1], sp)?;
        if dsz != nsz {
            return Err(ctx.err(Code::REGISTER_SIZE, sp, "FP register widths differ"));
        }
        let w = base | if dsz == 8 { 0x0040_0000 } else { 0 };
        return Ok(Some(word(w | ((rn as u32) << 5) | rd as u32)));
    }

    match m {
        "fmov" => {
            if ops.len() != 2 {
                return Err(expect_ops(ctx, insn, 2));
            }
            let reg = |op: &Operand| -> Result<RegInfo, Diagnostic> {
                match op {
                    Operand::Reg(name) => parse_reg(name).ok_or_else(|| {
                        ctx.err(
                            Code::UNKNOWN_REGISTER,
                            sp,
                            format!("unknown register `{}`", name),
                        )
                    }),
                    _ => Err(ctx.err(Code::OPERAND_TYPE, sp, "`fmov` needs registers")),
                }
            };
            let dst = reg(&ops[0])?;
            let src = reg(&ops[1])?;
            let w = match (dst.class, src.class) {
                (RegClass::Fp, RegClass::Fp) => {
                    if dst.size != src.size {
                        return Err(ctx.err(
                            Code::REGISTER_SIZE,
                            sp,
                            "FP register widths differ",
                        ));
                    }
                    let base = 0x1E204000 | if dst.size == 8 { 0x0040_0000 } else { 0 };
                    base | ((src.num as u32) << 5) | dst.num as u32
                }
                (_, RegClass::Fp) => {
                    // `fmov w0, s1` / `fmov x0, d1`
                    if dst.size != src.size {
                        return Err(ctx.err(
                            Code::REGISTER_SIZE,
                            sp,
                            "register widths differ",
                        ));
                    }
                    let base = if dst.size == 4 { 0x1E260000u32 } else { 0x9E660000 };
                    base | ((src.num as u32) << 5) | dst.num as u32
                }
                (RegClass::Fp, _) => {
                    // `fmov s0, w1` / `fmov d0, x1`
                    if dst.size != src.size {
                        return Err(ctx.err(
                            Code::REGISTER_SIZE,
                            sp,
                            "register widths differ",
                        ));
                    }
                    let base = if src.size == 4 { 0x1E270000u32 } else { 0x9E670000 };
                    base | ((src.num as u32) << 5) | dst.num as u32
                }
                _ => {
                    return Err(ctx.err(
                        Code::OPERAND_TYPE,
                        sp,
                        "`fmov` needs at least one floating-point register",
                    ))
                }
            };
            Ok(Some(word(w)))
        }
        "fcmp" | "fcmpe" => {
            if ops.len() != 2 {
                return Err(expect_ops(ctx, insn, 2));
            }
            let (rn, nsz) = need_fp(ctx, &ops[0], sp)?;
            let base = 0x1E202000 | if nsz == 8 { 0x0040_0000 } else { 0 };
            let extra = if m == "fcmpe" { 0x10 } else { 0 };
            if let Operand::Reg(name) = &ops[1] {
                if let Some(r) = parse_reg(name) {
                    if r.class == RegClass::Fp {
                        if r.size != nsz {
                            return Err(ctx.err(
                                Code::REGISTER_SIZE,
                                sp,
                                "FP register widths differ",
                            ));
                        }
                        return Ok(Some(word(
                            base | extra | ((r.num as u32) << 16) | ((rn as u32) << 5),
                        )));
                    }
                }
            }
            // `fcmp s0, #0` and `fcmp s0, #0.0` both compare against 0.0.
            if let Operand::Float(v) = &ops[1] {
                if *v == 0.0 {
                    return Ok(Some(word(base | extra | 0x8 | ((rn as u32) << 5))));
                }
                return Err(ctx.err(
                    Code::IMM_RANGE,
                    sp,
                    "`fcmp` against an immediate only accepts #0.0",
                ));
            }
            let e = match &ops[1] {
                Operand::Expr(e) => e,
                _ => {
                    return Err(ctx.err(
                        Code::OPERAND_TYPE,
                        sp,
                        "`fcmp` needs a register or #0",
                    ))
                }
            };
            let v = ctx.require_abs(e)?;
            if v != 0 {
                return Err(ctx.err(
                    Code::IMM_RANGE,
                    sp,
                    "`fcmp` against an immediate only accepts #0",
                ));
            }
            Ok(Some(word(base | extra | 0x8 | ((rn as u32) << 5))))
        }
        "fcvt" => {
            if ops.len() != 2 {
                return Err(expect_ops(ctx, insn, 2));
            }
            let (rd, dsz) = need_fp(ctx, &ops[0], sp)?;
            let (rn, nsz) = need_fp(ctx, &ops[1], sp)?;
            if dsz == nsz {
                return Err(ctx.err(
                    Code::OPERAND_TYPE,
                    sp,
                    "`fcvt` needs different source and destination widths",
                ));
            }
            // FCVT Dd, Sn (0x1E22C000) or FCVT Sd, Dn (0x1E624000).
            let base = if dsz == 8 { 0x1E22C000u32 } else { 0x1E624000 };
            Ok(Some(word(base | ((rn as u32) << 5) | rd as u32)))
        }
        "scvtf" | "ucvtf" => {
            if ops.len() != 2 {
                return Err(expect_ops(ctx, insn, 2));
            }
            let (rd, dsz) = need_fp(ctx, &ops[0], sp)?;
            let src = match &ops[1] {
                Operand::Reg(name) => match parse_reg(name) {
                    Some(r) => r,
                    None => return Err(ctx.err(Code::UNKNOWN_REGISTER, sp, "unknown register")),
                },
                _ => return Err(ctx.err(Code::OPERAND_TYPE, sp, "expected a general register")),
            };
            let mut base = if src.size == 8 { 0x9E220000u32 } else { 0x1E220000 };
            if m == "ucvtf" {
                base |= 0x0001_0000;
            }
            if dsz == 8 {
                base |= 0x0040_0000;
            }
            Ok(Some(word(base | ((src.num as u32) << 5) | rd as u32)))
        }
        "ldr" | "str" => {
            // Only the FP/SIMD forms reach here; the integer ones are handled
            // by the general load/store encoder.
            let is_fp = match ops.first() {
                Some(Operand::Reg(name)) => parse_reg(name)
                    .map(|r| r.class != RegClass::Gpr && r.class != RegClass::Special)
                    .unwrap_or(false),
                _ => false,
            };
            if !is_fp || ops.len() < 2 {
                return Ok(None);
            }
            let (rt, rsz) = match &ops[0] {
                Operand::Reg(name) => match parse_reg(name) {
                    Some(r) if r.class == RegClass::Fp || r.class == RegClass::Vector => {
                        (r.num, r.size)
                    }
                    _ => {
                        return Err(ctx.err(
                            Code::OPERAND_TYPE,
                            sp,
                            format!("`{}` is not a floating-point register", name),
                        ))
                    }
                },
                _ => return Err(ctx.err(Code::OPERAND_TYPE, sp, "expected a register")),
            };
            let mem = match &ops[1] {
                Operand::Mem(m) => m,
                _ => return Err(ctx.err(Code::BAD_ADDRESSING, sp, "expected `[base, #off]`")),
            };
            let base_name = mem
                .base
                .as_deref()
                .ok_or_else(|| ctx.err(Code::BAD_ADDRESSING, sp, "missing base register"))?;
            let rn = match parse_reg(base_name) {
                Some(r) => r.num,
                None => {
                    return Err(ctx.err(
                        Code::UNKNOWN_REGISTER,
                        sp,
                        format!("unknown register `{}`", base_name),
                    ))
                }
            };
            let off = ctx.require_abs(&mem.disp)?;
            let (ld, st, scale) = match rsz {
                4 => (0xBD400000u32, 0xBD000000u32, 4i128),
                8 => (0xFD400000, 0xFD000000, 8),
                16 => (0x3DC00000, 0x3D800000, 16),
                _ => {
                    return Err(ctx.err(
                        Code::REGISTER_SIZE,
                        sp,
                        "only `s`, `d` and `q` registers can be loaded or stored",
                    ))
                }
            };
            if off < 0 || off % scale != 0 || off / scale > 4095 {
                // The scaled unsigned form cannot express this offset; GNU `as`
                // falls back to the unscaled LDUR/STUR form (bit 24 clear, signed
                // 9-bit byte offset).
                if !(-256..=255).contains(&off) {
                    return Err(ctx.err(
                        Code::IMM_RANGE,
                        sp,
                        format!(
                            "offset {} fits neither the scaled form (a multiple of {} up to {}) \
                             nor the unscaled form (±256 bytes)",
                            off,
                            scale,
                            scale * 4095
                        ),
                    ));
                }
                let imm9 = (off as u32) & 0x1FF;
                let base = (if m == "ldr" { ld } else { st }) & !(1u32 << 24);
                return Ok(Some(word(
                    base | (imm9 << 12) | ((rn as u32) << 5) | rt as u32,
                )));
            }
            let imm12 = (off / scale) as u32;
            let base = if m == "ldr" { ld } else { st };
            Ok(Some(word(
                base | (imm12 << 10) | ((rn as u32) << 5) | rt as u32,
            )))
        }
        "fcvtzs" | "fcvtzu" => {
            if ops.len() != 2 {
                return Err(expect_ops(ctx, insn, 2));
            }
            let dst = match &ops[0] {
                Operand::Reg(name) => match parse_reg(name) {
                    Some(r) => r,
                    None => return Err(ctx.err(Code::UNKNOWN_REGISTER, sp, "unknown register")),
                },
                _ => return Err(ctx.err(Code::OPERAND_TYPE, sp, "expected a general register")),
            };
            let (rn, nsz) = need_fp(ctx, &ops[1], sp)?;
            let mut base = if dst.size == 8 { 0x9E380000u32 } else { 0x1E380000 };
            if nsz == 8 {
                base |= 0x0040_0000;
            }
            if m == "fcvtzu" {
                base |= 0x0001_0000;
            }
            Ok(Some(word(base | ((rn as u32) << 5) | dst.num as u32)))
        }
        _ => Ok(None),
    }
}
fn enc_div(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[Operand],
    base: u32,
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 3 {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            "division needs three registers",
        ));
    }
    let rd = need_gpr(ctx, &ops[0], insn.span)?;
    let rn = need_gpr(ctx, &ops[1], insn.span)?;
    let rm = need_gpr(ctx, &ops[2], insn.span)?;
    if rd.size != rn.size || rd.size != rm.size {
        return Err(ctx.err(Code::REGISTER_SIZE, insn.span, "register widths differ"));
    }
    let sf = if rd.is_64() { 1u32 << 31 } else { 0 };
    Ok(word(
        base | sf | ((rm.num as u32) << 16) | ((rn.num as u32) << 5) | rd.num as u32,
    ))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShiftKind {
    Lsl,
    Lsr,
    Asr,
}

fn enc_shift(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[Operand],
    kind: ShiftKind,
) -> Result<Encoded, Diagnostic> {
    if ops.len() < 3 {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            format!("`{}` needs three operands", insn.mnemonic),
        ));
    }
    let rd = need_gpr(ctx, &ops[0], insn.span)?;
    let rn = need_gpr(ctx, &ops[1], insn.span)?;
    if rd.size != rn.size {
        return Err(ctx.err(Code::REGISTER_SIZE, insn.span, "register widths differ"));
    }
    let sf = if rd.is_64() { 1u32 << 31 } else { 0 };
    let width = if rd.is_64() { 64u32 } else { 32 };
    if let Some(rm) = gpr(&ops[2]) {
        if rm.size != rd.size {
            return Err(ctx.err(Code::REGISTER_SIZE, insn.span, "register widths differ"));
        }
        let base = match kind {
            ShiftKind::Lsl => 0x1AC02000,
            ShiftKind::Lsr => 0x1AC02400,
            ShiftKind::Asr => 0x1AC02800,
        };
        return Ok(word(
            base | sf | ((rm.num as u32) << 16) | ((rn.num as u32) << 5) | rd.num as u32,
        ));
    }
    let e = imm_expr(&ops[2]).ok_or_else(|| {
        ctx.err(Code::OPERAND_TYPE, insn.span, "expected a shift amount")
    })?;
    let amount = imm_value(ctx, e)?;
    if !(0..width as i128).contains(&amount) {
        return Err(ctx.err(
            Code::IMM_RANGE,
            insn.span,
            format!("shift amount {} out of range (0..{})", amount, width - 1),
        ));
    }
    let n = amount as u32;
    // UBFM/SBFM: for LSL the field is (width-n, width-1-n); for LSR/ASR it is
    // (n, width-1). The N bit is set for 64-bit forms.
    let n_bit = if rd.is_64() { 1u32 << 22 } else { 0 };
    let (base, immr, imms) = match kind {
        ShiftKind::Lsl => (0x53000000u32, (width - n) % width, width - 1 - n),
        ShiftKind::Lsr => (0x53000000u32, n, width - 1),
        ShiftKind::Asr => (0x13000000u32, n, width - 1),
    };
    let w = base | sf | n_bit | (immr << 16) | (imms << 10) | ((rn.num as u32) << 5) | rd.num as u32;
    Ok(word(w))
}

fn enc_adr(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[Operand],
    page: bool,
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 2 {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            format!("`{}` needs a register and a label", insn.mnemonic),
        ));
    }
    let rd = need_gpr(ctx, &ops[0], insn.span)?;
    let e = imm_expr(&ops[1]).ok_or_else(|| {
        ctx.err(Code::OPERAND_TYPE, insn.span, "expected a label")
    })?;
    let field = if page {
        ctx.pcrel_field(e, 33, 0)?
    } else {
        ctx.pcrel_field(e, 21, 0)?
    };
    let mut enc = Encoded::new();
    let off = put_field(
        ctx,
        &mut enc,
        field,
        if page {
            RelocKind::A64AdrPrelPgHi21
        } else {
            RelocKind::A64AdrPrelLo21
        },
        4,
        insn.span,
    )?;
    let delta = if page { off >> 12 } else { off };
    let low = (delta & 3) as u32;
    let high = ((delta >> 2) as u32) & 0x7FFFF;
    let base = if page { 0x90000000u32 } else { 0x10000000 };
    let w = base | (low << 29) | (high << 5) | rd.num as u32;
    enc.bytes = w.to_le_bytes().to_vec();
    Ok(enc)
}

fn enc_svc(ctx: &EncodeCtx<'_>, insn: &ParsedInsn, ops: &[Operand]) -> Result<Encoded, Diagnostic> {
    if ops.len() != 1 {
        return Err(ctx.err(Code::MISSING_OPERAND, insn.span, "`svc` needs one immediate"));
    }
    let e = imm_expr(&ops[0]).ok_or_else(|| {
        ctx.err(Code::OPERAND_TYPE, insn.span, "expected an immediate")
    })?;
    let v = imm_value(ctx, e)?;
    if !(0..=0xFFFF).contains(&v) {
        return Err(ctx.err(Code::IMM_RANGE, insn.span, "`svc` immediate must fit in 16 bits"));
    }
    Ok(word(0xD4000001 | ((v as u32) << 5)))
}
