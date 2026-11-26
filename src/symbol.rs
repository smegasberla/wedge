//! Symbol table shared by every pass.

use std::collections::HashMap;

use crate::ast::Expr;
use crate::source::Span;

pub type SymId = usize;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Binding {
    Local,
    Global,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SymKind {
    NoType,
    Func,
    Object,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SymState {
    /// Referenced but never defined; becomes an external relocation target.
    Undefined,
    /// Defined at `offset` within `section`.
    Defined { section: usize, offset: i128 },
    /// An absolute value produced by `.equ`.
    Absolute(i128),
    /// An `.equ` whose expression has not been folded yet.
    Equate,
}

#[derive(Clone, Debug)]
pub struct Symbol {
    pub name: String,
    pub state: SymState,
    pub equ: Option<Expr>,
    pub binding: Binding,
    pub kind: SymKind,
    pub size: u64,
    pub span: Span,
    pub referenced: bool,
}

impl Symbol {
    pub fn is_defined(&self) -> bool {
        matches!(
            self.state,
            SymState::Defined { .. } | SymState::Absolute(_) | SymState::Equate
        )
    }

    pub fn is_equate(&self) -> bool {
        matches!(self.state, SymState::Equate)
    }
}

#[derive(Default)]
pub struct SymbolTable {
    syms: Vec<Symbol>,
    index: HashMap<String, SymId>,
}

impl SymbolTable {
    pub fn new() -> SymbolTable {
        SymbolTable { syms: Vec::new(), index: HashMap::new() }
    }

    /// Return the id for `name`, creating an undefined entry if needed.
    pub fn intern(&mut self, name: &str, span: Span) -> SymId {
        if let Some(id) = self.index.get(name) {
            return *id;
        }
        let id = self.syms.len();
        self.syms.push(Symbol {
            name: name.to_string(),
            state: SymState::Undefined,
            equ: None,
            binding: Binding::Local,
            kind: SymKind::NoType,
            size: 0,
            span,
            referenced: false,
        });
        self.index.insert(name.to_string(), id);
        id
    }

    pub fn get(&self, name: &str) -> Option<SymId> {
        self.index.get(name).copied()
    }

    pub fn len(&self) -> usize {
        self.syms.len()
    }

    pub fn is_empty(&self) -> bool {
        self.syms.is_empty()
    }

    pub fn sym(&self, id: SymId) -> &Symbol {
        // All ids come from this table, so indexing is safe; the fallback keeps
        // the assembler panic-free even if an invariant is violated internally.
        static EMPTY: Symbol = Symbol {
            name: String::new(),
            state: SymState::Undefined,
            equ: None,
            binding: Binding::Local,
            kind: SymKind::NoType,
            size: 0,
            span: Span { file: 0, start: 0, end: 0 },
            referenced: false,
        };
        self.syms.get(id).unwrap_or(&EMPTY)
    }

    pub fn sym_mut(&mut self, id: SymId) -> Option<&mut Symbol> {
        self.syms.get_mut(id)
    }

    pub fn iter(&self) -> impl Iterator<Item = (SymId, &Symbol)> {
        self.syms.iter().enumerate()
    }

    pub fn mark_referenced(&mut self, name: &str, span: Span) {
        let id = self.intern(name, span);
        if let Some(s) = self.syms.get_mut(id) {
            s.referenced = true;
        }
    }

    /// Define a label. Returns `Err(existing)` when the symbol was already
    /// defined, so the caller can emit a duplicate-definition diagnostic.
    pub fn define_label(
        &mut self,
        name: &str,
        section: usize,
        offset: i128,
        span: Span,
        allow_redefine: bool,
    ) -> Result<SymId, (SymId, SymState)> {
        let id = self.intern(name, span);
        let sym = &mut self.syms[id];
        if !allow_redefine {
            if let SymState::Defined { .. } = sym.state {
                return Err((id, sym.state));
            }
            if matches!(sym.state, SymState::Absolute(_) | SymState::Equate) {
                return Err((id, sym.state));
            }
        }
        sym.state = SymState::Defined { section, offset };
        sym.span = span;
        Ok(id)
    }

    /// Define (or redefine) an absolute equate.
    pub fn define_equ(
        &mut self,
        name: &str,
        expr: Expr,
        span: Span,
        allow_redefine: bool,
    ) -> Result<SymId, SymId> {
        let id = self.intern(name, span);
        let sym = &mut self.syms[id];
        if !allow_redefine && matches!(sym.state, SymState::Equate | SymState::Absolute(_)) {
            return Err(id);
        }
        sym.state = SymState::Equate;
        sym.equ = Some(expr);
        sym.span = span;
        Ok(id)
    }

    /// Define a constant absolute symbol (used for `.set` of a literal).
    pub fn define_absolute(&mut self, name: &str, value: i128, span: Span) {
        let id = self.intern(name, span);
        let sym = &mut self.syms[id];
        sym.state = SymState::Absolute(value);
        sym.span = span;
    }

    pub fn set_binding(&mut self, name: &str, binding: Binding, span: Span) -> SymId {
        let id = self.intern(name, span);
        if let Some(s) = self.syms.get_mut(id) {
            s.binding = binding;
        }
        id
    }

    pub fn clear_definitions(&mut self) {
        for s in &mut self.syms {
            if matches!(s.state, SymState::Defined { .. }) {
                s.state = SymState::Undefined;
            }
        }
    }

    /// Symbols starting with `.L` (and `$`-prefixed temporaries) are local
    /// scratch labels that are not emitted into the object file.
    pub fn is_scratch_name(name: &str) -> bool {
        name.starts_with(".L") || name.starts_with("$")
    }
}
