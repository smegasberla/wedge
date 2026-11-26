//! RISC-V (RV64GC) backend.
//!
//! The backend encodes the RV64I integer set, the M extension, the Zicsr system
//! instructions, and the C extension's 16-bit forms. Instructions are emitted at
//! their natural width: 32 bits for the base set and 16 bits for the `c.*`
//! mnemonics, so a `.text` section may be a mixture of both.
//!
//! Pseudo-instructions (`li`, `la`, `mv`, `j`, `jr`, `ret`, `call`, `beqz`, the
//! `slt`-based comparisons, ...) expand to the sequences GNU `as` generates for
//! the same input, which keeps the golden-file comparison meaningful.
//!
//! Relocations use the standard `R_RISCV_*` numbers; see [`RiscvBackend::reloc_type`].

use crate::ast::{Expr, Mem, Operand, ParsedInsn};
use crate::diag::{Code, Diagnostic};
use crate::lexer::LexConfig;
use crate::limits::Limits;
use crate::source::Span;
use crate::expr::EvalValue;
use crate::target::{put_field, EncodeCtx, Encoded, RegClass, RegInfo, RelocKind, Target};

pub struct RiscvBackend;

#[allow(non_upper_case_globals)]
pub static Riscv64: RiscvBackend = RiscvBackend;

/// Integer register names, including the ABI aliases.
pub fn parse_reg(name: &str) -> Option<RegInfo> {
    let reg = |num: u8| Some(RegInfo { num, size: 8, class: RegClass::Gpr });
    let abi = match name {
        "zero" => Some(0),
        "ra" => Some(1),
        "sp" => Some(2),
        "gp" => Some(3),
        "tp" => Some(4),
        "fp" | "s0" => Some(8),
        _ => None,
    };
    if let Some(num) = abi {
        return reg(num);
    }
    if let Some(rest) = name.strip_prefix('x') {
        let num: u8 = rest.parse().ok()?;
        return if num < 32 { reg(num) } else { None };
    }
    // Floating-point register names (F/D extensions).
    if let Some(rest) = name.strip_prefix("fa") {
        if let Ok(n) = rest.parse::<u8>() {
            if n < 8 {
                return Some(RegInfo { num: 10 + n, size: 8, class: RegClass::Fp });
            }
        }
    }
    // The integer ABI names continue into the floating-point file: ft0-ft7 are
    // f0-f7, fs0-fs1 are f8-f9, fs2-fs11 are f18-f27 and ft8-ft11 are f28-f31.
    if let Some(rest) = name.strip_prefix("ft") {
        if let Ok(n) = rest.parse::<u8>() {
            let num = match n {
                0..=7 => Some(n),
                8..=11 => Some(28 + (n - 8)),
                _ => None,
            };
            if let Some(num) = num {
                return Some(RegInfo { num, size: 8, class: RegClass::Fp });
            }
        }
    }
    if let Some(rest) = name.strip_prefix("fs") {
        if let Ok(n) = rest.parse::<u8>() {
            let num = match n {
                0..=1 => Some(8 + n),
                2..=11 => Some(16 + n),
                _ => None,
            };
            if let Some(num) = num {
                return Some(RegInfo { num, size: 8, class: RegClass::Fp });
            }
        }
    }
    if let Some(rest) = name.strip_prefix('f') {
        if let Ok(n) = rest.parse::<u8>() {
            if n < 32 {
                return Some(RegInfo { num: n, size: 8, class: RegClass::Fp });
            }
        }
    }
    let (prefix, rest) = name.split_at(1);
    let n: u8 = match rest.parse() {
        Ok(v) => v,
        Err(_) => return None,
    };
    match prefix {
        "a" if n < 8 => reg(10 + n),
        "t" => match n {
            0..=2 => reg(5 + n),
            3..=6 => reg(28 + (n - 3)),
            _ => None,
        },
        "s" if n < 12 => reg(if n < 2 { 8 + n } else { 16 + (n - 2) }),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Field constructors
// ---------------------------------------------------------------------------

fn r_type(f7: u32, rs2: u8, rs1: u8, f3: u32, rd: u8, op: u32) -> u32 {
    (f7 << 25) | ((rs2 as u32) << 20) | ((rs1 as u32) << 15) | (f3 << 12) | ((rd as u32) << 7) | op
}

fn i_type(imm: i128, rs1: u8, f3: u32, rd: u8, op: u32) -> u32 {
    (((imm as i64 as u64) as u32 & 0xFFF) << 20)
        | ((rs1 as u32) << 15)
        | (f3 << 12)
        | ((rd as u32) << 7)
        | op
}

fn s_type(imm: i128, rs2: u8, rs1: u8, f3: u32, op: u32) -> u32 {
    let i = (imm as i64 as u64) as u32;
    (((i >> 5) & 0x7F) << 25)
        | ((rs2 as u32) << 20)
        | ((rs1 as u32) << 15)
        | (f3 << 12)
        | ((i & 0x1F) << 7)
        | op
}

fn b_type(imm: i128, rs2: u8, rs1: u8, f3: u32, op: u32) -> u32 {
    let i = imm as i64 as u64;
    let b12 = ((i >> 12) & 1) as u32;
    let b11 = ((i >> 11) & 1) as u32;
    let b10_5 = ((i >> 5) & 0x3F) as u32;
    let b4_1 = ((i >> 1) & 0xF) as u32;
    (b12 << 31)
        | (b10_5 << 25)
        | ((rs2 as u32) << 20)
        | ((rs1 as u32) << 15)
        | (f3 << 12)
        | (b4_1 << 8)
        | (b11 << 7)
        | op
}

fn u_type(imm20: i128, rd: u8, op: u32) -> u32 {
    (((imm20 as i64 as u64) as u32 & 0xFFFFF) << 12) | ((rd as u32) << 7) | op
}

fn j_type(imm: i128, rd: u8, op: u32) -> u32 {
    let i = imm as i64 as u64;
    let b20 = ((i >> 20) & 1) as u32;
    let b11 = ((i >> 11) & 1) as u32;
    let b10_1 = ((i >> 1) & 0x3FF) as u32;
    let b19_12 = ((i >> 12) & 0xFF) as u32;
    (b20 << 31) | (b10_1 << 21) | (b11 << 20) | (b19_12 << 12) | ((rd as u32) << 7) | op
}

fn word(w: u32) -> Encoded {
    Encoded::with_bytes(w.to_le_bytes().to_vec())
}

fn half(h: u16) -> Encoded {
    Encoded::with_bytes(h.to_le_bytes().to_vec())
}

// ---------------------------------------------------------------------------
// Operand access
// ---------------------------------------------------------------------------

fn gpr(op: &Operand) -> Option<u8> {
    match op {
        Operand::Reg(n) => parse_reg(n).map(|r| r.num),
        _ => None,
    }
}

fn need_reg(ctx: &EncodeCtx<'_>, op: &Operand, span: Span) -> Result<u8, Diagnostic> {
    if let Operand::Reg(name) = op {
        if let Some(r) = parse_reg(name) {
            if r.class != crate::target::RegClass::Gpr {
                return Err(ctx.err(
                    Code::OPERAND_TYPE,
                    span,
                    format!("`{}` is not an integer register", name),
                ));
            }
        }
    }
    gpr(op).ok_or_else(|| {
        ctx.err(
            Code::OPERAND_TYPE,
            span,
            format!("expected an integer register, found {}", op.describe()),
        )
    })
}

/// A register in the compressed `x8`-`x15` class.
fn need_creg(ctx: &EncodeCtx<'_>, op: &Operand, span: Span) -> Result<u8, Diagnostic> {
    let num = need_reg(ctx, op, span)?;
    if !(8..=15).contains(&num) {
        return Err(ctx.err(
            Code::OPERAND_TYPE,
            span,
            "compressed instructions can only use registers x8-x15 here",
        ));
    }
    Ok(num - 8)
}

/// Accept an operand list between `min` and `max` entries long.
fn expect_ops_between(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    min: usize,
    max: usize,
) -> Result<(), Diagnostic> {
    let got = insn.operands.len();
    if got < min {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            format!(
                "`{}` needs at least {} operand(s), found {}",
                insn.mnemonic, min, got
            ),
        ));
    }
    if got > max {
        return Err(ctx.err(
            Code::TOO_MANY_OPERANDS,
            insn.span,
            format!(
                "`{}` takes at most {} operand(s), found {}",
                insn.mnemonic, max, got
            ),
        ));
    }
    Ok(())
}

fn need_expr<'a>(ctx: &EncodeCtx<'_>, op: &'a Operand, span: Span) -> Result<&'a Expr, Diagnostic> {
    match op {
        Operand::Expr(e) => Ok(e),
        _ => Err(ctx.err(
            Code::OPERAND_TYPE,
            span,
            format!("expected an immediate expression, found {}", op.describe()),
        )),
    }
}

fn need_mem<'a>(ctx: &EncodeCtx<'_>, op: &'a Operand, span: Span) -> Result<&'a Mem, Diagnostic> {
    match op {
        Operand::Mem(m) => Ok(m),
        _ => Err(ctx.err(
            Code::OPERAND_TYPE,
            span,
            format!(
                "expected a memory operand `offset(base)`, found {}",
                op.describe()
            ),
        )),
    }
}

fn mem_parts(ctx: &EncodeCtx<'_>, m: &Mem, span: Span) -> Result<(u8, i128), Diagnostic> {
    if m.index.is_some() {
        return Err(ctx.err(
            Code::BAD_ADDRESSING,
            span,
            "RISC-V addressing is `offset(base)`; an index register is not allowed",
        ));
    }
    let base = m.base.as_deref().ok_or_else(|| {
        ctx.err(
            Code::BAD_ADDRESSING,
            span,
            "memory operand has no base register",
        )
    })?;
    let reg = parse_reg(base).map(|r| r.num).ok_or_else(|| {
        ctx.err(
            Code::UNKNOWN_REGISTER,
            span,
            format!("unknown base register `{}`", base),
        )
    })?;
    let off = ctx.require_abs(&m.disp)?;
    Ok((reg, off))
}

