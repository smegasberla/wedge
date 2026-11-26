//! x86-64 backend.
//!
//! Handles both Intel and AT&T dialect sources (the parser normalizes AT&T
//! operand order, so this module always sees destination-first operands).
//!
//! Encoding covers the ModR/M + SIB machinery, REX prefixes (including the
//! tricky `spl`/`bpl`/`sil`/`dil` vs `ah`/`ch`/`dh`/`bh` distinction), legacy
//! prefixes, immediate sizing and PC-relative relaxation for `jmp`/`jcc`.

use crate::ast::{Expr, Mem, Operand, ParsedInsn, Writeback};
use crate::diag::{Code, Diagnostic};
use crate::expr::EvalValue;
use crate::lexer::LexConfig;
use crate::limits::Limits;
use crate::source::Span;
use crate::target::{
    put_field, EncodeCtx, Encoded, Field, RegClass, RegInfo, RelocKind, Target,
};

pub struct X86_64Backend;

pub static X86_64: X86_64Backend = X86_64Backend;

impl Target for X86_64Backend {
    fn arch(&self) -> crate::target::Arch {
        crate::target::Arch::X86_64
    }

    fn elf_machine(&self) -> u16 {
        62 // EM_X86_64
    }

    fn lex_config(&self, limits: &Limits) -> LexConfig {
        LexConfig {
            line_comments: &["#"],
            hash_immediate: false,
            char_consts: true,
            max_line_len: limits.max_line_len,
            max_tokens: limits.max_tokens,
        }
    }

    fn align_is_pow2(&self) -> bool {
        false
    }

    fn word_size(&self) -> u8 {
        2
    }

    fn insn_align(&self) -> u64 {
        1
    }

    fn default_syntax(&self) -> crate::ast::Syntax {
        crate::ast::Syntax::Att
    }

    fn parse_reg(&self, name: &str) -> Option<RegInfo> {
        parse_reg(name)
    }

    fn encode(&self, ctx: &EncodeCtx<'_>, insn: &ParsedInsn) -> Result<Encoded, Diagnostic> {
        encode(ctx, insn)
    }

    fn reloc_type(&self, kind: RelocKind) -> Option<u32> {
        Some(match kind {
            RelocKind::Abs64 => 1,   // R_X86_64_64
            RelocKind::Pc32 => 2,    // R_X86_64_PC32
            RelocKind::Plt32 => 4,   // R_X86_64_PLT32
            RelocKind::Abs32 => 10,  // R_X86_64_32
            RelocKind::Abs32S => 11, // R_X86_64_32S
            _ => return None,
        })
    }

    fn data_reloc(&self, bits: u32) -> Option<RelocKind> {
        match bits {
            64 => Some(RelocKind::Abs64),
            32 => Some(RelocKind::Abs32S),
            _ => None,
        }
    }

    fn code_padding(&self, count: usize) -> Vec<u8> {
        nop_padding(count)
    }
}

// ---------------------------------------------------------------------------
// Registers
// ---------------------------------------------------------------------------

fn parse_reg(name: &str) -> Option<RegInfo> {
    use RegClass::*;
    if let Some(rest) = name.strip_prefix("xmm") {
        let n: u8 = rest.parse().ok()?;
        return if n < 16 {
            Some(RegInfo { num: n, size: 16, class: Vector })
        } else {
            None
        };
    }
    let (class, num, size) = match name {
        "rax" => (Gpr, 0, 8),
        "rcx" => (Gpr, 1, 8),
        "rdx" => (Gpr, 2, 8),
        "rbx" => (Gpr, 3, 8),
        "rsp" => (Gpr, 4, 8),
        "rbp" => (Gpr, 5, 8),
        "rsi" => (Gpr, 6, 8),
        "rdi" => (Gpr, 7, 8),
        "eax" => (Gpr, 0, 4),
        "ecx" => (Gpr, 1, 4),
        "edx" => (Gpr, 2, 4),
        "ebx" => (Gpr, 3, 4),
        "esp" => (Gpr, 4, 4),
        "ebp" => (Gpr, 5, 4),
        "esi" => (Gpr, 6, 4),
        "edi" => (Gpr, 7, 4),
        "ax" => (Gpr, 0, 2),
        "cx" => (Gpr, 1, 2),
        "dx" => (Gpr, 2, 2),
        "bx" => (Gpr, 3, 2),
        "sp" => (Gpr, 4, 2),
        "bp" => (Gpr, 5, 2),
        "si" => (Gpr, 6, 2),
        "di" => (Gpr, 7, 2),
        "al" => (Gpr, 0, 1),
        "cl" => (Gpr, 1, 1),
        "dl" => (Gpr, 2, 1),
        "bl" => (Gpr, 3, 1),
        "ah" => (GprHigh8, 4, 1),
        "ch" => (GprHigh8, 5, 1),
        "dh" => (GprHigh8, 6, 1),
        "bh" => (GprHigh8, 7, 1),
        "spl" => (GprLow8, 4, 1),
        "bpl" => (GprLow8, 5, 1),
        "sil" => (GprLow8, 6, 1),
        "dil" => (GprLow8, 7, 1),
        "rip" => (Special, 0, 8),
        "eip" => (Special, 0, 4),
        _ => {
            let rest = name.strip_prefix('r')?;
            let (digits, suffix) = match rest.find(|c: char| !c.is_ascii_digit()) {
                Some(i) => (&rest[..i], &rest[i..]),
                None => (rest, ""),
            };
            if digits.is_empty() {
                return None;
            }
            let num: u8 = digits.parse().ok()?;
            if !(8..=15).contains(&num) {
                return None;
            }
            match suffix {
                "" => (Gpr, num, 8),
                "d" => (Gpr, num, 4),
                "w" => (Gpr, num, 2),
                "b" => (GprLow8, num, 1),
                _ => return None,
            }
        }
    };
    Some(RegInfo { num, size, class })
}

#[derive(Clone, Copy, Debug)]
struct Reg {
    num: u8,
    size: u8,
    class: RegClass,
}

impl Reg {
    fn from(info: RegInfo) -> Reg {
        Reg { num: info.num, size: info.size, class: info.class }
    }

    fn is_high8(self) -> bool {
        self.class == RegClass::GprHigh8
    }

}

// ---------------------------------------------------------------------------
// Operands
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum XOp {
    R(Reg),
    M(Mem),
    I(Expr),
}

impl XOp {
    fn size(&self) -> Option<u8> {
        match self {
            XOp::R(r) => Some(r.size),
            XOp::M(m) => m.size_hint,
            XOp::I(_) => None,
        }
    }

    fn reg(&self) -> Option<Reg> {
        match self {
            XOp::R(r) => Some(*r),
            _ => None,
        }
    }

    fn span(&self) -> Span {
        match self {
            XOp::R(_) => Span::dummy(),
            XOp::M(m) => m.disp.span,
            XOp::I(e) => e.span,
        }
    }
}

