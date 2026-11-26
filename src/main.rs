//! `wedge` command line interface.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use wedge::driver::{assemble, AssembleOptions, Input, OutputFormat};
use wedge::target::Arch;
use wedge::Limits;

const USAGE: &str = "\
wedge — a modular assembler for x86-64, AArch64 and RISC-V (RV64GC)

USAGE:
    wedge [OPTIONS] <INPUT>...

OPTIONS:
    -o, --output <FILE>      Output file (default: <input stem>.o or .bin)
    -a, --arch <ARCH>        x86_64 | aarch64 | riscv64        [default: x86_64]
    -f, --format <FMT>       elf | bin                         [default: elf]
        --syntax <SYNTAX>    att | intel (x86 default: att)
        --max-errors <N>     Stop after N diagnostics           [default: 20]
        --max-depth <N>      Max expression/macro nesting       [default: 256/64]
    -v, --verbose            Print a summary of the output object
    -V, --version            Print version and exit
    -h, --help               Print this help and exit

EXIT STATUS:
    0  success
    1  the input contained errors (diagnostics are on stderr)
    2  invalid command line usage
   70  internal error (a bug in wedge; please report it)
";

fn main() -> ExitCode {
    // A panic here would mean a bug; convert it into a clean exit status so
    // callers never see a raw abort. All real inputs are handled with
    // diagnostics instead.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(real_main));
    match result {
        Ok(code) => code,
        Err(_) => {
            eprintln!("wedge: internal error (panic caught); this is a bug in wedge");
            ExitCode::from(70)
        }
    }
}

fn real_main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut opts = AssembleOptions::default();
    let mut output: Option<PathBuf> = None;
    let mut inputs: Vec<PathBuf> = Vec::new();
    let mut verbose = false;

    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i].clone();
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{}", USAGE);
                return ExitCode::SUCCESS;
            }
            "-V" | "--version" => {
                println!("wedge {}", wedge::VERSION);
                return ExitCode::SUCCESS;
            }
            "-v" | "--verbose" => {
                verbose = true;
                i += 1;
            }
            "-o" | "--output" => {
                i += 1;
                match args.get(i) {
                    Some(v) => output = Some(PathBuf::from(v)),
                    None => return usage_error("`-o` requires a file name"),
                }
                i += 1;
            }
            "-a" | "--arch" => {
                i += 1;
                match args.get(i).and_then(|v| Arch::parse(v)) {
                    Some(a) => opts.arch = a,
                    None => return usage_error("`--arch` requires x86_64, aarch64 or riscv64"),
                }
                i += 1;
            }
            "-f" | "--format" => {
                i += 1;
                match args.get(i).and_then(|v| OutputFormat::parse(v)) {
                    Some(f) => opts.format = f,
                    None => return usage_error("`--format` requires elf or bin"),
                }
                i += 1;
            }
            "--syntax" => {
                i += 1;
                match args.get(i).and_then(|v| wedge::ast::Syntax::parse(v)) {
                    Some(s) => opts.syntax = Some(s),
                    None => return usage_error("`--syntax` requires att or intel"),
                }
                i += 1;
            }
            "--max-errors" => {
                i += 1;
                match args.get(i).and_then(|v| v.parse::<usize>().ok()) {
                    Some(n) => opts.limits.max_errors = n.max(1),
                    None => return usage_error("`--max-errors` requires a positive integer"),
                }
                i += 1;
            }
            "--max-depth" => {
                i += 1;
                match args.get(i).and_then(|v| v.parse::<u32>().ok()) {
                    Some(n) => {
                        opts.limits.max_expr_depth = n.max(1);
                        opts.limits.max_macro_depth = n.max(1);
                    }
                    None => return usage_error("`--max-depth` requires a positive integer"),
                }
                i += 1;
            }
            "--" => {
                i += 1;
                while i < args.len() {
                    inputs.push(PathBuf::from(&args[i]));
                    i += 1;
                }
            }
            other if other.starts_with('-') && other.len() > 1 => {
                return usage_error(&format!("unknown option `{}`", other));
            }
            other => {
                inputs.push(PathBuf::from(other));
                i += 1;
            }
        }
    }

    if inputs.is_empty() {
        return usage_error("no input file");
    }

    let mut blobs: Vec<(String, Vec<u8>)> = Vec::new();
    for path in &inputs {
        match std::fs::read(path) {
            Ok(bytes) => blobs.push((path.display().to_string(), bytes)),
            Err(e) => {
                eprintln!("wedge: cannot read `{}`: {}", path.display(), e);
                return ExitCode::from(2);
            }
        }
    }

    let input_refs: Vec<Input<'_>> = blobs
        .iter()
        .map(|(name, bytes)| Input { name, bytes })
        .collect();

    let out_path = output.unwrap_or_else(|| default_output(&inputs[0], opts.format));
    let limits = Limits { ..opts.limits.clone() };

    match assemble(&opts, &input_refs) {
        Ok(out) => {
            if let Err(e) = write_output(&out_path, &out.bytes) {
                eprintln!("wedge: cannot write `{}`: {}", out_path.display(), e);
                return ExitCode::from(2);
            }
            if verbose {
                eprintln!(
                    "wedge: {} sections, {} symbols, {} relocations, {} bytes -> {}",
                    out.sections.len(),
                    out.symbols.len(),
                    out.relocations,
                    out.bytes.len(),
                    out_path.display()
                );
                for s in &out.sections {
                    eprintln!(
                        "  {:<10} size {:<8} {}",
                        s.name,
                        s.size,
                        if s.nobits { "nobits" } else { "progbits" }
                    );
                }
            }
            let _ = limits;
            ExitCode::SUCCESS
        }
        Err(failure) => {
            let rendered = failure.render();
            let mut stderr = std::io::stderr().lock();
            let _ = stderr.write_all(rendered.as_bytes());
            let _ = stderr.flush();
            ExitCode::from(1)
        }
    }
}

fn write_output(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(path, bytes)
}

fn default_output(input: &Path, format: OutputFormat) -> PathBuf {
    let mut p = input.to_path_buf();
    p.set_extension(format.extension());
    p
}

fn usage_error(msg: &str) -> ExitCode {
    eprintln!("wedge: {}", msg);
    eprintln!("Try `wedge --help` for more information.");
    ExitCode::from(2)
}
