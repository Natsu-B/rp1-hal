//! The hardware side of the gate: its words in shared SRAM, the pins' registers, PRIMASK, the
//! clock, and the per-core state of the monitor and the backstop.
use super::{Outputs, Table};
use core::{mem::MaybeUninit, ptr::addr_of_mut, sync::atomic::AtomicU32};
use rp1_proto::safety::{gate, lease};

/// The words of [`WORDS`]. `State` is the core's status word in the link page instead.
#[derive(Clone, Copy)]
pub(super) enum Word {
    Latch(usize),
    Acked(usize),
    Permit,
    Prep,
    MonBeat,
    Prepared,
    LocalArm,
    /// The owner's last [`beat`], TIMER µs (low 32 bits).
    Progress,
    /// What the monitor publishes ([`lease::Word`] without `Lease`).
    SafeState,
    TripArm,
    TripReason,
    TripAtLow,
    TripAtHigh,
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
            Self::SafeState => 10,
            Self::TripArm => 11,
            Self::TripReason => 12,
            Self::TripAtLow => 13,
            Self::TripAtHigh => 14,
        }
    }
}
const WORD_COUNT: usize = 15;

/// The gate's words, one writer context each (design §3.6). RP1-internal: not on the wire.
pub(super) struct Words([AtomicU32; WORD_COUNT]);
// Plain loads and stores only.
unsafe impl rp1_proto::SharedSafe for Words {}

#[rp1_rt::resident(shared)]
pub(super) static WORDS: Words = Words([const { AtomicU32::new(0) }; WORD_COUNT]);

#[cfg(test)]
impl Words {
    pub(super) fn clear_for_test(&self) {
        for word in &self.0 {
            word.store(0, core::sync::atomic::Ordering::Relaxed);
        }
    }
}

// Volatile accesses keep program order with the register accesses around them.
#[inline(always)]
pub(super) fn load(word: Word) -> u32 {
    unsafe { WORDS.0[word.index()].as_ptr().read_volatile() }
}
#[inline(always)]
pub(super) fn store(word: Word, value: u32) {
    unsafe { WORDS.0[word.index()].as_ptr().write_volatile(value) }
}

/// The status word of `core` in the link page.
#[inline(always)]
fn state_address(core: usize) -> usize {
    let [proc0, proc1] = rp1_proto::status::BLOCKS;
    let block = if core == 0 { proc0 } else { proc1 };
    rp1_proto::LINK_START as usize + block + rp1_proto::status::STATE
}

/// One core's access to the gate.
pub(super) struct HwIo;
impl HwIo {
    pub(super) fn store_word(&mut self, word: Word, value: u32) {
        store(word, value);
    }
}
impl gate::Io for HwIo {
    #[inline(always)]
    fn load(&mut self, word: gate::Word) -> u32 {
        match gate_word(word) {
            Ok(word) => load(word),
            Err(core) => crate::read(state_address(core)),
        }
    }
    #[inline(always)]
    fn store(&mut self, word: gate::Word, value: u32) {
        match gate_word(word) {
            Ok(word) => store(word, value),
            Err(core) => crate::write_relaxed(state_address(core), value),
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

/// A gate word in [`WORDS`], or `Err(core)` for a core's status word.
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

/// The monitor's access: the gate's, plus its health input and published words.
pub(super) struct MonitorHw {
    table: &'static Table,
    /// The monitor was Armed when the tick began: the pins must read as released.
    armed: bool,
    #[cfg(feature = "test-hooks")]
    release: super::lab::Release,
}
impl MonitorHw {
    #[inline(always)]
    pub(super) fn new(table: &'static Table, armed: bool) -> Self {
        Self {
            table,
            armed,
            #[cfg(feature = "test-hooks")]
            release: super::lab::Release::new(),
        }
    }
    /// The lab's count of the release's accesses; nothing without `test-hooks`.
    #[inline(always)]
    fn accessed(&mut self) {
        #[cfg(feature = "test-hooks")]
        self.release.access();
    }
}
impl gate::Io for MonitorHw {
    #[inline(always)]
    fn load(&mut self, word: gate::Word) -> u32 {
        let value = HwIo.load(word);
        self.accessed();
        value
    }
    #[inline(always)]
    fn store(&mut self, word: gate::Word, value: u32) {
        HwIo.store(word, value);
        self.accessed();
    }
    #[inline(always)]
    fn write_reg(&mut self, addr: u32, value: u32) {
        HwIo.write_reg(addr, value);
        self.accessed();
    }
    #[inline(always)]
    fn read_reg(&mut self, addr: u32) -> u32 {
        let value = HwIo.read_reg(addr);
        self.accessed();
        value
    }
    #[inline(always)]
    fn dsb(&mut self) {
        HwIo.dsb();
        self.accessed();
    }
    // The monitor masks only in a release (m2..m4).
    #[inline(always)]
    fn mask(&mut self) -> bool {
        let was = HwIo.mask();
        #[cfg(feature = "test-hooks")]
        self.release.begin();
        was
    }
    #[inline(always)]
    fn unmask(&mut self, was: bool) {
        #[cfg(feature = "test-hooks")]
        self.release.end();
        HwIo.unmask(was);
    }
}
impl gate::MonitorIo for MonitorHw {
    #[inline(always)]
    fn lease(&mut self) -> u32 {
        // No lease: `Timing::lease` is 0 and the watcher reads `LOCAL_ARM` instead.
        0
    }
    #[inline(always)]
    fn publish(&mut self, word: lease::Word, value: u32) {
        let word = match word {
            // Linux's word; the watcher never stores it.
            lease::Word::Lease => return,
            lease::Word::SafeState => Word::SafeState,
            lease::Word::TripArm => Word::TripArm,
            lease::Word::TripReason => Word::TripReason,
            lease::Word::TripAtLow => Word::TripAtLow,
            lease::Word::TripAtHigh => Word::TripAtHigh,
        };
        store(word, value);
    }
    #[inline(always)]
    fn healthy(&mut self) -> bool {
        progressing(self.table) && audit(&self.table.pins, self.armed)
    }
}

/// The owner's last beat is at most P old.
#[inline(always)]
fn progressing(table: &Table) -> bool {
    let now = crate::read(crate::TIMER_RAWL);
    now.wrapping_sub(load(Word::Progress)) <= table.progress_us
}

/// The pin audit (design §5.6): every pin's CTRL and PAD read back as the gate wrote them, the
/// RUN words when the outputs are released, the SAFE words otherwise. It catches a write by
/// anyone else, and a FORCE that landed after a release ("Armed with the pins forced").
#[inline(always)]
pub(super) fn audit(pins: &gate::Pins, released: bool) -> bool {
    let matches = |pin: gate::SafePin| {
        let ctrl = if released {
            pin.run_ctrl()
        } else {
            pin.safe_ctrl()
        };
        crate::read(pin.ctrl() as usize) == ctrl
            && crate::read(pin.pad_addr() as usize) == pin.safe_pad()
    };
    matches(pins.enable) && pins.outputs.iter().all(|&pin| matches(pin))
}

/// The owner's access: the gate's, plus its outputs and clock.
pub(super) struct Owned<'a, T> {
    outputs: &'a mut T,
}
impl<'a, T> Owned<'a, T> {
    pub(super) fn new(outputs: &'a mut T) -> Self {
        Self { outputs }
    }
}
impl<T> gate::Io for Owned<'_, T> {
    fn load(&mut self, word: gate::Word) -> u32 {
        HwIo.load(word)
    }
    fn store(&mut self, word: gate::Word, value: u32) {
        HwIo.store(word, value);
    }
    fn write_reg(&mut self, addr: u32, value: u32) {
        HwIo.write_reg(addr, value);
    }
    fn read_reg(&mut self, addr: u32) -> u32 {
        HwIo.read_reg(addr)
    }
    fn dsb(&mut self) {
        HwIo.dsb();
    }
    fn mask(&mut self) -> bool {
        HwIo.mask()
    }
    fn unmask(&mut self, was: bool) {
        HwIo.unmask(was);
    }
}
impl<T: Outputs> gate::Outputs for Owned<'_, T> {
    type Command = T::Command;
    const IDLE: T::Command = T::IDLE;
    fn apply(&mut self, command: T::Command) {
        self.outputs.apply(command);
    }
    fn now(&mut self) -> u64 {
        now_us()
    }
    fn settle(&self) -> u64 {
        u64::from(self.outputs.settle().ticks())
    }
}

