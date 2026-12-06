use rp1_build::{
    generate,
    metadata::{Declaration, TypeInfo},
    wire,
};
use rp1_proto::{
    note::{self, Error, Note, ShmArea, ShmRegion},
    wake::{CREDIT_WAKE, IRQ_STARTUP_CAPS, LATCHED_WAKE, STARTUP_WAKE, mailbox},
};

const STARTUP: &str = "startup_doorbell=26\n[proc0]\nwait_timer='ALARM1'";

const DECLARATION: &str = r#"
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

fn artifacts(profile: &str) -> rp1_build::Artifacts {
    artifacts_with(profile, DECLARATION)
}

fn artifacts_with(profile: &str, declaration: &str) -> rp1_build::Artifacts {
    let mut d: Declaration = toml::from_str(&format!("{profile}\n{declaration}")).unwrap();
    d.types.insert("u32".into(), TypeInfo::of::<u32>());
    generate("wake", "0.1.0", &d, d.declaration_hash().unwrap(), [0; 20]).unwrap()
}

#[test]
fn note_layout_reserves_the_wake_mailbox() {
    let a = artifacts(STARTUP);
    let envelope = wire::elf_note(&a.note);
    assert_eq!(note::u32_at(&envelope, 8).unwrap(), note::ELF_TYPE);
    let parsed = Note::parse(note::descriptor(&envelope).unwrap()).unwrap();
    assert_eq!(parsed.version(), note::VERSION);
    assert!(a.dts.contains("rp1,abi = <3>;"));
    let region = ShmRegion::parse(parsed.get(note::SHM_REGION).unwrap().value).unwrap();
    assert_eq!(region.sram_offset, 0x100);
    assert!(
        a.layout
            .contains("__rp1_status_clear_end = ORIGIN(LINK) + 0x100;")
    );
    assert!(region.notify_irq);
    assert_eq!(region.sram_len, 128);
    assert_eq!(region.ddr_offset, 65536);
    let wake = parsed.get(note::LINK_WAKE).unwrap();
    assert_eq!(wake.flags, 1);
    assert_eq!(
        wake.value,
        [1, 0, 0xc0, 0, 64, 0, 1, 26, 7, 0, 0, 0, 15, 0, 0, 0]
    );
    let config = note::LinkWake::parse(wake.value).unwrap();
    assert_eq!(
        config.required_caps,
        LATCHED_WAKE | STARTUP_WAKE | CREDIT_WAKE
    );
    assert_eq!(config.offered_caps, IRQ_STARTUP_CAPS | CREDIT_WAKE);
}

#[test]
fn an_old_envelope_type_is_unsupported() {
    let mut envelope = wire::elf_note(&artifacts(STARTUP).note);
    envelope[8..12].copy_from_slice(&0x5250_3102u32.to_le_bytes());
    assert_eq!(
        note::descriptor(&envelope).err(),
        Some(Error::OtherType { found: 0x5250_3102 })
    );
}

#[test]
fn an_old_descriptor_version_is_unsupported() {
    let a = artifacts(STARTUP);
    let mut envelope = wire::elf_note(&a.note);
    envelope[24..26].copy_from_slice(&2u16.to_le_bytes());
    assert_eq!(
        note::descriptor(&envelope).err(),
        Some(Error::OtherVersion { found: 2 })
    );
    let mut descriptor = a.note;
    descriptor[8..10].copy_from_slice(&2u16.to_le_bytes());
    assert_eq!(
        Note::parse(&descriptor).err(),
        Some(Error::OtherVersion { found: 2 })
    );
}

#[test]
fn a_missing_shm_area_is_named() {
    let a = artifacts(STARTUP);
    let note = Note::parse(&a.note).unwrap();
    let value = note.get(note::SHM_AREA).unwrap().value;
    let start = value.as_ptr() as usize - a.note.as_ptr() as usize - 8;
    let end = start + 8 + value.len().next_multiple_of(4);
    let mut without = a.note.clone();
    without.drain(start..end);
    reseal(&mut without);
    assert_eq!(
        Note::parse(&without).err(),
        Some(Error::Missing {
            kind: note::SHM_AREA
        })
    );
}

