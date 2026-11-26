//! ELF64 relocatable object writer.
//!
//! Produces `ET_REL` files with section headers, a symbol table (section
//! symbols, then locals, then globals) and `SHT_RELA` relocation sections that
//! `ld`, `ld.lld` and `gold` accept.

use crate::layout::Artifact;
use crate::symbol::{SymState, SymbolTable};
use crate::target::{FixTarget, RelocKind, SHF_ALLOC, SHF_EXECINSTR};

const SHT_NULL: u32 = 0;
const SHT_PROGBITS: u32 = 1;
const SHT_SYMTAB: u32 = 2;
const SHT_STRTAB: u32 = 3;
const SHT_RELA: u32 = 4;
const SHT_NOBITS: u32 = 8;

const STB_LOCAL: u8 = 0;
const STB_GLOBAL: u8 = 1;
const STT_NOTYPE: u8 = 0;
const STT_OBJECT: u8 = 1;
const STT_FUNC: u8 = 2;
const STT_SECTION: u8 = 3;

const SHN_UNDEF: u16 = 0;
const SHN_ABS: u16 = 0xfff1;

struct StrTab {
    data: Vec<u8>,
}

impl StrTab {
    fn new() -> StrTab {
        StrTab { data: vec![0] }
    }

    fn add(&mut self, s: &str) -> u32 {
        if s.is_empty() {
            return 0;
        }
        let off = self.data.len() as u32;
        self.data.extend_from_slice(s.as_bytes());
        self.data.push(0);
        off
    }
}

#[derive(Clone)]
struct Shdr {
    name: u32,
    sh_type: u32,
    flags: u64,
    addr: u64,
    offset: u64,
    size: u64,
    link: u32,
    info: u32,
    addralign: u64,
    entsize: u64,
}

impl Shdr {
    fn null() -> Shdr {
        Shdr {
            name: 0,
            sh_type: SHT_NULL,
            flags: 0,
            addr: 0,
            offset: 0,
            size: 0,
            link: 0,
            info: 0,
            addralign: 0,
            entsize: 0,
        }
    }

    fn write(&self, out: &mut Vec<u8>) {
        put_u32(out, self.name);
        put_u32(out, self.sh_type);
        put_u64(out, self.flags);
        put_u64(out, self.addr);
        put_u64(out, self.offset);
        put_u64(out, self.size);
        put_u32(out, self.link);
        put_u32(out, self.info);
        put_u64(out, self.addralign);
        put_u64(out, self.entsize);
    }
}

struct SymEntry {
    name: u32,
    info: u8,
    other: u8,
    shndx: u16,
    value: u64,
    size: u64,
}