fn convert_ops(ctx: &EncodeCtx<'_>, insn: &ParsedInsn) -> Result<Vec<XOp>, Diagnostic> {
    let mut out = Vec::with_capacity(insn.operands.len());
    for op in &insn.operands {
        match op {
            Operand::Reg(name) => {
                let info = parse_reg(name).ok_or_else(|| {
                    ctx.err(
                        Code::UNKNOWN_REGISTER,
                        insn.span,
                        format!("unknown register `{}`", name),
                    )
                })?;
                out.push(XOp::R(Reg::from(info)));
            }
            Operand::Mem(m) => {
                if m.writeback != Writeback::None {
                    return Err(ctx.err(
                        Code::BAD_ADDRESSING,
                        m.disp.span,
                        "writeback is not an x86 addressing mode",
                    ));
                }
                if let Some(base) = &m.base {
                    let r = parse_reg(base).ok_or_else(|| {
                        ctx.err(
                            Code::UNKNOWN_REGISTER,
                            m.disp.span,
                            format!("unknown base register `{}`", base),
                        )
                    })?;
                    if r.size != 8 || r.class == RegClass::Special {
                        return Err(ctx.err(
                            Code::BAD_ADDRESSING,
                            m.disp.span,
                            format!("base register `{}` must be a 64-bit general register", base),
                        ));
                    }
                }
                if let Some(index) = &m.index {
                    let r = parse_reg(index).ok_or_else(|| {
                        ctx.err(
                            Code::UNKNOWN_REGISTER,
                            m.disp.span,
                            format!("unknown index register `{}`", index),
                        )
                    })?;
                    if r.size != 8 || r.class == RegClass::Special {
                        return Err(ctx.err(
                            Code::BAD_ADDRESSING,
                            m.disp.span,
                            format!("index register `{}` must be a 64-bit general register", index),
                        ));
                    }
                    if r.num & 7 == 4 {
                        return Err(ctx.err(
                            Code::BAD_ADDRESSING,
                            m.disp.span,
                            "`rsp` cannot be used as an index register",
                        ));
                    }
                }
                if m.rip && (m.base.is_some() || m.index.is_some()) {
                    return Err(ctx.err(
                        Code::BAD_ADDRESSING,
                        m.disp.span,
                        "RIP-relative addressing cannot combine with other registers",
                    ));
                }
                out.push(XOp::M(m.clone()));
            }
            Operand::Expr(e) => out.push(XOp::I(e.clone())),
            Operand::Float(_) => {
                return Err(ctx.err(
                    Code::OPERAND_TYPE,
                    insn.span,
                    "a floating-point literal is not a valid x86-64 instruction operand",
                ))
            }
            Operand::Str(_) => {
                return Err(ctx.err(
                    Code::OPERAND_TYPE,
                    insn.span,
                    "a string literal is not a valid instruction operand",
                ))
            }
            Operand::RegList(_) => {
                return Err(ctx.err(
                    Code::OPERAND_TYPE,
                    insn.span,
                    "register lists are not an x86 operand form",
                ))
            }
            Operand::Modifier(m) => {
                return Err(ctx.err(
                    Code::OPERAND_TYPE,
                    insn.span,
                    format!("`{}` is not an x86 operand modifier", m),
                ))
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Mnemonics
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mn {
    Mov,
    Movabs,
    Lea,
    Push,
    Pop,
    Add,
    Or,
    Adc,
    Sbb,
    And,
    Sub,
    Xor,
    Cmp,
    Test,
    Inc,
    Dec,
    Neg,
    Not,
    Imul,
    Mul,
    Div,
    Idiv,
    Shl,
    Shr,
    Sar,
    Rol,
    Ror,
    Jmp,
    Call,
    Ret,
    Jcc(u8),
    Setcc(u8),
    Cmovcc(u8),
    Movzx(u8),
    Movsx(u8),
    Movsxd,
    Nop,
    Int3,
    Hlt,
    Syscall,
    Ud2,
    Leave,
    Cld,
    Cdq,
    Cqo,
    Cwde,
    Cdqe,
    Endbr64,
    Int,
}

fn condition(name: &str) -> Option<u8> {
    Some(match name {
        "o" => 0,
        "no" => 1,
        "b" | "c" | "nae" => 2,
        "ae" | "nb" | "nc" => 3,
        "e" | "z" => 4,
        "ne" | "nz" => 5,
        "be" | "na" => 6,
        "a" | "nbe" => 7,
        "s" => 8,
        "ns" => 9,
        "p" | "pe" => 10,
        "np" | "po" => 11,
        "l" | "nge" => 12,
        "ge" | "nl" => 13,
        "le" | "ng" => 14,
        "g" | "nle" => 15,
        _ => return None,
    })
}

fn suffix_size(c: char) -> Option<u8> {
    Some(match c {
        'b' => 1,
        'w' => 2,
        'l' => 4,
        'q' => 8,
        _ => return None,
    })
}

/// Longest AT&T-style suffix we understand, for `movzbq`-style spellings.
fn two_letter_forms(name: &str) -> Option<(Mn, Option<u8>)> {
    Some(match name {
        "movzb" | "movzbl" | "movzbw" | "movzbq" => (Mn::Movzx(1), dest_suffix(name)),
        "movzw" | "movzwl" | "movzwq" => (Mn::Movzx(2), dest_suffix(name)),
        "movsb" | "movsbl" | "movsbw" | "movsbq" => (Mn::Movsx(1), dest_suffix(name)),
        "movsw" | "movswl" | "movswq" => (Mn::Movsx(2), dest_suffix(name)),
        "movsl" | "movslq" => (Mn::Movsxd, dest_suffix(name)),
        _ => return None,
    })
}

fn dest_suffix(name: &str) -> Option<u8> {
    suffix_size(name.chars().last()?)
}

fn classify(name: &str) -> Option<(Mn, Option<u8>)> {
    if let Some(x) = two_letter_forms(name) {
        return Some(x);
    }
    // Condition-code families.
    if let Some(rest) = name.strip_prefix("set") {
        if let Some(cc) = condition(rest) {
            return Some((Mn::Setcc(cc), None));
        }
    }
    if let Some(rest) = name.strip_prefix("cmov") {
        if let Some(cc) = condition(rest) {
            return Some((Mn::Cmovcc(cc), None));
        }
    }
    if let Some(rest) = name.strip_prefix('j') {
        if let Some(cc) = condition(rest) {
            return Some((Mn::Jcc(cc), None));
        }
    }
    let direct = match name {
        "mov" => Some(Mn::Mov),
        "movabs" | "movabsq" | "movabsl" => Some(Mn::Movabs),
        "lea" => Some(Mn::Lea),
        "push" | "pushq" => Some(Mn::Push),
        "pop" | "popq" => Some(Mn::Pop),
        "add" => Some(Mn::Add),
        "or" => Some(Mn::Or),
        "adc" => Some(Mn::Adc),
        "sbb" => Some(Mn::Sbb),
        "and" => Some(Mn::And),
        "sub" => Some(Mn::Sub),
        "xor" => Some(Mn::Xor),
        "cmp" => Some(Mn::Cmp),
        "test" => Some(Mn::Test),
        "inc" => Some(Mn::Inc),
        "dec" => Some(Mn::Dec),
        "neg" => Some(Mn::Neg),
        "not" => Some(Mn::Not),
        "imul" => Some(Mn::Imul),
        "mul" => Some(Mn::Mul),
        "div" => Some(Mn::Div),
        "idiv" => Some(Mn::Idiv),
        "shl" | "sal" => Some(Mn::Shl),
        "shr" => Some(Mn::Shr),
        "sar" => Some(Mn::Sar),
        "rol" => Some(Mn::Rol),
        "ror" => Some(Mn::Ror),
        "jmp" => Some(Mn::Jmp),
        "call" => Some(Mn::Call),
        "ret" | "retn" => Some(Mn::Ret),
        "movzx" => Some(Mn::Movzx(0)),
        "movsx" => Some(Mn::Movsx(0)),
        "movsxd" => Some(Mn::Movsxd),
        "nop" => Some(Mn::Nop),
        "int3" => Some(Mn::Int3),
        "hlt" => Some(Mn::Hlt),
        "syscall" => Some(Mn::Syscall),
        "ud2" => Some(Mn::Ud2),
        "leave" => Some(Mn::Leave),
        "cld" => Some(Mn::Cld),
        "cltd" | "cdq" => Some(Mn::Cdq),
        "cqto" | "cqo" => Some(Mn::Cqo),
        "cwtl" | "cwde" => Some(Mn::Cwde),
        "cltq" | "cdqe" => Some(Mn::Cdqe),
        "endbr64" => Some(Mn::Endbr64),
        "int" => Some(Mn::Int),
        _ => None,
    };
    if let Some(m) = direct {
        // Suffixed spellings: `movl`, `addq`, ...
        let size = match (m, name.chars().last()) {
            (Mn::Mov, Some('b')) => None,
            _ => None,
        };
        return Some((m, size));
    }
    // `movl`, `addq`, `pushq` (already handled), ...
    let mut chars = name.chars();
    let last = chars.next_back()?;
    let base = chars.as_str();
    let size = suffix_size(last)?;
    let base_mn = match base {
        "mov" => Mn::Mov,
        "add" => Mn::Add,
        "or" => Mn::Or,
        "adc" => Mn::Adc,
        "sbb" => Mn::Sbb,
        "and" => Mn::And,
        "sub" => Mn::Sub,
        "xor" => Mn::Xor,
        "cmp" => Mn::Cmp,
        "test" => Mn::Test,
        "lea" => Mn::Lea,
        "push" => Mn::Push,
        "pop" => Mn::Pop,
        "inc" => Mn::Inc,
        "dec" => Mn::Dec,
        "neg" => Mn::Neg,
        "not" => Mn::Not,
        "imul" => Mn::Imul,
        "mul" => Mn::Mul,
        "div" => Mn::Div,
        "idiv" => Mn::Idiv,
        "shl" | "sal" => Mn::Shl,
        "shr" => Mn::Shr,
        "sar" => Mn::Sar,
        "rol" => Mn::Rol,
        "ror" => Mn::Ror,
        "jmp" => Mn::Jmp,
        "call" => Mn::Call,
        "ret" => Mn::Ret,
        _ => return None,
    };
    Some((base_mn, Some(size)))
}

// ---------------------------------------------------------------------------
// Encoding machinery
// ---------------------------------------------------------------------------

struct DispPlan {
    field: Field,
    size: u8,
    kind: RelocKind,
}

struct ModRmPlan {
    modrm: u8,
    sib: Option<u8>,
    disp: Option<DispPlan>,
    /// RIP-relative displacement resolved at finish time (needs total length).
    rip: Option<Expr>,
    rex_x: u8,
    rex_b: u8,
}

struct Plan<'a> {
    ctx: &'a EncodeCtx<'a>,
    span: Span,
    prefix: Vec<u8>,
    rex_w: bool,
    rex_r: u8,
    force_rex: bool,
    forbid_rex: bool,
    opcode: Vec<u8>,
    rm: Option<ModRmPlan>,
    imm: Option<(Field, u8, RelocKind)>,
}

impl<'a> Plan<'a> {
    fn new(ctx: &'a EncodeCtx<'a>, span: Span) -> Plan<'a> {
        Plan {
            ctx,
            span,
            prefix: Vec::new(),
            rex_w: false,
            rex_r: 0,
            force_rex: false,
            forbid_rex: false,
            opcode: Vec::new(),
            rm: None,
            imm: None,
        }
    }

    fn finish(self) -> Result<Encoded, Diagnostic> {
        let mut out = Encoded::new();
        out.bytes.extend_from_slice(&self.prefix);
        let (rex_x, rex_b) = match &self.rm {
            Some(p) => (p.rex_x, p.rex_b),
            None => (0, 0),
        };
        let needs_rex = self.rex_w || self.rex_r != 0 || rex_x != 0 || rex_b != 0 || self.force_rex;
        if needs_rex {
            if self.forbid_rex {
                return Err(self.ctx.err(
                    Code::REGISTER_SIZE,
                    self.span,
                    "`ah`/`ch`/`dh`/`bh` cannot be used with a REX prefix (use `spl`/`bpl`/`sil`/`dil`)",
                ));
            }
            let byte = 0x40
                | ((self.rex_w as u8) << 3)
                | ((self.rex_r & 1) << 2)
                | ((rex_x & 1) << 1)
                | (rex_b & 1);
            out.bytes.push(byte);
        }
        out.bytes.extend_from_slice(&self.opcode);
        if let Some(plan) = &self.rm {
            out.bytes.push(plan.modrm);
            if let Some(sib) = plan.sib {
                out.bytes.push(sib);
            }
            if let Some(rip_expr) = &plan.rip {
                // RIP-relative: displacement is relative to the end of the
                // instruction, which is the disp field plus any immediate.
                let imm_size = self.imm.as_ref().map(|(_, s, _)| *s).unwrap_or(0) as i128;
                let disp_off = out.bytes.len() as i128;
                let bias = disp_off + 4 + imm_size;
                // The relocation covers only the displacement field, so its
                // addend stops at the end of that field, not the instruction.
                let field = self.ctx.pcrel_disp_addends(rip_expr, 32, bias, 4 + imm_size)?;
                let v = put_field(
                    self.ctx,
                    &mut out,
                    field,
                    RelocKind::Pc32,
                    4,
                    self.span,
                )?;
                out.bytes.extend_from_slice(&le(v, 4));
            } else if let Some(d) = &plan.disp {
                let v = put_field(self.ctx, &mut out, d.field, d.kind, d.size, self.span)?;
                out.bytes.extend_from_slice(&le(v, d.size));
            }
        }
        if let Some((field, size, kind)) = self.imm {
            let v = put_field(self.ctx, &mut out, field, kind, size, self.span)?;
            out.bytes.extend_from_slice(&le(v, size));
        }
        Ok(out)
    }
}

fn le(v: i128, size: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(size as usize);
    for i in 0..size as usize {
        out.push(((v as u128 >> (8 * i)) & 0xff) as u8);
    }
    out
}

fn fits_i8(v: i128) -> bool {
    (-128..=127).contains(&v)
}

fn fits_i32(v: i128) -> bool {
    (-(1i128 << 31)..=(1i128 << 31) - 1).contains(&v)
}

fn plan_reg(reg_field: u8, r: Reg) -> ModRmPlan {
    ModRmPlan {
        modrm: 0xC0 | ((reg_field & 7) << 3) | (r.num & 7),
        sib: None,
        disp: None,
        rip: None,
        rex_x: 0,
        rex_b: r.num >> 3,
    }
}

fn plan_mem(
    ctx: &EncodeCtx<'_>,
    reg_field: u8,
    m: &Mem,
) -> Result<ModRmPlan, Diagnostic> {
    let base = match &m.base {
        Some(name) => Some(parse_reg(name).ok_or_else(|| {
            ctx.err(
                Code::UNKNOWN_REGISTER,
                m.disp.span,
                format!("unknown register `{}`", name),
            )
        })?),
        None => None,
    };
    let index = match &m.index {
        Some(name) => Some(parse_reg(name).ok_or_else(|| {
            ctx.err(
                Code::UNKNOWN_REGISTER,
                m.disp.span,
                format!("unknown register `{}`", name),
            )
        })?),
        None => None,
    };
    let mut rex_x = 0u8;
    let rex_b = base.map(|b| b.num >> 3).unwrap_or(0);

    if m.rip {
        return Ok(ModRmPlan {
            modrm: ((reg_field & 7) << 3) | 0x05,
            sib: None,
            disp: None,
            rip: Some(m.disp.clone()),
            rex_x: 0,
            rex_b: 0,
        });
    }

    let disp_field = ctx.abs_field(&m.disp, 32)?;
    let disp_size = match &disp_field {
        Field::Value(0) => 0u8,
        Field::Value(v) if fits_i8(*v) => 1,
        _ => 4,
    };
    if let Some(base) = base {
        let _ = &rex_b;
        if let Some(index) = index {
            rex_x = index.num >> 3;
        }
        let need_sib = index.is_some() || (base.num & 7 == 4);
        let mut mod_bits = match disp_size {
            0 => 0u8,
            1 => 1,
            _ => 2,
        };
        // rbp/r13 with mod=00 means RIP-relative; force disp8.
        if disp_size == 0 && (base.num & 7) == 5 {
            mod_bits = 1;
        }
        let rm_field = if need_sib { 4 } else { base.num & 7 };
        let mut plan = ModRmPlan {
            modrm: (mod_bits << 6) | ((reg_field & 7) << 3) | rm_field,
            sib: None,
            disp: None,
            rip: None,
            rex_x,
            rex_b,
        };
        if need_sib {
            let idx = index.map(|i| i.num & 7).unwrap_or(4);
            let scale_bits = match m.scale {
                2 => 1,
                4 => 2,
                8 => 3,
                _ => 0,
            };
            plan.sib = Some((scale_bits << 6) | (idx << 3) | (base.num & 7));
        }
        let dsize = match mod_bits {
            0 => 0u8,
            1 => 1,
            _ => 4,
        };
        if dsize > 0 {
            plan.disp = Some(DispPlan { field: disp_field, size: dsize, kind: RelocKind::Abs32S });
        }
        Ok(plan)
    } else if let Some(index) = index {
        rex_x = index.num >> 3;
        let scale_bits = match m.scale {
            2 => 1,
            4 => 2,
            8 => 3,
            _ => 0,
        };
        Ok(ModRmPlan {
            modrm: ((reg_field & 7) << 3) | 0x04,
            sib: Some((scale_bits << 6) | ((index.num & 7) << 3) | 0x05),
            disp: Some(DispPlan {
                field: disp_field,
                size: 4,
                kind: RelocKind::Abs32S,
            }),
            rip: None,
            rex_x,
            rex_b: 0,
        })
    } else {
        Ok(ModRmPlan {
            modrm: ((reg_field & 7) << 3) | 0x04,
            sib: Some(0x25),
            disp: Some(DispPlan {
                field: disp_field,
                size: 4,
                kind: RelocKind::Abs32S,
            }),
            rip: None,
            rex_x: 0,
            rex_b: 0,
        })
    }
}

/// Build a plan for a `reg, r/m` instruction.
fn rm_plan(
    ctx: &EncodeCtx<'_>,
    reg_field: u8,
    reg: Option<Reg>,
    rm: &XOp,
) -> Result<(ModRmPlan, bool, bool), Diagnostic> {
    let plan = match rm {
        XOp::R(r) => plan_reg(reg_field, *r),
        XOp::M(m) => plan_mem(ctx, reg_field, m)?,
        XOp::I(_) => {
            return Err(ctx.err(
                Code::OPERAND_TYPE,
                rm.span(),
                "this instruction cannot take an immediate here",
            ))
        }
    };
    let mut forbid_rex = false;
    let mut force_rex = false;
    for r in [reg, rm.reg()].into_iter().flatten() {
        if r.is_high8() {
            forbid_rex = true;
        }
        if r.class == RegClass::GprLow8 {
            force_rex = true;
        }
        if r.size == 8 {
            force_rex = true;
        }
    }
    Ok((plan, forbid_rex, force_rex))
}

// ---------------------------------------------------------------------------
// Instruction encoders
// ---------------------------------------------------------------------------

fn encode(ctx: &EncodeCtx<'_>, insn: &ParsedInsn) -> Result<Encoded, Diagnostic> {
    let ops = convert_ops(ctx, insn)?;
    if let Some(out) = enc_sse(ctx, insn, &ops)? {
        return Ok(out);
    }
    // The SSE table above owns every mnemonic that accepts vector registers;
    // anything else must reject them rather than silently encoding the
    // general-purpose register numbers they happen to overlap.
    for op in &ops {
        if let XOp::R(r) = op {
            if r.class == RegClass::Vector {
                return Err(ctx.err(
                    Code::OPERAND_TYPE,
                    insn.span,
                    format!(
                        "`{}` cannot use the vector register `xmm{}`; only SSE instructions \
                         accept XMM operands",
                        insn.mnemonic, r.num
                    ),
                ));
            }
        }
    }
    let (mn, hint) = classify(&insn.mnemonic).ok_or_else(|| {
        ctx.err(
            Code::UNKNOWN_MNEMONIC,
            insn.span,
            format!("unknown x86-64 mnemonic `{}`", insn.mnemonic),
        )
    })?;
    match mn {
        Mn::Mov => enc_mov(ctx, insn, &ops, hint),
        Mn::Movabs => enc_movabs(ctx, insn, &ops),
        Mn::Lea => enc_lea(ctx, insn, &ops),
        Mn::Add => enc_alu(ctx, insn, &ops, hint, 0x00, 0),
        Mn::Or => enc_alu(ctx, insn, &ops, hint, 0x08, 1),
        Mn::Adc => enc_alu(ctx, insn, &ops, hint, 0x10, 2),
        Mn::Sbb => enc_alu(ctx, insn, &ops, hint, 0x18, 3),
        Mn::And => enc_alu(ctx, insn, &ops, hint, 0x20, 4),
        Mn::Sub => enc_alu(ctx, insn, &ops, hint, 0x28, 5),
        Mn::Xor => enc_alu(ctx, insn, &ops, hint, 0x30, 6),
        Mn::Cmp => enc_alu(ctx, insn, &ops, hint, 0x38, 7),
        Mn::Test => enc_test(ctx, insn, &ops, hint),
        Mn::Push => enc_push(ctx, insn, &ops),
        Mn::Pop => enc_pop(ctx, insn, &ops),
        Mn::Inc => enc_incdec(ctx, insn, &ops, 0),
        Mn::Dec => enc_incdec(ctx, insn, &ops, 1),
        Mn::Neg => enc_unary(ctx, insn, &ops, 3),
        Mn::Not => enc_unary(ctx, insn, &ops, 2),
        Mn::Mul => enc_unary(ctx, insn, &ops, 4),
        Mn::Div => enc_unary(ctx, insn, &ops, 6),
        Mn::Idiv => enc_unary(ctx, insn, &ops, 7),
        Mn::Imul => enc_imul(ctx, insn, &ops),
        Mn::Shl => enc_shift(ctx, insn, &ops, 4),
        Mn::Shr => enc_shift(ctx, insn, &ops, 5),
        Mn::Sar => enc_shift(ctx, insn, &ops, 7),
        Mn::Rol => enc_shift(ctx, insn, &ops, 0),
        Mn::Ror => enc_shift(ctx, insn, &ops, 1),
        Mn::Jmp => enc_jmp(ctx, insn, &ops),
        Mn::Call => enc_call(ctx, insn, &ops),
        Mn::Jcc(cc) => enc_jcc(ctx, insn, &ops, cc),
        Mn::Setcc(cc) => enc_setcc(ctx, insn, &ops, cc),
        Mn::Cmovcc(cc) => enc_cmovcc(ctx, insn, &ops, cc),
        Mn::Movzx(src) => enc_movx(ctx, insn, &ops, src, false),
        Mn::Movsx(src) => enc_movx(ctx, insn, &ops, src, true),
        Mn::Movsxd => enc_movsxd(ctx, insn, &ops),
        Mn::Ret => enc_ret(ctx, insn, &ops),
        Mn::Nop => simple(&[0x90], insn),
        Mn::Int3 => simple(&[0xCC], insn),
        Mn::Hlt => simple(&[0xF4], insn),
        Mn::Syscall => simple(&[0x0F, 0x05], insn),
        Mn::Ud2 => simple(&[0x0F, 0x0B], insn),
        Mn::Leave => simple(&[0xC9], insn),
        Mn::Cld => simple(&[0xFC], insn),
        Mn::Cdq => simple(&[0x99], insn),
        Mn::Cqo => simple(&[0x48, 0x99], insn),
        Mn::Cwde => simple(&[0x98], insn),
        Mn::Cdqe => simple(&[0x48, 0x98], insn),
        Mn::Endbr64 => simple(&[0xF3, 0x0F, 0x1E, 0xFA], insn),
        Mn::Int => {
            let ops = &ops;
            if ops.len() != 1 {
                return Err(arity(ctx, insn, 1));
            }
            match &ops[0] {
                XOp::I(e) => {
                    let field = ctx.abs_field(e, 8)?;
                    let mut out = Encoded::new();
                    out.bytes.push(0xCD);
                    let v = put_field(ctx, &mut out, field, RelocKind::Abs32S, 1, insn.span)?;
                    out.bytes.extend_from_slice(&le(v, 1));
                    Ok(out)
                }
                _ => Err(ctx.err(Code::OPERAND_TYPE, insn.span, "`int` takes an 8-bit immediate")),
            }
        }
    }
}

fn arity(ctx: &EncodeCtx<'_>, insn: &ParsedInsn, n: usize) -> Diagnostic {
    let code = if insn.operands.len() > n {
        Code::TOO_MANY_OPERANDS
    } else {
        Code::MISSING_OPERAND
    };
    ctx.err(
        code,
        insn.span,
        format!(
            "`{}` takes {} operand(s) but {} were given",
            insn.mnemonic,
            n,
            insn.operands.len()
        ),
    )
}

fn simple(bytes: &[u8], insn: &ParsedInsn) -> Result<Encoded, Diagnostic> {
    if !insn.operands.is_empty() {
        return Err(Diagnostic::new(
            Code::TOO_MANY_OPERANDS,
            format!("`{}` takes no operands", insn.mnemonic),
            Some(insn.span),
        ));
    }
    Ok(Encoded::with_bytes(bytes.to_vec()))
}

fn rex_w_for(size: u8) -> bool {
    size == 8
}

// ---------------------------------------------------------------------------
// SSE / SSE2
// ---------------------------------------------------------------------------

/// `(mandatory prefix, load opcode, store opcode)` for a two-operand SSE form.
fn sse_op(m: &str) -> Option<(Option<u8>, u8, Option<u8>)> {
    let op = match m {
        // 0xF3 = scalar single, 0xF2 = scalar double, 0x66 = packed double,
        // none = packed single.
        "movss" => (Some(0xF3), 0x10, Some(0x11)),
        "movsd" => (Some(0xF2), 0x10, Some(0x11)),
        "movups" => (None, 0x10, Some(0x11)),
        "movupd" => (Some(0x66), 0x10, Some(0x11)),
        "movaps" => (None, 0x28, Some(0x29)),
        "movapd" => (Some(0x66), 0x28, Some(0x29)),
        "movdqa" => (Some(0x66), 0x6F, Some(0x7F)),
        "movdqu" => (Some(0xF3), 0x6F, Some(0x7F)),
        "addss" => (Some(0xF3), 0x58, None),
        "addsd" => (Some(0xF2), 0x58, None),
        "addps" => (None, 0x58, None),
        "addpd" => (Some(0x66), 0x58, None),
        "subss" => (Some(0xF3), 0x5C, None),
        "subsd" => (Some(0xF2), 0x5C, None),
        "subps" => (None, 0x5C, None),
        "subpd" => (Some(0x66), 0x5C, None),
        "mulss" => (Some(0xF3), 0x59, None),
        "mulsd" => (Some(0xF2), 0x59, None),
        "mulps" => (None, 0x59, None),
        "mulpd" => (Some(0x66), 0x59, None),
        "divss" => (Some(0xF3), 0x5E, None),
        "divsd" => (Some(0xF2), 0x5E, None),
        "divps" => (None, 0x5E, None),
        "divpd" => (Some(0x66), 0x5E, None),
        "sqrtss" => (Some(0xF3), 0x51, None),
        "sqrtsd" => (Some(0xF2), 0x51, None),
        "andps" => (None, 0x54, None),
        "andpd" => (Some(0x66), 0x54, None),
        "orps" => (None, 0x56, None),
        "orpd" => (Some(0x66), 0x56, None),
        "xorps" => (None, 0x57, None),
        "xorpd" => (Some(0x66), 0x57, None),
        "pxor" => (Some(0x66), 0xEF, None),
        "pand" => (Some(0x66), 0xDB, None),
        "por" => (Some(0x66), 0xEB, None),
        "paddd" => (Some(0x66), 0xFE, None),
        "psubd" => (Some(0x66), 0xFA, None),
        "paddq" => (Some(0x66), 0xD4, None),
        "psubq" => (Some(0x66), 0xFB, None),
        "ucomiss" => (None, 0x2E, None),
        "ucomisd" => (Some(0x66), 0x2E, None),
        "comiss" => (None, 0x2F, None),
        "comisd" => (Some(0x66), 0x2F, None),
        "cvtss2sd" => (Some(0xF3), 0x5A, None),
        "cvtsd2ss" => (Some(0xF2), 0x5A, None),
        "cvtps2pd" => (None, 0x5A, None),
        "cvtpd2ps" => (Some(0x66), 0x5A, None),
        _ => return None,
    };
    Some(op)
}

fn enc_sse(ctx: &EncodeCtx<'_>, insn: &ParsedInsn, ops: &[XOp]) -> Result<Option<Encoded>, Diagnostic> {
    let m = insn.mnemonic.as_str();
    let sp = insn.span;

    // Scalar conversions between general and vector registers.
    if matches!(m, "cvtsi2ss" | "cvtsi2sd" | "cvttss2si" | "cvttsd2si") {
        if ops.len() != 2 {
            return Err(arity(ctx, insn, 2));
        }
        let prefix = match m {
            "cvtsi2ss" | "cvttss2si" => 0xF3u8,
            _ => 0xF2,
        };
        if matches!(m, "cvtsi2ss" | "cvtsi2sd") {
            let d = need_xmm(ctx, &ops[0], sp)?;
            let mut p = Plan::new(ctx, sp);
            p.prefix.push(prefix);
            p.opcode.extend_from_slice(&[0x0F, 0x2A]);
            p.rex_r = d.num >> 3;
            p.rex_w = match &ops[1] {
                XOp::R(r) => rex_w_for(r.size),
                XOp::M(mem) => mem.size_hint == Some(8),
                _ => false,
            };
            let (plan, forbid, force) = rm_plan(ctx, d.num, Some(d), &ops[1])?;
            p.forbid_rex = forbid;
            p.force_rex = force;
            p.rm = Some(plan);
            return Ok(Some(p.finish()?));
        }
        let d = match &ops[0] {
            XOp::R(r) if r.class != RegClass::Vector => *r,
            _ => {
                return Err(ctx.err(
                    Code::OPERAND_TYPE,
                    sp,
                    format!("`{}` needs a general register destination", m),
                ))
            }
        };
        let mut p = Plan::new(ctx, sp);
        p.prefix.push(prefix);
        p.opcode.extend_from_slice(&[0x0F, 0x2C]);
        p.rex_r = d.num >> 3;
        p.rex_w = rex_w_for(d.size);
        let (plan, forbid, force) = rm_plan(ctx, d.num, Some(d), &ops[1])?;
        p.forbid_rex = forbid;
        p.force_rex = force;
        p.rm = Some(plan);
        return Ok(Some(p.finish()?));
    }

    let Some((prefix, ld, st)) = sse_op(m) else {
        return Ok(None);
    };
    if ops.len() != 2 {
        return Err(arity(ctx, insn, 2));
    }

    // Destination is a vector register: `op xmm, xmm/mem`.
    if let XOp::R(d) = &ops[0] {
        if d.class == RegClass::Vector {
            if d.size != 16 {
                return Err(ctx.err(
                    Code::REGISTER_SIZE,
                    sp,
                    format!("`{}` needs a 128-bit register", m),
                ));
            }
            let mut p = Plan::new(ctx, sp);
            if let Some(px) = prefix {
                p.prefix.push(px);
            }
            p.rex_r = d.num >> 3;
            p.opcode.extend_from_slice(&[0x0F, ld]);
            let (plan, forbid, force) = rm_plan(ctx, d.num, Some(*d), &ops[1])?;
            p.forbid_rex = forbid;
            p.force_rex = force;
            p.rm = Some(plan);
            return Ok(Some(p.finish()?));
        }
    }

    // Store form: `op mem, xmm`.
    let st = st.ok_or_else(|| {
        ctx.err(
            Code::OPERAND_TYPE,
            sp,
            format!("`{}` cannot store to memory", m),
        )
    })?;
    let s = match &ops[1] {
        XOp::R(r) if r.class == RegClass::Vector => *r,
        _ => {
            return Err(ctx.err(
                Code::OPERAND_TYPE,
                sp,
                format!("`{}` needs a vector register source", m),
            ))
        }
    };
    if s.size != 16 {
        return Err(ctx.err(
            Code::REGISTER_SIZE,
            sp,
            format!("`{}` needs a 128-bit register", m),
        ));
    }
    let mut p = Plan::new(ctx, sp);
    if let Some(px) = prefix {
        p.prefix.push(px);
    }
    p.rex_r = s.num >> 3;
    p.opcode.extend_from_slice(&[0x0F, st]);
    let (plan, forbid, force) = rm_plan(ctx, s.num, Some(s), &ops[0])?;
    p.forbid_rex = forbid;
    p.force_rex = force;
    p.rm = Some(plan);
    Ok(Some(p.finish()?))
}

fn need_xmm(ctx: &EncodeCtx<'_>, op: &XOp, span: Span) -> Result<Reg, Diagnostic> {
    match op {
        XOp::R(r) if r.class == RegClass::Vector && r.size == 16 => Ok(*r),
        XOp::R(r) => Err(ctx.err(
            Code::OPERAND_TYPE,
            span,
            format!("expected an XMM register, found a {}-bit register", r.size * 8),
        )),
        _ => Err(ctx.err(
            Code::OPERAND_TYPE,
            span,
            "expected an XMM register, found a memory operand",
        )),
    }
}
fn enc_mov(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[XOp],
    hint: Option<u8>,
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 2 {
        return Err(arity(ctx, insn, 2));
    }
    match (&ops[0], &ops[1]) {
        (XOp::R(d), XOp::R(s)) => {
            if d.size != s.size {
                return Err(ctx.err(
                    Code::REGISTER_SIZE,
                    insn.span,
                    format!(
                        "operand size mismatch: destination is {} bits, source is {} bits",
                        d.size * 8,
                        s.size * 8
                    ),
                ));
            }
            let (plan, forbid, force) = rm_plan(ctx, s.num, Some(*s), &XOp::R(*d))?;
            let mut p = Plan::new(ctx, insn.span);
            p.rex_w = rex_w_for(d.size);
            p.rex_r = s.num >> 3;
            p.forbid_rex = forbid;
            p.force_rex = force;
            if d.size == 2 {
                p.prefix.push(0x66);
            }
            p.opcode.push(0x89);
            p.rm = Some(plan);
            p.finish()
        }
        (XOp::R(d), XOp::M(m)) => {
            if let Some(hs) = m.size_hint {
                if hs != d.size {
                    return Err(ctx.err(
                        Code::REGISTER_SIZE,
                        insn.span,
                        format!(
                            "`{}` destination is {} bits but the memory operand is marked {} bits",
                            insn.mnemonic,
                            d.size * 8,
                            hs * 8
                        ),
                    ));
                }
            }
            let (plan, forbid, force) = rm_plan(ctx, d.num, Some(*d), &XOp::M(m.clone()))?;
            let mut p = Plan::new(ctx, insn.span);
            p.rex_w = rex_w_for(d.size);
            p.rex_r = d.num >> 3;
            p.forbid_rex = forbid;
            p.force_rex = force;
            if d.size == 2 {
                p.prefix.push(0x66);
            }
            p.opcode.push(0x8B);
            p.rm = Some(plan);
            p.finish()
        }
        (XOp::M(m), XOp::R(s)) => {
            if let Some(hs) = m.size_hint {
                if hs != s.size {
                    return Err(ctx.err(
                        Code::REGISTER_SIZE,
                        insn.span,
                        format!(
                            "`{}` source is {} bits but the memory operand is marked {} bits",
                            insn.mnemonic,
                            s.size * 8,
                            hs * 8
                        ),
                    ));
                }
            }
            let (plan, forbid, force) = rm_plan(ctx, s.num, Some(*s), &XOp::M(m.clone()))?;
            let mut p = Plan::new(ctx, insn.span);
            p.rex_w = rex_w_for(s.size);
            p.rex_r = s.num >> 3;
            p.forbid_rex = forbid;
            p.force_rex = force;
            if s.size == 2 {
                p.prefix.push(0x66);
            }
            p.opcode.push(0x89);
            p.rm = Some(plan);
            p.finish()
        }
        (XOp::R(d), XOp::I(e)) => enc_mov_reg_imm(ctx, insn, *d, e),
        (XOp::M(m), XOp::I(e)) => {
            let size = m.size_hint.or(hint).ok_or_else(|| {
                ctx.err(
                    Code::BAD_ADDRESSING,
                    insn.span,
                    "ambiguous operand size; use `byte ptr`/`word ptr`/`dword ptr`/`qword ptr`",
                )
            })?;
            let mut p = Plan::new(ctx, insn.span);
            p.rex_w = rex_w_for(size);
            if size == 2 {
                p.prefix.push(0x66);
            }
            p.opcode.push(if size == 1 { 0xC6 } else { 0xC7 });
            let plan = plan_mem(ctx, 0, m)?;
            p.rm = Some(plan);
            let imm_size = if size == 8 { 4 } else { size };
            let field = if size == 8 {
                ctx.signed_field(e, 32)?
            } else {
                ctx.abs_field(e, size as u32 * 8)?
            };
            p.imm = Some((field, imm_size, RelocKind::Abs32S));
            p.finish()
        }
        _ => Err(ctx.err(
            Code::OPERAND_TYPE,
            insn.span,
            "invalid operand combination for `mov`",
        )),
    }
}

fn enc_mov_reg_imm(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    d: Reg,
    e: &Expr,
) -> Result<Encoded, Diagnostic> {
    // `mov r64, imm` uses C7 /0 with a sign-extended imm32 when it fits,
    // otherwise the 10-byte B8+r imm64 form.
    if d.size == 8 {
        let value = ctx.eval(e)?;
        let use_short = match value {
            EvalValue::Abs(v) => fits_i32(v),
            _ => false,
        };
        if use_short {
            let field = ctx.signed_field(e, 32)?;
            let mut p = Plan::new(ctx, insn.span);
            p.rex_w = true;
            p.force_rex = true;
            p.rex_r = 0;
            p.opcode.push(0xC7);
            p.rm = Some(plan_reg(0, d));
            p.imm = Some((field, 4, RelocKind::Abs32S));
            return p.finish();
        }
        let field = ctx.abs_field(e, 64)?;
        let mut out = Encoded::new();
        out.bytes.push(0x48 | (d.num >> 3));
        out.bytes.push(0xB8 + (d.num & 7));
        let v = put_field(ctx, &mut out, field, RelocKind::Abs64, 8, insn.span)?;
        out.bytes.extend_from_slice(&le(v, 8));
        return Ok(out);
    }
    let bits = d.size as u32 * 8;
    let field = ctx.abs_field(e, bits)?;
    if field.is_reloc() && d.size < 4 {
        return Err(ctx.err(
            Code::RELOCATION,
            insn.span,
            format!(
                "a symbolic value cannot be stored in a {}-bit register immediate",
                bits
            ),
        ));
    }
    let mut out = Encoded::new();
    if d.size == 2 {
        out.bytes.push(0x66);
    }
    if d.num >= 8 || d.class == RegClass::GprLow8 {
        out.bytes.push(0x40 | (d.num >> 3));
    }
    let opcode_base = if d.size == 1 { 0xB0 } else { 0xB8 };
    out.bytes.push(opcode_base + (d.num & 7));
    let kind = if d.size == 4 { RelocKind::Abs32 } else { RelocKind::Abs32S };
    let v = put_field(ctx, &mut out, field, kind, d.size, insn.span)?;
    out.bytes.extend_from_slice(&le(v, d.size));
    Ok(out)
}

fn enc_movabs(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[XOp],
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 2 {
        return Err(arity(ctx, insn, 2));
    }
    match (&ops[0], &ops[1]) {
        (XOp::R(d), XOp::I(e)) => {
            let field = ctx.abs_field(e, d.size as u32 * 8)?;
            let mut out = Encoded::new();
            if d.size == 8 {
                out.bytes.push(0x48 | (d.num >> 3));
            } else if d.size == 2 {
                out.bytes.push(0x66);
            }
            out.bytes.push(0xB8 + (d.num & 7));
            let kind = if d.size == 8 { RelocKind::Abs64 } else { RelocKind::Abs32S };
            let v = put_field(ctx, &mut out, field, kind, d.size, insn.span)?;
            out.bytes.extend_from_slice(&le(v, d.size));
            Ok(out)
        }
        _ => Err(ctx.err(
            Code::OPERAND_TYPE,
            insn.span,
            "`movabs` requires a register and an immediate",
        )),
    }
}

fn enc_lea(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[XOp],
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 2 {
        return Err(arity(ctx, insn, 2));
    }
    match (&ops[0], &ops[1]) {
        (XOp::R(d), XOp::M(m)) => {
            let (plan, _, force) = rm_plan(ctx, d.num, Some(*d), &XOp::M(m.clone()))?;
            let mut p = Plan::new(ctx, insn.span);
            p.rex_w = rex_w_for(d.size);
            p.rex_r = d.num >> 3;
            p.force_rex = force;
            if d.size == 2 {
                p.prefix.push(0x66);
            }
            p.opcode.push(0x8D);
            p.rm = Some(plan);
            p.finish()
        }
        _ => Err(ctx.err(
            Code::OPERAND_TYPE,
            insn.span,
            "`lea` requires a register and a memory operand",
        )),
    }
}

fn enc_alu(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[XOp],
    hint: Option<u8>,
    base: u8,
    ext: u8,
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 2 {
        return Err(arity(ctx, insn, 2));
    }
    match (&ops[0], &ops[1]) {
        (XOp::R(d), XOp::R(s)) => {
            if d.size != s.size {
                return Err(ctx.err(
                    Code::REGISTER_SIZE,
                    insn.span,
                    format!("operand size mismatch: {} vs {} bits", d.size * 8, s.size * 8),
                ));
            }
            let (plan, forbid, force) = rm_plan(ctx, s.num, Some(*s), &XOp::R(*d))?;
            let mut p = Plan::new(ctx, insn.span);
            p.rex_w = rex_w_for(d.size);
            p.rex_r = s.num >> 3;
            p.forbid_rex = forbid;
            p.force_rex = force;
            if d.size == 2 {
                p.prefix.push(0x66);
            }
            p.opcode.push(base + 0x01);
            p.rm = Some(plan);
            p.finish()
        }
        (XOp::R(d), XOp::M(m)) => {
            if let Some(hs) = m.size_hint {
                if hs != d.size {
                    return Err(ctx.err(Code::REGISTER_SIZE, insn.span, "operand size mismatch"));
                }
            }
            let (plan, forbid, force) = rm_plan(ctx, d.num, Some(*d), &XOp::M(m.clone()))?;
            let mut p = Plan::new(ctx, insn.span);
            p.rex_w = rex_w_for(d.size);
            p.rex_r = d.num >> 3;
            p.forbid_rex = forbid;
            p.force_rex = force;
            if d.size == 2 {
                p.prefix.push(0x66);
            }
            p.opcode.push(base + 0x03);
            p.rm = Some(plan);
            p.finish()
        }
        (XOp::M(m), XOp::R(s)) => {
            if let Some(hs) = m.size_hint {
                if hs != s.size {
                    return Err(ctx.err(Code::REGISTER_SIZE, insn.span, "operand size mismatch"));
                }
            }
            let (plan, forbid, force) = rm_plan(ctx, s.num, Some(*s), &XOp::M(m.clone()))?;
            let mut p = Plan::new(ctx, insn.span);
            p.rex_w = rex_w_for(s.size);
            p.rex_r = s.num >> 3;
            p.forbid_rex = forbid;
            p.force_rex = force;
            if s.size == 2 {
                p.prefix.push(0x66);
            }
            p.opcode.push(base + 0x01);
            p.rm = Some(plan);
            p.finish()
        }
        (dst, XOp::I(e)) => {
            let size = dst.size().or(hint).ok_or_else(|| {
                ctx.err(
                    Code::BAD_ADDRESSING,
                    insn.span,
                    "ambiguous operand size; add a size specifier",
                )
            })?;
            // The accumulator forms (04/05 ib/iz) are what GNU as picks when the
            // immediate does not fit in a sign-extended imm8.
            let is_acc = matches!(dst, XOp::R(r) if r.num == 0);
            if is_acc {
                if size == 1 {
                    let field = ctx.abs_field(e, 8)?;
                    let mut p = Plan::new(ctx, insn.span);
                    p.opcode.push(base + 0x04);
                    p.imm = Some((field, 1, RelocKind::Abs32));
                    return p.finish();
                }
                let value = ctx.eval(e)?;
                let fits_short = matches!(value, EvalValue::Abs(v) if fits_i8(v));
                if !fits_short {
                    let mut p = Plan::new(ctx, insn.span);
                    p.rex_w = rex_w_for(size);
                    p.force_rex = size == 8;
                    if size == 2 {
                        p.prefix.push(0x66);
                    }
                    p.opcode.push(base + 0x05);
                    let imm_size = if size == 8 { 4 } else { size };
                    let field = if size == 8 {
                        ctx.signed_field(e, 32)?
                    } else {
                        ctx.abs_field(e, size as u32 * 8)?
                    };
                    let kind = if size == 8 { RelocKind::Abs32S } else { RelocKind::Abs32 };
                    p.imm = Some((field, imm_size, kind));
                    return p.finish();
                }
            }
            let rm = match dst {
                XOp::R(r) => XOp::R(*r),
                XOp::M(m) => XOp::M(m.clone()),
                _ => unreachable!(),
            };
            let (plan, forbid, force) = rm_plan(ctx, ext, dst.reg(), &rm)?;
            let mut p = Plan::new(ctx, insn.span);
            p.rex_w = rex_w_for(size);
            p.forbid_rex = forbid;
            p.force_rex = force;
            if size == 2 {
                p.prefix.push(0x66);
            }
            if size == 1 {
                p.opcode.push(0x80);
                let field = ctx.abs_field(e, 8)?;
                p.imm = Some((field, 1, RelocKind::Abs32S));
            } else {
                let value = ctx.eval(e)?;
                let short = match value {
                    EvalValue::Abs(v) => fits_i8(v),
                    _ => false,
                };
                if short {
                    p.opcode.push(0x83);
                    let field = ctx.signed_field(e, 8)?;
                    p.imm = Some((field, 1, RelocKind::Abs32S));
                } else {
                    p.opcode.push(0x81);
                    let field = ctx.signed_field(e, 32)?;
                    p.imm = Some((field, 4, RelocKind::Abs32S));
                }
            }
            p.rm = Some(plan);
            p.finish()
        }
        _ => Err(ctx.err(
            Code::OPERAND_TYPE,
            insn.span,
            "invalid operand combination for this arithmetic instruction",
        )),
    }
}

fn enc_test(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[XOp],
    hint: Option<u8>,
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 2 {
        return Err(arity(ctx, insn, 2));
    }
    match (&ops[0], &ops[1]) {
        (XOp::R(d), XOp::R(s)) => {
            if d.size != s.size {
                return Err(ctx.err(Code::REGISTER_SIZE, insn.span, "operand size mismatch"));
            }
            let (plan, forbid, force) = rm_plan(ctx, s.num, Some(*s), &XOp::R(*d))?;
            let mut p = Plan::new(ctx, insn.span);
            p.rex_w = rex_w_for(d.size);
            p.rex_r = s.num >> 3;
            p.forbid_rex = forbid;
            p.force_rex = force;
            if d.size == 2 {
                p.prefix.push(0x66);
            }
            p.opcode.push(if d.size == 1 { 0x84 } else { 0x85 });
            p.rm = Some(plan);
            p.finish()
        }
        (XOp::M(m), XOp::R(s)) => {
            let (plan, forbid, force) = rm_plan(ctx, s.num, Some(*s), &XOp::M(m.clone()))?;
            let mut p = Plan::new(ctx, insn.span);
            p.rex_w = rex_w_for(s.size);
            p.rex_r = s.num >> 3;
            p.forbid_rex = forbid;
            p.force_rex = force;
            if s.size == 2 {
                p.prefix.push(0x66);
            }
            p.opcode.push(if s.size == 1 { 0x84 } else { 0x85 });
            p.rm = Some(plan);
            p.finish()
        }
        (dst, XOp::I(e)) => {
            let size = dst.size().or(hint).ok_or_else(|| {
                ctx.err(Code::BAD_ADDRESSING, insn.span, "ambiguous operand size")
            })?;
            if matches!(dst, XOp::R(r) if r.num == 0) {
                let mut p = Plan::new(ctx, insn.span);
                p.rex_w = rex_w_for(size);
                p.force_rex = size == 8;
                if size == 2 {
                    p.prefix.push(0x66);
                }
                let imm_size = if size == 8 { 4 } else { size };
                p.opcode.push(if size == 1 { 0xA8 } else { 0xA9 });
                let field = if size == 8 {
                    ctx.signed_field(e, 32)?
                } else {
                    ctx.abs_field(e, size as u32 * 8)?
                };
                let kind = if size == 8 { RelocKind::Abs32S } else { RelocKind::Abs32 };
                p.imm = Some((field, imm_size, kind));
                return p.finish();
            }
            let (plan, forbid, force) = rm_plan(ctx, 0, dst.reg(), dst)?;
            let mut p = Plan::new(ctx, insn.span);
            p.rex_w = rex_w_for(size);
            p.forbid_rex = forbid;
            p.force_rex = force;
            if size == 2 {
                p.prefix.push(0x66);
            }
            p.opcode.push(if size == 1 { 0xF6 } else { 0xF7 });
            let imm_size = if size == 8 { 4 } else { size };
            let field = if size == 8 {
                ctx.signed_field(e, 32)?
            } else {
                ctx.abs_field(e, size as u32 * 8)?
            };
            p.imm = Some((field, imm_size, RelocKind::Abs32S));
            p.rm = Some(plan);
            p.finish()
        }
        _ => Err(ctx.err(
            Code::OPERAND_TYPE,
            insn.span,
            "invalid operand combination for `test`",
        )),
    }
}

fn enc_push(ctx: &EncodeCtx<'_>, insn: &ParsedInsn, ops: &[XOp]) -> Result<Encoded, Diagnostic> {
    if ops.len() != 1 {
        return Err(arity(ctx, insn, 1));
    }
    match &ops[0] {
        XOp::R(r) => {
            if r.size != 8 && r.size != 2 {
                return Err(ctx.err(
                    Code::REGISTER_SIZE,
                    insn.span,
                    "`push` requires a 64-bit (or 16-bit) register",
                ));
            }
            let mut out = Encoded::new();
            if r.size == 2 {
                out.bytes.push(0x66);
            }
            if r.num >= 8 {
                out.bytes.push(0x41);
            }
            out.bytes.push(0x50 + (r.num & 7));
            Ok(out)
        }
        XOp::I(e) => {
            let value = ctx.eval(e)?;
            let short = match value {
                EvalValue::Abs(v) => fits_i8(v),
                _ => false,
            };
            let mut out = Encoded::new();
            if short {
                out.bytes.push(0x6A);
                let field = ctx.signed_field(e, 8)?;
                let v = put_field(ctx, &mut out, field, RelocKind::Abs32S, 1, insn.span)?;
                out.bytes.extend_from_slice(&le(v, 1));
            } else {
                out.bytes.push(0x68);
                let field = ctx.signed_field(e, 32)?;
                let v = put_field(ctx, &mut out, field, RelocKind::Abs32S, 4, insn.span)?;
                out.bytes.extend_from_slice(&le(v, 4));
            }
            Ok(out)
        }
        XOp::M(m) => {
            let (plan, _, force) = rm_plan(ctx, 6, None, &XOp::M(m.clone()))?;
            let mut p = Plan::new(ctx, insn.span);
            p.force_rex = force;
            p.opcode.push(0xFF);
            p.rm = Some(plan);
            p.finish()
        }
    }
}

fn enc_pop(ctx: &EncodeCtx<'_>, insn: &ParsedInsn, ops: &[XOp]) -> Result<Encoded, Diagnostic> {
    if ops.len() != 1 {
        return Err(arity(ctx, insn, 1));
    }
    match &ops[0] {
        XOp::R(r) => {
            if r.size != 8 && r.size != 2 {
                return Err(ctx.err(
                    Code::REGISTER_SIZE,
                    insn.span,
                    "`pop` requires a 64-bit (or 16-bit) register",
                ));
            }
            let mut out = Encoded::new();
            if r.size == 2 {
                out.bytes.push(0x66);
            }
            if r.num >= 8 {
                out.bytes.push(0x41);
            }
            out.bytes.push(0x58 + (r.num & 7));
            Ok(out)
        }
        XOp::M(m) => {
            let (plan, _, force) = rm_plan(ctx, 0, None, &XOp::M(m.clone()))?;
            let mut p = Plan::new(ctx, insn.span);
            p.force_rex = force;
            p.opcode.push(0x8F);
            p.rm = Some(plan);
            p.finish()
        }
        XOp::I(_) => Err(ctx.err(Code::OPERAND_TYPE, insn.span, "`pop` cannot take an immediate")),
    }
}

fn enc_incdec(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[XOp],
    ext: u8,
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 1 {
        return Err(arity(ctx, insn, 1));
    }
    let size = ops[0].size().ok_or_else(|| {
        ctx.err(Code::BAD_ADDRESSING, insn.span, "ambiguous operand size")
    })?;
    let (plan, forbid, force) = rm_plan(ctx, ext, ops[0].reg(), &ops[0])?;
    let mut p = Plan::new(ctx, insn.span);
    p.rex_w = rex_w_for(size);
    p.forbid_rex = forbid;
    p.force_rex = force;
    if size == 2 {
        p.prefix.push(0x66);
    }
    p.opcode.push(if size == 1 { 0xFE } else { 0xFF });
    p.rm = Some(plan);
    p.finish()
}

fn enc_unary(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[XOp],
    ext: u8,
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 1 {
        return Err(arity(ctx, insn, 1));
    }
    let size = ops[0].size().ok_or_else(|| {
        ctx.err(Code::BAD_ADDRESSING, insn.span, "ambiguous operand size")
    })?;
    let (plan, forbid, force) = rm_plan(ctx, ext, ops[0].reg(), &ops[0])?;
    let mut p = Plan::new(ctx, insn.span);
    p.rex_w = rex_w_for(size);
    p.forbid_rex = forbid;
    p.force_rex = force;
    if size == 2 {
        p.prefix.push(0x66);
    }
    p.opcode.push(if size == 1 { 0xF6 } else { 0xF7 });
    p.rm = Some(plan);
    p.finish()
}

fn enc_imul(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[XOp],
) -> Result<Encoded, Diagnostic> {
    match ops.len() {
        1 => {
            let size = ops[0].size().ok_or_else(|| {
                ctx.err(Code::BAD_ADDRESSING, insn.span, "ambiguous operand size")
            })?;
            let (plan, forbid, force) = rm_plan(ctx, 5, None, &ops[0])?;
            let mut p = Plan::new(ctx, insn.span);
            p.rex_w = rex_w_for(size);
            p.forbid_rex = forbid;
            p.force_rex = force;
            if size == 2 {
                p.prefix.push(0x66);
            }
            p.opcode.push(if size == 1 { 0xF6 } else { 0xF7 });
            p.rm = Some(plan);
            p.finish()
        }
        2 => match (&ops[0], &ops[1]) {
            (XOp::R(d), src) => {
                let size = d.size;
                if let Some(hs) = src.size() {
                    if hs != size {
                        return Err(ctx.err(
                            Code::REGISTER_SIZE,
                            insn.span,
                            "operand size mismatch",
                        ));
                    }
                }
                let (plan, forbid, force) = rm_plan(ctx, d.num, Some(*d), src)?;
                let mut p = Plan::new(ctx, insn.span);
                p.rex_w = rex_w_for(size);
                p.rex_r = d.num >> 3;
                p.forbid_rex = forbid;
                p.force_rex = force;
                if size == 2 {
                    p.prefix.push(0x66);
                }
                p.opcode.extend_from_slice(&[0x0F, 0xAF]);
                p.rm = Some(plan);
                p.finish()
            }
            (dst, XOp::I(e)) => enc_imul_imm(ctx, insn, dst, None, e),
            _ => Err(ctx.err(
                Code::OPERAND_TYPE,
                insn.span,
                "invalid operand combination for `imul`",
            )),
        },
        3 => match (&ops[0], &ops[1], &ops[2]) {
            (XOp::R(d), src, XOp::I(e)) => enc_imul_imm(ctx, insn, &XOp::R(*d), Some(src), e),
            _ => Err(ctx.err(
                Code::OPERAND_TYPE,
                insn.span,
                "`imul` with three operands needs a register destination and an immediate",
            )),
        },
        _ => Err(arity(ctx, insn, 2)),
    }
}

fn enc_imul_imm(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    dst: &XOp,
    src: Option<&XOp>,
    e: &Expr,
) -> Result<Encoded, Diagnostic> {
    let d = dst.reg().ok_or_else(|| {
        ctx.err(Code::OPERAND_TYPE, insn.span, "`imul` destination must be a register")
    })?;
    let size = d.size;
    let rm = match src {
        Some(s) => s.clone(),
        None => dst.clone(),
    };
    if let Some(hs) = rm.size() {
        if hs != size {
            return Err(ctx.err(Code::REGISTER_SIZE, insn.span, "operand size mismatch"));
        }
    }
    let (plan, forbid, force) = rm_plan(ctx, d.num, Some(d), &rm)?;
    let value = ctx.eval(e)?;
    let short = match value {
        EvalValue::Abs(v) => fits_i8(v),
        _ => false,
    };
    let mut p = Plan::new(ctx, insn.span);
    p.rex_w = rex_w_for(size);
    p.rex_r = d.num >> 3;
    p.forbid_rex = forbid;
    p.force_rex = force;
    if size == 2 {
        p.prefix.push(0x66);
    }
    if short {
        p.opcode.push(0x6B);
        let field = ctx.signed_field(e, 8)?;
        p.imm = Some((field, 1, RelocKind::Abs32S));
    } else {
        p.opcode.push(0x69);
        let field = ctx.signed_field(e, 32)?;
        p.imm = Some((field, 4, RelocKind::Abs32S));
    }
    p.rm = Some(plan);
    p.finish()
}

fn enc_shift(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[XOp],
    ext: u8,
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 2 {
        return Err(arity(ctx, insn, 2));
    }
    let size = ops[0].size().ok_or_else(|| {
        ctx.err(Code::BAD_ADDRESSING, insn.span, "ambiguous operand size")
    })?;
    let (plan, forbid, force) = rm_plan(ctx, ext, ops[0].reg(), &ops[0])?;
    let mut p = Plan::new(ctx, insn.span);
    p.rex_w = rex_w_for(size);
    p.forbid_rex = forbid;
    p.force_rex = force;
    if size == 2 {
        p.prefix.push(0x66);
    }
    let byte_form = size == 1;
    match &ops[1] {
        XOp::I(e) => {
            let value = ctx.eval(e)?;
            let one = matches!(value, EvalValue::Abs(1));
            if one {
                p.opcode.push(if byte_form { 0xD0 } else { 0xD1 });
            } else {
                p.opcode.push(if byte_form { 0xC0 } else { 0xC1 });
                let field = ctx.abs_field(e, 8)?;
                p.imm = Some((field, 1, RelocKind::Abs32S));
            }
        }
        XOp::R(r) => {
            if r.num != 1 || r.size != 1 {
                return Err(ctx.err(
                    Code::BAD_SHIFT,
                    insn.span,
                    "shift count register must be `cl`",
                ));
            }
            p.opcode.push(if byte_form { 0xD2 } else { 0xD3 });
        }
        XOp::M(_) => {
            return Err(ctx.err(
                Code::OPERAND_TYPE,
                insn.span,
                "shift count must be an immediate or `cl`",
            ))
        }
    }
    p.rm = Some(plan);
    p.finish()
}

fn branch_target(ops: &[XOp], ctx: &EncodeCtx<'_>, insn: &ParsedInsn) -> Result<Expr, Diagnostic> {
    match ops.first() {
        Some(XOp::I(e)) => Ok(e.clone()),
        _ => Err(ctx.err(
            Code::OPERAND_TYPE,
            insn.span,
            "branch target must be a label or an expression",
        )),
    }
}

fn enc_jmp(ctx: &EncodeCtx<'_>, insn: &ParsedInsn, ops: &[XOp]) -> Result<Encoded, Diagnostic> {
    if ops.len() != 1 {
        return Err(arity(ctx, insn, 1));
    }
    match &ops[0] {
        XOp::I(_) => {
            let e = branch_target(ops, ctx, insn)?;
            // rel8 when the distance is already known and fits; a forward
            // reference is not known yet, so it waits for a later pass.
            let field8 = ctx.pcrel_field_addends(&e, 8, 2, 1).ok().filter(|f| f.value().is_some());
            if let Some(field8) = field8 {
                let mut out = Encoded::new();
                out.bytes.push(0xEB);
                let v = put_field(ctx, &mut out, field8, RelocKind::Pc32, 1, insn.span)?;
                out.bytes.extend_from_slice(&le(v, 1));
                return Ok(out);
            }
            let field = ctx.pcrel_field_addends(&e, 32, 5, 4)?;
            let mut out = Encoded::new();
            out.bytes.push(0xE9);
            let v = put_field(ctx, &mut out, field, RelocKind::Pc32, 4, insn.span)?;
            out.bytes.extend_from_slice(&le(v, 4));
            Ok(out)
        }
        XOp::R(r) => {
            if r.size != 8 {
                return Err(ctx.err(
                    Code::REGISTER_SIZE,
                    insn.span,
                    "indirect `jmp` needs a 64-bit register",
                ));
            }
            let mut out = Encoded::new();
            if r.num >= 8 {
                out.bytes.push(0x41);
            }
            out.bytes.push(0xFF);
            out.bytes.push(0xE0 + (r.num & 7));
            Ok(out)
        }
        XOp::M(m) => {
            let (plan, _, force) = rm_plan(ctx, 4, None, &XOp::M(m.clone()))?;
            let mut p = Plan::new(ctx, insn.span);
            p.force_rex = force;
            p.opcode.push(0xFF);
            p.rm = Some(plan);
            p.finish()
        }
    }
}

fn enc_call(ctx: &EncodeCtx<'_>, insn: &ParsedInsn, ops: &[XOp]) -> Result<Encoded, Diagnostic> {
    if ops.len() != 1 {
        return Err(arity(ctx, insn, 1));
    }
    match &ops[0] {
        XOp::I(_) => {
            let e = branch_target(ops, ctx, insn)?;
            let field = ctx.pcrel_field_addends(&e, 32, 5, 4)?;
            let mut out = Encoded::new();
            out.bytes.push(0xE8);
            let v = put_field(ctx, &mut out, field, RelocKind::Plt32, 4, insn.span)?;
            out.bytes.extend_from_slice(&le(v, 4));
            Ok(out)
        }
        XOp::R(r) => {
            if r.size != 8 {
                return Err(ctx.err(
                    Code::REGISTER_SIZE,
                    insn.span,
                    "indirect `call` needs a 64-bit register",
                ));
            }
            let mut out = Encoded::new();
            if r.num >= 8 {
                out.bytes.push(0x41);
            }
            out.bytes.push(0xFF);
            out.bytes.push(0xD0 + (r.num & 7));
            Ok(out)
        }
        XOp::M(m) => {
            let (plan, _, force) = rm_plan(ctx, 2, None, &XOp::M(m.clone()))?;
            let mut p = Plan::new(ctx, insn.span);
            p.force_rex = force;
            p.opcode.push(0xFF);
            p.rm = Some(plan);
            p.finish()
        }
    }
}

fn enc_jcc(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[XOp],
    cc: u8,
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 1 {
        return Err(arity(ctx, insn, 1));
    }
    let e = branch_target(ops, ctx, insn)?;
    let field8 = ctx.pcrel_field_addends(&e, 8, 2, 1).ok().filter(|f| f.value().is_some());
    if let Some(field8) = field8 {
        let mut out = Encoded::new();
        out.bytes.push(0x70 + cc);
        let v = put_field(ctx, &mut out, field8, RelocKind::Pc32, 1, insn.span)?;
        out.bytes.extend_from_slice(&le(v, 1));
        return Ok(out);
    }
    let field = ctx.pcrel_field_addends(&e, 32, 6, 4)?;
    let mut out = Encoded::new();
    out.bytes.extend_from_slice(&[0x0F, 0x80 + cc]);
    let v = put_field(ctx, &mut out, field, RelocKind::Pc32, 4, insn.span)?;
    out.bytes.extend_from_slice(&le(v, 4));
    Ok(out)
}

fn enc_setcc(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[XOp],
    cc: u8,
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 1 {
        return Err(arity(ctx, insn, 1));
    }
    let (plan, forbid, force) = rm_plan(ctx, 0, None, &ops[0])?;
    if let Some(r) = ops[0].reg() {
        if r.size != 1 {
            return Err(ctx.err(
                Code::REGISTER_SIZE,
                insn.span,
                "`setcc` destination must be an 8-bit register or memory",
            ));
        }
    }
    let mut p = Plan::new(ctx, insn.span);
    p.forbid_rex = forbid;
    p.force_rex = force;
    p.opcode.extend_from_slice(&[0x0F, 0x90 + cc]);
    p.rm = Some(plan);
    p.finish()
}

fn enc_cmovcc(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[XOp],
    cc: u8,
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 2 {
        return Err(arity(ctx, insn, 2));
    }
    let d = ops[0].reg().ok_or_else(|| {
        ctx.err(Code::OPERAND_TYPE, insn.span, "`cmovcc` destination must be a register")
    })?;
    if d.size == 1 {
        return Err(ctx.err(
            Code::REGISTER_SIZE,
            insn.span,
            "`cmovcc` requires a 16-, 32- or 64-bit register",
        ));
    }
    let (plan, forbid, force) = rm_plan(ctx, d.num, Some(d), &ops[1])?;
    let mut p = Plan::new(ctx, insn.span);
    p.rex_w = rex_w_for(d.size);
    p.rex_r = d.num >> 3;
    p.forbid_rex = forbid;
    p.force_rex = force;
    if d.size == 2 {
        p.prefix.push(0x66);
    }
    p.opcode.extend_from_slice(&[0x0F, 0x40 + cc]);
    p.rm = Some(plan);
    p.finish()
}

fn enc_movx(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[XOp],
    explicit_src: u8,
    signed: bool,
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 2 {
        return Err(arity(ctx, insn, 2));
    }
    let d = ops[0].reg().ok_or_else(|| {
        ctx.err(Code::OPERAND_TYPE, insn.span, "destination must be a register")
    })?;
    if d.size == 1 {
        return Err(ctx.err(
            Code::REGISTER_SIZE,
            insn.span,
            "destination must be 16, 32 or 64 bits",
        ));
    }
    let src_size = match explicit_src {
        0 => ops[1].size().ok_or_else(|| {
            ctx.err(Code::BAD_ADDRESSING, insn.span, "source size is ambiguous")
        })?,
        n => n,
    };
    if src_size != 1 && src_size != 2 {
        return Err(ctx.err(
            Code::UNSUPPORTED,
            insn.span,
            "`movzx`/`movsx` supports 8- and 16-bit sources (use `movsxd` for 32-bit)",
        ));
    }
    if src_size >= d.size {
        return Err(ctx.err(
            Code::REGISTER_SIZE,
            insn.span,
            format!("cannot extend a {}-bit source into a {}-bit destination", src_size * 8, d.size * 8),
        ));
    }
    let (plan, forbid, force) = rm_plan(ctx, d.num, Some(d), &ops[1])?;
    let mut p = Plan::new(ctx, insn.span);
    p.rex_w = rex_w_for(d.size);
    p.rex_r = d.num >> 3;
    p.forbid_rex = forbid;
    p.force_rex = force;
    if d.size == 2 {
        p.prefix.push(0x66);
    }
    let op = if signed {
        0xBE
    } else {
        0xB6
    };
    p.opcode.extend_from_slice(&[0x0F, op + (src_size - 1)]);
    p.rm = Some(plan);
    p.finish()
}

fn enc_movsxd(
    ctx: &EncodeCtx<'_>,
    insn: &ParsedInsn,
    ops: &[XOp],
) -> Result<Encoded, Diagnostic> {
    if ops.len() != 2 {
        return Err(arity(ctx, insn, 2));
    }
    let d = ops[0].reg().ok_or_else(|| {
        ctx.err(Code::OPERAND_TYPE, insn.span, "destination must be a register")
    })?;
    if d.size != 8 {
        return Err(ctx.err(
            Code::REGISTER_SIZE,
            insn.span,
            "`movsxd` destination must be a 64-bit register",
        ));
    }
    let (plan, forbid, _force) = rm_plan(ctx, d.num, Some(d), &ops[1])?;
    let mut p = Plan::new(ctx, insn.span);
    p.rex_w = true;
    p.rex_r = d.num >> 3;
    p.forbid_rex = forbid;
    p.force_rex = true;
    p.opcode.push(0x63);
    p.rm = Some(plan);
    p.finish()
}

fn enc_ret(ctx: &EncodeCtx<'_>, insn: &ParsedInsn, ops: &[XOp]) -> Result<Encoded, Diagnostic> {
    match ops.len() {
        0 => Ok(Encoded::with_bytes(vec![0xC3])),
        1 => match &ops[0] {
            XOp::I(e) => {
                let field = ctx.abs_field(e, 16)?;
                let mut out = Encoded::new();
                out.bytes.push(0xC2);
                let v = put_field(ctx, &mut out, field, RelocKind::Abs32S, 2, insn.span)?;
                out.bytes.extend_from_slice(&le(v, 2));
                Ok(out)
            }
            _ => Err(ctx.err(
                Code::OPERAND_TYPE,
                insn.span,
                "`ret` takes an immediate stack adjustment",
            )),
        },
        _ => Err(arity(ctx, insn, 0)),
    }
}

// ---------------------------------------------------------------------------
// Alignment padding
// ---------------------------------------------------------------------------

/// Multi-byte NOP sequences, matching the GNU `as` tables. `count` is split into
/// 9-byte NOPs followed by one shorter remainder.
fn nop_padding(count: usize) -> Vec<u8> {
    // Exactly the table GNU `as` uses (i386_align_code): gaps larger than the
    // longest pattern are filled with 11-byte NOPs and the remainder with the
    // matching entry.
    const NOPS: [&[u8]; 11] = [
        &[0x90],
        &[0x66, 0x90],
        &[0x0f, 0x1f, 0x00],
        &[0x0f, 0x1f, 0x40, 0x00],
        &[0x0f, 0x1f, 0x44, 0x00, 0x00],
        &[0x66, 0x0f, 0x1f, 0x44, 0x00, 0x00],
        &[0x0f, 0x1f, 0x80, 0x00, 0x00, 0x00, 0x00],
        &[0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
        &[0x66, 0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
        &[0x66, 0x2e, 0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
        &[0x66, 0x66, 0x2e, 0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
    ];
    let mut out = Vec::with_capacity(count);
    let mut remaining = count;
    while remaining > 11 {
        out.extend_from_slice(NOPS[10]);
        remaining -= 11;
    }
    if remaining > 0 {
        out.extend_from_slice(NOPS[remaining - 1]);
    }
    out
}
