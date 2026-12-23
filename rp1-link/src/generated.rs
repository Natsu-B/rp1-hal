//! Internal support for the declaration code emitted by rp1-build.

use crate::{
    Block, Channel, EnableError, Error, Message, OpenError, OpenUntilError, Overflow, RingRx,
    RingTx, Server, StartupEnableError,
    notify::{Notify, Poll, Wake},
};
use rp1_hal::{
    platform::{Pcie, PcieState},
    timer::{Deadline, Duration, Timer, WaitContext},
};
pub use rp1_proto::note::{ShmArea, ShmKind, ShmRegion, Writer};
use rp1_proto::{
    LINK_START, SHM_WINDOW, barrier, link,
    shm::{self, HEADER_REGION_SIZE, HEADER_SIZE, HeaderInit},
};

const TIMER_RAWL: usize = 0x400a_c028;

fn read_link(offset: usize) -> u32 {
    #[cfg(any(test, all(target_arch = "arm", target_os = "none")))]
    return crate::mmio::read(LINK_START as usize + offset);
    #[cfg(not(any(test, all(target_arch = "arm", target_os = "none"))))]
    {
        let _ = offset;
        0
    }
}

fn read(address: usize) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}

fn write(address: usize, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value) }
}

/// Read back through the outbound window before it has been published. Used by initialization
/// and by the lab probe.
///
/// # Safety
/// The outbound window must already have been mapped by this transaction or the lab probe.
#[inline]
pub unsafe fn flush_mapped_window() {
    barrier();
    let _ = read(SHM_WINDOW as usize);
    barrier();
}

/// # Safety
/// The token and attachment code must come from rp1-build. The token must be the owning
/// core's one right to attach these endpoints.
pub unsafe fn try_open<I, T>(
    init: I,
    attach: impl FnOnce() -> Result<T, Error>,
) -> Result<T, OpenError<I>> {
    open_with(init, read_status, attach)
}

fn open_with<I, T>(
    init: I,
    mut status: impl FnMut() -> u32,
    attach: impl FnOnce() -> Result<T, Error>,
) -> Result<T, OpenError<I>> {
    match status() {
        0 => return Err(OpenError::NotReady(init)),
        link::SHM_READY => {}
        other => return Err(status_error(other)),
    }
    barrier();
    // An endpoint's own session check can see PERSTn before the status read below does.
    let endpoints = attach().map_err(|error| match error {
        Error::LinkLost => OpenError::LinkLost,
        error => OpenError::Attach(error),
    })?;
    match status() {
        link::SHM_READY => Ok(endpoints),
        other => Err(status_error(other)),
    }
}

/// A status that is neither pending nor Ready, decoded from the word that was read.
fn status_error<I>(status: u32) -> OpenError<I> {
    if status == link::SHM_WINDOW_LOST {
        return OpenError::LinkLost;
    }
    match StartupError::from_status(status) {
        Some(rejected) => OpenError::Rejected(rejected),
        None => OpenError::UnknownStatus(status),
    }
}

/// The token back while the open is pending; otherwise the error, with the token spent.
fn pending<I>(error: OpenError<I>) -> Result<I, OpenUntilError> {
    Err(OpenUntilError::Open(match error {
        OpenError::NotReady(init) => return Ok(init),
        OpenError::LinkLost => OpenError::LinkLost,
        OpenError::UnknownStatus(status) => OpenError::UnknownStatus(status),
        OpenError::Rejected(rejected) => OpenError::Rejected(rejected),
        OpenError::Attach(error) => OpenError::Attach(error),
    }))
}

/// Use the core-local one-shot while waiting for proc0's retained startup result.
pub fn open_until<I, T>(
    init: I,
    context: &mut WaitContext<'_>,
    end: Deadline,
    try_open: impl FnMut(I) -> Result<T, OpenError<I>>,
) -> Result<T, OpenUntilError> {
    context
        .wait_until(
            end,
            startup_open_probe(init, try_open, proc0_terminal, read_status),
        )
        .map_err(OpenUntilError::Wait)?
}

fn proc0_terminal() -> Option<(rp1_proto::status::CoreState, u32)> {
    rp1_rt::status::terminal(0).map(|terminal| (terminal.state, terminal.reason))
}

/// What an open does after an attempt that found the startup pending.
enum PendingOpen {
    /// Proc0 is running: wait for its next event.
    WaitForEvent,
    /// Proc0 published Ready before it stopped: attempt again now.
    RetryNow,
}

/// After an attempt that found the startup pending: how to continue, or the error that ends
/// the open.
fn after_pending(
    terminal: impl FnOnce() -> Option<(rp1_proto::status::CoreState, u32)>,
    status: impl FnOnce() -> u32,
) -> Result<PendingOpen, OpenUntilError> {
    let Some((state, reason)) = terminal() else {
        return Ok(PendingOpen::WaitForEvent);
    };
    // Proc0 may commit a startup result and then stop between the attempt and the terminal
    // check, so the status is read once more after a terminal state is seen: Ready or a
    // rejection found there wins over `Proc0Down`.
    barrier();
    let word = status();
    if word == link::SHM_READY {
        return Ok(PendingOpen::RetryNow);
    }
    if let Some(rejected) = StartupError::from_status(word) {
        return Err(OpenUntilError::Open(OpenError::Rejected(rejected)));
    }
    Err(OpenUntilError::Proc0Down { state, reason })
}

