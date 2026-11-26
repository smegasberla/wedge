//! Source management: files, spans and line/column mapping.
//!
//! Spans are byte offsets into a file's UTF-8 text. Line/column information is
//! derived on demand from a precomputed table of line starts, so diagnostics can
//! report `file:line:column` without the lexer having to track it.

/// A byte range inside one source file.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Span {
    pub file: u32,
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub fn new(file: u32, start: usize, end: usize) -> Span {
        Span {
            file,
            start: start.min(u32::MAX as usize) as u32,
            end: end.min(u32::MAX as usize) as u32,
        }
    }

    /// A span that points nowhere; used for synthesized statements.
    pub fn dummy() -> Span {
        Span { file: 0, start: 0, end: 0 }
    }

    pub fn merge(self, other: Span) -> Span {
        if self.file != other.file {
            return self;
        }
        Span {
            file: self.file,
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }

    pub fn is_dummy(self) -> bool {
        self.file == 0 && self.start == 0 && self.end == 0
    }
}

impl std::fmt::Debug for Span {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}..{}", self.file, self.start, self.end)
    }
}

/// One source file plus its line index.
pub struct SourceFile {
    pub name: String,
    pub text: String,
    line_starts: Vec<u32>,
}

impl SourceFile {
    pub fn new(name: impl Into<String>, text: String) -> SourceFile {
        let mut line_starts = Vec::with_capacity(64);
        line_starts.push(0u32);
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push((i + 1) as u32);
            }
        }
        SourceFile { name: name.into(), text, line_starts }
    }

    /// 1-based (line, column) for a byte offset. Column counts characters.
    pub fn line_col(&self, offset: u32) -> (u32, u32) {
        let offset = offset.min(self.text.len() as u32);
        let idx = match self.line_starts.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let start = *self.line_starts.get(idx).unwrap_or(&0) as usize;
        let end = (offset as usize).max(start);
        let col = match self.text.get(start..end) {
            Some(s) => s.chars().count() as u32 + 1,
            None => 1,
        };
        (idx as u32 + 1, col)
    }

    /// Text of a 1-based line, without its trailing newline.
    pub fn line_text(&self, line: u32) -> &str {
        let idx = (line as usize).saturating_sub(1);
        let start = match self.line_starts.get(idx) {
            Some(s) => *s as usize,
            None => return "",
        };
        let end = self
            .line_starts
            .get(idx + 1)
            .map(|e| *e as usize)
            .unwrap_or(self.text.len());
        let slice = self.text.get(start..end).unwrap_or("");
        slice.trim_end_matches('\n').trim_end_matches('\r')
    }

    pub fn line_count(&self) -> u32 {
        self.line_starts.len() as u32
    }
}

/// All files that participate in one assembly job.
#[derive(Default)]
pub struct SourceMap {
    files: Vec<SourceFile>,
}

impl SourceMap {
    pub fn new() -> SourceMap {
        SourceMap { files: Vec::new() }
    }

    pub fn add(&mut self, name: impl Into<String>, text: String) -> u32 {
        let id = self.files.len() as u32;
        self.files.push(SourceFile::new(name, text));
        id
    }

    pub fn file(&self, id: u32) -> Option<&SourceFile> {
        self.files.get(id as usize)
    }

    pub fn line_col(&self, span: Span) -> (u32, u32) {
        match self.file(span.file) {
            Some(f) => f.line_col(span.start),
            None => (0, 0),
        }
    }

    pub fn file_name(&self, id: u32) -> &str {
        self.file(id).map(|f| f.name.as_str()).unwrap_or("<unknown>")
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}
