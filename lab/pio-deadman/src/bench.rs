//! The fixture: the dead-man SM on GPIO13, a PIO sampler on GPIO23, proc1's SysTick, the raw
//! pad and GPIO words of the planned FORCE and RELEASE, and the bounds the rows are judged by.
use rp1_hal::{
    clocks::Clocks,
    gpio::{PadConfig, Pull},
    pio::{
        Buffers, DeadMan, DeadManProgram, InstalledProgram, PIOBuilder, Pins, PioPin, Program,
        Running, Rx, StateMachine, UninitStateMachine, dead_man_bound, dead_man_token, pio_asm,
    },
    timer::Timer,
};

pub const CLK_SYS_HZ: u32 = 200_000_000;
/// The dead-man timeout of every row. The token is `floor((20 µs · f − 48) / 3)`.
pub const TIMEOUT_US: u32 = 20;
pub const TOKEN: u32 = match dead_man_token(TIMEOUT_US, CLK_SYS_HZ) {
    Some(token) => token,
    None => panic!("timeout below 51 cycles"),
};
/// Interpreter bounds in SM cycles from the last push, with 1 and 8 words queued.
pub const BOUND1: u32 = dead_man_bound(TOKEN, 1) as u32;
pub const BOUND8: u32 = dead_man_bound(TOKEN, 8) as u32;
/// Coarse sanity gates on how far a CPU-timed latency may exceed the interpreter, decided before
/// data. The excess itself is the reported result; a gate only catches a broken
/// measurement. Each is 2 × (APB accesses × 50 + instructions × 7 + synchroniser stages +
/// SysTick reads × 2) cycles over the measured interval, the poll counted twice (the fall may
/// land just after a sample).
/// Last push (TRIP, PRIMASK, OVERRUN): `feed()` 3 APB + 15 instructions, 2 polls of 1 APB +
/// 8 instructions, 4 final instructions, 5 synchroniser stages, 2 SysTick reads:
/// 2 × (5 × 50 + 35 × 7 + 5 + 4) = 1008.
pub const GATE_PUSH: u32 = 1008;
/// Re-arm under FORCE (REARM): the `rearm()` call 5 APB + 40 instructions, 4 instructions after
/// it, 2 polls of 2 APB + 12 instructions, 2 synchroniser stages, 2 SysTick reads:
/// 2 × (9 × 50 + 68 × 7 + 2 + 4) = 1864.
pub const GATE_LATCH: u32 = 1864;
/// STATUS_N restored (CONTROL_N0): `set_status_n(1)` 3 APB + 15 instructions, then as for the
/// last push: 2 × (5 × 50 + 35 × 7 + 5 + 4) = 1008.
pub const GATE_RESTORE: u32 = 1008;
/// A SysTick read may land up to this many cycles off the store it brackets.
pub const SKEW: u32 = 4;

pub const OBS: u8 = 23;
const CTRL13: usize = 0x400d_0004 + 13 * 8;
const PAD13: usize = 0x400f_0004 + 13 * 4;
const CTRL23: usize = 0x400d_0004 + 23 * 8;
const PAD23: usize = 0x400f_0004 + 23 * 4;
const RIO_SYNC_IN: usize = 0x400e_0008;
const PAD_OD: u32 = 1 << 7;
/// PADS_BANK0 DRIVE (5:4) and SLEWFAST (0).
const PAD_DRIVE_SLEW: u32 = 3 << 4 | 1;
/// The planned FORCE word of an EN pin driven by the dead-man: PIO function, OUTOVER low (2),
/// OEOVER enable (3).
const CTRL_FORCE: u32 = 7 | 2 << 12 | 3 << 14;

const PIO: usize = 0xf000_0000;
const FLEVEL: usize = PIO + 0x0c;
const TXF0: usize = PIO + 0x14;
const IRQ: usize = PIO + 0x34;
const EXECCTRL0: usize = PIO + 0xcc + 4;
const SHIFTCTRL0: usize = PIO + 0xcc + 8;
const EXECCTRL1: usize = PIO + 0xcc + 0x20 + 4;

const SYST_CSR: *mut u32 = 0xe000_e010 as *mut u32;
const SYST_RVR: *mut u32 = 0xe000_e014 as *mut u32;
const SYST_CVR: *mut u32 = 0xe000_e018 as *mut u32;
pub const CYCLE_MASK: u32 = 0xff_ffff;
/// Cycles to wait before draining the sampler, well above its push latency.
const PULSE_SETTLE: u32 = 64;

