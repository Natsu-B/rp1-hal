//! The hardware side of the gate: its words in shared SRAM, the pins' registers, PRIMASK, the
//! clock, and the per-core state of the monitor and the backstop.
//!
//! Every access of the gate goes through [`Hw`]: one `gate::Io` implementation, extended by the
//! context it carries (the monitor's health input, the owner's outputs).
#[cfg(test)]
extern crate std;
use super::{Outputs, Table};
use core::{
    mem::MaybeUninit,
    ptr::addr_of_mut,
    sync::atomic::{AtomicU32, Ordering, compiler_fence},
};
use rp1_proto::safety::{gate, lease};

/// The words of [`WORDS`]. A core's state is its status word in the link page instead.
#[derive(Clone, Copy)]
pub(super) enum Word {
    Latch(usize),
    Acked(usize),
    Permit,
    Prep,
    MonBeat,
    Prepared,
    LocalArm,
    /// +1 at every [`super::Safe::service`].
    Progress,
    /// +1 at every [`super::ThreadBeat::beat`].
    ThreadProgress,
    /// What the monitor publishes ([`lease::Word`] without `Lease`).
    SafeState,
    TripArm,
    TripReason,
    TripAtLow,
    TripAtHigh,
    /// The pin audit's first mismatch of the last trip ([`super::PinMismatch::word`]).
    TripPin,
    /// The code of the last trip ([`super::TripCode`] word), published with the record.
    TripCode,
    /// `count << 16 | code`: the code of a core's report number `count` (its latch after it).
    Code(usize),
}
impl Word {
    #[inline(always)]
    const fn index(self) -> usize {
        match self {
            Self::Latch(core) => core & 1,
            Self::Acked(core) => 2 + (core & 1),
            Self::Permit => 4,
            Self::Prep => 5,
            Self::MonBeat => 6,
            Self::Prepared => 7,
            Self::LocalArm => 8,
            Self::Progress => 9,
            Self::ThreadProgress => 10,
            Self::SafeState => 11,
            Self::TripArm => 12,
            Self::TripReason => 13,
            Self::TripAtLow => 14,
            Self::TripAtHigh => 15,
            Self::TripPin => 16,
            Self::TripCode => 17,
            Self::Code(core) => 18 + (core & 1),
        }
    }
}
const WORD_COUNT: usize = 20;

/// The gate's words, one writer context each (design §3.6). RP1-internal: not on the wire.
pub(super) struct Words([AtomicU32; WORD_COUNT]);
// Plain atomic loads and stores only (no read-modify-write instruction on shared SRAM).
unsafe impl rp1_proto::SharedSafe for Words {}

#[rp1_rt::resident(shared)]
pub(super) static WORDS: Words = Words([const { AtomicU32::new(0) }; WORD_COUNT]);

#[cfg(test)]
impl Words {
    pub(super) fn clear_for_test(&self) {
        for word in &self.0 {
            word.store(0, Ordering::Relaxed);
        }
    }
}

// A shared word is a plain atomic load or store. The compiler fences keep it in program order
// with the volatile register accesses around it, as the model orders them; DSB stays where the
// model has a barrier (`Io::dsb`).
#[inline(always)]
fn load_atomic(word: &AtomicU32) -> u32 {
    compiler_fence(Ordering::SeqCst);
    let value = word.load(Ordering::Relaxed);
    compiler_fence(Ordering::SeqCst);
    value
}
#[inline(always)]
fn store_atomic(word: &AtomicU32, value: u32) {
    compiler_fence(Ordering::SeqCst);
    word.store(value, Ordering::Relaxed);
    compiler_fence(Ordering::SeqCst);
}
#[inline(always)]
pub(super) fn load(word: Word) -> u32 {
    load_atomic(&WORDS.0[word.index()])
}
#[inline(always)]
pub(super) fn store(word: Word, value: u32) {
    store_atomic(&WORDS.0[word.index()], value);
    #[cfg(test)]
    interrupt::stored(word.index());
}

