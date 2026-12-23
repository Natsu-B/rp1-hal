use crate::{
    Result,
    metadata::{Declaration, Pair, ShmLayout, peripheral_id},
};
use rp1_proto::note::*;

fn word(out: &mut Vec<u8>, n: u32) {
    out.extend(n.to_le_bytes());
}
fn short(out: &mut Vec<u8>, n: u16) {
    out.extend(n.to_le_bytes());
}
fn string(out: &mut Vec<u8>, s: &str) -> Result<()> {
    out.push(u8::try_from(s.len())?);
    out.extend(s.bytes());
    Ok(())
}
fn tlv(out: &mut Vec<u8>, kind: u16, critical: bool, value: &[u8]) {
    short(out, kind);
    short(out, u16::from(critical));
    word(out, value.len() as u32);
    out.extend(value);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}
pub fn descriptor(
    name: &str,
    version: &str,
    d: &Declaration,
    hash: [u8; 32],
    source: [u8; 20],
) -> Result<Vec<u8>> {
    d.validate()?;
    descriptor_with_layout(name, version, d, hash, source, &d.shm_layout()?)
}

pub(crate) fn descriptor_with_layout(
    name: &str,
    version: &str,
    d: &Declaration,
    hash: [u8; 32],
    source: [u8; 20],
    shm: &ShmLayout<'_>,
) -> Result<Vec<u8>> {
    let mut out = vec![0; 32];
    let mut v = Vec::new();
    string(&mut v, name)?;
    string(&mut v, version)?;
    v.extend(source);
    v.extend(hash);
    tlv(&mut out, FIRMWARE, true, &v);
    v.clear();
    for n in [
        0x2000_0401,
        0x1000_4000,
        0x2000_0000,
        0x2000_0000,
        rp1_proto::IMAGE_END,
    ] {
        word(&mut v, n);
    }
    tlv(&mut out, ENTRY, true, &v);
    let mut claims = Vec::new();
    for (core, c) in [(1, &d.proc0), (2, &d.proc1)] {
        for pin in &c.pins() {
            claims.extend([ownership_kind::PIN, core]);
            short(&mut claims, u16::from(*pin));
        }
        // DMA and PIO reserve the whole block. Channel and SM selections are build-time only.
        for p in &c.peripherals() {
            let (kind, id) = peripheral_id(p)?;
            claims.extend([kind, core]);
            short(&mut claims, id);
        }
        if core == 1
            && let Some(pin) = d.startup_doorbell
        {
            claims.extend([ownership_kind::PIN, core]);
            short(&mut claims, u16::from(pin));
        }
        let startup_bank = d.startup_doorbell.is_some() && (core == 1 || c.host_irq);
        if !c.gpio_irq.is_empty() || c.doorbell.is_some() || startup_bank {
            claims.extend([ownership_kind::GPIO_IRQ_BANK, core]);
            short(&mut claims, 0);
        }
    }
    if d.log.is_some() {
        for (kind, id) in [
            (ownership_kind::PIN, 14),
            (ownership_kind::PIN, 15),
            (ownership_kind::BLOCK, 0),
        ] {
            claims.extend([kind, 3]);
            short(&mut claims, id);
        }
    }
    // RP1 holds its clocks (`clock.authority = "rp1"`).
    claims.extend([ownership_kind::CLOCK, 3]);
    short(&mut claims, 0);
    v.clear();
    word(&mut v, claims.len() as u32 / 4);
    v.extend(claims);
    tlv(&mut out, OWNERSHIP, true, &v);
    v.clear();
    // Authority 1 = RP1, at the only clk_sys rate v0.1 accepts.
    v.push(1);
    word(&mut v, 200_000_000);
    tlv(&mut out, CLOCK, true, &v);
    if let Some(l) = &d.log {
        v.clear();
        v.push(1);
        word(&mut v, l.baudrate);
        tlv(&mut out, LOG, false, &v);
    }
    // Reserved for binding the boot files (declaration-and-note.md §4): zero hashes mean
    // unbound. No reader uses the kernel name; every note reader requires the record.
    v = vec![0; 64];
    string(&mut v, "linux_2712.img")?;
    tlv(&mut out, BOOT, true, &v);
    let core = |c: &crate::metadata::Core| LinkCoreV2 {
        route: c.doorbell.map_or(Route::None, |bit| Route::IoBank0 { bit }),
        host_irq_vector: c.host_irq.then_some(rp1_proto::irq::VECTOR as u8),
        heartbeat_ms: c.heartbeat.map(|h| h.period_ms),
    };
    let link = LinkV2 {
        cores: [core(&d.proc0), core(&d.proc1)],
    };
    tlv(&mut out, LINK, false, &link.encode());
    let scmi_core = d.scmi_core() as u8;
    let platform = Platform {
        scmi_core,
        scmi_priority: d.scmi_priority(),
        wait_alarm: if scmi_core == 1 {
            crate::scmi_wait_alarms(d)?.map(Some)
        } else {
            [None; 2]
        },
    };
    tlv(&mut out, PLATFORM, false, &platform.encode());
    tlv(
        &mut out,
        SAFETY,
        false,
        &(d.safety.as_ref())
            .map_or(
                SafetyRecord {
                    outputs: false,
                    lease: None,
                },
                |safety| safety.record(),
            )
            .encode(),
    );
    if d.lab {
        tlv(&mut out, LAB, false, &Lab.encode());
    }
    if let Some(wake) = d.wake_config(shm) {
        tlv(&mut out, LINK_WAKE, true, &wake.encode());
    }
    tlv(&mut out, SHM_AREA, true, &shm.area.encode());
    for region in &shm.regions {
        let r = region.wire()?;
        v = vec![0; r.encoded_len()];
        r.encode(&mut v)
            .ok_or_else(|| format!("SHM `{}`: name or type name longer than 255 bytes", r.name))?;
        tlv(&mut out, SHM_REGION, true, &v);
    }
    for endpoint in shm.endpoints.iter().filter(|e| e.pair == Some(Pair::Rpc)) {
        v.clear();
        string(&mut v, endpoint.name)?;
        tlv(&mut out, RPC, false, &v);
    }
    out[..8].copy_from_slice(MAGIC);
    out[8..10].copy_from_slice(&VERSION.to_le_bytes());
    out[10..12].copy_from_slice(&32u16.to_le_bytes());
    let len = out.len() as u32;
    out[12..16].copy_from_slice(&len.to_le_bytes());
    let crc = crc32(&out[32..]);
    out[20..24].copy_from_slice(&crc.to_le_bytes());
    out[24..28].copy_from_slice(&1u32.to_le_bytes());
    Ok(out)
}
pub fn elf_note(desc: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    word(&mut out, 4);
    word(&mut out, desc.len() as u32);
    word(&mut out, ELF_TYPE);
    out.extend(b"RP1\0");
    out.extend(desc);
    while out.len() % 4 != 0 {
        out.push(0);
    }
    out
}
