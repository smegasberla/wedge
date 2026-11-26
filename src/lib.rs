//! # wedge
//!
//! A modular, multi-architecture assembler for x86-64, AArch64 and RISC-V
//! (RV64GC), emitting raw binaries and relocatable ELF64 objects.
//!
//! ```no_run
//! use wedge::{assemble, AssembleOptions, Input, OutputFormat};
//!
//! let src = b".intel_syntax noprefix\n.text\n.globl _start\n_start:\n  mov eax, 60\n";
//! let out = assemble(
//!     &AssembleOptions { format: OutputFormat::Bin, ..Default::default() },
//!     &[Input { name: "a.s", bytes: src }],
//! )
//! .expect("assembly failed");
//! assert_eq!(out.bytes, vec![0xb8, 0x3c, 0x00, 0x00, 0x00]);
//! ```
//!
//! ## Pipeline
//!
//! ```text
//! bytes ──► SourceMap ──► lexer ──► parser ──► macro expansion
//!                                      │
//!                                      ▼
//!                              reference collection
//!                                      │
//!                                      ▼
//!              place (1..N passes, relaxation) ──► emit ──► ELF64 / raw
//! ```
//!
//! Every stage is bounded by [`Limits`], and no stage recurses without a depth
//! check, so malformed input produces diagnostics rather than a crash.

#![forbid(unsafe_code)]
#![deny(clippy::undocumented_unsafe_blocks)]

pub mod ast;
pub mod diag;
pub mod driver;
pub mod elf;
pub mod expr;
pub mod layout;
pub mod lexer;
pub mod limits;
pub mod parser;
pub mod source;
pub mod symbol;
pub mod target;

pub use diag::{Code, Diagnostic};
pub use driver::{
    assemble, AssembleOptions, Failure, Input, Output, OutputFormat, SectionInfo, SymbolInfo,
};
pub use limits::Limits;
pub use target::Arch;

/// Crate version, surfaced by the CLI.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