/// An interrupt of this core on the host: [`interrupt::pend_after`] runs a handler right after
/// a store to a word, or at the unmask if PRIMASK held it back.
#[cfg(test)]
pub(super) mod interrupt {
    extern crate std;
    use super::Word;
    use std::{boxed::Box, cell::Cell, cell::RefCell};

    type Handler = Box<dyn FnOnce()>;
    std::thread_local! {
        static MASKED: Cell<bool> = const { Cell::new(false) };
        /// The handler and the index of the word whose store makes it pending.
        static PENDING: RefCell<Option<(usize, Handler)>> = RefCell::new(None);
        static DUE: RefCell<Option<Handler>> = RefCell::new(None);
    }

    /// Run `handler` after the next store to `word`.
    pub(in crate::safety) fn pend_after(word: Word, handler: impl FnOnce() + 'static) {
        PENDING.with(|p| *p.borrow_mut() = Some((word.index(), Box::new(handler))));
    }
    pub(super) fn stored(index: usize) {
        let fired = PENDING.with(|p| {
            let mut p = p.borrow_mut();
            if p.as_ref().is_some_and(|(at, _)| *at == index) {
                p.take().map(|(_, handler)| handler)
            } else {
                None
            }
        });
        if let Some(handler) = fired {
            DUE.with(|d| *d.borrow_mut() = Some(handler));
            if !MASKED.get() {
                run_due();
            }
        }
    }
    fn run_due() {
        if let Some(handler) = DUE.with(|d| d.borrow_mut().take()) {
            handler();
        }
    }
    pub(super) fn mask() -> bool {
        MASKED.replace(true)
    }
    pub(super) fn unmask(was: bool) {
        if !was {
            MASKED.set(false);
            run_due();
        }
    }
}

/// A gate word in [`WORDS`], or `Err(core)` for a core's status word, which `rp1_rt::status`
/// stores (the same atomic word on both sides).
#[inline(always)]
fn gate_word(word: gate::Word) -> Result<Word, usize> {
    Ok(match word {
        gate::Word::Latch(core) => Word::Latch(core),
        gate::Word::Acked(core) => Word::Acked(core),
        gate::Word::Permit => Word::Permit,
        gate::Word::Prep => Word::Prep,
        gate::Word::MonBeat => Word::MonBeat,
        gate::Word::Prepared => Word::Prepared,
        gate::Word::LocalArm => Word::LocalArm,
        gate::Word::State(core) => return Err(core),
    })
}

/// One context's access to the gate: every word, register, barrier and PRIMASK access of the
/// gate's code on RP1 is one call here.
pub(super) struct Hw<R = ()>(pub(super) R);

impl<R> gate::Io for Hw<R> {
    #[inline(always)]
    fn load(&mut self, word: gate::Word) -> u32 {
        match gate_word(word) {
            Ok(word) => load(word),
            Err(core) => load_atomic(unsafe { rp1_rt::status::__state_word(core as u32) }),
        }
    }
    #[inline(always)]
    fn store(&mut self, word: gate::Word, value: u32) {
        match gate_word(word) {
            Ok(word) => store(word, value),
            Err(core) => store_atomic(unsafe { rp1_rt::status::__state_word(core as u32) }, value),
        }
    }
    #[inline(always)]
    fn write_reg(&mut self, addr: u32, value: u32) {
        crate::write_relaxed(addr as usize, value);
    }
    #[inline(always)]
    fn read_reg(&mut self, addr: u32) -> u32 {
        crate::read(addr as usize)
    }
    #[inline(always)]
    fn dsb(&mut self) {
        rp1_proto::barrier();
    }
    #[inline(always)]
    fn mask(&mut self) -> bool {
        primask::mask()
    }
    #[inline(always)]
    fn unmask(&mut self, was: bool) {
        primask::unmask(was);
    }
}

