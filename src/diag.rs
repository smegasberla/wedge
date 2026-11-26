//! Structured diagnostics with stable error codes and source-span rendering.
//!
//! Every diagnostic carries a stable `E<n>` code. The rendered form is
//!
//! ```text
//! file.s:12:5: error[E2008]: immediate 256 out of range for 8-bit field
//!    |
//! 12 |     mov al, 0x100
//!    |             ^^^^^
//! ```
//!
//! which is what the negative-test harness matches on (`line`, `column`, `code`).

use crate::source::{SourceMap, Span};

/// A stable diagnostic code. The inner string is the code, e.g. `"E2008"`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Code(pub &'static str);

impl Code {
    pub const UNEXPECTED_CHAR: Code = Code("E1001");
    pub const UNTERMINATED_STRING: Code = Code("E1002");
    pub const BAD_NUMBER: Code = Code("E1003");
    pub const BAD_UTF8: Code = Code("E1004");
    pub const BAD_ESCAPE: Code = Code("E1005");
    pub const LINE_TOO_LONG: Code = Code("E1006");

    pub const UNKNOWN_MNEMONIC: Code = Code("E2001");
    pub const EXPECTED_OPERAND: Code = Code("E2002");
    pub const UNEXPECTED_TOKEN: Code = Code("E2003");
    pub const TOO_MANY_OPERANDS: Code = Code("E2004");
    pub const UNKNOWN_REGISTER: Code = Code("E2005");
    pub const REGISTER_SIZE: Code = Code("E2006");
    pub const BAD_ADDRESSING: Code = Code("E2007");
    pub const IMM_RANGE: Code = Code("E2008");
    pub const BAD_SHIFT: Code = Code("E2009");
    pub const BAD_CONDITION: Code = Code("E2010");
    pub const MISSING_OPERAND: Code = Code("E2011");
    pub const OPERAND_TYPE: Code = Code("E2012");
    pub const UNSUPPORTED: Code = Code("E2013");
    pub const ALIGNMENT: Code = Code("E2014");

    pub const DUPLICATE_SYMBOL: Code = Code("E3001");
    pub const UNDEFINED_SYMBOL: Code = Code("E3002");
    pub const CIRCULAR_EQU: Code = Code("E3003");
    pub const BAD_EXPRESSION: Code = Code("E3004");
    pub const SYMBOL_REDEFINED: Code = Code("E3005");
    pub const RELOCATION: Code = Code("E3006");
    pub const DIVISION_BY_ZERO: Code = Code("E3007");
    pub const LOCAL_LABEL: Code = Code("E3008");

    pub const UNKNOWN_DIRECTIVE: Code = Code("E4001");
    pub const BAD_DIRECTIVE_ARG: Code = Code("E4002");
    pub const MACRO_REDEFINED: Code = Code("E4003");
    pub const MACRO_UNTERMINATED: Code = Code("E4004");
    pub const MACRO_RECURSION: Code = Code("E4005");
    pub const MACRO_ARGS: Code = Code("E4006");

    pub const EXPR_TOO_DEEP: Code = Code("E5001");
    pub const INPUT_TOO_LARGE: Code = Code("E5002");
    pub const LAYOUT_DIVERGED: Code = Code("E5003");
    pub const TOO_MANY_ERRORS: Code = Code("E5004");

    pub const INTERNAL: Code = Code("E9001");

    pub fn as_str(&self) -> &'static str {
        self.0
    }

    /// Short human title used after the code.
    pub fn title(&self) -> &'static str {
        match self.0 {
            "E1001" => "unexpected character",
            "E1002" => "unterminated string literal",
            "E1003" => "malformed numeric literal",
            "E1004" => "input is not valid UTF-8",
            "E1005" => "invalid escape sequence",
            "E1006" => "line exceeds the configured maximum length",
            "E2001" => "unknown mnemonic",
            "E2002" => "malformed operand",
            "E2003" => "unexpected token",
            "E2004" => "too many operands",
            "E2005" => "unknown register",
            "E2006" => "register size mismatch",
            "E2007" => "invalid addressing mode",
            "E2008" => "immediate out of range",
            "E2009" => "invalid shift amount",
            "E2010" => "invalid condition code",
            "E2011" => "missing operand",
            "E2012" => "operand type not supported here",
            "E2013" => "instruction form not supported",
            "E2014" => "invalid alignment",
            "E3001" => "duplicate symbol definition",
            "E3002" => "undefined symbol",
            "E3003" => "circular symbol definition",
            "E3004" => "invalid expression",
            "E3005" => "symbol redefined",
            "E3006" => "expression is not resolvable at assembly time",
            "E3007" => "division by zero in constant expression",
            "E3008" => "unresolvable local label reference",
            "E4001" => "unknown directive",
            "E4002" => "invalid directive argument",
            "E4003" => "macro already defined",
            "E4004" => "unterminated macro definition",
            "E4005" => "macro expansion limit exceeded",
            "E4006" => "macro argument mismatch",
            "E5001" => "expression nesting too deep",
            "E5002" => "input exceeds the configured size limit",
            "E5003" => "layout did not converge",
            "E5004" => "too many errors",
            "E9001" => "internal assembler error",
            _ => "error",
        }
    }
}

