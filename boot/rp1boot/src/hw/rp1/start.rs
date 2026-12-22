//! Final bootrom operations shared with the host sequence test.
use rp1_proto::{
    lab, link,
    note::{Lab, ShmArea},
};

const BOOT_MAGIC: u32 = 0xb007_c0de;
const SCRATCH_MAGIC: u32 = 0x4015_400c;
const SCRATCH_ENTRY: u32 = 0x4015_4010;
const SCRATCH_STACK: u32 = 0x4015_4018;
const BOOT_CTRL_A: u32 = 0x4001_0008;
const BOOT_COMMAND: u32 = 0x4015_4000;

pub(super) fn handoff_and_start<E>(
    area: &ShmArea,
    lab: Option<Lab>,
    entry: u32,
    stack: u32,
    mut read32: impl FnMut(u32) -> Result<u32, E>,
    mut write32: impl FnMut(u32, u32) -> Result<(), E>,
    log: impl FnOnce(&[u32; lab::LEN / 4]),
) -> Result<(), E> {
    // Handoff words (rp1_proto::link): clear the first 64 bytes, then PA/size, magic last.
    let base = area.handoff;
    for off in (0..64).step_by(4) {
        write32(base + off, 0)?;
    }
    write32(base + link::HANDOFF_PHYS_LOW as u32, area.phys as u32)?;
    write32(
        base + link::HANDOFF_PHYS_HIGH as u32,
        (area.phys >> 32) as u32,
    )?;
    write32(base + link::HANDOFF_SIZE as u32, area.size)?;
    write32(base + link::HANDOFF_MAGIC as u32, link::MAGIC)?;
    if lab.is_some() {
        let first = base + lab::START as u32;
        let mut words = [0; lab::LEN / 4];
        for (i, word) in words.iter_mut().enumerate() {
            *word = read32(first + 4 * i as u32)?;
        }
        log(&words);
        for i in 0..words.len() {
            write32(first + 4 * i as u32, 0)?;
        }
    }
    let entry = entry | 1;
    write32(SCRATCH_MAGIC, BOOT_MAGIC)?;
    write32(SCRATCH_ENTRY, entry ^ BOOT_MAGIC)?;
    write32(SCRATCH_STACK, stack)?;
    write32(BOOT_CTRL_A, 0x100)?;
    write32(BOOT_COMMAND, 0x8000_0000)?;
    Ok(())
}