#[test]
fn explicit_poll_keeps_startup_without_credit() {
    let a = artifacts_with(STARTUP, &format!("{DECLARATION}notify = 'poll'\n"));
    let parsed = Note::parse(&a.note).unwrap();
    assert_eq!(parsed.version(), note::VERSION);
    let region = ShmRegion::parse(parsed.get(note::SHM_REGION).unwrap().value).unwrap();
    assert!(!region.notify_irq);
    let config = note::LinkWake::parse(parsed.get(note::LINK_WAKE).unwrap().value).unwrap();
    assert_eq!(config.required_caps, LATCHED_WAKE | STARTUP_WAKE);
}

fn reseal(bytes: &mut [u8]) {
    let len = (bytes.len() as u32).to_le_bytes();
    let crc = note::crc32(&bytes[32..]).to_le_bytes();
    bytes[12..16].copy_from_slice(&len);
    bytes[20..24].copy_from_slice(&crc);
}

#[test]
fn malformed_wake_record_and_stale_layout_are_rejected() {
    let a = artifacts(STARTUP);
    let note = Note::parse(&a.note).unwrap();
    let offset = |kind| note.get(kind).unwrap().value.as_ptr() as usize - a.note.as_ptr() as usize;
    let wake = offset(note::LINK_WAKE);
    let region = offset(note::SHM_REGION);
    let route = offset(note::LINK) + 9;
    let record = Error::Record {
        kind: note::LINK_WAKE,
    };
    let conflict = |with| Error::Conflict {
        kind: note::LINK_WAKE,
        with,
    };
    for (at, byte, error) in [
        // Unknown critical TLV (and missing LINK_WAKE).
        (wake - 8, 0x29, Error::UnknownCritical { kind: 0x29 }),
        (wake - 6, 0, record),                     // non-critical
        (wake, 2, Error::WakeAbi { found: 2 }),    // unknown wake ABI
        (wake + 2, 0x80, record),                  // mailbox overlaps status
        (wake + 4, 32, record),                    // mailbox truncated
        (wake + 6, 0, conflict(note::LINK)),       // wrong vector owner
        (wake + 7, 27, conflict(note::LINK)),      // collides with the data force
        (wake + 7, 25, conflict(note::OWNERSHIP)), // no claim for the new pin
        (wake + 8, 0x17, record),                  // required capability absent
        (wake + 8, 0x80, record),                  // unknown required capability
        (wake + 12, 0, record),                    // promised capabilities absent
        (route, 58, conflict(note::LINK)),         // wrong MSI-X vector
    ] {
        let mut changed = a.note.clone();
        changed[at] = byte;
        assert_eq!(
            Note::parse(&changed).err(),
            Some(Error::Header),
            "CRC at {at}"
        );
        reseal(&mut changed);
        assert_eq!(Note::parse(&changed).err(), Some(error), "TLV at {at}");
    }

    let mut overlaps_mailbox = a.note.clone();
    overlaps_mailbox[region + 16..region + 18]
        .copy_from_slice(&(mailbox::START as u16).to_le_bytes());
    reseal(&mut overlaps_mailbox);
    assert_eq!(
        Note::parse(&overlaps_mailbox).err(),
        Some(Error::Conflict {
            kind: note::SHM_REGION,
            with: note::LINK_WAKE
        })
    );

    // An unknown non-critical kind in place of LINK_WAKE leaves the region without it.
    let mut no_wake = a.note.clone();
    no_wake[wake - 8] = 0x29;
    no_wake[wake - 6] = 0;
    reseal(&mut no_wake);
    assert_eq!(
        Note::parse(&no_wake).err(),
        Some(Error::Missing {
            kind: note::LINK_WAKE
        })
    );

    // A second copy of the one region repeats its name; renamed, it still overlaps.
    let len = note.get(note::SHM_REGION).unwrap().value.len();
    let copy = &a.note[region - 8..region + len.next_multiple_of(4)];
    let mut same_name = a.note.clone();
    same_name.extend_from_slice(copy);
    reseal(&mut same_name);
    assert_eq!(
        Note::parse(&same_name).err(),
        Some(Error::SameName {
            first: 0,
            second: 1
        })
    );
    let mut overlap = same_name.clone();
    let renamed = a.note.len() + 8 + 45;
    overlap[renamed] = overlap[renamed].wrapping_add(1);
    reseal(&mut overlap);
    assert_eq!(
        Note::parse(&overlap).err(),
        Some(Error::Overlap {
            first: 0,
            second: 1
        })
    );

    let mut duplicate = a.note.clone();
    duplicate.extend_from_slice(&a.note[wake - 8..wake + note::LinkWake::LEN]);
    reseal(&mut duplicate);
    assert_eq!(
        Note::parse(&duplicate).err(),
        Some(Error::Duplicate {
            kind: note::LINK_WAKE
        })
    );

    let mut changed = a.note.clone();
    changed[offset(note::SHM_AREA) + 12..offset(note::SHM_AREA) + 14]
        .copy_from_slice(&0xc0u16.to_le_bytes());
    assert_eq!(
        ShmArea::parse(note.get(note::SHM_AREA).unwrap().value)
            .unwrap()
            .sram_end,
        0x180
    );
    reseal(&mut changed);
    assert_eq!(
        Note::parse(&changed).err(),
        Some(Error::Conflict {
            kind: note::SHM_AREA,
            with: note::LINK_WAKE
        })
    );
}