fn put_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn put_i64(out: &mut Vec<u8>, v: i64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn section_align(sec: &crate::target::Section, target: &dyn crate::target::Target) -> u64 {
    let mut a = sec.align.max(1);
    if sec.flags & SHF_EXECINSTR != 0 {
        a = a.max(target.insn_align().max(1));
    }
    a
}

/// Build a complete `ET_REL` object file.
pub fn write(art: &Artifact) -> Vec<u8> {
    let target = art.target;
    let sections = &art.sections;

    // ---- symbol table -----------------------------------------------------
    let mut strtab = StrTab::new();
    let mut syms: Vec<SymEntry> = Vec::new();
    // Index 0 is the null symbol.
    syms.push(SymEntry { name: 0, info: 0, other: 0, shndx: SHN_UNDEF, value: 0, size: 0 });

    let mut section_sym: Vec<u32> = Vec::with_capacity(sections.len());
    for (i, _) in sections.iter().enumerate() {
        section_sym.push(syms.len() as u32);
        syms.push(SymEntry {
            name: 0,
            info: (STB_LOCAL << 4) | STT_SECTION,
            other: 0,
            shndx: (i + 1) as u16,
            value: 0,
            size: 0,
        });
    }

    let mut sym_index: Vec<Option<u32>> = vec![None; art.syms.len()];
    // Locals first.
    for (id, sym) in art.syms.iter() {
        if SymbolTable::is_scratch_name(&sym.name) || sym.name.is_empty() {
            continue;
        }
        let is_global = sym.binding == crate::symbol::Binding::Global || !sym.is_defined();
        if is_global {
            continue;
        }
        sym_index[id] = Some(syms.len() as u32);
        syms.push(entry_for(&mut strtab, sym));
    }
    let first_global = syms.len() as u32;
    for (id, sym) in art.syms.iter() {
        if SymbolTable::is_scratch_name(&sym.name) || sym.name.is_empty() {
            continue;
        }
        let is_global = sym.binding == crate::symbol::Binding::Global || !sym.is_defined();
        if !is_global {
            continue;
        }
        sym_index[id] = Some(syms.len() as u32);
        let mut e = entry_for(&mut strtab, sym);
        e.info = (STB_GLOBAL << 4) | (e.info & 0xf);
        syms.push(e);
    }

    // ---- section layout ---------------------------------------------------
    let n_prog = sections.len();
    let rela_sections: Vec<usize> = (0..art.relocs.len())
        .filter(|i| art.relocs.get(*i).map(|r| !r.is_empty()).unwrap_or(false))
        .collect();
    let n_rela = rela_sections.len();

    let symtab_idx = (1 + n_prog + n_rela) as u32;
    let strtab_idx = symtab_idx + 1;
    let shstrtab_idx = strtab_idx + 1;
    let shnum = (1 + n_prog + n_rela + 3) as u32;

    let mut shstr = StrTab::new();
    let mut shdrs: Vec<Shdr> = Vec::with_capacity(shnum as usize);
    shdrs.push(Shdr::null());

    let mut body: Vec<u8> = Vec::new();
    // ---- program sections -------------------------------------------------
    for (i, sec) in sections.iter().enumerate() {
        let name = shstr.add(&sec.name);
        let a = section_align(sec, target);
        while (64 + body.len()) % a as usize != 0 {
            body.push(0);
        }
        let offset = 64 + body.len();
        let size = sec.size;
        if sec.nobits {
            // NOBITS occupies no file space.
        } else {
            body.extend_from_slice(&sec.data);
            // Section data must match the declared size.
            if (sec.data.len() as u64) < size {
                body.resize(offset + size as usize - 64, 0);
            }
        }
        shdrs.push(Shdr {
            name,
            sh_type: if sec.nobits { SHT_NOBITS } else { SHT_PROGBITS },
            flags: sec.flags as u64,
            addr: 0,
            offset: offset as u64,
            size,
            link: 0,
            info: 0,
            addralign: a,
            entsize: 0,
        });
        let _ = SHF_ALLOC;
        let _ = i;
    }

    // ---- relocation sections ---------------------------------------------
    for &si in &rela_sections {
        let name = shstr.add(&format!(".rela{}", sections[si].name));
        while (64 + body.len()) % 8 != 0 {
            body.push(0);
        }
        let offset = 64 + body.len();
        let mut count = 0u64;
        for r in &art.relocs[si] {
            let sym = match r.target {
                FixTarget::Symbol(id) => sym_index.get(id).copied().flatten().unwrap_or(0),
                FixTarget::Section(i) => section_sym.get(i).copied().unwrap_or(0),
            };
            let rtype = target.reloc_type(r.kind).unwrap_or(match r.kind {
                RelocKind::Abs64 => 1,
                _ => 0,
            });
            put_u64(&mut body, r.offset as u64);
            put_u64(&mut body, ((sym as u64) << 32) | rtype as u64);
            put_i64(&mut body, r.addend as i64);
            count += 1;
        }
        shdrs.push(Shdr {
            name,
            sh_type: SHT_RELA,
            flags: 0,
            addr: 0,
            offset: offset as u64,
            size: count * 24,
            link: symtab_idx,
            info: (si + 1) as u32,
            addralign: 8,
            entsize: 24,
        });
    }

    // ---- .symtab ----------------------------------------------------------
    while (64 + body.len()) % 8 != 0 {
        body.push(0);
    }
    let symtab_off = 64 + body.len();
    let symtab_size = syms.len() * 24;
    for e in &syms {
        put_u32(&mut body, e.name);
        body.push(e.info);
        body.push(e.other);
        put_u16(&mut body, e.shndx);
        put_u64(&mut body, e.value);
        put_u64(&mut body, e.size);
    }
    let symtab_name = shstr.add(".symtab");
    shdrs.push(Shdr {
        name: symtab_name,
        sh_type: SHT_SYMTAB,
        flags: 0,
        addr: 0,
        offset: symtab_off as u64,
        size: symtab_size as u64,
        link: strtab_idx,
        info: first_global,
        addralign: 8,
        entsize: 24,
    });

    // ---- .strtab ----------------------------------------------------------
    let strtab_off = 64 + body.len();
    let strtab_len = strtab.data.len();
    body.extend_from_slice(&strtab.data);
    let strtab_name = shstr.add(".strtab");
    shdrs.push(Shdr {
        name: strtab_name,
        sh_type: SHT_STRTAB,
        flags: 0,
        addr: 0,
        offset: strtab_off as u64,
        size: strtab_len as u64,
        link: 0,
        info: 0,
        addralign: 1,
        entsize: 0,
    });

    // ---- .shstrtab --------------------------------------------------------
    let shstrtab_name = shstr.add(".shstrtab");
    let shstrtab_off = 64 + body.len();
    let shstrtab_len = shstr.data.len();
    body.extend_from_slice(&shstr.data);
    shdrs.push(Shdr {
        name: shstrtab_name,
        sh_type: SHT_STRTAB,
        flags: 0,
        addr: 0,
        offset: shstrtab_off as u64,
        size: shstrtab_len as u64,
        link: 0,
        info: 0,
        addralign: 1,
        entsize: 0,
    });

    // ---- header -----------------------------------------------------------
    let mut shoff = 64 + body.len();
    if shoff % 8 != 0 {
        body.resize(body.len() + (8 - shoff % 8), 0);
        shoff = 64 + body.len();
    }

    let mut out: Vec<u8> = Vec::with_capacity(shoff + shdrs.len() * 64);
    out.extend_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    put_u16(&mut out, 1); // ET_REL
    put_u16(&mut out, target.elf_machine());
    put_u32(&mut out, 1); // EV_CURRENT
    put_u64(&mut out, 0); // e_entry
    put_u64(&mut out, 0); // e_phoff
    put_u64(&mut out, shoff as u64);
    put_u32(&mut out, target.elf_flags());
    put_u16(&mut out, 64); // e_ehsize
    put_u16(&mut out, 0); // e_phentsize
    put_u16(&mut out, 0); // e_phnum
    put_u16(&mut out, 64); // e_shentsize
    put_u16(&mut out, shdrs.len() as u16);
    put_u16(&mut out, shstrtab_idx as u16);
    debug_assert_eq!(out.len(), 64);
    out.extend_from_slice(&body);
    for s in &shdrs {
        s.write(&mut out);
    }
    out
}

fn entry_for(strtab: &mut StrTab, sym: &crate::symbol::Symbol) -> SymEntry {
    let kind = match sym.kind {
        crate::symbol::SymKind::Func => STT_FUNC,
        crate::symbol::SymKind::Object => STT_OBJECT,
        crate::symbol::SymKind::NoType => STT_NOTYPE,
    };
    let info = (STB_LOCAL << 4) | kind;
    match sym.state {
        SymState::Defined { section, offset } => SymEntry {
            name: strtab.add(&sym.name),
            info,
            other: 0,
            shndx: (section + 1) as u16,
            value: offset.max(0) as u64,
            size: sym.size,
        },
        SymState::Absolute(v) => SymEntry {
            name: strtab.add(&sym.name),
            info,
            other: 0,
            shndx: SHN_ABS,
            value: v.max(0) as u64,
            size: sym.size,
        },
        SymState::Equate => SymEntry {
            name: strtab.add(&sym.name),
            info,
            other: 0,
            shndx: SHN_ABS,
            value: 0,
            size: sym.size,
        },
        SymState::Undefined => SymEntry {
            name: strtab.add(&sym.name),
            info,
            other: 0,
            shndx: SHN_UNDEF,
            value: 0,
            size: sym.size,
        },
    }
}

/// Concatenate the allocated sections into a flat binary image, honouring each
/// section's alignment. `.bss` is materialized as zeroes.
pub fn write_binary(art: &Artifact) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    for sec in &art.sections {
        if sec.flags & SHF_ALLOC == 0 && !sec.name.starts_with(".text") {
            continue;
        }
        let a = section_align(sec, art.target);
        while out.len() % a as usize != 0 {
            out.push(0);
        }
        if sec.nobits {
            out.resize(out.len() + sec.size as usize, 0);
        } else {
            out.extend_from_slice(&sec.data);
        }
    }
    out
}