/// The owner's role: its outputs, the pins to force when an output does not read back, and the
/// first such store, for the caller.
pub(super) struct Owned<'a, T> {
    outputs: &'a mut T,
    table: &'static Table,
    pub(super) failed: Option<ReadBack>,
}
impl<'a, T> Owned<'a, T> {
    pub(super) fn new(outputs: &'a mut T, table: &'static Table) -> Self {
        Self {
            outputs,
            table,
            failed: None,
        }
    }
}
impl<T: Outputs> gate::Outputs for Hw<Owned<'_, T>> {
    type Command = T::Command;
    const IDLE: T::Command = T::IDLE;
    fn apply(&mut self, command: T::Command) {
        let Owned {
            outputs,
            table,
            failed,
        } = &mut self.0;
        // A store that does not read back is a fault of the outputs: trip at once, so the pins
        // are forced before the later outputs' stores.
        outputs.__apply(command, &mut |error| {
            if failed.is_none() {
                super::report(table, table.owner, super::TripCode::READ_BACK);
            }
            failed.get_or_insert(error);
        });
    }
    fn now(&mut self) -> u64 {
        now_us()
    }
    fn settle(&self) -> u64 {
        u64::from(self.0.outputs.__settle_us())
    }
}

/// What the monitor sees of one progress source: the beat it last saw change, and when.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Seen {
    beat: u32,
    /// The monitor's own clock, 64 bits: no wrap within a boot.
    at: u64,
}
impl Seen {
    pub(super) const fn new(now: u64) -> Self {
        Self { beat: 0, at: now }
    }
    /// `beat` must be loaded before `now` is read: a beat stored in between is newer than the
    /// snapshot and is seen at the next tick, and `now` never precedes `at`.
    #[inline(always)]
    pub(super) fn progressing(&mut self, beat: u32, now: u64, limit_us: u32) -> bool {
        if beat != self.beat {
            self.beat = beat;
            self.at = now;
        }
        now.wrapping_sub(self.at) <= u64::from(limit_us)
    }
}

/// Why the health input failed this tick, for the record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Unhealthy {
    /// clk_sys is not PLL_SYS at 200 MHz: S, the period of both SysTicks, is not S.
    Clock,
    Progress,
    Pin(super::PinMismatch),
    /// With a lease: a PCIe reset took the window away, so no client is left to feed or to
    /// cancel. A request it posted before must not release the outputs.
    Link,
}

