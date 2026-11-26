//! Abstract syntax tree produced by the parser and consumed by the layout engine
//! and the architecture backends.

use crate::source::Span;

/// Assembly syntax. Only x86 has two dialects; AArch64 and RISC-V use the GNU
/// dialect exclusively.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Syntax {
    Att,
    Intel,
}

impl Syntax {
    pub fn parse(s: &str) -> Option<Syntax> {
        match s {
            "att" | "AT&T" | "at&t" => Some(Syntax::Att),
            "intel" => Some(Syntax::Intel),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Shl,
    Shr,
    And,
    Or,
    Xor,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UnOp {
    Neg,
    Not,
    LogNot,
}

/// A relocation operator applied to an expression (`:lo12:sym`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ModKind {
    /// The low 12 bits of a symbol's address (`add x0, x0, :lo12:sym`).
    Lo12,
    /// The page-relative high bits used by `adrp` (`:pg_hi21:sym`).
    PgHi21,
}

#[derive(Clone, Debug)]
pub enum ExprKind {
    Int(i128),
    Sym,
    Local { num: u32, forward: bool },
    /// `$` (AT&T) or `.` (Intel / GNU): the address of the current statement.
    Here,
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// `:lo12:expr` / `:pg_hi21:expr`. The value is the inner expression's; the
    /// operator only selects which relocation field the backend uses.
    Mod { kind: ModKind, inner: Box<Expr> },
}

/// A node in an expression tree. Boxed children keep the tree shallow.
#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
    pub name: String,
}

impl Expr {
    pub fn int(v: i128, span: Span) -> Expr {
        Expr { kind: ExprKind::Int(v), span, name: String::new() }
    }

    pub fn sym(name: &str, span: Span) -> Expr {
        Expr { kind: ExprKind::Sym, span, name: name.to_string() }
    }

    pub fn unary(op: UnOp, inner: Box<Expr>, span: Span) -> Expr {
        Expr { kind: ExprKind::Unary(op, inner), span, name: String::new() }
    }

    pub fn binary(op: BinOp, lhs: Box<Expr>, rhs: Box<Expr>, span: Span) -> Expr {
        Expr { kind: ExprKind::Binary(op, lhs, rhs), span, name: String::new() }
    }

    /// True if the expression contains no symbol or location references.
    pub fn is_constant(&self) -> bool {
        match &self.kind {
            ExprKind::Int(_) => true,
            ExprKind::Sym | ExprKind::Local { .. } | ExprKind::Here => false,
            ExprKind::Unary(_, a) => a.is_constant(),
            ExprKind::Binary(_, a, b) => a.is_constant() && b.is_constant(),
            ExprKind::Mod { inner, .. } => inner.is_constant(),
        }
    }

    /// Visit every symbol name mentioned by the expression.
    pub fn for_each_symbol(&self, f: &mut impl FnMut(&str, Span)) {
        match &self.kind {
            ExprKind::Sym => f(&self.name, self.span),
            ExprKind::Int(_) | ExprKind::Local { .. } | ExprKind::Here => {}
            ExprKind::Unary(_, a) => a.for_each_symbol(f),
            ExprKind::Mod { inner, .. } => inner.for_each_symbol(f),
            ExprKind::Binary(_, a, b) => {
                a.for_each_symbol(f);
                b.for_each_symbol(f);
            }
        }
    }

