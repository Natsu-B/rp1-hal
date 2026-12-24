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
    assert!(a.dts.contains("rp1,abi = <516>;"));
    let region = ShmRegion::parse(parsed.get(note::SHM_REGION).unwrap().value).unwrap();
    assert_eq!(region.sram_offset, 0x200);
    assert!(region.notify_irq);
    assert_eq!(region.sram_len, 128);
    assert_eq!(region.ddr_offset, 65536);
    let wake = parsed.get(note::LINK_WAKE).unwrap();
    assert_eq!(wake.flags, 1);
    assert_eq!(
        wake.value,
        [4, 2, 0xc0, 0, 64, 0, 1, 26, 7, 0, 0, 0, 15, 0, 0, 0]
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
    envelope[8..12].copy_from_slice(&0x5250_3103u32.to_le_bytes());
    assert_eq!(
        note::descriptor(&envelope).err(),
        Some(Error::OtherType { found: 0x5250_3103 })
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

/// Writes a lease watched by core `monitor` into the SAFETY record and removes the first record of each kind in `without`.
fn with_lease(bytes: &[u8], monitor: u8, without: &[u16]) -> Vec<u8> {
    let mut bytes = bytes.to_vec();
    let value = |bytes: &[u8], kind| {
        let value = Note::parse(bytes).unwrap().get(kind).unwrap().value;
        let start = value.as_ptr() as usize - bytes.as_ptr() as usize;
        start..start + value.len()
    };
    let lease = note::SafetyRecord {
        outputs: true,
        lease: Some(note::LeaseRecord {
            monitor,
            lease_ms: 100,
            period_us: 5_000,
        }),
    };
    let mut cuts: Vec<_> = without.iter().map(|&kind| value(&bytes, kind)).collect();
    let safety = value(&bytes, note::SAFETY);
    bytes[safety].copy_from_slice(&lease.encode());
    cuts.sort_by_key(|cut| std::cmp::Reverse(cut.start));
    for cut in cuts {
        bytes.drain(cut.start - 8..cut.end.next_multiple_of(4));
    }
    reseal(&mut bytes);
    bytes
}

#[test]
fn a_lease_needs_a_session() {
    let bytes = artifacts(STARTUP).note;
    assert!(Note::parse(&with_lease(&bytes, 0, &[])).is_ok());
    for (without, kind) in [
        (&[note::SHM_REGION][..], note::SHM_REGION),
        (&[note::LINK_WAKE], note::LINK_WAKE),
        (&[note::LINK_WAKE, note::SHM_REGION], note::LINK_WAKE),
    ] {
        assert_eq!(
            Note::parse(&with_lease(&bytes, 0, without)).err(),
            Some(Error::Missing { kind }),
            "without {without:x?}"
        );
    }
}

/// An access of the monitor core to a region may hang when the link goes down, so a note with
/// such a region is refused by every reader, not only by rp1-build's rule E7.
#[test]
fn the_monitor_of_a_lease_has_no_region() {
    let bytes = artifacts(STARTUP).note;
    let note = Note::parse(&bytes).unwrap();
    let region = ShmRegion::parse(note.get(note::SHM_REGION).unwrap().value).unwrap();
    assert_eq!(region.core, 2, "STARTUP's region is proc1's");
    assert_eq!(
        Note::parse(&with_lease(&bytes, 1, &[])).err(),
        Some(Error::Conflict {
            kind: note::SHM_REGION,
            with: note::SAFETY
        })
    );
}

#[test]
fn malformed_wake_record_and_stale_layout_are_rejected() {
    let a = artifacts(STARTUP);
    let note = Note::parse(&a.note).unwrap();
    let offset = |kind| note.get(kind).unwrap().value.as_ptr() as usize - a.note.as_ptr() as usize;
    let wake = offset(note::LINK_WAKE);
    let region = offset(note::SHM_REGION);
    let route = offset(note::LINK) + 22;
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
        (wake - 6, 0, record),                             // non-critical
        (wake + 1, 1, Error::WakeAbi { found: 0x104 }),    // unknown wake ABI
        (wake + 2, 0x80, record),                          // mailbox overlaps status
        (wake + 4, 32, record),                            // mailbox truncated
        (wake + 6, 0, Error::Record { kind: note::LINK }), // wrong vector owner
        (wake + 7, 27, conflict(note::LINK)),              // collides with the data force
        (wake + 7, 25, conflict(note::OWNERSHIP)),         // no claim for the new pin
        (wake + 8, 0x17, record),                          // required capability absent
        (wake + 8, 0x80, record),                          // unknown required capability
        (wake + 12, 0, record),                            // promised capabilities absent
        (route, 58, Error::Record { kind: note::LINK }),   // wrong MSI-X vector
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
        Some(Error::Record {
            kind: note::SHM_REGION,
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
        0x280
    );
    reseal(&mut changed);
    assert_eq!(
        Note::parse(&changed).err(),
        Some(Error::Record {
            kind: note::SHM_AREA,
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
    for core in 0..2 {
        let mut status_only = a.note.clone();
        let mut config = note::LinkV2::default();
        config.cores[core].heartbeat_ms = Some(100);
        config.cores[core].route = note::Route::IoBank0 { bit: 27 };
        status_only[link..link + note::LinkV2::LEN].copy_from_slice(&config.encode());
        reseal(&mut status_only);
        let parsed = Note::parse(&status_only).unwrap();
        assert_eq!(
            note::LinkV2::parse(parsed.get(note::LINK).unwrap()).unwrap(),
            config
        );
        status_only[link + 6 + core * 16] = rp1_proto::irq::VECTOR as u8;
        reseal(&mut status_only);
        assert_eq!(
            Note::parse(&status_only).err(),
            Some(Error::Missing {
                kind: note::LINK_WAKE
            })
        );
    }

    let mut truncated = a.note;
    truncated[end..end + 2].copy_from_slice(&((rp1_proto::status::END - 4) as u16).to_le_bytes());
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
            toml::from_str(&format!("schema=4\nstartup_doorbell=26\n{cores}")).unwrap();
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
    let without_startup = format!("schema=4\n{DECLARATION}");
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

fn append_record(note: &mut Vec<u8>, kind: u16, flags: u16, value: &[u8]) {
    note.extend(kind.to_le_bytes());
    note.extend(flags.to_le_bytes());
    note.extend((value.len() as u32).to_le_bytes());
    note.extend(value);
    note.resize(note.len().next_multiple_of(4), 0);
    reseal(note);
}

#[test]
fn only_layout_two_is_accepted() {
    let mut bytes = artifacts(STARTUP).note;
    for found in [3u16, 0x104, 4] {
        bytes[8..10].copy_from_slice(&found.to_le_bytes());
        assert_eq!(
            Note::parse(&bytes).err(),
            Some(Error::OtherVersion { found })
        );
    }
}

#[test]
fn record_errors_precede_duplicates_missing_and_conflicts() {
    use note::{LAB, LINK, PLATFORM, SAFETY, SHM_REGION};
    let mut bytes = artifacts(STARTUP).note;
    append_record(&mut bytes, LAB, 0, &note::Lab.encode());
    let n = Note::parse(&bytes).unwrap();
    let at = |kind| n.get(kind).unwrap().value.as_ptr() as usize - bytes.as_ptr() as usize;
    let check = |mut data: Vec<u8>, error| {
        reseal(&mut data);
        assert_eq!(Note::parse(&data).err(), Some(error));
    };
    for kind in [LINK, PLATFORM, SAFETY, LAB] {
        let v = n.get(kind).unwrap().value;
        let mut copy = bytes.clone();
        append_record(&mut copy, kind, 0, v);
        check(copy, Error::Duplicate { kind });
        for (flags, value) in [(0, &v[1..]), (1, v), (2, v)] {
            let mut copy = bytes.clone();
            append_record(&mut copy, kind, flags, value);
            check(copy, Error::Record { kind });
        }
    }
    for (kind, edits) in [
        (
            PLATFORM,
            &[
                (0, 1),
                (1, 2),
                (2, 5),
                (3, 1),
                (4, 1),
                (5, 1),
                (6, 0),
                (7, 0),
                (8, 1),
            ][..],
        ),
        (SAFETY, &[(0, 2), (1, 0), (2, 1), (4, 1), (8, 1)]),
        (LAB, &[(0, 0), (2, 0)]),
        (
            LINK,
            &[
                (0, 1),
                (2, 0),
                (8, 1),
                (22, 28),
                (24, 1),
                (25, 28),
                (28, 1),
                (32, 8),
            ],
        ),
    ] {
        for &(off, value) in edits {
            let mut data = bytes.clone();
            data[at(kind) + off] = value;
            check(data, Error::Record { kind });
        }
    }
    for kind in 0x25..=0x27 {
        for flags in [0, 2] {
            let mut data = bytes.clone();
            append_record(&mut data, kind, flags, &[]);
            check(data, Error::Record { kind });
        }
    }
    // A vector on the wrong core is a LINK record error, even with a valid vector number.
    let mut wrong_owner = bytes.clone();
    wrong_owner.swap(at(LINK) + 6, at(LINK) + 22);
    check(wrong_owner.clone(), Error::Record { kind: LINK });
    for kind in [PLATFORM, SAFETY] {
        let mut data = wrong_owner.clone();
        data[at(kind) - 8] = 0x39;
        check(data, Error::Missing { kind });
    }
    // A bad PIO owner precedes the startup pin that OWNERSHIP does not claim.
    let mut pio = bytes.clone();
    pio[at(note::LINK_WAKE) + 7] = 25;
    let claim = at(note::OWNERSHIP) + 4;
    pio[claim..claim + 4].copy_from_slice(&[
        note::ownership_kind::BLOCK,
        3,
        rp1_proto::BlockId::Pio as u8,
        0,
    ]);
    check(
        pio.clone(),
        Error::Record {
            kind: note::OWNERSHIP,
        },
    );
    // LINK_WAKE without LINK precedes both.
    pio[at(LINK) - 8] = 0x39;
    check(pio, Error::Missing { kind: LINK });
    // A repeated valid record precedes the missing mandatory record.
    let mut duplicate = bytes.clone();
    duplicate[at(SAFETY) - 8] = 0x39;
    append_record(&mut duplicate, LAB, 0, &note::Lab.encode());
    check(duplicate, Error::Duplicate { kind: LAB });
    // An unknown critical record precedes a later repeated one.
    let mut critical = bytes.clone();
    append_record(&mut critical, 0x39, 1, &[]);
    append_record(&mut critical, LAB, 0, &note::Lab.encode());
    check(critical, Error::UnknownCritical { kind: 0x39 });

    let mut unknown = bytes.clone();
    unknown[at(LINK) + 23] = 2;
    reseal(&mut unknown);
    let parsed = Note::parse(&unknown).unwrap();
    assert_eq!(
        note::LinkV2::parse(parsed.get(LINK).unwrap())
            .unwrap()
            .cores[1]
            .route,
        note::Route::Unknown(2)
    );
    for start in [0x100u16, 0x201, 0x17c0, 0x3ec0, 0x3e80] {
        let mut data = bytes.clone();
        let i = at(SHM_REGION) + 16;
        data[i..i + 2].copy_from_slice(&start.to_le_bytes());
        check(
            data,
            if start == 0x3e80 {
                Error::Conflict {
                    kind: SHM_REGION,
                    with: LAB,
                }
            } else {
                Error::Record { kind: SHM_REGION }
            },
        );
    }
    let mut gap = bytes.clone();
    gap[at(SHM_REGION) + 10] = 2;
    check(
        gap,
        Error::Conflict {
            kind: SHM_REGION,
            with: note::SHM_AREA,
        },
    );
    // SHM_AREA names the exact end of the last region.
    let mut longer = bytes.clone();
    let i = at(note::SHM_AREA) + 12;
    longer[i..i + 2].copy_from_slice(&0x2c0u16.to_le_bytes());
    check(
        longer,
        Error::Conflict {
            kind: SHM_REGION,
            with: note::SHM_AREA,
        },
    );
    let mut many = bytes.clone();
    for _ in 0..32 {
        append_record(&mut many, SHM_REGION, 1, n.get(SHM_REGION).unwrap().value);
    }
    check(many, Error::Duplicate { kind: SHM_REGION });
}

#[test]
fn empty_sram_parts_have_no_offset_or_padding() {
    let block = r#"
[[shm]]
name="blk"
kind="block"
core="proc1"
type="u32"
writer="both"
"#;
    for (prefix, end) in [
        ("[proc1]\nhost_irq=true\ndoorbell=27".to_string(), 0x200),
        (
            DECLARATION
                .replace("rp1-to-linux", "linux-to-rp1")
                .replace("depth = 4", "depth = 2"),
            0x2a0,
        ),
    ] {
        let mut bytes = artifacts_with(STARTUP, &format!("{prefix}\n{block}")).note;
        let n = Note::parse(&bytes).unwrap();
        assert_eq!(n.shm_area().sram_end, end);
        let value = n
            .records()
            .flatten()
            .find(|r| {
                r.kind == note::SHM_REGION && ShmRegion::parse(r.value).unwrap().name == "blk"
            })
            .unwrap()
            .value;
        assert_eq!(&value[16..20], &[0; 4]);
        let at = value.as_ptr() as usize - bytes.as_ptr() as usize;
        bytes[at + 17] = 2;
        reseal(&mut bytes);
        assert_eq!(
            Note::parse(&bytes).err(),
            Some(Error::Record {
                kind: note::SHM_REGION
            })
        );
    }
}