/// Wait for proc0 to publish the startup result, even if Linux starts late.
pub fn open<I, T>(
    init: I,
    try_open: impl FnMut(I) -> Result<T, OpenError<I>>,
) -> Result<T, OpenUntilError> {
    ThreadGuard::new().map_err(|error| OpenUntilError::Wait(error.into()))?;
    open_sleeping(
        init,
        try_open,
        proc0_terminal,
        read_status,
        rp1_rt::wait_for_event,
    )
}

/// The loop of [`open`]: one attempt, then the terminal check ([`after_pending`]), then
/// sleep. Return the endpoints directly to avoid extra copies of the link struct on the
/// caller's stack.
fn open_sleeping<I, T>(
    mut init: I,
    mut try_open: impl FnMut(I) -> Result<T, OpenError<I>>,
    mut terminal: impl FnMut() -> Option<(rp1_proto::status::CoreState, u32)>,
    mut status: impl FnMut() -> u32,
    mut sleep: impl FnMut(),
) -> Result<T, OpenUntilError> {
    loop {
        match try_open(init) {
            Ok(endpoints) => return Ok(endpoints),
            Err(error) => init = pending(error)?,
        }
        match after_pending(&mut terminal, &mut status)? {
            PendingOpen::RetryNow => continue,
            // WFE also consumes a retained event published after the probe.
            PendingOpen::WaitForEvent => sleep(),
        }
    }
}

/// One probe of [`open_until`]: an attempt and, while it is pending, the same terminal check
/// as [`open`]'s.
fn startup_open_probe<I, T>(
    init: I,
    mut try_open: impl FnMut(I) -> Result<T, OpenError<I>>,
    mut terminal: impl FnMut() -> Option<(rp1_proto::status::CoreState, u32)>,
    mut status: impl FnMut() -> u32,
) -> impl FnMut() -> Option<Result<T, OpenUntilError>> {
    let mut init = Some(init);
    move || loop {
        let token = match try_open(init.take().unwrap()) {
            Ok(endpoints) => return Some(Ok(endpoints)),
            Err(error) => match pending(error) {
                Ok(token) => token,
                Err(error) => return Some(Err(error)),
            },
        };
        init = Some(token);
        match after_pending(&mut terminal, &mut status) {
            Ok(PendingOpen::RetryNow) => continue,
            Ok(PendingOpen::WaitForEvent) => return None,
            Err(error) => return Some(Err(error)),
        }
    }
}

pub(crate) fn read_status() -> u32 {
    read_link(link::SHM_STATUS)
}

/// Attach the RP1 -> Linux ring `r`, configured for polling. Inlined, so
/// the region's constants fold into `try_open` instead of being stored in the image.
///
/// # Safety
/// Generated `try_open` only, once per region, while the window is Ready: the region comes
/// from this firmware's validated declaration and its notifier's resource was made.
#[inline(always)]
pub unsafe fn ring_tx<T: Message>(r: ShmRegion<'_>) -> Result<RingTx<T>, Error> {
    let ring = unsafe {
        shm::RingTx::attach(
            ddr(r),
            r.ddr_len as usize,
            sram(r),
            r.sram_len as usize,
            r.depth,
            overflow(r),
        )
    }?;
    Ok(RingTx::new(ring, Poll))
}

/// Attach the Linux -> RP1 ring `r` configured for polling.
///
/// # Safety
/// As [`ring_tx`].
#[inline(always)]
pub unsafe fn ring_rx<T: Message>(r: ShmRegion<'_>) -> Result<RingRx<T>, Error> {
    let ring = unsafe {
        shm::RingRx::attach(
            sram(r),
            r.sram_len as usize,
            ddr(r),
            r.ddr_len as usize,
            r.depth,
            overflow(r),
        )
    }?;
    RingRx::open(ring, Poll)
}

/// Assemble the two attached rings of a channel.
pub fn channel<Tx: Message, Rx: Message, N: Notify, W: Wake>(
    tx: RingTx<Tx, N>,
    rx: RingRx<Rx, W>,
) -> Channel<Tx, Rx, N, W> {
    Channel { tx, rx }
}

/// Assemble the two attached rings of an RPC.
///
/// # Panics
/// If `tx` overwrites when full: an RPC reply ring must reject (an `rpc` declaration takes
/// no `overflow`).
pub fn server<Req: Message, Rep: Message, N: Notify, W: Wake>(
    tx: RingTx<Rep, N>,
    rx: RingRx<Req, W>,
) -> Server<Req, Rep, N, W> {
    Server::new(tx, rx)
}

/// Attach the block `region`.
///
/// # Safety
/// As [`ring_tx`].
#[inline(always)]
pub unsafe fn block<T: Message>(region: ShmRegion<'_>) -> Result<Block<T>, Error> {
    unsafe { Block::attach(ddr(region), region.ddr_len as usize) }
}

#[inline]
pub const fn ddr(region: ShmRegion<'_>) -> *mut u8 {
    (SHM_WINDOW + region.ddr_offset) as *mut u8
}

#[inline]
pub const fn sram(region: ShmRegion<'_>) -> *mut u8 {
    (LINK_START + region.sram_offset as u32) as *mut u8
}

