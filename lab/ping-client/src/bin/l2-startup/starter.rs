//! Rows H1 and H2, and the starters killed before and after posting.
use super::{
    Missed, Result, outcome,
    page::{self, Doorbell, Page},
};
use ping_protocol::l2_startup::{CALLS, ENABLE_S, ENTERED, H1, H2, IMAGE, REPLY};
use rp1_linux::{Firmware, fixture::LinkWords};
use rp1_proto::{
    link,
    note::LinkWake,
    status::{BEAT, BLOCKS, CoreState, PLAT_PCIE, PLAT_PCIE_UP, STATE},
    uio,
    wake::{LATCHED_WAKE, REQUEST_TAG, RPC_REPLY_WAKE, STARTUP_WAKE, mailbox, owner},
};
use std::{
    fs,
    path::PathBuf,
    process::{Child, Command},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    time::{Duration, Instant},
};

/// No firmware offers this capability, so the request is never admissible.
const UNOFFERED: u32 = 1 << 15;
/// Proc0's heartbeat wakes it every second, so the count follows the request well within this.
const IGNORE_TIMEOUT: Duration = Duration::from_secs(5);
/// `ping-client --test`'s timeout, which starts after it was spawned.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long proc0 must leave a posted request alone before the next client starts.
const QUIET: Duration = Duration::from_secs(3);
/// What a trial needs of proc0's `enable`: both timeouts above, a heartbeat and slack.
const TRIAL_S: u32 = 20;

fn core_state(page: &Page, core: usize) -> CoreState {
    CoreState::from_word(page.read(BLOCKS[core] + STATE))
}

/// The image of row `image` sits in its `enable` call number `call`, with time for a trial left.
fn check_enable(page: &Page, image: u32, call: u32) -> Result<()> {
    let (found, calls) = (page.lab(IMAGE), page.lab(CALLS));
    if found != image {
        return Err(format!("image {found:#x}, expected {image:#x}").into());
    }
    // The heartbeat shows RP1's clock, up to a second late. It may still precede the entry.
    let beat = page.read(BLOCKS[0] + BEAT);
    let waited = (beat.wrapping_sub(page.lab(ENTERED)) as i32).max(0) / 1_000_000;
    if calls != call || waited as u32 + TRIAL_S > ENABLE_S {
        return Err(Missed(format!("enable call {calls} has waited {waited} s")).into());
    }
    if page.read(PLAT_PCIE) != PLAT_PCIE_UP
        || (0..2).any(|core| core_state(page, core) != CoreState::Running)
    {
        return Err("PCIe or a core is down".into());
    }
    Ok(())
}

fn start_client(mode: &str) -> Result<Child> {
    let client = std::env::current_exe()?.with_file_name("ping-client");
    Ok(Command::new(client)
        .args(["--test", mode, "ready"])
        .spawn()?)
}

