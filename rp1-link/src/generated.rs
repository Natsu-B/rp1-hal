//! Internal support for the declaration code emitted by rp1-build.

use crate::{
    Block, Channel, EnableError, Error, Message, OpenError, OpenUntilError, Overflow, RingRx,
    RingTx, Server, StartupEnableError,
    notify::{Notify, Wake, sealed::Token},
};
use rp1_hal::{
    fugit::ExtU32,
    platform::{Pcie, PcieState},
    timer::{Alarm, Deadline, Duration, Timer, WaitContext},
};
pub use rp1_proto::note::{ShmArea, ShmKind, ShmRegion, Writer};
use rp1_proto::{
    LINK_START, SHM_WINDOW, barrier, link,
    shm::{self, HEADER_REGION_SIZE, HEADER_SIZE, HeaderInit},
};
pub use rp1_rt::interrupt::Line;

const TIMER_RAWL: usize = 0x400a_c028;

/// # Safety
/// The area, SRAM ranges and digest must come from this firmware's validated declaration and
/// descriptor. Only the proc0 request handler may activate the reservation.
pub unsafe fn try_enable(
    pcie: &mut Pcie,
    area: ShmArea,
    sram_ranges: &[(u16, u16)],
    digest: &[u8; 32],
) -> Result<u32, EnableError> {
    let generation = enable_with(read_link(link::SHM_REQUEST), || unsafe {
        pcie.__publish_shm(area.phys, area.size, || {
            initialize(area.size, sram_ranges, digest)
        })
    })?;
    rp1_rt::send_event();
    Ok(generation)
}

/// Wait for Linux's doorbell or a startup-only timer event.
pub fn enable<const N: u8, const IRQ: u8>(
    alarm: &mut Alarm<N>,
    line: &mut Line<IRQ>,
    mut try_enable: impl FnMut() -> Result<u32, EnableError>,
) -> Result<u32, EnableError> {
    const { assert!(IRQ == N + 26, "use TIMER_N with ALARMN") };
    assert!(
        !line.is_enabled(),
        "link startup needs an idle alarm and disabled IRQ"
    );
    let timer = Timer::new();
    // A disabled NVIC line can latch a WFE event without taking over its handler.
    let result = rp1_rt::interrupt::__with_events_on_pending(|| {
        alarm.enable_interrupt();
        let mut armed = false;
        loop {
            match try_enable() {
                Err(EnableError::NotRequested) => {}
                result => break result,
            }
            let state = rp1_hal::platform::pcie_state();
            if state != PcieState::Up {
                break Err(EnableError::Detector(state));
            }
            if !armed || alarm.try_expired() {
                alarm.clear_interrupt();
                barrier();
                line.unpend();
                armed = alarm.try_arm(timer.now_32() + 10.millis()).is_ok();
                if !armed {
                    continue;
                }
            }
            rp1_rt::wait_for_event();
        }
    });
    alarm.disable_interrupt();
    alarm.cancel();
    alarm.clear_interrupt();
    barrier();
    line.unpend();
    result
}

/// Wait for proc0 to publish the shared-memory window, then attach the endpoints.
/// Sleep while the window is pending. Return immediately on [`OpenError::Reset`] or
/// [`OpenError::Attach`].
pub fn open<I, T>(
    mut init: I,
    mut try_open: impl FnMut(I) -> Result<T, OpenError<I>>,
) -> Result<T, OpenError<core::convert::Infallible>> {
    loop {
        match try_open(init) {
            Ok(endpoints) => return Ok(endpoints),
            Err(OpenError::Reset) => return Err(OpenError::Reset),
            Err(OpenError::Attach(error)) => return Err(OpenError::Attach(error)),
            Err(OpenError::NotReady(token)) => {
                init = token;
                rp1_rt::wait_for_event();
            }
        }
    }
}

fn enable_with(
    request: u32,
    publish: impl FnOnce() -> Result<u32, EnableError>,
) -> Result<u32, EnableError> {
    if request != 1 {
        return Err(EnableError::NotRequested);
    }
    publish()
}

/// # Safety
/// The area must come from this firmware's validated declaration. Only the proc0 request
/// handler may map and probe the reservation.
#[cfg(feature = "test-hooks")]
pub unsafe fn map_probe(pcie: &mut Pcie, area: ShmArea) -> Result<u32, EnableError> {
    probe_with(read_link(link::SHM_REQUEST), || {
        unsafe { pcie.__map_shm_for_probe(area.phys, area.size) }?;
        Ok(area.size)
    })
}

