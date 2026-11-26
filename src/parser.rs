//! Hand-written recursive-descent parser with a Pratt expression parser.
//!
//! The parser is line oriented: a *statement* is `label* (instruction | directive)?`.
//! Macro definitions are captured as raw source text (so the body is never
//! evaluated until expanded) and expanded by re-lexing the substituted body.
//! Expansion depth, total expanded size and expression nesting are all bounded.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use crate::ast::*;
use crate::diag::{Code, Diagnostics};
use crate::lexer::{lex, Punct, Tok, Token};
use crate::limits::Limits;
use crate::source::{SourceFile, Span};
use crate::target::{Arch, Target};

#[derive(Clone, Debug)]
pub struct MacroDef {
    pub name: String,
    pub params: Vec<String>,
    pub body: String,
    pub span: Span,
}

type MacroTable = Rc<RefCell<HashMap<String, MacroDef>>>;

fn new_macro_table() -> MacroTable {
    Rc::new(RefCell::new(HashMap::new()))
}

pub struct ParseConfig<'a> {
    pub target: &'a dyn Target,
    pub syntax: Syntax,
    pub limits: &'a Limits,
}

/// Parse one source file into a [`Program`].
pub fn parse_source(
    file: &SourceFile,
    file_id: u32,
    cfg: ParseConfig<'_>,
    diags: &mut Diagnostics,
) -> Program {
    let lex_cfg = cfg.target.lex_config(cfg.limits);
    let mut lex_diags = Diagnostics::new(cfg.limits.max_errors);
    let toks = lex(&file.text, file_id, lex_cfg, &mut lex_diags);

    let mut p = Parser {
        toks: &toks,
        pos: 0,
        src: &file.text,
        file: file_id,
        target: cfg.target,
        syntax: cfg.syntax,
        limits: cfg.limits,
        macros: new_macro_table(),
        rvc: cfg.target.arch() == Arch::Riscv64,
        depth: 0,
        expanded_bytes: Rc::new(Cell::new(0)),
        skipped: Vec::new(),
    };
    let program = p.parse_program(diags);

    // Lexical diagnostics that fall inside a macro body are dropped: the body is
    // re-lexed at expansion time, where errors are reported at the call site.
    for d in lex_diags.items() {
        if let Some(span) = d.span {
            if p.skipped.iter().any(|(s, e)| span.start >= *s && span.end <= *e) {
                continue;
            }
        }
        diags.push(d.clone());
    }
    program
}

struct Parser<'a, 't> {
    toks: &'a [Token<'a>],
    pos: usize,
    src: &'a str,
    file: u32,
    target: &'t dyn Target,
    syntax: Syntax,
    limits: &'t Limits,
    macros: MacroTable,
    rvc: bool,
    depth: u32,
    expanded_bytes: Rc<Cell<usize>>,
    skipped: Vec<(u32, u32)>,
}

impl<'a, 't> Parser<'a, 't> {
    // -----------------------------------------------------------------------
    // Token helpers
    // -----------------------------------------------------------------------

