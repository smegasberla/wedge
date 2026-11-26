//! Hand-written, zero-copy lexical analyzer.
//!
//! The lexer never allocates for identifiers: [`Tok::Ident`] borrows a slice of
//! the source text. Only string literals (whose escapes must be decoded) and
//! malformed numbers allocate.
//!
//! The scanner is configured per target because comment and immediate syntax
//! differ: GNU `as` for AArch64 uses `//` and `@` for comments and `#` for
//! immediates, while x86 and RISC-V use `#` for comments.

use crate::diag::{Code, Diagnostics};
use crate::source::Span;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Punct {
    Comma,
    Colon,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Amp,
    Pipe,
    Caret,
    Tilde,
    Bang,
    Hash,
    Dollar,
    At,
    Eq,
    Lt,
    Gt,
    Shl,
    Shr,
    Le,
    Ge,
    Ne,
    Dot,
    Question,
    Semi,
    Backslash,
}

impl Punct {
    pub fn text(self) -> &'static str {
        use Punct::*;
        match self {
            Comma => ",",
            Colon => ":",
            LParen => "(",
            RParen => ")",
            LBracket => "[",
            RBracket => "]",
            LBrace => "{",
            RBrace => "}",
            Plus => "+",
            Minus => "-",
            Star => "*",
            Slash => "/",
            Percent => "%",
            Amp => "&",
            Pipe => "|",
            Caret => "^",
            Tilde => "~",
            Bang => "!",
            Hash => "#",
            Dollar => "$",
            At => "@",
            Eq => "=",
            Lt => "<",
            Gt => ">",
            Shl => "<<",
            Shr => ">>",
            Le => "<=",
            Ge => ">=",
            Ne => "!=",
            Dot => ".",
            Question => "?",
            Semi => ";",
            Backslash => "\\",
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum Tok<'a> {
    Ident(&'a str),
    Num(i128),
    /// A decimal floating-point literal such as `0.0` or `1.5e3`.
    Float(f64),
    /// A numeric literal that overflowed `i128`.
    BadNum(&'a str),
    /// `1f` / `1b`: numeric local label reference.
    LocalRef { num: u32, forward: bool },
    /// A decoded string literal.
    Str(String),
    Punct(Punct),
    Newline,
    Eof,
}

impl<'a> Tok<'a> {
    pub fn describe(&self) -> String {
        match self {
            Tok::Ident(s) => format!("identifier `{}`", s),
            Tok::Num(n) => format!("number `{}`", n),
            Tok::Float(v) => format!("floating-point literal `{}`", v),
            Tok::BadNum(s) => format!("malformed number `{}`", s),
            Tok::LocalRef { num, forward } => {
                format!("local label reference `{}{}`", num, if *forward { "f" } else { "b" })
            }
            Tok::Str(s) => format!("string \"{}\"", s),
            Tok::Punct(p) => format!("`{}`", p.text()),
            Tok::Newline => "end of line".to_string(),
            Tok::Eof => "end of file".to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct LexConfig {
    /// Line-comment introducers, e.g. `["#"]` or `["//", "@"]`.
    pub line_comments: &'static [&'static str],
    /// Whether `#` introduces an immediate operand (AArch64) rather than a comment.
    pub hash_immediate: bool,
    /// Whether `'a'` character constants are accepted.
    pub char_consts: bool,
    /// Maximum length of a single physical line in bytes.
    pub max_line_len: usize,
    /// Maximum number of tokens before the lexer gives up.
    pub max_tokens: usize,
}

#[derive(Clone)]
pub struct Token<'a> {
    pub tok: Tok<'a>,
    pub span: Span,
}

pub struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    file: u32,
    cfg: LexConfig,
    toks: Vec<Token<'a>>,
}

/// Tokenize `src`. Lexical errors are pushed to `diags`; scanning continues so
/// that one bad character does not hide the rest of the file.
pub fn lex<'a>(
    src: &'a str,
    file: u32,
    cfg: LexConfig,
    diags: &mut Diagnostics,
) -> Vec<Token<'a>> {
    let mut lx = Lexer {
        src,
        bytes: src.as_bytes(),
        pos: 0,
        file,
        cfg,
        toks: Vec::new(),
    };
    lx.run(diags);
    lx.toks
}

impl<'a> Lexer<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_at(&self, n: usize) -> Option<u8> {
        self.bytes.get(self.pos + n).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn span_from(&self, start: usize) -> Span {
        Span::new(self.file, start, self.pos)
    }

