use object::{
    Object, ObjectSection, ObjectSymbol, SymbolKind,
    read::elf::{FileHeader as _, ProgramHeader as _},
};
use rp1_build::board::{self, IrqOwner};
use rp1_proto::note::{self, Note};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    ops::Range,
    path::Path,
    process::Command,
};
pub mod boot;
pub mod budget;
pub mod hot_exits;
pub mod isram;
pub mod memory;
mod mnemonic;
pub mod safety_path;
use memory::within;
use mnemonic::Mnemonic;
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
#[derive(Debug)]
pub struct Report {
    pub image_bytes: u64,
    pub isram_bytes: u64,
    /// `.data` and `.bss`; each core has its own copy.
    pub dsram_bytes: u64,
    /// Declared stack of each core, with the platform margin.
    pub stack_bytes: [u64; 2],
    /// Link page bytes of the declared regions.
    pub link_page_bytes: u64,
    pub exclusive_instructions: usize,
    pub link_irq: bool,
    pub note_version: u16,
    /// Package and declaration digest from the FIRMWARE record.
    pub package: String,
    pub declaration_sha256: [u8; 32],
    /// Source commit recorded in the note.
    pub source: [u8; 20],
    /// IDs of the blocks the note claims.
    pub blocks: BTreeSet<u16>,
    /// The resident part, if the image was linked with its address range.
    pub resident: Option<Resident>,
    /// The cores of the platform services, from the NOTE's PLATFORM record (the declaration's
    /// `services`), checked against the vector tables. The record is mandatory, so this is
    /// always `Some` for a parsed note.
    pub services: Option<note::Platform>,
    /// Calls that leave ISRAM on every completed iteration of a loop in an ISRAM function or
    /// every entry of an ISRAM handler that returns, and the vector handlers outside ISRAM
    /// ([`hot_exits`]).
    pub hot_exits: hot_exits::HotExits,
}

/// The resident functions (`#[rp1_rt::resident]`) of an image, their direct calls to functions
/// that are not resident, and every function that is not resident that they reach.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Resident {
    pub functions: BTreeSet<String>,
    /// (resident caller, callee that is not resident), each pair once.
    pub calls_out: BTreeSet<(String, String)>,
    /// Functions that are not resident and that resident code reaches by direct branches,
    /// through any number of calls: what a reload would have to keep besides the resident part.
    pub reached: BTreeSet<String>,
    /// In an image whose NOTE declares safety outputs, how many functions their resident path
    /// has (the roots and what they reach by direct branches), all keeping the resident part's
    /// rules ([`safety_path`]).
    pub safety_path: Option<usize>,
}

/// Functions inside `__rp1_resident_text..__rp1_resident_text_end` and
/// `__rp1_resident_isram..__rp1_resident_isram_end` (rp1-rt `link.x`), and their calls, from the
/// direct-branch call graph of the automatic ISRAM plan ([`isram::call_graph`]). `None` for an
/// image linked without the text range.
fn resident(file: &object::File<'_>, disassembly: &str, safety: bool) -> Result<Option<Resident>> {
    let symbol = |name: &str| {
        file.symbols()
            .find(|s| s.name() == Ok(name))
            .map(|s| s.address())
    };
    let (Some(start), Some(end)) = (
        symbol("__rp1_resident_text"),
        symbol("__rp1_resident_text_end"),
    ) else {
        safety_path::check(safety, None)?;
        return Ok(None);
    };
    let text = start..end;
    let isram = match (
        symbol("__rp1_resident_isram"),
        symbol("__rp1_resident_isram_end"),
    ) {
        (Some(start), Some(end)) => start..end,
        _ => 0..0,
    };
    let mut functions = BTreeMap::new();
    let extent = |start: u64, size: u64, name: String| -> Result<safety_path::Function> {
        let start = u32::try_from(start)?;
        let end = start
            .checked_add(u32::try_from(size)?)
            .ok_or("symbol or section end overflow")?;
        Ok(safety_path::Function { start, end, name })
    };
    let (mut sized, mut statics) = (Vec::new(), Vec::new());
    for s in file.symbols().filter(|s| s.size() != 0) {
        match s.kind() {
            SymbolKind::Text => {
                functions.insert(s.name()?.to_string(), s.address() & !1);
                sized.push(extent(s.address() & !1, s.size(), s.name()?.to_string())?);
            }
            // An absolute symbol is in no section.
            SymbolKind::Data if safety && s.section_index().is_some() => {
                statics.push(extent(
                    s.address(),
                    s.size(),
                    hot_exits::demangle(s.name()?),
                )?);
            }
            _ => {}
        }
    }
    let sections = file
        .sections()
        .filter(|s| {
            matches!(s.flags(), object::SectionFlags::Elf { sh_flags }
                if sh_flags & u64::from(object::elf::SHF_ALLOC) != 0)
                && s.size() != 0
        })
        .map(|s| extent(s.address(), s.size(), s.name()?.to_string()))
        .collect::<Result<_>>()?;
    let shared = match file.section_by_name(".shared") {
        Some(section) => section.data()?,
        None => &[],
    };
    let vectors = file.section_by_name(".vectors").ok_or("missing vectors")?;
    let data = vectors.data()?;
    let systick = |core: usize| word(data, core * 512 + safety_path::SYSTICK_VECTOR * 4);
    let narrow = |r: &Range<u64>| -> Result<Range<u32>> {
        Ok(u32::try_from(r.start)?..u32::try_from(r.end)?)
    };
    let safety_path = safety_path::check(
        safety,
        Some(&safety_path::Image {
            functions: sized,
            statics,
            sections,
            shared,
            disassembly,
            systick_vectors: [systick(0)?, systick(1)?],
            resident_isram: narrow(&isram)?,
            resident_text: narrow(&text)?,
        }),
    )?;
    let graph = isram::call_graph(disassembly);
    let ranges = [text, isram];
    Ok(Some(Resident {
        safety_path,
        ..resident_from(&functions, &graph, &ranges)
    }))
}

/// [`resident`] from the parts (host-testable): function addresses, call graph, ranges.
pub fn resident_from(
    functions: &BTreeMap<String, u64>,
    graph: &BTreeMap<String, BTreeSet<String>>,
    ranges: &[Range<u64>],
) -> Resident {
    let inside = |name: &str| {
        functions
            .get(name)
            .is_some_and(|a| ranges.iter().any(|r| r.contains(a)))
    };
    let mut r = Resident::default();
    for name in functions.keys().filter(|n| inside(n)) {
        r.functions.insert(name.clone());
        for callee in graph.get(name).into_iter().flatten() {
            if functions.contains_key(callee) && !inside(callee) {
                r.calls_out.insert((name.clone(), callee.clone()));
            }
        }
    }
    let mut todo: Vec<&String> = r.calls_out.iter().map(|(_, callee)| callee).collect();
    while let Some(name) = todo.pop() {
        if !r.reached.insert(name.clone()) {
            continue;
        }
        for callee in graph.get(name).into_iter().flatten() {
            if functions.contains_key(callee) && !inside(callee) && !r.reached.contains(callee) {
                todo.push(callee);
            }
        }
    }
    r
}

impl Report {
    /// DSRAM one core needs: its statics and the larger declared stack.
    pub fn dsram_and_stack(&self) -> u64 {
        self.dsram_bytes + self.stack_bytes.into_iter().max().unwrap_or(0)
    }
}

/// The conditions `cargo rp1 check` puts on the note.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Require {
    pub link_wake: bool,
    pub note_version: Option<u16>,
    /// Lowercase hex source commit.
    pub source: Option<String>,
    /// The most hot exits of each kind the image may have (`--hot-exits`, `--hot-indirect`,
    /// `--hot-candidates`, `--handlers-outside-isram`).
    pub hot: hot_exits::Limits,
}

impl Require {
    pub fn check(&self, report: &Report) -> Result<()> {
        if self.link_wake && !report.link_irq {
            return Err("ELF NOTE must declare IRQ notification for every link ring".into());
        }
        if let Some(note_version) = self.note_version
            && note_version != report.note_version
        {
            let found = report.note_version;
            return Err(format!("ELF NOTE uses version {found}, expected {note_version}").into());
        }
        let kinds = report.hot_exits.kinds();
        let over: Vec<String> = self
            .hot
            .counts(&report.hot_exits)
            .into_iter()
            .filter(|&(_, count, max)| count as u64 > max)
            .map(|(i, count, max)| {
                let what = hot_exits::Limits::WHAT[i];
                let lines: String = kinds[i].1.iter().map(|l| format!("\n  {l}")).collect();
                format!("{count} {what}, above the allowed {max}:{lines}")
            })
            .collect();
        if !over.is_empty() {
            return Err(over.join("\n").into());
        }
        let source: String = report.source.iter().map(|b| format!("{b:02x}")).collect();
        match &self.source {
            Some(expected) if *expected != source => {
                Err(format!("ELF NOTE names source {source}, expected {expected}").into())
            }
            _ => Ok(()),
        }
    }
}
fn word(b: &[u8], p: usize) -> Result<u32> {
    note::u32_at(b, p).ok_or_else(|| "truncated ELF".into())
}

pub fn descriptor(bytes: &[u8]) -> Result<&[u8]> {
    let desc = note::descriptor(bytes).map_err(|e| match e {
        note::Error::OtherType { .. } | note::Error::OtherVersion { .. } => {
            format!("unsupported RP1 note: {e}: rebuild the firmware with this tree")
        }
        e => format!("invalid RP1 note: {e}"),
    })?;
    Note::parse(desc).map_err(|e| format!("invalid note: {e}"))?;
    Ok(desc)
}
/// Arguments of `cargo rp1 check`.
#[derive(Debug, PartialEq, Eq)]
pub struct CheckArgs {
    pub elf: std::path::PathBuf,
    pub dtb: Option<std::path::PathBuf>,
    pub allow_boot_disable: bool,
    pub require: Require,
    /// The budgets file and the table for this image.
    pub budget: Option<(std::path::PathBuf, String)>,
}

pub fn parse_check_args(args: &[std::ffi::OsString]) -> Result<CheckArgs> {
    let (mut elf, mut dtb, mut allow_boot_disable) = (None, None, false);
    let mut require = Require::default();
    let mut budget = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.to_str() {
            Some("--dtb") if dtb.is_none() => {
                dtb = Some(it.next().ok_or("--dtb needs a value")?.into());
            }
            Some("--budget") if budget.is_none() => {
                let file = it.next().ok_or("--budget needs a file and a name")?;
                let name = it.next().and_then(|name| name.to_str());
                let name = name.ok_or("--budget needs a file and a name")?;
                budget = Some((file.into(), name.to_string()));
            }
            Some("--allow-boot-disable") if !allow_boot_disable => allow_boot_disable = true,
            Some("--require-link-wake") if !require.link_wake => require.link_wake = true,
            Some("--require-note-version") if require.note_version.is_none() => {
                let value = it
                    .next()
                    .and_then(|value| value.to_str())
                    .ok_or("--require-note-version needs a number")?;
                require.note_version = Some(match value.strip_prefix("0x") {
                    Some(hex) => u16::from_str_radix(hex, 16)?,
                    None => value.parse()?,
                });
            }
            Some(option)
                if hot_exits::Limits::option(option)
                    .is_some_and(|i| require.hot.0[i].is_none()) =>
            {
                let i = hot_exits::Limits::option(option).unwrap();
                let max = it.next().and_then(|max| max.to_str());
                require.hot.0[i] = Some(max.ok_or(format!("{option} needs a number"))?.parse()?);
            }
            Some("--require-source") if require.source.is_none() => {
                let source = it.next().and_then(|source| source.to_str());
                let full = |s: &&str| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit());
                let source = source.filter(full);
                require.source = Some(
                    source
                        .ok_or("--require-source needs a full commit")?
                        .to_lowercase(),
                );
            }
            Some(s) if s.starts_with("--") => {
                return Err(format!("unexpected check argument {s}").into());
            }
            _ if elf.is_none() => elf = Some(a.into()),
            _ => return Err(format!("unexpected check argument {a:?}").into()),
        }
    }
    if allow_boot_disable && dtb.is_none() {
        return Err("--allow-boot-disable needs --dtb".into());
    }
    Ok(CheckArgs {
        elf: elf.ok_or("missing firmware ELF")?,
        dtb,
        allow_boot_disable,
        require,
        budget,
    })
}

/// `cargo rp1 check --dtb`: predict what rp1boot does with this ELF's overlay on `base`
/// (same code as the loader). `Ok` carries the report lines (warnings included);
/// `Err` when rp1boot would refuse, or would disable a conflicting Linux node and
/// `allow_boot_disable` is not set.
pub fn check_dtb(elf: &[u8], base: &[u8], allow_boot_disable: bool) -> Result<Vec<String>> {
    let file = object::File::parse(elf)?;
    let dtbo = file
        .section_by_name(".rp1.dtbo")
        .ok_or("missing .rp1.dtbo")?
        .data()?;
    let note = descriptor(
        file.section_by_name(".note.rp1")
            .ok_or("missing .note.rp1")?
            .data()?,
    )?;
    let prediction = rp1_build::overlay::predict_boot(base, dtbo, note)?;
    rp1boot::aon_i2c_pull(&rp1_dt::fdt::Fdt::parse(base)?)
        .map_err(|e| format!("rp1boot would stop: {e}"))?;
    let refused = matches!(prediction.plan, rp1_dt::check::Plan::Refuse(_));
    prediction.verdict(allow_boot_disable).map_err(|e| {
        if refused {
            e
        } else {
            format!("{e}, or accept the disables with --allow-boot-disable")
        }
    })?;
    let mut lines = prediction.report();
    let n = prediction.conflict_disables();
    if n > 0 {
        lines.push(format!(
            "warning: rp1boot will disable {n} conflicting Linux node(s) (--allow-boot-disable)"
        ));
    }
    Ok(lines)
}

pub fn check(bytes: &[u8], objdump: &Path) -> Result<Report> {
    // The loader's own test of the ELF header.
    let loaded = rp1boot::Elf::parse(bytes)?;
    let file = object::File::parse(bytes)?;
    let object::File::Elf32(elf) = &file else {
        return Err("expected an ELF32 executable".into());
    };
    // The loader reads the literal e_phnum. With extended numbering the count is in section 0,
    // where `object` finds segments the loader never installs.
    if elf.elf_header().e_phnum(elf.endian()) == object::elf::PN_XNUM {
        return Err("extended program header numbering (PN_XNUM) is not supported".into());
    }
    let sec = file
        .section_by_name(".note.rp1")
        .ok_or("missing .note.rp1")?;
    if sec.kind() != object::SectionKind::Note {
        return Err(".note.rp1 must be SHT_NOTE".into());
    }
    let note = Note::parse(descriptor(sec.data()?)?).map_err(|e| format!("note parse: {e:?}"))?;
    let firmware = note.get(note::FIRMWARE).ok_or("missing firmware")?.value;
    // The validated record ends with the 20-byte commit and the 32-byte declaration hash.
    let package = std::str::from_utf8(&firmware[1..1 + usize::from(firmware[0])])?.to_owned();
    let (source, declaration_sha256) = firmware[firmware.len() - 52..].split_at(20);
    let blocks = note.get(note::OWNERSHIP).ok_or("missing ownership")?.value[4..]
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|claim| claim[0] == note::ownership_kind::BLOCK)
        .map(|claim| u16::from_le_bytes([claim[2], claim[3]]))
        .collect();
    let entry = note.get(note::ENTRY).ok_or("missing entry")?.value;
    if file.entry() != u64::from(word(entry, 0)?)
        || u64::from(word(entry, 4)?) != memory::DSRAM.end
        || u64::from(word(entry, 8)?) != memory::IMAGE.start
        || word(entry, 12)? != rp1_proto::SRAM_START
        || word(entry, 16)? != rp1_proto::IMAGE_END
    {
        return Err("note ENTRY disagrees with ELF memory contract".into());
    }
    let vectors = file.section_by_name(".vectors").ok_or("missing vectors")?;
    if vectors.address() != u64::from(word(entry, 8)?)
        || word(vectors.data()?, 0)? != word(entry, 4)?
        || word(vectors.data()?, 4)? != word(entry, 0)?
    {
        return Err("initial vectors disagree with note".into());
    }
    for (name, delta) in [("__vectors0", 0), ("__vectors1", 512)] {
        let address = file
            .symbols()
            .find(|s| !s.is_undefined() && s.name() == Ok(name))
            .ok_or_else(|| format!("missing {name}"))?
            .address();
        if address != vectors.address() + delta {
            return Err(format!("{name} does not point to its table in .vectors").into());
        }
    }
    // The loader starts proc0 at ENTRY's PC, and nothing has copied ISRAM or chosen a core's
    // vectors and main yet: each core's reset vector must be its stub in the loaded `.boot`.
    for (core, name) in [(0, "__rp1_reset0"), (1, "__rp1_reset1")] {
        let stub = file
            .symbols()
            .find(|s| !s.is_undefined() && s.name() == Ok(name))
            .filter(|s| {
                use object::{SectionFlags, elf};
                let executable = u64::from(elf::SHF_ALLOC | elf::SHF_EXECINSTR);
                s.section_index()
                    .and_then(|index| file.section_by_index(index).ok())
                    .is_some_and(|section| {
                        section.name() == Ok(".boot")
                            && matches!(section.flags(),
                                SectionFlags::Elf { sh_flags } if sh_flags & executable == executable)
                            // The first instruction is inside the section, not only the index.
                            && within(
                                s.address() & !1,
                                2,
                                section.address()..section.address() + section.size(),
                            )
                    })
            })
            .ok_or_else(|| format!("missing {name} in .boot"))?;
        if word(vectors.data()?, core * 512 + 4)? != stub.address() as u32 | 1 {
            return Err(format!("proc{core} reset vector is not {name}").into());
        }
    }
    let headers = elf.elf_program_headers();
    if headers.is_empty() {
        return Err("invalid program header table".into());
    }
    let mut loads = Vec::new();
    let mut isram = 0;
    let mut dsram = 0;
    let e = elf.endian();
    for header in headers {
        match header.p_type(e) {
            object::elf::PT_DYNAMIC | object::elf::PT_INTERP => {
                return Err("dynamic ELF is not supported".into());
            }
            object::elf::PT_LOAD => {}
            _ => continue,
        }
        let offset = u64::from(header.p_offset(e));
        let va = u64::from(header.p_vaddr(e));
        let pa = u64::from(header.p_paddr(e));
        let size = u64::from(header.p_filesz(e));
        let mem = u64::from(header.p_memsz(e));
        if mem == 0 {
            continue;
        }
        if within(va, mem, memory::ISRAM) {
            isram = isram.max(va + mem - memory::ISRAM.start);
        } else if within(va, mem, memory::DSRAM) {
            dsram = dsram.max(va + mem - memory::DSRAM.start);
        } else if !within(va, mem, memory::IMAGE) {
            return Err(format!("load VMA 0x{va:x}+0x{mem:x} exceeds memory budget").into());
        }
        // The loader materializes every PT_LOAD at p_paddr for p_memsz bytes (zero-filling the tail)
        // and rejects overlapping ranges, so the LMA footprint is memsz, not filesz.
        if pa != va && mem != size {
            return Err(format!("relocated load 0x{va:x} has memsz != filesz; the loader would zero shared SRAM at its LMA").into());
        }
        if let Some((start, len)) = sec.file_range()
            && size != 0
            && offset < start + len
            && offset + size > start
        {
            return Err("note must not be in a PT_LOAD".into());
        }
        loads.push(Load {
            offset,
            va,
            pa,
            size,
            mem,
        });
    }
    let image = loaded.image(memory::IMAGE.start as u32, memory::IMAGE_BYTES as usize)?;
    let image_end = memory::IMAGE.start + image.len() as u64;
    // Startup zeroes .bss outside every PT_LOAD.
    let ebss = check_section_loads(&file, &loads)?;
    dsram = dsram.max(ebss - memory::DSRAM.start);
    let mut stack_bytes = [0; 2];
    for (stack_bytes, name) in stack_bytes
        .iter_mut()
        .zip(["__stack_size0", "__stack_size1"])
    {
        let stack = file
            .symbols()
            .find(|s| s.name() == Ok(name))
            .ok_or("missing stack budget symbol")?
            .address();
        if stack == 0 || stack % 8 != 0 || dsram + stack > memory::DSRAM_BYTES {
            return Err("DSRAM + stack budget exceeded".into());
        }
        *stack_bytes = stack;
    }
    let services = check_irq_tables(&file, &note)?;
    let safety = declared_safety(&note)?;
    // `Note::parse` validated every region: layout, storage, placement, names and overlaps.
    let regions = shm_regions(&note)?;
    let mut rings = regions
        .iter()
        .filter(|r| !matches!(r.kind, note::ShmKind::Block { .. }))
        .peekable();
    let link_irq = rings.peek().is_some() && rings.all(|r| r.notify_irq);
    let overlay = file
        .section_by_name(".rp1.dtbo")
        .ok_or("missing embedded overlay")?;
    rp1_dt::fdt::Fdt::parse(overlay.data()?)
        .map_err(|e| format!("invalid embedded overlay: {e}"))?;
    let (exclusive_instructions, resident, hot_exits) =
        check_instructions(&file, objdump, image_end as u32, safety)?;
    Ok(Report {
        image_bytes: image_end - memory::IMAGE.start,
        isram_bytes: isram,
        dsram_bytes: dsram,
        stack_bytes,
        link_page_bytes: link_page_bytes(&regions),
        exclusive_instructions,
        link_irq,
        note_version: note.version(),
        package,
        declaration_sha256: declaration_sha256.try_into()?,
        source: source.try_into()?,
        blocks,
        resident,
        services,
        hot_exits,
    })
}