    fn peek(&self) -> &Tok<'a> {
        match self.toks.get(self.pos) {
            Some(t) => &t.tok,
            None => &EOF_TOKEN,
        }
    }

    fn peek_at(&self, n: usize) -> &Tok<'a> {
        match self.toks.get(self.pos + n) {
            Some(t) => &t.tok,
            None => &EOF_TOKEN,
        }
    }

    fn span(&self) -> Span {
        match self.toks.get(self.pos) {
            Some(t) => t.span,
            None => self
                .toks
                .last()
                .map(|t| t.span)
                .unwrap_or_else(|| Span::new(self.file, 0, 0)),
        }
    }

    fn prev_span(&self) -> Span {
        if self.pos == 0 {
            return self.span();
        }
        self.toks
            .get(self.pos - 1)
            .map(|t| t.span)
            .unwrap_or_else(|| self.span())
    }

    fn at_eof(&self) -> bool {
        matches!(self.peek(), Tok::Eof)
    }

    fn at_newline(&self) -> bool {
        matches!(self.peek(), Tok::Newline | Tok::Eof)
    }

    fn eat_newline(&mut self) -> bool {
        if matches!(self.peek(), Tok::Newline) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn eat_punct(&mut self, p: Punct) -> bool {
        if matches!(self.peek(), Tok::Punct(q) if *q == p) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn is_punct(&self, p: Punct) -> bool {
        matches!(self.peek(), Tok::Punct(q) if *q == p)
    }

    fn recover(&mut self) {
        while !self.at_newline() && !self.at_eof() {
            self.pos += 1;
        }
        self.eat_newline();
    }

    fn err_here(&self, diags: &mut Diagnostics, code: Code, msg: impl Into<String>) {
        diags.error(code, Some(self.span()), msg);
    }

    // -----------------------------------------------------------------------
    // Statement level
    // -----------------------------------------------------------------------

    fn parse_program(&mut self, diags: &mut Diagnostics) -> Program {
        let mut stmts: Vec<Stmt> = Vec::new();
        loop {
            while self.eat_newline() {}
            if self.at_eof() || diags.is_full() {
                break;
            }
            if stmts.len() >= self.limits.max_statements {
                self.err_here(
                    diags,
                    Code::INPUT_TOO_LARGE,
                    format!("statement limit of {} exceeded", self.limits.max_statements),
                );
                break;
            }
            let before = self.pos;
            let mut produced = self.parse_statement(diags);
            stmts.append(&mut produced);
            if self.pos == before {
                // Guarantee forward progress even if a handler returns without
                // consuming anything.
                self.pos += 1;
            }
        }
        Program { stmts }
    }

    fn parse_statement(&mut self, diags: &mut Diagnostics) -> Vec<Stmt> {
        let start_span = self.span();
        let mut labels: Vec<Label> = Vec::new();
        loop {
            match self.peek() {
                Tok::Ident(name) => {
                    if matches!(self.peek_at(1), Tok::Punct(Punct::Colon)) {
                        labels.push(Label {
                            name: LabelName::Sym((*name).to_string()),
                            span: self.span(),
                        });
                        self.pos += 2;
                        continue;
                    }
                }
                Tok::Num(n) if *n >= 0 && *n <= u32::MAX as i128 => {
                    if matches!(self.peek_at(1), Tok::Punct(Punct::Colon)) {
                        labels.push(Label {
                            name: LabelName::Numeric(*n as u32),
                            span: self.span(),
                        });
                        self.pos += 2;
                        continue;
                    }
                }
                _ => {}
            }
            break;
        }

        if self.at_newline() || self.at_eof() {
            let span = self.prev_span().merge(start_span);
            self.eat_newline();
            return vec![Stmt { labels, kind: StmtKind::Empty, span }];
        }

        let head = match self.peek() {
            Tok::Ident(s) => (*s).to_string(),
            other => {
                let desc = other.describe();
                self.err_here(
                    diags,
                    Code::UNEXPECTED_TOKEN,
                    format!("expected an instruction or directive, found {}", desc),
                );
                self.recover();
                return vec![];
            }
        };
        let head_span = self.span();

        // Macro definitions are captured textually and never reach the layout
        // engine.
        if head == ".macro" {
            self.parse_macro_def(diags);
            return vec![];
        }
        if head == ".rept" || head == ".irp" || head == ".irpc" {
            return self.parse_rept(&head, diags, labels);
        }
        if head == ".endm" || head == ".endr" {
            self.pos += 1;
            self.err_here(
                diags,
                Code::UNEXPECTED_TOKEN,
                format!("`{}` without a matching opening directive", head),
            );
            self.recover();
            return vec![];
        }

        if head.starts_with('.') {
            let dir = self.parse_directive(&head, diags);
            let span = head_span.merge(self.prev_span());
            if !self.at_newline() && !self.at_eof() {
                let desc = self.peek().describe();
                self.err_here(
                    diags,
                    Code::UNEXPECTED_TOKEN,
                    format!("unexpected {} after directive `{}`", desc, head),
                );
                self.recover();
            } else {
                self.eat_newline();
            }
            return vec![Stmt { labels, kind: StmtKind::Dir(dir), span }];
        }

        // Macro invocation?
        let macro_def = self.macros.borrow().get(&head).cloned();
        if let Some(def) = macro_def {
            return self.expand_macro(&def, labels, start_span, diags);
        }

        self.pos += 1;
        let before = diags.len();
        let operands = self.parse_operands(diags);
        let span = head_span.merge(self.prev_span());
        if !self.at_newline() && !self.at_eof() {
            // Only complain about trailing junk when the operands themselves
            // parsed cleanly; otherwise this would bury the real error under a
            // cascade of "unexpected token" noise.
            if diags.len() == before {
                let desc = self.peek().describe();
                self.err_here(
                    diags,
                    Code::UNEXPECTED_TOKEN,
                    format!("unexpected {} after instruction `{}`", desc, head),
                );
            }
            self.recover();
        } else {
            self.eat_newline();
        }
        vec![Stmt {
            labels,
            kind: StmtKind::Insn(ParsedInsn {
                mnemonic: head,
                operands,
                span,
                flags: if self.rvc { FLAG_RVC } else { 0 },
            }),
            span,
        }]
    }

    // -----------------------------------------------------------------------
    // Macros
    // -----------------------------------------------------------------------

    fn parse_macro_def(&mut self, diags: &mut Diagnostics) -> Option<()> {
        let def_span = self.span();
        self.pos += 1; // `.macro`
        let name = match self.peek() {
            Tok::Ident(s) => (*s).to_string(),
            _ => {
                self.err_here(diags, Code::BAD_DIRECTIVE_ARG, "expected a macro name");
                self.recover();
                return None;
            }
        };
        self.pos += 1;
        let mut params: Vec<String> = Vec::new();
        loop {
            match self.peek() {
                Tok::Ident(p) => {
                    params.push((*p).to_string());
                    self.pos += 1;
                }
                Tok::Punct(Punct::Comma) => {
                    self.pos += 1;
                }
                _ => break,
            }
        }
        if !self.at_newline() && !self.at_eof() {
            self.recover();
        }
        self.eat_newline();

        let body_start = self.span().start as usize;
        let (body_end, block_end) = self.find_block_end(body_start, ".endm", ".macro");
        if block_end >= self.src.len() && body_end >= self.src.len() {
            diags.error(
                Code::MACRO_UNTERMINATED,
                Some(def_span),
                format!("macro `{}` has no matching `.endm`", name),
            );
        }
        // Record the body so lexical noise inside it is not reported.
        self.skipped.push((def_span.start, block_end as u32));
        let body = self
            .src
            .get(body_start..body_end)
            .unwrap_or("")
            .to_string();

        // Skip the tokens that belong to the body.
        while self.pos < self.toks.len() && (self.toks[self.pos].span.start as usize) < block_end {
            self.pos += 1;
        }
        if self.eat_newline() {}

        let mut table = self.macros.borrow_mut();
        if table.contains_key(&name) {
            drop(table);
            diags.error(
                Code::MACRO_REDEFINED,
                Some(def_span),
                format!("macro `{}` is already defined", name),
            );
            return None;
        }
        table.insert(
            name.clone(),
            MacroDef { name, params, body, span: def_span },
        );
        Some(())
    }

    /// Find the end of a `.macro ... .endm` style block by scanning raw lines.
    /// Returns `(body_end, block_end)` as byte offsets.
    fn find_block_end(&self, from: usize, end_kw: &str, start_kw: &str) -> (usize, usize) {
        let bytes = self.src.as_bytes();
        let len = bytes.len();
        let mut pos = from.min(len);
        let mut depth = 0usize;
        while pos < len {
            let mut line_end = pos;
            while line_end < len && bytes[line_end] != b'\n' {
                line_end += 1;
            }
            let line = self.src.get(pos..line_end).unwrap_or("");
            let trimmed = line.trim_start();
            if starts_with_keyword(trimmed, end_kw) {
                if depth == 0 {
                    return (pos, line_end);
                }
                depth -= 1;
            } else if starts_with_keyword(trimmed, start_kw) {
                depth += 1;
            }
            pos = if line_end < len { line_end + 1 } else { len };
        }
        (len, len)
    }

    fn parse_rept(
        &mut self,
        head: &str,
        diags: &mut Diagnostics,
        labels: Vec<Label>,
    ) -> Vec<Stmt> {
        let head = head.to_string();
        let def_span = self.span();
        self.pos += 1;
        if head != ".rept" {
            self.skip_rest_of_line();
            self.eat_newline();
            let body_start = self.span().start as usize;
            let (body_end, block_end) = self.find_block_end(body_start, ".endr", head.as_str());
            self.skipped.push((def_span.start, block_end as u32));
            let _ = body_end;
            while self.pos < self.toks.len() && (self.toks[self.pos].span.start as usize) < block_end
            {
                self.pos += 1;
            }
            self.eat_newline();
            diags.error(
                Code::UNKNOWN_DIRECTIVE,
                Some(def_span),
                format!("`{}` is not supported; use `.rept` with an explicit count", head),
            );
            return vec![];
        }
        let count_expr = {
            let saved = self.pos;
            match self.parse_expr_bp(0, 0, diags) {
                Ok(e) => e,
                Err(_) => {
                    self.pos = saved;
                    Expr::int(0, def_span)
                }
            }
        };
        if !self.at_newline() && !self.at_eof() {
            self.recover();
        }
        self.eat_newline();
        let body_start = self.span().start as usize;
        let (body_end, block_end) = self.find_block_end(body_start, ".endr", ".rept");
        self.skipped.push((def_span.start, block_end as u32));
        let body = self.src.get(body_start..body_end).unwrap_or("").to_string();
        while self.pos < self.toks.len() && (self.toks[self.pos].span.start as usize) < block_end {
            self.pos += 1;
        }
        self.eat_newline();

        let repeat = match crate::expr::fold_const(&count_expr) {
            Some(v) if (0..=100_000).contains(&v) => v as usize,
            Some(v) => {
                diags.error(
                    Code::INPUT_TOO_LARGE,
                    Some(def_span),
                    format!("`.rept` count {} is outside the supported range 0..=100000", v),
                );
                return vec![];
            }
            None => {
                diags.error(
                    Code::BAD_DIRECTIVE_ARG,
                    Some(def_span),
                    "`.rept` requires a constant count",
                );
                return vec![];
            }
        };
        if self.depth + 1 > self.limits.max_macro_depth {
            diags.error(
                Code::MACRO_RECURSION,
                Some(def_span),
                "`.rept` nesting limit exceeded",
            );
            return vec![];
        }

        let total = self
            .expanded_bytes
            .get()
            .saturating_add(body.len().saturating_mul(repeat));
        if total > self.limits.max_expansion_bytes {
            diags.error(
                Code::INPUT_TOO_LARGE,
                Some(def_span),
                "macro expansion size limit exceeded",
            );
            return vec![];
        }
        self.expanded_bytes.set(total);

        let mut out = Vec::new();
        for i in 0..repeat {
            let mut sub_diags = Diagnostics::new(self.limits.max_errors);
            let cfg = self.target.lex_config(self.limits);
            let sub_toks = lex(&body, self.file, cfg, &mut sub_diags);
            let mut sub = Parser {
                toks: &sub_toks,
                pos: 0,
                src: &body,
                file: self.file,
                target: self.target,
                syntax: self.syntax,
                limits: self.limits,
                macros: self.macros.clone(),
                rvc: self.rvc,
                depth: self.depth + 1,
                expanded_bytes: self.expanded_bytes.clone(),
                skipped: Vec::new(),
            };
            let mut prog = sub.parse_program(&mut sub_diags);
            let skipped = std::mem::take(&mut sub.skipped);
            drop(sub);
            drop(sub_toks);
            for d in sub_diags.items() {
                if let Some(span) = d.span {
                    if skipped.iter().any(|(s, e)| span.start >= *s && span.end <= *e) {
                        continue;
                    }
                }
                let mut d = d.clone();
                d.span = Some(def_span);
                diags.push(d);
            }
            for s in &mut prog.stmts {
                remap_stmt(s, def_span);
            }
            if i == 0 && !labels.is_empty() {
                if let Some(first) = prog.stmts.first_mut() {
                    let mut l = labels.clone();
                    l.append(&mut first.labels);
                    first.labels = l;
                }
            }
            out.append(&mut prog.stmts);
            if diags.is_full() {
                break;
            }
        }
        out
    }

    fn parse_macro_args(&mut self, diags: &mut Diagnostics) -> Vec<String> {
        let _ = diags;
        let mut args = Vec::new();
        if self.at_newline() || self.at_eof() {
            return args;
        }
        let mut depth = 0i32;
        let mut start: Option<usize> = None;
        let mut end = self.span().start as usize;
        loop {
            match self.peek() {
                Tok::Eof | Tok::Newline => break,
                Tok::Punct(Punct::Comma) if depth == 0 => {
                    args.push(self.text_between(start.take(), end));
                    self.pos += 1;
                    continue;
                }
                Tok::Punct(p) => match p {
                    Punct::LParen | Punct::LBracket | Punct::LBrace => depth += 1,
                    Punct::RParen | Punct::RBracket | Punct::RBrace => depth -= 1,
                    _ => {}
                },
                _ => {}
            }
            if start.is_none() {
                start = Some(self.span().start as usize);
            }
            end = self.span().end as usize;
            self.pos += 1;
        }
        args.push(self.text_between(start, end));
        if args.len() == 1 && args[0].trim().is_empty() {
            args.clear();
        }
        args
    }

    fn text_between(&self, start: Option<usize>, end: usize) -> String {
        match start {
            Some(s) if s <= end => self.src.get(s..end).unwrap_or("").to_string(),
            _ => String::new(),
        }
    }

    fn expand_macro(
        &mut self,
        def: &MacroDef,
        labels: Vec<Label>,
        call_span: Span,
        diags: &mut Diagnostics,
    ) -> Vec<Stmt> {
        let args = self.parse_macro_args(diags);
        if !self.at_newline() && !self.at_eof() {
            self.recover();
        } else {
            self.eat_newline();
        }
        if self.depth + 1 > self.limits.max_macro_depth {
            diags.error(
                Code::MACRO_RECURSION,
                Some(call_span),
                format!(
                    "macro expansion depth limit of {} exceeded while expanding `{}`",
                    self.limits.max_macro_depth, def.name
                ),
            );
            return vec![];
        }
        if args.len() > def.params.len() {
            diags.error(
                Code::MACRO_ARGS,
                Some(call_span),
                format!(
                    "macro `{}` takes {} argument(s) but {} were given",
                    def.name,
                    def.params.len(),
                    args.len()
                ),
            );
            return vec![];
        }
        let mut args = args;
        args.resize(def.params.len(), String::new());
        let text = substitute(&def.body, &def.params, &args);
        let total = self.expanded_bytes.get().saturating_add(text.len());
        if total > self.limits.max_expansion_bytes {
            diags.error(
                Code::INPUT_TOO_LARGE,
                Some(call_span),
                format!(
                    "macro expansion exceeded the {} byte limit (recursive `{}`?)",
                    self.limits.max_expansion_bytes, def.name
                ),
            );
            return vec![];
        }
        self.expanded_bytes.set(total);

        let mut sub_diags = Diagnostics::new(self.limits.max_errors);
        let cfg = self.target.lex_config(self.limits);
        let sub_toks = lex(&text, self.file, cfg, &mut sub_diags);
        let mut sub = Parser {
            toks: &sub_toks,
            pos: 0,
            src: &text,
            file: self.file,
            target: self.target,
            syntax: self.syntax,
            limits: self.limits,
            macros: self.macros.clone(),
            rvc: self.rvc,
            depth: self.depth + 1,
            expanded_bytes: self.expanded_bytes.clone(),
            skipped: Vec::new(),
        };
        let mut prog = sub.parse_program(&mut sub_diags);
        let skipped = std::mem::take(&mut sub.skipped);
        drop(sub);
        drop(sub_toks);
        for d in sub_diags.items() {
            if let Some(span) = d.span {
                if skipped.iter().any(|(s, e)| span.start >= *s && span.end <= *e) {
                    continue;
                }
            }
            let mut d = d.clone();
            d.span = Some(call_span);
            d.notes.push(format!("in expansion of macro `{}`", def.name));
            diags.push(d);
        }
        for s in &mut prog.stmts {
            remap_stmt(s, call_span);
        }
        let mut out = prog.stmts;
        if !labels.is_empty() {
            if let Some(first) = out.first_mut() {
                let mut l = labels;
                l.append(&mut first.labels);
                first.labels = l;
            }
        }
        out
    }

    // -----------------------------------------------------------------------
    // Operands
    // -----------------------------------------------------------------------

    fn parse_operands(&mut self, diags: &mut Diagnostics) -> Vec<Operand> {
        let mut ops: Vec<Operand> = Vec::new();
        if self.at_newline() || self.at_eof() {
            return ops;
        }
        loop {
            if ops.len() >= 8 {
                self.err_here(diags, Code::TOO_MANY_OPERANDS, "too many operands (max 8)");
                break;
            }
            let is_modifier;
            match self.parse_operand(diags) {
                Ok(Some(o)) => {
                    is_modifier = matches!(o, Operand::Modifier(_));
                    ops.push(o);
                }
                Ok(None) => break,
                Err(()) => {
                    self.recover();
                    break;
                }
            }
            if is_modifier {
                // `lsl #3` binds to the following immediate without a comma.
                continue;
            }
            if self.eat_punct(Punct::Comma) {
                if self.at_newline() || self.at_eof() {
                    self.err_here(diags, Code::MISSING_OPERAND, "expected an operand after `,`");
                    break;
                }
                continue;
            }
            break;
        }
        // AT&T orders operands source-first; every backend encodes Intel order.
        if self.target.arch() == Arch::X86_64 && self.syntax == Syntax::Att {
            ops.reverse();
        }
        ops
    }

    fn parse_operand(&mut self, diags: &mut Diagnostics) -> Result<Option<Operand>, ()> {
        if self.at_newline() || self.at_eof() {
            return Ok(None);
        }
        if self.target.arch() == Arch::X86_64 {
            self.parse_x86_operand(diags)
        } else {
            self.parse_generic_operand(diags)
        }
    }

    /// AArch64 / RISC-V operands: `#imm`, `[base, #off]`, `{v0, v1}`,
    /// `reg`, `off(reg)`, or an expression.
    fn parse_generic_operand(&mut self, diags: &mut Diagnostics) -> Result<Option<Operand>, ()> {
        let span = self.span();
        if self.is_punct(Punct::Hash) {
            self.pos += 1;
        }
        if let Tok::Float(v) = *self.peek() {
            self.pos += 1;
            return Ok(Some(Operand::Float(v)));
        }
        if self.is_punct(Punct::LBracket) {
            return Ok(Some(self.parse_bracket_mem(diags)?));
        }
        if self.is_punct(Punct::LBrace) {
            self.pos += 1;
            let mut regs = Vec::new();
            loop {
                match self.peek() {
                    Tok::Ident(name) => {
                        if self.target.parse_reg(name).is_some() {
                            regs.push((*name).to_string());
                        } else {
                            diags.error(
                                Code::UNKNOWN_REGISTER,
                                Some(self.span()),
                                format!("unknown register `{}` in register list", name),
                            );
                        }
                        self.pos += 1;
                    }
                    Tok::Punct(Punct::Comma) => {
                        self.pos += 1;
                    }
                    Tok::Punct(Punct::RBrace) => {
                        self.pos += 1;
                        break;
                    }
                    _ => {
                        self.err_here(diags, Code::EXPECTED_OPERAND, "malformed register list");
                        return Err(());
                    }
                }
            }
            return Ok(Some(Operand::RegList(regs)));
        }
        if let Tok::Ident(name) = self.peek().clone() {
            if is_modifier_keyword(name) {
                self.pos += 1;
                return Ok(Some(Operand::Modifier(name.to_string())));
            }
            if self.target.parse_reg(name).is_some() {
                self.pos += 1;
                return Ok(Some(Operand::Reg(name.to_string())));
            }
        }
        // `:lo12:sym` / `:pg_hi21:sym` relocation operators.
        if self.is_punct(Punct::Colon) {
            let save = self.pos;
            let name = match self.toks.get(save + 1).map(|t| &t.tok) {
                Some(Tok::Ident(n)) => Some(n.to_string()),
                _ => None,
            };
            let closed = matches!(
                self.toks.get(save + 2).map(|t| &t.tok),
                Some(Tok::Punct(Punct::Colon))
            );
            if let (Some(name), true) = (name, closed) {
                let kind = match name.as_str() {
                    "lo12" => Some(ModKind::Lo12),
                    "pg_hi21" => Some(ModKind::PgHi21),
                    _ => None,
                };
                match kind {
                    Some(kind) => {
                        self.pos = save + 3;
                        let inner = self.parse_expr_bp(0, 0, diags)?;
                        return Ok(Some(Operand::Expr(Expr {
                            kind: ExprKind::Mod { kind, inner: Box::new(inner) },
                            span,
                            name: String::new(),
                        })));
                    }
                    None => {
                        diags.error(
                            Code::UNSUPPORTED,
                            Some(span),
                            format!("unknown relocation operator `:{}:`", name),
                        );
                        return Err(());
                    }
                }
            }
        }
        let e = self.parse_expr_bp(0, 0, diags)?;
        // RISC-V `offset(base)`.
        if self.target.arch() == Arch::Riscv64 && self.is_punct(Punct::LParen) {
            self.pos += 1;
            let base = match self.peek() {
                Tok::Ident(name) if self.target.parse_reg(name).is_some() => {
                    let r = (*name).to_string();
                    self.pos += 1;
                    r
                }
                _ => {
                    self.err_here(
                        diags,
                        Code::BAD_ADDRESSING,
                        "expected a base register inside `(...)`",
                    );
                    return Err(());
                }
            };
            if !self.eat_punct(Punct::RParen) {
                self.err_here(diags, Code::BAD_ADDRESSING, "expected `)`");
                return Err(());
            }
            let mut mem = Mem::empty(span);
            mem.base = Some(base);
            mem.disp = e;
            return Ok(Some(Operand::Mem(mem)));
        }
        Ok(Some(Operand::Expr(e)))
    }

    /// AArch64 `[base]`, `[base, #imm]`, `[base, reg]`, with optional writeback.
    fn parse_bracket_mem(&mut self, diags: &mut Diagnostics) -> Result<Operand, ()> {
        let span = self.span();
        self.pos += 1; // '['
        let mut mem = Mem::empty(span);
        let base = match self.peek() {
            Tok::Ident(name) if self.target.parse_reg(name).is_some() => {
                let r = (*name).to_string();
                self.pos += 1;
                r
            }
            _ => {
                self.err_here(
                    diags,
                    Code::BAD_ADDRESSING,
                    "expected a base register after `[`",
                );
                return Err(());
            }
        };
        mem.base = Some(base);
        if self.eat_punct(Punct::Comma) {
            if self.is_punct(Punct::Hash) {
                self.pos += 1;
            }
            match self.peek() {
                Tok::Ident(name) if self.target.parse_reg(name).is_some() => {
                    let r = (*name).to_string();
                    self.pos += 1;
                    mem.index = Some(r);
                    // Optional `lsl #n` / `sxtw` extenders are parsed so the
                    // diagnostic is precise rather than a syntax error.
                    if let Tok::Ident(modifier) = self.peek() {
                        let m = (*modifier).to_string();
                        if m == "lsl" || m == "lsr" || m == "asr" || m == "sxtw" || m == "uxtw" {
                            self.pos += 1;
                            if self.is_punct(Punct::Hash) {
                                self.pos += 1;
                            }
                            let _ = self.parse_expr_bp(0, 0, diags)?;
                            diags.error(
                                Code::UNSUPPORTED,
                                Some(span),
                                format!(
                                    "shifted register offsets (`{}`) are not supported in memory operands",
                                    m
                                ),
                            );
                            return Err(());
                        }
                    }
                }
                _ => {
                    let e = self.parse_expr_bp(0, 0, diags)?;
                    mem.disp = e;
                }
            }
        }
        if !self.eat_punct(Punct::RBracket) {
            self.err_here(diags, Code::BAD_ADDRESSING, "expected `]`");
            return Err(());
        }
        if self.eat_punct(Punct::Bang) {
            mem.writeback = Writeback::Pre;
        }
        Ok(Operand::Mem(mem))
    }

    fn parse_x86_operand(&mut self, diags: &mut Diagnostics) -> Result<Option<Operand>, ()> {
        let span = self.span();
        if self.syntax == Syntax::Att {
            if self.is_punct(Punct::Percent) {
                self.pos += 1;
                return match self.peek() {
                    Tok::Ident(name) => {
                        let r = (*name).to_string();
                        self.pos += 1;
                        Ok(Some(Operand::Reg(r)))
                    }
                    _ => {
                        self.err_here(diags, Code::UNKNOWN_REGISTER, "expected a register after `%`");
                        Err(())
                    }
                };
            }
            if self.is_punct(Punct::Dollar) {
                self.pos += 1;
                let e = self.parse_expr_bp(0, 0, diags)?;
                return Ok(Some(Operand::Expr(e)));
            }
            if self.is_punct(Punct::Star) {
                self.pos += 1;
                return self.parse_x86_operand(diags);
            }
            if self.is_punct(Punct::LParen) {
                let mem = self.parse_att_mem(Expr::int(0, span), diags)?;
                return Ok(Some(mem));
            }
            let e = self.parse_expr_bp(0, 0, diags)?;
            if self.is_punct(Punct::LParen) {
                let mem = self.parse_att_mem(e, diags)?;
                return Ok(Some(mem));
            }
            return Ok(Some(Operand::Expr(e)));
        }

        // Intel syntax.
        if self.is_punct(Punct::LBracket) {
            let mem = self.parse_intel_mem(None, diags)?;
            return Ok(Some(mem));
        }
        if let Tok::Ident(name) = self.peek().clone() {
            if let Some(size) = size_keyword(name) {
                // `qword ptr [rax]`, `byte [rbx]`
                self.pos += 1;
                if let Tok::Ident(kw) = self.peek() {
                    if *kw == "ptr" {
                        self.pos += 1;
                    }
                }
                if !self.is_punct(Punct::LBracket) {
                    self.err_here(
                        diags,
                        Code::BAD_ADDRESSING,
                        format!("expected `[` after size specifier `{}`", name),
                    );
                    return Err(());
                }
                let mem = self.parse_intel_mem(Some(size), diags)?;
                return Ok(Some(mem));
            }
            if self.target.parse_reg(name).is_some() {
                let r = name.to_string();
                self.pos += 1;
                return Ok(Some(Operand::Reg(r)));
            }
        }
        let e = self.parse_expr_bp(0, 0, diags)?;
        Ok(Some(Operand::Expr(e)))
    }

    fn parse_att_mem(&mut self, disp: Expr, diags: &mut Diagnostics) -> Result<Operand, ()> {
        let span = disp.span;
        self.pos += 1; // '('
        let mut mem = Mem::empty(span);
        mem.disp = disp;
        if !self.is_punct(Punct::RParen) {
            if !self.is_punct(Punct::Comma) {
                if self.is_punct(Punct::Percent) {
                    self.pos += 1;
                }
                match self.peek() {
                    Tok::Ident(name) => {
                        let r = (*name).to_string();
                        self.pos += 1;
                        if r == "rip" || r == "eip" {
                            mem.rip = true;
                        } else {
                            mem.base = Some(r);
                        }
                    }
                    _ => {
                        self.err_here(diags, Code::BAD_ADDRESSING, "expected a base register");
                        return Err(());
                    }
                }
            }
            if self.eat_punct(Punct::Comma) {
                if !self.is_punct(Punct::Comma) && !self.is_punct(Punct::RParen) {
                    if self.is_punct(Punct::Percent) {
                        self.pos += 1;
                    }
                    match self.peek() {
                        Tok::Ident(name) => {
                            mem.index = Some((*name).to_string());
                            self.pos += 1;
                        }
                        _ => {
                            self.err_here(diags, Code::BAD_ADDRESSING, "expected an index register");
                            return Err(());
                        }
                    }
                }
                if self.eat_punct(Punct::Comma) {
                    let scale = match self.peek() {
                        Tok::Num(n) => *n,
                        Tok::Ident(name) => match name.parse::<i128>() {
                            Ok(v) => v,
                            Err(_) => {
                                self.err_here(
                                    diags,
                                    Code::BAD_ADDRESSING,
                                    "expected a scale factor",
                                );
                                return Err(());
                            }
                        },
                        _ => {
                            self.err_here(diags, Code::BAD_ADDRESSING, "expected a scale factor");
                            return Err(());
                        }
                    };
                    self.pos += 1;
                    if !matches!(scale, 1 | 2 | 4 | 8) {
                        self.err_here(
                            diags,
                            Code::BAD_ADDRESSING,
                            format!("scale must be 1, 2, 4 or 8, found {}", scale),
                        );
                        return Err(());
                    }
                    mem.scale = scale as u8;
                }
            }
        }
        if !self.eat_punct(Punct::RParen) {
            self.err_here(diags, Code::BAD_ADDRESSING, "expected `)`");
            return Err(());
        }
        Ok(Operand::Mem(mem))
    }

    fn parse_intel_mem(
        &mut self,
        size_hint: Option<u8>,
        diags: &mut Diagnostics,
    ) -> Result<Operand, ()> {
        let span = self.span();
        self.pos += 1; // '['
        let mut mem = Mem::empty(span);
        mem.size_hint = size_hint;
        let mut disp: Option<Expr> = None;
        let mut negate = false;
        let mut first = true;
        loop {
            if self.is_punct(Punct::RBracket) {
                break;
            }
            if self.at_eof() || self.at_newline() {
                self.err_here(diags, Code::BAD_ADDRESSING, "unterminated memory operand");
                return Err(());
            }
            if !first {
                if self.eat_punct(Punct::Plus) {
                    negate = false;
                } else if self.eat_punct(Punct::Minus) {
                    negate = true;
                } else {
                    self.err_here(
                        diags,
                        Code::BAD_ADDRESSING,
                        "expected `+` or `-` between memory operand terms",
                    );
                    return Err(());
                }
            }
            first = false;
            if let Tok::Ident(name) = self.peek() {
                if let Some(r) = self.target.parse_reg(name) {
                    let text = (*name).to_string();
                    self.pos += 1;
                    if r.class == crate::target::RegClass::Special {
                        if text == "rip" {
                            mem.rip = true;
                            continue;
                        }
                        self.err_here(
                            diags,
                            Code::UNKNOWN_REGISTER,
                            format!("`{}` cannot be used in a memory operand", text),
                        );
                        return Err(());
                    }
                    if self.eat_punct(Punct::Star) {
                        let scale = match self.peek() {
                            Tok::Num(n) => *n,
                            _ => {
                                self.err_here(
                                    diags,
                                    Code::BAD_ADDRESSING,
                                    "expected a scale factor after `*`",
                                );
                                return Err(());
                            }
                        };
                        self.pos += 1;
                        if !matches!(scale, 1 | 2 | 4 | 8) {
                            self.err_here(
                                diags,
                                Code::BAD_ADDRESSING,
                                format!("scale must be 1, 2, 4 or 8, found {}", scale),
                            );
                            return Err(());
                        }
                        if mem.index.is_some() {
                            self.err_here(
                                diags,
                                Code::BAD_ADDRESSING,
                                "memory operand has more than one index register",
                            );
                            return Err(());
                        }
                        mem.index = Some(text);
                        mem.scale = scale as u8;
                    } else if mem.base.is_none() && !mem.rip {
                        mem.base = Some(text);
                    } else if mem.index.is_none() {
                        mem.index = Some(text);
                        mem.scale = 1;
                    } else {
                        self.err_here(
                            diags,
                            Code::BAD_ADDRESSING,
                            "memory operand has too many registers",
                        );
                        return Err(());
                    }
                    continue;
                }
            }
            let e = self.parse_expr_bp(0, 0, diags)?;
            let e = if negate {
                Expr::unary(UnOp::Neg, Box::new(e), span)
            } else {
                e
            };
            negate = false;
            disp = Some(match disp {
                None => e,
                Some(prev) => Expr::binary(BinOp::Add, Box::new(prev), Box::new(e), span),
            });
        }
        if !self.eat_punct(Punct::RBracket) {
            self.err_here(diags, Code::BAD_ADDRESSING, "expected `]`");
            return Err(());
        }
        if let Some(d) = disp {
            mem.disp = d;
        }
        Ok(Operand::Mem(mem))
    }

    // -----------------------------------------------------------------------
    // Expressions (Pratt)
    // -----------------------------------------------------------------------

    fn parse_expr_bp(
        &mut self,
        min_bp: u8,
        depth: u32,
        diags: &mut Diagnostics,
    ) -> Result<Expr, ()> {
        if depth > self.limits.max_expr_depth {
            self.err_here(
                diags,
                Code::EXPR_TOO_DEEP,
                format!(
                    "expression nesting exceeds the limit of {}",
                    self.limits.max_expr_depth
                ),
            );
            return Err(());
        }
        let mut lhs = self.parse_unary(depth, diags)?;
        // A left-associative chain of N operators nests N deep, so bound the
        // chain itself. Without this `1+1+1+...` builds a tree deep enough to
        // overflow the stack when it is later walked or dropped.
        let mut chain: u32 = 0;
        loop {
            let (op, bp) = match self.peek() {
                Tok::Punct(Punct::Pipe) => (BinOp::Or, 1u8),
                Tok::Punct(Punct::Caret) => (BinOp::Xor, 2),
                Tok::Punct(Punct::Amp) => (BinOp::And, 3),
                Tok::Punct(Punct::Shl) => (BinOp::Shl, 4),
                Tok::Punct(Punct::Shr) => (BinOp::Shr, 4),
                Tok::Punct(Punct::Plus) => (BinOp::Add, 5),
                Tok::Punct(Punct::Minus) => (BinOp::Sub, 5),
                Tok::Punct(Punct::Star) => (BinOp::Mul, 6),
                Tok::Punct(Punct::Slash) => (BinOp::Div, 6),
                Tok::Punct(Punct::Percent) => (BinOp::Mod, 6),
                Tok::Punct(Punct::Eq) => (BinOp::Eq, 0),
                Tok::Punct(Punct::Ne) => (BinOp::Ne, 0),
                Tok::Punct(Punct::Lt) => (BinOp::Lt, 0),
                Tok::Punct(Punct::Le) => (BinOp::Le, 0),
                Tok::Punct(Punct::Gt) => (BinOp::Gt, 0),
                Tok::Punct(Punct::Ge) => (BinOp::Ge, 0),
                _ => break,
            };
            if bp < min_bp {
                break;
            }
            chain += 1;
            if depth.saturating_add(chain) > self.limits.max_expr_depth {
                self.err_here(
                    diags,
                    Code::EXPR_TOO_DEEP,
                    format!(
                        "expression nesting exceeds the limit of {}",
                        self.limits.max_expr_depth
                    ),
                );
                return Err(());
            }
            let op_span = self.span();
            self.pos += 1;
            let rhs = self.parse_expr_bp(bp + 1, depth + 1, diags)?;
            let span = lhs.span.merge(rhs.span).merge(op_span);
            lhs = Expr::binary(op, Box::new(lhs), Box::new(rhs), span);
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self, depth: u32, diags: &mut Diagnostics) -> Result<Expr, ()> {
        let span = self.span();
        let op = match self.peek() {
            Tok::Punct(Punct::Minus) => Some(UnOp::Neg),
            Tok::Punct(Punct::Plus) => None,
            Tok::Punct(Punct::Tilde) => Some(UnOp::Not),
            Tok::Punct(Punct::Bang) => Some(UnOp::LogNot),
            _ => return self.parse_primary(depth, diags),
        };
        let is_plus = matches!(self.peek(), Tok::Punct(Punct::Plus));
        self.pos += 1;
        let inner = self.parse_unary(depth + 1, diags)?;
        if is_plus {
            return Ok(inner);
        }
        Ok(Expr::unary(op.unwrap(), Box::new(inner), span.merge(self.prev_span())))
    }

    fn parse_primary(&mut self, depth: u32, diags: &mut Diagnostics) -> Result<Expr, ()> {
        let span = self.span();
        match self.peek().clone() {
            Tok::Num(v) => {
                self.pos += 1;
                Ok(Expr::int(v, span))
            }
            Tok::BadNum(_) => {
                self.pos += 1;
                Err(())
            }
            Tok::Float(_) => {
                diags.error(
                    Code::OPERAND_TYPE,
                    Some(span),
                    "a floating-point literal is not valid in an integer expression",
                );
                self.pos += 1;
                Err(())
            }
            Tok::LocalRef { num, forward } => {
                self.pos += 1;
                Ok(Expr {
                    kind: ExprKind::Local { num, forward },
                    span,
                    name: String::new(),
                })
            }
            Tok::Ident(name) => {
                self.pos += 1;
                Ok(Expr::sym(name, span))
            }
            Tok::Punct(Punct::Dollar) | Tok::Punct(Punct::Dot) => {
                self.pos += 1;
                Ok(Expr { kind: ExprKind::Here, span, name: String::new() })
            }
            Tok::Punct(Punct::LParen) => {
                self.pos += 1;
                let inner = self.parse_expr_bp(0, depth + 1, diags)?;
                if !self.eat_punct(Punct::RParen) {
                    self.err_here(diags, Code::EXPECTED_OPERAND, "expected `)`");
                    return Err(());
                }
                Ok(inner)
            }
            Tok::Str(_) => {
                self.err_here(
                    diags,
                    Code::EXPECTED_OPERAND,
                    "a string literal cannot be used in an expression",
                );
                Err(())
            }
            other => {
                let desc = other.describe();
                self.err_here(
                    diags,
                    Code::EXPECTED_OPERAND,
                    format!("expected an expression, found {}", desc),
                );
                Err(())
            }
        }
    }

    // -----------------------------------------------------------------------
    // Directives
    // -----------------------------------------------------------------------

    fn parse_directive(&mut self, name: &str, diags: &mut Diagnostics) -> Directive {
        let span = self.span();
        self.pos += 1;
        match name {
            ".text" => Directive::Section {
                name: ".text".into(),
                flags: Some("ax".into()),
                ty: None,
                span,
            },
            ".data" => Directive::Section {
                name: ".data".into(),
                flags: Some("aw".into()),
                ty: None,
                span,
            },
            ".bss" => Directive::Section {
                name: ".bss".into(),
                flags: Some("aw".into()),
                ty: Some("nobits".into()),
                span,
            },
            ".section" | ".pushsection" => self.parse_section_dir(span, diags),
            ".globl" | ".global" => self.parse_globl_dir(diags),
            ".equ" | ".set" | ".equiv" => self.parse_equ_dir(span, diags),
            ".align" | ".p2align" | ".balign" | ".p2alignw" | ".p2alignl" => {
                let kind = match name {
                    ".p2align" => AlignKind::Pow2,
                    ".balign" => AlignKind::Bytes,
                    _ => AlignKind::Default,
                };
                self.parse_align_dir(kind, span, diags)
            }
            ".byte" => self.parse_data_dir(DataUnit::Byte, span, diags),
            ".short" | ".hword" | ".2byte" => self.parse_data_dir(DataUnit::Short, span, diags),
            ".word" | ".4byte" => self.parse_data_dir(DataUnit::Word, span, diags),
            ".long" | ".int" => self.parse_data_dir(DataUnit::Long, span, diags),
            ".quad" | ".dword" | ".8byte" => self.parse_data_dir(DataUnit::Quad, span, diags),
            ".ascii" | ".asciz" | ".string" => {
                self.parse_ascii_dir(name != ".ascii", span, diags)
            }
            ".space" | ".skip" | ".zero" => self.parse_space_dir(span, diags),
            ".org" => {
                let e = self.parse_expr_or_zero(diags);
                Directive::Org(e)
            }
            ".intel_syntax" => {
                self.syntax = Syntax::Intel;
                self.skip_rest_of_line();
                Directive::Syntax(Syntax::Intel)
            }
            ".att_syntax" => {
                self.syntax = Syntax::Att;
                self.skip_rest_of_line();
                Directive::Syntax(Syntax::Att)
            }
            ".option" => {
                let text = self.capture_rest_of_line();
                if text.trim() == "rvc" {
                    self.rvc = true;
                } else if text.trim() == "norvc" {
                    self.rvc = false;
                }
                Directive::Option(text)
            }
            ".arch" | ".cpu" | ".machine" | ".arch_extension" => {
                Directive::Arch(self.capture_rest_of_line())
            }
            ".type" => {
                let name = match self.peek() {
                    Tok::Ident(s) => {
                        let n = (*s).to_string();
                        self.pos += 1;
                        n
                    }
                    _ => {
                        self.err_here(diags, Code::BAD_DIRECTIVE_ARG, "expected a symbol name");
                        String::new()
                    }
                };
                if self.eat_punct(Punct::Comma) {
                    let ty = self.capture_type_text();
                    Directive::Type { name, ty }
                } else {
                    Directive::Type { name, ty: String::new() }
                }
            }
            ".size" => {
                let name = match self.peek() {
                    Tok::Ident(s) => {
                        let n = (*s).to_string();
                        self.pos += 1;
                        n
                    }
                    _ => String::new(),
                };
                if self.eat_punct(Punct::Comma) {
                    let e = self.parse_expr_or_zero(diags);
                    Directive::Size { name, size: e }
                } else {
                    Directive::Ignored
                }
            }
            ".file" | ".ident" | ".loc" | ".weak" | ".hidden" | ".protected" | ".local"
            | ".internal" | ".end" | ".code64" | ".subsection" | ".previous" | ".func"
            | ".endfunc" | ".cfi_startproc" | ".cfi_endproc" | ".addrsig" | ".note"
            | ".gnu_attribute" | ".attribute" => {
                self.skip_rest_of_line();
                Directive::Ignored
            }
            _ => {
                if name.starts_with(".cfi_") || name.starts_with(".variant_cc") {
                    self.skip_rest_of_line();
                    return Directive::Ignored;
                }
                self.skip_rest_of_line();
                diags.error(
                    Code::UNKNOWN_DIRECTIVE,
                    Some(span),
                    format!("unknown directive `{}`", name),
                );
                Directive::Ignored
            }
        }
    }

    fn skip_rest_of_line(&mut self) {
        while !self.at_newline() && !self.at_eof() {
            self.pos += 1;
        }
    }

    fn capture_rest_of_line(&mut self) -> String {
        let start = self.span().start as usize;
        let mut end = start;
        while !self.at_newline() && !self.at_eof() {
            end = self.span().end as usize;
            self.pos += 1;
        }
        self.src.get(start..end).unwrap_or("").to_string()
    }

    fn capture_type_text(&mut self) -> String {
        let mut out = String::new();
        loop {
            match self.peek() {
                Tok::Punct(Punct::At) => {
                    out.push('@');
                    self.pos += 1;
                }
                Tok::Punct(Punct::Percent) => {
                    out.push('%');
                    self.pos += 1;
                }
                Tok::Ident(s) => {
                    out.push_str(s);
                    self.pos += 1;
                }
                _ => break,
            }
        }
        out
    }

    fn parse_section_dir(&mut self, span: Span, diags: &mut Diagnostics) -> Directive {
        let name = match self.peek().clone() {
            Tok::Ident(s) => {
                self.pos += 1;
                s.to_string()
            }
            Tok::Str(s) => {
                self.pos += 1;
                s
            }
            _ => {
                self.err_here(
                    diags,
                    Code::BAD_DIRECTIVE_ARG,
                    "expected a section name",
                );
                String::new()
            }
        };
        let mut flags = None;
        let mut ty = None;
        while self.eat_punct(Punct::Comma) {
            match self.peek().clone() {
                Tok::Str(s) => {
                    self.pos += 1;
                    flags = Some(s);
                }
                Tok::Punct(Punct::At) => {
                    self.pos += 1;
                    let t = self.capture_type_text();
                    ty = Some(t);
                }
                Tok::Punct(Punct::Percent) => {
                    self.pos += 1;
                    let t = self.capture_type_text();
                    ty = Some(t);
                }
                Tok::Ident(s) => {
                    self.pos += 1;
                    ty = Some(s.to_string());
                }
                _ => break,
            }
        }
        Directive::Section { name, flags, ty, span }
    }

    fn parse_globl_dir(&mut self, diags: &mut Diagnostics) -> Directive {
        let mut names = Vec::new();
        loop {
            match self.peek() {
                Tok::Ident(s) => {
                    names.push(((*s).to_string(), self.span()));
                    self.pos += 1;
                }
                Tok::Punct(Punct::Comma) => {
                    self.pos += 1;
                }
                _ => break,
            }
        }
        if names.is_empty() {
            self.err_here(diags, Code::BAD_DIRECTIVE_ARG, "`.globl` needs a symbol name");
        }
        Directive::Globl(names)
    }

    fn parse_equ_dir(&mut self, span: Span, diags: &mut Diagnostics) -> Directive {
        let (name, name_span) = match self.peek().clone() {
            Tok::Ident(s) => {
                let sp = self.span();
                self.pos += 1;
                (s.to_string(), sp)
            }
            _ => {
                self.err_here(diags, Code::BAD_DIRECTIVE_ARG, "`.equ` needs a symbol name");
                (String::new(), span)
            }
        };
        if !self.eat_punct(Punct::Comma) {
            self.err_here(
                diags,
                Code::BAD_DIRECTIVE_ARG,
                "`.equ` expects `name, expression`",
            );
            return Directive::Ignored;
        }
        let value = self.parse_expr_or_zero(diags);
        Directive::Equ { name, name_span, value }
    }

    fn parse_align_dir(
        &mut self,
        kind: AlignKind,
        span: Span,
        diags: &mut Diagnostics,
    ) -> Directive {
        let value = self.parse_expr_or_zero(diags);
        let mut fill = None;
        let mut max_skip = None;
        if self.eat_punct(Punct::Comma) {
            if !self.is_punct(Punct::Comma) && !self.at_newline() {
                fill = Some(self.parse_expr_or_zero(diags));
            }
            if self.eat_punct(Punct::Comma) && !self.at_newline() {
                max_skip = Some(self.parse_expr_or_zero(diags));
            }
        }
        let _ = span;
        Directive::Align { kind, value, fill, max_skip, span }
    }
    fn parse_data_dir(
        &mut self,
        unit: DataUnit,
        span: Span,
        diags: &mut Diagnostics,
    ) -> Directive {
        let mut items = Vec::new();
        loop {
            match self.peek().clone() {
                Tok::Str(s) => {
                    self.pos += 1;
                    items.push(DataItem::Bytes(s.into_bytes()));
                }
                _ => {
                    let e = match self.parse_expr_bp(0, 0, diags) {
                        Ok(e) => e,
                        Err(()) => break,
                    };
                    items.push(DataItem::Expr(e));
                }
            }
            if !self.eat_punct(Punct::Comma) {
                break;
            }
            if self.at_newline() || self.at_eof() {
                break;
            }
        }
        if items.is_empty() {
            self.err_here(
                diags,
                Code::BAD_DIRECTIVE_ARG,
                "data directive needs at least one value",
            );
        }
        Directive::Data { unit, items, span }
    }

    fn parse_ascii_dir(&mut self, nul: bool, span: Span, diags: &mut Diagnostics) -> Directive {
        let mut items: Vec<Vec<u8>> = Vec::new();
        loop {
            match self.peek().clone() {
                Tok::Str(s) => {
                    self.pos += 1;
                    items.push(s.into_bytes());
                }
                _ => {
                    self.err_here(
                        diags,
                        Code::BAD_DIRECTIVE_ARG,
                        "string directive expects a string literal",
                    );
                    self.recover();
                    break;
                }
            }
            if !self.eat_punct(Punct::Comma) {
                break;
            }
        }
        Directive::Ascii { nul, items, span }
    }

    fn parse_space_dir(&mut self, span: Span, diags: &mut Diagnostics) -> Directive {
        let count = self.parse_expr_or_zero(diags);
        let mut fill = None;
        if self.eat_punct(Punct::Comma) && !self.at_newline() {
            fill = Some(self.parse_expr_or_zero(diags));
        }
        Directive::Space { count, fill, span }
    }

    fn parse_expr_or_zero(&mut self, diags: &mut Diagnostics) -> Expr {
        let span = self.span();
        match self.parse_expr_bp(0, 0, diags) {
            Ok(e) => e,
            Err(()) => {
                self.recover();
                Expr::int(0, span)
            }
        }
    }
}

const EOF_TOKEN: Tok<'static> = Tok::Eof;

/// `rest` starts with `kw` and the following character cannot extend an
/// identifier, so `.endm` does not match `.endmx`.
fn starts_with_keyword(rest: &str, kw: &str) -> bool {
    let Some(tail) = rest.strip_prefix(kw) else {
        return false;
    };
    match tail.as_bytes().first() {
        None => true,
        Some(c) => !(c.is_ascii_alphanumeric() || *c == b'_' || *c == b'.'),
    }
}

/// AArch64 shift / extend keywords that follow a register operand.
fn is_modifier_keyword(name: &str) -> bool {
    matches!(
        name,
        "lsl" | "lsr" | "asr" | "ror" | "sxtw" | "sxtb" | "sxth" | "uxtw" | "uxtb" | "uxth"
    )
}

fn size_keyword(name: &str) -> Option<u8> {
    match name {
        "byte" => Some(1),
        "word" => Some(2),
        "dword" => Some(4),
        "qword" => Some(8),
        "tword" | "xmmword" | "oword" => Some(16),
        "yword" => Some(32),
        "zword" => Some(64),
        _ => None,
    }
}

/// Substitute `\param` occurrences in a macro body.
fn substitute(body: &str, params: &[String], args: &[String]) -> String {
    let mut order: Vec<usize> = (0..params.len()).collect();
    // Longest names first so `\arg` does not shadow `\argument`.
    order.sort_by_key(|i| std::cmp::Reverse(params[*i].len()));
    let bytes = body.as_bytes();
    let mut out = String::with_capacity(body.len() + 16);
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            let rest = &body[i + 1..];
            let mut matched = None;
            for &idx in &order {
                let p = params[idx].as_str();
                if !p.is_empty() && rest.starts_with(p) {
                    let after = rest.as_bytes().get(p.len()).copied();
                    let boundary = match after {
                        None => true,
                        Some(c) => !(c.is_ascii_alphanumeric() || c == b'_'),
                    };
                    if boundary {
                        matched = Some((idx, p.len()));
                        break;
                    }
                }
            }
            if let Some((idx, plen)) = matched {
                if let Some(arg) = args.get(idx) {
                    out.push_str(arg);
                }
                i += 1 + plen;
                continue;
            }
            out.push('\\');
            i += 1;
            continue;
        }
        let ch_len = match body[i..].chars().next() {
            Some(c) => c.len_utf8(),
            None => 1,
        };
        let end = (i + ch_len).min(body.len());
        if let Some(s) = body.get(i..end) {
            out.push_str(s);
        }
        i = end;
    }
    out
}