const fn overflow(region: ShmRegion<'_>) -> Overflow {
    if region.overwrite {
        Overflow::Overwrite
    } else {
        Overflow::Reject
    }
}

use rp1_proto::wake::{BootEpoch, Session, SessionError, StartupError, mailbox, startup_caps};
use rp1_rt::interrupt::{Bank0Irq, Binding, LinePriority, ThreadGuard};

fn write_link(offset: usize, value: u32) {
    write(LINK_START as usize + offset, value);
}

/// # Safety
/// Generated proc0 resources only, before PCIe bring-up. Caps come from the NOTE.
pub unsafe fn startup_advertise(offered: u32) {
    let epoch = read_link(rp1_proto::status::EPOCH);
    write_link(mailbox::OFFERED_CAPS, offered);
    barrier();
    write_link(mailbox::BOOT_EPOCH, epoch);
    let _ = read_link(mailbox::BOOT_EPOCH);
    barrier();
}

pub struct StartupLayout<'a> {
    pub area: ShmArea,
    pub regions: &'a [ShmRegion<'a>],
    pub digest: &'a [u8; 32],
    pub required_caps: u32,
}

/// # Safety
/// Generated proc0 startup only. The reservation and its caps come from the NOTE.
/// `notify` must signal the generated vector owner on this boot.
pub unsafe fn enable<P: LinePriority>(
    pcie: &mut Pcie,
    irq: &mut Binding<Bank0Irq, 0, 0, P>,
    context: &mut WaitContext<'_>,
    end: Deadline,
    layout: StartupLayout<'_>,
    notify: impl FnOnce(),
) -> Result<u32, StartupEnableError> {
    let (boot, offered) = startup_identity()?;
    // Do not discard a force that arrived while proc0 was in platform initialization.
    irq.enable();
    context.check_irq(irq).map_err(StartupEnableError::Wait)?;
    let caps = context
        .wait_until(end, || {
            startup_request(read_link, offered, layout.required_caps)
        })
        .map_err(StartupEnableError::Wait)??;
    finish_startup(pcie, layout, boot, caps, end, notify)
}

/// Wait by IRQ for Linux to request startup, then bound the window transaction.
///
/// # Safety
/// Same declaration and ownership requirements as [`enable`].
pub unsafe fn enable_on_request<P: LinePriority>(
    pcie: &mut Pcie,
    irq: &mut Binding<Bank0Irq, 0, 0, P>,
    timeout: Duration,
    layout: StartupLayout<'_>,
    notify: impl FnOnce(),
) -> Result<u32, StartupEnableError> {
    let guard = ThreadGuard::new().map_err(|error| StartupEnableError::Wait(error.into()))?;
    let (boot, offered) = startup_identity()?;
    irq.enable();
    guard
        .check_irq(irq)
        .map_err(|error| StartupEnableError::Wait(error.into()))?;
    let (caps, end) = startup_on_request(
        || startup_request(read_link, offered, layout.required_caps),
        rp1_rt::wait_for_event,
        || startup_deadline(timeout),
    )?;
    finish_startup(pcie, layout, boot, caps, end, notify)
}

/// The transaction deadline once a request is posted. A zero `timeout` is refused here, before
/// anything is committed to the mailbox or the peer is notified.
fn startup_deadline(timeout: Duration) -> Result<Deadline, rp1_hal::timer::Error> {
    if timeout.ticks() == 0 {
        return Err(rp1_hal::timer::Error::Timeout);
    }
    Deadline::after(timeout)
}

fn startup_identity() -> Result<(BootEpoch, u32), EnableError> {
    let boot = BootEpoch::new(read_link(mailbox::BOOT_EPOCH)).map_err(|_| EnableError::NotReady)?;
    Ok((boot, read_link(mailbox::OFFERED_CAPS)))
}

fn wait_for_startup<T>(mut probe: impl FnMut() -> Option<T>, mut sleep: impl FnMut()) -> T {
    loop {
        if let Some(value) = probe() {
            return value;
        }
        // WFE also consumes a retained event published after the probe.
        sleep();
    }
}

/// Accepted capabilities, no admissible request yet, or a window error.
type StartupRequest = Option<Result<u32, StartupEnableError>>;

fn startup_on_request(
    probe: impl FnMut() -> StartupRequest,
    sleep: impl FnMut(),
    deadline: impl FnOnce() -> Result<Deadline, rp1_hal::timer::Error>,
) -> Result<(u32, Deadline), StartupEnableError> {
    let admission = wait_for_startup(probe, sleep)?;
    Ok((admission, deadline().map_err(StartupEnableError::Wait)?))
}

fn finish_startup(
    pcie: &mut Pcie,
    layout: StartupLayout<'_>,
    boot: BootEpoch,
    caps: u32,
    end: Deadline,
    notify: impl FnOnce(),
) -> Result<u32, StartupEnableError> {
    let area = layout.area;
    let result = program_window(
        pcie,
        rp1_hal::platform::__startup_window_live(),
        || Timer::new().now() >= end.instant(),
        |pcie| unsafe { pcie.__map_startup_window(area.phys, area.size) },
        || unsafe { initialize(layout, boot, caps, end) },
        |pcie, result| unsafe { pcie.__commit_startup(result, end) },
    );
    if matches!(result, Ok(_) | Err(StartupEnableError::Rejected(_))) {
        notify();
    }
    result
}