    /// Approximate node count, used to bound pathological inputs.
    pub fn node_count(&self) -> usize {
        match &self.kind {
            ExprKind::Int(_) | ExprKind::Sym | ExprKind::Local { .. } | ExprKind::Here => 1,
            ExprKind::Unary(_, a) => 1 + a.node_count(),
            ExprKind::Mod { inner, .. } => 1 + inner.node_count(),
            ExprKind::Binary(_, a, b) => 1 + a.node_count() + b.node_count(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Writeback {
    None,
    /// AArch64 pre-index: `[x0, #8]!`
    Pre,
}

/// A memory operand in either Intel (`[base + index*scale + disp]`) or AT&T
/// (`disp(base, index, scale)`) form.
#[derive(Clone, Debug)]
pub struct Mem {
    pub base: Option<String>,
    pub index: Option<String>,
    pub scale: u8,
    pub disp: Expr,
    pub rip: bool,
    pub writeback: Writeback,
    /// Explicit size keyword, e.g. `qword ptr`.
    pub size_hint: Option<u8>,
}

impl Mem {
    pub fn empty(span: Span) -> Mem {
        Mem {
            base: None,
            index: None,
            scale: 1,
            disp: Expr::int(0, span),
            rip: false,
            writeback: Writeback::None,
            size_hint: None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Operand {
    Reg(String),
    Expr(Expr),
    /// A floating-point immediate such as `#0.0`.
    Float(f64),
    Mem(Mem),
    Str(String),
    RegList(Vec<String>),
    /// An AArch64/ARM modifier keyword such as `lsl` or `sxtw`, used together
    /// with the operand that follows it.
    Modifier(String),
}

impl Operand {
    pub fn span(&self) -> Span {
        match self {
            Operand::Reg(_) | Operand::RegList(_) | Operand::Str(_) | Operand::Modifier(_) => {
                Span::dummy()
            }
            Operand::Expr(e) => e.span,
            Operand::Float(_) => Span::dummy(),
            Operand::Mem(m) => m.disp.span,
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Operand::Reg(r) => format!("register `{}`", r),
            Operand::Expr(_) => "expression".to_string(),
            Operand::Float(v) => format!("floating-point literal `{}`", v),
            Operand::Mem(_) => "memory operand".to_string(),
            Operand::Str(s) => format!("string \"{}\"", s),
            Operand::RegList(_) => "register list".to_string(),
            Operand::Modifier(m) => format!("modifier `{}`", m),
        }
    }
}

pub const FLAG_RVC: u8 = 1 << 0;

#[derive(Clone, Debug)]
pub struct ParsedInsn {
    pub mnemonic: String,
    pub operands: Vec<Operand>,
    pub span: Span,
    pub flags: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DataUnit {
    Byte,
    Short,
    Word,
    Long,
    Quad,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AlignKind {
    /// `.align`: power-of-two on AArch64/RISC-V, byte count on x86.
    Default,
    /// `.p2align`
    Pow2,
    /// `.balign`
    Bytes,
}

#[derive(Clone, Debug)]
pub enum DataItem {
    Expr(Expr),
    Bytes(Vec<u8>),
}

#[derive(Clone, Debug)]
pub enum Directive {
    Section { name: String, flags: Option<String>, ty: Option<String>, span: Span },
    Globl(Vec<(String, Span)>),
    Equ { name: String, name_span: Span, value: Expr },
    Align { kind: AlignKind, value: Expr, fill: Option<Expr>, max_skip: Option<Expr>, span: Span },
    Data { unit: DataUnit, items: Vec<DataItem>, span: Span },
    Ascii { nul: bool, items: Vec<Vec<u8>>, span: Span },
    Space { count: Expr, fill: Option<Expr>, span: Span },
    Org(Expr),
    Syntax(Syntax),
    /// `.option rvc` / `.option norvc` / `.option arch,...`
    Option(String),
    /// `.arch`, `.cpu`, `.machine`
    Arch(String),
    Type { name: String, ty: String },
    Size { name: String, size: Expr },
    File(String),
    Ident(String),
    Ignored,
}

impl Directive {
    pub fn name(&self) -> &'static str {
        match self {
            Directive::Section { .. } => ".section",
            Directive::Globl(_) => ".globl",
            Directive::Equ { .. } => ".equ",
            Directive::Align { .. } => ".align",
            Directive::Data { .. } => ".data-directive",
            Directive::Ascii { .. } => ".ascii",
            Directive::Space { .. } => ".space",
            Directive::Org(_) => ".org",
            Directive::Syntax(_) => ".syntax",
            Directive::Option(_) => ".option",
            Directive::Arch(_) => ".arch",
            Directive::Type { .. } => ".type",
            Directive::Size { .. } => ".size",
            Directive::File(_) => ".file",
            Directive::Ident(_) => ".ident",
            Directive::Ignored => "directive",
        }
    }
}

#[derive(Clone, Debug)]
pub enum LabelName {
    Sym(String),
    Numeric(u32),
}

impl LabelName {
    pub fn display(&self) -> String {
        match self {
            LabelName::Sym(s) => s.clone(),
            LabelName::Numeric(n) => n.to_string(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Label {
    pub name: LabelName,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum StmtKind {
    Empty,
    Insn(ParsedInsn),
    Dir(Directive),
}

#[derive(Clone, Debug)]
pub struct Stmt {
    pub labels: Vec<Label>,
    pub kind: StmtKind,
    pub span: Span,
}

impl Stmt {
    pub fn is_empty(&self) -> bool {
        self.labels.is_empty() && matches!(self.kind, StmtKind::Empty)
    }
}

/// A whole translation unit.
#[derive(Clone, Debug, Default)]
pub struct Program {
    pub stmts: Vec<Stmt>,
}