/// Whether the mandatory SAFETY record enables the resident walk.
fn declared_safety(note: &Note<'_>) -> Result<bool> {
    Ok(note::SafetyRecord::parse(note.get(note::SAFETY).ok_or("missing SAFETY")?)?.outputs)
}

/// `services scmi=proc1 declared_priority=6 relay=io_bank1.0`: the serving core, the priority
/// its declaration names and proc0's relay line (`none` when proc0 serves), as `cargo rp1
/// check` prints them. The vectors are checked against the core and the relay; the priority is
/// what the NOTE declares, which the image's IPR writes are not checked against.
pub fn services_line(s: note::Platform) -> String {
    let relay = if s.scmi_core == 1 {
        "io_bank1.0"
    } else {
        "none"
    };
    format!(
        "services scmi=proc{} declared_priority={} relay={relay}",
        s.scmi_core, s.scmi_priority
    )
}

struct Load {
    offset: u64,
    va: u64,
    pa: u64,
    size: u64,
    mem: u64,
}

/// The bytes inspected by the checker must be the bytes installed by rp1boot and startup.
fn check_section_loads(file: &object::File<'_>, loads: &[Load]) -> Result<u64> {
    use object::{SectionFlags, elf};
    let symbol = |name| {
        file.symbols()
            .find(|s| !s.is_undefined() && s.name() == Ok(name))
            .map(|s| s.address())
            .ok_or_else(|| format!("missing {name}"))
    };
    let mut copy_sources = BTreeMap::new();
    let mut ebss = 0;
    for (name, start, end, source, region) in [
        (
            ".isram",
            "__sisram",
            "__eisram",
            Some("__siisram"),
            memory::ISRAM,
        ),
        (
            ".data",
            "__sdata",
            "__edata",
            Some("__sidata"),
            memory::DSRAM,
        ),
        (".bss", "__sbss", "__ebss", None, memory::DSRAM),
    ] {
        let (start, end) = (symbol(start)?, symbol(end)?);
        let mut sections = file.sections().filter(|s| s.name() == Ok(name));
        let section = sections.next();
        let size = section.as_ref().map_or(0, ObjectSection::size);
        if sections.next().is_some()
            || end.checked_sub(start) != Some(size)
            || !within(start, size, region)
            || (size != 0 && section.is_some_and(|s| s.address() != start))
        {
            return Err(format!("{name} does not match startup's range").into());
        }
        let source = source.map(symbol).transpose()?;
        if !start.is_multiple_of(4)
            || !size.is_multiple_of(4)
            || source.is_some_and(|pa| !pa.is_multiple_of(4))
        {
            return Err(
                format!("{name} startup range requires 4-byte alignment and length").into(),
            );
        }
        if let Some(pa) = source {
            copy_sources.insert(name, pa);
        } else {
            ebss = end;
        }
    }
    for section in file.sections().filter(|s| s.size() != 0) {
        let SectionFlags::Elf { sh_flags } = section.flags() else {
            continue;
        };
        let name = section.name()?;
        if sh_flags & u64::from(elf::SHF_ALLOC) == 0 {
            if matches!(name, ".vectors" | ".isram" | ".data" | ".bss" | ".link")
                || sh_flags & u64::from(elf::SHF_EXECINSTR) != 0
            {
                return Err(format!("{name} must be allocated").into());
            }
            continue;
        }
        let (va, size) = (section.address(), section.size());
        if matches!(name, ".bss" | ".link") {
            if (name == ".link"
                && (va != u64::from(rp1_proto::LINK_START) || size != rp1_proto::LINK_LEN as u64))
                || section.file_range().is_some()
                || sh_flags & u64::from(elf::SHF_EXECINSTR) != 0
                || loads
                    .iter()
                    .any(|load| va < load.va + load.mem && load.va < va + size)
            {
                return Err(format!("{name} does not match its NOLOAD range").into());
            }
            continue;
        }
        let pa = copy_sources.get(name).copied().unwrap_or(va);
        let placed = section.file_range().is_some_and(|(offset, len)| {
            len == size
                && loads.iter().any(|load| {
                    va.checked_sub(load.va).is_some_and(|delta| {
                        within(delta, size, 0..load.size)
                            && load.offset + delta == offset
                            && load.pa + delta == pa
                    })
                })
        });
        if !placed {
            return Err(format!("{name} does not match a file-backed PT_LOAD range").into());
        }
    }
    Ok(ebss)
}

/// `objdump -d` of the image, as the call graph reads it.
fn disassemble(bytes: &[u8], objdump: &Path) -> Result<String> {
    use std::io::Write as _;

    // Objdump must open the same bytes we inspected even if a build replaces the input.
    let mut snapshot = tempfile::NamedTempFile::new()?;
    snapshot.write_all(bytes)?;
    let out = Command::new(objdump)
        .args([
            "-d",
            "--disassemble-zeroes",
            "--no-show-raw-insn",
            "-M",
            "force-thumb",
        ])
        .arg(snapshot.path())
        .output()?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).to_string().into());
    }
    Ok(String::from_utf8(out.stdout)?)
}

/// Checks the instructions and reports exclusive instructions, resident calls and hot exits.
pub fn check_instructions(
    file: &object::File<'_>,
    objdump: &Path,
    image_end: u32,
    safety: bool,
) -> Result<(usize, Option<Resident>, hot_exits::HotExits)> {
    let object::File::Elf32(elf) = file else {
        return Err("expected an ELF32 executable".into());
    };
    let functions = code_functions(file)?;
    let text = function_lines(&disassemble(elf.data(), objdump)?, &functions);
    check_vector_targets(file, &functions, &text)?;
    let read_literal = |address: u32| {
        // Only immutable bytes count as constants: a literal in .data/.shared/.bss has an
        // initial value in the ELF but can be changed at run time.
        for section in file.sections().filter(|s| literal_section(s)) {
            let start = section.address();
            if within(
                u64::from(address),
                4,
                start..start.checked_add(section.size())?,
            ) {
                return note::u32_at(section.data().ok()?, (u64::from(address) - start) as usize);
            }
        }
        None
    };
    // The linker reserves nothing between the image end and the fixed scratch floor (the link
    // page): a raw pointer there lands on whatever the next build places there.
    check_raw_scratch(&text, read_literal, image_end..rp1_proto::IMAGE_END)?;
    let program = Program::new(&text);
    let loaded = loaded_ranges(file)?;
    let exclusives = prove_exclusives(
        program.clone(),
        &Entries::Image {
            functions: &functions,
            loaded: &loaded,
        },
        &mapping_symbols(file),
        read_literal,
    )?;
    let hot = hot_exits::analyse(
        &program,
        &function_symbols(file)?,
        isram_range(file)?,
        declared_shared_range(file),
        &vector_entries(file)?,
        &mapping_symbols(file),
        read_literal,
    )?;
    Ok((exclusives, resident(file, &text, safety)?, hot))
}

/// Every function symbol with an extent.
fn function_symbols(file: &object::File<'_>) -> Result<Vec<hot_exits::Function>> {
    let mut functions = Vec::new();
    for s in file.symbols() {
        if s.kind() == SymbolKind::Text && s.size() != 0 {
            let start = u32::try_from(s.address() & !1)?;
            let end = start
                .checked_add(u32::try_from(s.size())?)
                .ok_or("function end overflow")?;
            functions.push(hot_exits::Function {
                name: s.name()?.to_string(),
                range: start..end,
            });
        }
    }
    Ok(functions)
}

/// `__sisram..__eisram`.
fn isram_range(file: &object::File<'_>) -> Result<Range<u32>> {
    let symbol = |name: &str| -> Result<u32> {
        let s = file
            .symbols()
            .find(|s| !s.is_undefined() && s.name() == Ok(name));
        Ok(u32::try_from(
            s.ok_or_else(|| format!("missing {name}"))?.address(),
        )?)
    };
    Ok(symbol("__sisram")?..symbol("__eisram")?)
}

/// `__scold..__ecold`: the code that `#[interrupt(.., sram)]`, `#[resident]` and `#[cold]` place
/// in shared SRAM; empty when the image does not have the symbols.
fn declared_shared_range(file: &object::File<'_>) -> Range<u32> {
    let symbol = |name: &str| {
        let s = file
            .symbols()
            .find(|s| !s.is_undefined() && s.name() == Ok(name))?;
        u32::try_from(s.address()).ok()
    };
    match (symbol("__scold"), symbol("__ecold")) {
        (Some(start), Some(end)) => start..end,
        _ => 0..0,
    }
}

/// The handler entries of both vector tables (the initial SP and the reset entry excluded),
/// each with the first vector that holds it.
fn vector_entries(file: &object::File<'_>) -> Result<BTreeMap<u32, String>> {
    let vectors = file.section_by_name(".vectors").ok_or("missing vectors")?;
    let data = vectors.data()?;
    let mut entries = BTreeMap::new();
    for core in 0..2 {
        for vector in 2..80 {
            let handler = word(data, core * 512 + vector * 4)?;
            if handler != 0 {
                entries
                    .entry(handler & !1)
                    .or_insert_with(|| format!("vector {vector} of proc{core}"));
            }
        }
    }
    Ok(entries)
}

/// The ARM mapping symbols: at each address, whether data (`$d`) or code (`$t`, `$a`) starts.
fn mapping_symbols(file: &object::File<'_>) -> hot_exits::Mapping {
    file.symbols()
        .filter_map(|s| {
            let name = s.name().ok()?;
            let data = match name.split('.').next()? {
                "$d" => true,
                "$t" | "$a" => false,
                _ => return None,
            };
            Some((u32::try_from(s.address()).ok()? & !1, data))
        })
        .collect()
}

const VECTOR_SECTION_BYTES: usize = 512 + 80 * 4;

/// Validate all 64 external IRQ vectors on each core, including reserved slots, and the SCMI
/// vectors against the declared serving core. Returns the NOTE's PLATFORM record.
fn check_irq_tables(file: &object::File<'_>, note: &Note<'_>) -> Result<Option<note::Platform>> {
    let vectors = file.section_by_name(".vectors").ok_or("missing vectors")?;
    let data = vectors.data()?;
    if vectors.address() != memory::IMAGE.start || data.len() != VECTOR_SECTION_BYTES {
        return Err("expected two 80-word vector tables at 0x20000000 and 0x20000200".into());
    }
    let default = file
        .symbols()
        .find(|s| s.name() == Ok("__rp1_default_irq"))
        .ok_or("missing __rp1_default_irq")?
        .address()
        & !1;
    let services = note
        .get(note::PLATFORM)
        .map(note::Platform::parse)
        .transpose()?;
    let proc1_scmi = check_platform_vectors(file, data, default, services)?;
    let ownership = note.get(note::OWNERSHIP).unwrap().value;
    let claims = ownership[4..].as_chunks::<4>().0;
    if let Some([Some(a), Some(b)]) = services.map(|p| p.wait_alarm) {
        check_scmi_wait_alarms(file, data, default, claims, [a, b])?;
    }
    if let Some(record) = note.get(note::LINK_WAKE) {
        check_startup_vectors(file, data, default, note::LinkWake::parse(record.value)?)?;
    }
    for core in 0..2 {
        for irq in 0..64 {
            let handler = word(data, core * 512 + (16 + irq) * 4)?;
            let address = u64::from(handler & !1);
            if handler & 1 == 0
                || !(within(address, 2, memory::ISRAM) || within(address, 2, memory::IMAGE))
            {
                return Err(format!("proc{core} IRQ{irq} vector 0x{handler:08x} is not a Thumb handler in image SRAM or ISRAM").into());
            }
            if address == default
                || (matches!(irq, 53 | 57) && core == 0)
                || (core == 1 && irq == 1 && proc1_scmi == Some(address))
            {
                continue;
            }
            let route = board::irq_routes_for(core).find(|line| usize::from(line.irq) == irq);
            let owner = route.map(|line| line.owner);
            if let Some(owner) = owner
                && claims.iter().any(|c| {
                    let (kind, id) = owner.ownership();
                    c[0] == kind
                        && usize::from(c[1]) == core + 1
                        && u16::from_le_bytes([c[2], c[3]]) == id
                })
            {
                continue;
            }
            let name = route.map_or_else(|| format!("IRQ{irq}"), |line| line.name.to_string());
            return Err(format!(
                "proc{core} defines a handler for {name}, but does not own that IRQ in OWNERSHIP"
            )
            .into());
        }
    }
    Ok(services)
}

/// A startup doorbell is delivered by the generated IO_BANK0 handler of proc0 and, when proc1
/// owns the host vector, of proc1. The default handler there would mask the line and lose the
/// startup notification.
fn check_startup_vectors(
    file: &object::File<'_>,
    vectors: &[u8],
    default: u64,
    wake: note::LinkWake,
) -> Result<()> {
    if wake.startup_doorbell.is_none() {
        return Ok(());
    }
    for core in 0..=usize::from(wake.owner) {
        let vector = u64::from(word(vectors, core * 512 + 16 * 4)? & !1);
        let dispatcher = format!("__rp1_p{core}_IO_BANK0");
        let installed = vector != default
            && file.symbols().any(|s| {
                s.name() == Ok(dispatcher.as_str())
                    && s.kind() == SymbolKind::Text
                    && s.size() != 0
                    && s.address() & !1 == vector
            });
        if !installed {
            return Err(format!("proc{core} startup doorbell IRQ0 must enter {dispatcher}").into());
        }
    }
    Ok(())
}

/// The two deadline IRQs must enter the generated wait dispatchers on their owning cores.
fn check_scmi_wait_alarms(
    file: &object::File<'_>,
    vectors: &[u8],
    default: u64,
    claims: &[[u8; 4]],
    alarms: [u8; 2],
) -> Result<()> {
    for (core, alarm) in alarms.into_iter().enumerate() {
        let owner = IrqOwner::Alarm(alarm);
        let (kind, _) = owner.ownership();
        // Exactly one claim, by the waiting core: another core's claim would share the alarm.
        let mut owners = claims
            .iter()
            .filter(|claim| claim[0] == kind && claim[2..] == [alarm, 0]);
        if owners.next() != Some(&[kind, core as u8 + 1, alarm, 0]) || owners.next().is_some() {
            return Err(format!(
                "proc{core} SCMI wait timer ALARM{alarm} is not owned by proc{core} alone"
            )
            .into());
        }
        let irq = board::alarm_irq(core, alarm)?;
        let vector = u64::from(word(vectors, core * 512 + (16 + usize::from(irq)) * 4)? & !1);
        let dispatcher = board::scmi_wait_dispatcher(core, alarm);
        let installed = vector != default
            && file.symbols().any(|s| {
                s.name() == Ok(dispatcher.as_str())
                    && s.kind() == SymbolKind::Text
                    && s.size() != 0
                    && s.address() & !1 == vector
            });
        if !installed {
            return Err(format!(
                "proc{core} SCMI wait timer ALARM{alarm} IRQ{irq} must enter {dispatcher}"
            )
            .into());
        }
    }
    Ok(())
}

/// The platform's proc0 handlers: the PERSTn detector (IRQ53) and SCMI (IRQ57). Platform init
/// arms both lines, so an image has both handlers on their vectors, or neither (no platform).
/// A handler that is missing from its vector would be masked by the default handler at its
/// first entry and the service would stop without a trace.
const PLATFORM_VECTORS: [(usize, &str); 2] =
    [(53, "__rp1_p0_PCIE_OUT"), (57, "__rp1_p0_PROC_MISC")];

/// proc1's IO_BANK1 vector holds proc1's SCMI server (`__rp1_scmi_proc1_server`) exactly when
/// the declaration names proc1 as the serving core (NOTE PLATFORM), and then next to both proc0
/// platform handlers, of which IRQ57 is the relay to it, in ISRAM (`#[resident(isram)]`). When
/// proc0 serves, IRQ57 is the server, in shared SRAM. Returns proc1's server address.
const PROC1_SCMI_VECTOR: (usize, &str) = (1, "__rp1_scmi_proc1_server");

fn check_platform_vectors(
    file: &object::File<'_>,
    vectors: &[u8],
    default: u64,
    services: Option<note::Platform>,
) -> Result<Option<u64>> {
    let mut installed = [false; 2];
    for (slot, (irq, name)) in installed.iter_mut().zip(PLATFORM_VECTORS) {
        let vector = u64::from(word(vectors, (16 + irq) * 4)? & !1);
        let handler = file
            .symbols()
            .find(|s| s.name() == Ok(name))
            .map(|s| s.address() & !1);
        if vector != default && handler != Some(vector) {
            return Err(format!(
                "proc0 platform vectors: IRQ{irq} must use {name} or the default handler"
            )
            .into());
        }
        *slot = vector != default;
    }
    if installed[0] != installed[1] {
        return Err(format!(
            "proc0 platform vectors: IRQ53 {} IRQ57 {}; both or neither must be the platform's handler",
            if installed[0] { "installed" } else { "missing" },
            if installed[1] { "installed" } else { "missing" },
        )
        .into());
    }
    let proc1_serves = services.is_some_and(|s| s.scmi_core == 1);
    let irq57 = u64::from(word(vectors, (16 + 57) * 4)? & !1);
    let relay = file
        .symbols()
        .find(|s| s.name() == Ok("__rp1_scmi_relay"))
        .map(|s| s.address() & !1);
    if installed[1] && within(irq57, 2, memory::ISRAM) != proc1_serves {
        return Err(format!(
            "proc0's IRQ57 is the SCMI {}, but the declaration names proc{} as the serving core",
            if proc1_serves { "server" } else { "relay" },
            u8::from(proc1_serves),
        )
        .into());
    }
    if installed[1] && proc1_serves && relay != Some(irq57) {
        return Err("the declaration names proc1 as the SCMI serving core, but proc0's IRQ57 is not __rp1_scmi_relay".into());
    }
    let (irq, name) = PROC1_SCMI_VECTOR;
    let vector = u64::from(word(vectors, 512 + (16 + irq) * 4)? & !1);
    let server = file
        .symbols()
        .find(|s| s.name() == Ok(name) && s.kind() == SymbolKind::Text && s.size() != 0)
        .map(|s| s.address() & !1)
        .filter(|address| *address == vector);
    match (server, proc1_serves) {
        (Some(address), true) if installed[1] => Ok(Some(address)),
        (_, true) => Err(format!(
            "the declaration names proc1 as the SCMI serving core, but proc1's IO_BANK1 vector is {} and proc0's IRQ57 {}",
            if server.is_some() { "its server" } else { "not its server" },
            if installed[1] { "is the relay" } else { "is missing" },
        )
        .into()),
        // proc0 serves: a handler on proc1's IO_BANK1 is an application handler, which the
        // ownership check below refuses.
        (_, false) => Ok(None),
    }
}

/// A section whose contents cannot change at run time: allocated, not writable and not NOBITS.
fn literal_section(section: &object::Section<'_, '_>) -> bool {
    use object::{SectionFlags, SectionKind, elf};
    matches!(
        section.kind(),
        SectionKind::Text | SectionKind::ReadOnlyData | SectionKind::ReadOnlyString
    ) && match section.flags() {
        SectionFlags::Elf { sh_flags } => {
            sh_flags & u64::from(elf::SHF_ALLOC) != 0 && sh_flags & u64::from(elf::SHF_WRITE) == 0
        }
        _ => false,
    }
}

/// The extents of the function symbols, which cover every executable section but its padding.
/// Anything else there is data, or code that the instruction checks could not attribute.
fn code_functions(file: &object::File<'_>) -> Result<Vec<Range<u64>>> {
    use object::{SectionFlags, elf};
    for symbol in file.symbols().filter(|s| s.kind() == SymbolKind::Text) {
        // An undefined function has no extent in the image.
        if symbol.is_undefined() && symbol.address() == 0 && symbol.size() == 0 {
            continue;
        }
        if symbol
            .section_index()
            .is_none_or(|index| file.section_by_index(index).is_err())
        {
            return Err(format!("function {} has no section", symbol.name()?).into());
        }
    }
    let mut functions = Vec::new();
    for section in file.sections() {
        let SectionFlags::Elf { sh_flags } = section.flags() else {
            continue;
        };
        if sh_flags & u64::from(elf::SHF_ALLOC) == 0 {
            continue;
        }
        let name = section.name()?;
        if sh_flags & u64::from(elf::SHF_EXECINSTR) == 0 {
            let own = |s: &object::Symbol| s.section_index() == Some(section.index());
            if let Some(symbol) = file
                .symbols()
                .find(|s| own(s) && s.kind() == SymbolKind::Text)
            {
                return Err(
                    format!("function {} is in {name}, not executable", symbol.name()?).into(),
                );
            }
            continue;
        }
        let (data, start) = (section.data()?, section.address());
        let section_end = start
            .checked_add(data.len() as u64)
            .ok_or("section end overflow")?;
        let mut extents = Vec::new();
        for symbol in file.symbols() {
            if symbol.section_index() != Some(section.index()) {
                continue;
            }
            match symbol.kind() {
                SymbolKind::Text if symbol.size() != 0 => {
                    let entry = symbol.address() & !1;
                    if !within(entry, symbol.size(), start..section_end) {
                        let symbol = symbol.name()?;
                        return Err(
                            format!("function {symbol} is outside executable {name}").into()
                        );
                    }
                    extents.push(entry..entry + symbol.size());
                }
                SymbolKind::Data => {
                    let symbol = symbol.name()?;
                    return Err(format!("data symbol {symbol} is in executable {name}").into());
                }
                _ => {}
            }
        }
        extents.sort_by_key(|extent| extent.start);
        let mut end = start;
        for next in extents.iter().chain([&(section_end..section_end)]) {
            let gap = end..next.start.max(end);
            if !is_padding(&data[(gap.start - start) as usize..(gap.end - start) as usize]) {
                return Err(format!(
                    "executable {name} holds {} bytes at 0x{end:08x} outside every function",
                    gap.end - gap.start
                )
                .into());
            }
            end = end.max(next.end);
        }
        functions.append(&mut extents);
    }
    Ok(functions)
}