#[test]
fn no_link_builds_and_reserves_status_without_wake() {
    let a = generate(
        "no-link",
        "0.1.0",
        &toml::from_str::<Declaration>("[proc0]\ngpio=[22]").unwrap(),
        [0; 32],
        [0; 20],
    )
    .unwrap();
    let note = Note::parse(&a.note).unwrap();
    assert_eq!(note.version(), note::VERSION);
    assert!(note.get(note::LINK_WAKE).is_none());
    assert!(note.get(note::SHM_REGION).is_none());
    let area = note.get(note::SHM_AREA).unwrap().value;
    let end = area.as_ptr() as usize - a.note.as_ptr() as usize + 12;

    // A status-only LINK may carry heartbeat and doorbell metadata, but no host vector.
    let link = note.get(note::LINK).unwrap().value;
    let link = link.as_ptr() as usize - a.note.as_ptr() as usize;
    for core in [4, 8] {
        let mut status_only = a.note.clone();
        status_only[link + core] = 27; // doorbell
        status_only[link + core + 2..link + core + 4].copy_from_slice(&100u16.to_le_bytes());
        reseal(&mut status_only);
        let parsed = Note::parse(&status_only).unwrap();
        let cores = note::Link::parse(parsed.get(note::LINK).unwrap().value)
            .unwrap()
            .cores;
        assert_eq!(cores[core / 4 - 1].doorbell, Some(27));
        assert_eq!(cores[core / 4 - 1].heartbeat_ms, Some(100));
        status_only[link + core + 1] = rp1_proto::irq::VECTOR as u8;
        reseal(&mut status_only);
        assert_eq!(
            Note::parse(&status_only).err(),
            Some(Error::Conflict {
                kind: note::LINK,
                with: note::LINK_WAKE
            })
        );
    }

    let mut truncated = a.note;
    truncated[end..end + 2].copy_from_slice(&((rp1_proto::status::END - 4) as u16).to_le_bytes());
    // SHM_AREA alone is valid. The no-link descriptor requires space for status overall.
    ShmArea::parse(&truncated[end - 12..end - 12 + note::SHM_AREA_LEN]).unwrap();
    reseal(&mut truncated);
    assert_eq!(
        Note::parse(&truncated).err(),
        Some(Error::Record {
            kind: note::SHM_AREA
        })
    );
}