#[cfg(any(test, feature = "test-hooks"))]
fn probe_with(
    request: u32,
    map: impl FnOnce() -> Result<u32, EnableError>,
) -> Result<u32, EnableError> {
    if request != 2 {
        return Err(EnableError::NotRequested);
    }
    map()
}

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

fn initialize(size: u32, sram_ranges: &[(u16, u16)], digest: &[u8; 32]) -> u32 {
    const BASE: usize = SHM_WINDOW as usize;
    let previous = if read(BASE) == u32::from_le_bytes(*b"RP1S")
        && read(BASE + 4) == u32::from_le_bytes(*b"HM\0\0")
    {
        read(BASE + 12)
    } else {
        0
    };
    // Section A mapped the reservation and this transaction exclusively owns initialization.
    let mut header = unsafe { HeaderInit::begin(BASE as *mut u8, previous) };
    // This is a Device aperture. The fill must use aligned volatile words.
    for offset in (HEADER_SIZE..size as usize).step_by(4) {
        write(BASE + offset, 0);
    }
    for &(start, len) in sram_ranges {
        let start = LINK_START as usize + usize::from(start);
        for offset in (0..usize::from(len)).step_by(4) {
            write(start + offset, 0);
        }
    }
    header.write(digest, sram_ranges.len() as u32, read(TIMER_RAWL));
    unsafe { flush_mapped_window() };
    let generation = header.publish();
    unsafe { flush_mapped_window() };
    generation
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
        link::SHM_WINDOW_LOST => return Err(OpenError::Reset),
        link::SHM_READY => {}
        _ => return Err(OpenError::Attach(Error::Invalid)),
    }
    barrier();
    let endpoints = attach().map_err(OpenError::Attach)?;
    match status() {
        link::SHM_READY => Ok(endpoints),
        link::SHM_WINDOW_LOST => Err(OpenError::Reset),
        _ => Err(OpenError::Attach(Error::Invalid)),
    }
}

/// Use the core-local one-shot while waiting for proc0's retained startup result.
pub fn open_until<I, T>(
    init: I,
    context: &mut WaitContext<'_>,
    end: Deadline,
    try_open: impl FnMut(I) -> Result<T, OpenError<I>>,
) -> Result<T, OpenUntilError> {
    context
        .wait_until(end, startup_open_probe(init, try_open))
        .map_err(OpenUntilError::Wait)?
}

/// Wait for proc0 to publish the startup result, even if Linux starts late.
pub fn open_v3<I, T>(
    init: I,
    try_open: impl FnMut(I) -> Result<T, OpenError<I>>,
) -> Result<T, OpenUntilError> {
    ThreadGuard::new().map_err(|error| OpenUntilError::Wait(error.into()))?;
    let mut probe = startup_open_probe(init, try_open);
    wait_for_startup(
        || {
            probe().or_else(|| {
                rp1_rt::status::terminal(0).map(|terminal| {
                    Err(OpenUntilError::Proc0Down {
                        state: terminal.state,
                        reason: terminal.reason,
                    })
                })
            })
        },
        rp1_rt::wait_for_event,
    )
}

fn startup_open_probe<I, T>(
    init: I,
    mut try_open: impl FnMut(I) -> Result<T, OpenError<I>>,
) -> impl FnMut() -> Option<Result<T, OpenUntilError>> {
    let mut init = Some(init);
    move || match try_open(init.take().unwrap()) {
        Err(OpenError::NotReady(token)) => {
            init = Some(token);
            None
        }
        Err(OpenError::Reset) => Some(Err(OpenUntilError::Open(OpenError::Reset))),
        Err(OpenError::Attach(error)) => Some(Err(startup_open_error(error, read_status))),
        Ok(endpoints) => Some(Ok(endpoints)),
    }
}

fn startup_open_error(error: Error, status: impl FnOnce() -> u32) -> OpenUntilError {
    if error == Error::Invalid {
        let status = status();
        if status == link::SHM_WINDOW_LOST {
            return OpenUntilError::Open(OpenError::Reset);
        }
        if let Some(rejected) = StartupError::from_status(status) {
            return OpenUntilError::Rejected(rejected);
        }
    }
    OpenUntilError::Open(OpenError::Attach(error))
}