/// Every used vector enters a function at its first instruction. A vector anywhere else would
/// run bytes that no instruction check has decoded.
fn check_vector_targets(
    file: &object::File<'_>,
    functions: &[Range<u64>],
    text: &str,
) -> Result<()> {
    let vectors = file.section_by_name(".vectors").ok_or("missing vectors")?;
    let data = vectors.data()?;
    let decoded: BTreeSet<_> = parse(text).0.into_iter().map(|ins| ins.address).collect();
    for core in 0..2 {
        // Word 0 is the initial SP. Reserved system exceptions may leave the slot empty.
        for vector in 1..80 {
            let handler = word(data, core * 512 + vector * 4)?;
            if handler == 0 && matches!(vector, 7..=10 | 13) {
                continue;
            }
            if handler & 1 == 0
                || !is_function_entry(
                    functions,
                    |address| decoded.contains(&address),
                    handler & !1,
                )
            {
                return Err(format!(
                    "proc{core} vector {vector} (0x{handler:08x}) is not the entry of a function with a decoded Thumb instruction"
                )
                .into());
            }
        }
    }
    Ok(())
}

/// `address` holds a decoded instruction and starts a function symbol with an extent: where a
/// vector or a direct call may enter code.
fn is_function_entry(
    functions: &[Range<u64>],
    decoded: impl Fn(u32) -> bool,
    address: u32,
) -> bool {
    decoded(address) && functions.iter().any(|f| f.start == u64::from(address))
}

/// The address ranges of the image's allocated sections.
fn loaded_ranges(file: &object::File<'_>) -> Result<Vec<Range<u64>>> {
    use object::{SectionFlags, elf};
    let mut loaded = Vec::new();
    for section in file.sections() {
        if let SectionFlags::Elf { sh_flags } = section.flags()
            && sh_flags & u64::from(elf::SHF_ALLOC) != 0
        {
            let start = section.address();
            let end = start
                .checked_add(section.size())
                .ok_or("section end overflow")?;
            loaded.push(start..end);
        }
    }
    Ok(loaded)
}

/// Alignment fill: lld's trap pattern, or the assembler's zeros and NOPs.
fn is_padding(gap: &[u8]) -> bool {
    let fill = |pattern: [u8; 2]| gap.chunks(2).all(|half| half == &pattern[..half.len()]);
    gap.len() < 16 && (fill([0xd4, 0xd4]) || fill([0, 0]) || fill([0x00, 0xbf]))
}

/// The disassembly without the lines outside `functions`.
fn function_lines(text: &str, functions: &[Range<u64>]) -> String {
    let inside = |line: &str| {
        let Some((address, _)) = line.trim().split_once(':') else {
            return true;
        };
        match u64::from_str_radix(address, 16) {
            Ok(address) => functions.iter().any(|extent| extent.contains(&address)),
            Err(_) => true,
        }
    };
    text.lines()
        .filter(|line| inside(line))
        .flat_map(|line| [line, "\n"])
        .collect()
}

/// The SHM_REGION records of a parsed note.
fn shm_regions<'a>(note: &Note<'a>) -> Result<Vec<note::ShmRegion<'a>>> {
    note.records()
        .filter_map(std::result::Result::ok)
        .filter(|record| record.kind == note::SHM_REGION)
        .map(|record| Ok(note::ShmRegion::parse(record.value)?))
        .collect()
}

/// Link page bytes from the first address a region may take to the end of the last one.
fn link_page_bytes(regions: &[note::ShmRegion<'_>]) -> u64 {
    let start = rp1_proto::wire::LINK_PAGE_BASE as u64;
    regions
        .iter()
        .filter(|r| r.sram_len != 0)
        .map(|r| u64::from(r.sram_offset) + u64::from(r.sram_len))
        .fold(start, u64::max)
        - start
}

/// Rejects code that computes a constant address in `gap`: shared SRAM the linker has not
/// allocated, between the image end and the fixed scratch floor. Constants are followed through
/// moves, immediate arithmetic and shifts, and PC-relative literal loads, so `floor - 0x100`
/// is caught as well as a plain literal. Heuristic, fails open: an address formed in another
/// way (or folded to a value inside the image) is not seen.
pub fn check_raw_scratch(
    text: &str,
    read_word: impl Fn(u32) -> Option<u32>,
    gap: Range<u32>,
) -> Result<()> {
    let mut found = None;
    scan_constants(&Program::new(text), read_word, |address, state| {
        if found.is_none()
            && let Some(v) = state.iter().flatten().find(|v| gap.contains(v))
        {
            found = Some((address, *v));
        }
    });
    match found {
        None => Ok(()),
        Some((address, v)) => Err(format!(
            "instruction at 0x{address:08x} computes raw shared-SRAM address 0x{v:08x} between the \
             image end 0x{:08x} and the fixed scratch floor 0x{:08x}; nothing reserves it, use a \
             .shared static",
            gap.start, gap.end
        )
        .into()),
    }
}

#[derive(Clone)]
struct Instruction {
    address: u32,
    /// The mnemonic as objdump printed it (`bhi.n`); [`mnemonic::decode`] reads it.
    op: String,
    args: String,
    after_data: bool,
}
type State = [Option<u32>; 16];
fn reg(s: &str) -> Option<usize> {
    match s.trim() {
        // objdump's aliases for r9..r12 (`sb`, `sl`, `fp`, `ip`).
        "sb" => Some(9),
        "sl" => Some(10),
        "fp" => Some(11),
        "ip" => Some(12),
        "sp" => Some(13),
        "lr" => Some(14),
        "pc" => Some(15),
        s => s
            .strip_prefix('r')?
            .parse::<usize>()
            .ok()
            .filter(|n| *n < 16),
    }
}
fn immediate(s: &str) -> Option<u32> {
    let s = s.trim().trim_start_matches('#');
    if let Some(n) = s.strip_prefix("0x") {
        u32::from_str_radix(n, 16).ok()
    } else {
        s.parse().ok()
    }
}
/// Thumb immediate shifts have a 32-bit result. RRX and register shifts stay unknown.
fn immediate_shift(op: &str, value: u32, amount: &str) -> Option<u32> {
    let amount = immediate(amount)?;
    match op {
        "lsl" if amount < 32 => Some(value << amount),
        "lsr" if (1..=32).contains(&amount) => Some(value.checked_shr(amount).unwrap_or(0)),
        "asr" if (1..=32).contains(&amount) => Some(((value as i32) >> amount.min(31)) as u32),
        "ror" if (1..32).contains(&amount) => Some(value.rotate_right(amount)),
        _ => None,
    }
}
fn target(args: &str) -> Option<u32> {
    u32::from_str_radix(args.split_whitespace().next()?, 16).ok()
}
fn bracket(args: &str, state: &State, pc: u32) -> Option<u32> {
    let b = args.split('[').nth(1)?.split(']').next()?;
    let mut p = b.split(',');
    let r = reg(p.next()?)?;
    let value = if r == 15 { (pc + 4) & !3 } else { state[r]? };
    let offset = p
        .next()
        .map(|v| immediate(v).or_else(|| state[reg(v)?]))
        .unwrap_or(Some(0))?;
    if p.next().is_some() {
        return None;
    }
    value.checked_add(offset)
}
/// `[pc]` or `[pc, #imm]`: an immediate offset from the instruction's own address.
fn pc_literal(args: &str) -> bool {
    let Some(b) = args.split('[').nth(1).and_then(|b| b.split(']').next()) else {
        return false;
    };
    let mut p = b.split(',');
    reg(p.next().unwrap_or("")) == Some(15)
        && p.next().is_none_or(|v| v.trim().starts_with('#'))
        && p.next().is_none()
}
fn parse(text: &str) -> (Vec<Instruction>, Vec<usize>) {
    let mut instructions = Vec::new();
    let mut roots = Vec::new();
    let mut after_data = false;
    for line in text.lines() {
        if line.trim() == "..." {
            after_data = true;
        }
        if line.trim_end().ends_with(">:") {
            roots.push(instructions.len());
            continue;
        }
        let Some((a, rest)) = line.trim().split_once(':') else {
            continue;
        };
        let Ok(address) = u32::from_str_radix(a.trim(), 16) else {
            continue;
        };
        let body = rest.split('@').next().unwrap().trim();
        let mut p = body.splitn(2, char::is_whitespace);
        let op = p.next().unwrap_or("");
        if op.is_empty() || op.starts_with('.') || op == "undefined" {
            after_data = true;
            continue;
        }
        instructions.push(Instruction {
            address,
            op: op.to_string(),
            args: p.next().unwrap_or("").trim().to_string(),
            after_data: std::mem::take(&mut after_data),
        });
    }
    (instructions, roots)
}
/// The comma-separated operands, trimmed (a register list or bracket is split as well).
fn operands(args: &str) -> Vec<&str> {
    args.split(',').map(str::trim).collect()
}
/// The registers of a `{...}` list (`push`, `pop`, `ldm`, `stm`).
fn register_list(args: &str) -> impl Iterator<Item = usize> + '_ {
    args.split('{')
        .nth(1)
        .and_then(|l| l.split('}').next())
        .into_iter()
        .flat_map(|l| l.split(','))
        .filter_map(reg)
}
/// The exclusive loads and stores, as [`mnemonic::decode`] gives their base.
const EXCLUSIVES: [&str; 8] = [
    "ldrex", "ldrexb", "ldrexh", "ldrexd", "strex", "strexb", "strexh", "strexd",
];
/// The registers an AAPCS call may change (caller-saved, and LR): only [`scan_constants`]'s
/// guess; the proof forgets every register at a call ([`Effect::Call`]).
const CALL_CLOBBERED: [usize; 6] = [0, 1, 2, 3, 12, 14];
/// Registers an instruction writes, as far as its operands tell. It is the exact write set of the
/// exclusive loads and stores; for an unmodelled instruction ([`Effect::Unmodelled`]) it is a
/// guess that only [`scan_constants`], which proves nothing,
/// relies on. `op` is the base mnemonic.
fn written(op: &str, args: &str, parts: &[&str]) -> Vec<usize> {
    let no_dest = [
        "str", "stm", "push", "cmp", "cmn", "tst", "teq", "it", "dmb", "dsb", "isb", "nop", "cps",
        "sev", "wfe", "wfi", "clrex", "bkpt", "svc", "pld", "msr",
    ];
    if matches!(op, "bl" | "blx") {
        return CALL_CLOBBERED.to_vec();
    }
    if op.starts_with("ldm") || op == "pop" {
        return register_list(args).collect();
    }
    // Before the stores: STREX writes its status register, LDREXD two registers.
    let n = if op.starts_with("strex") {
        1
    } else if no_dest.iter().any(|p| op.starts_with(p)) {
        0
    } else if matches!(
        op,
        "ldrd" | "ldrexd" | "umull" | "smull" | "umlal" | "smlal"
    ) {
        2
    } else {
        1
    };
    parts.iter().take(n).filter_map(|p| reg(p)).collect()
}

/// Where control goes after an instruction. A conditional instruction also falls through.
///
/// The analysis models compiler-generated code in which an unresolved indirect transfer targets
/// a function entry (entries are seeded unknown) and `bx lr` / pop-pc forms return to the
/// caller; hand-written assembly that violates this is outside what the proof covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flow {
    /// To the next instruction only. Calls return there.
    Next,
    /// A direct branch (`b`, `cbz`, `cbnz`) to the address objdump printed.
    Branch(Option<u32>),
    /// `tbb` (1-byte entries) or `tbh` (2-byte entries).
    Table(u32),
    /// Out of the function: `bx lr`, `pop {..., pc}`, `ldm sp!, {..., pc}`, `ldr pc, [sp], #4`
    /// and `mov pc, lr`.
    Return,
    /// Any other write to the PC: a target computed at run time.
    Computed,
}

fn flow(mnemonic: Mnemonic<'_>, args: &str, parts: &[&str]) -> Flow {
    let first = parts.first().and_then(|p| reg(p));
    let pops_pc = || register_list(args).any(|r| r == 15);
    match mnemonic.base {
        "b" => Flow::Branch(target(args)),
        "cbz" | "cbnz" => Flow::Branch(parts.get(1).and_then(|a| target(a))),
        "tbb" => Flow::Table(1),
        "tbh" => Flow::Table(2),
        "bl" | "blx" => Flow::Next,
        "bx" if first == Some(14) => Flow::Return,
        "bx" => Flow::Computed,
        "pop" if pops_pc() => Flow::Return,
        "ldm" | "ldmia" | "ldmfd" if pops_pc() && parts.first() == Some(&"sp!") => Flow::Return,
        op if op.starts_with("ldm") && pops_pc() => Flow::Computed,
        "ldr" if matches!(parts, ["pc", "[sp]", "#4"]) => Flow::Return,
        "mov" if matches!(parts, ["pc", "lr"]) => Flow::Return,
        // Stores and comparisons read their first operand.
        op if op.starts_with("str") || matches!(op, "cmp" | "cmn" | "tst" | "teq") => Flow::Next,
        _ if first == Some(15) => Flow::Computed,
        _ => Flow::Next,
    }
}

/// What [`known_values`] knows on an edge between two adjacent instructions, besides the
/// register values and bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fact {
    /// The flags were set by `cmp register, #limit`, and `registers` (a bit mask) still hold the
    /// compared value (`mov` copies it). A following `bhi` bounds them on its fall-through edge;
    /// a `movhi` of an immediate into one of them bounds it by the larger of the two.
    Compared { registers: u16, limit: u32 },
    /// `register = base + 4 * index` with `index` in `first..=last`: a following
    /// `mov pc, register` enters a table of 4-byte branches at `base` (the shape LLVM emits for a
    /// Thumb-2 switch that does not use TBB/TBH).
    BranchTable {
        register: usize,
        base: u32,
        first: u32,
        last: u32,
    },
}

/// PC advances by twice the unsigned table entry, independent of the table's base register.
fn table_successors(
    ins: &Instruction,
    width: u32,
    state: &State,
    bounds: &State,
    by_address: &BTreeMap<u32, usize>,
    read_word: &impl Fn(u32) -> Option<u32>,
) -> Option<Vec<usize>> {
    let mut args = ins
        .args
        .strip_prefix('[')?
        .strip_suffix(']')?
        .split(',')
        .map(str::trim);
    let base = reg(args.next()?)?;
    let index = reg(args.next()?)?;
    match (width, args.next(), args.next()) {
        (1, None, None) | (2, Some("lsl #1"), None) => {}
        _ => return None,
    }
    let pc = ins.address.checked_add(4)?;
    let base = if base == 15 { pc } else { state[base]? };
    let indexes = if let Some(index) = state[index] {
        index..=index
    } else {
        // A bounded compiler switch may have padding after its last entry.
        let limit = bounds[index].filter(|&limit| limit <= u32::from(u16::MAX))?;
        0..=limit
    };
    let mask = if width == 1 {
        u32::from(u8::MAX)
    } else {
        u32::from(u16::MAX)
    };
    indexes
        .map(|index| {
            let entry = base.checked_add(width.checked_mul(index)?)?;
            if width == 2 && !entry.is_multiple_of(2) {
                return None;
            }
            let word = read_word(entry & !3)?;
            let offset = (word >> (8 * (entry % 4))) & mask;
            let address = pc.checked_add(2 * offset)?;
            by_address.get(&address).copied()
        })
        .collect()
}

/// The targets of an inline `tbb [pc, rN]` / `tbh [pc, rN, lsl #1]` table whose index has no
/// proven bound, from its extent as the assembler records it: a data mapping symbol (`$d`) right
/// after the instruction, up to the next mapping symbol. The index is taken to be within that
/// table, as the compiler lays it out. Every entry must land on a decoded instruction after the
/// table, in any function; the last byte of a TBB table may be its alignment padding and counts
/// only when it lands on one. `None` when any of this is missing, or when the index has a known
/// value or bound (whose entries [`table_successors`] could not decode): the caller then keeps
/// every target the entry width allows.
fn table_by_mapping(
    ins: &Instruction,
    width: u32,
    (state, bounds): (&State, &State),
    mapping: &hot_exits::Mapping,
    by_address: &BTreeMap<u32, usize>,
    read_word: &impl Fn(u32) -> Option<u32>,
) -> Option<Vec<usize>> {
    let mut args = ins
        .args
        .strip_prefix('[')?
        .strip_suffix(']')?
        .split(',')
        .map(str::trim);
    if reg(args.next()?)? != 15 {
        return None;
    }
    // Only an index with no evidence at all: a known value or bound that did not decode keeps
    // the fallback, which reaches every entry the bound allows.
    let index = reg(args.next()?)?;
    if state[index].is_some() || bounds[index].is_some() {
        return None;
    }
    match (width, args.next(), args.next()) {
        (1, None, None) | (2, Some("lsl #1"), None) => {}
        _ => return None,
    }
    let start = ins.address.checked_add(4)?;
    if mapping.get(&start) != Some(&true) {
        return None;
    }
    let (&end, _) = mapping.range(start + 1..).next()?;
    let length = end - start;
    if length == 0 || !length.is_multiple_of(2) {
        return None;
    }
    let mask = if width == 1 { 0xff } else { 0xffff };
    let mut targets = Vec::new();
    for entry in (start..end).step_by(width as usize) {
        let word = read_word(entry & !3)?;
        let target = start.checked_add(2 * ((word >> (8 * (entry % 4))) & mask))?;
        let index = by_address.get(&target).filter(|_| target >= end).copied();
        match index {
            Some(index) => targets.push(index),
            None if width == 1 && entry + 1 == end => {}
            None => return None,
        }
    }
    (!targets.is_empty()).then_some(targets)
}

/// The entries of a branch table that `mov pc, register` enters, if the edge into the
/// instruction carries [`Fact::BranchTable`] for that register. Only MOV: `add pc, register`
/// adds the PC itself and lands elsewhere.
fn branch_table_successors(
    op: &str,
    parts: &[&str],
    fact: Option<Fact>,
    by_address: &BTreeMap<u32, usize>,
) -> Option<Vec<usize>> {
    let Some(Fact::BranchTable {
        register,
        base,
        first,
        last,
    }) = fact
    else {
        return None;
    };
    match (op, parts) {
        ("mov", [pc, target]) if reg(pc) == Some(15) && reg(target) == Some(register) => {}
        _ => return None,
    }
    (first..=last)
        .map(|index| {
            by_address
                .get(&base.checked_add(index.checked_mul(4)?)?)
                .copied()
        })
        .collect()
}

/// The disassembly as both analyses read it.
#[derive(Clone)]
struct Program {
    instructions: Vec<Instruction>,
    /// The index of each function's first instruction, ascending.
    roots: Vec<usize>,
    /// Further instructions an analysis starts at with nothing known: the targets of direct
    /// calls ([`call_targets`]).
    seeds: Vec<usize>,
    by_address: BTreeMap<u32, usize>,
}

impl Program {
    fn new(text: &str) -> Self {
        let (instructions, roots) = parse(text);
        let by_address = instructions
            .iter()
            .enumerate()
            .map(|(i, x)| (x.address, i))
            .collect();
        Self {
            instructions,
            roots,
            seeds: Vec::new(),
            by_address,
        }
    }

    /// The instructions `range` alone, as one function that starts at its first instruction.
    fn part(&self, range: Range<usize>) -> Self {
        let instructions = self.instructions[range].to_vec();
        let by_address = instructions
            .iter()
            .enumerate()
            .map(|(i, x)| (x.address, i))
            .collect();
        Self {
            instructions,
            roots: vec![0],
            seeds: Vec::new(),
            by_address,
        }
    }

