//! Row H5: a new handle and an unused old one at each epoch step that RP1 holds.
use super::{
    Missed, Result, outcome,
    page::{Doorbell, Page},
};
use ping_protocol::l2_startup::{COMMAND, H5, IMAGE, REPLY, STEPS};
use rp1_linux::{Firmware, ShmState, fixture::LinkWords};
use rp1_proto::{
    lab, link,
    status::{ABI, BLOCKS, EPOCH, STATE},
    wake::{mailbox, owner},
};
use std::time::{Duration, Instant};

const STEP_TIMEOUT: Duration = Duration::from_secs(2);
const READY_TIMEOUT: Duration = Duration::from_secs(10);

/// The words that neither a step nor a refused client may change.
const QUIET: [usize; 12] = [
    ABI,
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
    let (page, config) = Page::open()?;
    page.check_first()?;
    let image = page.lab(IMAGE);
    if image != H5 {
        return Err(format!("not the h5 image after a normal start: {image:#x}").into());
    }
    let doorbell = Doorbell::open(config.startup_doorbell.ok_or("no startup doorbell")?)?;
    if doorbell.latched()? {
        // The start's own kick can land after proc0 has already admitted the request.
        return Err(Missed("the doorbell of the normal start is still latched".into()).into());
    }
    // A separate read-only mapping.
    let link = LinkWords::open()?;
    let quiet = || -> rp1_linux::Result<Vec<u32>> {
        QUIET.iter().map(|&offset| link.read(offset)).collect()
    };
    let held = || -> Result<[u32; 3]> {
        Ok([
            link.read(EPOCH)?,
            link.read(mailbox::BOOT_EPOCH)?,
            link.read(link::SHM_STATUS)?,
        ])
    };
    let first = quiet()?;
    let changed =
        || -> Result<usize> { Ok(quiet()?.iter().zip(&first).filter(|(a, b)| a != b).count()) };

    let old = [Firmware::open()?, Firmware::open()?, Firmware::open()?];
    let shm = old[0].status()?.shm;
    if shm != ShmState::Ready {
        return Err(format!("start the link first: shm={shm:?}").into());
    }
    println!(
        "H5_START generation={} changed={}",
        link.read(link::SHM_GENERATION)?,
        changed()?
    );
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
        let changed_step = changed()?;
        let fresh = Firmware::open().and_then(|fw| fw.wait_ready(READY_TIMEOUT));
        // Separately, so that the old handle cannot restore what the new one changed.
        let changed_fresh = changed()?;
        let old = old.wait_ready(READY_TIMEOUT);
        let changed_old = changed()?;
        let after = held()?;
        println!(
            "H5 epoch={epoch} boot={boot} status={} fresh={} old={}",
            before[2],
            outcome(&fresh),
            outcome(&old)
        );
        println!(
            "H5_HELD epoch={} boot={} status={} changed_step={changed_step} \
             changed_fresh={changed_fresh} changed_old={changed_old} doorbell={}",
            after[0],
            after[1],
            after[2],
            u8::from(doorbell.latched()?)
        );
    }
    Ok(())
}
