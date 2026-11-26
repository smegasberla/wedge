//! Randomized differential testing against GNU `as`.
//!
//! Each architecture has a generator that produces random but legal
//! instruction streams from the forms the encoder claims to support. Every
//! stream is assembled twice — once by GNU `as` (with `.text` extracted by
//! `objcopy`) and once by `wedge -f bin` — and the two byte streams must be
//! identical. A mismatch reports the generated source and the first differing
//! offset, and leaves the stream in the temp directory for reproduction.
//!
//! Generation is deterministic: a fixed seed always yields the same streams, so
//! a failure is reproducible. Three environment variables tune a run:
//!
//! * `WEDGE_FUZZ_SEED` — 64-bit seed (default `0x5745_4447_45`),
//! * `WEDGE_FUZZ_ITERATIONS` — streams per architecture (default 24),
//! * `WEDGE_FUZZ_STREAM_LEN` — instructions per stream (default 12).
//!
//! The reference toolchain is optional, exactly as in `tests/golden.rs`: run
//! `tools/fetch-gnu.sh` (or put a cross toolchain on `PATH`) and the comparison
//! happens, otherwise the test prints a skip notice.

use std::path::PathBuf;
use std::process::Command;

use wedge::{assemble, AssembleOptions, Arch, Input, OutputFormat};

const DEFAULT_SEED: u64 = 0x5745_4447_45;

// ---------------------------------------------------------------------------
// Deterministic PRNG (xorshift64*): no dependencies, identical on every host.
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        // Zero is a fixed point of xorshift, so never start there.
        Rng(if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }

    /// Uniform value in `lo..=hi`.
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        debug_assert!(lo <= hi);
        lo + self.below((hi - lo + 1) as u64) as i64
    }

    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len() as u64) as usize]
    }
}

// ---------------------------------------------------------------------------
// Reference toolchain discovery (same rules as tests/golden.rs).
// ---------------------------------------------------------------------------

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn cross_bin_dir() -> PathBuf {
    match std::env::var_os("WEDGE_GNU_BIN") {
        Some(dir) => PathBuf::from(dir),
        None => manifest().join("tools/gnu/usr/bin"),
    }
}

