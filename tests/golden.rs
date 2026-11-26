//! Tier A: golden-file validation.
//!
//! Every file under `tests/corpus/<arch>/` is assembled twice — by GNU `as`
//! (with its `.text` extracted by `objcopy`) and by `wedge -f bin` — and the two
//! byte streams must be identical. Mismatches report the first differing offset
//! with hex context.
//!
//! The reference toolchain is optional: when it is missing the test prints a skip
//! notice instead of failing, so the suite still runs on a machine without
//! binutils. Run `tools/fetch-gnu.sh` to populate `tools/gnu/` with the
//! cross-architecture binutils, or put a cross toolchain on `PATH`; neither is
//! committed, because the binaries are large build-time dependencies.

use std::path::PathBuf;
use std::process::Command;

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The cross toolchains extracted under `tools/gnu/`.
fn cross_bin(name: &str) -> PathBuf {
    manifest().join("tools/gnu/usr/bin").join(name)
}

fn cross_lib_path() -> String {
    let base = manifest().join("tools/gnu/usr/lib");
    format!(
        "{}:{}",
        base.join("x86_64-linux-gnu").display(),
        base.display()
    )
}

fn which(prog: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(prog);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

struct Toolchain {
    assembler: PathBuf,
    objcopy: PathBuf,
    /// `(key, value)` pairs added to every child process.
    env: Vec<(&'static str, String)>,
    /// Extra assembler flags.
    args: Vec<&'static str>,
}

fn toolchain(arch: &str) -> Option<Toolchain> {
    match arch {
        "x86_64" => {
            let assembler = which("as")?;
            let objcopy = which("objcopy")?;
            Some(Toolchain { assembler, objcopy, env: Vec::new(), args: Vec::new() })
        }
        "aarch64" | "riscv64" => {
            let prefix = if arch == "aarch64" {
                "aarch64-linux-gnu-"
            } else {
                "riscv64-linux-gnu-"
            };
            // The extracted binutils default to a base ISA; ask for RV64GC so
            // the C extension is accepted.
            let args = if arch == "riscv64" { vec!["-march=rv64gc"] } else { Vec::new() };
            let as_name = format!("{}as", prefix);
            let objcopy_name = format!("{}objcopy", prefix);
            let assembler = cross_bin(&as_name);
            let objcopy = cross_bin(&objcopy_name);
            if assembler.is_file() && objcopy.is_file() {
                return Some(Toolchain {
                    assembler,
                    objcopy,
                    env: vec![("LD_LIBRARY_PATH", cross_lib_path())],
                    args,
                });
            }
            // No fetched copy: fall back to a system cross toolchain.
            Some(Toolchain {
                assembler: which(&as_name)?,
                objcopy: which(&objcopy_name)?,
                env: Vec::new(),
                args,
            })
        }
        other => panic!("unknown architecture {}", other),
    }
}

fn corpus_files(arch: &str) -> Vec<PathBuf> {
    let dir = manifest().join("tests/corpus").join(arch);
    let mut out: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {}", dir.display(), e))
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == "s").unwrap_or(false))
        .collect();
    out.sort();
    out
}

fn hex_context(bytes: &[u8], at: usize) -> String {
    let start = at.saturating_sub(8);
    let end = (at + 8).min(bytes.len());
    let mut s = String::new();
    for (i, b) in bytes[start..end].iter().enumerate() {
        if start + i == at {
            s.push('[');
        }
        s.push_str(&format!("{:02x} ", b));
        if start + i + 1 == at {
            s.push_str("] ");
        }
    }
    format!("@{} {}", at, s.trim_end())
}

