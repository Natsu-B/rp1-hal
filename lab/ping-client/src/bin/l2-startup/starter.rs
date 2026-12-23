//! Row H1's poster and observer, and the killed starter.
use super::{
    Result, outcome,
    page::{self, Page},
};
use ping_protocol::l2_startup::{CALLS, REPLY};
use rp1_linux::{
    Firmware,
    fixture::{Force, LinkWords},
};
use rp1_proto::{
    lab, link,
    status::{BLOCKS, CoreState, PLAT_PCIE, PLAT_PCIE_UP, STATE},
    uio,
    wake::{REQUEST_TAG, mailbox, owner},
};
use std::{
    fs,
    process::Command,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    time::{Duration, Instant},
};

/// No firmware offers this capability, so the request is never admissible.
const UNOFFERED: u32 = 1 << 15;
/// Proc0's heartbeat wakes it every second, so the count follows the request well within this.
const IGNORE_TIMEOUT: Duration = Duration::from_secs(5);
/// `ping-client --test`'s timeout, which starts after it was spawned.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(10);

fn core_state(page: &Page, core: usize) -> CoreState {
    CoreState::from_word(page.read(BLOCKS[core] + STATE))
}

/// Post one inadmissible request as a well-behaved starter would, wait until proc0 has ignored
/// it, hand the link back clean and let `ping-client` start normally.
pub fn bad_request(mode: &str) -> Result<()> {
    let config = page::link_wake()?;
    let pin = config.startup_doorbell.ok_or("no startup doorbell")?;
    let force = Force::open(0, pin)?;
    let page = Page::open()?;
    let offered = page.read(mailbox::OFFERED_CAPS);
    let calls = page.read(lab::slot(CALLS));
    if pin != 26 || offered != config.offered_caps || offered & UNOFFERED != 0 {
        return Err(format!("pin={pin} offered={offered:#x}").into());
    }
    if calls != 1
        || page.read(PLAT_PCIE) != PLAT_PCIE_UP
        || (0..2).any(|core| core_state(&page, core) != CoreState::Running)
    {
        return Err(format!("the image is not in its first enable: calls={calls}").into());
    }

    page.claim_startup()?;
    let before = page.read(lab::slot(REPLY));
    let bad = REQUEST_TAG | UNOFFERED | config.required_caps;
    page.write(link::SHM_REQUEST, bad)?;
    page.check_first()?;
    let posted_status = page.read(link::SHM_STATUS);
    if posted_status != 0 {
        return Err(format!("status {posted_status:#x} before the kick").into());
    }
    force.ring()?;
    let end = Instant::now() + IGNORE_TIMEOUT;
    let ignored = loop {
        let count = page.read(lab::slot(REPLY)).wrapping_sub(before);
        if count != 0 || Instant::now() >= end {
            break count;
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    let status = page.read(link::SHM_STATUS);
    let terminal = (0..2)
        .filter(|&core| core_state(&page, core).is_terminal())
        .count();
    println!(
        "H1_IGNORED owner={} request={bad:#010x} ignored_delta={ignored} status_at_ignore={status} terminal={terminal}",
        config.owner
    );
    // Drained by the readbacks above. The next starter may only follow a CLEAN word.
    page.check_first()?;
    page.write(owner::offset(owner::STARTUP), owner::CLEAN)?;
    drop(page);
    if ignored == 0 {
        return Err("proc0 did not count the request".into());
    }

    let seen = observe(mode, bad)?;
    let enable_calls = LinkWords::open()?.read(lab::slot(CALLS))?;
    println!(
        "H1 owner={} ignored_delta={ignored} status_at_ignore={status} terminal={terminal} \
         enable_calls={enable_calls} {seen}",
        config.owner
    );
    Ok(())
}

/// Run `ping-client --test MODE ready` and sample the link and the kernel's interrupt count
/// beside it, without touching the listener. Times are from the spawn, before the client's own
/// deadline starts, so an interrupt before `deadline_us` is before the client's deadline.
fn observe(mode: &str, bad: u32) -> Result<String> {
    let link = LinkWords::open()?;
    let event = page::uio(uio::IRQ)?.join("event");
    let events = || -> Result<u32> { Ok(fs::read_to_string(&event)?.trim().parse()?) };
    let client = std::env::current_exe()?.with_file_name("ping-client");
    let base = events()?;
    let start = Instant::now();
    let mut child = Command::new(client)
        .args(["--test", mode, "ready"])
        .spawn()?;
    // The client posts only if every scan before it found status 0.
    let mut posted = false;
    let mut ticket = 0;
    let mut irq_us = None;
    let exit = loop {
        let exit = child.try_wait()?;
        let request = link.read(link::SHM_REQUEST)?;
        posted |= ![0, bad, u32::MAX].contains(&request);
        let wait = link.read(mailbox::WAIT)?;
        if wait & 1 == 1 && wait != u32::MAX {
            ticket = wait;
        }
        if irq_us.is_none() && events()? != base {
            irq_us = Some(start.elapsed().as_micros());
        }
        if let Some(exit) = exit {
            break exit;
        }
    };
    if !exit.success() {
        return Err(format!("ping-client: {exit}").into());
    }
    Ok(format!(
        "first_scan={} ready={} ticket={ticket} seq={} ack={} irq_delta={} irq_us={} deadline_us={}",
        if posted { "0" } else { "unseen" },
        link.read(link::SHM_STATUS)?,
        link.read(mailbox::SEQ)?,
        link.read(mailbox::ACK)?,
        events()?.wrapping_sub(base),
        irq_us.map_or("none".into(), |us| us.to_string()),
        CLIENT_TIMEOUT.as_micros()
    ))
}

/// Die as a starter does between its owner word and its request.
pub fn kill() -> Result<()> {
    let page = Page::open()?;
    page.claim_startup()?;
    println!(
        "KILLED_STARTER owner={} request={:#x} status={}",
        page.read(owner::offset(owner::STARTUP)),
        page.read(link::SHM_REQUEST),
        page.read(link::SHM_STATUS)
    );
    unsafe { libc::raise(libc::SIGKILL) };
    unreachable!()
}

/// One normal start with the product client, with the request word watched throughout.
pub fn join(seconds: u64) -> Result<()> {
    let link = LinkWords::open()?;
    let owner_before = link.read(owner::offset(owner::STARTUP))?;
    let timeout = Duration::from_secs(seconds);
    let fw = Firmware::open()?;
    let done = AtomicBool::new(false);
    let (result, elapsed, requests) = std::thread::scope(|scope| {
        let watch = scope.spawn(|| -> rp1_linux::Result<u32> {
            let link = LinkWords::open()?;
            let mut seen = 0;
            loop {
                let last = done.load(Relaxed);
                seen |= link.read(link::SHM_REQUEST)?;
                if last {
                    return Ok(seen);
                }
                std::thread::sleep(Duration::from_micros(200));
            }
        });
        let start = Instant::now();
        let result = fw.wait_ready(timeout);
        let elapsed = start.elapsed();
        done.store(true, Relaxed);
        (result, elapsed, watch.join())
    });
    let requests = requests.map_err(|_| "the watcher panicked")??;
    println!(
        "JOIN owner={owner_before} result={} deadline_us={} elapsed_us={} requests={requests:#x} request={:#x} status={}",
        outcome(&result),
        timeout.as_micros(),
        elapsed.as_micros(),
        link.read(link::SHM_REQUEST)?,
        link.read(link::SHM_STATUS)?
    );
    Ok(())
}