fn cross_lib_path() -> String {
    let base = match std::env::var_os("WEDGE_GNU_LIB") {
        Some(dir) => PathBuf::from(dir),
        None => manifest().join("tools/gnu/usr/lib"),
    };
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
    env: Vec<(&'static str, String)>,
    args: Vec<&'static str>,
}

fn toolchain(arch: &str) -> Option<Toolchain> {
    match arch {
        "x86_64" => Some(Toolchain {
            assembler: which("as")?,
            objcopy: which("objcopy")?,
            env: Vec::new(),
            args: Vec::new(),
        }),
        "aarch64" | "riscv64" => {
            let prefix = if arch == "aarch64" {
                "aarch64-linux-gnu-"
            } else {
                "riscv64-linux-gnu-"
            };
            let as_name = format!("{}as", prefix);
            let objcopy_name = format!("{}objcopy", prefix);
            let args = if arch == "riscv64" {
                vec!["-march=rv64gc"]
            } else {
                Vec::new()
            };

            let vendored_as = cross_bin_dir().join(&as_name);
            let vendored_objcopy = cross_bin_dir().join(&objcopy_name);
            if vendored_as.is_file() && vendored_objcopy.is_file() {
                return Some(Toolchain {
                    assembler: vendored_as,
                    objcopy: vendored_objcopy,
                    env: vec![("LD_LIBRARY_PATH", cross_lib_path())],
                    args,
                });
            }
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

// ---------------------------------------------------------------------------
// x86-64 generators (AT&T syntax).
// ---------------------------------------------------------------------------

const R64: [&str; 16] = [
    "%rax", "%rcx", "%rdx", "%rbx", "%rsp", "%rbp", "%rsi", "%rdi", "%r8", "%r9", "%r10", "%r11",
    "%r12", "%r13", "%r14", "%r15",
];
const R32: [&str; 16] = [
    "%eax", "%ecx", "%edx", "%ebx", "%esp", "%ebp", "%esi", "%edi", "%r8d", "%r9d", "%r10d",
    "%r11d", "%r12d", "%r13d", "%r14d", "%r15d",
];
/// Valid SIB index registers: everything except `%rsp`/`%r12`, which encode as
/// "no index".
const INDEX64: [&str; 14] = [
    "%rax", "%rcx", "%rdx", "%rbx", "%rbp", "%rsi", "%rdi", "%r8", "%r9", "%r10", "%r11", "%r13",
    "%r14", "%r15",
];
const XMM: [&str; 16] = [
    "%xmm0", "%xmm1", "%xmm2", "%xmm3", "%xmm4", "%xmm5", "%xmm6", "%xmm7", "%xmm8", "%xmm9",
    "%xmm10", "%xmm11", "%xmm12", "%xmm13", "%xmm14", "%xmm15",
];

fn x86_mem(rng: &mut Rng) -> String {
    let disp = match rng.below(4) {
        0 => 0,
        1 => rng.range(-128, 127),
        2 => rng.range(0, 4095),
        _ => rng.range(-4096, 4095),
    };
    let base = rng.pick(&R64);
    if rng.below(2) == 0 {
        format!("{}({})", disp, base)
    } else {
        let index = rng.pick(&INDEX64);
        let scale = rng.pick(&[1u64, 2, 4, 8]);
        format!("{}({},{},{})", disp, base, index, scale)
    }
}

fn x86_line(rng: &mut Rng) -> String {
    match rng.below(30) {
        0 => format!("movq ${}, {}", rng.range(-1 << 30, (1 << 30) - 1), rng.pick(&R64)),
        1 => format!("movl {}, {}", rng.pick(&R32), rng.pick(&R32)),
        2 => format!("movq {}, {}", rng.pick(&R64), rng.pick(&R64)),
        3 => format!("addq {}, {}", rng.pick(&R64), rng.pick(&R64)),
        4 => format!("addq ${}, {}", rng.range(-128, 127), rng.pick(&R64)),
        5 => format!("subq ${}, {}", rng.range(-128, 127), rng.pick(&R64)),
        6 => format!("andq ${}, {}", rng.range(-128, 127), rng.pick(&R64)),
        7 => format!("orq {}, {}", rng.pick(&R64), rng.pick(&R64)),
        8 => format!("xorq {}, {}", rng.pick(&R64), rng.pick(&R64)),
        9 => format!("cmpq ${}, {}", rng.range(-128, 127), rng.pick(&R64)),
        10 => format!("testq {}, {}", rng.pick(&R64), rng.pick(&R64)),
        11 => format!("testl ${}, {}", rng.range(-1 << 20, (1 << 20) - 1), rng.pick(&R32)),
        12 => format!("leaq {}, {}", x86_mem(rng), rng.pick(&R64)),
        13 => format!("movq {}, {}", x86_mem(rng), rng.pick(&R64)),
        14 => format!("movq {}, {}", rng.pick(&R64), x86_mem(rng)),
        15 => format!("movl {}, {}", x86_mem(rng), rng.pick(&R32)),
        16 => format!("movl {}, {}", rng.pick(&R32), x86_mem(rng)),
        17 => format!("pushq {}", rng.pick(&R64)),
        18 => format!("popq {}", rng.pick(&R64)),
        19 => format!("incq {}", rng.pick(&R64)),
        20 => format!("decq {}", rng.pick(&R64)),
        21 => format!("negq {}", rng.pick(&R64)),
        22 => format!("notl {}", rng.pick(&R32)),
        23 => format!("imulq {}, {}", rng.pick(&R64), rng.pick(&R64)),
        24 => format!(
            "imulq ${}, {}, {}",
            rng.range(-1 << 20, (1 << 20) - 1),
            rng.pick(&R64),
            rng.pick(&R64)
        ),
        25 => format!("shlq ${}, {}", rng.below(64), rng.pick(&R64)),
        26 => format!("sarq ${}, {}", rng.below(64), rng.pick(&R64)),
        27 => format!("movzbl {}, {}", x86_mem(rng), rng.pick(&R32)),
        28 => format!("movslq {}, {}", x86_mem(rng), rng.pick(&R64)),
        _ => x86_sse_line(rng),
    }
}

fn x86_sse_line(rng: &mut Rng) -> String {
    match rng.below(12) {
        0 => format!("movss {}, {}", rng.pick(&XMM), rng.pick(&XMM)),
        1 => format!("movsd {}, {}", rng.pick(&XMM), rng.pick(&XMM)),
        2 => format!("addsd {}, {}", rng.pick(&XMM), rng.pick(&XMM)),
        3 => format!("mulss {}, {}", rng.pick(&XMM), rng.pick(&XMM)),
        4 => format!("divsd {}, {}", rng.pick(&XMM), rng.pick(&XMM)),
        5 => format!("sqrtss {}, {}", rng.pick(&XMM), rng.pick(&XMM)),
        6 => format!("xorps {}, {}", rng.pick(&XMM), rng.pick(&XMM)),
        7 => format!("paddd {}, {}", rng.pick(&XMM), rng.pick(&XMM)),
        8 => format!("ucomisd {}, {}", rng.pick(&XMM), rng.pick(&XMM)),
        9 => format!("cvtsi2sd {}, {}", rng.pick(&R32), rng.pick(&XMM)),
        10 => format!("cvttsd2si {}, {}", rng.pick(&XMM), rng.pick(&R64)),
        _ => format!("addsd {}, {}", x86_mem(rng), rng.pick(&XMM)),
    }
}

fn x86_stream(rng: &mut Rng, len: usize) -> String {
    let mut out = String::from(".text\n");
    for _ in 0..len {
        out.push_str("  ");
        out.push_str(&x86_line(rng));
        out.push('\n');
    }
    out
}

// ---------------------------------------------------------------------------
// AArch64 generators.
// ---------------------------------------------------------------------------

const LOGICAL64: [&str; 8] = [
    "#0xff",
    "#0xffff",
    "#0x1",
    "#0x0f0f0f0f0f0f0f0f",
    "#0xff00ff00ff00ff00",
    "#0x5555555555555555",
    "#0x8000000000000000",
    "#0xffff0000ffff0000",
];
const LOGICAL32: [&str; 5] = [
    "#0xff",
    "#0xffff",
    "#0xff00ff00",
    "#0x55555555",
    "#0x80000000",
];
const MOV_IMM64: [&str; 8] = [
    "#0", "#1", "#-1", "#0xff", "#0x1234", "#0x7fff", "#0x5555555555555555", "#0x7fffffff",
];
const MOV_IMM32: [&str; 6] = ["#0", "#1", "#-1", "#0xff", "#0x1234", "#0x5555"];

/// `(mnemonic, legal arrangements)` for the three-register NEON forms.
const NEON3: [(&str, &[&str]); 14] = [
    ("add", &["8b", "16b", "4h", "8h", "2s", "4s", "2d"]),
    ("sub", &["8b", "16b", "4h", "8h", "2s", "4s", "2d"]),
    ("mul", &["8b", "16b", "4h", "8h", "2s", "4s"]),
    ("and", &["8b", "16b"]),
    ("orr", &["8b", "16b"]),
    ("eor", &["8b", "16b"]),
    ("fadd", &["2s", "4s", "2d"]),
    ("fsub", &["2s", "4s", "2d"]),
    ("fmul", &["2s", "4s", "2d"]),
    ("fdiv", &["2s", "4s", "2d"]),
    ("fmax", &["2s", "4s", "2d"]),
    ("fmin", &["2s", "4s", "2d"]),
    ("fabs", &["2s", "4s", "2d"]),
    ("fneg", &["2s", "4s", "2d"]),
];

fn a64_x(rng: &mut Rng) -> String {
    format!("x{}", rng.below(29))
}

fn a64_w(rng: &mut Rng) -> String {
    format!("w{}", rng.below(29))
}

fn a64_fp(rng: &mut Rng, pfx: char) -> String {
    format!("{}{}", pfx, rng.below(32))
}

fn a64_v(rng: &mut Rng, arr: &str) -> String {
    format!("v{}.{}", rng.below(32), arr)
}

/// `[xN, #off]`, with the offset scaled for `size` bytes per element and kept
/// inside the unscaled range on the low side so both addressing forms fit.
fn a64_mem(rng: &mut Rng, size: i64) -> String {
    let slots = rng.range(-(256 / size), 31);
    format!("[{}, #{}]", a64_x(rng), slots * size)
}

fn a64_line(rng: &mut Rng) -> String {
    match rng.below(34) {
        0 => format!("add {}, {}, {}", a64_x(rng), a64_x(rng), a64_x(rng)),
        1 => format!("add {}, {}, #{}", a64_x(rng), a64_x(rng), rng.below(4096)),
        2 => format!(
            "add {}, {}, {}, lsl #{}",
            a64_x(rng),
            a64_x(rng),
            a64_x(rng),
            rng.below(64)
        ),
        3 => format!("sub {}, {}, #{}", a64_x(rng), a64_x(rng), rng.below(4096)),
        4 => format!("sub {}, {}, {}", a64_w(rng), a64_w(rng), a64_w(rng)),
        5 => format!("adds {}, {}, {}", a64_x(rng), a64_x(rng), a64_x(rng)),
        6 => format!("subs {}, {}, #{}", a64_w(rng), a64_w(rng), rng.below(4096)),
        7 => format!("cmp {}, {}", a64_x(rng), a64_x(rng)),
        8 => format!("cmp {}, #{}", a64_w(rng), rng.below(4096)),
        9 => format!("cmn {}, {}", a64_x(rng), a64_x(rng)),
        10 => format!("and {}, {}, {}", a64_x(rng), a64_x(rng), a64_x(rng)),
        11 => format!("orr {}, {}, {}", a64_w(rng), a64_w(rng), a64_w(rng)),
        12 => format!("eor {}, {}, {}", a64_x(rng), a64_x(rng), a64_x(rng)),
        13 => format!("ands {}, {}, {}", a64_x(rng), a64_x(rng), a64_x(rng)),
        14 => format!("and {}, {}, {}", a64_x(rng), a64_x(rng), rng.pick(&LOGICAL64)),
        15 => format!("orr {}, {}, {}", a64_w(rng), a64_w(rng), rng.pick(&LOGICAL32)),
        16 => format!("tst {}, {}", a64_x(rng), rng.pick(&LOGICAL64)),
        17 => format!("mov {}, {}", a64_x(rng), a64_x(rng)),
        18 => format!("mov {}, {}", a64_w(rng), rng.pick(&MOV_IMM32)),
        19 => format!("mov {}, {}", a64_x(rng), rng.pick(&MOV_IMM64)),
        20 => format!(
            "movz {}, #{}, lsl #{}",
            a64_x(rng),
            rng.below(65536),
            rng.pick(&[0u64, 16, 32, 48])
        ),
        21 => format!("movk {}, #{}, lsl #16", a64_w(rng), rng.below(65536)),
        22 => format!("movn {}, #{}", a64_x(rng), rng.below(65536)),
        23 => format!("lsl {}, {}, #{}", a64_x(rng), a64_x(rng), rng.below(64)),
        24 => format!("asr {}, {}, #{}", a64_w(rng), a64_w(rng), 1 + rng.below(31)),
        25 => format!("lsl {}, {}, {}", a64_x(rng), a64_x(rng), a64_x(rng)),
        26 => format!("neg {}, {}", a64_x(rng), a64_x(rng)),
        27 => format!("mvn {}, {}", a64_w(rng), a64_w(rng)),
        28 => format!("mul {}, {}, {}", a64_x(rng), a64_x(rng), a64_x(rng)),
        29 => format!(
            "madd {}, {}, {}, {}",
            a64_x(rng),
            a64_x(rng),
            a64_x(rng),
            a64_x(rng)
        ),
        30 => format!("sdiv {}, {}, {}", a64_w(rng), a64_w(rng), a64_w(rng)),
        31 => format!("ldr {}, {}", a64_x(rng), a64_mem(rng, 8)),
        32 => format!("str {}, {}", a64_w(rng), a64_mem(rng, 4)),
        _ => a64_line_2(rng),
    }
}

fn a64_line_2(rng: &mut Rng) -> String {
    match rng.below(24) {
        0 => format!("ldrb {}, [{}]", a64_w(rng), a64_x(rng)),
        1 => format!("strb {}, [{}]", a64_w(rng), a64_x(rng)),
        2 => format!("ldrh {}, {}", a64_w(rng), a64_mem(rng, 2)),
        3 => format!("strh {}, [{}]", a64_w(rng), a64_x(rng)),
        4 => format!("ldrsw {}, {}", a64_x(rng), a64_mem(rng, 4)),
        5 => format!("ldr {}, [{}, {}]", a64_x(rng), a64_x(rng), a64_x(rng)),
        6 => format!("stp {}, {}, [{}]", a64_x(rng), a64_x(rng), a64_x(rng)),
        7 => format!("stp {}, {}, [sp, #-16]!", a64_x(rng), a64_x(rng)),
        8 => format!("ldp {}, {}, [sp], #16", a64_x(rng), a64_x(rng)),
        9 => "b target".to_string(),
        10 => "bl target".to_string(),
        11 => "b.eq target".to_string(),
        12 => format!("cbz {}, target", a64_x(rng)),
        13 => format!("cbnz {}, target", a64_w(rng)),
        14 => format!("tbz {}, #{}, target", a64_x(rng), rng.below(64)),
        15 => format!("tbnz {}, #{}, target", a64_w(rng), rng.below(32)),
        16 => "ret".to_string(),
        17 => format!("br {}", a64_x(rng)),
        18 => format!("blr {}", a64_x(rng)),
        19 => "nop".to_string(),
        20 => format!("ldr {}, {}", a64_fp(rng, 's'), a64_mem(rng, 4)),
        21 => format!("str {}, {}", a64_fp(rng, 'd'), a64_mem(rng, 8)),
        22 => format!("ldr {}, {}", a64_fp(rng, 'q'), a64_mem(rng, 16)),
        _ => a64_fp_line(rng),
    }
}

fn a64_fp_line(rng: &mut Rng) -> String {
    match rng.below(20) {
        0 => format!(
            "fadd {}, {}, {}",
            a64_fp(rng, 's'),
            a64_fp(rng, 's'),
            a64_fp(rng, 's')
        ),
        1 => format!(
            "fadd {}, {}, {}",
            a64_fp(rng, 'd'),
            a64_fp(rng, 'd'),
            a64_fp(rng, 'd')
        ),
        2 => format!(
            "fsub {}, {}, {}",
            a64_fp(rng, 'd'),
            a64_fp(rng, 'd'),
            a64_fp(rng, 'd')
        ),
        3 => format!(
            "fmul {}, {}, {}",
            a64_fp(rng, 's'),
            a64_fp(rng, 's'),
            a64_fp(rng, 's')
        ),
        4 => format!(
            "fdiv {}, {}, {}",
            a64_fp(rng, 'd'),
            a64_fp(rng, 'd'),
            a64_fp(rng, 'd')
        ),
        5 => format!("fabs {}, {}", a64_fp(rng, 's'), a64_fp(rng, 's')),
        6 => format!("fneg {}, {}", a64_fp(rng, 'd'), a64_fp(rng, 'd')),
        7 => format!("fsqrt {}, {}", a64_fp(rng, 's'), a64_fp(rng, 's')),
        8 => format!("fmov {}, {}", a64_fp(rng, 's'), a64_fp(rng, 's')),
        9 => format!("fmov {}, {}", a64_fp(rng, 'd'), a64_fp(rng, 'd')),
        10 => format!("fmov {}, {}", a64_x(rng), a64_fp(rng, 'd')),
        11 => format!("fmov {}, {}", a64_fp(rng, 'd'), a64_x(rng)),
        12 => format!("fmov {}, {}", a64_w(rng), a64_fp(rng, 's')),
        13 => format!("fmov {}, {}", a64_fp(rng, 's'), a64_w(rng)),
        14 => format!("fcmp {}, {}", a64_fp(rng, 's'), a64_fp(rng, 's')),
        15 => format!("fcmp {}, {}", a64_fp(rng, 'd'), a64_fp(rng, 'd')),
        16 => format!("fcmp {}, #0.0", a64_fp(rng, 's')),
        17 => format!("fcvt {}, {}", a64_fp(rng, 'd'), a64_fp(rng, 's')),
        18 => format!("scvtf {}, {}", a64_fp(rng, 'd'), a64_x(rng)),
        _ => format!("fcvtzs {}, {}", a64_x(rng), a64_fp(rng, 'd')),
    }
}

fn a64_neon_line(rng: &mut Rng) -> String {
    let (mnemonic, arrangements) = rng.pick(&NEON3);
    let arr = rng.pick(arrangements);
    let a = a64_v(rng, arr);
    let b = a64_v(rng, arr);
    if *mnemonic == "fabs" || *mnemonic == "fneg" {
        format!("{} {}, {}", mnemonic, a, b)
    } else {
        let c = a64_v(rng, arr);
        format!("{} {}, {}, {}", mnemonic, a, b, c)
    }
}

fn a64_stream(rng: &mut Rng, len: usize) -> String {
    let mut out = String::from(".text\n");
    for _ in 0..len {
        let line = if rng.below(8) == 0 {
            a64_neon_line(rng)
        } else {
            a64_line(rng)
        };
        out.push_str("  ");
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str("target:\n  ret\n");
    out
}

// ---------------------------------------------------------------------------
// RISC-V generators (RV64GC, compression enabled).
// ---------------------------------------------------------------------------

const LI_IMM: [i64; 10] = [
    0, 1, -1, 2047, -2048, 0x7ff, 0x800, 0x1234_5678, 0x1000, 12345,
];

fn rv_x(rng: &mut Rng) -> String {
    format!("x{}", rng.below(32))
}

fn rv_f(rng: &mut Rng) -> String {
    format!("f{}", rng.below(32))
}

fn rv_mem(rng: &mut Rng, size: i64) -> String {
    format!("{}({})", rng.range(-32, 63) * size, rv_x(rng))
}

fn rv_line(rng: &mut Rng) -> String {
    match rng.below(34) {
        0 => format!("addi {}, {}, {}", rv_x(rng), rv_x(rng), rng.range(-2048, 2047)),
        1 => format!("add {}, {}, {}", rv_x(rng), rv_x(rng), rv_x(rng)),
        2 => format!("sub {}, {}, {}", rv_x(rng), rv_x(rng), rv_x(rng)),
        3 => format!("sll {}, {}, {}", rv_x(rng), rv_x(rng), rv_x(rng)),
        4 => format!("sltu {}, {}, {}", rv_x(rng), rv_x(rng), rv_x(rng)),
        5 => format!("xor {}, {}, {}", rv_x(rng), rv_x(rng), rv_x(rng)),
        6 => format!("srl {}, {}, {}", rv_x(rng), rv_x(rng), rv_x(rng)),
        7 => format!("sra {}, {}, {}", rv_x(rng), rv_x(rng), rv_x(rng)),
        8 => format!("or {}, {}, {}", rv_x(rng), rv_x(rng), rv_x(rng)),
        9 => format!("and {}, {}, {}", rv_x(rng), rv_x(rng), rv_x(rng)),
        10 => format!("slti {}, {}, {}", rv_x(rng), rv_x(rng), rng.range(-2048, 2047)),
        11 => format!("xori {}, {}, {}", rv_x(rng), rv_x(rng), rng.range(-2048, 2047)),
        12 => format!("andi {}, {}, {}", rv_x(rng), rv_x(rng), rng.range(-2048, 2047)),
        13 => format!("slli {}, {}, {}", rv_x(rng), rv_x(rng), rng.below(64)),
        14 => format!("srli {}, {}, {}", rv_x(rng), rv_x(rng), rng.below(64)),
        15 => format!("srai {}, {}, {}", rv_x(rng), rv_x(rng), rng.below(64)),
        16 => format!("addw {}, {}, {}", rv_x(rng), rv_x(rng), rv_x(rng)),
        17 => format!("subw {}, {}, {}", rv_x(rng), rv_x(rng), rv_x(rng)),
        18 => format!("addiw {}, {}, {}", rv_x(rng), rv_x(rng), rng.range(-2048, 2047)),
        19 => format!("mul {}, {}, {}", rv_x(rng), rv_x(rng), rv_x(rng)),
        20 => format!("divu {}, {}, {}", rv_x(rng), rv_x(rng), rv_x(rng)),
        21 => format!("remw {}, {}, {}", rv_x(rng), rv_x(rng), rv_x(rng)),
        22 => format!("lw {}, {}", rv_x(rng), rv_mem(rng, 4)),
        23 => format!("ld {}, {}", rv_x(rng), rv_mem(rng, 8)),
        24 => format!("lbu {}, {}", rv_x(rng), rv_mem(rng, 1)),
        25 => format!("sd {}, {}", rv_x(rng), rv_mem(rng, 8)),
        26 => format!("sw {}, {}", rv_x(rng), rv_mem(rng, 4)),
        27 => format!("sh {}, {}", rv_x(rng), rv_mem(rng, 2)),
        28 => format!("beq {}, {}, target", rv_x(rng), rv_x(rng)),
        29 => format!("bne {}, {}, target", rv_x(rng), rv_x(rng)),
        30 => format!("blt {}, {}, target", rv_x(rng), rv_x(rng)),
        31 => format!("bgeu {}, {}, target", rv_x(rng), rv_x(rng)),
        32 => format!("jal {}, target", rv_x(rng)),
        _ => rv_line_2(rng),
    }
}

fn rv_line_2(rng: &mut Rng) -> String {
    match rng.below(24) {
        0 => "j target".to_string(),
        1 => format!("jalr {}", rv_x(rng)),
        2 => format!("jalr {}, {}({})", rv_x(rng), rng.range(-2048, 2047), rv_x(rng)),
        3 => format!("jr {}", rv_x(rng)),
        4 => "ret".to_string(),
        5 => "nop".to_string(),
        6 => format!("li {}, {}", rv_x(rng), rng.pick(&LI_IMM)),
        7 => format!("lui {}, {}", rv_x(rng), rng.below(0x10_0000)),
        8 => format!("auipc {}, {}", rv_x(rng), rng.below(0x10_0000)),
        9 => format!("mv {}, {}", rv_x(rng), rv_x(rng)),
        10 => format!("not {}, {}", rv_x(rng), rv_x(rng)),
        11 => format!("neg {}, {}", rv_x(rng), rv_x(rng)),
        12 => format!("negw {}, {}", rv_x(rng), rv_x(rng)),
        13 => format!("sext.w {}, {}", rv_x(rng), rv_x(rng)),
        14 => format!("seqz {}, {}", rv_x(rng), rv_x(rng)),
        15 => format!("sltz {}, {}", rv_x(rng), rv_x(rng)),
        16 => format!("csrr {}, 0x300", rv_x(rng)),
        17 => format!("csrw 0x300, {}", rv_x(rng)),
        18 => format!("beqz {}, target", rv_x(rng)),
        19 => format!("bnez {}, target", rv_x(rng)),
        20 => format!("flw {}, {}", rv_f(rng), rv_mem(rng, 4)),
        21 => format!("fld {}, {}", rv_f(rng), rv_mem(rng, 8)),
        22 => format!("fsd {}, {}", rv_f(rng), rv_mem(rng, 8)),
        _ => rv_fp_line(rng),
    }
}

fn rv_fp_line(rng: &mut Rng) -> String {
    match rng.below(18) {
        0 => format!("fadd.s {}, {}, {}", rv_f(rng), rv_f(rng), rv_f(rng)),
        1 => format!("fadd.d {}, {}, {}", rv_f(rng), rv_f(rng), rv_f(rng)),
        2 => format!("fsub.d {}, {}, {}", rv_f(rng), rv_f(rng), rv_f(rng)),
        3 => format!("fmul.s {}, {}, {}", rv_f(rng), rv_f(rng), rv_f(rng)),
        4 => format!("fdiv.d {}, {}, {}", rv_f(rng), rv_f(rng), rv_f(rng)),
        5 => format!("fsqrt.s {}, {}", rv_f(rng), rv_f(rng)),
        6 => format!("fsgnj.d {}, {}, {}", rv_f(rng), rv_f(rng), rv_f(rng)),
        7 => format!("fmin.s {}, {}, {}", rv_f(rng), rv_f(rng), rv_f(rng)),
        8 => format!("fmax.d {}, {}, {}", rv_f(rng), rv_f(rng), rv_f(rng)),
        9 => format!("feq.s {}, {}, {}", rv_x(rng), rv_f(rng), rv_f(rng)),
        10 => format!("flt.d {}, {}, {}", rv_x(rng), rv_f(rng), rv_f(rng)),
        11 => format!("fcvt.w.s {}, {}", rv_x(rng), rv_f(rng)),
        12 => format!("fcvt.lu.d {}, {}", rv_x(rng), rv_f(rng)),
        13 => format!("fcvt.d.s {}, {}", rv_f(rng), rv_f(rng)),
        14 => format!("fmv.x.d {}, {}", rv_x(rng), rv_f(rng)),
        15 => format!("fmv.s {}, {}", rv_f(rng), rv_f(rng)),
        16 => format!("fabs.d {}, {}", rv_f(rng), rv_f(rng)),
        _ => format!("fneg.s {}, {}", rv_f(rng), rv_f(rng)),
    }
}

fn rv_stream(rng: &mut Rng, len: usize) -> String {
    let mut out = String::from(".text\n");
    for _ in 0..len {
        out.push_str("  ");
        out.push_str(&rv_line(rng));
        out.push('\n');
    }
    out.push_str("target:\n  ret\n");
    out
}

// ---------------------------------------------------------------------------
// The harness.
// ---------------------------------------------------------------------------

fn env_u64(name: &str, default: u64) -> u64 {
    match std::env::var(name) {
        Ok(v) => v
            .trim()
            .parse()
            .unwrap_or_else(|e| panic!("{}={:?} is not a number: {}", name, v, e)),
        Err(_) => default,
    }
}

fn stream_for(arch: &str, rng: &mut Rng, len: usize) -> String {
    match arch {
        "x86_64" => x86_stream(rng, len),
        "aarch64" => a64_stream(rng, len),
        "riscv64" => rv_stream(rng, len),
        other => panic!("unknown architecture {}", other),
    }
}

fn parsed_arch(arch: &str) -> Arch {
    match arch {
        "x86_64" => Arch::X86_64,
        "aarch64" => Arch::AArch64,
        _ => Arch::Riscv64,
    }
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

/// Assembles `src` with the reference assembler and returns its `.text` bytes.
fn reference_text(tc: &Toolchain, dir: &std::path::Path, src: &str) -> Result<Vec<u8>, String> {
    let asm = dir.join("stream.s");
    let obj = dir.join("stream.o");
    let bin = dir.join("stream.bin");
    std::fs::write(&asm, src).map_err(|e| format!("cannot write {}: {}", asm.display(), e))?;

    let mut cmd = Command::new(&tc.assembler);
    cmd.args(&tc.args).arg("-o").arg(&obj).arg(&asm);
    for (k, v) in &tc.env {
        cmd.env(k, v);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("cannot run {}: {}", tc.assembler.display(), e))?;
    if !out.status.success() {
        return Err(format!(
            "reference assembler rejected a generated stream (generator bug):\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    let mut cmd = Command::new(&tc.objcopy);
    cmd.arg("-O")
        .arg("binary")
        .arg("--only-section=.text")
        .arg(&obj)
        .arg(&bin);
    for (k, v) in &tc.env {
        cmd.env(k, v);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("cannot run {}: {}", tc.objcopy.display(), e))?;
    if !out.status.success() {
        return Err(format!(
            "objcopy failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    std::fs::read(&bin).map_err(|e| format!("cannot read {}: {}", bin.display(), e))
}

fn run_arch(arch: &str) {
    let iterations = env_u64("WEDGE_FUZZ_ITERATIONS", 24);
    let len = env_u64("WEDGE_FUZZ_STREAM_LEN", 12) as usize;
    let seed = env_u64("WEDGE_FUZZ_SEED", DEFAULT_SEED);

    let tc = match toolchain(arch) {
        Some(tc) => tc,
        None => {
            eprintln!(
                "SKIP: no GNU assembler for {} (run tools/fetch-gnu.sh or put a cross \
                 toolchain on PATH); {} stream(s) not compared",
                arch, iterations
            );
            return;
        }
    };

    let dir = std::env::temp_dir().join(format!("wedge-diff-{}-{}", std::process::id(), arch));
    std::fs::create_dir_all(&dir).unwrap();
    let opts = AssembleOptions {
        arch: parsed_arch(arch),
        format: OutputFormat::Bin,
        ..Default::default()
    };

    let mut compared = 0usize;
    let mut failures: Vec<String> = Vec::new();

    for i in 0..iterations {
        // Each stream gets its own seed so a failing case can be replayed with
        // WEDGE_FUZZ_SEED set to the value printed in the report.
        let stream_seed = seed.wrapping_add(i).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut rng = Rng::new(stream_seed);
        let src = stream_for(arch, &mut rng, len);

        let want = match reference_text(&tc, &dir, &src) {
            Ok(bytes) => bytes,
            Err(e) => {
                failures.push(format!(
                    "stream {} (seed {:#x}): {}\n--- source ---\n{}",
                    i, stream_seed, e, src
                ));
                continue;
            }
        };

        let got = match assemble(&opts, &[Input { name: "stream.s", bytes: src.as_bytes() }]) {
            Ok(out) => out.bytes,
            Err(f) => {
                failures.push(format!(
                    "stream {} (seed {:#x}): wedge rejected a stream GNU as accepts\n{}\n\
                     --- source ---\n{}",
                    i,
                    stream_seed,
                    f.render(),
                    src
                ));
                continue;
            }
        };

        compared += 1;
        if want != got {
            let at = want
                .iter()
                .zip(got.iter())
                .position(|(a, b)| a != b)
                .unwrap_or_else(|| want.len().min(got.len()));
            let path = dir.join(format!("failure-{}-{}.s", i, stream_seed));
            let _ = std::fs::write(&path, &src);
            failures.push(format!(
                "stream {} (seed {:#x}) differs: reference {} bytes, wedge {} bytes\n  \
                 reference: {}\n  wedge:     {}\n  saved: {}\n--- source ---\n{}",
                i,
                stream_seed,
                want.len(),
                got.len(),
                hex_context(&want, at),
                hex_context(&got, at),
                path.display(),
                src
            ));
        }
    }

    eprintln!(
        "{}: compared {} of {} generated stream(s), {} instruction(s) per stream",
        arch, compared, iterations, len
    );
    assert!(
        failures.is_empty(),
        "{} differential failure(s) for {} (reproduce with WEDGE_FUZZ_SEED=<seed>):\n\n{}",
        failures.len(),
        arch,
        failures.join("\n\n")
    );
}

#[test]
fn differential_x86_64() {
    run_arch("x86_64");
}

#[test]
fn differential_aarch64() {
    run_arch("aarch64");
}

#[test]
fn differential_riscv64() {
    run_arch("riscv64");
}

/// The generators must be deterministic and must not emit an empty stream, so a
/// reported seed always reproduces the same source.
#[test]
fn generators_are_deterministic() {
    for arch in ["x86_64", "aarch64", "riscv64"] {
        let first = stream_for(arch, &mut Rng::new(12345), 8);
        let second = stream_for(arch, &mut Rng::new(12345), 8);
        assert_eq!(first, second, "{} generator is not deterministic", arch);
        assert!(first.lines().count() > 8, "{} generator produced nothing", arch);
    }
}
