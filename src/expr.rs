//! Expression evaluation: constant folding, symbol arithmetic and relocatable
//! value tracking.
//!
//! Values are one of three kinds:
//!
//! * [`EvalValue::Abs`]     — a plain integer, known at assembly time.
//! * [`EvalValue::Reloc`]   — an offset inside a section (a defined label).
//! * [`EvalValue::SymReloc`]— a reference to a symbol whose value is not known
//!   yet (an external or forward-declared symbol); it becomes an ELF relocation.
//!
//! Only meaningful combinations are allowed: `label + 4` and `label2 - label1`
//! fold, while `label * 4` is rejected because no relocation type can express it.

use crate::ast::{BinOp, Expr, ExprKind, UnOp};
use crate::diag::Code;
use crate::source::Span;
use crate::symbol::{SymId, SymState, SymbolTable};

#[derive(Clone, Debug)]
pub struct EvalErr {
    pub code: Code,
    pub message: String,
    pub span: Span,
}

impl EvalErr {
    pub fn new(code: Code, span: Span, message: impl Into<String>) -> EvalErr {
        EvalErr { code, message: message.into(), span }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EvalValue {
    Abs(i128),
    Reloc { section: usize, addend: i128 },
    SymReloc { sym: SymId, addend: i128 },
}

impl EvalValue {
    pub fn is_abs(&self) -> bool {
        matches!(self, EvalValue::Abs(_))
    }

    pub fn addend(&self) -> i128 {
        match self {
            EvalValue::Abs(v) => *v,
            EvalValue::Reloc { addend, .. } => *addend,
            EvalValue::SymReloc { addend, .. } => *addend,
        }
    }

    pub fn with_addend(self, extra: i128) -> Result<EvalValue, ()> {
        match self {
            EvalValue::Abs(v) => v.checked_add(extra).map(EvalValue::Abs).ok_or(()),
            EvalValue::Reloc { section, addend } => addend
                .checked_add(extra)
                .map(|a| EvalValue::Reloc { section, addend: a })
                .ok_or(()),
            EvalValue::SymReloc { sym, addend } => addend
                .checked_add(extra)
                .map(|a| EvalValue::SymReloc { sym, addend: a })
                .ok_or(()),
        }
    }

    pub fn describe(&self) -> &'static str {
        match self {
            EvalValue::Abs(_) => "absolute value",
            EvalValue::Reloc { .. } => "section-relative address",
            EvalValue::SymReloc { .. } => "symbol reference",
        }
    }
}

/// A numeric local label definition (`1:`), recorded per layout pass.
#[derive(Clone, Copy, Debug)]
pub struct LocalDef {
    pub stmt: usize,
    pub section: usize,
    pub offset: i128,
    pub num: u32,
}

/// Evaluation environment for one statement.
pub struct EvalEnv<'a> {
    pub syms: &'a SymbolTable,
    pub locals: &'a [LocalDef],
    pub stmt: usize,
    pub here: i128,
    pub section: usize,
    pub max_depth: u32,
    /// First placement pass: numeric local labels may not be known yet, so a
    /// missing definition yields a placeholder instead of an error.
    pub lenient_locals: bool,
}

impl<'a> EvalEnv<'a> {
    pub fn eval(&self, e: &Expr) -> Result<EvalValue, EvalErr> {
        let mut visiting: Vec<SymId> = Vec::new();
        self.eval_inner(e, 0, &mut visiting)
    }