// Before programming, errors stay local. Once programming starts even a
// failed readback must reach the same commit path as Ready.
fn program_window<P>(
    pcie: &mut P,
    live: bool,
    expired: impl FnOnce() -> bool,
    map: impl FnOnce(&mut P) -> Result<(), EnableError>,
    fill: impl FnOnce() -> Result<(u32, u32), StartupError>,
    commit: impl FnOnce(&mut P, Result<(u32, u32), StartupError>) -> Result<u32, StartupEnableError>,
) -> Result<u32, StartupEnableError> {
    if !live {
        return Err(EnableError::WindowLost.into());
    }
    if expired() {
        return Err(StartupEnableError::Wait(rp1_hal::timer::Error::Timeout));
    }
    let result = match map(pcie) {
        Ok(()) => fill(),
        Err(EnableError::Mismatch) => Err(StartupError::Initialization),
        Err(error) => return Err(error.into()),
    };
    commit(pcie, result)
}

fn startup_request(read: impl Fn(usize) -> u32, offered: u32, required: u32) -> StartupRequest {
    match PcieState::from_word(read(rp1_proto::status::PLAT_PCIE)) {
        PcieState::Up => {}
        state => return Some(Err(EnableError::Detector(state).into())),
    }
    match read(link::SHM_STATUS) {
        0 => {}
        link::SHM_WINDOW_LOST => return Some(Err(EnableError::WindowLost.into())),
        _ => return Some(Err(EnableError::Pinned.into())),
    }
    startup_caps(read(link::SHM_REQUEST), offered, required).map(Ok)
}

// Share the timer read across the fill and publication gates.
#[inline(never)]
fn check_initialization(live: bool, expired: impl FnOnce() -> bool) -> Result<(), StartupError> {
    if !live {
        // The commit gate gives a reset priority over this local error.
        return Err(StartupError::Initialization);
    }
    if expired() {
        return Err(StartupError::Timeout);
    }
    Ok(())
}

unsafe fn initialize(
    StartupLayout {
        regions, digest, ..
    }: StartupLayout<'_>,
    boot: BootEpoch,
    caps: u32,
    end: Deadline,
) -> Result<(u32, u32), StartupError> {
    let expired = || Timer::new().now() >= end.instant();
    let gate = || check_initialization(rp1_hal::platform::__startup_window_live(), expired);
    gate()?;
    let base = SHM_WINDOW as usize;
    let header = unsafe { HeaderInit::begin(base as *mut u8, boot) }
        .map_err(|_| StartupError::Initialization)?;
    // IRQ53 stays unmasked during the fill. Its state bounds reset detection to
    // one chunk without reading PCIe registers between bursts of posted writes.
    let check_chunk = || {
        check_initialization(
            read_link(rp1_proto::status::PLAT_PCIE) == rp1_proto::status::PLAT_PCIE_UP,
            expired,
        )
    };
    clear_startup_storage(base, LINK_START as usize, regions, check_chunk)?;
    gate()?;
    // Complete the fill before publishing the DDR header's even generation.
    unsafe { flush_mapped_window() };
    gate()?;
    let session = unsafe {
        header.publish(
            LINK_START as *mut u8,
            regions,
            digest,
            read(TIMER_RAWL),
            caps,
            check_chunk,
        )
    }?;
    Ok((session.generation(), caps))
}