fn expect_ops(ctx: &EncodeCtx<'_>, insn: &ParsedInsn, n: usize) -> Result<(), Diagnostic> {
    let got = insn.operands.len();
    if got < n {
        return Err(ctx.err(
            Code::MISSING_OPERAND,
            insn.span,
            format!("`{}` expects {} operands, found {}", insn.mnemonic, n, got),
        ));
    }
    if got > n {
        return Err(ctx.err(
            Code::TOO_MANY_OPERANDS,
            insn.span,
            format!("`{}` expects {} operands, found {}", insn.mnemonic, n, got),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Immediate helpers
// ---------------------------------------------------------------------------

fn fits_signed(v: i128, bits: u32) -> bool {
    let lo = -(1i128 << (bits - 1));
    let hi = (1i128 << (bits - 1)) - 1;
    v >= lo && v <= hi
}

/// A plain 12-bit immediate field, sign extended by the hardware.
fn imm12(ctx: &EncodeCtx<'_>, e: &Expr) -> Result<i128, Diagnostic> {
    let v = ctx.require_abs(e)?;
    if !fits_signed(v, 12) {
        return Err(ctx.err(
            Code::IMM_RANGE,
            e.span,
            format!("immediate {} does not fit in a signed 12-bit field", v),
        ));
    }
    Ok(v)
}

fn imm_shamt(ctx: &EncodeCtx<'_>, e: &Expr, bits: u32) -> Result<i128, Diagnostic> {
    let v = ctx.require_abs(e)?;
    if v < 0 || v >= (1i128 << bits) {
        return Err(ctx.err(
            Code::BAD_SHIFT,
            e.span,
            format!("shift amount {} is out of range 0..{}", v, (1i128 << bits) - 1),
        ));
    }
    Ok(v)
}

/// A PC-relative branch or jump: the displacement must be 2-byte aligned and fit
/// the field. An unresolved target leaves a relocation for the linker.
fn rel_branch(
    ctx: &EncodeCtx<'_>,
    e: &Expr,
    bits: u32,
    kind: RelocKind,
    build: impl Fn(i128) -> u32,
    span: Span,
) -> Result<Encoded, Diagnostic> {
    let field = ctx.pcrel_field(e, bits, 0)?;
    let known = field.value();
    let mut slots = Encoded::new();
    let val = put_field(ctx, &mut slots, field, kind, 4, span)?;
    if known.is_some() {
        if val % 2 != 0 {
            return Err(ctx.err(
                Code::ALIGNMENT,
                e.span,
                format!("branch target is not 2-byte aligned (offset {})", val),
            ));
        }
        let half = 1i128 << (bits - 1);
        if val < -half || val >= half {
            return Err(ctx.err(
                Code::IMM_RANGE,
                e.span,
                format!(
                    "branch target is out of range for a {}-bit field (offset {})",
                    bits, val
                ),
            ));
        }
    }
    let mut enc = word(build(val));
    enc.relocs = slots.relocs;
    Ok(enc)
}

/// The displacement of a compressed branch, which must already be resolvable.
fn checked_disp(ctx: &EncodeCtx<'_>, e: &Expr, bits: u32) -> Result<i128, Diagnostic> {
    let field = ctx.pcrel_field(e, bits, 0)?;
    let d = match field.value() {
        Some(d) => d,
        None => {
            if !ctx.final_pass {
                // Sizes are not settled yet; the width of a compressed branch is
                // always two bytes, so a placeholder is safe here.
                return Ok(0);
            }
            return Err(ctx.err(
                Code::RELOCATION,
                e.span,
                "compressed branches cannot carry a relocation; the target must be defined in this section",
            ));
        }
    };
    if d % 2 != 0 {
        return Err(ctx.err(
            Code::ALIGNMENT,
            e.span,
            format!("branch target is not 2-byte aligned (offset {})", d),
        ));
    }
    let half = 1i128 << (bits - 1);
    if d < -half || d >= half {
        return Err(ctx.err(
            Code::IMM_RANGE,
            e.span,
            format!("branch target is out of range (offset {})", d),
        ));
    }
    Ok(d)
}

// ---------------------------------------------------------------------------
// Instruction tables
// ---------------------------------------------------------------------------

/// `funct7, funct3, opcode` of a register-register ALU operation.
fn alu_reg(m: &str) -> Option<(u32, u32, u32)> {
    Some(match m {
        "add" => (0x00, 0, 0x33),
        "sub" => (0x20, 0, 0x33),
        "sll" => (0x00, 1, 0x33),
        "slt" => (0x00, 2, 0x33),
        "sltu" => (0x00, 3, 0x33),
        "xor" => (0x00, 4, 0x33),
        "srl" => (0x00, 5, 0x33),
        "sra" => (0x20, 5, 0x33),
        "or" => (0x00, 6, 0x33),
        "and" => (0x00, 7, 0x33),
        "mul" => (0x01, 0, 0x33),
        "mulh" => (0x01, 1, 0x33),
        "mulhsu" => (0x01, 2, 0x33),
        "mulhu" => (0x01, 3, 0x33),
        "div" => (0x01, 4, 0x33),
        "divu" => (0x01, 5, 0x33),
        "rem" => (0x01, 6, 0x33),
        "remu" => (0x01, 7, 0x33),
        "addw" => (0x00, 0, 0x3B),
        "subw" => (0x20, 0, 0x3B),
        "sllw" => (0x00, 1, 0x3B),
        "srlw" => (0x00, 5, 0x3B),
        "sraw" => (0x20, 5, 0x3B),
        "mulw" => (0x01, 0, 0x3B),
        "divw" => (0x01, 4, 0x3B),
        "divuw" => (0x01, 5, 0x3B),
        "remw" => (0x01, 6, 0x3B),
        "remuw" => (0x01, 7, 0x3B),
        _ => return None,
    })
}

/// `funct3, opcode` of an immediate ALU operation.
fn alu_imm(m: &str) -> Option<(u32, u32)> {
    Some(match m {
        "addi" => (0, 0x13),
        "slti" => (2, 0x13),
        "sltiu" => (3, 0x13),
        "xori" => (4, 0x13),
        "ori" => (6, 0x13),
        "andi" => (7, 0x13),
        "addiw" => (0, 0x1B),
        _ => return None,
    })
}

/// `funct6, funct3, opcode, shamt_width` of a shift-immediate operation.
fn shift_imm(m: &str) -> Option<(u32, u32, u32, u32)> {
    Some(match m {
        "slli" => (0x00, 1, 0x13, 6),
        "srli" => (0x00, 5, 0x13, 6),
        "srai" => (0x10, 5, 0x13, 6),
        "slliw" => (0x00, 1, 0x1B, 5),
        "srliw" => (0x00, 5, 0x1B, 5),
        "sraiw" => (0x20, 5, 0x1B, 5),
        _ => return None,
    })
}

fn load_f3(m: &str) -> Option<u32> {
    Some(match m {
        "lb" => 0,
        "lh" => 1,
        "lw" => 2,
        "ld" => 3,
        "lbu" => 4,
        "lhu" => 5,
        "lwu" => 6,
        _ => return None,
    })
}

fn store_f3(m: &str) -> Option<u32> {
    Some(match m {
        "sb" => 0,
        "sh" => 1,
        "sw" => 2,
        "sd" => 3,
        _ => return None,
    })
}

fn branch_f3(m: &str) -> Option<u32> {
    Some(match m {
        "beq" => 0,
        "bne" => 1,
        "blt" => 4,
        "bge" => 5,
        "bltu" => 6,
        "bgeu" => 7,
        _ => return None,
    })
}

fn csr_f3(m: &str) -> Option<u32> {
    Some(match m {
        "csrrw" => 1,
        "csrrs" => 2,
        "csrrc" => 3,
        "csrrwi" => 5,
        "csrrsi" => 6,
        "csrrci" => 7,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Compressed (C extension) field constructors
// ---------------------------------------------------------------------------

fn c_ci(f3: u32, imm: i128, rd: u8) -> u16 {
    let i = (imm as i64 as u64) as u32;
    ((f3 << 13) | (((i >> 5) & 1) << 12) | ((rd as u32) << 7) | ((i & 0x1F) << 2) | 0b01) as u16
}

fn c_shift(f3: u32, f2: u32, shamt: i128, rdp: u8) -> u16 {
    let s = shamt as u32;
    ((f3 << 13)
        | ((f2 & 3) << 10)
        | (((s >> 5) & 1) << 12)
        | ((rdp as u32) << 7)
        | ((s & 0x1F) << 2)
        | 0b01) as u16
}

fn c_cj(imm: i128) -> u16 {
    let i = imm as i64 as u64;
    let b11 = ((i >> 11) & 1) as u32;
    let b4 = ((i >> 4) & 1) as u32;
    let b9_8 = ((i >> 8) & 3) as u32;
    let b10 = ((i >> 10) & 1) as u32;
    let b6 = ((i >> 6) & 1) as u32;
    let b7 = ((i >> 7) & 1) as u32;
    let b3_1 = ((i >> 1) & 7) as u32;
    let b5 = ((i >> 5) & 1) as u32;
    ((0b101 << 13)
        | (b11 << 12)
        | (b4 << 11)
        | (b9_8 << 9)
        | (b10 << 8)
        | (b6 << 7)
        | (b7 << 6)
        | (b3_1 << 3)
        | (b5 << 2)
        | 0b01) as u16
}

fn c_cb(f3: u32, imm: i128, rs1p: u8) -> u16 {
    let i = imm as i64 as u64;
    let b8 = ((i >> 8) & 1) as u32;
    let b4_3 = ((i >> 3) & 3) as u32;
    let b7_6 = ((i >> 6) & 3) as u32;
    let b2_1 = ((i >> 1) & 3) as u32;
    let b5 = ((i >> 5) & 1) as u32;
    ((f3 << 13)
        | (b8 << 12)
        | (b4_3 << 10)
        | ((rs1p as u32) << 7)
        | (b7_6 << 5)
        | (b2_1 << 3)
        | (b5 << 2)
        | 0b01) as u16
}

// ---------------------------------------------------------------------------
// Pseudo-instruction expansion
// ---------------------------------------------------------------------------

/// `li`: materialise `val` in `rd` with the same sequences GNU `as` picks.
fn li_words(val: i128, rd: u8) -> Result<Vec<u32>, Diagnostic> {
    let mut out = Vec::new();
    if fits_signed(val, 12) {
        out.push(i_type(val, 0, 0, rd, 0x13));
        return Ok(out);
    }
    if fits_signed(val, 32) {
        // lui + addiw: `lui` carries the rounded high part, `addiw` the low 12.
        let lo = ((val as i64) << 52 >> 52) as i128;
        let hi = (val + 0x800) >> 12;
        out.push(u_type(hi, rd, 0x37));
        if lo != 0 {
            out.push(i_type(lo, rd, 0, rd, 0x1B));
        }
        return Ok(out);
    }
    if val <= i64::MIN as i128 || val > i64::MAX as i128 {
        return Err(Diagnostic::new(
            Code::IMM_RANGE,
            format!("immediate {} does not fit in 64 bits", val),
            None,
        ));
    }
    // Wider than 32 bits: fold the value into signed base-4096 digits from the
    // most significant end, then shift and add them into place.
    let mut digits: Vec<i128> = Vec::new();
    let mut v = val;
    while v != 0 {
        let mut d = v & 0xFFF;
        v >>= 12;
        if d > 0x7FF {
            d -= 0x1000;
            v += 1;
        }
        digits.push(d);
    }
    digits.reverse();
    out.push(i_type(digits[0], 0, 0, rd, 0x13));
    for &d in &digits[1..] {
        out.push(i_type(12, rd, 1, rd, 0x13)); // slli rd, rd, 12
        if d != 0 {
            out.push(i_type(d, rd, 0, rd, 0x13)); // addi rd, rd, d
        }
    }
    Ok(out)
}

fn li_encoded(val: i128, rd: u8, span: Span) -> Result<Encoded, Diagnostic> {
    let words = li_words(val, rd).map_err(|mut d| {
        d.span = Some(span);
        d
    })?;
    let mut bytes = Vec::with_capacity(words.len() * 4);
    for w in words {
        bytes.extend_from_slice(&w.to_le_bytes());
    }
    Ok(Encoded::with_bytes(bytes))
}

// ---------------------------------------------------------------------------
// Target implementation
// ---------------------------------------------------------------------------

impl Target for RiscvBackend {
    fn arch(&self) -> crate::target::Arch {
        crate::target::Arch::Riscv64
    }

    fn elf_machine(&self) -> u16 {
        243 // EM_RISCV
    }

    fn elf_flags(&self) -> u32 {
        // EF_RISCV_RVC | EF_RISCV_FLOAT_ABI_DOUBLE
        0x5
    }

    fn lex_config(&self, limits: &Limits) -> LexConfig {
        LexConfig {
            line_comments: &["#"],
            hash_immediate: false,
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

    fn code_padding(&self, count: usize) -> Vec<u8> {
        // GNU `as` fills executable alignment gaps with `nop`s.
        let mut out = Vec::with_capacity(count);
        let mut left = count;
        // GNU `as` starts with a 16-bit `c.nop` whenever the gap is two bytes
        // past a multiple of four, then fills the rest with 32-bit `nop`s.
        if left % 4 == 2 {
            out.extend_from_slice(&[0x01, 0x00]);
            left -= 2;
        }
        while left >= 4 {
            out.extend_from_slice(&[0x13, 0x00, 0x00, 0x00]);
            left -= 4;
        }
        while left > 0 {
            out.push(0);
            left -= 1;
        }
        out
    }

    fn reloc_type(&self, kind: RelocKind) -> Option<u32> {
        Some(match kind {
            RelocKind::RvAbs64 => 2,   // R_RISCV_64
            RelocKind::RvAbs32 => 1,   // R_RISCV_32
            RelocKind::RvBranch => 16, // R_RISCV_BRANCH
            RelocKind::RvJal => 17,    // R_RISCV_JAL
            RelocKind::RvCall => 19,   // R_RISCV_CALL_PLT
            RelocKind::RvHi20 => 23,   // R_RISCV_PCREL_HI20
            RelocKind::RvLo12I => 24,  // R_RISCV_PCREL_LO12_I
            RelocKind::RvLo12S => 25,  // R_RISCV_PCREL_LO12_S
            _ => return None,
        })
    }

    fn data_reloc(&self, bits: u32) -> Option<RelocKind> {
        match bits {
            64 => Some(RelocKind::RvAbs64),
            32 => Some(RelocKind::RvAbs32),
            _ => None,
        }
    }
}

fn encode_raw(ctx: &EncodeCtx<'_>, insn: &ParsedInsn) -> Result<Encoded, Diagnostic> {
    if let Some(out) = encode_fp(ctx, insn)? {
        return Ok(out);
    }
    let ops = &insn.operands;
    let sp = insn.span;
    let m = insn.mnemonic.as_str();

    // ---- no-operand instructions -----------------------------------------
    if ops.is_empty() {
        let fixed = match m {
            "nop" => Some(0x0000_0013),
            "ret" => Some(0x0000_8067),
            "ecall" => Some(0x0000_0073),
            "ebreak" => Some(0x0010_0073),
            "fence" => Some(0x0FF0_000F),
            "fence.i" => Some(0x0000_100F),
            "mret" => Some(0x3020_0073),
            "sret" => Some(0x1020_0073),
            "wfi" => Some(0x1050_0073),
            _ => None,
        };
        if let Some(w) = fixed {
            return Ok(word(w));
        }
        match m {
            "c.nop" => return Ok(half(0x0001)),
            "c.ebreak" => return Ok(half(0x9002)),
            "c.ret" => return Ok(half(0x8082)),
            _ => {}
        }
    }

    // ---- pseudo-instructions ---------------------------------------------
    match m {
        "li" => {
            expect_ops(ctx, insn, 2)?;
            let rd = need_reg(ctx, &ops[0], sp)?;
            let v = ctx.require_abs(need_expr(ctx, &ops[1], sp)?)?;
            return li_encoded(v, rd, sp);
        }
        "mv" => {
            expect_ops(ctx, insn, 2)?;
            let rd = need_reg(ctx, &ops[0], sp)?;
            let rs = need_reg(ctx, &ops[1], sp)?;
            return Ok(word(i_type(0, rs, 0, rd, 0x13)));
        }
        "not" => {
            expect_ops(ctx, insn, 2)?;
            let rd = need_reg(ctx, &ops[0], sp)?;
            let rs = need_reg(ctx, &ops[1], sp)?;
            return Ok(word(i_type(-1, rs, 4, rd, 0x13)));
        }
        "neg" => {
            expect_ops(ctx, insn, 2)?;
            let rd = need_reg(ctx, &ops[0], sp)?;
            let rs = need_reg(ctx, &ops[1], sp)?;
            return Ok(word(r_type(0x20, rs, 0, 0, rd, 0x33)));
        }
        "negw" => {
            expect_ops(ctx, insn, 2)?;
            let rd = need_reg(ctx, &ops[0], sp)?;
            let rs = need_reg(ctx, &ops[1], sp)?;
            return Ok(word(r_type(0x20, rs, 0, 0, rd, 0x3B)));
        }
        "sext.w" => {
            expect_ops(ctx, insn, 2)?;
            let rd = need_reg(ctx, &ops[0], sp)?;
            let rs = need_reg(ctx, &ops[1], sp)?;
            return Ok(word(i_type(0, rs, 0, rd, 0x1B)));
        }
        "j" => {
            expect_ops(ctx, insn, 1)?;
            let e = need_expr(ctx, &ops[0], sp)?;
            return rel_branch(ctx, e, 21, RelocKind::RvJal, |v| j_type(v, 0, 0x6F), sp);
        }
        "jr" => {
            expect_ops(ctx, insn, 1)?;
            let rs = need_reg(ctx, &ops[0], sp)?;
            return Ok(word(i_type(0, rs, 0, 0, 0x67)));
        }
        "call" | "tail" => {
            expect_ops(ctx, insn, 1)?;
            let e = need_expr(ctx, &ops[0], sp)?;
            let link = if m == "call" { 1u8 } else { 0 };
            let tmp = if m == "call" { 1u8 } else { 6 };
            return encode_la_like(ctx, e, link, tmp, sp, true);
        }
        "la" | "lla" => {
            expect_ops(ctx, insn, 2)?;
            let rd = need_reg(ctx, &ops[0], sp)?;
            let e = need_expr(ctx, &ops[1], sp)?;
            return encode_la_like(ctx, e, rd, rd, sp, false);
        }
        _ => {}
    }

    // ---- implicit-zero comparisons ---------------------------------------
    let zero_cmp = match m {
        "beqz" => Some((0u32, 0u8)),
        "bnez" => Some((1, 0)),
        "bltz" => Some((4, 0)),
        "bgez" => Some((5, 0)),
        "blez" => Some((5, 1)), // bge x0, rs
        "bgtz" => Some((4, 1)), // blt x0, rs
        _ => None,
    };
    if let Some((f3, swap)) = zero_cmp {
        expect_ops(ctx, insn, 2)?;
        let rs = need_reg(ctx, &ops[0], sp)?;
        let e = need_expr(ctx, &ops[1], sp)?;
        let (a, b) = if swap == 0 { (rs, 0) } else { (0, rs) };
        return rel_branch(ctx, e, 13, RelocKind::RvBranch, |v| b_type(v, b, a, f3, 0x63), sp);
    }

    // ---- swapped-register branch aliases ---------------------------------
    let swap_branch = match m {
        "bgt" => Some(4u32),
        "ble" => Some(5),
        "bgtu" => Some(6),
        "bleu" => Some(7),
        _ => None,
    };
    if let Some(f3) = swap_branch {
        expect_ops(ctx, insn, 3)?;
        let rs1 = need_reg(ctx, &ops[0], sp)?;
        let rs2 = need_reg(ctx, &ops[1], sp)?;
        let e = need_expr(ctx, &ops[2], sp)?;
        return rel_branch(ctx, e, 13, RelocKind::RvBranch, |v| b_type(v, rs1, rs2, f3, 0x63), sp);
    }

    // ---- slt-based comparison aliases ------------------------------------
    match m {
        "seqz" | "snez" | "sltz" | "sgtz" => {
            expect_ops(ctx, insn, 2)?;
            let rd = need_reg(ctx, &ops[0], sp)?;
            let rs = need_reg(ctx, &ops[1], sp)?;
            let w = match m {
                "seqz" => i_type(1, rs, 3, rd, 0x13),  // sltiu rd, rs, 1
                "snez" => r_type(0x00, rs, 0, 3, rd, 0x33), // sltu rd, x0, rs
                "sltz" => r_type(0x00, 0, rs, 2, rd, 0x33), // slt rd, rs, x0
                _ => r_type(0x00, rs, 0, 2, rd, 0x33),      // sgtz: slt rd, x0, rs
            };
            return Ok(word(w));
        }
        "sgt" | "sgtu" => {
            expect_ops(ctx, insn, 3)?;
            let rd = need_reg(ctx, &ops[0], sp)?;
            let rs1 = need_reg(ctx, &ops[1], sp)?;
            let rs2 = need_reg(ctx, &ops[2], sp)?;
            let f3 = if m == "sgt" { 2 } else { 3 };
            return Ok(word(r_type(0x00, rs1, rs2, f3, rd, 0x33)));
        }
        _ => {}
    }

    // ---- CSR aliases -----------------------------------------------------
    match m {
        "csrr" => {
            expect_ops(ctx, insn, 2)?;
            let rd = need_reg(ctx, &ops[0], sp)?;
            let csr = ctx.require_abs(need_expr(ctx, &ops[1], sp)?)?;
            return Ok(word(i_type(csr, 0, 2, rd, 0x73)));
        }
        "csrw" => {
            expect_ops(ctx, insn, 2)?;
            let csr = ctx.require_abs(need_expr(ctx, &ops[0], sp)?)?;
            let rs = need_reg(ctx, &ops[1], sp)?;
            return Ok(word(i_type(csr, rs, 1, 0, 0x73)));
        }
        "csrs" => {
            expect_ops(ctx, insn, 2)?;
            let csr = ctx.require_abs(need_expr(ctx, &ops[0], sp)?)?;
            let rs = need_reg(ctx, &ops[1], sp)?;
            return Ok(word(i_type(csr, rs, 2, 0, 0x73)));
        }
        "csrc" => {
            expect_ops(ctx, insn, 2)?;
            let csr = ctx.require_abs(need_expr(ctx, &ops[0], sp)?)?;
            let rs = need_reg(ctx, &ops[1], sp)?;
            return Ok(word(i_type(csr, rs, 3, 0, 0x73)));
        }
        "rdcycle" | "rdtime" | "rdinstret" => {
            expect_ops(ctx, insn, 1)?;
            let rd = need_reg(ctx, &ops[0], sp)?;
            let csr = match m {
                "rdcycle" => 0xC00,
                "rdtime" => 0xC01,
                _ => 0xC02,
            };
            return Ok(word(i_type(csr, 0, 2, rd, 0x73)));
        }
        _ => {}
    }

    // ---- register-register ALU -------------------------------------------
    if let Some((f7, f3, op)) = alu_reg(m) {
        expect_ops(ctx, insn, 3)?;
        let rd = need_reg(ctx, &ops[0], sp)?;
        let rs1 = need_reg(ctx, &ops[1], sp)?;
        let rs2 = need_reg(ctx, &ops[2], sp)?;
        return Ok(word(r_type(f7, rs2, rs1, f3, rd, op)));
    }

    // ---- shift with immediate --------------------------------------------
    if let Some((f6, f3, op, shamt_bits)) = shift_imm(m) {
        expect_ops(ctx, insn, 3)?;
        let rd = need_reg(ctx, &ops[0], sp)?;
        let rs1 = need_reg(ctx, &ops[1], sp)?;
        let shamt = imm_shamt(ctx, need_expr(ctx, &ops[2], sp)?, shamt_bits)?;
        let imm = (f6 as i128) << shamt_bits | shamt;
        return Ok(word(i_type(imm, rs1, f3, rd, op)));
    }

    // ---- immediate ALU ---------------------------------------------------
    if let Some((f3, op)) = alu_imm(m) {
        expect_ops(ctx, insn, 3)?;
        let rd = need_reg(ctx, &ops[0], sp)?;
        let rs1 = need_reg(ctx, &ops[1], sp)?;
        let imm = imm12(ctx, need_expr(ctx, &ops[2], sp)?)?;
        return Ok(word(i_type(imm, rs1, f3, rd, op)));
    }

    // ---- loads -----------------------------------------------------------
    if let Some(f3) = load_f3(m) {
        expect_ops(ctx, insn, 2)?;
        let rd = need_reg(ctx, &ops[0], sp)?;
        let mem = need_mem(ctx, &ops[1], sp)?;
        let (base, off) = mem_parts(ctx, mem, sp)?;
        let imm = imm12(ctx, &mem.disp)?;
        let _ = off;
        return Ok(word(i_type(imm, base, f3, rd, 0x03)));
    }

    // ---- stores ----------------------------------------------------------
    if let Some(f3) = store_f3(m) {
        expect_ops(ctx, insn, 2)?;
        let rs2 = need_reg(ctx, &ops[0], sp)?;
        let mem = need_mem(ctx, &ops[1], sp)?;
        let (base, _) = mem_parts(ctx, mem, sp)?;
        let imm = imm12(ctx, &mem.disp)?;
        return Ok(word(s_type(imm, rs2, base, f3, 0x23)));
    }

    // ---- branches --------------------------------------------------------
    if let Some(f3) = branch_f3(m) {
        expect_ops(ctx, insn, 3)?;
        let rs1 = need_reg(ctx, &ops[0], sp)?;
        let rs2 = need_reg(ctx, &ops[1], sp)?;
        let e = need_expr(ctx, &ops[2], sp)?;
        return rel_branch(ctx, e, 13, RelocKind::RvBranch, |v| b_type(v, rs2, rs1, f3, 0x63), sp);
    }

    // ---- jal / jalr ------------------------------------------------------
    if m == "jal" {
        if ops.len() == 1 {
            let e = need_expr(ctx, &ops[0], sp)?;
            return rel_branch(ctx, e, 21, RelocKind::RvJal, |v| j_type(v, 1, 0x6F), sp);
        }
        expect_ops(ctx, insn, 2)?;
        let rd = need_reg(ctx, &ops[0], sp)?;
        let e = need_expr(ctx, &ops[1], sp)?;
        return rel_branch(ctx, e, 21, RelocKind::RvJal, move |v| j_type(v, rd, 0x6F), sp);
    }

    if m == "jalr" {
        let (rd, rs1, off) = match ops.len() {
            1 => (1, need_reg(ctx, &ops[0], sp)?, 0i128),
            2 => {
                let rd = need_reg(ctx, &ops[0], sp)?;
                match &ops[1] {
                    Operand::Mem(mem) => {
                        let (base, _) = mem_parts(ctx, mem, sp)?;
                        (rd, base, imm12(ctx, &mem.disp)?)
                    }
                    _ => (rd, need_reg(ctx, &ops[1], sp)?, 0),
                }
            }
            3 => {
                let rd = need_reg(ctx, &ops[0], sp)?;
                let rs1 = need_reg(ctx, &ops[1], sp)?;
                (rd, rs1, imm12(ctx, need_expr(ctx, &ops[2], sp)?)?)
            }
            _ => {
                return Err(ctx.err(
                    Code::MISSING_OPERAND,
                    sp,
                    format!("`jalr` expects 1 to 3 operands, found {}", ops.len()),
                ))
            }
        };
        return Ok(word(i_type(off, rs1, 0, rd, 0x67)));
    }

    // ---- lui / auipc -----------------------------------------------------
    if m == "lui" || m == "auipc" {
        expect_ops(ctx, insn, 2)?;
        let rd = need_reg(ctx, &ops[0], sp)?;
        let v = ctx.require_abs(need_expr(ctx, &ops[1], sp)?)?;
        if !fits_signed(v, 20) && !(0..=0xFFFFF).contains(&v) {
            return Err(ctx.err(
                Code::IMM_RANGE,
                sp,
                format!("immediate {} does not fit in a 20-bit upper field", v),
            ));
        }
        let op = if m == "lui" { 0x37 } else { 0x17 };
        return Ok(word(u_type(v, rd, op)));
    }

    // ---- csr -------------------------------------------------------------
    if let Some(f3) = csr_f3(m) {
        expect_ops(ctx, insn, 3)?;
        let rd = need_reg(ctx, &ops[0], sp)?;
        let csr = ctx.require_abs(need_expr(ctx, &ops[1], sp)?)?;
        let is_imm = f3 >= 5;
        let src = if is_imm {
            let z = ctx.require_abs(need_expr(ctx, &ops[2], sp)?)?;
            if !(0..=31).contains(&z) {
                return Err(ctx.err(
                    Code::IMM_RANGE,
                    sp,
                    format!("CSR immediate {} is out of range 0..31", z),
                ));
            }
            z as u8
        } else {
            need_reg(ctx, &ops[2], sp)?
        };
        return Ok(word(i_type(csr, src, f3, rd, 0x73)));
    }

    // ---- compressed instructions -----------------------------------------
    if let Some(out) = encode_compressed(ctx, insn)? {
        return Ok(out);
    }

    Err(ctx.err(
        Code::UNKNOWN_MNEMONIC,
        sp,
        format!("unknown RISC-V instruction `{}`", m),
    ))
}

/// `auipc` + `jalr`/`addi` pair used by `call`, `tail`, `la` and `lla`.
///
/// When the target cannot be resolved yet the pair is left to the linker: the
/// first instruction carries one relocation that covers both halves.
fn encode_la_like(
    ctx: &EncodeCtx<'_>,
    e: &Expr,
    rd: u8,
    tmp: u8,
    span: Span,
    is_call: bool,
) -> Result<Encoded, Diagnostic> {
    let field = ctx.pcrel_field(e, 32, 0)?;
    let resolved = field.value();
    let mut enc = Encoded::new();
    if let Some(delta) = resolved {
        let hi = ((delta + 0x800) >> 12) & 0xFFFFF;
        let lo = ((delta as i64) << 52 >> 52) as i128;
        enc.bytes.extend_from_slice(&u_type(hi, rd, 0x17).to_le_bytes());
        let second = if is_call {
            i_type(lo, rd, 0, rd, 0x67)
        } else {
            i_type(lo, rd, 0, rd, 0x13)
        };
        enc.bytes.extend_from_slice(&second.to_le_bytes());
        return Ok(enc);
    }
    if ctx.mode == crate::target::Mode::Bin && !ctx.final_pass {
        // A forward reference: keep the pair's size and let a later pass fill it.
        return Ok(Encoded::with_bytes(vec![0u8; 8]));
    }
    if ctx.mode == crate::target::Mode::Bin && ctx.final_pass {
        let name = match ctx.eval(e)? {
            EvalValue::SymReloc { sym, .. } => ctx.env.syms.sym(sym).name.clone(),
            _ => "<expression>".to_string(),
        };
        return Err(ctx.err(
            Code::UNDEFINED_SYMBOL,
            span,
            format!(
                "`{}` needs a resolvable target in a flat binary (undefined `{}`)",
                if is_call { "call" } else { "la" },
                name
            ),
        ));
    }
    if !is_call {
        return Err(ctx.err(
            Code::RELOCATION,
            span,
            "`la` requires a target defined in the same section in relocatable output; use `call` for external symbols",
        ));
    }
    // `call`: a single R_RISCV_CALL_PLT covers the auipc/jalr pair.
    let mut slots = Encoded::new();
    let val = put_field(ctx, &mut slots, field, RelocKind::RvCall, 4, span)?;
    enc.bytes.extend_from_slice(&u_type(val, rd, 0x17).to_le_bytes());
    enc.bytes.extend_from_slice(&i_type(0, tmp, 0, rd, 0x67).to_le_bytes());
    enc.relocs = slots.relocs;
    Ok(enc)
}

/// Encodes the explicit `c.*` mnemonics. Returns `None` if the mnemonic is not a
/// compressed instruction.
// ---------------------------------------------------------------------------
// Floating point (F and D extensions)
// ---------------------------------------------------------------------------

fn need_freg(ctx: &EncodeCtx<'_>, op: &Operand, span: Span) -> Result<u8, Diagnostic> {
    match op {
        Operand::Reg(name) => match parse_reg(name) {
            Some(r) if r.class == crate::target::RegClass::Fp => Ok(r.num),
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
            format!(
                "expected a floating-point register, found {}",
                op.describe()
            ),
        )),
    }
}

/// Optional rounding-mode operand: a symbolic name (`rne`, `rtz`, ...) or a
/// bare 0..7 field. Absent means `dyn` (7), which is what GNU `as` uses.
fn need_rm(ctx: &EncodeCtx<'_>, op: Option<&Operand>, span: Span) -> Result<u32, Diagnostic> {
    let Some(op) = op else { return Ok(7) };
    let e = need_expr(ctx, op, span)?;
    if matches!(e.kind, crate::ast::ExprKind::Sym) {
        let mode = match e.name.as_str() {
            "rne" => 0,
            "rtz" => 1,
            "rdn" => 2,
            "rup" => 3,
            "rmm" => 4,
            "dyn" => 7,
            other => {
                return Err(ctx.err(
                    Code::OPERAND_TYPE,
                    span,
                    format!("`{}` is not a rounding mode", other),
                ))
            }
        };
        return Ok(mode);
    }
    let v = ctx.require_abs(e)?;
    if !(0..=7).contains(&v) {
        return Err(ctx.err(
            Code::IMM_RANGE,
            span,
            format!("rounding mode {} is out of range 0..7", v),
        ));
    }
    Ok(v as u32)
}

fn encode_fp(ctx: &EncodeCtx<'_>, insn: &ParsedInsn) -> Result<Option<Encoded>, Diagnostic> {
    let m = insn.mnemonic.as_str();
    let ops = &insn.operands;
    let sp = insn.span;

    // Memory forms first: their mnemonics carry no `.s`/`.d` suffix.
    let mem_op = match m {
        "flw" => Some((0x07u32, 2u32, true)),
        "fld" => Some((0x07, 3, true)),
        "fsw" => Some((0x27, 2, false)),
        "fsd" => Some((0x27, 3, false)),
        _ => None,
    };
    if let Some((opcode, f3, load)) = mem_op {
        expect_ops(ctx, insn, 2)?;
        let reg = need_freg(ctx, &ops[0], sp)?;
        let mem = need_mem(ctx, &ops[1], sp)?;
        let (base, off) = mem_parts(ctx, mem, sp)?;
        let w = if load {
            i_type(off, base, f3, reg, opcode)
        } else {
            s_type(off, reg, base, f3, opcode)
        };
        return Ok(Some(word(w)));
    }

    let (base, fmt) = match m.rsplit_once('.') {
        Some((b, f)) => (b, f),
        None => (m, ""),
    };
    let is_d = fmt == "d";
    // `fadd.s`/`fadd.d`, `fmv.s`/`fmv.d`, ... default to single precision when
    // the suffix is missing, matching the usual shorthands.
    let fmt_bit = if is_d { 1u32 } else { 0 };

    match base {
        // ---- two-source arithmetic with an optional rounding mode ----------
        "fadd" | "fsub" | "fmul" | "fdiv" => {
            if !matches!(fmt, "s" | "d") {
                return Ok(None);
            }
            expect_ops_between(ctx, insn, 3, 4)?;
            let rd = need_freg(ctx, &ops[0], sp)?;
            let rs1 = need_freg(ctx, &ops[1], sp)?;
            let rs2 = need_freg(ctx, &ops[2], sp)?;
            let rm = need_rm(ctx, ops.get(3), sp)?;
            let f7 = match base {
                "fadd" => 0x00,
                "fsub" => 0x04,
                "fmul" => 0x08,
                _ => 0x0C,
            } | fmt_bit;
            Ok(Some(word(r_type(f7, rs2, rs1, rm, rd, 0x53))))
        }
        "fsqrt" => {
            if !matches!(fmt, "s" | "d") {
                return Ok(None);
            }
            expect_ops_between(ctx, insn, 2, 3)?;
            let rd = need_freg(ctx, &ops[0], sp)?;
            let rs1 = need_freg(ctx, &ops[1], sp)?;
            let rm = need_rm(ctx, ops.get(2), sp)?;
            Ok(Some(word(r_type(0x2C | fmt_bit, 0, rs1, rm, rd, 0x53))))
        }
        "fmadd" | "fmsub" | "fnmadd" | "fnmsub" => {
            if !matches!(fmt, "s" | "d") {
                return Ok(None);
            }
            expect_ops_between(ctx, insn, 4, 5)?;
            let rd = need_freg(ctx, &ops[0], sp)?;
            let rs1 = need_freg(ctx, &ops[1], sp)?;
            let rs2 = need_freg(ctx, &ops[2], sp)?;
            let rs3 = need_freg(ctx, &ops[3], sp)?;
            let rm = need_rm(ctx, ops.get(4), sp)?;
            let opcode = match base {
                "fmadd" => 0x43,
                "fmsub" => 0x47,
                "fnmsub" => 0x4B,
                _ => 0x4F,
            };
            let w = ((rs3 as u32) << 27)
                | (fmt_bit << 25)
                | ((rs2 as u32) << 20)
                | ((rs1 as u32) << 15)
                | (rm << 12)
                | ((rd as u32) << 7)
                | opcode;
            Ok(Some(word(w)))
        }
        // ---- sign injection, min/max ---------------------------------------
        "fsgnj" | "fsgnjn" | "fsgnjx" => {
            if !matches!(fmt, "s" | "d") {
                return Ok(None);
            }
            expect_ops(ctx, insn, 3)?;
            let rd = need_freg(ctx, &ops[0], sp)?;
            let rs1 = need_freg(ctx, &ops[1], sp)?;
            let rs2 = need_freg(ctx, &ops[2], sp)?;
            let f3 = match base {
                "fsgnj" => 0,
                "fsgnjn" => 1,
                _ => 2,
            };
            Ok(Some(word(r_type(0x10 | fmt_bit, rs2, rs1, f3, rd, 0x53))))
        }
        "fmin" | "fmax" => {
            if !matches!(fmt, "s" | "d") {
                return Ok(None);
            }
            expect_ops(ctx, insn, 3)?;
            let rd = need_freg(ctx, &ops[0], sp)?;
            let rs1 = need_freg(ctx, &ops[1], sp)?;
            let rs2 = need_freg(ctx, &ops[2], sp)?;
            let f3 = if base == "fmin" { 0 } else { 1 };
            Ok(Some(word(r_type(0x14 | fmt_bit, rs2, rs1, f3, rd, 0x53))))
        }
        // ---- comparisons ----------------------------------------------------
        "feq" | "flt" | "fle" => {
            if !matches!(fmt, "s" | "d") {
                return Ok(None);
            }
            expect_ops(ctx, insn, 3)?;
            let rd = need_reg(ctx, &ops[0], sp)?;
            let rs1 = need_freg(ctx, &ops[1], sp)?;
            let rs2 = need_freg(ctx, &ops[2], sp)?;
            let f3 = match base {
                "fle" => 0,
                "flt" => 1,
                _ => 2,
            };
            Ok(Some(word(r_type(0x50 | fmt_bit, rs2, rs1, f3, rd, 0x53))))
        }
        // ---- conversions ----------------------------------------------------
        "fcvt.w" | "fcvt.wu" | "fcvt.l" | "fcvt.lu" => {
            if !matches!(fmt, "s" | "d") {
                return Ok(None);
            }
            expect_ops_between(ctx, insn, 2, 3)?;
            let rd = need_reg(ctx, &ops[0], sp)?;
            let rs1 = need_freg(ctx, &ops[1], sp)?;
            let rm = need_rm(ctx, ops.get(2), sp)?;
            let rs2 = match base {
                "fcvt.w" => 0,
                "fcvt.wu" => 1,
                "fcvt.l" => 2,
                _ => 3,
            };
            Ok(Some(word(r_type(0x60 | fmt_bit, rs2, rs1, rm, rd, 0x53))))
        }
        "fcvt.s" | "fcvt.d" => {
            if !matches!(fmt, "s" | "d") {
                return Ok(None);
            }
            let to_double = base == "fcvt.d";
            if to_double == (fmt == "d") {
                return Err(ctx.err(
                    Code::OPERAND_TYPE,
                    sp,
                    "conversion source and destination formats must differ",
                ));
            }
            expect_ops_between(ctx, insn, 2, 3)?;
            let rd = need_freg(ctx, &ops[0], sp)?;
            let rs1 = need_freg(ctx, &ops[1], sp)?;
            let rm = match ops.get(2) {
                Some(op) => need_rm(ctx, Some(op), sp)?,
                // Widening is exact: GNU `as` leaves the field at `rne`.
                None => {
                    if to_double {
                        0
                    } else {
                        7
                    }
                }
            };
            let f7 = 0x20 | if to_double { 1 } else { 0 };
            let rs2 = if fmt == "d" { 1 } else { 0 };
            Ok(Some(word(r_type(f7, rs2, rs1, rm, rd, 0x53))))
        }
        "fmv.x" => {
            if !matches!(fmt, "w" | "d") {
                return Ok(None);
            }
            expect_ops(ctx, insn, 2)?;
            let rd = need_reg(ctx, &ops[0], sp)?;
            let rs1 = need_freg(ctx, &ops[1], sp)?;
            let f7 = if fmt == "d" { 0x71 } else { 0x70 };
            Ok(Some(word(r_type(f7, 0, rs1, 0, rd, 0x53))))
        }
        "fmv.w" | "fmv.d" if matches!(fmt, "x") => {
            // `fmv.w.x` / `fmv.d.x`: integer source, float destination.
            expect_ops(ctx, insn, 2)?;
            let rd = need_freg(ctx, &ops[0], sp)?;
            let rs1 = need_reg(ctx, &ops[1], sp)?;
            let f7 = if base == "fmv.d" { 0x79 } else { 0x78 };
            Ok(Some(word(r_type(f7, 0, rs1, 0, rd, 0x53))))
        }
        "fclass" => {
            if !matches!(fmt, "s" | "d") {
                return Ok(None);
            }
            expect_ops(ctx, insn, 2)?;
            let rd = need_reg(ctx, &ops[0], sp)?;
            let rs1 = need_freg(ctx, &ops[1], sp)?;
            Ok(Some(word(r_type(0x70 | fmt_bit, 0, rs1, 1, rd, 0x53))))
        }
        // ---- pseudos --------------------------------------------------------
        "fmv" => {
            if !matches!(fmt, "s" | "d") {
                return Ok(None);
            }
            expect_ops(ctx, insn, 2)?;
            let rd = need_freg(ctx, &ops[0], sp)?;
            let rs1 = need_freg(ctx, &ops[1], sp)?;
            Ok(Some(word(r_type(0x10 | fmt_bit, rs1, rs1, 0, rd, 0x53))))
        }
        "fabs" | "fneg" => {
            if !matches!(fmt, "s" | "d") {
                return Ok(None);
            }
            expect_ops(ctx, insn, 2)?;
            let rd = need_freg(ctx, &ops[0], sp)?;
            let rs1 = need_freg(ctx, &ops[1], sp)?;
            let f3 = if base == "fabs" { 2 } else { 1 };
            Ok(Some(word(r_type(0x10 | fmt_bit, rs1, rs1, f3, rd, 0x53))))
        }
        _ => Ok(None),
    }
}
// ---------------------------------------------------------------------------
// Automatic compression (C extension)
// ---------------------------------------------------------------------------

fn cc_mv_add(add: u32, rd: u8, rs2: u8) -> u16 {
    ((0b100 << 13) | (add << 12) | ((rd as u32) << 7) | ((rs2 as u32) << 2) | 0b10) as u16
}

fn cc_alu(b12: u32, f2: u32, rdp: u8, rs2p: u8) -> u16 {
    ((0b100 << 13)
        | (b12 << 12)
        | (0b11 << 10)
        | (((rdp - 8) as u32) << 7)
        | (f2 << 5)
        | (((rs2p - 8) as u32) << 2)
        | 0b01) as u16
}

fn cc_lwsp(off: u32, rd: u8) -> u16 {
    ((0b010 << 13)
        | (((off >> 5) & 1) << 12)
        | ((rd as u32) << 7)
        | (((off >> 2) & 7) << 4)
        | (((off >> 6) & 3) << 2)
        | 0b10) as u16
}

fn cc_ldsp(off: u32, rd: u8) -> u16 {
    ((0b011 << 13)
        | (((off >> 5) & 1) << 12)
        | ((rd as u32) << 7)
        | (((off >> 3) & 3) << 5)
        | (((off >> 6) & 7) << 2)
        | 0b10) as u16
}

fn cc_swsp(off: u32, rs2: u8) -> u16 {
    ((0b110 << 13)
        | (((off >> 2) & 0xF) << 9)
        | (((off >> 6) & 3) << 7)
        | ((rs2 as u32) << 2)
        | 0b10) as u16
}

fn cc_sdsp(off: u32, rs2: u8) -> u16 {
    ((0b111 << 13)
        | (((off >> 3) & 7) << 10)
        | (((off >> 6) & 7) << 7)
        | ((rs2 as u32) << 2)
        | 0b10) as u16
}

fn cc_mem(f3: u32, off: u32, rp: u8, other: u8, scale: u32) -> u16 {
    let mut h = (f3 << 13)
        | (((off >> 3) & 7) << 10)
        | ((rp as u32) << 7)
        | ((other as u32) << 2);
    if scale == 8 {
        h |= ((off >> 6) & 3) << 5;
    } else {
        h |= ((off >> 2) & 1) << 6;
        h |= ((off >> 6) & 1) << 5;
    }
    h as u16
}

/// 16-bit form of a 32-bit instruction, if the C extension can represent it.
///
/// The layouts mirror the explicit `c.*` encoders; forms whose only compressed
/// encoding is a HINT are declined, which is what GNU `as` does.
fn compress(w: u32) -> Option<u16> {
    let op = w & 0x7F;
    let f3 = (w >> 12) & 7;
    let rd = ((w >> 7) & 0x1F) as u8;
    let rs1 = ((w >> 15) & 0x1F) as u8;
    let rs2 = ((w >> 20) & 0x1F) as u8;
    let f7 = w >> 25;
    let imm_i = ((w as i32) >> 20) as i128;
    let imm_s = (((w as i32) >> 25) << 5 | ((w >> 7) & 0x1F) as i32) as i128;
    let compact = |r: u8| (8..=15).contains(&r);
    let imm6 = |v: i128| (-32..=31).contains(&v);
    // The compressed two-register ALU forms compute `rd = rd OP rs2`, so the
    // surviving operand is whichever register is not `rd`. They are only legal
    // when one operand *is* `rd` (otherwise the instruction would read a value
    // the compressed form cannot name); the commutative ops accept either
    // order, which is what GNU `as` does. `x0` is declined because `c.mv`-style
    // hints are not emitted for these opcodes.
    let fold = |rd: u8, rs1: u8, rs2: u8| -> Option<u8> {
        let other = if rs1 == rd {
            rs2
        } else if rs2 == rd {
            rs1
        } else {
            return None;
        };
        if other != 0 && compact(other) {
            Some(other)
        } else {
            None
        }
    };

    match op {
        // OP-IMM
        0x13 => match f3 {
            0 => {
                if rd == 0 && rs1 == 0 && imm_i == 0 {
                    return Some(0x0001); // c.nop
                }
                if imm_i == 0 && rd != 0 && rs1 != 0 {
                    return Some(cc_mv_add(0, rd, rs1)); // c.mv
                }
                if rs1 == rd && rd != 0 && imm6(imm_i) {
                    return Some(c_ci(0, imm_i, rd)); // c.addi
                }
                if rs1 == 0 && rd != 0 && imm6(imm_i) {
                    return Some(c_ci(2, imm_i, rd)); // c.li
                }

                if rs1 == 2 && rd == 2 && imm_i != 0 && imm_i % 16 == 0 && (-512..=496).contains(&imm_i) {
                    let i = imm_i as u32;
                    let h = (0b011 << 13)
                        | (((i >> 9) & 1) << 12)
                        | (2 << 7)
                        | (((i >> 4) & 1) << 6)
                        | (((i >> 6) & 1) << 5)
                        | (((i >> 7) & 3) << 3)
                        | (((i >> 5) & 1) << 2)
                        | 0b01;
                    return Some(h as u16); // c.addi16sp
                }
                if rs1 == 2 && compact(rd) && imm_i > 0 && imm_i % 4 == 0 && imm_i <= 1020 {
                    let u = imm_i as u32;
                    let h = (((u >> 4) & 3) << 11)
                        | (((u >> 6) & 0xF) << 7)
                        | (((u >> 2) & 1) << 6)
                        | (((u >> 3) & 1) << 5)
                        | (((rd - 8) as u32) << 2);
                    return Some(h as u16); // c.addi4spn
                }
                None
            }
            1 => {
                let sh = ((w >> 20) & 0x3F) as i128;
                if rs1 == rd && rd != 0 && sh != 0 && (w >> 26) & 0x3F == 0 {
                    let s = sh as u32;
                    Some(((((s >> 5) & 1) << 12) | ((rd as u32) << 7) | ((s & 0x1F) << 2) | 0b10) as u16)
                } else {
                    None
                }
            }
            5 => {
                let sh = ((w >> 20) & 0x3F) as i128;
                let hi = (w >> 26) & 0x3F;
                if rs1 == rd && compact(rd) && sh != 0 && (hi == 0 || hi == 0x10) {
                    Some(c_shift(0b100, if hi == 0x10 { 1 } else { 0 }, sh, rd - 8))
                } else {
                    None
                }
            }
            7 => {
                if rs1 == rd && compact(rd) && imm6(imm_i) {
                    Some(c_shift(0b100, 0b10, imm_i, rd - 8))
                } else {
                    None
                }
            }
            _ => None,
        },
        // OP-IMM-32
        0x1B => {
            if f3 == 0 && rs1 == rd && rd != 0 && imm6(imm_i) {
                Some(c_ci(1, imm_i, rd))
            } else {
                None
            }
        }
        // OP
        0x33 => match (f7, f3) {
            (0, 0) => {
                if rs1 == 0 && rd != 0 && rs2 != 0 {
                    Some(cc_mv_add(0, rd, rs2)) // c.mv
                } else if rd != 0 && (rs1 == rd || rs2 == rd) {
                    // `add` is commutative, so `add rd, rs, rd` folds too.
                    let other = if rs1 == rd { rs2 } else { rs1 };
                    if other != 0 {
                        Some(cc_mv_add(1, rd, other)) // c.add
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            // `sub` is not commutative: the compressed form must subtract rs2
            // from rd itself.
            (0x20, 0) if rs1 == rd && compact(rd) && compact(rs2) => Some(cc_alu(0, 0, rd, rs2)), // c.sub
            (0, 4) if compact(rd) => fold(rd, rs1, rs2).map(|r| cc_alu(0, 1, rd, r)), // c.xor
            (0, 6) if compact(rd) => fold(rd, rs1, rs2).map(|r| cc_alu(0, 2, rd, r)), // c.or
            (0, 7) if compact(rd) => fold(rd, rs1, rs2).map(|r| cc_alu(0, 3, rd, r)), // c.and
            _ => None,
        },
        // OP-32
        0x3B => match (f7, f3) {
            (0, 0) if compact(rd) => fold(rd, rs1, rs2).map(|r| cc_alu(1, 1, rd, r)), // c.addw
            (0x20, 0) if rs1 == rd && compact(rd) && compact(rs2) => {
                Some(cc_alu(1, 0, rd, rs2)) // c.subw
            }
            _ => None,
        },
        // LUI
        0x37 => {
            let v = ((w as i32) >> 12) as i128;
            if rd != 0 && rd != 2 && v != 0 && imm6(v) {
                Some(c_ci(3, v, rd))
            } else {
                None
            }
        }
        // JAL (only the `j` pseudo reaches here, see `encode`)
        0x6F => {
            if rd != 0 {
                return None;
            }
            let raw = (((w >> 31) & 1) << 20)
                | (((w >> 12) & 0xFF) << 12)
                | (((w >> 20) & 1) << 11)
                | (((w >> 21) & 0x3FF) << 1);
            let imm = ((raw as i32) << 11 >> 11) as i128;
            if (-2048..=2046).contains(&imm) {
                Some(c_cj(imm))
            } else {
                None
            }
        }
        // JALR (only the `jr`/`ret` pseudos reach here, see `encode`)
        0x67 => {
            if f3 == 0 && imm_i == 0 && rs1 != 0 && (rd == 0 || rd == 1) {
                Some(cc_mv_add(if rd == 1 { 1 } else { 0 }, rs1, 0))
            } else {
                None
            }
        }
        // BRANCH
        0x63 => {
            if f3 > 1 || rs2 != 0 || !compact(rs1) {
                return None;
            }
            let raw = (((w >> 31) & 1) << 12)
                | (((w >> 7) & 1) << 11)
                | (((w >> 25) & 0x3F) << 5)
                | (((w >> 8) & 0xF) << 1);
            let imm = ((raw as i32) << 19 >> 19) as i128;
            if (-256..=254).contains(&imm) {
                Some(c_cb(0b110 + f3, imm, rs1 - 8))
            } else {
                None
            }
        }
        // LOAD (integer and `fld`)
        0x03 | 0x07 => {
            if imm_i < 0 {
                return None;
            }
            let off = imm_i as u32;
            let fld = op == 0x07;
            match f3 {
                2 if !fld => {
                    if off % 4 != 0 {
                        return None;
                    }
                    if rs1 == 2 && rd != 0 && off <= 252 {
                        Some(cc_lwsp(off, rd))
                    } else if compact(rs1) && compact(rd) && off <= 124 {
                        Some(cc_mem(0b010, off, rs1 - 8, rd - 8, 4))
                    } else {
                        None
                    }
                }
                3 => {
                    if off % 8 != 0 {
                        return None;
                    }
                    let f3c = if fld { 0b001 } else { 0b011 };
                    if rs1 == 2 && rd != 0 && off <= 504 {
                        Some(if fld { (cc_ldsp(off, rd) & 0x1FFF) | (0b001 << 13) } else { cc_ldsp(off, rd) })
                    } else if compact(rs1) && compact(rd) && off <= 248 {
                        Some(cc_mem(f3c, off, rs1 - 8, rd - 8, 8))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        // STORE (integer and `fsd`)
        0x23 | 0x27 => {
            if imm_s < 0 {
                return None;
            }
            let off = imm_s as u32;
            let fsd = op == 0x27;
            match f3 {
                2 if !fsd => {
                    if off % 4 != 0 {
                        return None;
                    }
                    if rs1 == 2 && off <= 252 {
                        Some(cc_swsp(off, rs2))
                    } else if compact(rs1) && compact(rs2) && off <= 124 {
                        Some(cc_mem(0b110, off, rs1 - 8, rs2 - 8, 4))
                    } else {
                        None
                    }
                }
                3 => {
                    if off % 8 != 0 {
                        return None;
                    }
                    let f3c = if fsd { 0b101 } else { 0b111 };
                    if rs1 == 2 && off <= 504 {
                        Some(if fsd { (cc_sdsp(off, rs2) & 0x1FFF) | (0b101 << 13) } else { cc_sdsp(off, rs2) })
                    } else if compact(rs1) && compact(rs2) && off <= 248 {
                        Some(cc_mem(f3c, off, rs1 - 8, rs2 - 8, 8))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        // SYSTEM
        0x73 if w == 0x0010_0073 => Some(0x9002), // c.ebreak
        _ => None,
    }
}

fn encode(ctx: &EncodeCtx<'_>, insn: &ParsedInsn) -> Result<Encoded, Diagnostic> {
    let enc = encode_raw(ctx, insn)?;
    if ctx.flags & crate::ast::FLAG_RVC == 0 || !enc.relocs.is_empty() {
        return Ok(enc);
    }
    // A pseudo-instruction that expands to several words (`li`) is compressed
    // word by word, which is what GNU `as` does when it picks the expansion.
    if enc.bytes.len() > 4 && enc.bytes.len() % 4 == 0 {
        let mut out = Vec::with_capacity(enc.bytes.len());
        for chunk in enc.bytes.chunks_exact(4) {
            let w = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            match compress(w) {
                Some(h) => out.extend_from_slice(&h.to_le_bytes()),
                None => out.extend_from_slice(chunk),
            }
        }
        return Ok(Encoded::with_bytes(out));
    }
    if enc.bytes.len() != 4 {
        return Ok(enc);
    }
    let w = u32::from_le_bytes([enc.bytes[0], enc.bytes[1], enc.bytes[2], enc.bytes[3]]);
    // GNU `as` only shrinks the `j`/`jr`/`ret` pseudos; an explicit `jal` or
    // `jalr` always keeps its 32-bit encoding.
    let pseudo = match w & 0x7F {
        0x6F => insn.mnemonic == "j",
        0x67 => {
            insn.mnemonic == "jr"
                || insn.mnemonic == "ret"
                // The one-operand `jalr rs` pseudo is `jalr ra, 0(rs)`, which
                // GNU `as` shrinks to `c.jalr`; the explicit forms keep 32 bits.
                || (insn.mnemonic == "jalr" && insn.operands.len() == 1)
        }
        _ => true,
    };
    if !pseudo {
        return Ok(enc);
    }
    match compress(w) {
        Some(h) => Ok(half(h)),
        None => Ok(enc),
    }
}

fn encode_compressed(ctx: &EncodeCtx<'_>, insn: &ParsedInsn) -> Result<Option<Encoded>, Diagnostic> {
    let ops = &insn.operands;
    let sp = insn.span;
    let m = insn.mnemonic.as_str();
    let out = match m {
        "c.addi" | "c.addiw" | "c.li" | "c.lui" | "c.slli" | "c.srli" | "c.srai" | "c.andi"
        | "c.mv" | "c.add" | "c.sub" | "c.xor" | "c.or" | "c.and" | "c.subw" | "c.addw"
        | "c.j" | "c.beqz" | "c.bnez" | "c.jr" | "c.jalr" | "c.lw" | "c.ld" | "c.sw"
        | "c.sd" | "c.lwsp" | "c.ldsp" | "c.swsp" | "c.sdsp" | "c.addi4spn" | "c.addi16sp" => m,
        _ => return Ok(None),
    };

    // Unary-with-immediate forms.
    if matches!(out, "c.addi" | "c.li" | "c.addiw") {
        expect_ops(ctx, insn, 2)?;
        let rd = need_reg(ctx, &ops[0], sp)?;
        let v = ctx.require_abs(need_expr(ctx, &ops[1], sp)?)?;
        let bits = 6;
        if !fits_signed(v, bits) {
            return Err(ctx.err(
                Code::IMM_RANGE,
                sp,
                format!("immediate {} does not fit in a signed {}-bit field", v, bits),
            ));
        }
        if out != "c.addiw" && rd == 0 {
            return Err(ctx.err(Code::OPERAND_TYPE, sp, "the destination register cannot be x0"));
        }
        let f3 = if out == "c.addiw" { 1 } else if out == "c.li" { 2 } else { 0 };
        return Ok(Some(half(c_ci(f3, v, rd))));
    }

    if out == "c.lui" {
        expect_ops(ctx, insn, 2)?;
        let rd = need_reg(ctx, &ops[0], sp)?;
        let raw = ctx.require_abs(need_expr(ctx, &ops[1], sp)?)?;
        // Accept either the 6-bit field or a value that is a multiple of 4096.
        let v = if raw % 4096 == 0 && raw / 4096 != 0 && fits_signed(raw / 4096, 6) {
            raw / 4096
        } else {
            raw
        };
        if !fits_signed(v, 6) || v == 0 {
            return Err(ctx.err(
                Code::IMM_RANGE,
                sp,
                format!("`c.lui` immediate {} must be a nonzero 6-bit field", raw),
            ));
        }
        if rd == 0 || rd == 2 {
            return Err(ctx.err(Code::OPERAND_TYPE, sp, "`c.lui` cannot write x0 or x2"));
        }
        return Ok(Some(half(c_ci(3, v, rd))));
    }

    if out == "c.addi16sp" {
        let imm_op = if ops.len() == 2 {
            let base = need_reg(ctx, &ops[0], sp)?;
            if base != 2 {
                return Err(ctx.err(
                    Code::BAD_ADDRESSING,
                    sp,
                    "`c.addi16sp` always adjusts the stack pointer",
                ));
            }
            &ops[1]
        } else {
            expect_ops(ctx, insn, 1)?;
            &ops[0]
        };
        let v = ctx.require_abs(need_expr(ctx, imm_op, sp)?)?;
        if v % 16 != 0 || !fits_signed(v, 10) || v == 0 {
            return Err(ctx.err(
                Code::IMM_RANGE,
                sp,
                "`c.addi16sp` immediate must be a nonzero multiple of 16 in -512..496",
            ));
        }
        let i = v as u32;
        let h = (0b011u32 << 13)
            | (((i >> 9) & 1) << 12)
            | (2u32 << 7)
            | (((i >> 4) & 1) << 6)
            | (((i >> 6) & 1) << 5)
            | (((i >> 7) & 3) << 3)
            | (((i >> 5) & 1) << 2)
            | 0b01;
        return Ok(Some(half(h as u16)));
    }

    if out == "c.addi4spn" {
        let imm_op = if ops.len() == 3 {
            let base = need_reg(ctx, &ops[1], sp)?;
            if base != 2 {
                return Err(ctx.err(
                    Code::BAD_ADDRESSING,
                    sp,
                    "`c.addi4spn` always adds to the stack pointer",
                ));
            }
            &ops[2]
        } else {
            expect_ops(ctx, insn, 2)?;
            &ops[1]
        };
        let rdp = need_creg(ctx, &ops[0], sp)?;
        let v = ctx.require_abs(need_expr(ctx, imm_op, sp)?)?;
        if v <= 0 || v % 4 != 0 || v > 1020 {
            return Err(ctx.err(
                Code::IMM_RANGE,
                sp,
                "`c.addi4spn` immediate must be a nonzero multiple of 4 up to 1020",
            ));
        }
        let u = v as u32;
        let h = (((u >> 4) & 3) << 11)
            | (((u >> 6) & 0xF) << 7)
            | (((u >> 2) & 1) << 6)
            | (((u >> 3) & 1) << 5)
            | ((rdp as u32) << 2)
            | 0b00;
        return Ok(Some(half(h as u16)));
    }

    if matches!(out, "c.slli" | "c.srli" | "c.srai") {
        expect_ops(ctx, insn, 2)?;
        if out == "c.slli" {
            let rd = need_reg(ctx, &ops[0], sp)?;
            if rd == 0 {
                return Err(ctx.err(Code::OPERAND_TYPE, sp, "`c.slli` cannot write x0"));
            }
            let sh = imm_shamt(ctx, need_expr(ctx, &ops[1], sp)?, 6)?;
            let s = sh as u32;
            let h = (((s >> 5) & 1) << 12) | ((rd as u32) << 7) | ((s & 0x1F) << 2) | 0b10;
            return Ok(Some(half(h as u16)));
        }
        let rdp = need_creg(ctx, &ops[0], sp)?;
        let sh = imm_shamt(ctx, need_expr(ctx, &ops[1], sp)?, 6)?;
        let f2 = if out == "c.srai" { 1 } else { 0 };
        return Ok(Some(half(c_shift(0b100, f2, sh, rdp))));
    }

    if out == "c.andi" {
        expect_ops(ctx, insn, 2)?;
        let rdp = need_creg(ctx, &ops[0], sp)?;
        let v = ctx.require_abs(need_expr(ctx, &ops[1], sp)?)?;
        if !fits_signed(v, 6) {
            return Err(ctx.err(
                Code::IMM_RANGE,
                sp,
                format!("immediate {} does not fit in a signed 6-bit field", v),
            ));
        }
        return Ok(Some(half(c_shift(0b100, 0b10, v, rdp))));
    }

    if matches!(out, "c.sub" | "c.xor" | "c.or" | "c.and" | "c.subw" | "c.addw") {
        expect_ops(ctx, insn, 2)?;
        let rdp = need_creg(ctx, &ops[0], sp)?;
        let rs2p = need_creg(ctx, &ops[1], sp)?;
        let (b12, f2) = match out {
            "c.sub" => (0u32, 0u32),
            "c.xor" => (0, 1),
            "c.or" => (0, 2),
            "c.and" => (0, 3),
            "c.subw" => (1, 0),
            _ => (1, 1),
        };
        let h = (0b100u32 << 13)
            | (0b11 << 10)
            | (b12 << 12)
            | ((rdp as u32) << 7)
            | (f2 << 5)
            | ((rs2p as u32) << 2)
            | 0b01;
        return Ok(Some(half(h as u16)));
    }

    if matches!(out, "c.mv" | "c.add") {
        expect_ops(ctx, insn, 2)?;
        let rd = need_reg(ctx, &ops[0], sp)?;
        let rs2 = need_reg(ctx, &ops[1], sp)?;
        if rd == 0 || rs2 == 0 {
            return Err(ctx.err(Code::OPERAND_TYPE, sp, "`c.mv`/`c.add` need nonzero registers"));
        }
        let b12 = if out == "c.add" { 1u32 } else { 0 };
        let h = (0b100u32 << 13) | (b12 << 12) | ((rd as u32) << 7) | ((rs2 as u32) << 2) | 0b10;
        return Ok(Some(half(h as u16)));
    }

    if matches!(out, "c.jr" | "c.jalr") {
        expect_ops(ctx, insn, 1)?;
        let rs1 = need_reg(ctx, &ops[0], sp)?;
        if rs1 == 0 {
            return Err(ctx.err(Code::OPERAND_TYPE, sp, "`c.jr`/`c.jalr` need a nonzero register"));
        }
        let b12 = if out == "c.jalr" { 1u32 } else { 0 };
        let h = (0b100u32 << 13) | (b12 << 12) | ((rs1 as u32) << 7) | 0b10;
        return Ok(Some(half(h as u16)));
    }

    if out == "c.j" {
        expect_ops(ctx, insn, 1)?;
        let e = need_expr(ctx, &ops[0], sp)?;
        let d = checked_disp(ctx, e, 12)?;
        return Ok(Some(half(c_cj(d))));
    }

    if out == "c.beqz" || out == "c.bnez" {
        expect_ops(ctx, insn, 2)?;
        let rs1p = need_creg(ctx, &ops[0], sp)?;
        let e = need_expr(ctx, &ops[1], sp)?;
        let d = checked_disp(ctx, e, 9)?;
        let f3 = if out == "c.beqz" { 0b110 } else { 0b111 };
        return Ok(Some(half(c_cb(f3, d, rs1p))));
    }

    // Loads and stores.
    let (f3, is_store, sp_form, scale) = match out {
        "c.lw" => (0b010u32, false, false, 4i128),
        "c.ld" => (0b011, false, false, 8),
        "c.sw" => (0b110, true, false, 4),
        "c.sd" => (0b111, true, false, 8),
        "c.lwsp" => (0b010, false, true, 4),
        "c.ldsp" => (0b011, false, true, 8),
        "c.swsp" => (0b110, true, true, 4),
        _ => (0b111, true, true, 8), // c.sdsp
    };
    expect_ops(ctx, insn, 2)?;
    let mem = need_mem(ctx, &ops[1], sp)?;
    let (base, _) = mem_parts(ctx, mem, sp)?;
    let off = ctx.require_abs(&mem.disp)?;
    if off < 0 || off % scale != 0 {
        return Err(ctx.err(
            Code::IMM_RANGE,
            sp,
            format!("compressed load/store offset {} must be a non-negative multiple of {}", off, scale),
        ));
    }
    let u = off as u32;
    let h = if sp_form {
        let limit = if scale == 8 { 504 } else { 252 };
        if off > limit {
            return Err(ctx.err(
                Code::IMM_RANGE,
                sp,
                format!("compressed stack offset {} is out of range (max {})", off, limit),
            ));
        }
        if !is_store && base != 2 {
            return Err(ctx.err(
                Code::BAD_ADDRESSING,
                sp,
                "the stack form of this instruction requires the `sp` base register",
            ));
        }
        let reg = need_reg(ctx, &ops[0], sp)?;
        if !is_store && reg == 0 {
            return Err(ctx.err(Code::OPERAND_TYPE, sp, "the destination register cannot be x0"));
        }
        if scale == 8 {
            if is_store {
                // c.sdsp: uimm[5:3] @ 12:10, uimm[8:6] @ 9:7, rs2 @ 6:2
                (f3 << 13) | (((u >> 3) & 7) << 10) | (((u >> 6) & 7) << 7) | ((reg as u32) << 2) | 0b10
            } else {
                // c.ldsp: uimm[5] @ 12, rd @ 11:7, uimm[4:3] @ 6:5, uimm[8:6] @ 4:2
                (f3 << 13) | (((u >> 5) & 1) << 12) | ((reg as u32) << 7) | (((u >> 3) & 3) << 5) | (((u >> 6) & 7) << 2) | 0b10
            }
        } else if is_store {
            // c.swsp: uimm[5:2] @ 12:9, uimm[7:6] @ 8:7, rs2 @ 6:2
            (f3 << 13) | (((u >> 2) & 0xF) << 9) | (((u >> 6) & 3) << 7) | ((reg as u32) << 2) | 0b10
        } else {
            // c.lwsp: uimm[5] @ 12, rd @ 11:7, uimm[4:2] @ 6:4, uimm[7:6] @ 3:2
            (f3 << 13) | (((u >> 5) & 1) << 12) | ((reg as u32) << 7) | (((u >> 2) & 7) << 4) | (((u >> 6) & 3) << 2) | 0b10
        }
    } else {
        if base < 8 || base > 15 {
            return Err(ctx.err(
                Code::BAD_ADDRESSING,
                sp,
                "the compressed form requires a base register in x8-x15",
            ));
        }
        let rp = base - 8;
        let limit = if scale == 8 { 248 } else { 124 };
        if off > limit {
            return Err(ctx.err(
                Code::IMM_RANGE,
                sp,
                format!("compressed offset {} is out of range (max {})", off, limit),
            ));
        }
        let other = if is_store {
            need_creg(ctx, &ops[0], sp)?
        } else {
            need_creg(ctx, &ops[0], sp)?
        };
        if scale == 8 {
            (f3 << 13) | (((u >> 3) & 7) << 10) | ((rp as u32) << 7) | (((u >> 6) & 3) << 5) | ((other as u32) << 2)
        } else {
            (f3 << 13) | (((u >> 3) & 7) << 10) | ((rp as u32) << 7) | (((u >> 2) & 1) << 6) | (((u >> 6) & 1) << 5) | ((other as u32) << 2)
        }
    };
    Ok(Some(half(h as u16)))
}
