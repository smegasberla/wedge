//! Multi-pass layout: symbol collection, address assignment, relaxation and
//! final encoding.
//!
//! The engine is a standard iterative assembler:
//!
//! 1. `collect_references` interns every symbol mentioned anywhere so that
//!    evaluation can always produce a relocation instead of failing.
//! 2. `place_once` assigns an address to every label and computes a size for
//!    every statement. Sizes are produced by the *same* encoder used for final
//!    emission, so a measurement can never disagree with the real bytes.
//! 3. Passes repeat until the size vector stops changing. Forward references use
//!    the previous pass's symbol values, which is what makes branch relaxation
//!    and `.align` padding converge. Oscillation is detected and reported as
//!    `E5003` instead of looping.
//! 4. `emit` produces section bytes and relocation entries.

use std::collections::HashSet;

use crate::ast::*;
use crate::diag::{Code, Diagnostics};
use crate::expr::{EvalEnv, LocalDef};
use crate::limits::Limits;
use crate::source::Span;
use crate::symbol::{Binding, SymId, SymKind, SymState, SymbolTable};
use crate::target::{
    put_field, EncodeCtx, Mode, Reloc, Section, Target, SHF_ALLOC, SHF_EXECINSTR, SHF_WRITE,
};

pub struct Artifact {
    pub sections: Vec<Section>,
    pub syms: SymbolTable,
    pub relocs: Vec<Vec<Reloc>>,
    pub target: &'static dyn Target,
    pub syntax: Syntax,
}

pub struct Assembler {
    pub target: &'static dyn Target,
    pub limits: Limits,
    pub diags: Diagnostics,
    pub syms: SymbolTable,
    pub sections: Vec<Section>,
    pub relocs: Vec<Vec<Reloc>>,
    stmts: Vec<Stmt>,
    sizes: Vec<u32>,
    local_defs: Vec<LocalDef>,
    prev_local_defs: Vec<LocalDef>,
    bases: Vec<i128>,
    first_pass: bool,
    syntax: Syntax,
    /// Labels already reported as duplicates, which later passes must not
    /// re-place (see `place_once`).
    dup_labels: std::collections::HashSet<String>,
    /// Diagnostics about the translation unit as a whole, which are found
    /// exactly once (a duplicated label, a redefined `.equ`). They must survive
    /// the per-pass reset of `diags` in `run`, so they are collected apart.
    sticky: Diagnostics,
}

impl Assembler {
    pub fn new(
        stmts: Vec<Stmt>,
        target: &'static dyn Target,
        syntax: Syntax,
        limits: Limits,
    ) -> Assembler {
        let sizes = vec![u32::MAX; stmts.len()];
        let mut sections = Vec::new();
        sections.push(Section::progbits(".text", SHF_ALLOC | SHF_EXECINSTR));
        sections.push(Section::progbits(".data", SHF_ALLOC | SHF_WRITE));
        sections.push(Section::nobits(".bss", SHF_ALLOC | SHF_WRITE));
        let relocs = vec![Vec::new(); sections.len()];
        Assembler {
            target,
            diags: Diagnostics::new(limits.max_errors),
            sticky: Diagnostics::new(limits.max_errors),
            limits,
            syms: SymbolTable::new(),
            sections,
            relocs,
            stmts,
            sizes,
            local_defs: Vec::new(),
            prev_local_defs: Vec::new(),
            bases: vec![0; 3],
            first_pass: true,
            dup_labels: std::collections::HashSet::new(),
            syntax,
        }
    }

