//! Wire-compatibility harness.
//!
//! `emit DIR LABEL` writes this tree's link artifacts for one fixed declaration, one file per
//! wire entry point, plus `MANIFEST` naming LABEL and the SHA-256 of every file.
//! `check DIR` verifies the manifest and feeds each file to this tree's parser for that entry
//! point. The harness uses only APIs that exist in the pinned tree, so the same source builds
//! against both trees.
use rp1_build::{
    generate,
    metadata::{Declaration, TypeInfo},
    wire,
};
use rp1_dt::{check::final_conflicts, fdt::Fdt};
use rp1_proto::{
    note::{self, LinkWake, Note},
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
    "dt-fragment.hex",
    "status-page.hex",
    "shm-header.hex",
    "link-wake.hex",
];
/// Boot epoch and header generation of the synthetic status page and header.
const EPOCH: u32 = 2;

type Result<T> = std::result::Result<T, String>;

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

/// An empty flattened device tree: header, empty reservation map, root node only.
fn empty_fdt() -> Vec<u8> {
    let structure: [u32; 4] = [1, 0, 2, 9]; // BEGIN_NODE "" (padded), END_NODE, END
    let off_rsv = 40u32;
    let off_struct = off_rsv + 16;
    let size_struct = 16u32;
    let off_strings = off_struct + size_struct;
    let total = off_strings;
    let mut b = Vec::new();
    for w in [
        0xd00d_feedu32,
        total,
        off_struct,
        off_strings,
        off_rsv,
        17,
        16,
        0,
        0,
        size_struct,
    ] {
        b.extend(w.to_be_bytes());
    }
    b.extend([0u8; 16]);
    for w in structure {
        b.extend(w.to_be_bytes());
    }
    b
}

/// The value of `rp1,abi = <N>;` in the generated overlay source.
fn dts_abi(dts: &str) -> Result<u32> {
    let rest = dts
        .split("rp1,abi = <")
        .nth(1)
        .ok_or("overlay has no rp1,abi")?;
    let end = rest.find('>').ok_or("malformed rp1,abi")?;
    rest[..end]
        .trim()
        .parse()
        .map_err(|e| format!("rp1,abi: {e}"))
}

fn emit(dir: &Path, label: &str) -> Result<()> {
    let mut d: Declaration = toml::from_str(DECLARATION).map_err(|e| e.to_string())?;
    d.types.insert("u32".into(), TypeInfo::of::<u32>());
    let hash = d.declaration_hash().map_err(|e| e.to_string())?;
    // A fixed zero source revision: the fixtures carry no build provenance.
    let a = generate("wire-compat", "0.1.0", &d, hash, [0; 20]).map_err(|e| e.to_string())?;
    let parsed = Note::parse(&a.note).map_err(|e| format!("{e:?}"))?;

    let mut fdt = Fdt::parse(&empty_fdt()).map_err(|e| e.to_string())?;
    // A synthetic skeleton with only the labels and nodes the final-DTB check looks up before
    // it compares the NOTE and ABI. It holds no board data, so the check reports board
    // conflicts too; `check` reads only the NOTE and ABI findings.
    let rp1 = fdt.child_or_add(0, "rp1");
    let gpio = fdt.child_or_add(rp1, "gpio");
    fdt.set_prop(gpio, "#gpio-cells", 2u32.to_be_bytes().to_vec());
    let reserved: Vec<u8> = [26u32, 2].iter().flat_map(|c| c.to_be_bytes()).collect();
    fdt.set_prop(gpio, "gpio-reserved-ranges", reserved);
    fdt.child_or_add(0, "reserved-memory");
    let symbols = fdt.child_or_add(0, "__symbols__");
    fdt.set_prop(symbols, "rp1", b"/rp1\0".to_vec());
    fdt.set_prop(symbols, "rp1_gpio", b"/rp1/gpio\0".to_vec());
    let node = fdt.child_or_add(0, "rp1-firmware");
    fdt.set_prop(node, "rp1,note", a.note.clone());
    fdt.set_prop(node, "rp1,abi", dts_abi(&a.dts)?.to_be_bytes().to_vec());

    let mut page = [0u8; rp1_proto::wake::mailbox::END];
    let mut put =
        |offset: usize, word: u32| page[offset..offset + 4].copy_from_slice(&word.to_le_bytes());
    put(status::EPOCH, EPOCH);
    put(status::ABI, status::ABI_VALUE);

    let wake = parsed.get(note::LINK_WAKE).ok_or("no LINK_WAKE")?;
    let caps = LinkWake::parse(wake.value)
        .map_err(|e| format!("{e:?}"))?
        .required_caps;
    let mut header = [0u64; 8];
    let base = header.as_mut_ptr().cast::<u8>();
    let epoch = BootEpoch::new(EPOCH).map_err(|e| format!("{e:?}"))?;
    let mut link = [0u64; 8];
    // SAFETY: both buffers are 8-byte aligned and 64 bytes; no regions are reset.
    unsafe {
        let init = HeaderInit::begin(base, epoch).map_err(|e| format!("{e:?}"))?;
        init.publish(
            link.as_mut_ptr().cast(),
            &[],
            &sha256(&a.note),
            0,
            caps,
            || Ok(()),
        )
        .map_err(|e| format!("{e:?}"))?;
    }
    let header: Vec<u8> = header.iter().flat_map(|w| w.to_ne_bytes()).collect();

    let contents: [Vec<u8>; 6] = [
        wire::elf_note(&a.note),
        a.note.clone(),
        fdt.to_bytes(),
        page.to_vec(),
        header,
        wake.value.to_vec(),
    ];
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut manifest = format!("source={label}\n");
    for (name, bytes) in FILES.iter().zip(&contents) {
        fs::write(dir.join(name), hex(bytes)).map_err(|e| e.to_string())?;
        manifest.push_str(&format!("{name} {}", hex(&sha256(bytes))));
    }
    fs::write(dir.join("MANIFEST"), manifest).map_err(|e| e.to_string())
}