fn temp_dir(arch: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wedge-golden-{}-{}", std::process::id(), arch));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn run_golden(arch: &str) {
    let files = corpus_files(arch);
    assert!(!files.is_empty(), "no corpus files for {}", arch);
    let tc = match toolchain(arch) {
        Some(tc) => tc,
        None => {
            eprintln!(
                "SKIP: no GNU assembler for {} (install binutils, or use tools/gnu/); \
                 {} corpus file(s) not compared",
                arch,
                files.len()
            );
            return;
        }
    };
    let dir = temp_dir(arch);
    let mut failures: Vec<String> = Vec::new();

    for src in &files {
        let name = src.file_name().unwrap().to_string_lossy().to_string();
        let obj = dir.join("ref.o");
        let ref_bin = dir.join("ref.bin");
        let ours = dir.join("ours.bin");

        let mut cmd = Command::new(&tc.assembler);
        cmd.args(&tc.args).arg("-o").arg(&obj).arg(src);
        for (k, v) in &tc.env {
            cmd.env(k, v);
        }
        match cmd.output() {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                failures.push(format!(
                    "{}: reference assembler rejected the file:\n{}",
                    name,
                    String::from_utf8_lossy(&o.stderr)
                ));
                continue;
            }
            Err(e) => {
                failures.push(format!("{}: cannot run the reference assembler: {}", name, e));
                continue;
            }
        }

        let mut cmd = Command::new(&tc.objcopy);
        cmd.arg("-O").arg("binary").arg("--only-section=.text").arg(&obj).arg(&ref_bin);
        for (k, v) in &tc.env {
            cmd.env(k, v);
        }
        match cmd.output() {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                failures.push(format!(
                    "{}: objcopy failed:\n{}",
                    name,
                    String::from_utf8_lossy(&o.stderr)
                ));
                continue;
            }
            Err(e) => {
                failures.push(format!("{}: cannot run objcopy: {}", name, e));
                continue;
            }
        }

        let out = Command::new(env!("CARGO_BIN_EXE_wedge"))
            .arg("-a")
            .arg(arch)
            .arg("-f")
            .arg("bin")
            .arg("-o")
            .arg(&ours)
            .arg(src)
            .output()
            .expect("cannot run the wedge binary");
        if !out.status.success() {
            failures.push(format!(
                "{}: wedge rejected a file GNU as accepts:\n{}",
                name,
                String::from_utf8_lossy(&out.stderr)
            ));
            continue;
        }

        let want = std::fs::read(&ref_bin).unwrap_or_default();
        let got = std::fs::read(&ours).unwrap_or_default();
        if want != got {
            let at = want
                .iter()
                .zip(got.iter())
                .position(|(a, b)| a != b)
                .unwrap_or_else(|| want.len().min(got.len()));
            failures.push(format!(
                "{}: output differs (reference {} bytes, wedge {} bytes)\n  reference: {}\n  wedge:     {}",
                name,
                want.len(),
                got.len(),
                hex_context(&want, at),
                hex_context(&got, at)
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "{} golden file(s) differ for {}:\n\n{}",
        failures.len(),
        arch,
        failures.join("\n\n")
    );
}

#[test]
fn golden_x86_64() {
    run_golden("x86_64");
}

#[test]
fn golden_aarch64() {
    run_golden("aarch64");
}

#[test]
fn golden_riscv64() {
    run_golden("riscv64");
}

/// Every corpus file must assemble without diagnostics and do so reproducibly.
/// This tier needs no external tools, so it still guards the corpus when the
/// reference assembler is unavailable.
#[test]
fn corpus_assembles_cleanly() {
    use wedge::{assemble, AssembleOptions, Input, OutputFormat};
    for arch in ["x86_64", "aarch64", "riscv64"] {
        let parsed = match arch {
            "x86_64" => wedge::Arch::X86_64,
            "aarch64" => wedge::Arch::AArch64,
            _ => wedge::Arch::Riscv64,
        };
        for path in corpus_files(arch) {
            let text = std::fs::read_to_string(&path).unwrap();
            let run = || {
                assemble(
                    &AssembleOptions {
                        arch: parsed,
                        format: OutputFormat::Bin,
                        ..Default::default()
                    },
                    &[Input { name: "corpus.s", bytes: text.as_bytes() }],
                )
            };
            let first = match run() {
                Ok(o) => o.bytes,
                Err(f) => panic!("{} failed to assemble:\n{}", path.display(), f.render()),
            };
            let second = match run() {
                Ok(o) => o.bytes,
                Err(f) => panic!("{} failed on the second run:\n{}", path.display(), f.render()),
            };
            assert!(!first.is_empty(), "{} produced no output", path.display());
            assert_eq!(first, second, "{} is not deterministic", path.display());
        }
    }
}

/// Relocatable output must carry symbols and relocations for cross-section and
/// external references, and GNU `ld` must accept the result.
/// `objdump -r` records, normalised to `(type, symbol+addend)` pairs.
fn reloc_records(obj: &std::path::Path) -> Option<Vec<(String, String)>> {
    let out = Command::new("objdump").arg("-r").arg(obj).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut recs = Vec::new();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        let (Some(_off), Some(kind)) = (it.next(), it.next()) else { continue };
        if !kind.starts_with("R_X86_64_") {
            continue;
        }
        let rest = it.collect::<Vec<_>>().join("");
        recs.push((kind.to_string(), rest));
    }
    Some(recs)
}