pub(crate) fn read_status() -> u32 {
    read_link(link::SHM_STATUS)
}

/// Attach the RP1 -> Linux ring `r`, with a copy of its writer's notifier. Inlined, so
/// the region's constants fold into `try_open` instead of being stored in the image.
///
/// # Safety
/// Generated `try_open` only, once per region, while the window is Ready: the region comes
/// from this firmware's validated declaration and its notifier's resource was made.
#[inline(always)]
pub unsafe fn ring_tx<T: Message, N: Notify + crate::notify::sealed::Claim>(
    r: ShmRegion<'_>,
) -> Result<RingTx<T, N>, Error> {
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
    Ok(RingTx::new(ring, N::claim(Token(()))))
}

/// Attach the Linux -> RP1 ring `r` and make it notifiable ([`RingRx`]).
///
/// # Safety
/// As [`ring_tx`].
#[inline(always)]
pub unsafe fn ring_rx<T: Message, W: Wake + crate::notify::sealed::Claim>(
    r: ShmRegion<'_>,
) -> Result<RingRx<T, W>, Error> {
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
    Ok(RingRx::open(ring, W::claim(Token(()))))
}

/// Assemble the two attached rings of a channel.
pub fn channel<Tx: Message, Rx: Message, N: Notify, W: Wake>(
    tx: RingTx<Tx, N>,
    rx: RingRx<Rx, W>,
) -> Channel<Tx, Rx, N, W> {
    Channel { tx, rx }
}

/// Assemble the two attached rings of an RPC.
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

use rp1_proto::wake::{BootEpoch, Request, Session, SessionError, StartupError, mailbox};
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
pub unsafe fn enable_v3<P: LinePriority>(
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
    let request = match context.wait_until(end, || {
        startup_request(read_link, boot, offered, layout.required_caps)
    }) {
        Ok(request) => request,
        Err(rp1_hal::timer::Error::Timeout) => {
            return commit_v3(pcie, 0, Err(StartupError::Timeout), end, notify);
        }
        Err(error) => return Err(StartupEnableError::Wait(error)),
    };
    finish_v3(pcie, layout, boot, request, end, notify)
}

