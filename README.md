<p align="center">
  <img src="assets/logo.svg" alt="wedge" width="132">
</p>

<p align="center">
  <b>A modular assembler for x86-64, AArch64 and RISC-V that emits the same bytes as GNU&nbsp;<code>as</code>.</b>
</p>

<p align="center">
  <a href="#install"><img alt="Rust 1.75+" src="https://img.shields.io/badge/rust-1.75%2B-orange?logo=rust&logoColor=white"></a>
  <a href="#license"><img alt="License" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue"></a>
  <img alt="Architectures" src="https://img.shields.io/badge/arch-x86--64%20%7C%20aarch64%20%7C%20riscv64-informational">
  <img alt="Dependencies" src="https://img.shields.io/badge/dependencies-none-success">
  <img alt="unsafe" src="https://img.shields.io/badge/unsafe-forbidden-success">
</p>

---

## Why

Most assemblers are correct in the common case and quietly wrong at the edges:
a compressed RISC-V instruction that folds the wrong operand, an AArch64 `ldr`
that should have been a `ldur`, a `cbz` that sets the wrong width bit. Those
bugs are invisible in a disassembly listing and expensive in the field.

`wedge` is built against a single acceptance bar: **its output must be
byte-for-byte identical to GNU `as`**, and that bar is enforced by three
independent test suites — golden fixtures, negative diagnostic fixtures, and a
randomised differential harness that assembles generated instruction streams
with both tools and compares the bytes.

It also aims to be boring in the good way: no dependencies, no `unsafe`, no
network access, and every input size, nesting depth and error count bounded by
an explicit limit. Malformed input produces a diagnostic, never a panic.

## Install

`wedge` is a single static binary with no runtime dependencies. The install
scripts build it with Cargo from a source tarball and put it on your `PATH`.
You can run them straight from the network with `curl` or `irm`, or from a
clone if you already have one.

