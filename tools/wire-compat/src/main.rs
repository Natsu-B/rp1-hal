//! Wire-compatibility harness.
//!
//! `emit DIR LABEL` writes this tree's link artifacts for one fixed declaration, one file per
//! wire entry point, plus `MANIFEST` naming LABEL and the SHA-256 of every file. The final
//! DTB is this tree's generated overlay, compiled with dtc and applied to the synthetic board
//! DTB of this tree's tests; it needs `dtc` (or `RP1_DTC`).
//! `check DIR` verifies the manifest and feeds each file to this tree's parser for that entry
//! point. The harness uses only APIs that exist in the pinned tree, so the same source builds
//! against both trees.
use rp1_build::{
    generate,
    metadata::{Declaration, TypeInfo},
    overlay::compile,
    wire,
};
use rp1_dt::{check::final_conflicts, fdt::Fdt};
use rp1_proto::{
    note::{self, LinkWake, Note, ShmRegion},
    shm::{Header, HeaderInit},
    status,
    wake::{BootEpoch, Session},
};
use sha2::{Digest, Sha256};
use std::{env, fs, path::Path, process::ExitCode};

/// One proc1 uplink ring with link wake and a startup doorbell: the shape that exercises every
/// wire identifier (NOTE, DT ABI, status ABI, DDR header, LINK_WAKE).
const DECLARATION: &str = r#"
startup_doorbell = 26
[proc0]
wait_timer = "ALARM1"
[proc1]
host_irq = true
doorbell = 27
[[shm]]
name = "up"
kind = "ring"
core = "proc1"
direction = "rp1-to-linux"
message = "u32"
depth = 4
"#;

const FILES: [&str; 6] = [
    "note-elf.hex",
    "note-descriptor.hex",
    "final-dtb.hex",
    "status-page.hex",
    "shm-header.hex",
    "link-wake.hex",
];
/// Boot epoch and header generation of the synthetic status page and header.
const EPOCH: u32 = 2;
/// Synthetic board DTB of this tree's final-DTB tests, with no substitutions.
const BOARD: &str = include_str!("../../../rp1-build/tests/fixtures/board.dts");
/// Length of the status page and of the published DDR header.
const STATUS_PAGE_LEN: usize = rp1_proto::wake::mailbox::END;
const HEADER_LEN: usize = 64;

type Result<T> = std::result::Result<T, String>;

/// The six inputs, one per wire entry point.
struct Inputs {
    note_elf: Vec<u8>,
    descriptor: Vec<u8>,
    final_dtb: Vec<u8>,
    status_page: Vec<u8>,
    shm_header: Vec<u8>,
    link_wake: Vec<u8>,
}
impl Inputs {
    fn files(&self) -> [&[u8]; 6] {
        [
            &self.note_elf,
            &self.descriptor,
            &self.final_dtb,
            &self.status_page,
            &self.shm_header,
            &self.link_wake,
        ]
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut s: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    s.push('\n');
    s
}
fn unhex(s: &str) -> Result<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) {
        return Err("odd hex length".into());
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|e| e.to_string()))
        .collect()
}
fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Compile DTS source with this tree's `rp1_build::overlay::compile` (dtc with `-@`).
fn dtc(scratch: &Path, name: &str, source: &str) -> Result<Vec<u8>> {
    let dts = scratch.join(format!("{name}.dts"));
    let dtb = scratch.join(format!("{name}.dtb"));
    fs::write(&dts, source).map_err(|e| e.to_string())?;
    compile(&dts, &dtb).map_err(|e| format!("{name}: {e}"))?;
    fs::read(&dtb).map_err(|e| e.to_string())
}

