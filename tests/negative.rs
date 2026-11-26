//! Tier B: negative diagnostics.
//!
//! Each fixture under `tests/negative/<arch>/` is invalid on purpose. A trailing
//! `expect: E####` comment on the offending line names the code the diagnostic
//! must carry, and the harness checks three things:
//!
//! * assembly fails (via the library and via the CLI's exit status),
//! * the expected code is reported *on that line* (`file:line:column`),
//! * the rendered diagnostic quotes the source line with a caret.
//!
//! Markers live on the offending line, so editing a fixture cannot silently
//! desynchronise the expectation from the code.

use std::path::PathBuf;
use std::process::Command;

use wedge::{assemble, AssembleOptions, Input, OutputFormat};

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

struct Fixture {
    lines: Vec<(u32, String)>,
    format: OutputFormat,
}

/// Recover the `expect: E####` markers and any `format: bin` hint from a fixture.
fn load(path: PathBuf) -> Fixture {
    let text = std::fs::read_to_string(&path).unwrap();
    let mut lines = Vec::new();
    let mut format = OutputFormat::Elf;
    for (i, line) in text.lines().enumerate() {
        if line.contains("format: bin") {
            format = OutputFormat::Bin;
        }
        if let Some(idx) = line.find("expect:") {
            let rest = &line[idx + "expect:".len()..];
            let code: String = rest
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            assert!(
                code.len() == 5 && code.starts_with('E'),
                "{}:{}: malformed `expect:` marker ({:?})",
                path.display(),
                i + 1,
                rest
            );
            lines.push((i as u32 + 1, code));
        }
    }
    assert!(
        !lines.is_empty(),
        "{}: no `expect:` markers, it would assert nothing",
        path.display()
    );
    Fixture { lines, format }
}

fn arch_of(path: &PathBuf) -> (&'static str, wedge::Arch) {
    let s = path.to_string_lossy();
    if s.contains("aarch64") {
        ("aarch64", wedge::Arch::AArch64)
    } else if s.contains("riscv64") {
        ("riscv64", wedge::Arch::Riscv64)
    } else {
        ("x86_64", wedge::Arch::X86_64)
    }
}