/// RISC-V executable alignment gaps must be filled with `nop`s (never zeros).
///
/// GNU `as` overshoots the requested alignment once compressed instructions are
/// interleaved, so this pins the fill sequence itself and compares the bytes of
/// the first gap against the reference assembler when it is available.
#[test]
fn riscv_text_alignment_uses_nop_fill() {
    let src = ".text\n  .option norvc\n  addi a0, a0, 1000\n  .align 4\n  addi a0, a0, -1000\n";
    let opts = wedge::AssembleOptions {
        arch: wedge::Arch::Riscv64,
        format: wedge::OutputFormat::Bin,
        ..Default::default()
    };
    let obj = wedge::assemble(&opts, &[wedge::Input { name: "align.s", bytes: src.as_bytes() }])
        .unwrap_or_else(|f| panic!("wedge failed:\n{}", f.render()));
    assert_eq!(obj.bytes.len(), 20, "4 + 12 + 4 bytes expected");
    for chunk in obj.bytes[4..16].chunks(4) {
        assert_eq!(chunk, [0x13, 0x00, 0x00, 0x00], "gap must be `nop`-filled");
    }

    let dir = temp_dir("rvalign");
    let asm = dir.join("align.s");
    std::fs::write(&asm, src).unwrap();
    let gas_obj = dir.join("align.o");
    let gas_bin = dir.join("align.bin");
    let as_prog = cross_bin("riscv64-linux-gnu-as");
    let as_prog = if as_prog.is_file() { as_prog } else { PathBuf::from("riscv64-linux-gnu-as") };
    let as_out = Command::new(&as_prog)
        .env("LD_LIBRARY_PATH", cross_lib_path())
        .arg("-march=rv64gc")
        .arg("-o")
        .arg(&gas_obj)
        .arg(&asm)
        .output();
    let Ok(as_out) = as_out else {
        eprintln!("skipping reference comparison: assembler unavailable");
        return;
    };
    if !as_out.status.success() {
        eprintln!("skipping reference comparison: assembler failed");
        return;
    }
    let objcopy = cross_bin("riscv64-linux-gnu-objcopy");
    let objcopy = if objcopy.is_file() { objcopy } else { PathBuf::from("riscv64-linux-gnu-objcopy") };
    let cp = Command::new(&objcopy)
        .env("LD_LIBRARY_PATH", cross_lib_path())
        .args(["-O", "binary", "--only-section=.text"])
        .arg(&gas_obj)
        .arg(&gas_bin)
        .output();
    if !matches!(&cp, Ok(o) if o.status.success()) {
        eprintln!("skipping reference comparison: objcopy unavailable");
        return;
    }
    let reference = std::fs::read(&gas_bin).unwrap();
    assert_eq!(
        &reference[..16.min(reference.len())],
        &obj.bytes[..16.min(obj.bytes.len())],
        "first alignment gap differs from GNU as"
    );
}

/// x86-64 PC-relative relocations carry the displacement adjustment that
/// accounts for bytes trailing the field (an immediate, for instance). Compare
/// the emitted relocation records against GNU `as`.
#[test]
fn x86_64_pcrel_relocation_addends_match_gas() {
    let dir = temp_dir("pc32");
    let src = ".intel_syntax noprefix\n.text\n  lea rax, [rip+val]\n  mov qword ptr [rip+val], rax\n  mov dword ptr [rip+val], 1\n  call ext\n.data\nval:\n  .quad 42\n";
    let asm = dir.join("pc32.s");
    std::fs::write(&asm, src).unwrap();

    let gas_obj = dir.join("pc32_gas.o");
    let gas = Command::new("as").arg("--64").arg("-o").arg(&gas_obj).arg(&asm).output();
    if !matches!(&gas, Ok(o) if o.status.success()) {
        eprintln!("skipping: system `as` unavailable");
        return;
    }

    let opts = wedge::AssembleOptions {
        arch: wedge::Arch::X86_64,
        format: wedge::OutputFormat::Elf,
        ..Default::default()
    };
    let ours = wedge::assemble(&opts, &[wedge::Input { name: "pc32.s", bytes: src.as_bytes() }])
        .unwrap_or_else(|f| panic!("wedge failed:\n{}", f.render()));
    let wedge_obj = dir.join("pc32_wedge.o");
    std::fs::write(&wedge_obj, &ours.bytes).unwrap();

    let (Some(gas_recs), Some(ours_recs)) = (reloc_records(&gas_obj), reloc_records(&wedge_obj))
    else {
        eprintln!("skipping: `objdump` unavailable");
        return;
    };
    assert!(!gas_recs.is_empty(), "reference object carried no relocations");
    assert_eq!(ours_recs, gas_recs, "PC-relative relocation records differ");
}