/// The final DTB Linux would get: this tree's generated overlay, compiled and applied with
/// the loader's overlay code to the synthetic board DTB.
fn final_dtb(dts: &str, scratch: &Path) -> Result<Vec<u8>> {
    fs::create_dir_all(scratch).map_err(|e| e.to_string())?;
    let board = BOARD
        .replace("@EXTRA_RESERVED@", "")
        .replace("@EXTRA_RP1@", "");
    let base = dtc(scratch, "board", &board)?;
    let overlay = dtc(scratch, "overlay", dts)?;
    fs::remove_dir_all(scratch).map_err(|e| e.to_string())?;
    let mut fdt = Fdt::parse(&base).map_err(|e| e.to_string())?;
    rp1_dt::overlay::apply(&mut fdt, &overlay).map_err(|e| format!("overlay: {e}"))?;
    Ok(fdt.to_bytes())
}

/// The header as proc0 publishes it for this NOTE: every `SHM_REGION` is passed, so the
/// header's region count matches the NOTE.
fn publish_header(parsed: &Note<'_>, note_sha256: &[u8; 32], caps: u32) -> Result<Vec<u8>> {
    let mut regions = Vec::new();
    for record in parsed.records() {
        let record = record.map_err(|e| format!("{e:?}"))?;
        if record.kind == note::SHM_REGION {
            regions.push(ShmRegion::parse(record.value).map_err(|e| format!("{e:?}"))?);
        }
    }
    let ddr_end = regions
        .iter()
        .map(|r| (r.ddr_offset + r.ddr_len) as usize)
        .max()
        .unwrap_or(0)
        .max(HEADER_LEN);
    let sram_end = regions
        .iter()
        .map(|r| usize::from(r.sram_offset) + usize::from(r.sram_len))
        .max()
        .unwrap_or(0);
    let mut ddr = vec![0u64; ddr_end.div_ceil(8)];
    let mut link = vec![0u64; sram_end.div_ceil(8).max(1)];
    let epoch = BootEpoch::new(EPOCH).map_err(|e| format!("{e:?}"))?;
    // SAFETY: both buffers are 8-byte aligned and cover every region of the NOTE's layout.
    unsafe {
        let init =
            HeaderInit::begin(ddr.as_mut_ptr().cast(), epoch).map_err(|e| format!("{e:?}"))?;
        init.publish(
            link.as_mut_ptr().cast(),
            &regions,
            note_sha256,
            0,
            caps,
            || Ok(()),
        )
        .map_err(|e| format!("{e:?}"))?;
    }
    Ok(ddr[..HEADER_LEN / 8]
        .iter()
        .flat_map(|w| w.to_ne_bytes())
        .collect())
}

fn emit(dir: &Path, label: &str) -> Result<()> {
    let mut d: Declaration = toml::from_str(DECLARATION).map_err(|e| e.to_string())?;
    d.types.insert("u32".into(), TypeInfo::of::<u32>());
    let hash = d.declaration_hash().map_err(|e| e.to_string())?;
    // A fixed zero source revision: the fixtures carry no build provenance.
    let a = generate("wire-compat", "0.1.0", &d, hash, [0; 20]).map_err(|e| e.to_string())?;
    let parsed = Note::parse(&a.note).map_err(|e| format!("{e:?}"))?;

    let mut page = [0u8; STATUS_PAGE_LEN];
    let mut put =
        |offset: usize, word: u32| page[offset..offset + 4].copy_from_slice(&word.to_le_bytes());
    put(status::EPOCH, EPOCH);
    put(status::ABI, status::ABI_VALUE);

    let wake = parsed.get(note::LINK_WAKE).ok_or("no LINK_WAKE")?;
    let caps = LinkWake::parse(wake.value)
        .map_err(|e| format!("{e:?}"))?
        .required_caps;

    let inputs = Inputs {
        note_elf: wire::elf_note(&a.note),
        descriptor: a.note.clone(),
        final_dtb: final_dtb(&a.dts, &dir.join(".dtc"))?,
        status_page: page.to_vec(),
        shm_header: publish_header(&parsed, &sha256(&a.note), caps)?,
        link_wake: wake.value.to_vec(),
    };
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut manifest = format!("source={label}\n");
    for (name, bytes) in FILES.iter().zip(inputs.files()) {
        fs::write(dir.join(name), hex(bytes)).map_err(|e| e.to_string())?;
        manifest.push_str(&format!("{name} {}", hex(&sha256(bytes))));
    }
    fs::write(dir.join("MANIFEST"), manifest).map_err(|e| e.to_string())
}