/// The owner's progress beat.
pub(super) fn beat() {
    store(Word::Progress, crate::read(crate::TIMER_RAWL));
}

pub(super) fn published_state() -> lease::SafeState {
    lease::SafeState::from_word(load(Word::SafeState)).unwrap_or(lease::SafeState {
        arm: 0,
        state: lease::State::Off,
    })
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

// Per-core state in the core's own DSRAM (`.bss`), written before the core's SysTick starts and
// then only by that SysTick.
#[rp1_rt::resident]
static mut WATCHER: MaybeUninit<lease::Watcher> = MaybeUninit::uninit();
#[rp1_rt::resident]
static mut BACKSTOP: MaybeUninit<gate::Backstop> = MaybeUninit::uninit();

/// # Safety
/// The monitor core, before its SysTick starts.
pub(super) unsafe fn init_watcher() {
    unsafe { (*addr_of_mut!(WATCHER)).write(lease::Watcher::new()) };
}
/// # Safety
/// The monitor core's SysTick, after [`init_watcher`].
#[inline(always)]
pub(super) unsafe fn watcher() -> &'static mut lease::Watcher {
    unsafe { (*addr_of_mut!(WATCHER)).assume_init_mut() }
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

const IO_BANK0_RESET_CLEAR: usize = 0x4001_7004;
const IO_BANK0_RESET: u32 = 1 << 19;
const RIO_OUT_SET: usize = 0x400e_2000;
const RIO_OUT_CLEAR: usize = 0x400e_3000;
const RIO_OE_SET: usize = 0x400e_2004;

/// Prepare EN's RIO level and output enable. Neither reaches the pin before a release: CTRL is
/// the SAFE word (FORCE follows) or not yet RIO.
pub(super) fn enable_through_rio(gpio: u8, high: bool) {
    crate::write(IO_BANK0_RESET_CLEAR, IO_BANK0_RESET);
    crate::write(if high { RIO_OUT_SET } else { RIO_OUT_CLEAR }, 1 << gpio);
    crate::write(RIO_OE_SET, 1 << gpio);
}

/// The only clk_sys rate v0.1 accepts.
const SYS_HZ: u32 = 200_000_000;

/// Start this core's SysTick with period S. IO_BANK0 leaves reset first, so the first tick's
/// FORCE lands.
pub(super) fn start_systick(period_us: u32) {
    crate::write(IO_BANK0_RESET_CLEAR, IO_BANK0_RESET);
    // rp1-build checks that S is a whole number of cycles within 24 bits.
    let _ = crate::systick::start_at(SYS_HZ, fugit::MicrosDurationU32::from_ticks(period_us));
}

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
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    pub(super) fn mask() -> bool {
        false
    }
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    pub(super) fn unmask(_was: bool) {}
}