fn read(dir: &Path) -> Result<(String, Vec<Vec<u8>>)> {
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
    Ok((source, files))
}

/// Each entry point on its own file. Every case must accept wire-3 data from either tree.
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
        note::descriptor(&f[0])
            .map_err(|e| format!("{e:?}"))
            .and_then(|d| {
                (d == f[1].as_slice())
                    .then_some(())
                    .ok_or("descriptor differs".into())
            })
    });
    case(
        "descriptor (Note::parse)",
        Note::parse(&f[1]).map(|_| ()).map_err(|e| format!("{e:?}")),
    );
    case("final DTB rp1,note and rp1,abi (final_conflicts)", {
        Fdt::parse(&f[2])
            .map_err(|e| e.to_string())
            .and_then(|fdt| final_conflicts(&fdt, &f[1]).map_err(|e| e.to_string()))
            .and_then(|bad| {
                let bad: Vec<_> = bad
                    .into_iter()
                    .filter(|m| m.contains("rp1,note") || m.contains("rp1,abi"))
                    .collect();
                bad.is_empty().then_some(()).ok_or(bad.join("; "))
            })
    });
    case("status ABI word", {
        let word = |o: usize| u32::from_le_bytes(f[3][o..o + 4].try_into().unwrap());
        match status::abi_version(word(status::ABI)) {
            Some(v) if v == status::ABI_VERSION && word(status::EPOCH) & 1 == 0 => Ok(()),
            v => Err(format!("ABI version {v:?}")),
        }
    });
    case("published DDR header (Header::open)", {
        let word = |o: usize| u32::from_le_bytes(f[4][o..o + 4].try_into().unwrap());
        let mut aligned = [0u64; 8];
        aligned
            .iter_mut()
            .zip(f[4].as_chunks::<8>().0)
            .for_each(|(w, b)| *w = u64::from_ne_bytes(*b));
        let caps = word(60);
        Session::new(word(56), word(12))
            .map_err(|e| format!("{e:?}"))
            .and_then(|session| {
                // SAFETY: an aligned 64-byte buffer that lives across the call.
                unsafe { Header::open(aligned.as_ptr().cast(), &sha256(&f[1]), session, caps) }
                    .map(|_| ())
                    .map_err(|e| format!("{e:?}"))
            })
    });
    case(
        "LINK_WAKE record (LinkWake::parse)",
        LinkWake::parse(&f[5])
            .map(|_| ())
            .map_err(|e| format!("{e:?}")),
    );
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("{} case(s) failed", failed.len()))
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[1..] {
        ["emit", dir, label] => emit(Path::new(dir), label),
        ["check", dir] => check(Path::new(dir)),
        _ => Err("usage: wire-compat emit DIR LABEL | check DIR".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("wire-compat: {e}");
            ExitCode::FAILURE
        }
    }
}