pub fn read(address: usize) -> u32 {
    // The fixture owns these PIO, GPIO and pad registers on proc1.
    unsafe { (address as *const u32).read_volatile() }
}

pub fn write(address: usize, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value) };
    rp1_proto::barrier();
}

/// Proc1's SysTick, free-running on clk_sys without its exception.
pub fn cycles_init() {
    unsafe {
        SYST_RVR.write_volatile(CYCLE_MASK);
        SYST_CVR.write_volatile(0);
        SYST_CSR.write_volatile(0b101);
    }
}

#[inline(always)]
pub fn cycle() -> u32 {
    CYCLE_MASK - unsafe { SYST_CVR.read_volatile() }
}

#[inline(always)]
pub fn since(start: u32) -> u32 {
    cycle().wrapping_sub(start) & CYCLE_MASK
}

pub fn now_us() -> u32 {
    Timer::new().now_32().ticks()
}

/// The GPIO13/23 net as GPIO23's input synchroniser sees it.
#[inline(always)]
pub fn net_high() -> bool {
    read(RIO_SYNC_IN) & (1 << OBS) != 0
}

/// Cycles from `start` until the net reads low, or `None` after `limit`.
#[inline(always)]
pub fn until_low(start: u32, limit: u32) -> Option<u32> {
    loop {
        if !net_high() {
            return Some(since(start));
        }
        if since(start) > limit {
            return None;
        }
    }
}

/// Cycles from `start` until the net reads high, or `None` after `limit`.
#[inline(always)]
pub fn until_high(start: u32, limit: u32) -> Option<u32> {
    loop {
        if net_high() {
            return Some(since(start));
        }
        if since(start) > limit {
            return None;
        }
    }
}

/// Times each high pulse on GPIO23 in units of 2 SM cycles and pushes `!count` when it ends.
/// It samples every 2 cycles, so a high level of 2 cycles or more after the synchroniser is
/// recorded.
#[inline(never)]
pub fn sampler() -> Program<32> {
    pio_asm!(
        ".wrap_target",
        "mov x, ~null",
        "low:",
        "jmp pin high",
        "jmp low",
        "high:",
        "jmp x-- dec",
        "dec:",
        "jmp pin high",
        "mov isr, x",
        "push noblock",
        ".wrap"
    )
    .program
}

pub type Result<T = ()> = core::result::Result<T, &'static str>;

pub fn check(condition: bool, stage: &'static str) -> Result {
    condition.then_some(()).ok_or(stage)
}

pub struct Bench<'program, 'pio> {
    pub dm: DeadMan<'program, 'pio, 0>,
    pulses: Rx<1>,
    _sampler: StateMachine<'program, 'pio, 1, Running>,
    /// GPIO13's CTRL and pad words after start: the RELEASE word and the driving pad.
    pub ctrl_run: u32,
    pub pad_run: u32,
    pub forced: bool,
}

pub struct Setup {
    pub execctrl: u32,
    pub shiftctrl: u32,
    pub sampler_execctrl: u32,
    pub ctrl13: u32,
    pub pad13: u32,
    pub ctrl23: u32,
    pub pad23: u32,
}

impl<'program, 'pio> Bench<'program, 'pio> {
    pub fn start(
        dead_man: &'program DeadManProgram<'pio>,
        sampler_program: &'program InstalledProgram<'pio>,
        sm0: UninitStateMachine<0>,
        sm1: UninitStateMachine<1>,
        gpio13: PioPin<13>,
        gpio23: PioPin<23>,
        clocks: &Clocks,
    ) -> Result<(Self, Setup)> {
        check(clocks.sys().raw() == CLK_SYS_HZ, "clk_sys")?;
        let observer = PadConfig::INPUT_DEFAULT.with_pull(Pull::Up);
        let (sampler, mut pulses, _) = PIOBuilder::from_installed_program(sampler_program)
            .pins(Pins::new().input(gpio23, observer))
            .jmp_pin(OBS)
            .buffers(Buffers::OnlyRx)
            .build(sm1)
            .map_err(|_| "sampler build")?;
        let sampler = sampler.start().map_err(|_| "sampler start")?;
        // Without pulls of its own, a released GPIO13 reads high through GPIO23's pull-up.
        let output = PadConfig::OUTPUT_DEFAULT.with_pull(Pull::None);
        let dm =
            DeadMan::start(dead_man, sm0, gpio13, output, TOKEN).map_err(|_| "dead-man start")?;
        let setup = Setup {
            execctrl: read(EXECCTRL0),
            shiftctrl: read(SHIFTCTRL0),
            sampler_execctrl: read(EXECCTRL1),
            ctrl13: read(CTRL13),
            pad13: read(PAD13),
            ctrl23: read(CTRL23),
            pad23: read(PAD23),
        };
        while pulses.read().is_some() {}
        let bench = Self {
            dm,
            pulses,
            _sampler: sampler,
            ctrl_run: setup.ctrl13,
            pad_run: setup.pad13,
            forced: false,
        };
        Ok((bench, setup))
    }