    fn eval_inner(
        &self,
        e: &Expr,
        depth: u32,
        visiting: &mut Vec<SymId>,
    ) -> Result<EvalValue, EvalErr> {
        if depth > self.max_depth {
            return Err(EvalErr::new(
                Code::EXPR_TOO_DEEP,
                e.span,
                format!("expression nesting exceeds the limit of {}", self.max_depth),
            ));
        }
        match &e.kind {
            ExprKind::Int(v) => Ok(EvalValue::Abs(*v)),
            ExprKind::Here => Ok(EvalValue::Reloc { section: self.section, addend: self.here }),
            ExprKind::Mod { inner, .. } => self.eval_inner(inner, depth + 1, visiting),
            ExprKind::Local { num, forward } => self.local_value(*num, *forward, e.span),
            ExprKind::Sym => self.symbol_value(&e.name, e.span, depth, visiting),
            ExprKind::Unary(op, inner) => {
                let v = self.eval_inner(inner, depth + 1, visiting)?;
                let x = self.as_abs(v, e.span, "unary operator")?;
                let out = match op {
                    UnOp::Neg => x.checked_neg().ok_or_else(|| {
                        EvalErr::new(Code::BAD_EXPRESSION, e.span, "negation overflows 128 bits")
                    })?,
                    UnOp::Not => !x,
                    UnOp::LogNot => {
                        if x == 0 {
                            1
                        } else {
                            0
                        }
                    }
                };
                Ok(EvalValue::Abs(out))
            }
            ExprKind::Binary(op, lhs, rhs) => {
                let l = self.eval_inner(lhs, depth + 1, visiting)?;
                let r = self.eval_inner(rhs, depth + 1, visiting)?;
                self.binary(*op, l, r, e.span)
            }
        }
    }

    fn local_value(&self, num: u32, forward: bool, span: Span) -> Result<EvalValue, EvalErr> {
        let found = if forward {
            self.locals.iter().find(|d| d.num == num && d.stmt > self.stmt)
        } else {
            self.locals.iter().rev().find(|d| d.num == num && d.stmt <= self.stmt)
        };
        match found {
            Some(d) => Ok(EvalValue::Reloc { section: d.section, addend: d.offset }),
            None if self.lenient_locals => {
                // Placeholder: treat it as a reference to the current address so
                // every encoding path sees an ordinary relocatable value.
                Ok(EvalValue::Reloc { section: self.section, addend: self.here })
            }
            None => Err(EvalErr::new(
                Code::LOCAL_LABEL,
                span,
                format!(
                    "no {} definition of numeric local label `{}`",
                    if forward { "forward" } else { "backward" },
                    num
                ),
            )),
        }
    }

    fn symbol_value(
        &self,
        name: &str,
        span: Span,
        depth: u32,
        visiting: &mut Vec<SymId>,
    ) -> Result<EvalValue, EvalErr> {
        let id = match self.syms.get(name) {
            Some(id) => id,
            None => {
                return Err(EvalErr::new(
                    Code::UNDEFINED_SYMBOL,
                    span,
                    format!("undefined symbol `{}`", name),
                ))
            }
        };
        match self.syms.sym(id).state {
            SymState::Defined { section, offset } => {
                Ok(EvalValue::Reloc { section, addend: offset })
            }
            SymState::Absolute(v) => Ok(EvalValue::Abs(v)),
            SymState::Undefined => Ok(EvalValue::SymReloc { sym: id, addend: 0 }),
            SymState::Equate => {
                if visiting.contains(&id) {
                    let mut chain: Vec<String> = visiting
                        .iter()
                        .map(|i| self.syms.sym(*i).name.clone())
                        .collect();
                    chain.push(name.to_string());
                    return Err(EvalErr::new(
                        Code::CIRCULAR_EQU,
                        span,
                        format!("circular `.equ` definition: {}", chain.join(" -> ")),
                    ));
                }
                if visiting.len() as u32 >= self.max_depth {
                    return Err(EvalErr::new(
                        Code::EXPR_TOO_DEEP,
                        span,
                        "`.equ` chain is too long",
                    ));
                }
                let body = self.syms.sym(id).equ.clone();
                let body = match body {
                    Some(b) => b,
                    None => {
                        return Err(EvalErr::new(
                            Code::BAD_EXPRESSION,
                            span,
                            format!("symbol `{}` has no definition", name),
                        ))
                    }
                };
                visiting.push(id);
                let out = self.eval_inner(&body, depth + 1, visiting);
                visiting.pop();
                let value = out?;
                if !value.is_abs() {
                    return Err(EvalErr::new(
                        Code::RELOCATION,
                        span,
                        format!(
                            "`.equ` symbol `{}` must resolve to an absolute value, found {}",
                            name,
                            value.describe()
                        ),
                    ));
                }
                Ok(value)
            }
        }
    }

