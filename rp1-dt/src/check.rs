//! Final-DTB checks shared by `cargo rp1 check --dtb` and the loader (declaration-and-note.md §3.2).
use crate::{Result, fdt::Fdt};
use alloc::{collections::BTreeSet, format, string::String, vec::Vec};

mod resolve;
pub use resolve::{Disable, Gpiomem, OnConflict, Plan, Policy, apply_plan, enforce, resolve};

/// RP1 GPIO numbers that `fdt` withholds from Linux (`gpio-reserved-ranges` of the node
/// labelled `rp1_gpio`). No label or no property means none.
pub fn reserved_gpios(fdt: &Fdt) -> Result<BTreeSet<u32>> {
    let Some(gpio) = fdt.label("rp1_gpio") else {
        return Ok(BTreeSet::new());
    };
    if fdt.prop(gpio, "gpio-reserved-ranges").is_none() {
        return Ok(BTreeSet::new());
    }
    let cells = fdt
        .cells(gpio, "gpio-reserved-ranges")
        .ok_or("malformed gpio-reserved-ranges")?;
    if !cells.len().is_multiple_of(2) {
        return Err("gpio-reserved-ranges must be <start count> pairs".into());
    }
    let mut pins = BTreeSet::new();
    for pair in cells.as_chunks::<2>().0 {
        let end = pair[0]
            .checked_add(pair[1])
            .filter(|end| *end <= 54)
            .ok_or("gpio-reserved-ranges exceeds RP1 GPIO0..53")?;
        pins.extend(pair[0]..end);
    }
    Ok(pins)
}

/// Every conflict between `before` (the DTB the overlay was applied to), the merged `after`
/// and the ELF `note`: pins handed back to Linux plus [`final_conflicts`].
pub fn check(before: &Fdt, after: &Fdt, note: &[u8]) -> Result<Vec<String>> {
    let freed: Vec<u32> = reserved_gpios(before)?
        .difference(&reserved_gpios(after)?)
        .copied()
        .collect();
    let mut bad = Vec::new();
    if !freed.is_empty() {
        bad.push(format!(
            "overlay would hand RP1 GPIOs {freed:?} back to Linux"
        ));
    }
    bad.extend(final_conflicts(after, note)?);
    Ok(bad)
}

/// Board-table label of the Linux node for an OWNERSHIP block id (`rp1_proto::BlockId`).
fn block_label(id: u16) -> Option<String> {
    Some(match id {
        0..=5 => format!("rp1_uart{id}"),
        16..=24 => format!("rp1_spi{}", id - 16),
        32..=38 => format!("rp1_i2c{}", id - 32),
        48..=49 => format!("rp1_pwm{}", id - 48),
        56..=58 => format!("rp1_i2s{}", id - 56),
        64 => "rp1_adc".into(),
        65 => "rp1_dma".into(),
        PIO_BLOCK => rp1_proto::board::PIO_LABEL.into(),
        _ => return None,
    })
}

const PIO_BLOCK: u16 = rp1_proto::BlockId::Pio as u16;

/// The 16 KiB mapping of the overlay's `rp1:link` and `rp1:doorbell` nodes.
const UIO_PAGE: u64 = 0x4000;