    /// The planned FORCE: whole CTRL word, then whole pad word with OD clear; CTRL read back.
    pub fn force(&mut self) -> Result {
        write(CTRL13, CTRL_FORCE);
        write(PAD13, self.pad_run);
        self.forced = true;
        check(read(CTRL13) == CTRL_FORCE, "force readback")
    }

    /// The planned RELEASE: the CTRL word of the running SM, one store.
    pub fn release(&mut self) -> Result {
        write(CTRL13, self.ctrl_run);
        self.forced = false;
        check(read(CTRL13) == self.ctrl_run, "release readback")
    }

    pub fn pins_forced(&self) -> bool {
        read(CTRL13) == CTRL_FORCE && read(PAD13) == self.pad_run
    }

    /// Isolates (`true`) or drives (`false`) GPIO13's pad, for the Hi-Z control only.
    pub fn isolate(&mut self, isolated: bool) {
        let od = if isolated { PAD_OD } else { 0 };
        write(PAD13, self.pad_run | od);
    }

    /// Lab-only: the sampler's JMP pin (EXECCTRL bits 28..24) while it runs. 23 is its own
    /// input; 13 reads the enable pad's input directly, without the 1 kΩ and GPIO23.
    pub fn set_sampler_pin(&mut self, pin: u8) {
        let execctrl = read(EXECCTRL1) & !(1 << 31);
        write(EXECCTRL1, (execctrl & !(0x1f << 24)) | u32::from(pin) << 24);
    }

    /// The sampler's JMP pin as EXECCTRL1 reads it back.
    pub fn sampler_pin(&self) -> u8 {
        ((read(EXECCTRL1) >> 24) & 0x1f) as u8
    }

    /// Lab-only: GPIO13 at 12 mA with fast slew (`true`) or back to its configured pad.
    pub fn set_en_drive(&mut self, fast: bool) {
        let pad = if fast {
            (self.pad_run & !PAD_DRIVE_SLEW) | 3 << 4 | 1
        } else {
            self.pad_run
        };
        write(PAD13, pad);
    }

    /// Lab-only: STATUS_N of the running dead-man SM, read back.
    pub fn set_status_n(&mut self, n: u32) -> Result {
        let execctrl = read(EXECCTRL0) & !(1 << 31);
        write(EXECCTRL0, (execctrl & !0x3f) | n);
        check(read(EXECCTRL0) & 0x3f == n, "status readback")
    }

    pub fn execctrl(&self) -> u32 {
        read(EXECCTRL0)
    }

    /// Lab-only: a token pushed after the owner's latch check, which the HAL's feed refuses.
    pub fn push_stale(&mut self) {
        write(TXF0, TOKEN);
    }

    pub fn tx_level(&self) -> u32 {
        read(FLEVEL) & 15
    }

    pub fn latched(&self) -> bool {
        read(IRQ) & 1 != 0
    }

    /// Cycles from `start` until the SM latches, or `None` after `limit`.
    pub fn until_latched(&self, start: u32, limit: u32) -> Option<u32> {
        loop {
            if self.latched() {
                return Some(since(start));
            }
            if since(start) > limit {
                return None;
            }
        }
    }

    /// Stops feeding until the SM latches.
    pub fn wait_latched(&self) -> Result {
        self.until_latched(cycle(), 4 * BOUND8)
            .map(|_| ())
            .ok_or("no latch")
    }

    /// Discards recorded pulses.
    pub fn clear_pulses(&mut self) {
        while self.pulses.read().is_some() {}
    }

    /// Writes the widths in SM cycles of the pulses recorded since the last call into `out`.
    /// Returns how many there were; more than `out` holds are counted but not stored.
    /// Waits first for a pulse that ended just now: the sampler pushes it within 8 cycles of
    /// the fall reaching GPIO23's synchroniser.
    pub fn take_pulses(&mut self, out: &mut [u32]) -> usize {
        let start = cycle();
        while since(start) < PULSE_SETTLE {}
        let mut count = 0;
        while let Some(word) = self.pulses.read() {
            if let Some(slot) = out.get_mut(count) {
                *slot = 2 * !word;
            }
            count += 1;
        }
        count
    }
}