    /// Where an analysis starts with nothing known: every function entry and the first
    /// instruction.
    fn entries(&self) -> impl Iterator<Item = usize> + '_ {
        self.roots
            .iter()
            .chain(&self.seeds)
            .copied()
            .chain(std::iter::once(0))
            .filter(|&i| i < self.instructions.len())
    }

    fn is_entry(&self, i: usize) -> bool {
        self.roots.binary_search(&i).is_ok()
    }

    /// The instructions of the function that contains instruction `i`.
    fn function_of(&self, i: usize) -> Range<usize> {
        let k = self.roots.partition_point(|&root| root <= i);
        let start = k.checked_sub(1).map_or(0, |k| self.roots[k]);
        start
            ..self
                .roots
                .get(k)
                .copied()
                .unwrap_or(self.instructions.len())
    }

    /// Every function as a range of instructions, including the code before the first entry.
    fn functions(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        let bounds: Vec<usize> = std::iter::once(0)
            .chain(self.roots.iter().copied())
            .chain(std::iter::once(self.instructions.len()))
            .collect();
        (0..bounds.len() - 1).map(move |k| bounds[k]..bounds[k + 1])
    }

    /// The next instruction, if control can continue there after instruction `i`.
    fn fallthrough(&self, i: usize, step: &Step<'_>) -> Option<usize> {
        let conditional = step.mnemonic.is_conditional();
        let falls_through = match step.flow {
            Flow::Next => true,
            Flow::Branch(_) => conditional || matches!(step.op(), "cbz" | "cbnz"),
            Flow::Table(_) | Flow::Return | Flow::Computed => conditional,
        };
        (falls_through && i + 1 < self.instructions.len()).then_some(i + 1)
    }

    /// Whether instruction `j` directly follows instruction `i` in memory, with no data between.
    fn adjacent(&self, i: usize, j: usize) -> bool {
        !self.instructions[j].after_data
            && matches!(
                self.instructions[j]
                    .address
                    .checked_sub(self.instructions[i].address),
                Some(2 | 4)
            )
    }
}

/// One instruction, decoded.
struct Step<'a> {
    ins: &'a Instruction,
    mnemonic: Mnemonic<'a>,
    /// The comma-separated operands.
    parts: Vec<&'a str>,
    flow: Flow,
}

impl<'a> Step<'a> {
    fn new(ins: &'a Instruction) -> Self {
        let mnemonic = mnemonic::decode(&ins.op);
        let parts = operands(&ins.args);
        let flow = flow(mnemonic, &ins.args, &parts);
        Self {
            ins,
            mnemonic,
            parts,
            flow,
        }
    }

    /// The base mnemonic.
    fn op(&self) -> &'a str {
        self.mnemonic.base
    }

    /// The first operand, if it is a register.
    fn dest(&self) -> Option<usize> {
        self.parts.first().and_then(|s| reg(s))
    }

    /// Whether the instruction writes its address base back (`[rN, #i]!`, `[rN], #i`).
    fn writes_back(&self) -> bool {
        self.ins.args.contains('!') || self.ins.args.contains("],")
    }

    /// The register written back, if it can be read.
    fn writeback_base(&self) -> Option<usize> {
        let base = self.ins.args.split('[').nth(1).unwrap_or(&self.ins.args);
        base.split([',', '!', ']']).next().and_then(reg)
    }
}

/// What [`transfer`] did with an instruction.
enum Effect {
    /// Wrote these registers; their values are in the state, and none of them has a bound.
    Wrote(Vec<usize>),
    /// Wrote `register` with a value that is not known, but is at most `bound` (`and` with an
    /// immediate mask, `ubfx`, narrow loads).
    Bounded { register: usize, bound: Option<u32> },
    /// Not modelled: may have written these registers. The state is unchanged; each analysis
    /// decides what this means for it.
    Unmodelled(Vec<usize>),
    /// A call (`bl`, `blx`), run or not. Nothing tells what the callee writes: an outlined helper
    /// (opt-level "z"), a veneer, a register target or a wrapper that branches on may write any
    /// register, callee-saved ones and sp included. The state is unchanged; the proof forgets
    /// every value and bound. [`scan_constants`] assumes AAPCS: a heuristic that can miss as
    /// well as over-report, and never supplies the exclusive proof.
    Call,
}

/// The register values after an instruction, for every instruction the analyses model. A
/// write-back of the address base is not part of it ([`Step::writes_back`]).
fn transfer(step: &Step<'_>, state: &mut State, read_word: &impl Fn(u32) -> Option<u32>) -> Effect {
    // Whether a conditional instruction executes is not modelled: it writes what its
    // unconditional form writes, with values that are not known (old or new). One that is not
    // modelled stays so. A conditional branch writes no register.
    if step.mnemonic.is_conditional() && step.op() != "b" {
        let mut executed = *state;
        return match transfer_executed(step, &mut executed, read_word) {
            Effect::Wrote(registers) => {
                for &r in &registers {
                    state[r] = None;
                }
                Effect::Wrote(registers)
            }
            Effect::Bounded { register, .. } => {
                state[register] = None;
                Effect::Wrote(vec![register])
            }
            unmodelled @ (Effect::Unmodelled(_) | Effect::Call) => unmodelled,
        };
    }
    transfer_executed(step, state, read_word)
}

/// [`transfer`] for an instruction that executes.
fn transfer_executed(
    step: &Step<'_>,
    state: &mut State,
    read_word: &impl Fn(u32) -> Option<u32>,
) -> Effect {
    let (ins, op, parts) = (step.ins, step.op(), step.parts.as_slice());
    let dest = step.dest();
    let wrote = |dest: Option<usize>| Effect::Wrote(dest.into_iter().collect());
    match op {
        // IT only sets which of the next instructions execute.
        op if mnemonic::is_it(op) => wrote(None),
        "mov" | "movs" | "movw" => {
            if let Some(r) = dest {
                state[r] = match parts {
                    [_, source] => immediate(source).or_else(|| state[reg(source)?]),
                    // GNU objdump can print immediate shifts as a shifted MOV.
                    [_, source, shift] if op != "movw" => (|| {
                        let (op, amount) = shift.split_once(char::is_whitespace)?;
                        immediate_shift(op, state[reg(source)?]?, amount)
                    })(),
                    _ => None,
                };
            }
            wrote(dest)
        }
        "lsl" | "lsls" | "lsr" | "lsrs" | "asr" | "asrs" | "ror" | "rors" => {
            if let Some(r) = dest {
                state[r] = match parts {
                    [_, source, amount] => reg(source)
                        .and_then(|s| state[s])
                        .and_then(|value| immediate_shift(op.trim_end_matches('s'), value, amount)),
                    _ => None,
                };
            }
            wrote(dest)
        }
        "movt" => {
            if let Some(r) = dest {
                state[r] =
                    state[r].and_then(|lo| Some((lo & 0xffff) | (immediate(parts.get(1)?)? << 16)));
            }
            wrote(dest)
        }
        "add" | "adds" | "addw" | "sub" | "subs" | "subw" => {
            if let Some(r) = dest {
                state[r] = (|| {
                    let (base, offset) = if parts.len() == 2 {
                        (state[r]?, immediate(parts[1])?)
                    } else {
                        let base = match reg(parts[1])? {
                            // ADR: relative to the word-aligned PC.
                            15 => ins.address.checked_add(4)? & !3,
                            base => state[base]?,
                        };
                        (base, immediate(parts.get(2)?)?)
                    };
                    if op.starts_with("add") {
                        base.checked_add(offset)
                    } else {
                        base.checked_sub(offset)
                    }
                })();
            }
            wrote(dest)
        }
        "ldr" => {
            if let Some(r) = dest {
                // Fold only PC-relative literal-pool loads. A load through any other register
                // reads memory whose run-time value the checker cannot know.
                state[r] = if pc_literal(&ins.args) {
                    bracket(&ins.args, state, ins.address).and_then(read_word)
                } else {
                    None
                };
            }
            wrote(dest)
        }
        "and" | "ands" | "ubfx" | "ldrb" | "ldrh" | "ldrsb" | "ldrsh" => {
            let Some(register) = dest else {
                return wrote(None);
            };
            state[register] = None;
            let bound = match (op, parts) {
                ("and" | "ands", [_, mask] | [_, _, mask]) => immediate(mask),
                ("ubfx", [_, _, _, width]) => immediate(width)
                    .filter(|n| (1..=32).contains(n))
                    .map(|n| u32::MAX >> (32 - n)),
                _ => None,
            };
            Effect::Bounded { register, bound }
        }
        "bl" | "blx" => Effect::Call,
        // Control flow only; see `flow`.
        "b" | "bx" | "cbz" | "cbnz" | "tbb" | "tbh" => wrote(None),
        // The base of a store with writeback is not part of the transfer.
        "cmp" | "cmn" | "tst" | "teq" | "str" | "strb" | "strh" | "strd" | "dmb" | "dsb"
        | "isb" | "nop" | "yield" | "cpsid" | "cpsie" | "sev" | "wfe" | "wfi" | "clrex" => {
            wrote(None)
        }
        // Write only their destination. The logger reads IPSR and flips its turn word between
        // the literal load of its counter and the exclusive increment; at opt-level "z" its
        // inlined copy computes a `clz` there.
        "mrs" | "eor" | "eors" | "clz" => {
            if let Some(r) = dest {
                state[r] = None;
            }
            wrote(dest)
        }
        // The loaded value, or the store's status (LDREXD loads two registers).
        op if EXCLUSIVES.contains(&op) => {
            let registers = written(op, &ins.args, parts);
            for &r in &registers {
                state[r] = None;
            }
            Effect::Wrote(registers)
        }
        _ => Effect::Unmodelled(written(op, &ins.args, parts)),
    }
}

/// The fail-closed must-analysis behind [`check_exclusives`]: for each instruction, the register
/// values known on entry to it (before it runs) on every path that reaches it, or `None` for an
/// instruction no path reaches.
///
/// An unmodelled instruction and a base write-back forget every register. A TBB/TBH whose index
/// has a proven bound follows the entries the bound allows; one without a bound follows every
/// entry of its table when the table's extent is recorded by mapping symbols (`mapping`, see
/// [`table_by_mapping`]), with the registers it has, wherever the entries land. A jump whose
/// targets cannot be decoded may reach any instruction of its function (a computed jump) or any
/// instruction within its entry range (TBB/TBH), with nothing known. Next to the values it
/// tracks unsigned upper bounds and what the edge from the previous instruction carries
/// ([`Fact`]), which together resolve the switch tables the compiler emits.
///
/// Assumptions (docs/build.md): an unbounded table's index stays within the table the mapping
/// symbols delimit, as the compiler lays it out; and computed jumps stay inside their function
/// or enter another function at its entry, where nothing is known anyway: compilers emit them
/// for switches and tail calls only. Function extents are the headings of the listing.
fn known_values(
    program: &Program,
    mapping: &hot_exits::Mapping,
    read_word: impl Fn(u32) -> Option<u32>,
) -> Vec<Option<State>> {
    flow_analysis(program, mapping, read_word).states
}

/// What [`flow_analysis`] proves.
struct Flows {
    /// [`known_values`].
    states: Vec<Option<State>>,
    /// The targets of every table branch and computed jump whose targets the analysis decoded,
    /// by instruction index. A jump that is missing could go anywhere.
    jumps: BTreeMap<usize, Vec<usize>>,
}

/// [`known_values`] and the jump targets it resolves on the way.
fn flow_analysis(
    program: &Program,
    mapping: &hot_exits::Mapping,
    read_word: impl Fn(u32) -> Option<u32>,
) -> Flows {
    let instructions = &program.instructions;
    let mut states: Vec<Option<State>> = vec![None; instructions.len()];
    let mut jumps = BTreeMap::new();
    let mut bounds_at = vec![[None; 16]; instructions.len()];
    let mut facts_at: Vec<Option<Fact>> = vec![None; instructions.len()];
    let mut queue = VecDeque::new();
    for i in program.entries() {
        states[i] = Some([None; 16]);
        queue.push_back(i);
    }
    while let Some(i) = queue.pop_front() {
        let step = Step::new(&instructions[i]);
        let (ins, op, parts) = (step.ins, step.op(), step.parts.as_slice());
        let mut state = states[i].unwrap();
        let mut bounds = bounds_at[i];
        // `movhi rd, #imm` after `cmp rd, #limit`: rd is `imm`, or at most `limit` where the
        // condition does not hold (the clamp LLVM emits before a switch).
        let clamp = match (op, parts, facts_at[i]) {
            ("mov", [dest, value], Some(Fact::Compared { registers, limit }))
                if step.mnemonic.condition == Some("hi") =>
            {
                reg(dest)
                    .zip(immediate(value))
                    .filter(|&(d, _)| registers & 1 << d != 0)
                    .map(|(d, value)| (d, limit.max(value)))
            }
            _ => None,
        };
        if let Some((register, bound)) = clamp {
            state[register] = None;
            bounds[register] = Some(bound);
        } else {
            match transfer(&step, &mut state, &read_word) {
                Effect::Wrote(registers) => {
                    for r in registers {
                        bounds[r] = None;
                    }
                }
                Effect::Bounded { register, bound } => bounds[register] = bound,
                Effect::Unmodelled(_) | Effect::Call => {
                    state.fill(None);
                    bounds.fill(None);
                }
            }
        }
        let writeback = step.writes_back();
        if writeback {
            state.fill(None);
            bounds.fill(None);
        }

        let mut successors = Vec::new();
        // Targets that could not be decoded are entered with nothing known.
        let mut unknown_targets = false;
        match step.flow {
            Flow::Branch(target) => {
                successors.extend(target.and_then(|a| program.by_address.get(&a)).copied());
            }
            Flow::Table(width) => {
                if let Some(targets) =
                    table_successors(ins, width, &state, &bounds, &program.by_address, &read_word)
                {
                    jumps.insert(i, targets.clone());
                    successors = targets;
                } else if let Some(targets) = table_by_mapping(
                    ins,
                    width,
                    (&state, &bounds),
                    mapping,
                    &program.by_address,
                    &read_word,
                ) {
                    // Every entry of the table, with the registers it has, wherever it lands.
                    successors = targets;
                } else {
                    jumps.remove(&i);
                    // Any decoded forward target within the entry width may be reached.
                    unknown_targets = true;
                    let pc = ins.address.saturating_add(4);
                    let max = if width == 1 {
                        u32::from(u8::MAX)
                    } else {
                        u32::from(u16::MAX)
                    };
                    successors.extend(
                        program
                            .by_address
                            .range(pc..=pc.saturating_add(2 * max))
                            .map(|(_, &j)| j),
                    );
                }
            }
            Flow::Computed => {
                if let Some(targets) =
                    branch_table_successors(op, parts, facts_at[i], &program.by_address)
                {
                    jumps.insert(i, targets.clone());
                    successors = targets;
                } else {
                    jumps.remove(&i);
                    unknown_targets = true;
                    successors.extend(program.function_of(i));
                }
            }
            Flow::Next | Flow::Return => {}
        }
        let fallthrough = program.fallthrough(i, &step);
        let adjacent = fallthrough.is_some_and(|j| program.adjacent(i, j));
        let compared = |registers: fn(u16) -> u16| match facts_at[i] {
            Some(Fact::Compared {
                registers: r,
                limit,
            }) if registers(r) != 0 => Some(Fact::Compared {
                registers: registers(r),
                limit,
            }),
            _ => None,
        };
        let fact = match (op, parts) {
            _ if !adjacent => None,
            // The clamp writes only its register, keeps the flags, and the bound is in `bounds`.
            _ if clamp.is_some() => {
                let register = clamp.unwrap().0;
                facts_at[i].and_then(|fact| match fact {
                    Fact::Compared { registers, limit } if registers & !(1 << register) != 0 => {
                        Some(Fact::Compared {
                            registers: registers & !(1 << register),
                            limit,
                        })
                    }
                    _ => None,
                })
            }
            _ if step.mnemonic.is_conditional() => None,
            ("cmp", [r, limit]) => {
                reg(r)
                    .zip(immediate(limit))
                    .map(|(register, limit)| Fact::Compared {
                        registers: 1 << register,
                        limit,
                    })
            }
            // Stores and IT keep the flags and the registers.
            ("str" | "strb" | "strh" | "strd", _) if !writeback => compared(|r| r),
            ("it", _) => compared(|r| r),
            // A register copy keeps the flags; the destination holds the value if the source does.
            ("mov", [dest, source]) => match (reg(dest), reg(source), facts_at[i]) {
                (Some(d), Some(s), Some(Fact::Compared { registers, limit })) => {
                    let registers = if registers & 1 << s != 0 {
                        registers | 1 << d
                    } else {
                        registers & !(1 << d)
                    };
                    (registers != 0).then_some(Fact::Compared { registers, limit })
                }
                _ => None,
            },
            ("add", [target, base, index, "lsl #2"]) => (|| {
                let (register, index) = (reg(target)?, reg(index)?);
                if reg(base)? != register || index == register {
                    return None;
                }
                // Values before this instruction.
                let (entry, entry_bounds) = (states[i]?, bounds_at[i]);
                let (first, last) = match entry[index] {
                    Some(index) => (index, index),
                    None => (
                        0,
                        entry_bounds[index].filter(|&l| l <= u32::from(u16::MAX))?,
                    ),
                };
                Some(Fact::BranchTable {
                    register,
                    base: entry[register]?,
                    first,
                    last,
                })
            })(),
            _ => None,
        };
        let mut fallthrough_bounds = if adjacent { bounds } else { [None; 16] };
        if adjacent
            && op == "b"
            && step.mnemonic.condition == Some("hi")
            && let Some(Fact::Compared { registers, limit }) = facts_at[i]
        {
            for register in (0..16).filter(|r| registers & 1 << r != 0) {
                fallthrough_bounds[register] =
                    Some(bounds[register].map_or(limit, |old| old.min(limit)));
            }
        }
        let (branch_state, branch_bounds) = if unknown_targets {
            ([None; 16], [None; 16])
        } else {
            (state, bounds)
        };
        let edges = successors
            .into_iter()
            .map(|next| (next, branch_state, branch_bounds, None))
            .chain(fallthrough.map(|next| (next, state, fallthrough_bounds, fact)));
        for (next, state, bounds, fact) in edges {
            let (merged, merged_bounds, merged_fact) = match states[next] {
                None => (state, bounds, fact),
                Some(old) => (
                    // A value survives only if every path agrees.
                    core::array::from_fn(|r| if old[r] == state[r] { old[r] } else { None }),
                    // Both paths must bound the index. Use the larger of their bounds.
                    core::array::from_fn(|r| {
                        bounds_at[next][r]
                            .or(old[r])
                            .zip(bounds[r].or(state[r]))
                            .map(|(a, b)| a.max(b))
                    }),
                    if facts_at[next] == fact { fact } else { None },
                ),
            };
            if states[next] != Some(merged)
                || bounds_at[next] != merged_bounds
                || facts_at[next] != merged_fact
            {
                states[next] = Some(merged);
                bounds_at[next] = merged_bounds;
                facts_at[next] = merged_fact;
                queue.push_back(next);
            }
        }
    }
    Flows { states, jumps }
}

/// The may-analysis behind [`check_raw_scratch`]: calls `visit(address, after)` with the
/// register values after each instruction it reaches. It keeps a constant that some path
/// computes, unless two paths compute different ones, so it finds more constants than
/// [`known_values`] but proves nothing.
///
/// An unmodelled or conditional instruction forgets only the registers it may write. It
/// follows no table or computed jump; instead, the code of a function that nothing else
/// reaches (its switch cases) is entered with the merged state of the function's jumps, as
/// the registers do not change across a jump. It does not fall through into the next
/// function (after a call that does not return).
fn scan_constants(
    program: &Program,
    read_word: impl Fn(u32) -> Option<u32>,
    mut visit: impl FnMut(u32, &State),
) {
    let instructions = &program.instructions;
    let mut states: Vec<Option<State>> = vec![None; instructions.len()];
    // Registers that reached an instruction with two different constants.
    let mut conflicts = vec![0u16; instructions.len()];
    let mut queue = VecDeque::new();
    for i in program.entries() {
        states[i] = Some([None; 16]);
        queue.push_back(i);
    }
    loop {
        while let Some(i) = queue.pop_front() {
            let step = Step::new(&instructions[i]);
            let mut state = states[i].unwrap();
            match transfer(&step, &mut state, &read_word) {
                Effect::Unmodelled(registers) => {
                    for r in registers {
                        state[r] = None;
                    }
                }
                Effect::Call => {
                    for r in CALL_CLOBBERED {
                        state[r] = None;
                    }
                }
                Effect::Wrote(_) | Effect::Bounded { .. } => {}
            }
            if step.writes_back() {
                match step.writeback_base() {
                    Some(r) => state[r] = None,
                    None => state.fill(None),
                }
            }
            visit(step.ins.address, &state);

            let target = match step.flow {
                Flow::Branch(target) => target.and_then(|a| program.by_address.get(&a)).copied(),
                _ => None,
            };
            let fallthrough = program
                .fallthrough(i, &step)
                .filter(|&j| !program.is_entry(j));
            // A register written with a constant here is no longer a merge conflict.
            let mask = (0..16)
                .filter(|r| conflicts[i] & (1 << r) != 0 && state[*r].is_none())
                .fold(0u16, |m, r| m | (1 << r));
            for next in target.into_iter().chain(fallthrough) {
                let (merged, merged_mask) = match states[next] {
                    None => (state, mask),
                    // Keep a constant that some path computes, unless two paths compute
                    // different ones (then the register stays a conflict for good).
                    Some(old) => {
                        let mut m = conflicts[next] | mask;
                        for r in 0..16 {
                            if matches!((old[r], state[r]), (Some(a), Some(b)) if a != b) {
                                m |= 1 << r;
                            }
                        }
                        let merged = core::array::from_fn(|r| {
                            if m & (1 << r) != 0 {
                                None
                            } else {
                                old[r].or(state[r])
                            }
                        });
                        (merged, m)
                    }
                };
                if states[next] != Some(merged) || conflicts[next] != merged_mask {
                    states[next] = Some(merged);
                    conflicts[next] = merged_mask;
                    queue.push_back(next);
                }
            }
        }
        // Seed each function's unreached code with the merged state of its table and computed
        // jumps.
        for function in program.functions() {
            let mut table: Option<State> = None;
            for i in function.clone() {
                let ins = &instructions[i];
                let jump = flow(mnemonic::decode(&ins.op), &ins.args, &operands(&ins.args));
                if let (Flow::Table(_) | Flow::Computed, Some(s)) = (jump, states[i]) {
                    table = Some(match table {
                        None => s,
                        Some(t) => core::array::from_fn(|r| if t[r] == s[r] { t[r] } else { None }),
                    });
                }
            }
            if let Some(t) = table {
                for i in function {
                    if states[i].is_none() {
                        states[i] = Some(t);
                        queue.push_back(i);
                    }
                }
            }
        }
        if queue.is_empty() {
            break;
        }
    }
}
/// Every exclusive instruction must target private DSRAM by a value [`known_values`] proves.
/// Unknown exclusive targets fail closed.
pub fn check_exclusives(text: &str, read_word: impl Fn(u32) -> Option<u32>) -> Result<usize> {
    check_exclusives_mapped(text, &hot_exits::Mapping::new(), read_word)
}

