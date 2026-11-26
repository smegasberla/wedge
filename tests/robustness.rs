//! Tier C: stress and malformed-input handling.
//!
//! The rule this tier enforces is simple: for *any* byte sequence, `assemble`
//! either succeeds or returns diagnostics. It must never panic, abort, hang, or
//! grow without bound. Every call is wrapped in `catch_unwind` and timed, and the
//! whole run is bracketed by a resident-memory check.
//!
//! Note that a stack overflow is not catchable — it aborts the process — so those
//! inputs are also a hard gate: the suite fails if the harness ever dies.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::{Duration, Instant};

use wedge::{assemble, AssembleOptions, Arch, Input, OutputFormat};

const TIME_BUDGET: Duration = Duration::from_secs(10);
const MEMORY_BUDGET: u64 = 512 << 20;

fn opts(arch: Arch, format: OutputFormat) -> AssembleOptions {
    AssembleOptions { arch, format, ..Default::default() }
}

/// Runs one input through every architecture/format combination.
fn exercise(label: &str, bytes: &[u8], failures: &mut Vec<String>) {
    for (arch, name) in [
        (Arch::X86_64, "x86_64"),
        (Arch::AArch64, "aarch64"),
        (Arch::Riscv64, "riscv64"),
    ] {
        for format in [OutputFormat::Elf, OutputFormat::Bin] {
            let start = Instant::now();
            let result = catch_unwind(AssertUnwindSafe(|| {
                assemble(&opts(arch, format), &[Input { name: "input.s", bytes }])
            }));
            let elapsed = start.elapsed();
            if result.is_err() {
                failures.push(format!("{} ({}, {:?}): panicked", label, name, format));
            }
            if elapsed > TIME_BUDGET {
                failures.push(format!(
                    "{} ({}, {:?}): took {:?}, budget is {:?}",
                    label, name, format, elapsed, TIME_BUDGET
                ));
            }
        }
    }
}

fn resident_bytes() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = text.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * 4096)
}

/// A tiny deterministic PRNG so failures reproduce exactly.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn seed_programs() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "x86",
            ".intel_syntax noprefix\n.text\n.globl _start\n_start:\n  push rbp\n  mov rbp, rsp\n  mov eax, [rip+val]\n  add eax, 1\n  jne _start\n  pop rbp\n  ret\n.data\nval:\n  .long 7\n",
        ),
        (
            "aarch64",
            ".text\n.globl _start\n_start:\n  stp x29, x30, [sp, #-16]!\n  mov x0, #1\n  add x1, x0, x2, lsl #3\n  b _start\n  ldp x29, x30, [sp], #16\n  ret\n",
        ),
        (
            "riscv",
            ".option norvc\n.text\n.globl _start\n_start:\n  addi sp, sp, -16\n  sd ra, 8(sp)\n  call func\n  c.li a0, 3\n  c.addi a0, 1\n  jal _start\n  ld ra, 8(sp)\n  ret\nfunc:\n  li a0, 0x1234\n  ret\n",
        ),
        (
            "macro",
            ".macro pair a, b\n  mov eax, \\a\n  mov ebx, \\b\n.endm\n.equ k, 3\n.text\n  pair 1, k\n  .rept 3\n  nop\n  .endr\n",
        ),
    ]
}