#[test]
fn default_route_respects_the_existing_ownership_checks() {
    for (cores, valid) in [
        ("[proc0]\nwait_timer='ALARM1'\n[proc1]\ndoorbell=27", false),
        (
            "[proc0]\nwait_timer='ALARM1'\nhost_irq=true\n[proc1]\nhost_irq=true",
            false,
        ),
        (
            "[proc0]\nwait_timer='ALARM1'\ntimer=['ALARM3']\n[proc1]\nhost_irq=true",
            false,
        ),
        (
            "[proc0]\nwait_timer='ALARM1'\ngpio=[27]\n[proc1]\nhost_irq=true\ndoorbell=27",
            false,
        ),
        (
            "[proc0]\nwait_timer='ALARM1'\n[proc1]\nhost_irq=true\ndoorbell=26",
            false,
        ),
        (
            "[proc0]\nwait_timer='ALARM1'\n[proc1]\nhost_irq=true\ndoorbell=27",
            true,
        ),
        (
            "[proc0]\nwait_timer='ALARM1'\n[proc1]\nhost_irq=true\ndoorbell=27\ncustom_doorbell_handler=true",
            true,
        ),
    ] {
        let d: Declaration =
            toml::from_str(&format!("schema=3\nstartup_doorbell=26\n{cores}")).unwrap();
        assert_eq!(d.validate().is_ok(), valid, "{cores}");
    }
}

#[test]
fn startup_and_data_doorbells_reserve_their_pins() {
    let mut declaration: Declaration =
        toml::from_str(&format!("{STARTUP}\n{DECLARATION}")).unwrap();
    declaration.validate().unwrap();
    for (pin, owner) in [(26, "proc0.startup_doorbell"), (27, "proc1.doorbell")] {
        declaration.proc0.gpio = vec![pin];
        let error = declaration.validate().unwrap_err().to_string();
        assert!(error.starts_with(&format!("E1: GPIO {pin} is claimed by both ")));
        assert!(error.contains(owner), "{error}");
        assert!(error.contains("proc0.gpio"), "{error}");
    }
}

#[test]
fn only_the_validated_startup_profile_is_available_in_manifests() {
    let fixture = format!("delivery_fixture=true\n{DECLARATION}");
    assert!(toml::from_str::<Declaration>(&fixture).is_err());
    let without_startup = format!("schema=3\n{DECLARATION}");
    let declaration: Declaration = toml::from_str(&without_startup).unwrap();
    assert!(declaration.validate().is_err());
}

#[test]
fn overwrite_irq_ring_needs_no_credit_route() {
    let mut d: Declaration =
        toml::from_str(&format!("{STARTUP}\n{DECLARATION}overflow='overwrite'\n")).unwrap();
    // Only a reader, never a writer waiting for space, needs to be woken.
    d.proc1.doorbell = None;
    d.types.insert("u32".into(), TypeInfo::of::<u32>());
    let a = generate("wake", "0.1.0", &d, d.declaration_hash().unwrap(), [0; 20]).unwrap();
    let note = Note::parse(&a.note).unwrap();
    let wake = note::LinkWake::parse(note.get(note::LINK_WAKE).unwrap().value).unwrap();
    assert_eq!(wake.offered_caps & CREDIT_WAKE, 0);
}

#[test]
fn reserved_rpc_pairs_need_no_credit_capability() {
    let rpc = DECLARATION
        .replace("kind = \"ring\"", "kind = \"rpc\"")
        .replace("direction = \"rp1-to-linux\"", "reply = \"u32\"");
    let mut d: Declaration = toml::from_str(&format!("{STARTUP}\n{rpc}")).unwrap();
    d.types.insert("u32".into(), TypeInfo::of::<u32>());
    let a = generate("wake", "0.1.0", &d, d.declaration_hash().unwrap(), [0; 20]).unwrap();
    let note = Note::parse(&a.note).unwrap();
    let wake = note::LinkWake::parse(note.get(note::LINK_WAKE).unwrap().value).unwrap();
    assert_eq!(wake.offered_caps, IRQ_STARTUP_CAPS);
}