fn read(dir: &Path) -> Result<(String, Inputs)> {
    let manifest =
        fs::read_to_string(dir.join("MANIFEST")).map_err(|e| format!("MANIFEST: {e}"))?;
    let mut lines = manifest.lines();
    let source = lines
        .next()
        .and_then(|l| l.strip_prefix("source="))
        .ok_or("MANIFEST lacks source=")?
        .to_owned();
    let mut files = Vec::new();
    for name in FILES {
        let bytes =
            unhex(&fs::read_to_string(dir.join(name)).map_err(|e| format!("{name}: {e}"))?)?;
        let want = lines
            .next()
            .and_then(|l| l.strip_prefix(name))
            .map(str::trim)
            .ok_or(format!("MANIFEST lacks {name}"))?;
        if hex(&sha256(&bytes)).trim() != want {
            return Err(format!("{name}: SHA-256 differs from MANIFEST"));
        }
        files.push(bytes);
    }
    if lines.next().is_some() {
        return Err("MANIFEST has extra lines".into());
    }
    let [
        note_elf,
        descriptor,
        final_dtb,
        status_page,
        shm_header,
        link_wake,
    ] = <[Vec<u8>; 6]>::try_from(files).map_err(|_| "file count")?;
    Ok((
        source,
        Inputs {
            note_elf,
            descriptor,
            final_dtb,
            status_page,
            shm_header,
            link_wake,
        },
    ))
}

fn exact<'a>(name: &str, bytes: &'a [u8], len: usize) -> Result<&'a [u8]> {
    (bytes.len() == len)
        .then_some(bytes)
        .ok_or(format!("{name} is {} bytes, expected {len}", bytes.len()))
}
fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

/// The final DTB must pass `final_conflicts` with no finding at all, and each of the two
/// wire properties, changed on its own, must produce exactly one finding naming it.
fn final_dtb_case(dtb: &[u8], descriptor: &[u8]) -> Result<()> {
    let fdt = Fdt::parse(dtb).map_err(|e| e.to_string())?;
    let findings = |fdt: &Fdt| final_conflicts(fdt, descriptor).map_err(|e| e.to_string());
    let clean = findings(&fdt)?;
    if !clean.is_empty() {
        return Err(format!(
            "findings on the producer's DTB: {}",
            clean.join("; ")
        ));
    }
    let node = fdt.find("/rp1-firmware").ok_or("no /rp1-firmware")?;
    let abi = fdt.prop(node, "rp1,abi").ok_or("no rp1,abi")?.to_vec();
    let mut flipped = fdt.prop(node, "rp1,note").ok_or("no rp1,note")?.to_vec();
    *flipped.last_mut().ok_or("empty rp1,note")? ^= 1;
    let abi_cells = fdt.cells(node, "rp1,abi").ok_or("malformed rp1,abi")?;
    let [abi_value] = abi_cells[..] else {
        return Err("rp1,abi is not one cell".into());
    };
    type Edit = Box<dyn Fn(&mut Fdt)>;
    let cases: [(&str, &str, Edit); 4] = [
        ("rp1,note with one byte changed", "rp1,note", {
            Box::new(move |f: &mut Fdt| f.set_prop(node, "rp1,note", flipped.clone()))
        }),
        ("rp1,note removed", "rp1,note", {
            Box::new(move |f: &mut Fdt| f.remove_prop(node, "rp1,note"))
        }),
        ("rp1,abi one higher", "rp1,abi", {
            Box::new(move |f: &mut Fdt| {
                f.set_prop(node, "rp1,abi", (abi_value + 1).to_be_bytes().to_vec())
            })
        }),
        ("rp1,abi on the root node instead", "rp1,abi", {
            Box::new(move |f: &mut Fdt| {
                f.remove_prop(node, "rp1,abi");
                f.set_prop(0, "rp1,abi", abi.clone());
            })
        }),
    ];
    for (what, property, edit) in cases {
        let mut changed = fdt.clone();
        edit(&mut changed);
        match findings(&changed)?.as_slice() {
            [one] if one.contains(property) => {}
            other => {
                return Err(format!(
                    "{what}: expected one {property} finding, got {other:?}"
                ));
            }
        }
    }
    Ok(())
}

