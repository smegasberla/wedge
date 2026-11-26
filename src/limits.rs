//! Resource limits. Every unbounded loop or recursion in the assembler is
//! bounded by one of these so that hostile input cannot exhaust memory, time or
//! the native stack.

#[derive(Clone, Debug)]
pub struct Limits {
    /// Maximum total input size across all source files.
    pub max_input_bytes: usize,
    /// Maximum length of a single physical line.
    pub max_line_len: usize,
    /// Maximum tokens produced by the lexer for one file.
    pub max_tokens: usize,
    /// Maximum statements in a translation unit.
    pub max_statements: usize,
    /// Maximum expression nesting depth.
    pub max_expr_depth: u32,
    /// Maximum macro expansion nesting depth.
    pub max_macro_depth: u32,
    /// Maximum total bytes produced by macro expansion.
    pub max_expansion_bytes: usize,
    /// Stop after this many diagnostics.
    pub max_errors: usize,
    /// Maximum layout (relaxation) iterations before giving up.
    pub relax_iterations: u32,
    /// Maximum number of relocations in one object file.
    pub max_relocations: usize,
    /// Maximum size of the emitted object, in bytes. Guards `.space`/`.org`
    /// from materialising gigabytes of padding.
    pub max_output_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_input_bytes: 64 << 20,
            max_line_len: 1 << 20,
            max_tokens: 8_000_000,
            max_statements: 2_000_000,
            max_expr_depth: 256,
            max_macro_depth: 64,
            max_expansion_bytes: 8 << 20,
            max_errors: 20,
            relax_iterations: 32,
            max_relocations: 1_000_000,
            max_output_bytes: 64 << 20,
        }
    }
}