impl std::fmt::Debug for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::fmt::Display for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub code: Code,
    pub message: String,
    pub span: Option<Span>,
    pub notes: Vec<String>,
}

impl Diagnostic {
    pub fn new(code: Code, message: impl Into<String>, span: Option<Span>) -> Diagnostic {
        Diagnostic { code, message: message.into(), span, notes: Vec::new() }
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Diagnostic {
        self.notes.push(note.into());
        self
    }

    /// Render without a source map: `error[E2001]: message`.
    pub fn render_bare(&self) -> String {
        let mut s = format!("error[{}]: {}", self.code.0, self.message);
        for n in &self.notes {
            s.push_str("\n  note: ");
            s.push_str(n);
        }
        s
    }

    /// Render with `file:line:col` and a source snippet.
    pub fn render(&self, sm: &SourceMap) -> String {
        let mut out = String::new();
        match self.span {
            Some(span) if !sm.is_empty() => {
                let (line, col) = sm.line_col(span);
                let fname = sm.file_name(span.file);
                out.push_str(&format!(
                    "{}:{}:{}: error[{}]: {}\n",
                    fname, line, col, self.code.0, self.message
                ));
                if let Some(file) = sm.file(span.file) {
                    let text = file.line_text(line);
                    if !text.trim().is_empty() {
                        let num = line.to_string();
                        let pad = " ".repeat(num.len());
                        out.push_str(&format!("{} |\n", pad));
                        out.push_str(&format!("{} | {}\n", num, text.replace('\t', "    ")));
                        // Caret span: convert byte columns to display columns.
                        let line_start = span.start.saturating_sub(col - 1);
                        let _ = line_start;
                        let mut caret_start = 0usize;
                        let mut chars = 0u32;
                        for (i, ch) in text.char_indices() {
                            if chars + 1 >= col {
                                caret_start = i;
                                break;
                            }
                            chars += 1;
                            caret_start = i + ch.len_utf8();
                        }
                        let width_chars = {
                            let s0 = span.start as usize;
                            let s1 = span.end as usize;
                            match file.text.get(s0..s1) {
                                Some(slice) => {
                                    let mut w = 0usize;
                                    let mut seen = 0usize;
                                    for ch in slice.chars() {
                                        if ch == '\n' {
                                            break;
                                        }
                                        w += if ch == '\t' { 4 } else { 1 };
                                        seen += 1;
                                        if seen >= 200 {
                                            break;
                                        }
                                    }
                                    w.max(1)
                                }
                                None => 1,
                            }
                        };
                        let mut prefix = String::new();
                        for ch in text.chars().take(caret_start) {
                            prefix.push_str(if ch == '\t' { "    " } else { " " });
                        }
                        out.push_str(&format!(
                            "{} | {}{}\n",
                            pad,
                            prefix,
                            "^".repeat(width_chars.min(120))
                        ));
                    }
                }
            }
            _ => {
                out.push_str(&format!("error[{}]: {}\n", self.code.0, self.message));
            }
        }
        for n in &self.notes {
            out.push_str("  note: ");
            out.push_str(n);
            out.push('\n');
        }
        out
    }
}

/// Error sink with a hard cap so pathological inputs cannot produce gigabytes
/// of output. Once the cap is hit, further diagnostics are dropped and a final
/// `E5004` note is appended.
pub struct Diagnostics {
    items: Vec<Diagnostic>,
    max_errors: usize,
    suppressed: usize,
}

impl Diagnostics {
    pub fn new(max_errors: usize) -> Diagnostics {
        Diagnostics { items: Vec::new(), max_errors: max_errors.max(1), suppressed: 0 }
    }

    pub fn push(&mut self, d: Diagnostic) {
        if self.items.len() >= self.max_errors {
            self.suppressed += 1;
            return;
        }
        self.items.push(d);
    }

    pub fn error(&mut self, code: Code, span: Option<Span>, msg: impl Into<String>) {
        self.push(Diagnostic::new(code, msg, span));
    }

    pub fn is_full(&self) -> bool {
        self.items.len() >= self.max_errors
    }

    pub fn has_errors(&self) -> bool {
        !self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn items(&self) -> &[Diagnostic] {
        &self.items
    }

    pub fn take(&mut self) -> Vec<Diagnostic> {
        std::mem::take(&mut self.items)
    }

    pub fn render(&self, sm: &SourceMap) -> String {
        let mut out = String::new();
        for d in &self.items {
            out.push_str(&d.render(sm));
        }
        if self.suppressed > 0 {
            out.push_str(&format!(
                "error[{}]: {} further diagnostics suppressed\n",
                Code::TOO_MANY_ERRORS.0, self.suppressed
            ));
        }
        out
    }

    /// Merge another sink (used when a sub-parser reports into its own sink).
    pub fn extend_from(&mut self, other: Diagnostics) {
        for d in other.items {
            self.push(d);
        }
    }
}

impl Default for Diagnostics {
    fn default() -> Self {
        Diagnostics::new(20)
    }
}