/// Each entry point on its own input. Each tree accepts its own data.
fn check(dir: &Path) -> Result<()> {
    let (source, f) = read(dir)?;
    println!(
        "checking fixtures from {source} with {} parsers",
        env!("CARGO_PKG_NAME")
    );
    let mut failed = Vec::new();
    let mut case = |name: &str, result: Result<()>| match result {
        Ok(()) => println!("  ok   {name}"),
        Err(e) => {
            println!("  FAIL {name}: {e}");
            failed.push(name.to_owned());
        }
    };
    case("ELF note envelope (note::descriptor)", {
        note::descriptor(&f.note_elf)
            .map_err(|e| format!("{e:?}"))
            .and_then(|d| {
                (d == f.descriptor.as_slice())
                    .then_some(())
                    .ok_or("descriptor differs".into())
            })
    });
    let parsed = Note::parse(&f.descriptor).map_err(|e| format!("{e:?}"));
    case(
        "descriptor (Note::parse)",
        parsed.as_ref().map(|_| ()).map_err(Clone::clone),
    );
    case(
        "final DTB: clean, and rp1,note / rp1,abi changes refused (final_conflicts)",
        final_dtb_case(&f.final_dtb, &f.descriptor),
    );
    case(
        "status page ABI word (status::abi_version, compared with ABI_VERSION, even EPOCH)",
        exact("status page", &f.status_page, STATUS_PAGE_LEN).and_then(|page| {
            match status::abi_version(word(page, status::ABI)) {
                Some(v) if v == status::ABI_VERSION && word(page, status::EPOCH) & 1 == 0 => Ok(()),
                v => Err(format!("ABI version {v:?}")),
            }
        }),
    );
    case(
        "published DDR header (Header::open, region count = NOTE)",
        exact("DDR header", &f.shm_header, HEADER_LEN).and_then(|bytes| {
            let mut aligned = [0u64; HEADER_LEN / 8];
            aligned
                .iter_mut()
                .zip(bytes.as_chunks::<8>().0)
                .for_each(|(w, b)| *w = u64::from_ne_bytes(*b));
            let parsed = parsed.as_ref().map_err(Clone::clone)?;
            let regions = parsed
                .records()
                .filter(|r| r.as_ref().is_ok_and(|r| r.kind == note::SHM_REGION))
                .count();
            let session =
                Session::new(word(bytes, 56), word(bytes, 12)).map_err(|e| format!("{e:?}"))?;
            // SAFETY: an aligned 64-byte buffer that lives across the call.
            let header = unsafe {
                Header::open(
                    aligned.as_ptr().cast(),
                    &sha256(&f.descriptor),
                    session,
                    word(bytes, 60),
                )
            }
            .map_err(|e| format!("{e:?}"))?;
            (header.regions() as usize == regions)
                .then_some(())
                .ok_or(format!(
                    "header lists {} regions, NOTE {regions}",
                    header.regions()
                ))
        }),
    );
    case(
        "LINK_WAKE record (LinkWake::parse)",
        link_wake(&f.link_wake),
    );
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("{} case(s) failed", failed.len()))
    }
}