    pub fn run(mut self, elf: bool) -> Result<Artifact, Diagnostics> {
        self.collect_references();
        let mode = if elf { Mode::Measure } else { Mode::Bin };

        let mut hashes: Vec<u64> = Vec::new();
        let mut converged = false;
        let max_errors = self.limits.max_errors;
        for _ in 0..self.limits.relax_iterations.max(1) {
            self.update_bases();
            // Measuring a statement re-encodes it, so every pass rediscovers
            // the same errors. Each pass therefore gets a fresh sink: only the
            // final pass's diagnostics describe the final layout, and keeping a
            // single pass's worth is what stops one bad instruction from being
            // reported once per relaxation pass.
            self.diags = Diagnostics::new(max_errors);
            let changed = self.place_once(mode);
            if self.diags.is_full() {
                break;
            }
            if !changed {
                converged = true;
                break;
            }
            let h = self.size_hash();
            if hashes.contains(&h) {
                self.diags.error(
                    Code::LAYOUT_DIVERGED,
                    None,
                    "layout oscillates; a `.align` directive and a relaxing branch disagree",
                );
                break;
            }
            hashes.push(h);
            self.first_pass = false;
        }
        // Fold the once-per-unit diagnostics back in front of the final pass's
        // measurements, so the report reads in source order.
        let mut merged = std::mem::replace(&mut self.sticky, Diagnostics::new(max_errors));
        merged.extend_from(std::mem::replace(&mut self.diags, Diagnostics::new(max_errors)));
        self.diags = merged;

        if !converged && !self.diags.has_errors() {
            self.diags.error(
                Code::LAYOUT_DIVERGED,
                None,
                format!(
                    "layout did not converge after {} passes",
                    self.limits.relax_iterations
                ),
            );
        }

        self.first_pass = false;
        if !self.diags.has_errors() {
            self.check_equates();
        }
        if !self.diags.has_errors() {
            self.update_bases();
            let final_mode = if elf { Mode::Elf } else { Mode::Bin };
            if let Err(()) = self.emit(final_mode) {
                // Diagnostics were recorded; fall through to the error return.
            }
        }
        if self.diags.has_errors() {
            return Err(self.diags);
        }
        Ok(Artifact {
            sections: self.sections,
            syms: self.syms,
            relocs: self.relocs,
            target: self.target,
            syntax: self.syntax,
        })
    }