/// The monitor's context: its health input and its record.
pub(super) struct Monitor<'a> {
    table: &'static Table,
    /// The monitor was Armed when the tick began: the pins must read as released.
    armed: bool,
    /// Linux arms and feeds, so the link counts.
    leased: bool,
    progress: &'a mut [Seen; 2],
    unhealthy: Option<Unhealthy>,
}
impl<'a> Monitor<'a> {
    #[inline(always)]
    pub(super) fn new(
        table: &'static Table,
        armed: bool,
        leased: bool,
        progress: &'a mut [Seen; 2],
    ) -> Self {
        Self {
            table,
            armed,
            leased,
            progress,
            unhealthy: None,
        }
    }
}
impl gate::MonitorIo for Hw<Monitor<'_>> {
    #[inline(always)]
    fn lease(&mut self) -> u32 {
        // Without a lease (`Timing::lease` is 0) the watcher reads `LOCAL_ARM` instead.
        load_atomic(link_word(lease::Word::Lease))
    }
    #[inline(always)]
    fn publish(&mut self, word: lease::Word, value: u32) {
        let word = match word {
            // Linux's word; the watcher never stores it.
            lease::Word::Lease => return,
            lease::Word::SafeState => Word::SafeState,
            lease::Word::TripArm => Word::TripArm,
            lease::Word::TripReason => return self.publish_reason(value),
            lease::Word::TripAtLow => Word::TripAtLow,
            lease::Word::TripAtHigh => Word::TripAtHigh,
        };
        store(word, value);
    }
    #[inline(always)]
    fn healthy(&mut self, states: [u32; 2]) -> bool {
        let monitor = &mut self.0;
        let table = monitor.table;
        // Both SysTicks count clk_sys with a reload for 200 MHz: before `platform::prepare`
        // switches clk_sys from XOSC (50 MHz) their period is 4S, so no arm is offered or
        // released until the registers show the final clock.
        if !crate::clocks::sys_on_pll_once(&mut crate::read) {
            monitor.unhealthy = Some(Unhealthy::Clock);
            return false;
        }
        if monitor.leased && window_lost() {
            monitor.unhealthy = Some(Unhealthy::Link);
            return false;
        }
        // The beats first, then the time (a beat between the two is seen next tick).
        let beat = load(Word::Progress);
        let thread = load(Word::ThreadProgress);
        let now = now_us();
        let [service, thread_seen] = &mut *monitor.progress;
        let mut progressing = service.progressing(beat, now, table.progress_us);
        if table.thread_progress {
            progressing &= thread_seen.progressing(thread, now, table.progress_us);
        }
        monitor.unhealthy = if !progressing {
            Some(Unhealthy::Progress)
        } else {
            // A core that is not running ends the arm this tick whatever the audit finds. If it
            // ended, it forced the pins itself (`gate::end`), possibly only some of them so far:
            // a pin then reads its RUN or its SAFE words, and only another word is a writer's.
            let ending = states != [rp1_proto::status::CoreState::Running.word(); 2];
            audit(&table.pins, monitor.armed, ending)
                .err()
                .map(Unhealthy::Pin)
        };
        monitor.unhealthy.is_none()
    }
}
impl Hw<Monitor<'_>> {
    /// The reason, refined: a clk_sys off its final clock is recorded as `Clock`, a failed pin
    /// audit as `PinAudit` with its first mismatch, and a trip report with the reporting core's
    /// code. Both details are stored before the reason, so that the record's readers
    /// ([`super::read_trip`]) see them with it.
    #[inline(always)]
    fn publish_reason(&mut self, reason: u32) {
        let mut reason = reason;
        let mut pin = 0;
        if reason == lease::Reason::Conditions as u32 {
            match self.0.unhealthy {
                Some(Unhealthy::Pin(mismatch)) => {
                    reason = lease::Reason::PinAudit as u32;
                    pin = mismatch.word();
                }
                Some(Unhealthy::Clock) => reason = lease::Reason::Clock as u32,
                _ => {}
            }
        }
        let code = if reason == lease::Reason::Latch as u32 {
            reported_code()
        } else {
            0
        };
        store(Word::TripPin, pin);
        store(Word::TripCode, code);
        store(Word::TripReason, reason);
    }
}

/// The PERSTn interrupt recorded that the window is gone. It stays so until RP1 is reloaded.
#[inline(always)]
fn window_lost() -> bool {
    use rp1_proto::link::{SHM_STATUS, SHM_WINDOW_LOST};
    load_atomic(unsafe { rp1_rt::status::__link_word(SHM_STATUS) }) == SHM_WINDOW_LOST
}

#[inline(always)]
fn link_word(word: lease::Word) -> &'static AtomicU32 {
    unsafe { rp1_rt::status::__link_word(word.offset()) }
}

/// Copy the monitor's state and record to the link page for Linux, at the end of every tick:
/// a stray store there lasts one period at most. The order lets `lease::read_trip` reject a
/// record that changes under it.
#[inline(always)]
pub(super) fn mirror() {
    copy(Word::TripArm, lease::Word::TripArm);
    mirror_barrier();
    copy(Word::TripReason, lease::Word::TripReason);
    copy(Word::TripAtLow, lease::Word::TripAtLow);
    copy(Word::TripAtHigh, lease::Word::TripAtHigh);
    mirror_barrier();
    copy(Word::SafeState, lease::Word::SafeState);
}
#[inline(always)]
fn copy(from: Word, to: lease::Word) {
    store_atomic(link_word(to), load(from));
    #[cfg(test)]
    MIRRORED.with_borrow_mut(|steps| steps.push(Some(to)));
}
#[inline(always)]
fn mirror_barrier() {
    rp1_proto::barrier();
    #[cfg(test)]
    MIRRORED.with_borrow_mut(|steps| steps.push(None));
}
#[cfg(test)]
std::thread_local! {
    /// The stores of [`mirror`] in order; `None` is a barrier.
    pub(super) static MIRRORED: core::cell::RefCell<std::vec::Vec<Option<lease::Word>>> =
        const { core::cell::RefCell::new(std::vec::Vec::new()) };
}

