//! The `wedge` target abstraction.
//!
//! A backend implements [`Target`]: it parses register names, encodes one
//! instruction at a time into at most 15 bytes of machine code, and declares how
//! its relocation kinds map onto ELF `r_type` values.
//!
//! Encoding is done twice per layout iteration: once in [`Mode::Measure`] to
//! size the instruction, then for real to produce bytes. Both calls go through
//! the same code path, so the size can never disagree with the emitted bytes
//! (the layout engine verifies this and reports `E5003` if it ever does).

pub mod aarch64;
pub mod riscv;
pub mod x86_64;

use crate::ast::{Expr, ParsedInsn, Syntax};
use crate::diag::Code;
use crate::diag::Diagnostic;
use crate::expr::{EvalErr, EvalEnv, EvalValue};
use crate::lexer::LexConfig;
use crate::limits::Limits;
use crate::source::Span;
use crate::symbol::SymId;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Arch {
    X86_64,
    AArch64,
    Riscv64,
}

impl Arch {
    pub fn parse(s: &str) -> Option<Arch> {
        match s {
            "x86_64" | "amd64" | "x86-64" => Some(Arch::X86_64),
            "aarch64" | "arm64" => Some(Arch::AArch64),
            "riscv64" | "rv64" | "riscv" => Some(Arch::Riscv64),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Arch::X86_64 => "x86_64",
            Arch::AArch64 => "aarch64",
            Arch::Riscv64 => "riscv64",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RegClass {
    Gpr,
    /// x86 `ah`/`ch`/`dh`/`bh`: encodable only without a REX prefix.
    GprHigh8,
    /// x86 `spl`/`bpl`/`sil`/`dil`: require a REX prefix.
    GprLow8,
    Fp,
    Vector,
    Flags,
    Special,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RegInfo {
    pub num: u8,
    /// Width in bytes (0 for vector registers, where width is contextual).
    pub size: u8,
    pub class: RegClass,
}

/// Relocation kinds, independent of the ELF encoding of any one architecture.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RelocKind {
    // ---- x86-64 -------------------------------------------------------------
    Abs64,
    Abs32S,
    Abs32,
    Pc32,
    Plt32,
    // ---- AArch64 ------------------------------------------------------------
    A64Abs64,
    A64Abs32,
    A64Call26,
    A64Jump26,
    A64AdrPrelPgHi21,
    A64AdrPrelLo21,
    A64AddAbsLo12Nc,
    A64Ldst8AbsLo12Nc,
    A64Ldst16AbsLo12Nc,
    A64Ldst32AbsLo12Nc,
    A64Ldst64AbsLo12Nc,
    A64Ldst128AbsLo12Nc,
    A64CondBr19,
    A64LdPrelLo19,
    // ---- RISC-V -------------------------------------------------------------
    RvAbs64,
    RvAbs32,
    RvCall,
    RvHi20,
    RvLo12I,
    RvLo12S,
    RvBranch,
    RvJal,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FixTarget {
    /// Address of the start of a section plus an addend.
    Section(usize),
    /// A named symbol (external or defined elsewhere).
    Symbol(SymId),
}

/// One relocation site inside the instruction stream.
#[derive(Clone, Copy, Debug)]
pub struct Reloc {
    /// Byte offset from the start of the section.
    pub offset: u32,
    /// Width of the patched field in bytes.
    pub size: u8,
    pub kind: RelocKind,
    pub target: FixTarget,
    pub addend: i128,
    pub span: Span,
}

#[derive(Clone, Debug, Default)]
pub struct Encoded {
    pub bytes: Vec<u8>,
    pub relocs: Vec<Reloc>,
}

impl Encoded {
    pub fn new() -> Encoded {
        Encoded { bytes: Vec::with_capacity(16), relocs: Vec::new() }
    }

    pub fn with_bytes(bytes: Vec<u8>) -> Encoded {
        Encoded { bytes, relocs: Vec::new() }
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

/// What the encoder is being asked to do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Size-only pass: unresolved values are assumed to fit the widest encoding.
    Measure,
    /// Emit into a relocatable object: unresolved values become relocations.
    Elf,
    /// Emit into a flat binary: every value must be resolvable now.
    Bin,
}

/// The outcome of evaluating an operand that must become a relocation if it is
/// not resolvable yet.
#[derive(Clone, Copy, Debug)]
pub enum Field {
    /// Known value, ready to be written into the instruction.
    Value(i128),
    /// Not resolvable now; a relocation must be emitted.
    Reloc { target: FixTarget, addend: i128 },
}

impl Field {
    pub fn value(self) -> Option<i128> {
        match self {
            Field::Value(v) => Some(v),
            Field::Reloc { .. } => None,
        }
    }

    pub fn is_reloc(self) -> bool {
        matches!(self, Field::Reloc { .. })
    }
}

/// Everything an instruction encoder needs to resolve operands.
pub struct EncodeCtx<'a> {
    pub env: &'a EvalEnv<'a>,
    pub mode: Mode,
    pub syntax: Syntax,
    pub target: &'a dyn Target,
    /// Flat-binary base address of each section (zero in relocatable mode).
    pub bases: &'a [i128],
    pub flags: u8,
    pub limits: &'a Limits,
    /// `true` only for the pass that produces real bytes. During layout passes a
    /// still-unresolved symbol must not be an error: it becomes a placeholder
    /// that the next pass fills in.
    pub final_pass: bool,
}

impl<'a> EncodeCtx<'a> {
    pub fn offset(&self) -> i128 {
        self.env.here
    }

    pub fn eval(&self, e: &Expr) -> Result<EvalValue, Diagnostic> {
        self.env.eval(e).map_err(|EvalErr { code, message, span }| {
            Diagnostic::new(code, message, Some(span))
        })
    }

    /// An absolute field of `bits` width. Values are accepted if they fit either
    /// signed or unsigned interpretation, which is what GNU `as` does for
    /// `.byte 0xff` and friends.
    pub fn abs_field(&self, e: &Expr, bits: u32) -> Result<Field, Diagnostic> {
        let v = self.eval(e)?;
        match v {
            EvalValue::Abs(x) => {
                if !fits_bits(x, bits) {
                    return Err(Diagnostic::new(
                        Code::IMM_RANGE,
                        format!("value {} does not fit in a {}-bit field", x, bits),
                        Some(e.span),
                    ));
                }
                Ok(Field::Value(x))
            }
            EvalValue::Reloc { section, addend } => {
                // A flat binary resolves section-relative addresses directly.
                if self.mode == Mode::Bin && self.mode != Mode::Measure {
                    let base = self.bases.get(section).copied().unwrap_or(0);
                    let abs = base + addend;
                    if !fits_bits(abs, bits) {
                        return Err(Diagnostic::new(
                            Code::IMM_RANGE,
                            format!("address {} does not fit in a {}-bit field", abs, bits),
                            Some(e.span),
                        ));
                    }
                    return Ok(Field::Value(abs));
                }
                Ok(Field::Reloc { target: FixTarget::Section(section), addend })
            }
            EvalValue::SymReloc { sym, addend } => {
                if self.mode == Mode::Bin && self.final_pass {
                    let name = self.env.syms.sym(sym).name.clone();
                    return Err(Diagnostic::new(
                        Code::UNDEFINED_SYMBOL,
                        format!("undefined symbol `{}` (flat binaries cannot carry relocations)", name),
                        Some(e.span),
                    ));
                }
                Ok(Field::Reloc { target: FixTarget::Symbol(sym), addend })
            }
        }
    }

    /// A PC-relative *displacement* field (RIP-relative memory operands). Here an
    /// absolute value is a raw displacement, unlike a branch target.
    pub fn pcrel_disp(&self, e: &Expr, bits: u32, bias: i128) -> Result<Field, Diagnostic> {
        self.pcrel_disp_addends(e, bits, bias, bias)
    }

    /// Like [`EncodeCtx::pcrel_disp`], but the relocation addend is expressed
    /// relative to the end of the relocated field rather than the end of the
    /// instruction. x86-64 RIP-relative operands need this whenever bytes may
    /// follow the displacement field (an immediate, for instance).
    pub fn pcrel_disp_addends(
        &self,
        e: &Expr,
        bits: u32,
        bias: i128,
        reloc_bias: i128,
    ) -> Result<Field, Diagnostic> {
        let v = self.eval(e)?;
        match v {
            EvalValue::Abs(d) => {
                if !fits_bits(d, bits) {
                    return Err(Diagnostic::new(
                        Code::IMM_RANGE,
                        format!("displacement {} does not fit in {} bits", d, bits),
                        Some(e.span),
                    ));
                }
                Ok(Field::Value(d))
            }
            other => self.pcrel_field_value(other, bits, bias, reloc_bias, e.span),
        }
    }

    fn pcrel_field_value(
        &self,
        v: EvalValue,
        bits: u32,
        bias: i128,
        reloc_bias: i128,
        span: Span,
    ) -> Result<Field, Diagnostic> {
        match v {
            EvalValue::Abs(d) => Ok(Field::Value(d)),
            EvalValue::Reloc { section, addend } => {
                if section == self.env.section {
                    let disp = addend - (self.env.here + bias);
                    if !fits_pcrel(disp, bits) {
                        return Err(Diagnostic::new(
                            Code::IMM_RANGE,
                            format!("displacement {} does not fit in {} bits", disp, bits),
                            Some(span),
                        ));
                    }
                    Ok(Field::Value(disp))
                } else if self.mode == Mode::Bin {
                    let here = self.bases.get(self.env.section).copied().unwrap_or(0)
                        + self.env.here
                        + bias;
                    let to = self.bases.get(section).copied().unwrap_or(0) + addend;
                    Ok(Field::Value(to - here))
                } else {
                    Ok(Field::Reloc {
                        target: FixTarget::Section(section),
                        addend: addend - reloc_bias,
                    })
                }
            }
            EvalValue::SymReloc { sym, addend } => {
                if self.mode == Mode::Bin && self.final_pass {
                    let name = self.env.syms.sym(sym).name.clone();
                    return Err(Diagnostic::new(
                        Code::UNDEFINED_SYMBOL,
                        format!("undefined symbol `{}` (flat binaries cannot carry relocations)", name),
                        Some(span),
                    ));
                }
                Ok(Field::Reloc {
                    target: FixTarget::Symbol(sym),
                    addend: addend - reloc_bias,
                })
            }
        }
    }

    /// A signed absolute field (e.g. an `imm32` that is sign extended).
    pub fn signed_field(&self, e: &Expr, bits: u32) -> Result<Field, Diagnostic> {
        let v = self.eval(e)?;
        match v {
            EvalValue::Abs(x) => {
                let lo = -(1i128 << (bits - 1));
                let hi = (1i128 << (bits - 1)) - 1;
                if x < lo || x > hi {
                    return Err(Diagnostic::new(
                        Code::IMM_RANGE,
                        format!("value {} does not fit in a signed {}-bit field", x, bits),
                        Some(e.span),
                    ));
                }
                Ok(Field::Value(x))
            }
            _ => self.abs_field(e, bits),
        }
    }

    /// A PC-relative field for a control-flow target. An absolute value is not a
    /// valid branch target.
    pub fn pcrel_field(&self, e: &Expr, bits: u32, bias: i128) -> Result<Field, Diagnostic> {
        self.pcrel_field_addends(e, bits, bias, bias)
    }

    /// Like [`EncodeCtx::pcrel_field`], with a separate addend bias for the
    /// emitted relocation (see [`EncodeCtx::pcrel_disp_addends`]).
    pub fn pcrel_field_addends(
        &self,
        e: &Expr,
        bits: u32,
        bias: i128,
        reloc_bias: i128,
    ) -> Result<Field, Diagnostic> {
        let v = self.eval(e)?;
        match v {
            EvalValue::Abs(_) => Err(Diagnostic::new(
                Code::RELOCATION,
                "an absolute value cannot be used as a branch target",
                Some(e.span),
            )),
            other => self.pcrel_field_value(other, bits, bias, reloc_bias, e.span),
        }
    }

    /// A value that must be known right now (shift counts, register numbers in
    /// expressions, `.align` arguments, ...).
    pub fn require_abs(&self, e: &Expr) -> Result<i128, Diagnostic> {
        match self.eval(e)? {
            EvalValue::Abs(v) => Ok(v),
            other => Err(Diagnostic::new(
                Code::RELOCATION,
                format!("expected an absolute constant, found {}", other.describe()),
                Some(e.span),
            )),
        }
    }

    pub fn err(&self, code: Code, span: Span, msg: impl Into<String>) -> Diagnostic {
        Diagnostic::new(code, msg, Some(span))
    }
}

/// Does `v` fit in `bits` as either a signed or an unsigned value?
pub fn fits_bits(v: i128, bits: u32) -> bool {
    if bits == 0 || bits > 128 {
        return v == 0;
    }
    let unsigned_max = if bits == 128 { i128::MAX } else { (1i128 << bits) - 1 };
    let signed_min = -(1i128 << (bits - 1));
    let signed_max = (1i128 << (bits - 1)) - 1;
    (v >= 0 && v <= unsigned_max) || (v >= signed_min && v <= signed_max)
}

/// Does a PC-relative displacement fit in a signed field of `bits`?
pub fn fits_pcrel(v: i128, bits: u32) -> bool {
    let lo = -(1i128 << (bits - 1));
    let hi = (1i128 << (bits - 1)) - 1;
    v >= lo && v <= hi
}

/// A contiguous section of the output.
#[derive(Clone, Debug)]
pub struct Section {
    pub name: String,
    /// `true` for `.bss`-style sections that occupy no file space.
    pub nobits: bool,
    pub flags: u32,
    pub align: u64,
    pub size: u64,
    pub data: Vec<u8>,
}

pub const SHF_WRITE: u32 = 0x1;
pub const SHF_ALLOC: u32 = 0x2;
pub const SHF_EXECINSTR: u32 = 0x4;

impl Section {
    pub fn progbits(name: impl Into<String>, flags: u32) -> Section {
        Section { name: name.into(), nobits: false, flags, align: 1, size: 0, data: Vec::new() }
    }

    pub fn nobits(name: impl Into<String>, flags: u32) -> Section {
        Section { name: name.into(), nobits: true, flags, align: 1, size: 0, data: Vec::new() }
    }
}

/// The architecture backend interface.
pub trait Target: Sync {
    fn arch(&self) -> Arch;

    fn name(&self) -> &'static str {
        self.arch().name()
    }

    fn elf_machine(&self) -> u16;

    fn elf_flags(&self) -> u32 {
        0
    }

    fn lex_config(&self, limits: &Limits) -> LexConfig;

    /// `.align N` means `2^N` on most targets but a byte count on x86.
    fn align_is_pow2(&self) -> bool {
        true
    }

    /// Width of `.word` in bytes.
    fn word_size(&self) -> u8 {
        4
    }

    /// Required alignment of every instruction.
    fn insn_align(&self) -> u64 {
        1
    }

    fn default_syntax(&self) -> Syntax {
        Syntax::Att
    }

    fn parse_reg(&self, name: &str) -> Option<RegInfo>;

    /// Encode one instruction. The returned bytes must be identical in
    /// [`Mode::Measure`] and [`Mode::Elf`] whenever all operands are known.
    fn encode(&self, ctx: &EncodeCtx<'_>, insn: &ParsedInsn) -> Result<Encoded, Diagnostic>;

    /// ELF `r_type` for a relocation kind, or `None` if the target does not use it.
    fn reloc_type(&self, kind: RelocKind) -> Option<u32>;

    /// Relocation kind usable in a data directive of `bits` width, if any.
    fn data_reloc(&self, _bits: u32) -> Option<RelocKind> {
        None
    }

    /// Padding bytes used to fill an alignment gap inside an executable section.
    fn code_padding(&self, count: usize) -> Vec<u8> {
        vec![0u8; count]
    }

    /// Check a register-specific legality rule that only the backend knows
    /// (e.g. AArch64 requiring an even register pair). Backends use this hook
    /// from `encode` directly; it exists so the parser can validate register
    /// names uniformly.
    fn is_valid_reg(&self, name: &str) -> bool {
        self.parse_reg(name).is_some()
    }
}

pub fn target_for(arch: Arch) -> &'static dyn Target {
    match arch {
        Arch::X86_64 => &x86_64::X86_64,
        Arch::AArch64 => &aarch64::AArch64,
        Arch::Riscv64 => &riscv::Riscv64,
    }
}

/// Push a resolved field into the instruction stream, recording a relocation
/// when required. Returns the integer that must be encoded into the field.
pub fn put_field(
    ctx: &EncodeCtx<'_>,
    out: &mut Encoded,
    field: Field,
    kind: RelocKind,
    size: u8,
    span: Span,
) -> Result<i128, Diagnostic> {
    match field {
        Field::Value(v) => Ok(v),
        Field::Reloc { target, addend } => {
            if ctx.mode == Mode::Measure {
                return Ok(0);
            }
            if out.relocs.len() >= ctx.limits.max_relocations {
                return Err(Diagnostic::new(
                    Code::INPUT_TOO_LARGE,
                    "relocation limit exceeded",
                    Some(span),
                ));
            }
            out.relocs.push(Reloc {
                offset: out.bytes.len() as u32,
                size,
                kind,
                target,
                addend,
                span,
            });
            Ok(0)
        }
    }
}
