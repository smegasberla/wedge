//! The assembly driver: source bytes in, object bytes out.
//!
//! This is the single entry point used by both the CLI and the test harness, so
//! tests exercise exactly the code path that ships.

use crate::ast::{Program, Syntax};
use crate::diag::{Code, Diagnostic, Diagnostics};
use crate::elf;
use crate::layout::Assembler;
use crate::limits::Limits;
use crate::parser::{parse_source, ParseConfig};
use crate::source::{SourceMap, Span};
use crate::target::{target_for, Arch, Target};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OutputFormat {
    Elf,
    Bin,
}

impl OutputFormat {
    pub fn parse(s: &str) -> Option<OutputFormat> {
        match s {
            "elf" | "obj" | "o" => Some(OutputFormat::Elf),
            "bin" | "binary" | "raw" => Some(OutputFormat::Bin),
            _ => None,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            OutputFormat::Elf => "o",
            OutputFormat::Bin => "bin",
        }
    }
}

#[derive(Clone, Debug)]
pub struct AssembleOptions {
    pub arch: Arch,
    /// Default syntax before any `.intel_syntax`/`.att_syntax` directive.
    pub syntax: Option<Syntax>,
    pub format: OutputFormat,
    pub limits: Limits,
}

impl Default for AssembleOptions {
    fn default() -> Self {
        AssembleOptions {
            arch: Arch::X86_64,
            syntax: None,
            format: OutputFormat::Elf,
            limits: Limits::default(),
        }
    }
}

pub struct Input<'a> {
    pub name: &'a str,
    pub bytes: &'a [u8],
}

/// A successful assembly.
pub struct Output {
    pub bytes: Vec<u8>,
    pub format: OutputFormat,
    /// `(name, flags, data, size)` for each output section, for introspection.
    pub sections: Vec<SectionInfo>,
    pub symbols: Vec<SymbolInfo>,
    /// Number of relocation entries in the object.
    pub relocations: usize,
}

pub struct SectionInfo {
    pub name: String,
    pub flags: u32,
    pub nobits: bool,
    pub data: Vec<u8>,
    pub size: u64,
}

pub struct SymbolInfo {
    pub name: String,
    pub defined: bool,
    pub global: bool,
    pub section: Option<String>,
    pub value: i128,
}

/// A failed assembly: the diagnostics plus the source map needed to render them.
pub struct Failure {
    pub diagnostics: Vec<Diagnostic>,
    pub source_map: SourceMap,
}

impl std::fmt::Debug for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} diagnostic(s):\n{}", self.diagnostics.len(), self.render())
    }
}

impl Failure {
    pub fn render(&self) -> String {
        let mut out = String::new();
        for d in &self.diagnostics {
            out.push_str(&d.render(&self.source_map));
        }
        out
    }

    pub fn codes(&self) -> Vec<&'static str> {
        self.diagnostics.iter().map(|d| d.code.as_str()).collect()
    }

    /// `(file, line, column)` for each diagnostic that has a span.
    pub fn locations(&self) -> Vec<(String, u32, u32)> {
        self.diagnostics
            .iter()
            .map(|d| match d.span {
                Some(span) => {
                    let (l, c) = self.source_map.line_col(span);
                    (self.source_map.file_name(span.file).to_string(), l, c)
                }
                None => (String::new(), 0, 0),
            })
            .collect()
    }

    pub fn has_code(&self, code: &str) -> bool {
        self.diagnostics.iter().any(|d| d.code.as_str() == code)
    }

    pub fn code_at_line(&self, code: &str, line: u32) -> bool {
        for d in &self.diagnostics {
            if d.code.as_str() != code {
                continue;
            }
            if let Some(span) = d.span {
                let (l, _) = self.source_map.line_col(span);
                if l == line {
                    return true;
                }
            }
        }
        false
    }
}

/// Assemble `inputs` into `opts.format`.
pub fn assemble(opts: &AssembleOptions, inputs: &[Input<'_>]) -> Result<Output, Failure> {
    let limits = &opts.limits;
    let target: &'static dyn Target = target_for(opts.arch);
    let mut diags = Diagnostics::new(limits.max_errors);
    let mut sm = SourceMap::new();

    let total: usize = inputs.iter().map(|i| i.bytes.len()).sum();
    if total > limits.max_input_bytes {
        diags.error(
            Code::INPUT_TOO_LARGE,
            None,
            format!(
                "input is {} bytes, the configured limit is {}",
                total, limits.max_input_bytes
            ),
        );
        return Err(Failure { diagnostics: diags.take(), source_map: sm });
    }

    let mut file_ids: Vec<u32> = Vec::new();
    for input in inputs {
        match std::str::from_utf8(input.bytes) {
            Ok(text) => {
                file_ids.push(sm.add(input.name, text.to_string()));
            }
            Err(e) => {
                let valid = e.valid_up_to();
                let lossy = String::from_utf8_lossy(input.bytes).into_owned();
                let id = sm.add(input.name, lossy);
                diags.error(
                    Code::BAD_UTF8,
                    Some(Span::new(id, valid, (valid + 1).min(input.bytes.len().max(1)))),
                    format!("invalid UTF-8 at byte offset {}: {}", valid, e),
                );
                return Err(Failure { diagnostics: diags.take(), source_map: sm });
            }
        }
    }

    let syntax = opts.syntax.unwrap_or_else(|| target.default_syntax());
    let mut program = Program::default();
    for id in file_ids {
        let Some(file) = sm.file(id) else { continue };
        let parsed = parse_source(
            file,
            id,
            ParseConfig { target, syntax, limits },
            &mut diags,
        );
        program.stmts.extend(parsed.stmts);
    }
    if diags.has_errors() {
        return Err(Failure { diagnostics: diags.take(), source_map: sm });
    }

    let asm = Assembler::new(program.stmts, target, syntax, limits.clone());
    let artifact = match asm.run(opts.format == OutputFormat::Elf) {
        Ok(a) => a,
        Err(mut d) => {
            let mut items = d.take();
            // Preserve ordering: layout diagnostics come after parse ones, which
            // is already the case because parsing produced none here.
            items.truncate(limits.max_errors);
            return Err(Failure { diagnostics: items, source_map: sm });
        }
    };

    let bytes = match opts.format {
        OutputFormat::Elf => elf::write(&artifact),
        OutputFormat::Bin => elf::write_binary(&artifact),
    };

    let sections = artifact
        .sections
        .iter()
        .map(|s| SectionInfo {
            name: s.name.clone(),
            flags: s.flags,
            nobits: s.nobits,
            data: s.data.clone(),
            size: s.size,
        })
        .collect();
    let symbols = artifact
        .syms
        .iter()
        .map(|(_, s)| SymbolInfo {
            name: s.name.clone(),
            defined: s.is_defined(),
            global: s.binding == crate::symbol::Binding::Global,
            section: match s.state {
                crate::symbol::SymState::Defined { section, .. } => {
                    artifact.sections.get(section).map(|x| x.name.clone())
                }
                _ => None,
            },
            value: match s.state {
                crate::symbol::SymState::Defined { offset, .. } => offset,
                crate::symbol::SymState::Absolute(v) => v,
                _ => 0,
            },
        })
        .collect();
    let relocations = artifact.relocs.iter().map(|r| r.len()).sum();

    Ok(Output { bytes, format: opts.format, sections, symbols, relocations })
}