#[test]
fn negative_diagnostics() {
    let root = manifest().join("tests/negative");
    let mut failures: Vec<String> = Vec::new();
    let mut checked = 0usize;

    for arch_dir in ["x86_64", "aarch64", "riscv64"] {
        let dir = root.join(arch_dir);
        let mut files: Vec<PathBuf> = match std::fs::read_dir(&dir) {
            Ok(rd) => rd
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.extension().map(|x| x == "s").unwrap_or(false))
                .collect(),
            Err(e) => {
                failures.push(format!("cannot read {}: {}", dir.display(), e));
                continue;
            }
        };
        files.sort();
        assert!(!files.is_empty(), "no negative fixtures in {}", dir.display());

        for path in files {
            let fixture = load(path.clone());
            let (arch_name, arch) = arch_of(&path);
            let opts = AssembleOptions {
                arch,
                format: fixture.format,
                ..Default::default()
            };
            let text = std::fs::read_to_string(&path).unwrap();
            let result = assemble(
                &opts,
                &[Input { name: "fixture.s", bytes: text.as_bytes() }],
            );
            let failure = match result {
                Ok(_) => {
                    failures.push(format!(
                        "{}: expected an error, but assembly succeeded",
                        path.display()
                    ));
                    continue;
                }
                Err(f) => f,
            };

            for (line, code) in &fixture.lines {
                checked += 1;
                if !failure.code_at_line(code, *line) {
                    let found: Vec<String> = failure
                        .diagnostics
                        .iter()
                        .map(|d| format!("{} at {:?}", d.code.as_str(), d.span.map(|s| s.start)))
                        .collect();
                    failures.push(format!(
                        "{}:{}: expected {} on this line; got [{}]\n{}",
                        path.display(),
                        line,
                        code,
                        found.join(", "),
                        failure.render()
                    ));
                    continue;
                }
                // The span must resolve to a real file:line:column.
                let located = failure.locations();
                let has_column = failure.diagnostics.iter().any(|d| {
                    d.span
                        .map(|span| {
                            let (l, _c) = failure.source_map.line_col(span);
                            l == *line
                        })
                        .unwrap_or(false)
                });
                if !has_column {
                    failures.push(format!(
                        "{}:{}: the {} diagnostic carries no source location",
                        path.display(),
                        line,
                        code
                    ));
                }
                if !located.iter().any(|(_, l, c)| l == line && *c > 0) {
                    failures.push(format!(
                        "{}:{}: expected a non-zero column, got {:?}",
                        path.display(),
                        line,
                        located
                    ));
                }
            }

            // The rendered form must quote the source and point at the column.
            let rendered = failure.render();
            if !rendered.contains("error[") || !rendered.contains('|') {
                failures.push(format!(
                    "{}: the diagnostic is not rendered with source context:\n{}",
                    path.display(),
                    rendered
                ));
            }

            // The CLI must reject it too, with exit status 1.
            let fmt = match fixture.format {
                OutputFormat::Elf => "elf",
                OutputFormat::Bin => "bin",
            };
            let out = Command::new(env!("CARGO_BIN_EXE_wedge"))
                .arg("-a")
                .arg(arch_name)
                .arg("-f")
                .arg(fmt)
                .arg("-o")
                .arg(std::env::temp_dir().join("wedge-negative.o"))
                .arg(&path)
                .output()
                .expect("cannot run the wedge binary");
            if out.status.code() != Some(1) {
                failures.push(format!(
                    "{}: CLI exit status {:?}, expected 1\nstderr:\n{}",
                    path.display(),
                    out.status.code(),
                    String::from_utf8_lossy(&out.stderr)
                ));
            }
            if out.stderr.is_empty() {
                failures.push(format!("{}: the CLI printed no diagnostics", path.display()));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "{} negative assertion(s) failed:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
    assert!(checked >= 15, "only {} expectations were checked", checked);
}

/// Regression: layout runs a relaxation loop in which every pass re-encodes the
/// whole file to measure it. Diagnostics found while measuring used to be pushed
/// on every pass, so a file with two bad instructions reported four errors and
/// spent twice the `--max-errors` budget. Each diagnostic must appear exactly
/// once, in the library and in what the CLI prints.
#[test]
fn each_diagnostic_is_reported_exactly_once() {
    let src = "    .text\n    .globl _start\n_start:\n    frobnicate rax, rbx\n    mov al, 0x100\n";
    let opts = AssembleOptions {
        arch: wedge::Arch::X86_64,
        format: OutputFormat::Elf,
        ..Default::default()
    };
    let failure = match assemble(&opts, &[Input { name: "once.s", bytes: src.as_bytes() }]) {
        Ok(_) => panic!("the fixture is invalid on purpose"),
        Err(f) => f,
    };

    let mut seen: Vec<(&'static str, String, u32, u32)> = Vec::new();
    let locations = failure.locations();
    for (d, (file, line, col)) in failure.diagnostics.iter().zip(locations) {
        let key = (d.code.as_str(), file, line, col);
        assert!(
            !seen.contains(&key),
            "{} at {}:{}:{} was reported more than once:\n{}",
            d.code.as_str(),
            key.1,
            line,
            col,
            failure.render()
        );
        seen.push(key);
    }
    assert_eq!(
        seen.len(),
        2,
        "expected exactly one diagnostic per bad instruction, got {}:\n{}",
        seen.len(),
        failure.render()
    );

    // The duplicate was what the user actually saw, so pin the printed form too.
    let path = std::env::temp_dir().join("wedge-report-once.s");
    std::fs::write(&path, src).expect("cannot write the fixture");
    let out = Command::new(env!("CARGO_BIN_EXE_wedge"))
        .arg(&path)
        .output()
        .expect("cannot run the wedge binary");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr:\n{}", stderr);
    let headlines = stderr.lines().filter(|l| l.contains("error[")).count();
    assert_eq!(
        headlines, 2,
        "the CLI printed {} error headlines for 2 bad instructions:\n{}",
        headlines,
        stderr
    );

    // A copy must not consume the error budget: with room for exactly two
    // diagnostics, both must still be reported.
    let capped = AssembleOptions {
        limits: wedge::Limits { max_errors: 2, ..Default::default() },
        ..opts
    };
    let failure = assemble(&capped, &[Input { name: "once.s", bytes: src.as_bytes() }])
        .err()
        .expect("the fixture is invalid on purpose");
    assert_eq!(
        failure.diagnostics.len(),
        2,
        "`--max-errors 2` reported {} diagnostics (copies must not spend the budget):\n{}",
        failure.diagnostics.len(),
        failure.render()
    );
}

/// A valid file must not produce diagnostics, and `.equ` symbols must resolve
/// through arbitrary chains.
#[test]
fn positive_control() {
    let src = ".equ one, 1\n.equ two, one + one\n.intel_syntax noprefix\n.text\n.globl _start\n_start:\n  mov eax, two\n  ret\n";
    let out = assemble(
        &AssembleOptions {
            arch: wedge::Arch::X86_64,
            format: OutputFormat::Bin,
            ..Default::default()
        },
        &[Input { name: "ok.s", bytes: src.as_bytes() }],
    )
    .unwrap_or_else(|f| panic!("expected success:\n{}", f.render()));
    assert_eq!(out.bytes, vec![0xb8, 0x02, 0x00, 0x00, 0x00, 0xc3]);
}