Both routes need a Rust toolchain (1.75 or newer, [rustup](https://rustup.rs))
and nothing else: there are no dependencies to fetch and no system libraries to
match.

### Linux and macOS: `curl`

```sh
curl -fsSL https://raw.githubusercontent.com/smegasberla/wedge/master/install.sh | sh
```

This downloads the current source into a temporary directory, builds the release
binary, installs it to `~/.local/bin/wedge`, and deletes the temporary tree.
Arguments are passed after `sh -s --`:

```sh
# into /usr/local/bin (may need sudo)
curl -fsSL https://raw.githubusercontent.com/smegasberla/wedge/master/install.sh | sudo sh -s -- --system

# into a directory of your choosing
curl -fsSL https://raw.githubusercontent.com/smegasberla/wedge/master/install.sh | sh -s -- --prefix "$HOME/opt"
```

Removing it again needs no download of the source, only the uninstall script:

```sh
curl -fsSL https://raw.githubusercontent.com/smegasberla/wedge/master/uninstall.sh | sh
curl -fsSL https://raw.githubusercontent.com/smegasberla/wedge/master/uninstall.sh | sudo sh -s -- --system
```

If you would rather read the scripts before running them, fetch them first and
compare against the copies in this repository:

```sh
curl -fsSL -o install.sh https://raw.githubusercontent.com/smegasberla/wedge/master/install.sh
sh install.sh
```

### Windows: `irm`

```powershell
irm https://raw.githubusercontent.com/smegasberla/wedge/master/install.ps1 | iex
```

This downloads the current source to a temporary directory, builds the release
binary, installs it to `%LOCALAPPDATA%\Programs\wedge`, adds that directory to
your user `PATH`, prints the installed version, and cleans up. Open a new
terminal afterwards so the updated `PATH` is picked up.

To pass options, fetch the script and dot-source it with parameters:

```powershell
irm https://raw.githubusercontent.com/smegasberla/wedge/master/install.ps1 -OutFile "$env:TEMP\install.ps1"
& "$env:TEMP\install.ps1" -Prefix C:\Tools\wedge -NoPath
```

Uninstalling is the same shape:

```powershell
irm https://raw.githubusercontent.com/smegasberla/wedge/master/uninstall.ps1 | iex
```

### From a clone

```sh
./install.sh            # installs to ~/.local/bin/wedge
./install.sh --system   # installs to /usr/local/bin (may need sudo)
```

| Option | Meaning |
| --- | --- |
| `--prefix DIR` | Install into `DIR/bin` (default `$HOME/.local`) |
| `--system` | Shortcut for `--prefix /usr/local` |
| `-h`, `--help` | Show usage |

If the install directory is not on your `PATH`, the script prints the exact
`export` line to add to your shell profile.

To remove it again:

```sh
./uninstall.sh            # removes ~/.local/bin/wedge
./uninstall.sh --system   # removes /usr/local/bin/wedge
```

On Windows, from a clone:

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

```powershell
# custom location, leave PATH alone
.\install.ps1 -Prefix C:\Tools\wedge -NoPath

# uninstall
.\uninstall.ps1
.\uninstall.ps1 -KeepPath   # remove the binary but keep the PATH entry
```

### Without the scripts

```sh
cargo build --release
./target/release/wedge --help
```

**Requirements:** Rust 1.75 or newer. There is nothing else to install — the
crate has no dependencies, and the reference toolchains used by the tests are
optional.

## Usage

```
wedge [OPTIONS] <INPUT>...

  -o, --output <FILE>      Output file (default: <input stem>.o or .bin)
  -a, --arch <ARCH>        x86_64 | aarch64 | riscv64        [default: x86_64]
  -f, --format <FMT>       elf | bin                         [default: elf]
      --syntax <SYNTAX>    att | intel (x86 default: att)
      --max-errors <N>     Stop after N diagnostics          [default: 20]
      --max-depth <N>      Max expression/macro nesting      [default: 256/64]
  -v, --verbose            Print a summary of the output object
  -V, --version            Print version and exit
  -h, --help               Print this help and exit
```

**Exit status:** `0` success · `1` the input contained errors · `2` invalid
command line usage · `70` internal error (a bug in `wedge`).

### Example

```asm
    .intel_syntax noprefix
    .text
    .globl _start
_start:
    mov eax, 60        # __NR_exit
    xor edi, edi
    syscall
```

```console
$ wedge --syntax intel -f bin exit.s -o exit.bin
$ od -An -tx1 exit.bin
 b8 3c 00 00 00 31 ff 0f 05
```

ELF objects are the default, so the same source can be handed to a linker:

```sh
wedge -a aarch64 entry.s -o entry.o      # relocatable ELF64
wedge -a riscv64 -f bin entry.s -o entry.bin
```

## Supported input

### Directives

| Group | Directives |
| --- | --- |
| Sections | `.text`, `.data`, `.section`, `.pushsection` |
| Symbols | `.globl` / `.global`, `.weak`, `.local`, `.hidden`, `.protected`, `.type`, `.size` |
| Constants | `.equ`, `.set`, `.equiv` |
| Data | `.byte`, `.short` / `.hword` / `.2byte`, `.word` / `.4byte`, `.long` / `.int`, `.quad` / `.dword` / `.8byte` |
| Strings | `.ascii`, `.asciz`, `.string` |
| Space | `.space`, `.skip`, `.zero`, `.org` |
| Alignment | `.align`, `.p2align`, `.balign`, `.p2alignw`, `.p2alignl` |
| Macros | `.macro`, `.endm`, `.endr` |
| Syntax | `.intel_syntax noprefix`, `.att_syntax` |
| RISC-V | `.option rvc`, `.option norvc` |
| Compatibility | `.file`, `.ident`, `.loc`, `.arch`, `.cpu`, `.machine`, `.arch_extension` |

Alignment follows GNU `as` exactly, including the architecture-specific meaning
of `.align` (power-of-two on AArch64 and RISC-V, byte count on x86-64) and the
padding value used to fill the gap.

### Architectures

| Architecture | Baseline | Notes |
| --- | --- | --- |
| `x86_64` | Integer, control flow, SSE/SSE2 (scalar and packed) | AT&T and Intel syntax, both selectable per file. No AVX/AVX-512. |
| `aarch64` | A64 integer, branches, bitfield and shift forms, scaled and unscaled loads/stores, scalar FP, element-wise Advanced SIMD | `ldr`/`str` fall back to `LDUR`/`STUR` where the offset needs it. No `movi`, `dup`, `ld1`/`st1`, by-element or long/wide narrowing forms. |
| `riscv64` | RV64GC: `I`, `M`, `A`, `F`, `D` and `C` compression, with pseudo-instructions (`li`, `la`, `mv`, `j`, `ret`, …) | Compressed forms are chosen by the same rules GNU `as` uses. RV64C has no `c.flw`/`c.fsw`, and neither does `wedge`. |

Raw output (`-f bin`) concatenates allocated sections in link order, so byte
comparisons against `objcopy -O binary` are meaningful.

## Diagnostics

Errors are reported with a file, line, column, a stable code, and a source
snippet:

```console
$ wedge main.s
main.s:3:5: error[E2001]: unknown x86-64 mnemonic `frobnicate`
  |
3 |     frobnicate rax, rbx
  |     ^^^^^^^^^^^^^^^^^^^
```

Diagnostic output goes to stderr; the exit status distinguishes source errors
(`1`) from usage errors (`2`) and internal errors (`70`).

## Testing

```sh
cargo test            # everything: golden, negative, robustness, differential
cargo test --release
```

| Suite | What it pins |
| --- | --- |
| `tests/golden.rs` | Fixed corpora under `tests/corpus/` assembled on all three architectures and compared byte-for-byte against GNU `as` + `objcopy` |
| `tests/negative.rs` | Failing inputs must produce the expected diagnostic codes at the expected lines |
| `tests/robustness.rs` | Truncated, adversarial and pathological inputs must error out, never panic or hang |
| `tests/differential.rs` | Randomised instruction streams generated per architecture, assembled by `wedge` and GNU `as`, compared byte-for-byte |

The reference toolchains are optional. `tools/fetch-gnu.sh` downloads the
`aarch64-linux-gnu` and `riscv64-linux-gnu` binutils into `tools/gnu/` (ignored
by Git) on Debian/Ubuntu; otherwise the suites look for cross tools on `PATH`
and, when none is found, skip the reference comparison instead of failing.

The differential harness is deterministic and tunable:

```sh
WEDGE_FUZZ_SEED=7 WEDGE_FUZZ_ITERATIONS=200 WEDGE_FUZZ_STREAM_LEN=24 \
  cargo test --release --test differential
```

Every mismatch is reported with its seed, the generated source, and the offset
of the first differing byte, so a failure can be reproduced as a one-line case.

## Design

```text
bytes ──► SourceMap ──► lexer ──► parser ──► macro expansion
                                     │
                                     ▼
                             reference collection
                                     │
                                     ▼
             place (1..N passes, relaxation) ──► emit ──► ELF64 / raw
```

| Module | Responsibility |
| --- | --- |
| `src/lexer.rs`, `src/parser.rs` | Source to AST, directives, macros, syntax switching |
| `src/expr.rs` | Constant expressions and symbol references |
| `src/layout.rs` | Section placement, alignment, multi-pass relaxation |
| `src/elf.rs` | Relocatable ELF64 writer and raw binary writer |
| `src/target/*.rs` | Per-architecture encoders behind one `Target` trait |
| `src/diag.rs` | Span-aware diagnostics with stable codes |
| `src/limits.rs` | Input size, nesting, error-count and iteration bounds |

Adding a fourth architecture means implementing the `Target` trait — the
parser, layout, ELF writer and diagnostics are shared, not copied.

## Limits and known gaps

- **No AVX/AVX-512** on x86-64, and no x87.
- **AArch64 SIMD** covers element-wise arithmetic and a set of load/store and
  widening forms, but not the whole Advanced SIMD space (`movi`, `dup`,
  `ld1`/`st1`, by-element and long/wide narrowing forms are missing).
- **No RISC-V vector extension**; the target is RV64GC.
- **No floating-point literals** in data directives, and `fcmp` only accepts
  comparisons against zero-constant forms on AArch64.
- **No linker.** `wedge` produces relocatable objects and raw binaries.

## License

Licensed under either of

- [Apache License, Version 2.0](LICENSE-APACHE)
- [MIT license](LICENSE-MIT)

at your option. This is the same dual-licensing scheme the Rust project itself
uses: MIT is short and GPLv3-compatible, Apache 2.0 adds an explicit patent
grant. You only need to comply with one of them.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this work by you, as defined in the Apache-2.0 license, shall
be dual-licensed as above, without any additional terms or conditions.