/// The code of the first core whose report the offer does not know, if the code word belongs
/// to its latest report (a backstop's stall report has none): `1 << 31 | core << 16 | code`.
#[inline(always)]
fn reported_code() -> u32 {
    for core in 0..2 {
        let latch = load(Word::Latch(core));
        if latch != load(Word::Acked(core)) {
            let code = load(Word::Code(core));
            return if code >> 16 == latch & 0xffff {
                1 << 31 | (core as u32) << 16 | (code & 0xffff)
            } else {
                0
            };
        }
    }
    0
}

/// The pin audit (design §5.6): every pin's CTRL and PAD read back as the gate wrote them, the
/// RUN words when the outputs are released, the SAFE words otherwise. It catches a write by
/// anyone else, and a FORCE that landed after a release ("Armed with the pins forced"). With
/// `ending` (a core is not running), a released pin may also read its SAFE words: a core's end
/// forces the pins. It proves the registers, not the pins' levels.
#[inline(always)]
pub(super) fn audit(
    pins: &gate::Pins,
    released: bool,
    ending: bool,
) -> Result<(), super::PinMismatch> {
    let check = |pin: gate::SafePin| {
        let ctrl = if released {
            pin.run_ctrl()
        } else {
            pin.safe_ctrl()
        };
        let mismatch = |register| super::PinMismatch {
            gpio: pin.gpio,
            register,
        };
        let word = crate::read(pin.ctrl() as usize);
        if word != ctrl && !(ending && word == pin.safe_ctrl()) {
            return Err(mismatch(super::PinRegister::Ctrl));
        }
        if crate::read(pin.pad_addr() as usize) != pin.safe_pad() {
            return Err(mismatch(super::PinRegister::Pad));
        }
        Ok(())
    };
    check(pins.enable)?;
    pins.outputs.iter().try_for_each(|&pin| check(pin))
}

/// TIMER µs, 64 bits (the high word read on both sides of the low one).
#[inline(always)]
pub(super) fn now_us() -> u64 {
    loop {
        let high = crate::read(TIMER_RAWH);
        let low = crate::read(crate::TIMER_RAWL);
        if high == crate::read(TIMER_RAWH) {
            return u64::from(high) << 32 | u64::from(low);
        }
    }
}
const TIMER_RAWH: usize = 0x400a_c024;

/// The monitor's state, in the monitor core's own DSRAM (`.bss`): written before its SysTick
/// starts and then only by that SysTick.
pub(super) struct MonitorState {
    pub(super) watcher: lease::Watcher,
    /// The service beat and the thread beat.
    pub(super) progress: [Seen; 2],
}
#[rp1_rt::resident]
static mut MONITOR: MaybeUninit<MonitorState> = MaybeUninit::uninit();
#[rp1_rt::resident]
static mut BACKSTOP: MaybeUninit<gate::Backstop> = MaybeUninit::uninit();

/// # Safety
/// The monitor core, before its SysTick starts.
pub(super) unsafe fn init_monitor() {
    let now = now_us();
    let state = MonitorState {
        watcher: lease::Watcher::new(),
        progress: [Seen::new(now); 2],
    };
    unsafe { (*addr_of_mut!(MONITOR)).write(state) };
}
/// # Safety
/// The monitor core's SysTick, after [`init_monitor`].
#[inline(always)]
pub(super) unsafe fn monitor() -> &'static mut MonitorState {
    unsafe { (*addr_of_mut!(MONITOR)).assume_init_mut() }
}
/// # Safety
/// The backstop core, before its SysTick starts.
pub(super) unsafe fn init_backstop(core: u8) {
    let backstop = gate::Backstop::new(usize::from(core), now_us());
    unsafe { (*addr_of_mut!(BACKSTOP)).write(backstop) };
}
/// # Safety
/// The backstop core's SysTick, after [`init_backstop`].
#[inline(always)]
pub(super) unsafe fn backstop() -> &'static mut gate::Backstop {
    unsafe { (*addr_of_mut!(BACKSTOP)).assume_init_mut() }
}