/// Wait by IRQ for Linux to request startup, then bound the window transaction.
///
/// # Safety
/// Same declaration and ownership requirements as [`enable_v3`].
pub unsafe fn enable_v3_on_request<P: LinePriority>(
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
    let (request, end) = startup_on_request(
        || startup_request(read_link, boot, offered, layout.required_caps),
        rp1_rt::wait_for_event,
        || Deadline::after(timeout),
    )?;
    finish_v3(pcie, layout, boot, request, end, notify)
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

type StartupRequest = Result<(Request, u32), StartupEnableError>;

fn startup_on_request(
    probe: impl FnMut() -> Option<StartupRequest>,
    sleep: impl FnMut(),
    deadline: impl FnOnce() -> Result<Deadline, rp1_hal::timer::Error>,
) -> Result<(StartupRequest, Deadline), StartupEnableError> {
    let request = wait_for_startup(probe, sleep);
    match request {
        Err(error @ StartupEnableError::Window(_)) => Err(error),
        _ => Ok((request, deadline().map_err(StartupEnableError::Wait)?)),
    }
}

fn finish_v3(
    pcie: &mut Pcie,
    layout: StartupLayout<'_>,
    boot: BootEpoch,
    request: StartupRequest,
    end: Deadline,
    notify: impl FnOnce(),
) -> Result<u32, StartupEnableError> {
    let (seq, result) = match request {
        Ok((request, caps)) => (request.seq, unsafe {
            initialize_v3(pcie, layout, boot, caps, end)
        }),
        Err(StartupEnableError::Rejected(error)) => (read_link(mailbox::REQUEST_SEQ), Err(error)),
        Err(error) => return Err(error),
    };
    commit_v3(pcie, seq, result, end, notify)
}

fn commit_v3(
    pcie: &mut Pcie,
    seq: u32,
    result: Result<(u32, u32), StartupError>,
    end: Deadline,
    notify: impl FnOnce(),
) -> Result<u32, StartupEnableError> {
    let result = unsafe { pcie.__commit_startup(seq, result, end) };
    if matches!(result, Ok(_) | Err(StartupEnableError::Rejected(_))) {
        notify();
    }
    result
}

fn startup_request(
    read: impl Fn(usize) -> u32,
    boot: BootEpoch,
    offered: u32,
    required: u32,
) -> Option<Result<(Request, u32), StartupEnableError>> {
    match PcieState::from_word(read(rp1_proto::status::PLAT_PCIE)) {
        PcieState::Up => {}
        state => return Some(Err(EnableError::Detector(state).into())),
    }
    match read(link::SHM_STATUS) {
        0 => {}
        link::SHM_WINDOW_LOST => return Some(Err(EnableError::WindowLost.into())),
        _ => return Some(Err(EnableError::Pinned.into())),
    }
    let opcode = read(link::SHM_REQUEST);
    if opcode == 0 {
        return None;
    }
    barrier();
    let epoch = read(mailbox::REQUEST_EPOCH);
    if epoch != boot.word() {
        return None;
    }
    // A replacement of a retained request commits its fields with REQUEST_EPOCH.
    barrier();
    let request = Request {
        epoch,
        seq: read(mailbox::REQUEST_SEQ),
        required_caps: read(mailbox::REQUIRED_CAPS),
    };
    let result = request
        .accept(opcode, boot.word(), offered)
        .map_err(|error| {
            StartupEnableError::Rejected(match error {
                SessionError::Unsupported => StartupError::Unsupported,
                _ => StartupError::InvalidRequest,
            })
        });
    Some(result.and_then(|caps| {
        if caps & required != required {
            return Err(StartupEnableError::Rejected(StartupError::Unsupported));
        }
        Ok((request, caps))
    }))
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

unsafe fn initialize_v3(
    pcie: &mut Pcie,
    StartupLayout {
        area,
        regions,
        digest,
        ..
    }: StartupLayout<'_>,
    boot: BootEpoch,
    caps: u32,
    end: Deadline,
) -> Result<(u32, u32), StartupError> {
    let expired = || Timer::new().now() >= end.instant();
    let gate = || check_initialization(rp1_hal::platform::__startup_window_live(), expired);
    gate()?;
    unsafe { pcie.__map_startup_window(area.phys, area.size) }
        .map_err(|_| StartupError::Initialization)?;
    gate()?;
    let base = SHM_WINDOW as usize;
    let header = unsafe { HeaderInit::begin_v2(base as *mut u8, boot) }
        .map_err(|_| StartupError::Initialization)?;
    // IRQ53 stays unmasked during the fill. Its state bounds reset detection to
    // one chunk without reading PCIe registers between bursts of posted writes.
    let check_chunk =
        || check_initialization(rp1_hal::platform::pcie_state() == PcieState::Up, expired);
    clear_startup_storage(base, LINK_START as usize, regions, check_chunk)?;
    gate()?;
    // Complete the fill before publishing the DDR header's even generation.
    unsafe { flush_mapped_window() };
    gate()?;
    let session = unsafe {
        header.publish_v2(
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
/// As for [`ring_tx`]. Called only for the v3 IRQ owner's ring.
#[inline(always)]
pub unsafe fn ring_tx_v3<T: Message>(
    r: ShmRegion<'_>,
    rpc: bool,
) -> Result<RingTx<T, crate::notify::TicketIrq>, Error> {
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
    let notify = unsafe { crate::notify::TicketIrq::attach(ddr(r), sram(r), credit_wake(r, rpc)) }?;
    Ok(RingTx::new(ring, notify))
}

/// # Safety
/// As for [`ring_rx`]. The doorbell belongs to the declared v3 reader.
#[inline(always)]
pub unsafe fn ring_rx_v3<T: Message, const PIN: u8, const CORE: u8>(
    r: ShmRegion<'_>,
    rpc: bool,
    direct_irq_rpc: bool,
) -> Result<RingRx<T, crate::notify::TicketDoorbell<PIN, CORE>>, Error> {
    let direct =
        direct_irq_rpc && read_link(mailbox::ACCEPTED_CAPS) & rp1_proto::wake::RPC_REPLY_WAKE != 0;
    let ring = unsafe {
        shm::RingRx::attach_ticketed(
            sram(r),
            r.sram_len as usize,
            ddr(r),
            r.ddr_len as usize,
            r.depth,
            overflow(r),
        )
    }?;
    let wake = unsafe {
        crate::notify::TicketDoorbell::attach(sram(r), ddr(r), direct, credit_wake(r, rpc))
    }?;
    Ok(RingRx::open(ring, wake))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_runs_only_for_request_1() {
        for request in [0, 2, 3] {
            assert_eq!(
                enable_with(request, || panic!("publish without request 1")),
                Err(EnableError::NotRequested)
            );
        }
        assert_eq!(enable_with(1, || Ok(7)), Ok(7));
        assert_eq!(
            enable_with(1, || Err(EnableError::Pinned)),
            Err(EnableError::Pinned)
        );
    }

    #[test]
    fn probe_maps_only_for_request_2() {
        for request in [0, 1, 3] {
            assert_eq!(
                probe_with(request, || panic!("map without request 2")),
                Err(EnableError::NotRequested)
            );
        }
        assert_eq!(probe_with(2, || Ok(0x40_0000)), Ok(0x40_0000));
    }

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
            Err(OpenError::Reset)
        ));
        assert!(matches!(
            open_with((), || 2, attach),
            Err(OpenError::Attach(Error::Invalid))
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
        assert!(matches!(result, Err(OpenError::Reset)));
        assert!(matches!(
            open_with((), || link::SHM_READY, || Err::<(), _>(Error::Mismatch)),
            Err(OpenError::Attach(Error::Mismatch))
        ));
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;
    use rp1_proto::{
        status,
        wake::{CREDIT_WAKE, IRQ_STARTUP_CAPS, LATCHED_WAKE, STARTUP_WAKE},
    };

    const REQUIRED: u32 = LATCHED_WAKE | STARTUP_WAKE;

    #[test]
    fn late_request_gets_the_full_transaction_timeout() {
        use core::cell::Cell;
        use rp1_hal::timer::Instant;

        let boot = BootEpoch::new(2).unwrap();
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
                                3
                            } else {
                                0
                            }
                        }
                        mailbox::REQUEST_EPOCH => boot.word(),
                        mailbox::REQUEST_SEQ => 1,
                        mailbox::REQUIRED_CAPS => offered,
                        _ => unreachable!(),
                    },
                    boot,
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
        assert_eq!(request.unwrap().0.seq, 1);
        assert_eq!(end.instant().ticks(), request_at + timeout);
    }

    #[test]
    fn proc1_retains_its_token_until_proc0_publishes() {
        use core::cell::Cell;

        let wakes = Cell::new(0);
        let token = &mut 42;
        let attached = wait_for_startup(
            startup_open_probe(token, |token| {
                if wakes.get() == 3 {
                    Ok(token)
                } else {
                    Err(OpenError::NotReady(token))
                }
            }),
            || wakes.set(wakes.get() + 1),
        )
        .unwrap();
        assert_eq!((*attached, wakes.get()), (42, 3));
    }

    #[test]
    fn startup_admits_a_preexisting_request_once_and_rejects_bad_requests() {
        let boot = BootEpoch::new(2).unwrap();
        let offered = IRQ_STARTUP_CAPS;
        let req = |opcode, epoch, seq, caps, status_word| {
            startup_request(
                |offset| match offset {
                    status::PLAT_PCIE => status::PLAT_PCIE_UP,
                    link::SHM_STATUS => status_word,
                    link::SHM_REQUEST => opcode,
                    mailbox::REQUEST_EPOCH => epoch,
                    mailbox::REQUEST_SEQ => seq,
                    mailbox::REQUIRED_CAPS => caps,
                    _ => unreachable!(),
                },
                boot,
                offered,
                REQUIRED,
            )
        };
        assert_eq!(req(0, 0, 0, 0, 0), None);
        let decide = |opcode, epoch, seq, caps| req(opcode, epoch, seq, caps, 0).unwrap();
        assert_eq!(
            decide(3, 2, 1, offered),
            Ok((
                Request {
                    epoch: 2,
                    seq: 1,
                    required_caps: offered
                },
                offered
            ))
        );
        for (opcode, epoch, seq, caps, error) in [
            (1, 2, 1, offered, StartupError::Unsupported),
            (2, 2, 1, offered, StartupError::Unsupported),
            (3, 2, 0, offered, StartupError::InvalidRequest),
            (3, 2, 1, offered | 4, StartupError::Unsupported),
            (3, 2, 1, offered & !2, StartupError::Unsupported),
        ] {
            assert_eq!(
                decide(opcode, epoch, seq, caps),
                Err(StartupEnableError::Rejected(error))
            );
        }
        assert_eq!(
            req(3, 2, 1, offered, link::SHM_READY),
            Some(Err(EnableError::Pinned.into()))
        );
        assert_eq!(
            req(3, 2, 1, offered, link::SHM_WINDOW_LOST),
            Some(Err(EnableError::WindowLost.into())),
        );
    }

    #[test]
    fn startup_rejects_a_request_omitting_required_credit_wake() {
        let boot = BootEpoch::new(2).unwrap();
        let read_request = |caps| {
            startup_request(
                |offset| match offset {
                    status::PLAT_PCIE => status::PLAT_PCIE_UP,
                    link::SHM_STATUS => 0,
                    link::SHM_REQUEST => mailbox::REQUEST_OPCODE,
                    mailbox::REQUEST_EPOCH => boot.word(),
                    mailbox::REQUEST_SEQ => mailbox::FIRST_REQUEST,
                    mailbox::REQUIRED_CAPS => caps,
                    _ => unreachable!(),
                },
                boot,
                IRQ_STARTUP_CAPS | CREDIT_WAKE,
                REQUIRED | CREDIT_WAKE,
            )
        };
        assert_eq!(
            read_request(IRQ_STARTUP_CAPS),
            Some(Err(StartupEnableError::Rejected(StartupError::Unsupported)))
        );
        assert!(matches!(read_request(REQUIRED | CREDIT_WAKE), Some(Ok(_))));
    }

    #[test]
    fn stale_request_stays_pending_until_replaced_for_this_boot() {
        let boot = BootEpoch::new(4).unwrap();
        let read_request = |epoch| {
            startup_request(
                |offset| match offset {
                    status::PLAT_PCIE => status::PLAT_PCIE_UP,
                    link::SHM_STATUS => 0,
                    link::SHM_REQUEST => mailbox::REQUEST_OPCODE,
                    mailbox::REQUEST_EPOCH => epoch,
                    mailbox::REQUEST_SEQ if epoch == 4 => mailbox::FIRST_REQUEST,
                    mailbox::REQUIRED_CAPS if epoch == 4 => IRQ_STARTUP_CAPS,
                    _ => panic!("read fields before acquiring the current epoch"),
                },
                boot,
                IRQ_STARTUP_CAPS,
                REQUIRED,
            )
        };
        assert_eq!(read_request(2), None);
        assert_eq!(
            read_request(4),
            Some(Ok((
                Request {
                    epoch: 4,
                    seq: mailbox::FIRST_REQUEST,
                    required_caps: IRQ_STARTUP_CAPS,
                },
                IRQ_STARTUP_CAPS,
            )))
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
        let sram_end = 64 + sram_len / size_of::<u32>();
        let mut ddr = std::vec![1u32; 5 * PAGE_WORDS];
        let mut sram = std::vec![1u32; sram_end + 1];
        let first = ShmRegion {
            kind: ShmKind::RingToRp1,
            core: 2,
            notify_irq: true,
            overwrite: false,
            ddr_offset: HEADER_REGION_SIZE as u32,
            ddr_len: HEADER_REGION_SIZE as u32,
            sram_offset: 0x100,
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
        assert!(sram[..64].iter().all(|&word| word == 1));
        assert!(sram[64..sram_end].iter().all(|&word| word == 0));
        assert_eq!(sram[sram_end], 1);
    }

    #[test]
    fn proc1_distinguishes_rejection_from_an_invalid_layout() {
        for (status, expected) in [
            (0x11, StartupError::Unsupported),
            (0x12, StartupError::StaleRequest),
            (0x13, StartupError::InvalidRequest),
            (0x14, StartupError::Timeout),
            (0x15, StartupError::Initialization),
        ] {
            let Err(OpenError::Attach(error)) = open_with((), || status, || Ok(())) else {
                panic!("unexpected attachment result");
            };
            assert!(matches!(
                startup_open_error(error, || status),
                OpenUntilError::Rejected(error) if error == expected
            ));
        }
        assert!(matches!(
            startup_open_error(Error::Invalid, || link::SHM_READY),
            OpenUntilError::Open(OpenError::Attach(Error::Invalid))
        ));
        assert!(matches!(
            startup_open_error(Error::Invalid, || link::SHM_WINDOW_LOST),
            OpenUntilError::Open(OpenError::Reset)
        ));
    }
}