#[test]
fn elf_objects_carry_symbols_and_link() {
    use wedge::{assemble, AssembleOptions, Input, OutputFormat};

    let prog = temp_dir("elf");
    let cases: [(&str, wedge::Arch, &str, &str, &str, bool); 3] = [
        (
            "x86_64",
            wedge::Arch::X86_64,
            "as",
            "ld",
            ".intel_syntax noprefix\n.text\n.globl _start\n_start:\n  call func\n  mov rax, qword ptr [rip+val]\n  ret\n",
            true,
        ),
        (
            "aarch64",
            wedge::Arch::AArch64,
            "aarch64-linux-gnu-as",
            "aarch64-linux-gnu-ld",
            ".text\n.globl _start\n_start:\n  bl func\n  adrp x0, val\n  add x0, x0, :lo12:val\n  ret\n",
            true,
        ),
        (
            "riscv64",
            wedge::Arch::Riscv64,
            "riscv64-linux-gnu-as",
            "riscv64-linux-gnu-ld",
            ".option norvc\n.text\n.globl _start\n_start:\n  call func\n  ret\n",
            true,
        ),
    ];

    let lib = ".text\n.globl func\nfunc:\n  ret\n.data\n.globl val\nval:\n  .quad 42\n";

    for (arch, parsed, _as_name, ld_name, main, _) in cases {
        let opts = AssembleOptions {
            arch: parsed,
            format: OutputFormat::Elf,
            ..Default::default()
        };
        let main_obj = assemble(
            &opts,
            &[Input { name: "main.s", bytes: main.as_bytes() }],
        )
        .unwrap_or_else(|f| panic!("{} main failed:\n{}", arch, f.render()));
        assert!(
            main_obj.relocations > 0,
            "{}: expected relocations for external references",
            arch
        );
        assert!(
            main_obj.symbols.iter().any(|s| s.name == "_start" && s.global),
            "{}: `_start` missing from the symbol table",
            arch
        );

        let lib_obj = assemble(&opts, &[Input { name: "lib.s", bytes: lib.as_bytes() }])
            .unwrap_or_else(|f| panic!("{} lib failed:\n{}", arch, f.render()));

        let main_path = prog.join(format!("{}_main.o", arch));
        let lib_path = prog.join(format!("{}_lib.o", arch));
        let elf_path = prog.join(format!("{}.elf", arch));
        std::fs::write(&main_path, &main_obj.bytes).unwrap();
        std::fs::write(&lib_path, &lib_obj.bytes).unwrap();

        // `ld` may be the system copy (x86_64) or the cross copy.
        let ld = cross_bin(ld_name);
        let ld = if ld.is_file() { ld } else { PathBuf::from(ld_name) };
        let out = Command::new(&ld)
            .env("LD_LIBRARY_PATH", cross_lib_path())
            .arg("-o")
            .arg(&elf_path)
            .arg(&main_path)
            .arg(&lib_path)
            .output();
        match out {
            Ok(o) if o.status.success() => {}
            Ok(o) => panic!(
                "{}: ld rejected the objects:\n{}",
                arch,
                String::from_utf8_lossy(&o.stderr)
            ),
            Err(e) => eprintln!("{}: cannot run {}: {}", arch, ld.display(), e),
        }
    }
}

/// A raw binary must place sections at their declared bases.
#[test]
fn binary_sections_are_contiguous() {
    use wedge::{assemble, AssembleOptions, Input, OutputFormat};
    let src = ".text\n.globl _start\n_start:\n  nop\n  ret\n.data\nval:\n  .quad 1\n";
    for parsed in [wedge::Arch::X86_64, wedge::Arch::AArch64, wedge::Arch::Riscv64] {
        let out = assemble(
            &AssembleOptions {
                arch: parsed,
                format: OutputFormat::Bin,
                ..Default::default()
            },
            &[Input { name: "a.s", bytes: src.as_bytes() }],
        )
        .unwrap_or_else(|f| panic!("{:?} failed:\n{}", parsed, f.render()));
        assert_eq!(out.format, OutputFormat::Bin);
        assert!(!out.bytes.is_empty());
        let text = out.sections.iter().find(|s| s.name == ".text").unwrap();
        assert!(text.size > 0, "{:?}: empty .text", parsed);
        let data = out.sections.iter().find(|s| s.name == ".data").unwrap();
        assert_eq!(data.size, 8, "{:?}: .data should hold one quad", parsed);
        // The file starts with .text, so the data lands at the end.
        assert_eq!(out.bytes.len() as u64, text.size + data.size);
    }
}
