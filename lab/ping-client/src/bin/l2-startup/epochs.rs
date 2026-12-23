//! Row H5: a new handle and an unused old one at each epoch step that RP1 holds.
use super::{Result, outcome, page::Page};
use ping_protocol::l2_startup::{COMMAND, REPLY, STEPS};
use rp1_linux::{Firmware, ShmState, fixture::LinkWords};
use rp1_proto::{
    lab, link,
    status::{BLOCKS, EPOCH, STATE},
    wake::{mailbox, owner},
};
use std::time::{Duration, Instant};

const STEP_TIMEOUT: Duration = Duration::from_secs(2);
const READY_TIMEOUT: Duration = Duration::from_secs(10);

/// The words that neither the step nor a refused client may change.
const QUIET: [usize; 11] = [
    link::SHM_REQUEST,
    link::SHM_GENERATION,
    owner::offset(owner::STARTUP),
    owner::offset(owner::LISTENER),
    mailbox::OFFERED_CAPS,
    mailbox::ACCEPTED_CAPS,
    mailbox::WAIT,
    mailbox::SEQ,
    mailbox::ACK,
    BLOCKS[0] + STATE,
    BLOCKS[1] + STATE,
];

pub fn run() -> Result<()> {
    let page = Page::open()?;
    page.check_first()?;
    let old = [Firmware::open()?, Firmware::open()?, Firmware::open()?];
    let shm = old[0].status()?.shm;
    if shm != ShmState::Ready {
        return Err(format!("start the link first: shm={shm:?}").into());
    }
    // A separate read-only mapping.
    let link = LinkWords::open()?;
    let held = || -> Result<[u32; 3]> {
        Ok([
            link.read(EPOCH)?,
            link.read(mailbox::BOOT_EPOCH)?,
            link.read(link::SHM_STATUS)?,
        ])
    };
    let quiet = || -> rp1_linux::Result<Vec<u32>> {
        QUIET.iter().map(|&offset| link.read(offset)).collect()
    };
    let first = quiet()?;
    for (index, (&(epoch, boot), old)) in STEPS.iter().zip(&old).enumerate() {
        let step = index as u32 + 1;
        page.write(lab::slot(COMMAND), step)?;
        let end = Instant::now() + STEP_TIMEOUT;
        while link.read(lab::slot(REPLY))? != step {
            if Instant::now() >= end {
                return Err(format!("RP1 did not acknowledge step {step}").into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let before = held()?;
        if before != [epoch, boot, link::SHM_READY] {
            return Err(format!("step {step} holds {before:?}").into());
        }
        let fresh = Firmware::open().and_then(|fw| fw.wait_ready(READY_TIMEOUT));
        let old = old.wait_ready(READY_TIMEOUT);
        let after = held()?;
        let changed = quiet()?.iter().zip(&first).filter(|(a, b)| a != b).count();
        println!(
            "H5 epoch={epoch} boot={boot} status={} fresh={} old={}",
            before[2],
            outcome(&fresh),
            outcome(&old)
        );
        println!(
            "H5_HELD epoch={} boot={} status={} changed={changed}",
            after[0], after[1], after[2]
        );
    }
    Ok(())
}