/// Adapter over this tree's `LINK_WAKE` parser; a later tree that replaces the API keeps
/// this name so that the pinned harness source still builds against the pinned tree.
fn link_wake(value: &[u8]) -> Result<()> {
    LinkWake::parse(value)
        .map(|_| ())
        .map_err(|e| format!("{e:?}"))
}

/// Use the local descriptor and DTB as the base for each separate property edit.
fn cross(local: &Path, foreign: &Path) -> Result<()> {
    let (_, own) = read(local)?;
    let (_, other) = read(foreign)?;
    let (version, elf_type, wake_abi, header_word) = match note::VERSION {
        3 => (0x304, 0x5250_3104, 0x304, 0x0040_0304),
        0x304 => (3, 0x5250_3103, 1, 0x0040_0002),
        v => return Err(format!("unexpected local version {v}")),
    };
    assert_eq!(
        note::descriptor(&other.note_elf).err(),
        Some(note::Error::OtherType { found: elf_type })
    );
    println!("  refused foreign ELF envelope {elf_type:#x}");
    assert_eq!(
        Note::parse(&other.descriptor).err(),
        Some(note::Error::OtherVersion { found: version })
    );
    println!("  refused foreign descriptor {version:#x}");

    let base = Fdt::parse(&own.final_dtb).map_err(|e| e.to_string())?;
    let source = Fdt::parse(&other.final_dtb).map_err(|e| e.to_string())?;
    let node = base.find("/rp1-firmware").ok_or("missing local firmware")?;
    let from = source
        .find("/rp1-firmware")
        .ok_or("missing foreign firmware")?;
    for name in ["rp1,abi", "rp1,note"] {
        let mut changed = base.clone();
        changed.set_prop(
            node,
            name,
            source
                .prop(from, name)
                .ok_or("missing foreign property")?
                .to_vec(),
        );
        let findings = final_conflicts(&changed, &own.descriptor).map_err(|e| e.to_string())?;
        assert!(
            matches!(&findings[..],[one] if one.contains(name)),
            "{findings:?}"
        );
        println!("  refused foreign {name}");
    }
    let abi = status::abi_version(word(&other.status_page, status::ABI));
    assert_eq!(abi, Some(version));
    assert_ne!(abi, Some(status::ABI_VERSION));
    println!("  foreign live ABI {version:#x} differs from this tree's");
    assert_eq!(
        LinkWake::parse(&other.link_wake).err(),
        Some(note::Error::WakeAbi { found: wake_abi })
    );
    println!("  refused foreign LINK_WAKE {wake_abi:#x}");

    let bytes = exact("DDR header", &other.shm_header, HEADER_LEN)?;
    assert_eq!(word(bytes, 8), header_word);
    let mut aligned = [0u64; HEADER_LEN / 8];
    for (dst, src) in aligned.iter_mut().zip(bytes.as_chunks::<8>().0) {
        *dst = u64::from_ne_bytes(*src);
    }
    let session = Session::new(word(bytes, 56), word(bytes, 12)).map_err(|e| format!("{e:?}"))?;
    // SAFETY: aligned storage covers the producer's complete header for the call.
    let result = unsafe {
        Header::open(
            aligned.as_ptr().cast(),
            &sha256(&other.descriptor),
            session,
            word(bytes, 60),
        )
    };
    assert_eq!(
        result.err(),
        Some(rp1_proto::shm::HeaderError::Incompatible)
    );
    println!("  refused foreign packed header {header_word:#x}");
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[1..] {
        ["emit", dir, label] => emit(Path::new(dir), label),
        ["check", dir] => check(Path::new(dir)),
        ["cross", local, foreign] => cross(Path::new(local), Path::new(foreign)),
        _ => Err("usage: wire-compat emit DIR LABEL | check DIR | cross LOCAL FOREIGN".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("wire-compat: {e}");
            ExitCode::FAILURE
        }
    }
}