    fn size_hash(&self) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        for s in &self.sizes {
            h ^= *s as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        for s in &self.sections {
            h ^= s.size;
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    }

    /// Flat-binary section bases, computed from the current sizes.
    fn update_bases(&mut self) {
        let mut base: i128 = 0;
        for i in 0..self.sections.len() {
            let align = self.sections[i].align.max(1) as i128;
            base = ((base + align - 1) / align) * align;
            if self.bases.len() <= i {
                self.bases.push(base);
            } else {
                self.bases[i] = base;
            }
            base += self.sections[i].size as i128;
        }
    }

    // -----------------------------------------------------------------------
    // Pass 0: reference collection
    // -----------------------------------------------------------------------

    fn collect_references(&mut self) {
        let stmts = std::mem::take(&mut self.stmts);
        for stmt in &stmts {
            match &stmt.kind {
                StmtKind::Insn(insn) => {
                    for op in &insn.operands {
                        self.collect_operand(op);
                    }
                }
                StmtKind::Dir(d) => match d {
                    Directive::Equ { value, .. } => self.collect_expr(value),
                    Directive::Align { value, fill, max_skip, .. } => {
                        self.collect_expr(value);
                        if let Some(f) = fill {
                            self.collect_expr(f);
                        }
                        if let Some(m) = max_skip {
                            self.collect_expr(m);
                        }
                    }
                    Directive::Data { items, .. } => {
                        for it in items {
                            if let DataItem::Expr(e) = it {
                                self.collect_expr(e);
                            }
                        }
                    }
                    Directive::Space { count, fill, .. } => {
                        self.collect_expr(count);
                        if let Some(f) = fill {
                            self.collect_expr(f);
                        }
                    }
                    Directive::Org(e) => self.collect_expr(e),
                    Directive::Size { size, .. } => self.collect_expr(size),
                    _ => {}
                },
                StmtKind::Empty => {}
            }
        }
        self.stmts = stmts;
    }

    fn collect_operand(&mut self, op: &Operand) {
        match op {
            Operand::Expr(e) => self.collect_expr(e),
            Operand::Mem(m) => self.collect_expr(&m.disp),
            _ => {}
        }
    }

    fn collect_expr(&mut self, e: &Expr) {
        let mut found: Vec<(String, Span)> = Vec::new();
        e.for_each_symbol(&mut |name, span| found.push((name.to_string(), span)));
        for (name, span) in found {
            self.syms.mark_referenced(&name, span);
        }
    }

    // -----------------------------------------------------------------------
    // Pass 1: placement
    // -----------------------------------------------------------------------

    fn place_once(&mut self, mode: Mode) -> bool {
        let mut changed = false;
        self.prev_local_defs = std::mem::take(&mut self.local_defs);
        self.local_defs.clear();
        let nsec = self.sections.len();
        let mut offsets = vec![0i128; nsec];
        let mut cur = 0usize; // .text

        let stmts = std::mem::take(&mut self.stmts);
        for idx in 0..stmts.len() {
            let stmt = &stmts[idx];
            // --- labels ------------------------------------------------------
            for label in &stmt.labels {
                match &label.name {
                    LabelName::Sym(name) => {
                        let prev = self.syms.get(name).map(|id| self.syms.sym(id).state);
                        // Later passes re-place every label, but a label that was
                        // already reported as a duplicate must keep its first
                        // definition or the layout would oscillate between them.
                        let allow = !self.first_pass && !self.dup_labels.contains(name);
                        match self.syms.define_label(name, cur, offsets[cur], label.span, allow) {
                            Ok(_) => {
                                if let Some(SymState::Defined { section, offset }) = prev {
                                    if section != cur || offset != offsets[cur] {
                                        changed = true;
                                    }
                                }
                            }
                            Err(_) => {
                                if self.first_pass {
                                    self.dup_labels.insert(name.clone());
                                    let where_ = match prev {
                                        Some(SymState::Defined { .. }) => "label",
                                        Some(SymState::Equate) | Some(SymState::Absolute(_)) => {
                                            "`.equ` symbol"
                                        }
                                        _ => "symbol",
                                    };
                                    self.sticky.error(
                                        Code::DUPLICATE_SYMBOL,
                                        Some(label.span),
                                        format!(
                                            "{} `{}` is defined more than once in this translation unit",
                                            where_, name
                                        ),
                                    );
                                }
                            }
                        }
                    }
                    LabelName::Numeric(num) => {
                        self.local_defs.push(LocalDef {
                            stmt: idx,
                            section: cur,
                            offset: offsets[cur],
                            num: *num,
                        });
                    }
                }
            }

            // --- body --------------------------------------------------------
            let mut size: i128 = 0;
            match &stmt.kind {
                StmtKind::Empty => {}
                StmtKind::Insn(insn) => {
                    let target = self.target;
                    let res = {
                        let env = EvalEnv {
                            syms: &self.syms,
                            locals: &self.prev_local_defs,
                            lenient_locals: self.first_pass,
                            stmt: idx,
                            here: offsets[cur],
                            section: cur,
                            max_depth: self.limits.max_expr_depth,
                        };
                        let ctx = EncodeCtx {
                            env: &env,
                            mode,
                            syntax: self.syntax,
                            target,
                            bases: &self.bases,
                            flags: insn.flags,
                            limits: &self.limits,
                            final_pass: false,
                        };
                        target.encode(&ctx, insn)
                    };
                    match res {
                        Ok(enc) => {
                            let new_size = enc.len() as u32;
                            let committed = self.sizes[idx];
                            if committed != new_size {
                                changed = true;
                                self.sizes[idx] = new_size;
                            }
                            size = new_size as i128;
                        }
                        Err(d) => {
                            self.diags.push(d);
                            // Reserve the widest possible instruction so the
                            // rest of the file still lays out and more errors
                            // can be reported.
                            let fallback = 15u32;
                            size = match self.sizes[idx] {
                                u32::MAX => fallback as i128,
                                v => v as i128,
                            };
                            if self.sizes[idx] == u32::MAX {
                                self.sizes[idx] = fallback;
                                changed = true;
                            }
                        }
                    }
                }
                StmtKind::Dir(dir) => {
                    size = self.directive_size(dir, idx, &mut cur, &mut offsets);
                }
            }

            if self.diags.is_full() {
                break;
            }
            if size > 0 {
                offsets[cur] += size;
            }
            if offsets[cur] > self.sections[cur].size as i128 {
                self.sections[cur].size = offsets[cur] as u64;
                changed = true;
            }
        }
        self.stmts = stmts;
        // Any section that shrank must be reflected too.
        for i in 0..nsec {
            let new = offsets[i] as u64;
            if self.sections[i].size != new {
                self.sections[i].size = new;
                changed = true;
            }
        }
        changed
    }

    /// Size of one directive, applying side effects (section switches, symbol
    /// definitions, `.org` moves).
    fn directive_size(
        &mut self,
        dir: &Directive,
        _idx: usize,
        cur: &mut usize,
        offsets: &mut [i128],
    ) -> i128 {
        match dir {
            Directive::Section { name, flags, ty, .. } => {
                *cur = self.ensure_section(name, flags.as_deref(), ty.as_deref());
                0
            }
            Directive::Globl(names) => {
                for (n, sp) in names {
                    self.syms.set_binding(n, Binding::Global, *sp);
                }
                0
            }
            Directive::Equ { name, name_span, value } => {
                let allow = !self.first_pass;
                if self
                    .syms
                    .define_equ(name, value.clone(), *name_span, allow)
                    .is_err()
                    && self.first_pass
                {
                    self.sticky.error(
                        Code::SYMBOL_REDEFINED,
                        Some(*name_span),
                        format!("`.equ` symbol `{}` is already defined", name),
                    );
                }
                0
            }
            Directive::Align { kind, value, max_skip, span, .. } => {
                let align = match self.align_bytes(*kind, value, *span) {
                    Some(a) => a,
                    None => return 0,
                };
                let off = offsets[*cur];
                let mut pad = padding(off, align);
                if let Some(m) = max_skip {
                    let max = {
                        let env = EvalEnv {
                            syms: &self.syms,
                            locals: &self.prev_local_defs,
                            lenient_locals: self.first_pass,
                            stmt: 0,
                            here: off,
                            section: *cur,
                            max_depth: self.limits.max_expr_depth,
                        };
                        env.eval(m).ok().filter(|v| v.is_abs()).map(|v| v.addend())
                    };
                    if let Some(max) = max {
                        if pad > max {
                            pad = 0;
                        }
                    }
                }
                pad
            }
            Directive::Data { unit, items, span } => {
                let unit_bytes = self.unit_bytes(*unit);
                let mut total = 0i128;
                for it in items {
                    total += match it {
                        DataItem::Bytes(b) => b.len() as i128,
                        DataItem::Expr(e) => {
                            self.check_data_range(e, unit_bytes, *span);
                            unit_bytes as i128
                        }
                    };
                }
                total
            }
            Directive::Ascii { nul, items, .. } => {
                let mut total = 0i128;
                for s in items {
                    total += s.len() as i128 + (*nul as i128);
                }
                total
            }
            Directive::Space { count, span, .. } => {
                let env = EvalEnv {
                    syms: &self.syms,
                    locals: &self.prev_local_defs,
                    lenient_locals: self.first_pass,
                    stmt: 0,
                    here: offsets[*cur],
                    section: *cur,
                    max_depth: self.limits.max_expr_depth,
                };
                match env.eval(count) {
                    Ok(v) if v.is_abs() => {
                        let n = v.addend();
                        if n < 0 {
                            self.diags.error(
                                Code::BAD_DIRECTIVE_ARG,
                                Some(*span),
                                ".space count must not be negative",
                            );
                            0
                        } else if n > self.limits.max_output_bytes as i128 {
                            self.diags.error(
                                Code::INPUT_TOO_LARGE,
                                Some(*span),
                                format!(
                                    ".space count {} exceeds the {} byte output limit",
                                    n, self.limits.max_output_bytes
                                ),
                            );
                            0
                        } else {
                            n
                        }
                    }
                    Ok(v) => {
                        self.diags.error(
                            Code::RELOCATION,
                            Some(*span),
                            format!(".space count must be absolute, found {}", v.describe()),
                        );
                        0
                    }
                    Err(e) => {
                        self.diags.push(crate::diag::Diagnostic::new(e.code, e.message, Some(e.span)));
                        0
                    }
                }
            }
            Directive::Org(e) => {
                let env = EvalEnv {
                    syms: &self.syms,
                    locals: &self.prev_local_defs,
                    lenient_locals: self.first_pass,
                    stmt: 0,
                    here: offsets[*cur],
                    section: *cur,
                    max_depth: self.limits.max_expr_depth,
                };
                match env.eval(e) {
                    Ok(v) if v.is_abs() => {
                        let want = v.addend();
                        let have = offsets[*cur];
                        if want < have {
                            self.diags.error(
                                Code::BAD_DIRECTIVE_ARG,
                                Some(e.span),
                                format!(".org cannot move backwards ({} < {})", want, have),
                            );
                            0
                        } else {
                            offsets[*cur] = want;
                            0
                        }
                    }
                    _ => {
                        self.diags.error(
                            Code::RELOCATION,
                            Some(e.span),
                            ".org requires an absolute constant",
                        );
                        0
                    }
                }
            }
            Directive::Type { name, ty } => {
                if let Some(id) = self.syms.get(name) {
                    if let Some(sym) = self.syms.sym_mut(id) {
                        sym.kind = if ty.contains("func") {
                            SymKind::Func
                        } else if ty.contains("object") {
                            SymKind::Object
                        } else {
                            SymKind::NoType
                        };
                    }
                }
                0
            }
            Directive::Size { name, size } => {
                let env = EvalEnv {
                    syms: &self.syms,
                    locals: &self.prev_local_defs,
                    lenient_locals: self.first_pass,
                    stmt: 0,
                    here: offsets[*cur],
                    section: *cur,
                    max_depth: self.limits.max_expr_depth,
                };
                if let Ok(v) = env.eval(size) {
                    if let Some(id) = self.syms.get(name) {
                        if let Some(sym) = self.syms.sym_mut(id) {
                            sym.size = v.addend().max(0) as u64;
                        }
                    }
                }
                0
            }
            _ => 0,
        }
    }

    fn check_data_range(&mut self, e: &Expr, unit_bytes: u8, span: Span) {
        if let Some(v) = crate::expr::fold_const(e) {
            if !crate::target::fits_bits(v, unit_bytes as u32 * 8) {
                self.diags.error(
                    Code::IMM_RANGE,
                    Some(e.span),
                    format!("value {} does not fit in {} byte(s)", v, unit_bytes),
                );
            }
        }
        let _ = span;
    }

    fn align_bytes(&mut self, kind: AlignKind, value: &Expr, span: Span) -> Option<u64> {
        let v = crate::expr::fold_const(value)?;
        let bytes: i128 = match kind {
            AlignKind::Bytes => v,
            AlignKind::Pow2 => {
                if !(0..=31).contains(&v) {
                    self.diags.error(
                        Code::ALIGNMENT,
                        Some(span),
                        format!("alignment exponent {} is out of range (0..31)", v),
                    );
                    return None;
                }
                1i128 << v
            }
            AlignKind::Default => {
                if self.target.align_is_pow2() {
                    if !(0..=31).contains(&v) {
                        self.diags.error(
                            Code::ALIGNMENT,
                            Some(span),
                            format!("alignment exponent {} is out of range (0..31)", v),
                        );
                        return None;
                    }
                    1i128 << v
                } else {
                    v
                }
            }
        };
        if bytes <= 0 || bytes > (1i128 << 20) {
            self.diags.error(
                Code::ALIGNMENT,
                Some(span),
                format!("invalid alignment {}", bytes),
            );
            return None;
        }
        Some(bytes as u64)
    }

    fn unit_bytes(&self, unit: DataUnit) -> u8 {
        match unit {
            DataUnit::Byte => 1,
            DataUnit::Short => 2,
            DataUnit::Word => self.target.word_size(),
            DataUnit::Long => 4,
            DataUnit::Quad => 8,
        }
    }

    fn ensure_section(
        &mut self,
        name: &str,
        flags: Option<&str>,
        ty: Option<&str>,
    ) -> usize {
        if let Some(i) = self.sections.iter().position(|s| s.name == name) {
            return i;
        }
        let nobits = matches!(ty, Some(t) if t.contains("nobits")) || name == ".bss";
        let mut fl = 0u32;
        if let Some(f) = flags {
            if f.contains('a') || f.contains('A') {
                fl |= SHF_ALLOC;
            }
            if f.contains('w') || f.contains('W') {
                fl |= SHF_WRITE;
            }
            if f.contains('x') || f.contains('X') {
                fl |= SHF_EXECINSTR;
            }
        }
        if fl == 0 {
            fl = SHF_ALLOC;
        }
        let sec = if nobits {
            Section::nobits(name, fl)
        } else {
            Section::progbits(name, fl)
        };
        self.sections.push(sec);
        self.relocs.push(Vec::new());
        self.bases.push(0);
        self.sections.len() - 1
    }

    fn check_equates(&mut self) {
        let ids: Vec<SymId> = self
            .syms
            .iter()
            .filter(|(_, s)| s.is_equate())
            .map(|(i, _)| i)
            .collect();
        for id in ids {
            let expr = match self.syms.sym(id).equ.clone() {
                Some(e) => e,
                None => continue,
            };
            let res = {
                let env = EvalEnv {
                    syms: &self.syms,
                    locals: &self.local_defs,
                    lenient_locals: false,
                    stmt: 0,
                    here: 0,
                    section: 0,
                    max_depth: self.limits.max_expr_depth,
                };
                env.eval(&expr)
            };
            match res {
                Ok(v) => {
                    if let Some(sym) = self.syms.sym_mut(id) {
                        sym.state = SymState::Absolute(v.addend());
                        sym.equ = None;
                    }
                }
                Err(e) => {
                    self.diags.push(crate::diag::Diagnostic::new(
                        e.code,
                        e.message,
                        Some(e.span),
                    ));
                }
            }
            if self.diags.is_full() {
                break;
            }
        }
    }

    // -----------------------------------------------------------------------
    // Pass 2: emission
    // -----------------------------------------------------------------------

    fn emit(&mut self, mode: Mode) -> Result<(), ()> {
        for s in &mut self.sections {
            s.data.clear();
            if !s.nobits {
                s.data.resize(s.size as usize, 0);
            }
        }
        for r in &mut self.relocs {
            r.clear();
        }
        let mut offsets = vec![0i128; self.sections.len()];
        let mut cur = 0usize;
        let stmts = std::mem::take(&mut self.stmts);
        let mut ok = true;

        for idx in 0..stmts.len() {
            let stmt = &stmts[idx];
            match &stmt.kind {
                StmtKind::Empty => {}
                StmtKind::Insn(insn) => {
                    let target = self.target;
                    let res = {
                        let env = EvalEnv {
                            syms: &self.syms,
                            locals: &self.local_defs,
                            lenient_locals: false,
                            stmt: idx,
                            here: offsets[cur],
                            section: cur,
                            max_depth: self.limits.max_expr_depth,
                        };
                        let ctx = EncodeCtx {
                            env: &env,
                            mode,
                            syntax: self.syntax,
                            target,
                            bases: &self.bases,
                            flags: insn.flags,
                            limits: &self.limits,
                            final_pass: true,
                        };
                        target.encode(&ctx, insn)
                    };
                    match res {
                        Ok(enc) => {
                            let produced = enc.len() as u32;
                            if produced != self.sizes[idx] {
                                self.diags.error(
                                    Code::LAYOUT_DIVERGED,
                                    Some(insn.span),
                                    format!(
                                        "instruction encoded to {} bytes but {} were reserved",
                                        enc.len(),
                                        self.sizes[idx]
                                    ),
                                );
                                ok = false;
                            }
                            self.write(cur, offsets[cur], &enc.bytes);
                            for mut r in enc.relocs {
                                r.offset += offsets[cur] as u32;
                                self.relocs[cur].push(r);
                            }
                            offsets[cur] += produced as i128;
                        }
                        Err(d) => {
                            self.diags.push(d);
                            ok = false;
                            offsets[cur] += self.sizes[idx] as i128;
                        }
                    }
                }
                StmtKind::Dir(dir) => {
                    let wrote = self.emit_directive(dir, idx, &mut cur, &mut offsets);
                    if !wrote {
                        ok = false;
                    }
                }
            }
            if self.diags.is_full() {
                ok = false;
                break;
            }
        }
        self.stmts = stmts;

        // Final section sizes must match what place() decided.
        for i in 0..self.sections.len() {
            if self.sections[i].size != offsets[i] as u64 {
                self.diags.error(
                    Code::LAYOUT_DIVERGED,
                    None,
                    format!(
                        "section `{}` sized {} but emitted {}",
                        self.sections[i].name, self.sections[i].size, offsets[i]
                    ),
                );
                ok = false;
            }
        }
        if ok {
            Ok(())
        } else {
            Err(())
        }
    }

    fn write(&mut self, section: usize, at: i128, bytes: &[u8]) {
        if section >= self.sections.len() || at < 0 {
            return;
        }
        let s = &mut self.sections[section];
        if s.nobits {
            return;
        }
        let start = at as usize;
        let end = start.saturating_add(bytes.len());
        if end > s.data.len() {
            s.data.resize(end, 0);
        }
        if let Some(dst) = s.data.get_mut(start..end) {
            dst.copy_from_slice(bytes);
        }
    }

    fn emit_directive(
        &mut self,
        dir: &Directive,
        _idx: usize,
        cur: &mut usize,
        offsets: &mut [i128],
    ) -> bool {
        match dir {
            Directive::Section { name, flags, ty, .. } => {
                *cur = self.ensure_section(name, flags.as_deref(), ty.as_deref());
                true
            }
            Directive::Align { kind, value, fill, max_skip, span, .. } => {
                let align = match self.align_bytes(*kind, value, *span) {
                    Some(a) => a,
                    None => return false,
                };
                let off = offsets[*cur];
                let mut pad = padding(off, align);
                if let Some(m) = max_skip {
                    let max = {
                        let env = EvalEnv {
                            syms: &self.syms,
                            locals: &self.local_defs,
                            lenient_locals: false,
                            stmt: 0,
                            here: off,
                            section: *cur,
                            max_depth: self.limits.max_expr_depth,
                        };
                        env.eval(m).ok().filter(|v| v.is_abs()).map(|v| v.addend())
                    };
                    if let Some(max) = max {
                        if pad > max {
                            pad = 0;
                        }
                    }
                }
                if pad > 0 {
                    let executable = self.sections[*cur].flags & SHF_EXECINSTR != 0;
                    let bytes: Vec<u8> = match fill {
                        Some(e) => {
                            let v = match self.const_value(e, *cur, off) {
                                Some(v) => v,
                                None => return false,
                            };
                            vec![(v & 0xff) as u8; pad as usize]
                        }
                        None => {
                            if executable {
                                self.target.code_padding(pad as usize)
                            } else {
                                vec![0u8; pad as usize]
                            }
                        }
                    };
                    self.write(*cur, off, &bytes);
                    offsets[*cur] += pad;
                }
                true
            }
            Directive::Data { unit, items, span } => {
                let unit_bytes = self.unit_bytes(*unit);
                let mut ok = true;
                for it in items {
                    match it {
                        DataItem::Bytes(b) => {
                            if unit_bytes != 1 {
                                self.diags.error(
                                    Code::OPERAND_TYPE,
                                    Some(*span),
                                    "string data is only valid with `.byte`/`.ascii`",
                                );
                                ok = false;
                                continue;
                            }
                            self.write(*cur, offsets[*cur], b);
                            offsets[*cur] += b.len() as i128;
                        }
                        DataItem::Expr(e) => {
                            let bits = unit_bytes as u32 * 8;
                            let field = {
                                let env = EvalEnv {
                                    syms: &self.syms,
                                    locals: &self.local_defs,
                                    lenient_locals: false,
                                    stmt: 0,
                                    here: offsets[*cur],
                                    section: *cur,
                                    max_depth: self.limits.max_expr_depth,
                                };
                                let ctx = EncodeCtx {
                                    env: &env,
                                    mode: Mode::Elf,
                                    syntax: self.syntax,
                                    target: self.target,
                                    bases: &self.bases,
                                    flags: 0,
                                    limits: &self.limits,
                                    final_pass: true,
                                };
                                ctx.abs_field(e, bits)
                            };
                            match field {
                                Ok(f) => {
                                    let kind = self.target.data_reloc(bits);
                                    let mut enc = crate::target::Encoded::new();
                                    let value = {
                                        let env = EvalEnv {
                                            syms: &self.syms,
                                            locals: &self.local_defs,
                                            lenient_locals: false,
                                            stmt: 0,
                                            here: offsets[*cur],
                                            section: *cur,
                                            max_depth: self.limits.max_expr_depth,
                                        };
                                        let ctx = EncodeCtx {
                                            env: &env,
                                            mode: Mode::Elf,
                                            syntax: self.syntax,
                                            target: self.target,
                                            bases: &self.bases,
                                            flags: 0,
                                            limits: &self.limits,
                                            final_pass: true,
                                        };
                                        match kind {
                                            Some(k) => put_field(&ctx, &mut enc, f, k, unit_bytes, *span),
                                            None => match f.value() {
                                                Some(v) => Ok(v),
                                                None => Err(crate::diag::Diagnostic::new(
                                                    Code::RELOCATION,
                                                    "this operand cannot hold a relocatable value",
                                                    Some(*span),
                                                )),
                                            },
                                        }
                                    };
                                    match value {
                                        Ok(v) => {
                                            let bytes = encode_int(v, unit_bytes);
                                            self.write(*cur, offsets[*cur], &bytes);
                                            for mut r in enc.relocs {
                                                r.offset += offsets[*cur] as u32;
                                                self.relocs[*cur].push(r);
                                            }
                                        }
                                        Err(d) => {
                                            self.diags.push(d);
                                            ok = false;
                                        }
                                    }
                                }
                                Err(d) => {
                                    self.diags.push(d);
                                    ok = false;
                                }
                            }
                            offsets[*cur] += unit_bytes as i128;
                        }
                    }
                }
                ok
            }
            Directive::Ascii { nul, items, .. } => {
                for s in items {
                    self.write(*cur, offsets[*cur], s);
                    offsets[*cur] += s.len() as i128;
                    if *nul {
                        self.write(*cur, offsets[*cur], &[0]);
                        offsets[*cur] += 1;
                    }
                }
                true
            }
            Directive::Space { count, fill, span } => {
                let n = match self.const_value(count, *cur, offsets[*cur]) {
                    Some(v) if v >= 0 => v,
                    _ => {
                        self.diags.error(
                            Code::BAD_DIRECTIVE_ARG,
                            Some(*span),
                            ".space requires a non-negative constant",
                        );
                        return false;
                    }
                };
                let fill_byte = match fill {
                    Some(f) => match self.const_value(f, *cur, offsets[*cur]) {
                        Some(v) => (v & 0xff) as u8,
                        None => 0,
                    },
                    None => 0,
                };
                if n > self.limits.max_output_bytes as i128 {
                    // Already reported during layout; do not materialise it.
                    return false;
                }
                if !self.sections[*cur].nobits && n > 0 {
                    let bytes = vec![fill_byte; n as usize];
                    self.write(*cur, offsets[*cur], &bytes);
                }
                offsets[*cur] += n;
                true
            }
            Directive::Org(_) => {
                // `.org` was already applied during layout: `offsets` is
                // recomputed identically here.
                let env = EvalEnv {
                    syms: &self.syms,
                    locals: &self.local_defs,
                    lenient_locals: false,
                    stmt: 0,
                    here: offsets[*cur],
                    section: *cur,
                    max_depth: self.limits.max_expr_depth,
                };
                if let Directive::Org(e) = dir {
                    if let Ok(v) = env.eval(e) {
                        let want = v.addend();
                        if want >= offsets[*cur] {
                            offsets[*cur] = want;
                        }
                    }
                }
                true
            }
            _ => true,
        }
    }

    fn const_value(&mut self, e: &Expr, section: usize, here: i128) -> Option<i128> {
        let res = {
            let env = EvalEnv {
                syms: &self.syms,
                locals: &self.local_defs,
                lenient_locals: false,
                stmt: 0,
                here,
                section,
                max_depth: self.limits.max_expr_depth,
            };
            env.eval(e)
        };
        match res {
            Ok(v) if v.is_abs() => Some(v.addend()),
            Ok(v) => {
                self.diags.error(
                    Code::RELOCATION,
                    Some(e.span),
                    format!("expected an absolute constant, found {}", v.describe()),
                );
                None
            }
            Err(err) => {
                self.diags
                    .push(crate::diag::Diagnostic::new(err.code, err.message, Some(err.span)));
                None
            }
        }
    }
}

fn padding(offset: i128, align: u64) -> i128 {
    let a = align.max(1) as i128;
    if offset % a == 0 {
        0
    } else {
        a - (offset % a)
    }
}

fn encode_int(value: i128, bytes: u8) -> Vec<u8> {
    let v = value as u128;
    let mut out = Vec::with_capacity(bytes as usize);
    for i in 0..bytes as usize {
        out.push(((v >> (8 * i)) & 0xff) as u8);
    }
    out
}

/// Keep `HashSet` imported for future extension without warning noise.
#[allow(dead_code)]
fn _unused(_: HashSet<u8>) {}