const RESETS_RESET1: usize = 0x4001_4004;
const RESETS_DONE1: usize = 0x4001_401c;
const IO_BANK0_RESET: u32 = 1 << 19;
const RIO_OUT: usize = 0x400e_0000;
const RIO_OE: usize = 0x400e_0004;
const SET: usize = 0x2000;
const CLR: usize = 0x3000;

/// A register did not read back as written, or a reset did not end.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReadBack {
    pub address: usize,
}

/// IO_BANK0 out of reset: the reset bit read back clear, then DONE, so that a FORCE lands.
pub(super) fn io_bank0_out_of_reset() -> Result<(), ReadBack> {
    crate::write_relaxed(RESETS_RESET1 + CLR, IO_BANK0_RESET);
    if crate::read(RESETS_RESET1) & IO_BANK0_RESET != 0 {
        return Err(ReadBack {
            address: RESETS_RESET1,
        });
    }
    crate::poll(RESETS_DONE1, IO_BANK0_RESET, IO_BANK0_RESET).map_err(|_| ReadBack {
        address: RESETS_DONE1,
    })
}

/// Set or clear `gpio`'s bit of a RIO register (OUT, OE) and read it back.
#[inline(always)]
pub(super) fn rio(register: usize, gpio: u8, high: bool) -> Result<(), ReadBack> {
    let bit = 1 << gpio;
    crate::write_relaxed(register + if high { SET } else { CLR }, bit);
    if (crate::read(register) & bit != 0) == high {
        Ok(())
    } else {
        Err(ReadBack { address: register })
    }
}
pub(super) const fn rio_out() -> usize {
    RIO_OUT
}
pub(super) const fn rio_oe() -> usize {
    RIO_OE
}

/// Start this core's SysTick with period S at clk_sys = 200 MHz, the only rate v0.1 accepts.
/// It starts before `platform::prepare`, while clk_sys may still be XOSC: the period is then 4S,
/// and the monitor offers no arm until the clock is final ([`gate::MonitorIo::healthy`]).
/// IO_BANK0 leaves reset first, so the first tick's FORCE lands. A reset that does not end, or
/// a period SysTick cannot count, is a terminal fault of this core: its end forces, and the
/// other core's monitor or backstop sees it.
pub(super) fn start_systick(period_us: u32) {
    if io_bank0_out_of_reset().is_err() {
        rp1_rt::status::stop(STOP_IO_BANK0_RESET);
    }
    let period = fugit::MicrosDurationU32::from_ticks(period_us);
    // rp1-build checks that S is a whole number of cycles within 24 bits.
    if crate::systick::start_at(crate::clocks::PLL_SYS_HZ, period).is_err() {
        rp1_rt::status::stop(STOP_SYSTICK_PERIOD);
    }
}
/// The stop code of [`start_systick`] when IO_BANK0 stays in reset.
const STOP_IO_BANK0_RESET: u32 = 0x5afe_0001;
/// The stop code of [`start_systick`] when SysTick cannot count S.
const STOP_SYSTICK_PERIOD: u32 = 0x5afe_0002;

mod primask {
    /// Set PRIMASK; whether it was set.
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    #[inline(always)]
    pub(super) fn mask() -> bool {
        let primask: u32;
        unsafe {
            core::arch::asm!("mrs {}, PRIMASK", "cpsid i", out(reg) primask, options(nostack, preserves_flags));
        }
        primask & 1 != 0
    }
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    #[inline(always)]
    pub(super) fn unmask(was: bool) {
        if !was {
            unsafe { core::arch::asm!("cpsie i", options(nostack, preserves_flags)) };
        }
    }
    #[cfg(test)]
    pub(super) use super::interrupt::{mask, unmask};
    #[cfg(not(any(test, all(target_arch = "arm", target_os = "none"))))]
    pub(super) fn mask() -> bool {
        false
    }
    #[cfg(not(any(test, all(target_arch = "arm", target_os = "none"))))]
    pub(super) fn unmask(_was: bool) {}
}