/// [`check_exclusives`] with the image's mapping symbols (address → data), which delimit the
/// tables of TBB/TBH without a proven index bound.
fn check_exclusives_mapped(
    text: &str,
    mapping: &hot_exits::Mapping,
    read_word: impl Fn(u32) -> Option<u32>,
) -> Result<usize> {
    prove_exclusives(Program::new(text), &Entries::Headings, mapping, read_word)
}

/// What a direct call may enter.
enum Entries<'a> {
    /// A listing alone: an instruction with a heading. A target that is not in the listing is
    /// taken to be outside the code checked. Headings include local labels, so this is weaker
    /// than [`Entries::Image`].
    Headings,
    /// An image: a target inside one of its loaded sections must be a decoded instruction at
    /// the start of a function symbol with an extent, as a vector must
    /// ([`is_function_entry`]). A target outside them is not code of the image.
    Image {
        functions: &'a [Range<u64>],
        loaded: &'a [Range<u64>],
    },
}

/// The exclusive check of both [`check_exclusives`] and [`check_instructions`]: the listing
/// must fit the analysis's model, then every exclusive must be proven private.
fn prove_exclusives(
    mut program: Program,
    entries: &Entries<'_>,
    mapping: &hot_exits::Mapping,
    read_word: impl Fn(u32) -> Option<u32>,
) -> Result<usize> {
    it_slots_are_predicated(&program)?;
    program.seeds = call_targets(&program, entries)?;
    exclusives(&program, &known_values(&program, mapping, read_word))
}

/// The instructions direct calls enter, which the analysis also enters with nothing known. A
/// call must name the entry of a function ([`Entries`]): anywhere else it would run bytes on a
/// path the analysis does not follow (the middle of a function, of an instruction, data or
/// alignment fill).
fn call_targets(program: &Program, entries: &Entries<'_>) -> Result<Vec<usize>> {
    let mut seeds = Vec::new();
    for ins in &program.instructions {
        if !matches!(mnemonic::decode(&ins.op).base, "bl" | "blx") {
            continue;
        }
        let Some(target) = target(&ins.args) else {
            continue;
        };
        let decoded = program.by_address.get(&target).copied();
        let entry = match entries {
            Entries::Headings => match decoded {
                Some(j) if program.is_entry(j) => Some(j),
                Some(_) => None,
                None => continue,
            },
            Entries::Image { functions, loaded } => {
                if !loaded
                    .iter()
                    .any(|range| range.contains(&u64::from(target)))
                {
                    continue;
                }
                decoded.filter(|_| {
                    is_function_entry(
                        functions,
                        |address| program.by_address.contains_key(&address),
                        target,
                    )
                })
            }
        };
        match entry {
            Some(j) => seeds.push(j),
            None => {
                return Err(format!(
                    "call at 0x{:08x} ({} {}) enters 0x{target:08x}, which is not a function entry",
                    ins.address, ins.op, ins.args
                )
                .into());
            }
        }
    }
    seeds.sort_unstable();
    seeds.dedup();
    Ok(seeds)
}

/// Every instruction in an IT block must be printed with its condition: the analysis reads
/// whether an instruction may be skipped from its suffix alone. GNU objdump prints it on every
/// instruction that the IT block makes conditional; `bkpt`, which runs whatever the condition,
/// it prints without one, and the analysis does not model it. Any other slot without a
/// condition (another disassembler, or an IT block it lost track of) is refused rather than read
/// as unconditional.
fn it_slots_are_predicated(program: &Program) -> Result<()> {
    let instructions = &program.instructions;
    for (i, ins) in instructions.iter().enumerate() {
        let op = mnemonic::decode(&ins.op).base;
        if !mnemonic::is_it(op) {
            continue;
        }
        // `it` guards one instruction, each further `t` or `e` one more.
        for slot in i + 1..i + op.len() {
            match instructions.get(slot) {
                Some(next)
                    if mnemonic::decode(&next.op).is_conditional()
                        || mnemonic::decode(&next.op).base == "bkpt" => {}
                next => {
                    return Err(format!(
                        "IT block at 0x{:08x} ({} {}): {} is not printed with a condition",
                        ins.address,
                        ins.op,
                        ins.args,
                        next.map_or("its end".to_string(), |n| format!(
                            "0x{:08x} ({})",
                            n.address, n.op
                        )),
                    )
                    .into());
                }
            }
        }
    }
    Ok(())
}

/// [`check_exclusives`] from the parts.
fn exclusives(program: &Program, states_before: &[Option<State>]) -> Result<usize> {
    let mut count = 0;
    for (i, ins) in program.instructions.iter().enumerate() {
        let op = mnemonic::decode(&ins.op).base;
        if (op.starts_with("ldrex") || op.starts_with("strex")) && !EXCLUSIVES.contains(&op) {
            return Err(format!(
                "exclusive-looking instruction at 0x{:08x} ({}) is not a known spelling",
                ins.address, ins.op
            )
            .into());
        }
        if EXCLUSIVES.contains(&op) {
            count += 1;
            let address = states_before[i].and_then(|s| bracket(&ins.args, &s, ins.address));
            if address.is_none_or(|a| {
                !within(
                    u64::from(a),
                    if op.ends_with('d') { 8 } else { 4 },
                    memory::DSRAM,
                )
            }) {
                return Err(format!("exclusive at 0x{:08x} ({}) cannot be proven to target private DSRAM; target={address:?}",ins.address,ins.op).into());
            }
        }
    }
    Ok(count)
}
#[cfg(test)]
mod tests {
    use super::*;

    /// Calls from resident code count once per (caller, callee) pair; calls into resident
    /// code, calls between resident functions and branches to non-functions do not count.
    #[test]
    fn resident_calls_out_of_the_range() {
        let functions: BTreeMap<String, u64> = [
            ("handler", 0x100),
            ("serve", 0x180),
            ("helper", 0x400),
            ("user", 0x500),
        ]
        .into_iter()
        .map(|(n, a)| (n.to_string(), a))
        .collect();
        let edges = |pairs: &[(&str, &str)]| {
            let mut g: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for (a, b) in pairs {
                g.entry(a.to_string()).or_default().insert(b.to_string());
            }
            g
        };
        let graph = edges(&[
            ("handler", "serve"),
            ("handler", "helper"),
            ("serve", "helper"),
            ("serve", "memcpy_unsized"),
            ("user", "handler"),
        ]);
        let r = resident_from(&functions, &graph, &[0x100..0x200, 0..0]);
        assert_eq!(
            r.functions,
            ["handler", "serve"].map(String::from).into_iter().collect()
        );
        let calls: Vec<_> = r
            .calls_out
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        assert_eq!(calls, [("handler", "helper"), ("serve", "helper")]);
        assert_eq!(
            r.reached,
            ["helper"].map(String::from).into_iter().collect()
        );
    }

    /// The reach counts every function that is not resident behind a direct call, once, through
    /// any depth; resident functions in either range end it.
    #[test]
    fn resident_reach_is_transitive_over_both_ranges() {
        let functions: BTreeMap<String, u64> = [
            ("handler", 0x100),
            ("relay", 0x1000_0000),
            ("a", 0x400),
            ("b", 0x500),
            ("c", 0x600),
            ("unreached", 0x700),
        ]
        .into_iter()
        .map(|(n, a)| (n.to_string(), a))
        .collect();
        let mut graph: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (a, b) in [
            ("handler", "a"),
            ("a", "b"),
            ("b", "a"),
            ("b", "relay"),
            ("relay", "c"),
            ("unreached", "a"),
        ] {
            graph
                .entry(a.to_string())
                .or_default()
                .insert(b.to_string());
        }
        let ranges = [0x100..0x200, 0x1000_0000..0x1000_0100];
        let r = resident_from(&functions, &graph, &ranges);
        assert_eq!(r.functions.len(), 2);
        assert_eq!(r.calls_out.len(), 2);
        assert_eq!(
            r.reached,
            ["a", "b", "c"].map(String::from).into_iter().collect()
        );
        let text_only = resident_from(&functions, &graph, &ranges[..1]);
        assert!(text_only.reached.contains("relay"));
    }

    #[test]
    fn required_note_version_accepts_decimal_and_hex() {
        for number in ["516", "0x204"] {
            let args = parse_check_args(&[
                "fw.elf".into(),
                "--require-note-version".into(),
                number.into(),
            ])
            .unwrap();
            assert_eq!(args.require.note_version, Some(0x204));
        }
        for (flag, value) in [
            ("--require-schema", "4"),
            ("--require-note-version", "0x10000"),
        ] {
            assert!(parse_check_args(&["fw.elf".into(), flag.into(), value.into()]).is_err());
        }
    }