#[test]
fn pathological_inputs_never_panic() {
    let mut failures = Vec::new();

    let deep_parens = {
        let mut s = String::from(".text\n.word ");
        s.push_str(&"(".repeat(100_000));
        s.push('1');
        s.push_str(&")".repeat(100_000));
        s.push('\n');
        s
    };
    let long_chain = {
        let mut s = String::from(".intel_syntax noprefix\n.text\nmov eax, ");
        for _ in 0..200_000 {
            s.push_str("1+");
        }
        s.push_str("1\n");
        s
    };
    let long_line = {
        let mut s = String::from(".text\n");
        s.push_str(&" ".repeat(4 << 20));
        s.push_str("mov eax, 1\n");
        s
    };
    let macro_chain = {
        let mut s = String::from(".macro m0\n nop\n.endm\n");
        for i in 1..80 {
            s.push_str(&format!(".macro m{}\n m{}\n.endm\n", i, i - 1));
        }
        s.push_str(".text\n m79\n");
        s
    };
    let mut cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", Vec::new()),
        ("nul_bytes", vec![0, 0, 0, 0]),
        ("bad_utf8", b".text\n\xff\xfe\x00mov eax, 1\n".to_vec()),
        ("deep_parens", deep_parens.into_bytes()),
        ("long_chain", long_chain.into_bytes()),
        ("long_line", long_line.into_bytes()),
        ("macro_chain", macro_chain.into_bytes()),
        (
            "macro_recursion",
            b".macro rec x\n rec \\x\n.endm\n.text\n rec 1\n".to_vec(),
        ),
        (
            "circular_equ",
            b".equ a, b\n.equ b, c\n.equ c, a\n.text\n.word a\n".to_vec(),
        ),
        (
            "rept_bomb",
            b".text\n.rept 100000000\n nop\n.endr\n".to_vec(),
        ),
        ("space_bomb", b".text\n.space 0x100000000\n".to_vec()),
        ("org_backwards", b".text\nnop\n.org 0\nnop\n".to_vec()),
        (
            "unterminated_string",
            b".intel_syntax noprefix\n.text\n.ascii \"abc\n".to_vec(),
        ),
        ("label_at_eof", b".text\nfoo:".to_vec()),
        ("only_directive", b".text".to_vec()),
        ("stray_bracket", b".text\nmov eax, [\n".to_vec()),
        ("stray_brace", b".text\nldr x0, {x1\n".to_vec()),
        (
            "unclosed_macro",
            b".macro x\n nop\n.text\n x\n".to_vec(),
        ),
        (
            "null_in_middle",
            b".text\nmo\x00v eax, 1\n".to_vec(),
        ),
        ("huge_number", b".text\n.word 99999999999999999999999999999999\n".to_vec()),
    ];

    // Heavily truncated files: every prefix of a valid program.
    for (name, seed) in seed_programs() {
        let bytes = seed.as_bytes();
        let step = (bytes.len() / 24).max(1);
        let mut cut = 0;
        while cut <= bytes.len() {
            cases.push(("truncated", bytes[..cut].to_vec()));
            cut += step;
        }
        let _ = name;
    }

    for (label, bytes) in &cases {
        exercise(label, bytes, &mut failures);
    }

    assert!(
        failures.is_empty(),
        "{} pathological input(s) misbehaved:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Random ASCII programs, biased towards assembler syntax.
#[test]
fn random_ascii_programs_never_panic() {
    let mut failures = Vec::new();
    let alphabet: &[u8] =
        b"mov eax,1+-*/()[]{}.#:@%$'\"\\\n\t nop jmp 0x1 ldr str x0 a0 .text .data .equ .macro .endm r1";
    let mut rng = Rng(0x5EED_1234_ABCD_0001);
    for case in 0..300 {
        let len = 1 + rng.below(400);
        let mut bytes = Vec::with_capacity(len);
        for _ in 0..len {
            bytes.push(alphabet[rng.below(alphabet.len())]);
        }
        exercise(&format!("random_ascii_{}", case), &bytes, &mut failures);
    }
    assert!(
        failures.is_empty(),
        "{} random program(s) misbehaved:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Byte-level mutations of valid programs.
#[test]
fn mutated_programs_never_panic() {
    let mut failures = Vec::new();
    let mut rng = Rng(0xDEAD_BEEF_0BAD_F00D);
    for (name, seed) in seed_programs() {
        let base = seed.as_bytes();
        for case in 0..120 {
            let mut bytes = base.to_vec();
            let mutations = 1 + rng.below(6);
            for _ in 0..mutations {
                if bytes.is_empty() {
                    break;
                }
                let at = rng.below(bytes.len());
                match rng.below(3) {
                    0 => bytes[at] = rng.next() as u8,
                    1 => {
                        bytes.remove(at);
                    }
                    _ => bytes.insert(at, rng.next() as u8),
                }
            }
            exercise(&format!("mutated_{}_{}", name, case), &bytes, &mut failures);
        }
    }
    assert!(
        failures.is_empty(),
        "{} mutated program(s) misbehaved:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Memory must not grow across thousands of assemblies, and repeated runs of the
/// same input must be byte-identical.
#[test]
fn no_memory_growth_and_deterministic_output() {
    let before = match resident_bytes() {
        Some(v) => v,
        None => {
            eprintln!("SKIP: /proc/self/statm is unavailable on this platform");
            return;
        }
    };
    let src = ".intel_syntax noprefix\n.text\n.globl _start\n_start:\n  mov eax, 1\n  add eax, 2\n  ret\n";
    let mut first: Option<Vec<u8>> = None;
    for _ in 0..2000 {
        let out = assemble(
            &opts(Arch::X86_64, OutputFormat::Elf),
            &[Input { name: "x.s", bytes: src.as_bytes() }],
        )
        .expect("valid input must assemble");
        match &first {
            None => first = Some(out.bytes.clone()),
            Some(f) => assert_eq!(f, &out.bytes, "output is not deterministic"),
        }
    }
    let after = resident_bytes().unwrap_or(before);
    let growth = after.saturating_sub(before);
    assert!(
        growth < MEMORY_BUDGET,
        "resident memory grew by {} bytes over 2000 assemblies (budget {} bytes)",
        growth,
        MEMORY_BUDGET
    );
}

/// Limits must be honoured rather than worked around.
#[test]
fn limits_produce_diagnostics_not_crashes() {
    use wedge::Limits;
    let mut limits = Limits::default();
    limits.max_errors = 1;
    limits.max_expr_depth = 8;
    limits.max_output_bytes = 1 << 20;
    let opts = AssembleOptions {
        arch: Arch::X86_64,
        format: OutputFormat::Bin,
        limits,
        ..Default::default()
    };
    // Depth limit: ten nested groups against a limit of eight.
    let deep = ".text\n.word ((((((((((1))))))))))\n";
    let failure = assemble(&opts, &[Input { name: "deep.s", bytes: deep.as_bytes() }])
        .err()
        .expect("the depth limit must reject this expression");
    assert!(failure.codes().len() == 1, "max_errors=1 must cap the list");
    // Output limit.
    let big = ".text\n.space 0x200000\n";
    let failure = assemble(&opts, &[Input { name: "big.s", bytes: big.as_bytes() }])
        .err()
        .expect("the output limit must reject .space");
    assert!(failure.has_code("E5002"), "expected E5002, got {:?}", failure.codes());
    // Input limit.
    let huge = vec![b' '; 65 << 20];
    let failure = assemble(
        &opts,
        &[Input { name: "huge.s", bytes: &huge }],
    )
    .err()
    .expect("the input limit must reject oversized input");
    assert!(failure.has_code("E5002"), "expected E5002, got {:?}", failure.codes());
}