    fn as_abs(&self, v: EvalValue, span: Span, what: &str) -> Result<i128, EvalErr> {
        match v {
            EvalValue::Abs(x) => Ok(x),
            other => Err(EvalErr::new(
                Code::RELOCATION,
                span,
                format!("{} requires an absolute constant, found {}", what, other.describe()),
            )),
        }
    }

    fn binary(
        &self,
        op: BinOp,
        l: EvalValue,
        r: EvalValue,
        span: Span,
    ) -> Result<EvalValue, EvalErr> {
        use BinOp::*;
        match op {
            Add => self.combine_add(l, r, span),
            Sub => self.combine_sub(l, r, span),
            Eq | Ne | Lt | Le | Gt | Ge => {
                let a = self.as_abs(l, span, "comparison")?;
                let b = self.as_abs(r, span, "comparison")?;
                let v = match op {
                    Eq => a == b,
                    Ne => a != b,
                    Lt => a < b,
                    Le => a <= b,
                    Gt => a > b,
                    Ge => a >= b,
                    _ => unreachable!(),
                };
                Ok(EvalValue::Abs(if v { 1 } else { 0 }))
            }
            _ => {
                let a = self.as_abs(l, span, "arithmetic")?;
                let b = self.as_abs(r, span, "arithmetic")?;
                let overflow =
                    || EvalErr::new(Code::BAD_EXPRESSION, span, "arithmetic overflows 128 bits");
                let v = match op {
                    Mul => a.checked_mul(b).ok_or_else(overflow)?,
                    Div => {
                        if b == 0 {
                            return Err(EvalErr::new(
                                Code::DIVISION_BY_ZERO,
                                span,
                                "division by zero in constant expression",
                            ));
                        }
                        a.checked_div(b).ok_or_else(overflow)?
                    }
                    Mod => {
                        if b == 0 {
                            return Err(EvalErr::new(
                                Code::DIVISION_BY_ZERO,
                                span,
                                "modulo by zero in constant expression",
                            ));
                        }
                        a.checked_rem(b).ok_or_else(overflow)?
                    }
                    Shl => {
                        if !(0..128).contains(&b) {
                            return Err(EvalErr::new(
                                Code::BAD_EXPRESSION,
                                span,
                                format!("shift amount {} is out of range", b),
                            ));
                        }
                        a.checked_shl(b as u32).ok_or_else(overflow)?
                    }
                    Shr => {
                        if !(0..128).contains(&b) {
                            return Err(EvalErr::new(
                                Code::BAD_EXPRESSION,
                                span,
                                format!("shift amount {} is out of range", b),
                            ));
                        }
                        a >> b
                    }
                    And => a & b,
                    Or => a | b,
                    Xor => a ^ b,
                    _ => unreachable!(),
                };
                Ok(EvalValue::Abs(v))
            }
        }
    }

    fn combine_add(&self, l: EvalValue, r: EvalValue, span: Span) -> Result<EvalValue, EvalErr> {
        let overflow =
            || EvalErr::new(Code::BAD_EXPRESSION, span, "addition overflows 128 bits");
        match (l, r) {
            (EvalValue::Abs(a), EvalValue::Abs(b)) => {
                a.checked_add(b).map(EvalValue::Abs).ok_or_else(overflow)
            }
            (EvalValue::Reloc { .. } | EvalValue::SymReloc { .. }, EvalValue::Abs(b)) => {
                l.with_addend(b).map_err(|_| overflow())
            }
            (EvalValue::Abs(a), EvalValue::Reloc { .. } | EvalValue::SymReloc { .. }) => {
                r.with_addend(a).map_err(|_| overflow())
            }
            (a, b) => Err(EvalErr::new(
                Code::RELOCATION,
                span,
                format!("cannot add {} and {}", a.describe(), b.describe()),
            )),
        }
    }