    #[test]
    fn note_requirements_reject_another_image() {
        let report = Report {
            image_bytes: 0,
            isram_bytes: 0,
            dsram_bytes: 0,
            stack_bytes: [0; 2],
            link_page_bytes: 0,
            exclusive_instructions: 0,
            link_irq: true,
            note_version: 0x204,
            package: "fixture".into(),
            declaration_sha256: [0; 32],
            source: [0xab; 20],
            blocks: BTreeSet::new(),
            resident: None,
            services: None,
            hot_exits: Default::default(),
        };
        let require = |note_version, source: &str| Require {
            note_version: Some(note_version),
            source: Some(source.repeat(20)),
            ..Require::default()
        };
        assert!(require(0x204, "ab").check(&report).is_ok());
        assert!(require(2, "ab").check(&report).is_err());
        assert!(require(0x204, "ac").check(&report).is_err());
        // `--hot-exits`: the most hot exits the image may have; the error lists them.
        let mut report = report;
        report.hot_exits.direct.push(hot_exits::HotExit {
            function: "serve".into(),
            via: None,
            site: 0x1000_0010,
            callee: Some("relay".into()),
            context: hot_exits::Context::Loop(0x1000_0000),
        });
        let hot = |max| Require {
            hot: hot_exits::Limits([Some(max), None, None, None]),
            ..Require::default()
        };
        assert!(hot(1).check(&report).is_ok());
        let error = hot(0).check(&report).unwrap_err().to_string();
        assert!(
            error.starts_with("1 hot exits")
                && error.ends_with("above the allowed 0:\n  serve -> relay (call at 0x10000010; every completed iteration of the loop at 0x10000000)"),
            "{error}"
        );
        // An indirect call on every handler entry, through the command line: `--hot-exits 0`
        // alone holds indirect calls at 0; an explicit allowance accepts it.
        report.hot_exits.direct.clear();
        report.hot_exits.indirect.push(hot_exits::HotExit {
            function: "handler".into(),
            via: None,
            site: 0x1000_0404,
            callee: None,
            context: hot_exits::Context::Handler,
        });
        let options = |args: &[&str]| {
            let args: Vec<std::ffi::OsString> =
                ["fw.elf"].iter().chain(args).map(Into::into).collect();
            parse_check_args(&args).unwrap().require
        };
        let error = options(&["--hot-exits", "0"])
            .check(&report)
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("1 hot indirect calls")
                && error.ends_with("handler -> (indirect) (call at 0x10000404; every entry of the handler that returns)"),
            "{error}"
        );
        assert!(
            options(&["--hot-exits", "0", "--hot-indirect", "1"])
                .check(&report)
                .is_ok()
        );
        assert!(options(&[]).check(&report).is_ok());
    }
    #[test]
    fn link_page_bytes_reach_the_last_region() {
        let bytes = |shm: &str| {
            let mut declaration: rp1_build::metadata::Declaration = toml::from_str(&format!(
                "startup_doorbell = 26\n[proc0]\nwait_timer = 'ALARM0'\n[proc1]\nhost_irq = true\n{shm}"
            ))
            .unwrap();
            let word = rp1_build::metadata::TypeInfo::of::<u32>();
            declaration.types.insert("u32".into(), word);
            let artifacts =
                rp1_build::generate("test", "0.1.0", &declaration, [0; 32], [0; 20]).unwrap();
            link_page_bytes(&shm_regions(&Note::parse(&artifacts.note).unwrap()).unwrap())
        };
        let down = |name: &str, depth: u32| {
            format!(
                "[[shm]]\nname = '{name}'\nkind = 'ring'\ncore = 'proc1'\nmessage = 'u32'\n\
                 direction = 'linux-to-rp1'\nnotify = 'poll'\ndepth = {depth}\n"
            )
        };
        // Control words and 16-byte slots.
        assert_eq!(bytes(""), 0);
        assert_eq!(bytes(&down("a", 16)), 128 + 16 * 16);
        assert_eq!(bytes(&(down("a", 16) + &down("b", 4))), 384 + 128 + 4 * 16);
        // The second one does not fit below the SCMI shmem and goes behind it.
        let behind_scmi = bytes(&(down("a", 256) + &down("b", 256)));
        assert_eq!(behind_scmi, 0x18c0 - 0x200 + 128 + 256 * 16);
    }
    #[test]
    fn padding_is_one_short_fill_pattern() {
        for fill in [[0xd4, 0xd4], [0, 0], [0x00, 0xbf]] {
            assert!(is_padding(&fill.repeat(8)[..15]));
            assert!(!is_padding(&fill.repeat(8)));
        }
        assert!(is_padding(&[]));
        assert!(!is_padding(&[0xd4, 0xd4, 0x00, 0xbf]));
        assert!(!is_padding(&[0x70, 0x47]));
    }
    #[test]
    fn exclusive_targets_and_control_flow() {
        let text = "00001000 <f>:\n1000: ldr r1, [pc, #12]\n1002: ldrex r0, [r1]\n1006: strex r2, r0, [r1]\n100a: bx lr\n";
        assert_eq!(check_exclusives(text, |_| Some(0x1000_2000)).unwrap(), 2);
        assert!(check_exclusives(text, |_| Some(0x2000_0000)).is_err());
        assert!(check_exclusives(text, |_| None).is_err());
        let bypass =
            "1000: cbz r0, 1004\n1002: ldr r1, [pc, #12]\n1004: ldrex r0, [r1]\n1008: bx lr";
        assert!(check_exclusives(bypass, |_| Some(0x1000_2000)).is_err());
        let call = "1000: ldr r1, [pc, #12]\n1002: bl 2000\n1006: ldrex r0, [r1]\n100a: bx lr";
        assert!(check_exclusives(call, |_| Some(0x1000_2000)).is_err());
    }

    /// objdump appends the condition to the mnemonic (`bicne`, `blne`). Such an instruction
    /// may or may not execute, so what it may write is unknown afterwards; it is not a branch.
    #[test]
    fn conditional_instructions_forget_what_they_may_write() {
        let exclusive = |between: &str| {
            let text = format!(
                "00001000 <f>:\n1000: movw r1, #0x2000\n1004: movt r1, #0x1000\n\
                 1008: {between}\n100c: ldrex r0, [r1]\n1010: bx lr\n"
            );
            check_exclusives(&text, |_| None)
        };
        assert_eq!(exclusive("nop").unwrap(), 1);
        for op in [
            "bicne r1, r1, #3",
            "bicseq r1, r1, #3",
            "bfieq r1, r2, #0, #4",
            "bfcne.w r1, #0, #4",
            "blne 2000",
            "blxeq 2000",
            "bxne r3",
            "movne r1, #0",
        ] {
            let error = exclusive(op).unwrap_err().to_string();
            assert!(error.contains("exclusive at 0x0000100c"), "{op}: {error}");
        }

        // The same before a bounded switch: the index may have changed.
        let table = |between: &str| {
            let text = format!(
                "00001000 <f>:
1000: movw r1, #0x2000
1004: movt r1, #0x1000
1008: cmp r2, #1
100a: bhi 101c
100c: {between}
1010: tbb [pc, r2]
1014: .word 0x00000302
1018: b 101c
101a: b 101c
101c: ldrex r0, [r1]
1020: bx lr"
            );
            check_exclusives(&text, |a| (a == 0x1014).then_some(0x0000_0302))
        };
        assert_eq!(table("nop").unwrap(), 1);
        for op in ["bfine r2, r3, #4, #4", "blne 2000"] {
            let error = table(op).unwrap_err().to_string();
            assert!(error.contains("exclusive at 0x0000101c"), "{op}: {error}");
        }
    }

    /// A return leaves the function. Any other write to the PC may land anywhere in it.
    #[test]
    fn computed_jumps_reach_their_whole_function() {
        let exclusive = |jump: &str| {
            let text = format!(
                "00001000 <f>:\n1000: movw r1, #0x2000\n1004: movt r1, #0x1000\n\
                 1008: ldrex r0, [r1]\n100c: cbz r0, 1012\n100e: {jump}\n1012: bx lr\n"
            );
            check_exclusives(&text, |_| None)
        };
        for ret in [
            "bx lr",
            "pop {r4, pc}",
            "ldmia.w sp!, {r4, pc}",
            "ldr.w pc, [sp], #4",
            "mov pc, lr",
        ] {
            assert_eq!(exclusive(ret).unwrap(), 1, "{ret}");
        }
        for jump in [
            "bx r3",
            "mov pc, r3",
            "add pc, r3",
            "ldr.w pc, [r0, r3, lsl #2]",
            "ldmia r0, {r4, pc}",
        ] {
            let error = exclusive(jump).unwrap_err().to_string();
            assert!(error.contains("exclusive at 0x00001008"), "{jump}: {error}");
        }
    }

    /// LLVM's Thumb-2 switch without TBB/TBH: `adr` of a table of `b.w`, the index scaled by
    /// four, then `mov pc`. Every entry the index bound allows joins the proof.
    #[test]
    fn branch_tables_join_the_exclusive_address_proof() {
        let text = "00001000 <f>:
1000: movw r1, #0x2000
1004: movt r1, #0x1000
1008: cmp r5, #1
100a: bhi 1020
100c: addw r4, pc, #8
1010: add.w r4, r4, r5, lsl #2
1014: mov pc, r4
1016: nop
1018: b.w 102c
101c: b.w 1028
1020: movw r1, #0x2000
1024: movt r1, #0x1000
1028: ldrex r0, [r1]
102c: bx lr";
        assert_eq!(check_exclusives(text, |_| None).unwrap(), 1);

        // Entry 1 enters the exclusive with the address set before the switch.
        let shared = text.replace("1004: movt r1, #0x1000", "1004: movt r1, #0x2000");
        let unbounded = text.replace("100a: bhi 1020", "100a: nop");
        let scaled = text.replace("lsl #2", "lsl #1");
        // ADD adds the PC (0x1018) to the register: not the table's entries.
        let added = text.replace("1014: mov pc, r4", "1014: add pc, r4");
        // A path that reaches the `mov pc` without the scaled index.
        let entered = text.replace("1018: b.w 102c", "1018: b.w 1030") + "\n1030: b.w 1014";
        for rejected in [&shared, &unbounded, &scaled, &added, &entered] {
            let error = check_exclusives(rejected, |_| None)
                .unwrap_err()
                .to_string();
            assert!(error.contains("exclusive at 0x00001028"), "{error}");
        }
    }
    #[test]
    fn jump_table_paths_join_the_exclusive_address_proof() {
        for (op, table) in [
            ("tbb [pc, r2]", ".word 0x04040202"),
            ("tbh [pc, r2, lsl #1]", ".word 0x00040002"),
        ] {
            let text = format!(
                "00001000 <f>:
1000: movw r1, #0x2000
1004: movt r1, #0x1000
1008: cbz r0, 1018
100a: {op}
100e: {table}
1012: movt r1, #0x2000
1016: b 1018
1018: ldrex r0, [r1]
101c: bx lr"
            );
            let error = check_exclusives(&text, |_| None).unwrap_err().to_string();
            assert!(error.contains("exclusive at 0x00001018"), "{error}");
        }
    }

    #[test]
    fn a_guarded_jump_table_proves_all_of_its_case_paths() {
        for (op, word) in [
            ("tbb [pc, r2]", 0x0000_0302),
            ("tbh [pc, r2, lsl #1]", 0x0003_0002),
        ] {
            let text = format!(
                "00001000 <f>:
1000: movw r1, #0x2000
1004: movt r1, #0x1000
1008: cmp r2, #1
100a: bhi 1018
100c: {op}
1010: .word {word:#x}
1014: b 1018
1016: b 1018
1018: ldrex r0, [r1]
101c: bx lr"
            );
            let read = |a| (a == 0x1010).then_some(word);
            assert_eq!(check_exclusives(&text, read).unwrap(), 1);
            let inconsistent = text.replace("1014: b 1018", "1014: movs r1, #0");
            assert!(check_exclusives(&inconsistent, read).is_err());
            let known_index = text
                .replace("cmp r2, #1", "movs r2, #1")
                .replace("bhi 1018", "nop");
            assert_eq!(check_exclusives(&known_index, read).unwrap(), 1);
            let unguarded = text.replace("bhi 1018", "cbnz r0, 1018");
            assert!(check_exclusives(&unguarded, read).is_err());
            assert!(check_exclusives(&text, |_| None).is_err());
        }
    }

    #[test]
    fn jump_table_edges_can_bypass_a_function_entry() {
        let text = "00001000 <dispatch>:
1000: cmp r2, #1
1002: bhi 100c
1004: tbh [pc, r2, lsl #1]
1008: .word 0x00030002
100c: bx lr
100e: movw r0, #0x2000
1012: movt r0, #0x1000
1016: b.w 2008
00002000 <logger>:
2000: movw r0, #0x2000
2004: movt r0, #0x1000
2008: ldrex r1, [r0]
200c: bx lr";
        let read = |address| (address == 0x1008).then_some(0x0003_0002);
        assert_eq!(check_exclusives(text, read).unwrap(), 1);

        let unguarded = text.replace("1002: bhi 100c", "1002: nop");
        let shared = text.replace("1012: movt r0, #0x1000", "1012: movt r0, #0x2000");
        for rejected in [&unguarded, &shared] {
            let error = check_exclusives(rejected, read).unwrap_err().to_string();
            assert!(error.contains("exclusive at 0x00002008"), "{error}");
        }
    }

    /// A table without an index bound whose extent the mapping symbols record follows its
    /// entries with the registers it has, also into a later function; without the symbols every
    /// target in its reach is entered with nothing known.
    #[test]
    fn a_table_delimited_by_mapping_symbols_follows_its_entries() {
        // f: r1 private; a TBH table (0x100e..0x1010) with one entry to 0x1014.
        let text = "00001000 <f>:
1000: movw r1, #0x2000
1004: movt r1, #0x1000
1008: ldr r2, [r0]
100a: tbh [pc, r2, lsl #1]
100e: .short 0x0003
1010: movt r1, #0x2000
1014: ldrex r3, [r1]
1018: bx lr";
        let read = |a| (a == 0x100c).then_some(0x0003_0000);
        let mapping: hot_exits::Mapping = [(0x100e, true), (0x1010, false)].into();
        assert_eq!(check_exclusives_mapped(text, &mapping, read).unwrap(), 1);
        // Without the mapping symbols the table cannot be read: nothing is known at 0x1014.
        assert!(check_exclusives(text, read).is_err());
        // A local join: private on the ordinary edge (`cbz`), shared on the table's edge.
        let joined = "00001000 <f>:
1000: movw r1, #0x2000
1004: movt r1, #0x1000
1008: cbz r0, 1014
100a: movt r1, #0x2000
100e: tbh [pc, r2, lsl #1]
1012: .short 0x0001
1014: ldrex r3, [r1]
1018: bx lr";
        let read_joined = |a| (a == 0x1010).then_some(0x0001_0000);
        let joined_mapping: hot_exits::Mapping = [(0x1012, true), (0x1014, false)].into();
        let error = check_exclusives_mapped(joined, &joined_mapping, read_joined)
            .unwrap_err()
            .to_string();
        assert!(error.contains("exclusive at 0x00001014"), "{error}");
    }

    /// The reviewer's case: a table entry that lands in a later function after that function
    /// set its address, while the table's own path holds another one, is rejected; read from
    /// its mapping symbols or not.
    #[test]
    fn a_table_entry_past_a_later_functions_address_setup_is_rejected() {
        let text = "00001000 <dispatch>:
1000: movw r0, #0x2000
1004: movt r0, #0x2000
1008: ldr r2, [r1]
100a: tbh [pc, r2, lsl #1]
100e: .short 0x0009
1010: bx lr
00001018 <logger>:
1018: movw r0, #0x2000
101c: movt r0, #0x1000
1020: ldrex r1, [r0]
1024: bx lr";
        let read = |a| (a == 0x100c).then_some(0x0009_0000);
        let mapping: hot_exits::Mapping = [(0x100e, true), (0x1010, false)].into();
        for result in [
            check_exclusives(text, read),
            check_exclusives_mapped(text, &mapping, read),
        ] {
            let error = result.unwrap_err().to_string();
            assert!(error.contains("exclusive at 0x00001020"), "{error}");
        }
    }

    /// An index with a bound whose entries do not all decode keeps the fallback, even when the
    /// mapping symbols delimit a shorter table that does: the bound reaches past the table, here
    /// to an exclusive after a later function set its private address.
    #[test]
    fn a_bounded_table_that_does_not_decode_keeps_the_fallback() {
        // Index 0..=2 (`cmp`/`bhi`). The mapping symbols delimit one entry (0x1012..0x1014),
        // to 0x1016. Past them, entry 1 leads to the logger's exclusive with the shared address
        // of this path, and entry 2 lands on no instruction, so the bounded decode fails.
        let text = "00001000 <dispatch>:
1000: movw r0, #0x2000
1004: movt r0, #0x2000
1008: ldr r2, [r1]
100a: cmp r2, #2
100c: bhi 1016
100e: tbh [pc, r2, lsl #1]
1012: .short 0x0002
1014: nop
1016: bx lr
00001018 <logger>:
1018: movw r0, #0x2000
101c: movt r0, #0x1000
1020: ldrex r1, [r0]
1024: bx lr";
        let words = [(0x1010, 0x0002_0000), (0x1014, 0x7fff_0007)];
        let read = |a| words.iter().find(|&&(at, _)| at == a).map(|&(_, w)| w);
        let mapping: hot_exits::Mapping = [(0x1012, true), (0x1014, false)].into();
        for result in [
            check_exclusives(text, read),
            check_exclusives_mapped(text, &mapping, read),
        ] {
            let error = result.unwrap_err().to_string();
            assert!(error.contains("exclusive at 0x00001020"), "{error}");
        }
    }

    /// A conditional instruction (in an IT block) may or may not run: it forgets what it writes
    /// and nothing else. The shape of the logger inlined at opt-level "z".
    #[test]
    fn a_conditional_instruction_forgets_only_what_it_writes() {
        let text = "00001000 <f>:
1000: movw r5, #0x20d8
1004: movt r5, #0x1000
1008: subs r0, r1, r0
100a: it ne
100c: movne r0, #1
100e: ldrex r2, [r5, #4]
1012: bx lr";
        assert_eq!(check_exclusives(text, |_| None).unwrap(), 1);
        // The conditional write of the address register: old or new value, not known.
        let error = check_exclusives(&text.replace("movne r0, #1", "movne r5, #1"), |_| None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("exclusive at 0x0000100e"), "{error}");
        // Even when the new value would be private too: either value may hold.
        let other = text.replace("movne r0, #1", "addne r5, #4");
        assert!(check_exclusives(&other, |_| None).is_err());
        // Private only when the instruction runs: skipped, r5 keeps a value nothing proves.
        let taken_only = text
            .replace("1000: movw r5, #0x20d8", "1000: movw r6, #0x20d8")
            .replace(
                "1004: movt r5, #0x1000",
                "1004: movt r6, #0x1000\n1006: ldr r5, [r0]",
            )
            .replace("movne r0, #1", "movne r5, r6");
        let error = check_exclusives(&taken_only, |_| None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("exclusive at 0x0000100e"), "{error}");
    }

    /// `clz` writes only its destination: a private address in another register survives it,
    /// one in the destination does not.
    #[test]
    fn clz_writes_only_its_destination() {
        let text = "00001000 <f>:
1000: movw r5, #0x20d8
1004: movt r5, #0x1000
1008: clz r1, r1
100c: ldrex r0, [r5, #4]
1010: bx lr";
        assert_eq!(check_exclusives(text, |_| None).unwrap(), 1);
        let error = check_exclusives(&text.replace("clz r1, r1", "clz r5, r1"), |_| None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("exclusive at 0x0000100c"), "{error}");
    }

    /// Nothing tells what a callee writes (an outlined helper at opt-level "z" writes r5 and
    /// r6): every call, run or not, forgets every register, whatever its target is called.
    #[test]
    fn every_call_forgets_every_register() {
        let text = "00001000 <f>:
1000: movw r5, #0x20d8
1004: movt r5, #0x1000
1008: bl 2000 <helper>
100c: ldrex r0, [r5, #4]
1010: bx lr
00002000 <helper>:
2000: bx lr";
        // Loaded after the call, the address is proven.
        let reloaded = "00001000 <f>:
1000: bl 2000 <helper>
1004: movw r5, #0x20d8
1008: movt r5, #0x1000
100c: ldrex r0, [r5, #4]
1010: bx lr
00002000 <helper>:
2000: bx lr";
        assert_eq!(check_exclusives(reloaded, |_| None).unwrap(), 1);
        for call in [
            // Even a callee that writes nothing.
            "1008: bl 2000 <helper>",
            "1008: bl 2000 <OUTLINED_FUNCTION_3>",
            "1008: bl 2000 <__Thumbv7ABSLongThunk_OUTLINED_FUNCTION_3>",
            "1008: bl 2000",
            "1008: blx r3",
            "1006: it ne\n1008: blne 2000 <helper>",
            "1006: it ne\n1008: blxne r3",
        ] {
            let error = check_exclusives(&text.replace("1008: bl 2000 <helper>", call), |_| None)
                .unwrap_err()
                .to_string();
            assert!(error.contains("exclusive at 0x0000100c"), "{call}: {error}");
        }
    }

    /// An instruction in an IT block printed without its condition would be read as one that
    /// always runs; such a listing is refused.
    #[test]
    fn an_it_slot_without_a_condition_is_refused() {
        let text = "00001000 <f>:
1000: movw r5, #0x20d8
1004: movt r5, #0x1000
1008: itt ne
100a: movne r0, #1
100c: movne r1, #1
100e: ldrex r2, [r5, #4]
1012: bx lr";
        assert_eq!(check_exclusives(text, |_| None).unwrap(), 1);
        for unpredicated in [
            text.replace("100c: movne r1, #1", "100c: mov r1, #1"),
            text.replace("100a: movne r0, #1", "100a: movw r5, #0x20d8"),
            text.replace("itt ne", "ittt ne"),
        ] {
            let error = check_exclusives(&unpredicated, |_| None)
                .unwrap_err()
                .to_string();
            assert!(error.contains("IT block at 0x00001008"), "{error}");
        }
    }

    /// A call into the middle of a function reaches its instructions on a path the analysis
    /// does not follow: refused. A call to an entry, or to code outside the listing, is not.
    #[test]
    fn a_call_into_a_function_is_refused() {
        let text = "00001000 <f>:
1000: movw r5, #0x20d8
1004: movt r5, #0x1000
1008: ldrex r0, [r5, #4]
100c: bx lr
00002000 <g>:
2000: bl 1000 <f>
2004: bl 3000 <elsewhere>
2008: bx lr";
        assert_eq!(check_exclusives(text, |_| None).unwrap(), 1);
        for interior in ["bl 1008 <f+0x8>", "blx 1008 <f+0x8>", "bl 1008"] {
            let error = check_exclusives(&text.replace("bl 1000 <f>", interior), |_| None)
                .unwrap_err()
                .to_string();
            assert!(error.contains("call at 0x00002000"), "{interior}: {error}");
        }
    }

    /// A call forgets bounds as well as values: an index bound set before the call no longer
    /// bounds the switch after it, which then reaches the exclusive without the address.
    #[test]
    fn a_call_forgets_the_bound_of_a_switch_index() {
        let text = "00001000 <f>:
1000: cmp r5, #1
1002: bhi 1024
1004: bl 2000 <helper>
1008: movw r1, #0x2000
100c: movt r1, #0x1000
1010: addw r4, pc, #8
1014: add.w r4, r4, r5, lsl #2
1018: mov pc, r4
101a: nop
101c: b.w 1030
1020: b.w 102c
1024: movw r1, #0x2000
1028: movt r1, #0x1000
102c: ldrex r0, [r1]
1030: bx lr
00002000 <helper>:
2000: bx lr";
        // Without the call the bound holds and both entries are proven.
        let no_call = text.replace("1004: bl 2000 <helper>", "1004: nop.w");
        assert_eq!(check_exclusives(&no_call, |_| None).unwrap(), 1);
        let error = check_exclusives(text, |_| None).unwrap_err().to_string();
        assert!(error.contains("exclusive at 0x0000102c"), "{error}");
    }

    /// Only the IT family is read as IT; another `it*` spelling is not modelled and forgets
    /// every register.
    #[test]
    fn only_the_it_family_writes_nothing() {
        let text = "00001000 <f>:
1000: movw r5, #0x20d8
1004: movt r5, #0x1000
1008: it ne
100a: movne r0, #1
100c: ldrex r2, [r5, #4]
1010: bx lr";
        assert_eq!(check_exclusives(text, |_| None).unwrap(), 1);
        let unfamiliar = text.replace("1008: it ne\n100a: movne r0, #1", "1008: itx ne");
        let error = check_exclusives(&unfamiliar, |_| None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("exclusive at 0x0000100c"), "{error}");
    }

    /// `bkpt` runs whatever the IT condition and GNU objdump prints it without one: an IT slot
    /// that holds it is accepted, and it is not modelled. `dbg` takes a condition.
    #[test]
    fn the_unconditional_it_slot_spellings() {
        let text = "00001000 <f>:
1000: movw r5, #0x20d8
1004: movt r5, #0x1000
1008: itt ne
100a: movne r0, #1
100c: dbgne #0
1010: ldrex r2, [r5, #4]
1014: bx lr";
        assert_eq!(mnemonic::decode("dbgne").condition, Some("ne"));
        // `dbg` is not modelled: it forgets every register.
        let error = check_exclusives(text, |_| None).unwrap_err().to_string();
        assert!(error.contains("exclusive at 0x00001010"), "{error}");
        let bkpt = text.replace("100c: dbgne #0", "100c: bkpt 0x0000");
        let error = check_exclusives(&bkpt, |_| None).unwrap_err().to_string();
        assert!(error.contains("exclusive at 0x00001010"), "{error}");
        let error = check_exclusives(&text.replace("dbgne", "dbg"), |_| None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("IT block at 0x00001008"), "{error}");
    }

    /// An exclusive-looking mnemonic that is not one of the eight exclusives is refused, not
    /// read with a guessed width or write set.
    #[test]
    fn an_unknown_exclusive_spelling_is_refused() {
        let text = "00001000 <f>:
1000: movw r5, #0x20d8
1004: movt r5, #0x1000
1008: ldrex r0, [r5, #4]
100c: bx lr";
        assert_eq!(check_exclusives(text, |_| None).unwrap(), 1);
        for spelling in ["ldrexw", "strexq"] {
            let error =
                check_exclusives(&text.replace("ldrex r0", &format!("{spelling} r0")), |_| {
                    None
                })
                .unwrap_err()
                .to_string();
            assert!(error.contains("not a known spelling"), "{error}");
        }
    }

    /// The lines, table words and mapping symbols of a real image (PWM and PIO lab firmware at
    /// opt-level "s"): the PIO reset's `match` of four states as a `tbh` with no bound on its
    /// index, its four targets, and the logger's exclusive on a DSRAM counter 13 KiB later. The
    /// table is read from its mapping symbols, so the logger is analysed from its own entry.
    #[test]
    fn a_real_unbounded_table_read_from_its_mapping_symbols() {
        let logger = "_RNvMs_NtCscL3YFkWz3lY_7rp1_hal7loggingNtB4_6Logger5write";
        let text = format!(
            "20003aa8 <_RNvNtCsem5SC5vhsqu_13servo_observe4wrap3run>:
20003c96:\tmovw\tfp, #24576\t@ 0x6000
20003c9a:\tmov.w\tr4, #134217728\t@ 0x8000000
20003c9e:\tmovt\tfp, #16385\t@ 0x4001
20003ca2:\ttbh\t[pc, r8, lsl #1]
20003ca6:\t.short\t0x0004
20003ca8:\t.word\t0x001b0009
20003cac:\t.short\t0x0ca8
20003cae:\tldr\tr5, [r2, #0]
20003cb0:\tbx\tlr
20003cb8:\tldr\tr0, [r6, #0]
20003cba:\tbx\tlr
20003cdc:\tldr\tr0, [r6, #0]
20003cde:\tbx\tlr
200055f6:\tbl\t20005fea <_RNvNtCshyNPUZkqTc0_4core6option13expect_failed>
200055fa:\tbx\tlr
200070a8 <{logger}>:
200070a8:\tpush\t{{r4, r5, r6, r7, lr}}
200070aa:\tadd\tr7, sp, #12
200070ac:\tstr.w\tr8, [sp, #-4]!
200070b0:\tsub\tsp, #8
200070b2:\tmovw\tr4, #40048\t@ 0x9c70
200070b6:\tmov\tr2, r0
200070b8:\tmovt\tr4, #8192\t@ 0x2000
200070bc:\tldr\tr0, [r4, #12]
200070be:\tdmb\tsy
200070c2:\tcbz\tr0, 20007100 <{logger}+0x58>
200070c4:\tmovw\tr0, #61468\t@ 0xf01c
200070c8:\tmovw\tr8, #8264\t@ 0x2048
200070cc:\tmovt\tr0, #57359\t@ 0xe00f
200070d0:\tmov\tr3, r1
200070d2:\tldr\tr1, [r0, #0]
200070d4:\tmrs\tr0, IPSR
200070d8:\tmovt\tr8, #4096\t@ 0x1000
200070dc:\tldrb.w\tr6, [r8]
200070e0:\tdmb\tsy
200070e4:\tcbz\tr6, 20007104 <{logger}+0x5c>
200070e6:\tmovw\tr0, #8268\t@ 0x204c
200070ea:\tmovt\tr0, #4096\t@ 0x1000
200070ee:\tldrex\tr1, [r0]
200070f2:\tadds\tr1, #1
200070f4:\tstrex\tr2, r1, [r0]
200070f8:\tcmp\tr2, #0
200070fa:\tbne.n\t200070ee <{logger}+0x46>
200070fc:\tmovs\tr0, #0
200070fe:\tb.n\t20007164 <{logger}+0xbc>
20007100:\tmovs\tr0, #1
20007102:\tb.n\t20007164 <{logger}+0xbc>"
        );
        let words = [
            (0x2000_3ca4, 0x0004_f018),
            (0x2000_3ca8, 0x001b_0009),
            (0x2000_3cac, 0x6815_0ca8),
        ];
        let read = |a| words.iter().find(|&&(at, _)| at == a).map(|&(_, w)| w);
        let mapping: hot_exits::Mapping = [(0x2000_3ca6, true), (0x2000_3cae, false)].into();
        assert_eq!(check_exclusives_mapped(&text, &mapping, read).unwrap(), 2);
        // Without its mapping symbols the table reaches the logger with nothing known.
        let error = check_exclusives(&text, read).unwrap_err().to_string();
        assert!(error.contains("exclusive at 0x200070ee"), "{error}");
    }

    #[test]
    fn switch_index_bounds_survive_intervening_instructions() {
        for (op, word) in [
            ("tbb [pc, r2]", 0x0000_0502),
            ("tbh [pc, r2, lsl #1]", 0x0005_0002),
        ] {
            let text = format!(
                "00001000 <f>:
1000: movw r1, #0x2000
1004: movt r1, #0x1000
1008: cmp r2, #1
100a: str.w r0, [sp, #4]
100e: bhi 1028
1010: ubfx r3, r0, #0, #4
1014: {op}
1018: .word {word:#x}
101c: movt r1, #0x1000
1020: b 1024
1022: b 1024
1024: ldrex r0, [r1]
1028: bx lr"
            );
            let read = |addr| (addr == 0x1018).then_some(word);
            let masked = text.replace(
                "1008: cmp r2, #1\n100a: str.w r0, [sp, #4]\n100e: bhi 1028",
                "1008: and.w r2, r0, #1\n100c: str.w r0, [sp, #4]",
            );
            assert_eq!(check_exclusives(&text, read).unwrap(), 1);
            assert_eq!(check_exclusives(&masked, read).unwrap(), 1);

            let shared = text.replace("101c: movt r1, #0x1000", "101c: movt r1, #0x2000");
            let changed_index = text.replace("ubfx r3, r0", "ubfx r2, r0");
            let changed_flags = text.replace("str.w r0, [sp, #4]", "adds.w r0, r0, #1");
            let writeback = text.replace("str.w r0, [sp, #4]", "str.w r0, [r2, #4]!");
            for rejected in [&shared, &changed_index, &changed_flags, &writeback] {
                let error = check_exclusives(rejected, read).unwrap_err().to_string();
                assert!(error.contains("exclusive at 0x00001024"), "{error}");
            }
            assert!(check_exclusives(&text, |_| None).is_err());
        }
    }

    /// A double store writes memory and, with writeback, its base register. Nothing else.
    #[test]
    fn a_double_store_keeps_the_other_registers() {
        let exclusive = |between: &str| {
            let text = format!(
                "00001000 <f>:\n1000: movw r1, #8192\n1004: {between}\n1008: movt r1, #4096\n\
                 100c: ldrex r0, [r1]\n1010: adds r2, r0, #1\n1012: strex r3, r2, [r1]\n1016: bx lr\n"
            );
            check_exclusives(&text, |_| None)
        };
        // The order LLVM emitted for a ping firmware profile.
        for store in [
            "strd r5, r6, [sp, #48]\t@ 0x30",
            "strd r5, r6, [r4]",
            // The stored value and the address may be the register, its value stays.
            "strd r1, r6, [r1, #-8]",
            // Run or not, a store writes no register.
            "it cc\n1006: strdcc r5, r6, [sp, #48]",
        ] {
            assert_eq!(exclusive(store).unwrap(), 2, "{store}");
        }
        // Writeback, a load, a conditional write of the register and an unknown form still
        // forget it.
        for other in [
            "strd r5, r6, [r1, #8]!",
            "strd r5, r6, [r1], #8",
            // Write-back forgets every register, not only its base.
            "strd r5, r6, [r4, #8]!",
            "strd r5, r6, [r4], #8",
            "it cc\n1006: strdcc r5, r6, [r1, #8]!",
            "it cc\n1006: strdcc r5, r6, [r1], #8",
            "it cc\n1006: strdcc r5, r6, [r4], #8",
            "ldrd r1, r6, [sp, #48]",
            "ldrd r5, r6, [sp, #48]",
            "it cc\n1006: ldrcc r1, [sp, #48]",
            "it cc\n1006: movcc r1, #0",
            // Not modelled: what it writes is not trusted, r1 included.
            "it cc\n1006: umullcc r5, r6, r2, r3",
            "strdx r5, r6, [sp, #48]",
        ] {
            assert!(exclusive(other).is_err(), "{other}");
        }
    }
    /// LDREXD loads two registers; neither keeps the address it held.
    #[test]
    fn a_double_exclusive_load_writes_both_registers() {
        let text = "00001000 <f>:
1000: movw r2, #0x2000
1004: movt r2, #0x1000
1008: mov r1, r2
100a: ldrexd r0, r1, [r2]
100e: ldrex r3, [r1]
1012: bx lr";
        let error = check_exclusives(text, |_| None).unwrap_err().to_string();
        assert!(error.contains("exclusive at 0x0000100e"), "{error}");
        let first = text.replace("100e: ldrex r3, [r1]", "100e: ldrex r3, [r2]");
        assert_eq!(check_exclusives(&first, |_| None).unwrap(), 2);
    }
    /// A fixed SRAM scratch just below the link page, above the image end.
    #[test]
    fn raw_scratch_in_unallocated_sram_is_rejected() {
        let gap = 0x2000_be20..0x2000_c000;
        let movw = "00001000 <f>:\n1000: movw r0, #0xbf00\n1004: ldr r1, [r2]\n1006: movt r0, #0x2000\n100a: bx lr\n";
        let e = check_raw_scratch(movw, |_| None, gap.clone()).unwrap_err();
        assert!(e.to_string().contains("0x2000bf00"), "{e}");
        let literal = "00001000 <f>:\n1000: ldr r1, [pc, #12]\n1002: bx lr\n";
        assert!(
            check_raw_scratch(
                literal,
                |a| (a == 0x1010).then_some(0x2000_bf00),
                gap.clone()
            )
            .is_err()
        );
        // Inside the image (a symbol), the link page and other registers' halves are fine.
        for v in [0x2000_be10u32, 0x2000_c028, 0x2000_d7c0] {
            let ok = format!(
                "00001000 <f>:\n1000: movw r0, #0x{:x}\n1004: movt r0, #0x{:x}\n",
                v & 0xffff,
                v >> 16
            );
            check_raw_scratch(&ok, |_| None, gap.clone()).unwrap();
            assert!(check_raw_scratch(literal, |_| Some(v), gap.clone()).is_ok());
        }
        // The shape LLVM emitted for the lab profile: floor in a callee-saved register, then
        // `sub` across a call and an unmodelled store.
        let derived = "00001000 <f>:\n1000: movw r11, #0xc000\n1004: movt r11, #0x2000\n1008: strd r9, r0, [sp, #280]\n100c: bl 3000\n1010: sub.w r4, r11, #256\n1014: bx lr\n";
        let e = check_raw_scratch(derived, |_| None, gap.clone()).unwrap_err();
        assert!(e.to_string().contains("0x2000bf00"), "{e}");
        // ...but a register reloaded from memory, or written by an unmodelled op, is forgotten.
        let reload = "00001000 <f>:\n1000: movw r4, #0xbf00\n1004: movt r4, #0x2000\n";
        for clobber in [
            "ldr r4, [sp, #4]",
            "ldmia sp!, {r4, r5}",
            "mul r4, r4, r5",
            "ldr r1, [r4], #4",
        ] {
            let text = format!("{reload}1008: {clobber}\n");
            assert!(
                check_raw_scratch(&text, |_| None, gap.clone()).is_err(),
                "value is live after movt"
            );
            let text = format!(
                "00001000 <f>:\n1000: movw r4, #0xbe00\n1004: movt r4, #0x2000\n1008: {clobber}\n100c: add r4, r4, #0x100\n"
            );
            check_raw_scratch(&text, |_| None, gap.clone()).unwrap();
        }
        // A conditional call may have run and clobbered what any call does; a STREX writes its
        // status register.
        for op in [
            "it ne\n100a: blne 3000",
            "it ne\n100a: blxne r3",
            "it ne\n100a: strexne r0, r2, [r5]",
            "nop\n100a: strex r0, r2, [r5]",
        ] {
            let text = format!(
                "00001000 <f>:\n1000: movw r0, #0xbe00\n1004: movt r0, #0x2000\n1008: {op}\n\
                 100e: add r0, r0, #0x100\n1012: bx lr\n"
            );
            check_raw_scratch(&text, |_| None, gap.clone()).unwrap();
        }
        // Through a jump table (case blocks are not decoded as successors) and past a path on
        // which the register is unknown (here after a no-return call).
        let table = "00001000 <f>:\n1000: movw fp, #0xc000\n1004: movt fp, #0x2000\n1008: tbh [pc, r0, lsl #1]\n100c: .short 0x0002\n1010: sub.w r4, fp, #256\n1014: bx lr\n";
        assert!(check_raw_scratch(table, |_| None, gap.clone()).is_err());
        // The same through LLVM's `mov pc` switch: its cases, and an address formed in a case.
        let switch = "00001000 <f>:
1000: movw fp, #0xc000
1004: movt fp, #0x2000
1008: addw r4, pc, #4
100c: add.w r4, r4, r0, lsl #2
1010: mov pc, r4
1012: nop
1014: b.w 101c
1018: b.w 1024
101c: sub.w r4, fp, #256
1020: bx lr
1024: movw r1, #0xbf00
1028: movt r1, #0x2000
102c: bx lr";
        let e = check_raw_scratch(switch, |_| None, gap.clone()).unwrap_err();
        assert!(e.to_string().contains("0x0000101c"), "{e}");
        let in_case = switch.replace("101c: sub.w r4, fp, #256", "101c: nop");
        let e = check_raw_scratch(&in_case, |_| None, gap.clone()).unwrap_err();
        assert!(e.to_string().contains("0x00001028"), "{e}");
        let join = "00001000 <f>:\n1000: cbz r0, 100c\n1002: movw fp, #0xc000\n1006: movt fp, #0x2000\n100a: b 1010\n100c: bl 3000\n1010: sub.w r4, fp, #256\n1014: bx lr\n";
        assert!(check_raw_scratch(join, |_| None, gap.clone()).is_err());
        // Two different constants on two paths: the register is a conflict, not either value.
        let conflict = "00001000 <f>:\n1000: cbz r0, 100c\n1002: movw r4, #0xc000\n1006: movt r4, #0x2000\n100a: b 1014\n100c: movw r4, #0xd000\n1010: movt r4, #0x2000\n1014: sub.w r4, r4, #0x1000\n1018: bx lr\n";
        check_raw_scratch(conflict, |_| None, 0x2000_b000..0x2000_c000).unwrap();
        let split = "00001000 <f>:\n1000: movw r0, #0xbf00\n1004: movt r1, #0x2000\n00002000 <g>:\n2000: movt r0, #0x2000\n";
        check_raw_scratch(split, |_| None, gap.clone()).unwrap();
        // An image that fills the window leaves no gap.
        check_raw_scratch(movw, |_| None, 0x2000_c000..0x2000_c000).unwrap();
    }
    /// A literal points at mutable shared SRAM whose *initial* value is a DSRAM
    /// address. The run-time value can differ, so the second load must be unknown.
    #[test]
    fn two_stage_load_through_mutable_memory_is_rejected() {
        let text = "00001000 <f>:\n1000: ldr r1, [pc, #12]\n1002: ldr r1, [r1]\n1004: ldrex r0, [r1]\n1008: strex r2, r0, [r1]\n100c: bx lr\n";
        let table = |a| match a {
            0x1010 => Some(0x2000_0000),
            0x2000_0000 => Some(0x1000_2000),
            _ => None,
        };
        assert!(check_exclusives(text, table).is_err());
        // Register-offset and register-based forms are not literals either.
        assert!(!pc_literal("r1, [pc, r2]"));
        assert!(!pc_literal("r1, [r1, #4]"));
        assert!(pc_literal("r1, [pc, #12]"));
        assert!(pc_literal("r1, [pc]"));
    }

    /// MRS, EOR and YIELD between the literal load and the exclusive access keep the base.
    #[test]
    fn exclusive_base_survives_instructions_that_write_another_register() {
        let text = "00001000 <f>:\n1000: ldr r4, [pc, #16]\n1002: mrs r0, IPSR\n1006: eor.w r1, r8, #1\n100a: yield\n100c: ldrex r0, [r4, #8]\n1010: bx lr\n1012: nop\n";
        let table = |a| (a == 0x1014).then_some(0x1000_2018);
        assert_eq!(check_exclusives(text, table).unwrap(), 1);
        // The destination itself is forgotten.
        for clobber in ["mrs r4, IPSR", "eor.w r4, r8, #1"] {
            let text = text.replace("yield", clobber);
            assert!(check_exclusives(&text, table).is_err(), "{clobber}");
        }
    }

    #[test]
    fn shifted_exclusive_operands_use_the_shift_result() {
        let text = "00001000 <f>:\n1000: movw r1, #0x2000\n1004: movt r1, #0x1000\n1008: mov.w r2, r1, lsl #1\n100c: ldrex r0, [r2]\n1010: bx lr\n";
        for (shift, address) in [
            ("mov.w r2, r1, lsl #1", Some(0x2000_4000)),
            ("lsl.w r2, r1, #1", Some(0x2000_4000)),
            ("mov.w r2, r1, asr #32", Some(0)),
            ("mov.w r2, r1, ror #1", Some(0x0800_1000)),
            ("mov.w r2, r1, rrx", None),
            ("lsl.w r2, r1, r3", None),
        ] {
            let text = text.replace("mov.w r2, r1, lsl #1", shift);
            let error = check_exclusives(&text, |_| None).unwrap_err().to_string();
            assert!(
                error.contains("cannot be proven to target private DSRAM"),
                "{error}"
            );
            assert!(
                error.contains(&format!("target={address:?}")),
                "{shift}: {error}"
            );
        }
        let unshifted = text.replace(", lsl #1", "");
        assert_eq!(check_exclusives(&unshifted, |_| None).unwrap(), 1);
    }

    const ELF_HEADER_BYTES: usize = 52;
    const E_TYPE: usize = 16;
    const E_MACHINE: usize = 18;
    const E_VERSION: usize = 20;
    const E_SHOFF: usize = 32;
    const E_EHSIZE: usize = 40;
    const E_SHENTSIZE: usize = 46;
    const E_SHNUM: usize = 48;
    const E_SHSTRNDX: usize = 50;

    // Section-only ARM ELF32 is sufficient for the object reader; no loader is involved.
    fn irq_elf(handler: u32, length: usize) -> Vec<u8> {
        irq_elf_with(handler, length, &[])
    }
    /// `irq_elf` with more function symbols in the image.
    fn irq_elf_with(handler: u32, length: usize, extra: &[(&str, u32)]) -> Vec<u8> {
        let names = b"\0.vectors\0.shstrtab\0.symtab\0.strtab\0".to_vec();
        let mut strings = vec![0];
        let mut symbols = vec![0; 16];
        for (name, address) in [("__rp1_default_irq", handler)].iter().chain(extra) {
            symbols.extend_from_slice(&(strings.len() as u32).to_le_bytes());
            symbols.extend_from_slice(&address.to_le_bytes());
            symbols.extend_from_slice(&2u32.to_le_bytes());
            symbols.extend_from_slice(&[0x12, 0, 1, 0]);
            strings.extend_from_slice(name.as_bytes());
            strings.push(0);
        }
        let mut out = vec![0; ELF_HEADER_BYTES];
        let mut vectors = vec![0; length];
        for core in 0..2 {
            for irq in 0..64 {
                let offset = core * 512 + (16 + irq) * 4;
                if let Some(word) = vectors.get_mut(offset..offset + 4) {
                    word.copy_from_slice(&handler.to_le_bytes());
                }
            }
        }
        let mut sections = Vec::new();
        for (name, kind, flags, address, data) in [
            (1u32, 1u32, 2, 0x2000_0000, vectors.as_slice()),
            (10, 3, 0, 0, names.as_slice()),
            (20, 2, 0, 0, symbols.as_slice()),
            (28, 3, 0, 0, strings.as_slice()),
        ] {
            sections.push((
                name,
                kind,
                flags,
                address,
                out.len() as u32,
                data.len() as u32,
            ));
            out.extend_from_slice(data);
            while !out.len().is_multiple_of(4) {
                out.push(0);
            }
        }
        let section_count = sections.len() as u16 + 1;
        let shoff = out.len() as u32;
        out.extend_from_slice(&[0; 40]);
        for (name, kind, flags, address, offset, size) in sections {
            let (link, info, entsize) = if kind == 2 { (4, 1, 16) } else { (0, 0, 0) };
            for v in [
                name, kind, flags, address, offset, size, link, info, 4, entsize,
            ] {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        out[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
        for (offset, value) in [
            (E_TYPE, object::elf::ET_EXEC),
            (E_MACHINE, object::elf::EM_ARM),
            (E_EHSIZE, ELF_HEADER_BYTES as u16),
            (E_SHENTSIZE, 40),
            (E_SHNUM, section_count),
            (E_SHSTRNDX, 2),
        ] {
            out[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        }
        out[E_VERSION..E_VERSION + 4].copy_from_slice(&1u32.to_le_bytes());
        out[E_SHOFF..E_SHOFF + 4].copy_from_slice(&shoff.to_le_bytes());
        out
    }

    #[test]
    fn irq_handlers_require_core_ownership_or_proc0_platform_irqs() {
        let mut d: rp1_build::metadata::Declaration = toml::from_str("[linux]\nkeep={}\n[proc0]\ngpio=[22]\ngpio_irq=[22]\ntimer=['ALARM0']\nspi0={sck=11,mosi=10,miso=9}\nspi2={sck=3,mosi=2,miso=1}\ndma={}\npio={sms=[0]}\n[proc1]\ngpio=[27]\ngpio_irq=[27]\ntimer=['ALARM1']\nuart2={tx=4,rx=5}\nspi5={sck=15,mosi=14,miso=13}\nadc={}\npwm1={}").unwrap();
        d.validate().unwrap();
        for gpio_irq in [true, false] {
            if !gpio_irq {
                d.proc0.gpio_irq.clear();
                d.proc1.gpio_irq.clear();
            }
            let desc = rp1_build::wire::descriptor("test", "0.1.0", &d, [0; 32], [0; 20]).unwrap();
            let note = Note::parse(&desc).unwrap();
            for core in 0..2 {
                for irq in 0..64 {
                    let mut bytes = irq_elf(0x2000_0401, VECTOR_SECTION_BYTES);
                    let offset = ELF_HEADER_BYTES + core * 512 + (16 + irq) * 4;
                    bytes[offset..offset + 4].copy_from_slice(&0x1000_0001u32.to_le_bytes());
                    let result =
                        check_irq_tables(&object::File::parse(bytes.as_slice()).unwrap(), &note);
                    let owned = (irq == 0 && gpio_irq)
                        || match core {
                            0 => [19, 21, 26, 40, 50, 51].contains(&irq),
                            _ => [24, 27, 41, 43, 52].contains(&irq),
                        };
                    assert_eq!(result.is_ok(), owned, "proc{core} IRQ{irq}: {result:?}");
                    if let Err(error) = result {
                        let expected = if core == 0 && matches!(irq, 53 | 57) {
                            format!("proc0 platform vectors: IRQ{irq}")
                        } else {
                            format!("proc{core} defines a handler")
                        };
                        assert!(error.to_string().contains(&expected), "{error}");
                    }
                }
            }
        }
    }

    #[test]
    fn note_refusals_name_the_version_and_the_missing_record() {
        let decl: rp1_build::metadata::Declaration = toml::from_str("[proc0]\ngpio=[22]").unwrap();
        let desc = rp1_build::wire::descriptor("test", "0.1.0", &decl, [0; 32], [0; 20]).unwrap();
        let mut old_type = rp1_build::wire::elf_note(&desc);
        old_type[8..12].copy_from_slice(&0x5250_3102u32.to_le_bytes());
        let error = descriptor(&old_type).unwrap_err().to_string();
        assert_eq!(
            error,
            "unsupported RP1 note: the ELF note has type 0x52503102, this reader reads \
             0x52503104: rebuild the firmware with this tree"
        );
        let mut old_version = rp1_build::wire::elf_note(&desc);
        old_version[24..26].copy_from_slice(&2u16.to_le_bytes());
        let error = descriptor(&old_version).unwrap_err().to_string();
        assert_eq!(
            error,
            "unsupported RP1 note: the note descriptor has version 2, this reader reads 516 (wire 4 layout 2): \
             rebuild the firmware with this tree"
        );
        // An unsupported type with an empty descriptor reports no version.
        let mut empty = rp1_build::wire::elf_note(&[]);
        empty[8..12].copy_from_slice(&0x5250_3102u32.to_le_bytes());
        let error = descriptor(&empty).unwrap_err().to_string();
        assert!(!error.contains("version"), "{error}");
        let error = descriptor(&rp1_build::wire::elf_note(&desc[..8]))
            .unwrap_err()
            .to_string();
        assert_eq!(error, "invalid RP1 note: the note header is malformed");

        let area = Note::parse(&desc)
            .unwrap()
            .get(note::SHM_AREA)
            .unwrap()
            .value;
        let start = area.as_ptr() as usize - desc.as_ptr() as usize - 8;
        let mut without = desc.clone();
        without.drain(start..start + 8 + area.len().next_multiple_of(4));
        let len = without.len() as u32;
        without[12..16].copy_from_slice(&len.to_le_bytes());
        let crc = note::crc32(&without[32..]);
        without[20..24].copy_from_slice(&crc.to_le_bytes());
        let error = descriptor(&rp1_build::wire::elf_note(&without))
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "invalid note: the mandatory SHM_AREA record is missing"
        );
    }

    #[test]
    fn dma_irq_admits_only_the_declaring_owner() {
        let decl: rp1_build::metadata::Declaration =
            toml::from_str("schema=4\n[proc0]\ndma={}").unwrap();
        let desc = rp1_build::wire::descriptor("test", "0.1.0", &decl, [0; 32], [0; 20]).unwrap();
        let note = Note::parse(&desc).unwrap();
        for core in 0..2 {
            let mut bytes = irq_elf(0x2000_0401, VECTOR_SECTION_BYTES);
            let offset = ELF_HEADER_BYTES + core * 512 + (16 + usize::from(board::DMA_IRQ)) * 4;
            bytes[offset..offset + 4].copy_from_slice(&0x1000_0001u32.to_le_bytes());
            let file = object::File::parse(bytes.as_slice()).unwrap();
            assert_eq!(check_irq_tables(&file, &note).is_ok(), core == 0);
        }
    }

    /// I5-53 (and I5-57): proc0 vectors 53 and 57 hold the platform's handlers together.
    #[test]
    fn platform_vectors_are_installed_together() {
        let desc = rp1_build::wire::descriptor(
            "test",
            "0.1.0",
            &toml::from_str("").unwrap(),
            [0; 32],
            [0; 20],
        )
        .unwrap();
        let note = Note::parse(&desc).unwrap();
        let (default, pcie, scmi) = (0x2000_0401, 0x2000_0501, 0x2000_0601);
        // The linker script PROVIDEs a missing handler's symbol as the default handler.
        let check = |pcie_symbol, v53: u32, v57: u32| {
            let symbols = [
                ("__rp1_p0_PCIE_OUT", pcie_symbol),
                ("__rp1_p0_PROC_MISC", scmi),
            ];
            let mut bytes = irq_elf_with(default, VECTOR_SECTION_BYTES, &symbols);
            for (irq, vector) in [(53, v53), (57, v57)] {
                let offset = ELF_HEADER_BYTES + (16 + irq) * 4;
                bytes[offset..offset + 4].copy_from_slice(&vector.to_le_bytes());
            }
            check_irq_tables(&object::File::parse(bytes.as_slice()).unwrap(), &note)
        };
        check(pcie, pcie, scmi).unwrap();
        check(pcie, default, default).unwrap();
        for (pcie_symbol, v53, v57) in [
            (pcie, default, scmi),
            (default, default, scmi),
            (pcie, scmi, scmi),
            (pcie, pcie, default),
        ] {
            let error = check(pcie_symbol, v53, v57).unwrap_err().to_string();
            assert!(error.contains("proc0 platform vectors"), "{error}");
        }
    }

    /// Rule 6 of the serving-core declaration: proc0's IRQ57 is the server in shared SRAM when
    /// proc0 serves, the relay in ISRAM when proc1 serves, and proc1's IO_BANK1 vector holds
    /// `__rp1_scmi_proc1_server` exactly when proc1 serves.
    #[test]
    fn scmi_vectors_follow_the_declared_serving_core() {
        let note_of = |body: &str| {
            let d: rp1_build::metadata::Declaration = toml::from_str(body).unwrap();
            d.validate().unwrap();
            rp1_build::wire::descriptor("test", "0.1.0", &d, [0; 32], [0; 20]).unwrap()
        };
        let proc0 = note_of("");
        let proc1 = note_of(
            "[services]\nscmi={core='proc1'}\n[proc0]\nwait_timer='ALARM1'\n[proc1]\nwait_timer='ALARM2'",
        );
        let (default, pcie, sram, isram, server1) = (
            0x2000_0401,
            0x2000_0501,
            0x2000_0601,
            0x1000_0041,
            0x2000_0701,
        );
        let check = |desc: &[u8], v57: u32, v1: u32, v_alarm2: u32| {
            let symbols = [
                ("__rp1_p0_PCIE_OUT", pcie),
                ("__rp1_p0_PROC_MISC", v57),
                ("__rp1_scmi_relay", isram),
                ("__rp1_scmi_proc1_server", server1),
                ("__rp1_scmi_wait_p0_alarm1", 0x1000_0101),
                ("__rp1_scmi_wait_p1_alarm2", 0x1000_0201),
            ];
            let mut bytes = irq_elf_with(default, VECTOR_SECTION_BYTES, &symbols);
            let relay_alarms = Note::parse(desc)
                .ok()
                .and_then(|n| n.get(note::PLATFORM))
                .is_some_and(|r| r.value[1] == 1);
            for (offset, vector) in [
                (
                    (16 + 27) * 4,
                    if relay_alarms { 0x1000_0101 } else { default },
                ),
                (
                    512 + (16 + 28) * 4,
                    if relay_alarms { v_alarm2 } else { default },
                ),
                ((16 + 53) * 4, pcie),
                ((16 + 57) * 4, v57),
                (512 + 17 * 4, v1),
            ] {
                let at = ELF_HEADER_BYTES + offset;
                bytes[at..at + 4].copy_from_slice(&vector.to_le_bytes());
            }
            let note = Note::parse(desc).unwrap();
            check_irq_tables(&object::File::parse(bytes.as_slice()).unwrap(), &note)
        };
        let services = check(&proc0, sram, default, default).unwrap().unwrap();
        assert_eq!(
            services_line(services),
            "services scmi=proc0 declared_priority=6 relay=none"
        );
        let services = check(&proc1, isram, server1, 0x1000_0201).unwrap().unwrap();
        assert_eq!(
            services_line(services),
            "services scmi=proc1 declared_priority=6 relay=io_bank1.0"
        );
        let error = check(&proc1, isram, server1, default)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("proc1 SCMI wait timer ALARM2 IRQ28"),
            "{error}"
        );
        let wrong_owner = rewrite_records(&proc1, |kind, flags, value| {
            let mut v = value.to_vec();
            if kind == note::PLATFORM {
                v.swap(6, 7);
            }
            vec![(kind, flags, v)]
        });
        let error = check(&wrong_owner, isram, server1, 0x1000_0201)
            .unwrap_err()
            .to_string();
        assert!(error.contains("not owned"), "{error}");
        let error = check(&proc1, isram, server1, 0x1000_0101)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("must enter __rp1_scmi_wait_p1_alarm2"),
            "{error}"
        );
        for (desc, v57, v1, error) in [
            (&proc0, isram, default, "IRQ57 is the SCMI relay"),
            (&proc0, sram, server1, "proc1 defines a handler for IRQ1"),
            (&proc1, sram, server1, "IRQ57 is the SCMI server"),
            (
                &proc1,
                isram,
                default,
                "proc1's IO_BANK1 vector is not its server",
            ),
        ] {
            let result = check(desc, v57, v1, 0x1000_0201).unwrap_err().to_string();
            assert!(result.contains(error), "{result}");
        }
    }

    /// A descriptor with each record passed through `edit` (kind, flags, value → records), its
    /// lengths and CRC made valid again.
    fn rewrite_records(
        desc: &[u8],
        mut edit: impl FnMut(u16, u16, &[u8]) -> Vec<(u16, u16, Vec<u8>)>,
    ) -> Vec<u8> {
        let mut out = desc[..32].to_vec();
        let mut at = 32;
        while at < desc.len() {
            let kind = u16::from_le_bytes([desc[at], desc[at + 1]]);
            let flags = u16::from_le_bytes([desc[at + 2], desc[at + 3]]);
            let len = u32::from_le_bytes(desc[at + 4..at + 8].try_into().unwrap()) as usize;
            for (kind, flags, value) in edit(kind, flags, &desc[at + 8..at + 8 + len]) {
                out.extend(kind.to_le_bytes());
                out.extend(flags.to_le_bytes());
                out.extend((value.len() as u32).to_le_bytes());
                out.extend(&value);
                out.resize(out.len().next_multiple_of(4), 0);
            }
            at += (8 + len + 3) & !3;
        }
        let total = out.len() as u32;
        out[12..16].copy_from_slice(&total.to_le_bytes());
        let crc = note::crc32(&out[32..]);
        out[20..24].copy_from_slice(&crc.to_le_bytes());
        out
    }

    /// rp1-build writes one SAFETY record into every NOTE; a reader that does not know the kind
    /// skips it, and cargo-rp1 refuses a missing, repeated or malformed one.
    #[test]
    fn the_safety_record() {
        let note_of = |body: &str| {
            let mut d: rp1_build::metadata::Declaration = toml::from_str(body).unwrap();
            let u32_type = rp1_build::metadata::TypeInfo::of::<u32>();
            d.types.insert("u32".into(), u32_type);
            d.validate().unwrap();
            rp1_build::wire::descriptor("test", "0.1.0", &d, [0; 32], [0; 20]).unwrap()
        };
        let plain = note_of("");
        assert!(!declared_safety(&Note::parse(&plain).unwrap()).unwrap());
        let with = |value: Vec<u8>| {
            rewrite_records(&plain, |kind, flags, v| {
                let value = if kind == note::SAFETY {
                    value.clone()
                } else {
                    v.to_vec()
                };
                vec![(kind, flags, value)]
            })
        };
        assert!(
            declared_safety(
                &Note::parse(&with(
                    note::SafetyRecord {
                        outputs: true,
                        lease: None
                    }
                    .encode()
                    .to_vec()
                ))
                .unwrap()
            )
            .unwrap()
        );
        // A lease needs a session, which this note has no records for.
        let lease = note::SafetyRecord {
            outputs: true,
            lease: Some(note::LeaseRecord {
                monitor: 0,
                lease_ms: 100,
                period_us: 5_000,
            }),
        };
        assert_eq!(
            Note::parse(&with(lease.encode().to_vec())).err(),
            Some(note::Error::Missing {
                kind: note::LINK_WAKE
            })
        );
        let leased = note_of(
            "startup_doorbell=26\n[proc0]\nwait_timer='ALARM0'\n\
             [proc1]\nhost_irq=true\ndoorbell=27\ngpio=[6]\n\
             [[shm]]\nname='up'\nkind='ring'\ncore='proc1'\ndirection='rp1-to-linux'\nmessage='u32'\ndepth=4\n\
             [safety]\nmonitor='proc0'\nowner='proc1'\nprogress_ms=20\nlease_ms=100\n\
             enable={gpio=6,kind='gpio',safe='low'}\n",
        );
        let leased = Note::parse(&leased).unwrap();
        assert!(declared_safety(&leased).unwrap());
        assert_eq!(leased.get(note::SAFETY).unwrap().value, lease.encode());
        // A reader that does not know the kind: a non-critical unknown record is skipped.
        let unknown = rewrite_records(&plain, |kind, flags, v| {
            vec![(
                if kind == note::SAFETY { 0x7e } else { kind },
                flags,
                v.to_vec(),
            )]
        });
        assert_eq!(
            Note::parse(&unknown).err(),
            Some(note::Error::Missing { kind: note::SAFETY })
        );
        // Without the record (an older rp1-build).
        let missing = rewrite_records(&plain, |kind, flags, v| {
            if kind == note::SAFETY {
                vec![]
            } else {
                vec![(kind, flags, v.to_vec())]
            }
        });
        assert_eq!(
            Note::parse(&missing).err(),
            Some(note::Error::Missing { kind: note::SAFETY })
        );
        // Repeated, wrong length, value above 1, critical.
        let twice = rewrite_records(&plain, |kind, flags, v| {
            let n = if kind == note::SAFETY { 2 } else { 1 };
            vec![(kind, flags, v.to_vec()); n]
        });
        assert_eq!(
            Note::parse(&twice).err(),
            Some(note::Error::Duplicate { kind: note::SAFETY })
        );
        for bad in [vec![], vec![0, 0], vec![2]] {
            assert_eq!(
                Note::parse(&with(bad.clone())).err(),
                Some(note::Error::Record { kind: note::SAFETY }),
                "{bad:?}"
            );
        }
        let critical = rewrite_records(&plain, |kind, flags, v| {
            vec![(
                kind,
                if kind == note::SAFETY { 1 } else { flags },
                v.to_vec(),
            )]
        });
        assert_eq!(
            Note::parse(&critical).err(),
            Some(note::Error::Record { kind: note::SAFETY })
        );
    }

    /// A descriptor whose PLATFORM record is edited by hand, with the CRC made valid again.
    fn edit_services(desc: &[u8], edit: impl FnOnce(&mut u16, &mut [u8])) -> Vec<u8> {
        let mut out = desc.to_vec();
        let mut at = 32;
        loop {
            let kind = u16::from_le_bytes([out[at], out[at + 1]]);
            let len = u32::from_le_bytes(out[at + 4..at + 8].try_into().unwrap()) as usize;
            if kind == note::PLATFORM {
                let mut flags = u16::from_le_bytes([out[at + 2], out[at + 3]]);
                edit(&mut flags, &mut out[at + 8..at + 8 + len]);
                out[at + 2..at + 4].copy_from_slice(&flags.to_le_bytes());
                break;
            }
            at += (8 + len + 3) & !3;
        }
        let crc = note::crc32(&out[32..]);
        out[20..24].copy_from_slice(&crc.to_le_bytes());
        out
    }

    /// A descriptor with `claim` added to OWNERSHIP, its lengths and CRC made valid again.
    fn add_claim(desc: &[u8], claim: [u8; 4]) -> Vec<u8> {
        let mut out = desc[..32].to_vec();
        let mut at = 32;
        while at < desc.len() {
            let kind = u16::from_le_bytes([desc[at], desc[at + 1]]);
            let len = u32::from_le_bytes(desc[at + 4..at + 8].try_into().unwrap()) as usize;
            let mut value = desc[at + 8..at + 8 + len].to_vec();
            if kind == note::OWNERSHIP {
                let count = u32::from_le_bytes(value[..4].try_into().unwrap()) + 1;
                value[..4].copy_from_slice(&count.to_le_bytes());
                value.extend(claim);
            }
            out.extend(&desc[at..at + 4]);
            out.extend((value.len() as u32).to_le_bytes());
            out.extend(&value);
            out.resize(out.len().next_multiple_of(4), 0);
            at += (8 + len + 3) & !3;
        }
        let total = out.len() as u32;
        out[12..16].copy_from_slice(&total.to_le_bytes());
        let crc = note::crc32(&out[32..]);
        out[20..24].copy_from_slice(&crc.to_le_bytes());
        out
    }

    /// Hand-edited NOTE and ELF combinations that no declaration produces: a wait alarm that
    /// another core also owns, a relay line or bit other than the implemented one, a critical
    /// PLATFORM record, an IRQ57 that is not the
    /// relay itself when proc1 serves, and proc0's two platform slots on other handlers.
    #[test]
    fn scmi_checks_refuse_hand_edited_combinations() {
        let note_of = |body: &str| {
            let d: rp1_build::metadata::Declaration = toml::from_str(body).unwrap();
            d.validate().unwrap();
            rp1_build::wire::descriptor("test", "0.1.0", &d, [0; 32], [0; 20]).unwrap()
        };
        let proc0 = note_of("");
        let proc1 = note_of(
            "[services]\nscmi={core='proc1'}\n[proc0]\nwait_timer='ALARM1'\n[proc1]\nwait_timer='ALARM2'",
        );
        let (default, pcie, sram, relay, server1, other) = (
            0x2000_0401,
            0x2000_0501,
            0x2000_0601,
            0x1000_0041,
            0x2000_0701,
            0x1000_0081,
        );
        // The vectors, and the address of the symbols the image defines.
        let check = |desc: &[u8],
                     v53: u32,
                     v57: u32,
                     v1: u32,
                     misc: u32|
         -> std::result::Result<_, String> {
            let note = Note::parse(desc).map_err(|e| format!("{e:?}"))?;
            let symbols = [
                ("__rp1_p0_PCIE_OUT", pcie),
                ("__rp1_p0_PROC_MISC", misc),
                ("__rp1_scmi_relay", relay),
                ("__rp1_scmi_proc1_server", server1),
                ("__rp1_scmi_wait_p0_alarm1", 0x1000_0101),
                ("__rp1_scmi_wait_p1_alarm2", 0x1000_0201),
            ];
            let mut bytes = irq_elf_with(default, VECTOR_SECTION_BYTES, &symbols);
            let relay_alarms = Note::parse(desc)
                .ok()
                .and_then(|n| n.get(note::PLATFORM))
                .is_some_and(|r| r.value[1] == 1);
            for (offset, vector) in [
                (
                    (16 + 27) * 4,
                    if relay_alarms { 0x1000_0101 } else { default },
                ),
                (
                    512 + (16 + 28) * 4,
                    if relay_alarms { 0x1000_0201 } else { default },
                ),
                ((16 + 53) * 4, v53),
                ((16 + 57) * 4, v57),
                (512 + 17 * 4, v1),
            ] {
                let at = ELF_HEADER_BYTES + offset;
                bytes[at..at + 4].copy_from_slice(&vector.to_le_bytes());
            }
            check_irq_tables(&object::File::parse(bytes.as_slice()).unwrap(), &note)
                .map_err(|e| e.to_string())
        };
        check(&proc1, pcie, relay, server1, relay).unwrap();
        check(&proc0, pcie, sram, default, sram).unwrap();
        check(&proc0, default, default, default, sram).unwrap();
        let relay_bit = |bit| edit_services(&proc1, |_, v| v[4] = bit);
        let critical = edit_services(&proc1, |flags, _| *flags = 1);
        let alarm = note::ownership_kind::TIMER_ALARM;
        let also = |claim| add_claim(&proc1, claim);
        let cases = [
            // A wait alarm listed for its owner and also for another core.
            (
                "ALARM1 also proc1's",
                check(&also([alarm, 2, 1, 0]), pcie, relay, server1, relay),
            ),
            (
                "ALARM2 also proc0's",
                check(&also([alarm, 1, 2, 0]), pcie, relay, server1, relay),
            ),
            (
                "ALARM1 also both cores'",
                check(&also([alarm, 3, 1, 0]), pcie, relay, server1, relay),
            ),
            (
                "relay bit 1",
                check(&relay_bit(1), pcie, relay, server1, relay),
            ),
            (
                "relay bit 31",
                check(&relay_bit(31), pcie, relay, server1, relay),
            ),
            ("critical", check(&critical, pcie, relay, server1, relay)),
            // IRQ57 at another ISRAM function that the platform alias also names.
            ("not the relay", check(&proc1, pcie, other, server1, other)),
            // proc0 serves, and both platform slots hold other valid handlers.
            (
                "both elsewhere",
                check(&proc0, other, other | 0x100, default, sram),
            ),
            (
                "one elsewhere",
                check(&proc0, default, other, default, sram),
            ),
        ];
        let accepted: Vec<_> = cases.iter().filter(|(_, r)| r.is_ok()).collect();
        assert!(accepted.is_empty(), "accepted: {accepted:?}");
    }

    /// A startup doorbell's IRQ0 enters the generated IO_BANK0 handler on proc0 and, when
    /// proc1 owns the host vector, on proc1; the default handler or the other core's
    /// dispatcher is refused.
    #[test]
    fn a_startup_doorbell_enters_the_generated_bank0_handlers() {
        let note_of = |body: &str| {
            let d: rp1_build::metadata::Declaration = toml::from_str(body).unwrap();
            d.validate().unwrap();
            rp1_build::wire::descriptor("test", "0.1.0", &d, [0; 32], [0; 20]).unwrap()
        };
        let proc1_owner = note_of(
            "startup_doorbell = 26\n[proc0]\nwait_timer = 'ALARM0'\n[proc1]\nhost_irq = true",
        );
        let (default, p0, p1) = (0x2000_0401, 0x1000_0101, 0x1000_0201);
        let check = |desc: &[u8], v0: u32, v1: u32| {
            let note = Note::parse(desc).unwrap();
            let symbols = [("__rp1_p0_IO_BANK0", p0), ("__rp1_p1_IO_BANK0", p1)];
            let mut bytes = irq_elf_with(default, VECTOR_SECTION_BYTES, &symbols);
            for (offset, vector) in [(16 * 4, v0), (512 + 16 * 4, v1)] {
                let at = ELF_HEADER_BYTES + offset;
                bytes[at..at + 4].copy_from_slice(&vector.to_le_bytes());
            }
            check_irq_tables(&object::File::parse(bytes.as_slice()).unwrap(), &note)
                .map(|_| ())
                .map_err(|e| e.to_string())
        };
        check(&proc1_owner, p0, p1).unwrap();
        for (v0, v1, core) in [(p0, default, 1), (default, p1, 0), (p0, p0, 1), (p1, p1, 0)] {
            let error = check(&proc1_owner, v0, v1).unwrap_err();
            assert!(
                error.contains(&format!("proc{core} startup doorbell IRQ0 must enter")),
                "{error}"
            );
        }
    }

    #[test]
    fn irq_tables_require_thumb_handlers_in_image_or_isram() {
        let desc = rp1_build::wire::descriptor(
            "test",
            "0.1.0",
            &toml::from_str("").unwrap(),
            [0; 32],
            [0; 20],
        )
        .unwrap();
        let note = Note::parse(&desc).unwrap();
        for address in [0x1000_0000, 0x2000_0400] {
            let bytes = irq_elf(address | 1, VECTOR_SECTION_BYTES);
            check_irq_tables(&object::File::parse(bytes.as_slice()).unwrap(), &note).unwrap();
            for (core, irq) in [(0, 0), (1, 63), (0, 61)] {
                for bad in [address, 0, 0x1000_2001, 0x2000_c001] {
                    let mut broken = bytes.clone();
                    let offset = ELF_HEADER_BYTES + core * 512 + (16 + irq) * 4;
                    broken[offset..offset + 4].copy_from_slice(&bad.to_le_bytes());
                    let error =
                        check_irq_tables(&object::File::parse(broken.as_slice()).unwrap(), &note)
                            .unwrap_err();
                    assert!(error.to_string().contains(&format!("proc{core} IRQ{irq}")));
                }
            }
        }
        for length in [VECTOR_SECTION_BYTES - 1, VECTOR_SECTION_BYTES + 4] {
            let bytes = irq_elf(0x2000_0401, length);
            assert!(
                check_irq_tables(&object::File::parse(bytes.as_slice()).unwrap(), &note).is_err()
            );
        }
    }
}