/// Final-DTB ownership check (declaration-and-note.md §3.2 step 3, design §9): every conflict
/// between the note's OWNERSHIP/SHM records and what Linux would see in `dtb`.
/// An empty list means no conflict was found; a missing board-table label fails closed.
pub fn final_conflicts(fdt: &Fdt, note: &[u8]) -> Result<Vec<String>> {
    use rp1_proto::note::{self, Note, ShmRegion};
    let parsed = Note::parse(note).map_err(|e| format!("note: {e:?}"))?;
    let mut bad = Vec::new();

    // The Linux-visible note must be this ELF's note (another overlay may have replaced it).
    let firmware = fdt.find("/rp1-firmware");
    match firmware.and_then(|n| fdt.prop(n, "rp1,note")) {
        Some(v) if v == note => {}
        Some(_) => bad.push("/rp1-firmware rp1,note differs from the ELF note".into()),
        None => bad.push("/rp1-firmware rp1,note is missing".into()),
    }

    let abi = firmware.and_then(|n| fdt.prop(n, "rp1,abi"));
    if abi != Some(&u32::from(parsed.version()).to_be_bytes()) {
        bad.push("/rp1-firmware rp1,abi differs from the ELF note".into());
    }

    // The retired PoC base DT's OpenAMP remoteproc drives RP1 over its own mailbox channels;
    // the overlay does not disable it, so a DT that still enables it is refused.
    if let Some(n) = fdt
        .find("/openamp-address-space")
        .filter(|&n| fdt.enabled(n))
    {
        bad.push(format!(
            "{} is enabled: the PoC OpenAMP remoteproc would drive RP1 next to this firmware",
            fdt.path(n)
        ));
    }

    if parsed.get(note::LINK_WAKE).is_some() {
        let uio = uio_nodes(fdt, "irq");
        let uio_ok = |n: usize| {
            fdt.strings(n, "compatible") == ["generic-uio"]
                && fdt
                    .cells(n, "interrupts")
                    .is_some_and(|c| c == [rp1_proto::irq::VECTOR, 1])
                && fdt.prop(n, "interrupts-extended").is_none()
                && fdt.prop(n, "interrupt-parent").is_none()
                && fdt.nodes[n].parent.is_some_and(|p| {
                    fdt.label("rp1") == Some(p)
                        && fdt.prop(p, "interrupt-controller").is_some()
                        && fdt.cells(p, "#interrupt-cells").is_some_and(|c| c == [2])
                })
        };
        let valid = matches!(*uio, [n] if uio_ok(n));
        if !valid {
            bad.push("link wake needs one enabled rp1:irq on RP1 MSI-X vector 29 (edge)".into());
        }
        // Linux gives the vector to one handler: another user would take it from rp1:irq.
        if let Some(rp1) = fdt
            .label("rp1")
            .filter(|&p| fdt.prop(p, "#interrupt-cells").is_some())
        {
            let vector = rp1_proto::irq::VECTOR;
            // rp1:irq candidates are reported above when they are not exactly one valid node.
            for n in resolve::vector_users(fdt, rp1, "rp1", vector, &mut bad)? {
                if !uio.contains(&n) {
                    bad.push(format!(
                        "{} uses RP1 MSI-X vector {vector}, reserved for rp1:irq",
                        fdt.path(n)
                    ));
                }
            }
        }
    }

    let own = parsed
        .get(note::OWNERSHIP)
        .ok_or_else(|| String::from("note has no OWNERSHIP"))?
        .value;
    let conflicts = resolve::node_conflicts(fdt, own)?;
    let mut pins = BTreeSet::new();
    if let Some(record) = parsed.get(note::LINK) {
        let link = note::LinkV2::parse(record).map_err(|e| format!("LINK: {e}"))?;
        for core in link.cores {
            if let note::Route::IoBank0 { bit } = core.route {
                pins.insert(u32::from(bit));
            }
        }
    }
    if let Some(record) = parsed.get(note::LINK_WAKE) {
        let wake = note::LinkWake::parse(record.value).map_err(|e| format!("LINK_WAKE: {e}"))?;
        pins.extend(wake.startup_doorbell.map(u32::from));
    }
    // node_conflicts already reports missing reservations for owned pins.
    let reserved = reserved_gpios(fdt)?;
    for pin in pins.difference(&reserved) {
        if !conflicts.pins.contains(pin) {
            bad.push(format!("doorbell GPIO{pin} is not in gpio-reserved-ranges"));
        }
    }
    bad.extend(conflicts.unresolved);
    bad.extend(conflicts.nodes.into_values().flatten());

    // Shared-memory reservation: exactly the note's area, overlapping nothing else. A
    // reservation of size 0 reserves nothing.
    let area = parsed.shm_area();
    let (start, end) = (area.phys, area.phys + u64::from(area.size));
    let reserved = fdt
        .find("/reserved-memory")
        .ok_or("DTB has no /reserved-memory")?;
    let mut own_node = false;
    for &c in &fdt.nodes[reserved].children {
        if !fdt.enabled(c) {
            continue;
        }
        for (a, s) in fdt.reg(c)? {
            if fdt.nodes[c].name.starts_with("rp1-shm@") {
                if (a, s) == (start, area.size.into()) && fdt.prop(c, "no-map").is_some() {
                    own_node = true;
                } else {
                    bad.push(format!(
                        "{} is {a:#x}+{s:#x} (no-map {}), note wants {start:#x}+{:#x} no-map",
                        fdt.path(c),
                        fdt.prop(c, "no-map").is_some(),
                        area.size
                    ));
                }
            } else if s != 0 && a < end && a.saturating_add(s) > start {
                bad.push(format!(
                    "{} {a:#x}+{s:#x} overlaps the RP1 shared memory {start:#x}..{end:#x}",
                    fdt.path(c)
                ));
            }
        }
    }
    if !own_node {
        bad.push(format!(
            "no enabled no-map rp1-shm reservation at {start:#x}"
        ));
    }
    for (a, s) in &fdt.memreserve {
        if *s != 0 && *a < end && a.saturating_add(*s) > start {
            bad.push(format!(
                "/memreserve/ {a:#x}+{s:#x} overlaps the RP1 shared memory"
            ));
        }
    }
    // The overlay's own UIO nodes. Linux opens a name only when one node carries it, so another
    // enabled node with the name, or none, stops every open; one with another range or driver
    // maps the wrong memory or nothing.
    for (name, want) in [
        (rp1_proto::uio::LINK, (rp1_proto::LINK_PHYS, UIO_PAGE)),
        (
            rp1_proto::uio::DOORBELL,
            (rp1_proto::DOORBELL_PHYS, UIO_PAGE),
        ),
        (
            rp1_proto::uio::HEADER,
            (start, rp1_proto::shm::HEADER_REGION_SIZE as u64),
        ),
    ] {
        let found = uio_nodes(fdt, name);
        if name == rp1_proto::uio::DOORBELL && pins.is_empty() {
            if !found.is_empty() {
                bad.push("unexpected UIO rp1:doorbell without a route or startup pin".into());
            }
            continue;
        }
        if found.len() != 1
            || fdt.strings(found[0], "compatible") != ["generic-uio"]
            || fdt.reg(found[0]).ok() != Some(Vec::from([want]))
        {
            bad.push(format!(
                "UIO rp1:{name} must be one enabled node with reg {:#x}+{:#x}",
                want.0, want.1
            ));
        }
    }
    // Every per-region UIO node must expose exactly its note region.
    for r in parsed
        .records()
        .filter_map(core::result::Result::ok)
        .filter(|r| r.kind == note::SHM_REGION)
    {
        let region = ShmRegion::parse(r.value).map_err(|e| format!("SHM_REGION: {e:?}"))?;
        let name = region.name;
        let want = (
            start + u64::from(region.ddr_offset),
            u64::from(region.ddr_len),
        );
        let found = uio_nodes(fdt, name);
        if found.len() != 1 || fdt.reg(found[0])? != [want] {
            bad.push(format!(
                "UIO rp1:{name} must be one enabled node with reg {:#x}+{:#x}",
                want.0, want.1
            ));
        }
    }
    Ok(bad)
}

/// The enabled nodes whose UIO name reads as `rp1:<name>`: the first string of
/// `linux,uio-name`, trimmed as rp1-linux compares the sysfs name.
fn uio_nodes(fdt: &Fdt, name: &str) -> Vec<usize> {
    let want = format!("rp1:{name}");
    (0..fdt.nodes.len())
        .filter(|&n| {
            fdt.enabled(n)
                && fdt
                    .strings(n, "linux,uio-name")
                    .first()
                    .is_some_and(|s| s.trim() == want)
        })
        .collect()
}