    fn combine_sub(&self, l: EvalValue, r: EvalValue, span: Span) -> Result<EvalValue, EvalErr> {
        let overflow =
            || EvalErr::new(Code::BAD_EXPRESSION, span, "subtraction overflows 128 bits");
        match (l, r) {
            (EvalValue::Abs(a), EvalValue::Abs(b)) => {
                a.checked_sub(b).map(EvalValue::Abs).ok_or_else(overflow)
            }
            (v @ (EvalValue::Reloc { .. } | EvalValue::SymReloc { .. }), EvalValue::Abs(b)) => {
                let neg = b.checked_neg().ok_or_else(overflow)?;
                v.with_addend(neg).map_err(|_| overflow())
            }
            (
                EvalValue::Reloc { section: s1, addend: a1 },
                EvalValue::Reloc { section: s2, addend: a2 },
            ) => {
                if s1 != s2 {
                    return Err(EvalErr::new(
                        Code::RELOCATION,
                        span,
                        "cannot subtract addresses from different sections",
                    ));
                }
                a1.checked_sub(a2).map(EvalValue::Abs).ok_or_else(overflow)
            }
            (a, b) => Err(EvalErr::new(
                Code::RELOCATION,
                span,
                format!("cannot subtract {} from {}", b.describe(), a.describe()),
            )),
        }
    }
}

/// Fold an expression that mentions no symbols. Returns `None` when the value
/// is not available at parse time. Used for `.rept` counts and `.align`
/// arguments, where the assembler must know the number immediately.
pub fn fold_const(e: &Expr) -> Option<i128> {
    fold_inner(e, 0)
}

fn fold_inner(e: &Expr, depth: u32) -> Option<i128> {
    if depth > 256 {
        return None;
    }
    match &e.kind {
        ExprKind::Int(v) => Some(*v),
        ExprKind::Sym | ExprKind::Local { .. } | ExprKind::Here => None,
        ExprKind::Mod { .. } => None,
        ExprKind::Unary(op, a) => {
            let x = fold_inner(a, depth + 1)?;
            Some(match op {
                UnOp::Neg => x.checked_neg()?,
                UnOp::Not => !x,
                UnOp::LogNot => {
                    if x == 0 {
                        1
                    } else {
                        0
                    }
                }
            })
        }
        ExprKind::Binary(op, a, b) => {
            let l = fold_inner(a, depth + 1)?;
            let r = fold_inner(b, depth + 1)?;
            Some(match op {
                BinOp::Add => l.checked_add(r)?,
                BinOp::Sub => l.checked_sub(r)?,
                BinOp::Mul => l.checked_mul(r)?,
                BinOp::Div => {
                    if r == 0 {
                        return None;
                    }
                    l.checked_div(r)?
                }
                BinOp::Mod => {
                    if r == 0 {
                        return None;
                    }
                    l.checked_rem(r)?
                }
                BinOp::Shl => {
                    if !(0..128).contains(&r) {
                        return None;
                    }
                    l.checked_shl(r as u32)?
                }
                BinOp::Shr => {
                    if !(0..128).contains(&r) {
                        return None;
                    }
                    l >> r
                }
                BinOp::And => l & r,
                BinOp::Or => l | r,
                BinOp::Xor => l ^ r,
                BinOp::Eq => (l == r) as i128,
                BinOp::Ne => (l != r) as i128,
                BinOp::Lt => (l < r) as i128,
                BinOp::Le => (l <= r) as i128,
                BinOp::Gt => (l > r) as i128,
                BinOp::Ge => (l >= r) as i128,
            })
        }
    }
}