    fn push(&mut self, tok: Tok<'a>, start: usize) {
        let span = self.span_from(start);
        self.toks.push(Token { tok, span });
    }

    fn run(&mut self, diags: &mut Diagnostics) {
        let mut line_start = 0usize;
        loop {
            if self.toks.len() >= self.cfg.max_tokens {
                diags.error(
                    Code::INPUT_TOO_LARGE,
                    Some(Span::new(self.file, self.pos, self.pos)),
                    format!("token limit of {} exceeded", self.cfg.max_tokens),
                );
                self.push(Tok::Eof, self.pos);
                return;
            }
            let start = self.pos;
            let b = match self.peek() {
                None => {
                    if start > line_start && start - line_start > self.cfg.max_line_len {
                        diags.error(
                            Code::LINE_TOO_LONG,
                            Some(Span::new(self.file, line_start, start)),
                            "line exceeds the configured maximum length",
                        );
                    }
                    self.push(Tok::Eof, self.pos);
                    return;
                }
                Some(b) => b,
            };

            // ---- whitespace -------------------------------------------------
            if b == b' ' || b == b'\t' || b == b'\r' || b == 0x0c || b == 0x0b {
                self.pos += 1;
                continue;
            }
            if b == b'\n' {
                self.pos += 1;
                self.push(Tok::Newline, start);
                line_start = self.pos;
                if self.pos - line_start > self.cfg.max_line_len {
                    diags.error(
                        Code::LINE_TOO_LONG,
                        Some(Span::new(self.file, line_start, self.pos)),
                        "line exceeds the configured maximum length",
                    );
                }
                continue;
            }
            if self.pos - line_start > self.cfg.max_line_len {
                diags.error(
                    Code::LINE_TOO_LONG,
                    Some(Span::new(self.file, start, start + 1)),
                    format!(
                        "line exceeds the configured maximum of {} bytes",
                        self.cfg.max_line_len
                    ),
                );
                // Skip the remainder of the line to stay linear.
                while let Some(c) = self.peek() {
                    if c == b'\n' {
                        break;
                    }
                    self.pos += 1;
                }
                continue;
            }

            // ---- comments ---------------------------------------------------
            if self.try_comment(diags) {
                continue;
            }

            // ---- identifiers ------------------------------------------------
            if is_ident_start(b) || (b == b'.' && self.dot_starts_ident()) {
                self.pos += 1;
                while let Some(c) = self.peek() {
                    if is_ident_continue(c) {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                let text = &self.src[start..self.pos];
                self.push(Tok::Ident(text), start);
                continue;
            }

            // ---- numbers ----------------------------------------------------
            if b.is_ascii_digit() {
                self.lex_number(diags, start);
                continue;
            }

            // ---- strings and char constants ---------------------------------
            if b == b'"' {
                self.lex_string(diags, start);
                continue;
            }
            if b == b'\'' && self.cfg.char_consts {
                self.lex_char(diags, start);
                continue;
            }

            // ---- punctuation ------------------------------------------------
            let two = (b, self.peek_at(1));
            let punct = match two {
                (b'<', Some(b'<')) => Some((Punct::Shl, 2)),
                (b'>', Some(b'>')) => Some((Punct::Shr, 2)),
                (b'<', Some(b'=')) => Some((Punct::Le, 2)),
                (b'>', Some(b'=')) => Some((Punct::Ge, 2)),
                (b'!', Some(b'=')) => Some((Punct::Ne, 2)),
                _ => None,
            };
            if let Some((p, n)) = punct {
                self.pos += n;
                self.push(Tok::Punct(p), start);
                continue;
            }
            let single = match b {
                b',' => Some(Punct::Comma),
                b':' => Some(Punct::Colon),
                b'(' => Some(Punct::LParen),
                b')' => Some(Punct::RParen),
                b'[' => Some(Punct::LBracket),
                b']' => Some(Punct::RBracket),
                b'{' => Some(Punct::LBrace),
                b'}' => Some(Punct::RBrace),
                b'+' => Some(Punct::Plus),
                b'-' => Some(Punct::Minus),
                b'*' => Some(Punct::Star),
                b'/' => Some(Punct::Slash),
                b'%' => Some(Punct::Percent),
                b'&' => Some(Punct::Amp),
                b'|' => Some(Punct::Pipe),
                b'^' => Some(Punct::Caret),
                b'~' => Some(Punct::Tilde),
                b'!' => Some(Punct::Bang),
                b'#' => Some(Punct::Hash),
                b'$' => Some(Punct::Dollar),
                b'@' => Some(Punct::At),
                b'=' => Some(Punct::Eq),
                b'<' => Some(Punct::Lt),
                b'>' => Some(Punct::Gt),
                b'.' => Some(Punct::Dot),
                b'?' => Some(Punct::Question),
                b';' => Some(Punct::Semi),
                b'\\' => Some(Punct::Backslash),
                _ => None,
            };
            match single {
                Some(p) => {
                    self.pos += 1;
                    if p == Punct::Semi {
                        // `;` separates statements just like a newline.
                        self.push(Tok::Newline, start);
                    } else {
                        self.push(Tok::Punct(p), start);
                    }
                }
                None => {
                    // Unknown byte. Consume a whole UTF-8 scalar for a clean span.
                    let ch_len = utf8_len(b);
                    let end = (self.pos + ch_len).min(self.bytes.len());
                    let frag = self.src.get(self.pos..end).unwrap_or("?");
                    self.pos = end;
                    let shown: String = frag
                        .chars()
                        .map(|c| if c.is_control() { format!("\\u{{{:x}}}", c as u32) } else { c.to_string() })
                        .collect();
                    diags.error(
                        Code::UNEXPECTED_CHAR,
                        Some(Span::new(self.file, start, self.pos)),
                        format!("unexpected character `{}`", shown),
                    );
                }
            }
        }
    }

    fn dot_starts_ident(&self) -> bool {
        match self.peek_at(1) {
            Some(c) => is_ident_start(c) || c == b'.',
            None => false,
        }
    }

    fn try_comment(&mut self, _diags: &mut Diagnostics) -> bool {
        // Block comment `/* ... */`.
        if self.peek() == Some(b'/') && self.peek_at(1) == Some(b'*') {
            let start = self.pos;
            self.pos += 2;
            while self.pos < self.bytes.len() {
                if self.bytes[self.pos] == b'*' && self.peek_at(1) == Some(b'/') {
                    self.pos += 2;
                    return true;
                }
                if self.bytes[self.pos] == b'\n' {
                    // Keep line accounting simple: newlines inside block comments
                    // still produce a Newline token so statement splitting works.
                    self.toks.push(Token {
                        tok: Tok::Newline,
                        span: Span::new(self.file, self.pos, self.pos + 1),
                    });
                }
                self.pos += 1;
            }
            // Unterminated block comment: treat the rest of the file as consumed.
            let _ = start;
            return true;
        }
        for lc in self.cfg.line_comments {
            let bytes = lc.as_bytes();
            if self.bytes.len() >= self.pos + bytes.len()
                && &self.bytes[self.pos..self.pos + bytes.len()] == bytes
            {
                while let Some(c) = self.peek() {
                    if c == b'\n' {
                        break;
                    }
                    self.pos += 1;
                }
                return true;
            }
        }
        // `#` as a comment introducer for x86 / RISC-V is covered by line_comments;
        // AArch64 keeps it as an immediate marker.
        false
    }

    fn lex_number(&mut self, diags: &mut Diagnostics, start: usize) {
        // Numeric local label reference: `1f`, `2b`.
        let mut probe = self.pos;
        while probe < self.bytes.len() && self.bytes[probe].is_ascii_digit() {
            probe += 1;
        }
        if probe > self.pos {
            let digits = &self.src[self.pos..probe];
            if let Some(next) = self.bytes.get(probe).copied() {
                if (next == b'f' || next == b'b') && !is_ident_continue_at(self.bytes, probe + 1) {
                    self.pos = probe + 1;
                    if let Ok(num) = digits.parse::<u32>() {
                        self.push(
                            Tok::LocalRef { num, forward: next == b'f' },
                            start,
                        );
                        return;
                    }
                }
            }
        }

        // A decimal floating-point literal: `0.0`, `1.5`, `2.5e-3`. Radix
        // prefixes (`0x`, `0b`, `0o`) are never floats.
        let radix_prefixed = self.peek() == Some(b'0')
            && matches!(
                self.peek_at(1),
                Some(b'x') | Some(b'X') | Some(b'b') | Some(b'B') | Some(b'o') | Some(b'O')
            );
        if !radix_prefixed {
            if let Some(len) = self.float_len() {
                let text = &self.src[start..start + len];
                if let Ok(v) = text.parse::<f64>() {
                    self.pos = start + len;
                    self.push(Tok::Float(v), start);
                    return;
                }
            }
        }

        let mut radix = 10u32;
        if self.peek() == Some(b'0') {
            match self.peek_at(1) {
                Some(b'x') | Some(b'X') => {
                    radix = 16;
                    self.pos += 2;
                }
                Some(b'b') | Some(b'B') => {
                    radix = 2;
                    self.pos += 2;
                }
                Some(b'o') | Some(b'O') => {
                    radix = 8;
                    self.pos += 2;
                }
                _ => {
                    // GNU `as` treats a leading zero as octal.
                    radix = 8;
                    self.pos += 1;
                }
            }
        }
        let digits_start = self.pos;
        let mut value: i128 = 0;
        let mut overflow = false;
        let mut any = false;
        let mut last_was_sep = false;
        while let Some(c) = self.peek() {
            let d = if c == b'_' {
                last_was_sep = true;
                self.pos += 1;
                continue;
            } else if let Some(d) = digit_val(c) {
                d
            } else {
                break;
            };
            if d as u32 >= radix {
                // e.g. `0b102` or `09`
                break;
            }
            any = true;
            last_was_sep = false;
            self.pos += 1;
            match value
                .checked_mul(radix as i128)
                .and_then(|v| v.checked_add(d as i128))
            {
                Some(v) => value = v,
                None => overflow = true,
            }
        }
        let text = &self.src[start..self.pos];
        if !any || last_was_sep {
            // A bare `0` is a valid number (handled above as octal with no digits).
            if !(radix == 8 && self.pos == start + 1 && text == "0") {
                self.pos = self.pos.max(digits_start);
                diags.error(
                    Code::BAD_NUMBER,
                    Some(Span::new(self.file, start, self.pos)),
                    format!("malformed numeric literal `{}`", text),
                );
                self.push(Tok::BadNum(text), start);
                return;
            }
        }
        if overflow {
            diags.error(
                Code::BAD_NUMBER,
                Some(Span::new(self.file, start, self.pos)),
                format!("numeric literal `{}` does not fit in 128 bits", text),
            );
            self.push(Tok::BadNum(text), start);
            return;
        }
        self.push(Tok::Num(value), start);
    }

    /// Length of a decimal floating-point literal at the cursor, if any.
    ///
    /// A literal only counts as a float when it has a fractional part or an
    /// exponent, so plain integers keep their existing lexing.
    fn float_len(&self) -> Option<usize> {
        let b = self.bytes;
        let mut i = self.pos;
        while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'_') {
            i += 1;
        }
        if i == self.pos {
            return None;
        }
        let mut is_float = false;
        if i < b.len() && b[i] == b'.' {
            let mut j = i + 1;
            let mut frac = 0;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
                frac += 1;
            }
            if frac > 0 {
                is_float = true;
                i = j;
            }
        }
        if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
            let mut j = i + 1;
            if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
                j += 1;
            }
            let mut exp = 0;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
                exp += 1;
            }
            if exp > 0 {
                is_float = true;
                i = j;
            }
        }
        if is_float { Some(i - self.pos) } else { None }
    }

    fn lex_string(&mut self, diags: &mut Diagnostics, start: usize) {
        self.pos += 1; // opening quote
        let mut out = String::new();
        let mut closed = false;
        while let Some(b) = self.peek() {
            if b == b'"' {
                self.pos += 1;
                closed = true;
                break;
            }
            if b == b'\n' {
                break;
            }
            if b == b'\\' {
                let esc_start = self.pos;
                self.pos += 1;
                match self.decode_escape(diags, esc_start) {
                    Some(ch) => out.push(ch),
                    None => {}
                }
                continue;
            }
            // Copy the raw UTF-8 sequence.
            let n = utf8_len(b);
            let end = (self.pos + n).min(self.bytes.len());
            match self.src.get(self.pos..end) {
                Some(s) => out.push_str(s),
                None => out.push('\u{fffd}'),
            }
            self.pos = end;
        }
        if !closed {
            diags.error(
                Code::UNTERMINATED_STRING,
                Some(Span::new(self.file, start, self.pos)),
                "unterminated string literal",
            );
        }
        self.push(Tok::Str(out), start);
    }

    fn lex_char(&mut self, diags: &mut Diagnostics, start: usize) {
        self.pos += 1;
        let mut value: Option<i128> = None;
        if let Some(b) = self.peek() {
            if b == b'\\' {
                let esc_start = self.pos;
                self.pos += 1;
                if let Some(ch) = self.decode_escape(diags, esc_start) {
                    value = Some(ch as i128);
                }
            } else if b != b'\'' && b != b'\n' {
                let n = utf8_len(b);
                let end = (self.pos + n).min(self.bytes.len());
                if let Some(s) = self.src.get(self.pos..end) {
                    if let Some(ch) = s.chars().next() {
                        value = Some(ch as i128);
                    }
                }
                self.pos = end;
            }
        }
        if self.peek() == Some(b'\'') {
            self.pos += 1;
        } else {
            diags.error(
                Code::UNEXPECTED_CHAR,
                Some(Span::new(self.file, start, self.pos)),
                "unterminated character constant",
            );
        }
        match value {
            Some(v) => self.push(Tok::Num(v), start),
            None => self.push(Tok::Num(0), start),
        }
    }

    fn decode_escape(&mut self, diags: &mut Diagnostics, esc_start: usize) -> Option<char> {
        let b = self.bump()?;
        let ch = match b {
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'0' => '\0',
            b'\\' => '\\',
            b'"' => '"',
            b'\'' => '\'',
            b'a' => '\u{7}',
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'v' => '\u{b}',
            b'x' => {
                let mut v: u32 = 0;
                let mut n = 0;
                while n < 2 {
                    match self.peek().and_then(digit_val) {
                        Some(d) => {
                            v = v * 16 + d as u32;
                            self.pos += 1;
                            n += 1;
                        }
                        None => break,
                    }
                }
                if n == 0 {
                    diags.error(
                        Code::BAD_ESCAPE,
                        Some(Span::new(self.file, esc_start, self.pos)),
                        "`\\x` requires at least one hex digit",
                    );
                    return None;
                }
                char::from_u32(v).unwrap_or('\u{fffd}')
            }
            b'1'..=b'7' => {
                let mut v: u32 = (b - b'0') as u32;
                let mut n = 1;
                while n < 3 {
                    match self.peek() {
                        Some(c @ b'0'..=b'7') => {
                            v = v * 8 + (c - b'0') as u32;
                            self.pos += 1;
                            n += 1;
                        }
                        _ => break,
                    }
                }
                char::from_u32(v).unwrap_or('\u{fffd}')
            }
            other => {
                diags.error(
                    Code::BAD_ESCAPE,
                    Some(Span::new(self.file, esc_start, self.pos)),
                    format!("unknown escape sequence `\\{}`", other as char),
                );
                return None;
            }
        };
        Some(ch)
    }
}

fn digit_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}

fn is_ident_continue(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'.'
}

fn is_ident_continue_at(bytes: &[u8], i: usize) -> bool {
    match bytes.get(i) {
        Some(c) => is_ident_continue(*c),
        None => false,
    }
}

fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else if b >> 3 == 0b11110 {
        4
    } else {
        1
    }
}