fn clear_startup_storage(
    ddr: usize,
    sram: usize,
    regions: &[ShmRegion<'_>],
    mut check_chunk: impl FnMut() -> Result<(), StartupError>,
) -> Result<(), StartupError> {
    // Clear the header and declared regions, including padding. Linux UIO exports
    // only these ranges, so the rest of the reservation need not cross PCIe.
    zero_chunks(
        ddr + HEADER_SIZE,
        HEADER_REGION_SIZE - HEADER_SIZE,
        &mut check_chunk,
    )?;
    for region in regions {
        zero_chunks(
            ddr + region.ddr_offset as usize,
            region.ddr_len as usize,
            &mut check_chunk,
        )?;
        zero_chunks(
            sram + usize::from(region.sram_offset),
            usize::from(region.sram_len),
            &mut check_chunk,
        )?;
    }
    Ok(())
}

fn zero_chunks(
    start: usize,
    bytes: usize,
    mut check_chunk: impl FnMut() -> Result<(), StartupError>,
) -> Result<(), StartupError> {
    const CHUNK: usize = 1024;
    for offset in (0..bytes).step_by(CHUNK) {
        check_chunk()?;
        zero_words(start + offset, (bytes - offset).min(CHUNK));
    }
    Ok(())
}

// Keep instruction fetches for the store loop off the shared interconnect.
#[rp1_rt::isram]
fn zero_words(start: usize, bytes: usize) {
    for offset in (0..bytes).step_by(4) {
        write(start + offset, 0);
    }
}

pub(crate) fn wake_session() -> Result<Session, SessionError> {
    if read_status() != link::SHM_READY {
        return Err(SessionError::Restarted);
    }
    barrier();
    Session::new(
        read_link(mailbox::BOOT_EPOCH),
        read_link(link::SHM_GENERATION),
    )
}

fn credit_wake(r: ShmRegion<'_>, rpc: bool) -> bool {
    shm::wake::uses_credit(r.notify_irq, r.overwrite, rpc)
        && read_link(mailbox::ACCEPTED_CAPS) & rp1_proto::wake::CREDIT_WAKE != 0
}

/// # Safety
/// As for [`ring_tx`]. Called only for the IRQ owner's ring.
#[inline(always)]
pub unsafe fn irq_ring_tx<T: Message>(
    r: ShmRegion<'_>,
    rpc: bool,
) -> Result<RingTx<T, crate::notify::HostIrq>, Error> {
    let ring = unsafe {
        shm::RingTx::attach(
            ddr(r),
            r.ddr_len as usize,
            sram(r),
            r.sram_len as usize,
            r.depth,
            overflow(r),
        )
    }?;
    let notify = unsafe { crate::notify::HostIrq::attach(ddr(r), sram(r), credit_wake(r, rpc)) }?;
    Ok(RingTx::new(ring, notify))
}

/// # Safety
/// As for [`ring_rx`]. The doorbell belongs to the declared IRQ reader.
#[inline(always)]
pub unsafe fn irq_ring_rx<T: Message, const PIN: u8, const CORE: u8>(
    r: ShmRegion<'_>,
    rpc: bool,
    direct_irq_rpc: bool,
) -> Result<RingRx<T, crate::notify::WakeDoorbell<PIN, CORE>>, Error> {
    let direct =
        direct_irq_rpc && read_link(mailbox::ACCEPTED_CAPS) & rp1_proto::wake::RPC_REPLY_WAKE != 0;
    let ring = unsafe {
        shm::RingRx::attach(
            sram(r),
            r.sram_len as usize,
            ddr(r),
            r.ddr_len as usize,
            r.depth,
            overflow(r),
        )
    }?;
    let wake = unsafe {
        crate::notify::WakeDoorbell::attach(sram(r), ddr(r), direct, credit_wake(r, rpc))
    }?;
    RingRx::open(ring, wake)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_returns_the_token_and_ready_attaches_once() {
        let pending = open_with(
            42,
            || 0,
            || -> Result<(), Error> { panic!("attach while pending") },
        );
        let Err(OpenError::NotReady(init)) = pending else {
            panic!("expected the token")
        };
        let mut reads = 0;
        let mut attaches = 0;
        let ready = open_with(
            init,
            || {
                reads += 1;
                link::SHM_READY
            },
            || {
                attaches += 1;
                Ok(23)
            },
        );
        assert_eq!(ready.unwrap(), 23);
        assert_eq!((reads, attaches), (2, 1));
    }

    #[test]
    fn lost_and_invalid_status_do_not_attach() {
        let attach = || -> Result<(), Error> { panic!("attach without Ready") };
        assert!(matches!(
            open_with((), || link::SHM_WINDOW_LOST, attach),
            Err(OpenError::LinkLost)
        ));
        assert!(matches!(
            open_with((), || 2, attach),
            Err(OpenError::UnknownStatus(2))
        ));
        assert!(matches!(
            open_with((), || 0x12, attach),
            Err(OpenError::UnknownStatus(0x12))
        ));
    }

    #[test]
    fn attachment_failure_or_loss_after_ready_consumes_the_token() {
        let mut reads = 0;
        let result = open_with(
            (),
            || {
                reads += 1;
                if reads == 1 {
                    link::SHM_READY
                } else {
                    link::SHM_WINDOW_LOST
                }
            },
            || Ok(23),
        );
        assert_eq!(reads, 2);
        assert!(matches!(result, Err(OpenError::LinkLost)));
        assert!(matches!(
            open_with((), || link::SHM_READY, || Err::<(), _>(Error::Layout)),
            Err(OpenError::Attach(Error::Layout))
        ));
    }

    #[test]
    fn a_loss_seen_by_an_endpoint_is_the_window_loss_variant() {
        assert!(matches!(
            open_with((), || link::SHM_READY, || Err::<(), _>(Error::LinkLost)),
            Err(OpenError::LinkLost)
        ));
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;
    use rp1_proto::{
        status,
        wake::{CREDIT_WAKE, IRQ_STARTUP_CAPS, LATCHED_WAKE, REQUEST_TAG, STARTUP_WAKE},
    };

    const REQUIRED: u32 = LATCHED_WAKE | STARTUP_WAKE;

    #[test]
    fn a_zero_budget_refuses_a_posted_request_before_any_commit() {
        let offered = IRQ_STARTUP_CAPS;
        let result = startup_on_request(
            || {
                startup_request(
                    |offset| match offset {
                        status::PLAT_PCIE => status::PLAT_PCIE_UP,
                        link::SHM_STATUS => 0,
                        link::SHM_REQUEST => REQUEST_TAG | offered,
                        _ => unreachable!(),
                    },
                    offered,
                    REQUIRED,
                )
            },
            || panic!("slept with a request posted"),
            || startup_deadline(Duration::from_ticks(0)),
        );
        // `enable_on_request` returns this error before `finish_startup`, which is the only
        // path that commits a result to the mailbox and notifies the peer.
        assert_eq!(
            result,
            Err(StartupEnableError::Wait(rp1_hal::timer::Error::Timeout))
        );
    }

    #[test]
    fn late_request_gets_the_full_transaction_timeout() {
        use core::cell::Cell;
        use rp1_hal::timer::Instant;

        let offered = IRQ_STARTUP_CAPS;
        let now = Cell::new(0);
        let timeout = 10_000_000;
        let request_at = 3 * timeout;
        let (request, end) = startup_on_request(
            || {
                startup_request(
                    |offset| match offset {
                        status::PLAT_PCIE => status::PLAT_PCIE_UP,
                        link::SHM_STATUS => 0,
                        link::SHM_REQUEST => {
                            if now.get() >= request_at {
                                REQUEST_TAG | offered
                            } else {
                                0
                            }
                        }
                        _ => unreachable!(),
                    },
                    offered,
                    REQUIRED,
                )
            },
            || {
                assert!(now.get() < request_at);
                now.set(now.get() + timeout);
            },
            || Ok(Deadline::at(Instant::from_ticks(now.get() + timeout))),
        )
        .unwrap();
        assert_eq!(request, offered);
        assert_eq!(end.instant().ticks(), request_at + timeout);
    }

    #[test]
    fn proc1_retains_its_token_until_proc0_publishes() {
        use core::cell::Cell;

        let wakes = Cell::new(0);
        let token = &mut 42;
        let attached = open_sleeping(
            token,
            |token| {
                if wakes.get() == 3 {
                    Ok(token)
                } else {
                    Err(OpenError::NotReady(token))
                }
            },
            || None,
            || 0,
            || wakes.set(wakes.get() + 1),
        )
        .unwrap();
        assert_eq!((*attached, wakes.get()), (42, 3));
    }

    #[test]
    fn open_reports_proc0_down_only_after_a_pending_attempt() {
        use rp1_proto::status::CoreState;

        let mut attempts = 0;
        let result = open_sleeping(
            (),
            |token| -> Result<(), _> {
                attempts += 1;
                Err(OpenError::NotReady(token))
            },
            || Some((CoreState::Panicked, 7)),
            || 0,
            || panic!("sleep after a terminal proc0"),
        );
        assert!(matches!(
            result,
            Err(OpenUntilError::Proc0Down {
                state: CoreState::Panicked,
                reason: 7
            })
        ));
        assert_eq!(attempts, 1);

        let ready = open_sleeping(
            (),
            |()| Ok(5),
            || -> Option<(CoreState, u32)> { panic!("terminal checked after an attach") },
            || panic!("status read after an attach"),
            || panic!("sleep after an attach"),
        );
        assert_eq!(ready.unwrap(), 5);
    }

    /// Proc0 commits a rejection and stops after proc1's attempt read the pending status: the
    /// rejection wins over `Proc0Down`.
    #[test]
    fn open_reports_a_rejection_committed_before_proc0_stopped() {
        use rp1_proto::status::CoreState;

        let result = open_sleeping(
            (),
            |token| -> Result<(), _> { Err(OpenError::NotReady(token)) },
            || Some((CoreState::Panicked, 7)),
            || StartupError::Timeout as u32,
            || panic!("sleep after a terminal proc0"),
        );
        assert!(matches!(
            result,
            Err(OpenUntilError::Open(OpenError::Rejected(
                StartupError::Timeout
            )))
        ));
    }

    /// The bounded open stops at a terminal proc0 as the unbounded one does, instead of
    /// waiting to its deadline; a rejection or Ready found by the reread wins.
    #[test]
    fn the_bounded_open_reports_a_terminal_proc0() {
        use rp1_proto::status::CoreState;

        let mut probe = startup_open_probe(
            (),
            |token| -> Result<(), _> { Err(OpenError::NotReady(token)) },
            || Some((CoreState::Fault, 3)),
            || 0,
        );
        assert!(matches!(
            probe(),
            Some(Err(OpenUntilError::Proc0Down {
                state: CoreState::Fault,
                reason: 3
            }))
        ));
        let mut probe = startup_open_probe(
            (),
            |token| -> Result<(), _> { Err(OpenError::NotReady(token)) },
            || Some((CoreState::Fault, 3)),
            || StartupError::Timeout as u32,
        );
        assert!(matches!(
            probe(),
            Some(Err(OpenUntilError::Open(OpenError::Rejected(
                StartupError::Timeout
            ))))
        ));
        let mut attempts = 0;
        let mut probe = startup_open_probe(
            (),
            |token| {
                attempts += 1;
                if attempts == 1 {
                    Err(OpenError::NotReady(token))
                } else {
                    Ok(4)
                }
            },
            || Some((CoreState::Stopped, 1)),
            || link::SHM_READY,
        );
        assert!(matches!(probe(), Some(Ok(4))));
        let mut probe = startup_open_probe(
            (),
            |token| -> Result<(), _> { Err(OpenError::NotReady(token)) },
            || None,
            || panic!("status read without a terminal proc0"),
        );
        assert!(probe().is_none());
    }

    /// Proc0 publishes Ready between proc1's pending attempt and its terminal check (and then
    /// stops): the reread sees Ready, so the open attaches instead of reporting `Proc0Down`.
    #[test]
    fn open_attaches_when_the_reread_after_a_terminal_sees_ready() {
        use rp1_proto::status::CoreState;

        let mut attempts = 0;
        let result = open_sleeping(
            (),
            |token| {
                attempts += 1;
                if attempts == 1 {
                    Err(OpenError::NotReady(token))
                } else {
                    Ok(9)
                }
            },
            || Some((CoreState::Stopped, 1)),
            || link::SHM_READY,
            || panic!("sleep with Ready published"),
        );
        assert_eq!(result.unwrap(), 9);
        assert_eq!(attempts, 2);
    }

    fn probe(word: u32, status_word: u32) -> StartupRequest {
        let sampled = core::cell::Cell::new(false);
        startup_request(
            |offset| match offset {
                status::PLAT_PCIE => status::PLAT_PCIE_UP,
                link::SHM_STATUS => status_word,
                link::SHM_REQUEST => {
                    assert!(!sampled.replace(true), "second request load");
                    word
                }
                _ => panic!("read a reserved word"),
            },
            IRQ_STARTUP_CAPS,
            REQUIRED,
        )
    }

    #[test]
    fn replacing_a_request_cannot_change_the_sample_being_admitted() {
        use core::cell::Cell;
        for a in [
            REQUEST_TAG | 7,
            0x5257_000b,
            3,
            7,
            REQUEST_TAG | 2,
            REQUEST_TAG | 3,
            REQUEST_TAG | 11,
        ] {
            for b in [3, 11, 7] {
                let slot = Cell::new(a);
                let sampled = startup_request(
                    |offset| match offset {
                        status::PLAT_PCIE => status::PLAT_PCIE_UP,
                        link::SHM_STATUS => 0,
                        link::SHM_REQUEST => slot.replace(REQUEST_TAG | b),
                        _ => panic!("read a reserved word"),
                    },
                    IRQ_STARTUP_CAPS,
                    REQUIRED,
                );
                let expected = match a {
                    0x5251_0003 => Some(Ok(3)),
                    0x5251_000b => Some(Ok(11)),
                    _ => None,
                };
                assert_eq!(sampled, expected);
                assert_eq!(probe(slot.get(), 0), (b != 7).then_some(Ok(b)));
            }
        }
    }

    #[test]
    fn malformed_requests_wait_for_a_good_word_in_the_same_call() {
        use core::cell::Cell;
        for bad in [
            0,
            3,
            u32::MAX,
            0x5257_000b,
            REQUEST_TAG | 7,
            REQUEST_TAG | 2,
        ] {
            let slot = Cell::new(bad);
            let accepted = wait_for_startup(
                || probe(slot.get(), 0),
                || assert_eq!(slot.replace(REQUEST_TAG | 3), bad),
            );
            assert_eq!(accepted, Ok(3));
        }
        assert_eq!(
            startup_caps(REQUEST_TAG | 3, 15, REQUIRED | CREDIT_WAKE),
            None
        );
        assert_eq!(
            startup_caps(REQUEST_TAG | 7, 15, REQUIRED | CREDIT_WAKE),
            Some(7)
        );
        assert_eq!(
            probe(0, link::SHM_READY),
            Some(Err(EnableError::Pinned.into()))
        );
        assert_eq!(
            probe(0, link::SHM_WINDOW_LOST),
            Some(Err(EnableError::WindowLost.into()))
        );
    }

    #[test]
    fn expiry_and_not_ready_leave_the_posted_request_for_the_next_probe() {
        use crate::mmio::fake;
        let base = LINK_START as usize;
        fake::set(base + status::PLAT_PCIE, status::PLAT_PCIE_UP);
        fake::set(base + link::SHM_STATUS, 0);
        fake::set(base + link::SHM_REQUEST, REQUEST_TAG | IRQ_STARTUP_CAPS);
        let probe = || startup_request(read_link, IRQ_STARTUP_CAPS, REQUIRED);
        let caps = wait_for_startup(probe, || panic!("slept before probing")).unwrap();
        let commit = |_: &mut (), result: Result<(u32, u32), StartupError>| {
            let (generation, accepted) = result.unwrap();
            fake::set(base + link::SHM_STATUS, link::SHM_READY);
            fake::set(base + mailbox::ACCEPTED_CAPS, accepted);
            Ok(generation)
        };
        assert_eq!(
            program_window(
                &mut (),
                true,
                || true,
                |_| panic!("mapped at expiry"),
                || panic!("filled at expiry"),
                commit
            ),
            Err(StartupEnableError::Wait(rp1_hal::timer::Error::Timeout))
        );
        assert_eq!(read_link(link::SHM_STATUS), 0);
        assert_eq!(read_link(link::SHM_REQUEST), REQUEST_TAG | caps);
        assert_eq!(
            wait_for_startup(probe, || panic!("needed another kick")),
            Ok(caps)
        );
        assert_eq!(
            program_window(
                &mut (),
                true,
                || false,
                |_| Err(EnableError::NotReady),
                || panic!("filled before ready"),
                commit
            ),
            Err(EnableError::NotReady.into())
        );
        assert_eq!(read_link(link::SHM_STATUS), 0);
        let retained = wait_for_startup(probe, || panic!("needed another kick")).unwrap();
        assert_eq!(
            program_window(
                &mut (),
                true,
                || false,
                |_| Ok(()),
                || Ok((2, retained)),
                commit
            ),
            Ok(2)
        );
        assert_eq!(read_link(link::SHM_STATUS), link::SHM_READY);
        assert_eq!(read_link(mailbox::ACCEPTED_CAPS), IRQ_STARTUP_CAPS);
        assert!(fake::take().is_empty(), "unexpected MMIO write");
    }

    #[test]
    fn only_errors_after_programming_are_published() {
        for (map, failure) in [
            (Err(EnableError::Mismatch), StartupError::Initialization),
            (Ok(()), StartupError::Timeout),
        ] {
            let mut committed = None;
            let result = program_window(
                &mut committed,
                true,
                || false,
                |_| map,
                || {
                    assert!(map.is_ok());
                    Err(StartupError::Timeout)
                },
                |published, outcome| {
                    *published = Some(outcome);
                    Err(StartupEnableError::Rejected(outcome.unwrap_err()))
                },
            );
            assert_eq!(committed, Some(Err(failure)));
            assert_eq!(result, Err(StartupEnableError::Rejected(failure)));
        }
        assert_eq!(
            program_window(
                &mut (),
                false,
                || true,
                |_| unreachable!(),
                || unreachable!(),
                |_, _| unreachable!()
            ),
            Err(EnableError::WindowLost.into())
        );
    }

    #[test]
    fn reset_or_deadline_stops_the_fill_before_the_next_chunk() {
        for (live, expected) in [
            (false, StartupError::Initialization),
            (true, StartupError::Timeout),
        ] {
            let mut words = [1u32; 513];
            let mut checks = 0;
            let mut deadline_checks = 0;
            let result = zero_chunks(words.as_mut_ptr() as usize, size_of_val(&words), || {
                checks += 1;
                check_initialization(checks == 1 || live, || {
                    deadline_checks += 1;
                    checks > 1
                })
            });
            assert_eq!(result, Err(expected));
            assert_eq!(checks, 2);
            assert_eq!(deadline_checks, 1 + usize::from(live));
            assert_eq!(&words[..256], &[0; 256]);
            assert_eq!(&words[256..], &[1; 257]);
        }
    }

    #[test]
    fn fill_preserves_the_words_outside_its_range() {
        let mut words = [1u32; 259];
        zero_chunks(words[1..].as_mut_ptr() as usize, 257 * 4, || Ok(())).unwrap();
        assert_eq!(words[0], 1);
        assert_eq!(&words[1..258], &[0; 257]);
        assert_eq!(words[258], 1);
    }

    #[test]
    fn startup_clears_only_the_exported_storage() {
        const PAGE_WORDS: usize = HEADER_REGION_SIZE / size_of::<u32>();
        let sram_len = shm::ring_body_size(4, 1).unwrap();
        let start = rp1_proto::wire::REGION_START / size_of::<u32>();
        let sram_end = start + sram_len / size_of::<u32>();
        let mut ddr = std::vec![1u32; 5 * PAGE_WORDS];
        let mut sram = std::vec![1u32; sram_end + 1];
        let first = ShmRegion {
            kind: ShmKind::RingToRp1,
            core: 2,
            notify_irq: true,
            overwrite: false,
            ddr_offset: HEADER_REGION_SIZE as u32,
            ddr_len: HEADER_REGION_SIZE as u32,
            sram_offset: rp1_proto::wire::REGION_START as u16,
            sram_len: sram_len.try_into().unwrap(),
            elem_size: 4,
            depth: 1,
            type_id: 0,
            name: "requests",
            type_name: "u32",
        };
        let last = ShmRegion {
            kind: ShmKind::Block {
                writer: Writer::Rp1,
            },
            ddr_offset: 3 * HEADER_REGION_SIZE as u32,
            sram_offset: 0,
            sram_len: 0,
            name: "block",
            depth: 0,
            ..first
        };
        clear_startup_storage(
            ddr.as_mut_ptr() as usize,
            sram.as_mut_ptr() as usize,
            &[first, last],
            || Ok(()),
        )
        .unwrap();
        let (pages, _) = ddr.as_chunks::<PAGE_WORDS>();
        let (header, padding) = pages[0].split_at(HEADER_SIZE / size_of::<u32>());
        assert!(header.iter().all(|&word| word == 1));
        assert!(padding.iter().all(|&word| word == 0));
        for (page, word) in pages[1..].iter().zip([0, 1, 0, 1]) {
            assert!(page.iter().all(|&value| value == word));
        }
        assert!(sram[..start].iter().all(|&word| word == 1));
        assert!(sram[start..sram_end].iter().all(|&word| word == 0));
        assert_eq!(sram[sram_end], 1);
    }

    /// The rejection comes from the status word the open read, once: a later read does not
    /// reclassify it, and an attachment that fails for another reason stays that failure.
    #[test]
    fn proc1_distinguishes_rejection_from_an_invalid_layout() {
        for (status, expected) in [
            (0x14, StartupError::Timeout),
            (0x15, StartupError::Initialization),
        ] {
            let mut reads = 0;
            let result = open_with(
                (),
                || {
                    reads += 1;
                    status
                },
                || -> Result<(), Error> { panic!("attach after a rejection") },
            );
            assert!(matches!(result, Err(OpenError::Rejected(error)) if error == expected));
            assert_eq!(reads, 1);
            assert!(matches!(
                pending(result.unwrap_err()),
                Err(OpenUntilError::Open(OpenError::Rejected(error))) if error == expected
            ));
        }
        assert!(matches!(
            open_with((), || link::SHM_READY, || Err::<(), _>(Error::Layout)),
            Err(OpenError::Attach(Error::Layout))
        ));
        assert!(matches!(pending(OpenError::NotReady(7)), Ok(7)));
    }
}