/// Post one inadmissible request as a well-behaved starter would, wait until proc0 has ignored
/// it, hand the link back clean and let `ping-client` start normally. An error after the claim
/// leaves the owner word DIRTY.
pub fn bad_request(mode: &str) -> Result<()> {
    let (page, config) = Page::open()?;
    check_enable(&page, H1, 1)?;
    let pin = config.startup_doorbell.ok_or("no startup doorbell")?;
    let doorbell = Doorbell::open(pin)?;
    let offered = page.read(mailbox::OFFERED_CAPS);
    if pin != 26 || offered != config.offered_caps || offered & UNOFFERED != 0 {
        return Err(format!("pin={pin} offered={offered:#x}").into());
    }

    page.claim_startup()?;
    let before = page.lab(REPLY);
    let bad = REQUEST_TAG | UNOFFERED | config.required_caps;
    page.write(link::SHM_REQUEST, bad)?;
    page.check_first()?;
    let posted_status = page.read(link::SHM_STATUS);
    if posted_status != 0 {
        return Err(format!("status {posted_status:#x} before the kick").into());
    }
    doorbell.ring()?;
    let end = Instant::now() + IGNORE_TIMEOUT;
    let ignored = loop {
        let count = page.lab(REPLY).wrapping_sub(before);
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
    if ignored == 0 || terminal != 0 {
        return Err("proc0 did not count the request, or a core ended".into());
    }
    page.release_startup(bad)?;

    let seen = observe(mode, &page, bad)?;
    println!(
        "H1 owner={} ignored_delta={ignored} status_at_ignore={status} terminal={terminal} \
         enable_calls={} {seen}",
        config.owner,
        page.lab(CALLS)
    );
    Ok(())
}

/// The kernel's count of `rp1:irq` interrupts. Reading it consumes nothing.
struct Events(PathBuf);

impl Events {
    fn read(&self) -> Result<u32> {
        Ok(fs::read_to_string(&self.0)?.trim().parse()?)
    }
}

/// Run `ping-client --test MODE ready` and sample the link and the interrupt count beside it,
/// without touching the listener. The client arms ticket T after it has opened the listener, and
/// RP1 commits SEQ = T before it pulses. So the interrupt of this start is a rise of the count
/// over its last value read with T armed and SEQ not yet T. A rise before that is `early`.
/// Observe until the client's deadline at the latest, also after it has exited.
fn observe(mode: &str, link: &Page, bad: u32) -> Result<String> {
    let events = Events(page::uio(uio::IRQ)?.join("event"));
    let spawned = events.read()?;
    let start = Instant::now();
    let mut child = start_client(mode)?;
    let (mut posted, mut ticket, mut armed_at) = (0, 0, start);
    let mut unpublished = None;
    let mut irq_us = None;
    let mut exit = None;
    loop {
        if exit.is_none() {
            exit = child.try_wait()?;
            if let Some(exit) = exit.filter(|exit| !exit.success()) {
                return Err(format!("ping-client: {exit}").into());
            }
        }
        let request = link.read(link::SHM_REQUEST);
        if request != bad {
            posted = request;
        }
        let wait = link.read(mailbox::WAIT);
        if ticket == 0 && wait & 1 == 1 && wait != u32::MAX {
            (ticket, armed_at) = (wait, Instant::now());
        }
        // The count first: with SEQ still old afterwards, it is a count from before the commit.
        let count = events.read()?;
        let published = ticket != 0 && link.read(mailbox::SEQ) == ticket;
        if ticket != 0 && !published {
            unpublished = Some(count);
        }
        if published && irq_us.is_none() && unpublished.is_some_and(|before| count != before) {
            irq_us = Some(start.elapsed().as_micros());
        }
        // The client's own deadline started before it armed.
        let settled = !published || irq_us.is_some() || armed_at.elapsed() >= CLIENT_TIMEOUT;
        if exit.is_some() && settled {
            break;
        }
    }
    let word = |value: Option<u128>| value.map_or("none".into(), |value| value.to_string());
    Ok(format!(
        "posted={posted:#010x} ready={} ticket={ticket} seq={} ack={} early={} irq_delta={} irq_us={}",
        link.read(link::SHM_STATUS),
        link.read(mailbox::SEQ),
        link.read(mailbox::ACK),
        word(unpublished.map(|before| before.wrapping_sub(spawned).into())),
        unpublished.map_or(0, |before| events
            .read()
            .map_or(0, |now| now.wrapping_sub(before))),
        word(irq_us),
    ))
}

/// Start normally while proc0 waits in its second `enable` call.
pub fn after_timeout() -> Result<()> {
    let (page, _) = Page::open()?;
    check_enable(&page, H2, 2)?;
    page.check_first()?;
    println!(
        "H2_GATE timeouts={} request={:#x} status={}",
        page.lab(REPLY),
        page.read(link::SHM_REQUEST),
        page.read(link::SHM_STATUS)
    );
    let exit = start_client("poll")?.wait()?;
    if !exit.success() {
        return Err(format!("ping-client: {exit}").into());
    }
    Ok(())
}

/// The request that the product client posts for this firmware.
fn request(config: &LinkWake) -> u32 {
    let optional = config.offered_caps & RPC_REPLY_WAKE;
    REQUEST_TAG | config.required_caps | LATCHED_WAKE | STARTUP_WAKE | optional
}

/// Die as a starter does between its owner word and its request, or, if `posted`, between its
/// request and the doorbell.
pub fn kill(posted: bool) -> Result<()> {
    let (page, config) = Page::open()?;
    page.claim_startup()?;
    if posted {
        page.write(link::SHM_REQUEST, request(&config))?;
    }
    println!(
        "KILLED_STARTER owner={} request={:#x} status={}",
        page.read(owner::offset(owner::STARTUP)),
        page.read(link::SHM_REQUEST),
        page.read(link::SHM_STATUS)
    );
    unsafe { libc::raise(libc::SIGKILL) };
    unreachable!()
}

/// Watch that proc0 sleeps on the request that a killed starter left, then [`join`].
pub fn join_posted(seconds: u64) -> Result<()> {
    let link = LinkWords::open()?;
    let start = Instant::now();
    let request = link.read(link::SHM_REQUEST)?;
    while start.elapsed() < QUIET {
        let status = link.read(link::SHM_STATUS)?;
        if status != 0 {
            let us = start.elapsed().as_micros();
            return Err(Missed(format!(
                "status {status:#x} without a doorbell after {us} us"
            ))
            .into());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    println!(
        "POSTED_QUIET quiet_us={} request={request:#x} status=0",
        start.elapsed().as_micros()
    );
    join(seconds)
}

/// What the watcher of [`join`] saw between its first sample and the end of the call.
struct Watched {
    requests: u32,
    owners: u32,
    samples: u64,
    max_gap: Duration,
}

fn watch(done: &AtomicBool, first: mpsc::Sender<()>) -> rp1_linux::Result<Watched> {
    let link = LinkWords::open()?;
    let mut seen = Watched {
        requests: 0,
        owners: 0,
        samples: 0,
        max_gap: Duration::ZERO,
    };
    let mut last = Instant::now();
    loop {
        let end = done.load(Relaxed);
        seen.requests |= link.read(link::SHM_REQUEST)?;
        seen.owners |= link.read(owner::offset(owner::STARTUP))?;
        seen.samples += 1;
        seen.max_gap = seen.max_gap.max(last.elapsed());
        last = Instant::now();
        if seen.samples == 1 {
            let _ = first.send(());
        }
        if end {
            return Ok(seen);
        }
    }
}

/// One normal start with the product client. A second thread samples the request and the owner
/// word without a pause, from before the call until after it.
pub fn join(seconds: u64) -> Result<()> {
    let link = LinkWords::open()?;
    let owner = || link.read(owner::offset(owner::STARTUP));
    let owner_before = owner()?;
    let timeout = Duration::from_secs(seconds);
    let fw = Firmware::open()?;
    let done = AtomicBool::new(false);
    let (result, elapsed, seen) = std::thread::scope(|scope| {
        let (first, sampling) = mpsc::channel();
        let watcher = scope.spawn(|| watch(&done, first));
        // An error ends the watcher, which also ends this wait.
        let _ = sampling.recv();
        let start = Instant::now();
        let result = fw.wait_ready(timeout);
        let elapsed = start.elapsed();
        done.store(true, Relaxed);
        (result, elapsed, watcher.join())
    });
    let seen = seen.map_err(|_| "the watcher panicked")??;
    println!(
        "JOIN owner_before={owner_before} result={} deadline_us={} elapsed_us={} requests={:#x} \
         owners={:#x} samples={} max_gap_us={} owner_after={} request={:#x} status={}",
        outcome(&result),
        timeout.as_micros(),
        elapsed.as_micros(),
        seen.requests,
        seen.owners,
        seen.samples,
        seen.max_gap.as_micros(),
        owner()?,
        link.read(link::SHM_REQUEST)?,
        link.read(link::SHM_STATUS)?
    );
    Ok(())
}

#[test]
fn a_killed_starter_posts_what_the_product_posts() {
    // The caps of a firmware without and with a credit ring, as H1 sees the product post them.
    for (required_caps, offered_caps, word) in [(3, 0xb, 0x5251_000b), (7, 0xf, 0x5251_000f)] {
        let config = LinkWake {
            startup_doorbell: Some(26),
            owner: 1,
            required_caps,
            offered_caps,
        };
        assert_eq!(request(&config), word);
    }
}