// ---------------------------------------------------------------------------
// Span remapping for macro expansions
// ---------------------------------------------------------------------------

fn remap_expr(e: &mut Expr, span: Span) {
    e.span = span;
    match &mut e.kind {
        ExprKind::Unary(_, a) => remap_expr(a, span),
        ExprKind::Mod { inner, .. } => remap_expr(inner, span),
        ExprKind::Binary(_, a, b) => {
            remap_expr(a, span);
            remap_expr(b, span);
        }
        _ => {}
    }
}

fn remap_operand(o: &mut Operand, span: Span) {
    match o {
        Operand::Expr(e) => remap_expr(e, span),
        Operand::Mem(m) => remap_expr(&mut m.disp, span),
        _ => {}
    }
}

fn remap_directive(d: &mut Directive, span: Span) {
    match d {
        Directive::Equ { value, name_span, .. } => {
            remap_expr(value, span);
            *name_span = span;
        }
        Directive::Align { value, fill, max_skip, span: s, .. } => {
            remap_expr(value, span);
            if let Some(f) = fill {
                remap_expr(f, span);
            }
            if let Some(m) = max_skip {
                remap_expr(m, span);
            }
            *s = span;
        }
        Directive::Data { items, span: s, .. } => {
            for it in items {
                if let DataItem::Expr(e) = it {
                    remap_expr(e, span);
                }
            }
            *s = span;
        }
        Directive::Ascii { span: s, .. } => *s = span,
        Directive::Space { count, fill, span: s } => {
            remap_expr(count, span);
            if let Some(f) = fill {
                remap_expr(f, span);
            }
            *s = span;
        }
        Directive::Org(e) => remap_expr(e, span),
        Directive::Section { span: s, .. } => *s = span,
        Directive::Size { size, .. } => remap_expr(size, span),
        _ => {}
    }
}

fn remap_stmt(s: &mut Stmt, span: Span) {
    s.span = span;
    for l in &mut s.labels {
        l.span = span;
    }
    match &mut s.kind {
        StmtKind::Insn(i) => {
            i.span = span;
            for o in &mut i.operands {
                remap_operand(o, span);
            }
        }
        StmtKind::Dir(d) => remap_directive(d, span),
        StmtKind::Empty => {}
    }
}
