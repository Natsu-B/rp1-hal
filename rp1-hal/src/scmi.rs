//! SCMI 2.0 server (Base + Clock protocols) for `clock.authority = "rp1"`.
//!
//! Linux sees the RP1 clocks through `arm,scmi` instead of clk-rp1. Transport: rp1-mailbox
//! channel 0 + an `arm,scmi-shmem` area at shared SRAM `0x2000_d7c0` (256 bytes, kept out of the link page by rp1-build). Same message layout as the
//! HW-proven PoC server (PoC HAL `Natsu-B/RP1-hal` `crates/rp1-hal/src/scmi_*.rs`, HW 2026-10-22).
//!
//! The table ([`RP1_CLOCKS`]) has two kinds of clock:
//!
//! - [`Kind::Fixed`]: a clock RP1 itself runs on (clk_sys, clk_slow_sys, clk_uart, the UART APB
//!   clock). The rate is fixed and the clock stays on: `CLOCK_RATE_SET` to another rate is
//!   `DENIED`, `CLOCK_CONFIG_SET` only records Linux's vote (SCMI shared-clock semantics). Nothing
//!   writes these registers; reads report the physical state and fail closed if it drifts.
//! - [`Kind::Linux`]: the generator of a block Linux owns (Ethernet, DMA, ADC, PWM, I2S, audio
//!   out). Linux's enable/disable and rate requests program the generator (CTRL.ENABLE, AUXSRC and
//!   the divider), restricted to the parents RP1 keeps running (XOSC and the PLL_SYS outputs).
//!
//! A Linux-kind clock whose block the image declares (ADC or PWM) is *held* by RP1
//! ([`Server::holding`], from [`crate::linux_blocks::LinuxBlocks::held_clocks`]): the block's
//! driver owns the generator, Linux's node is disabled by the overlay, and the server treats the
//! clock like a fixed one at whatever the generator runs (rate changes `DENIED`, enable/disable
//! only votes), so `clk_disable_unused` cannot stop it.
//!
//! [`crate::platform::Prepared::start`] starts the server on proc0's IRQ57 ([`Scmi`]).
pub(crate) mod irq;
use crate::read;

pub const BASE_PROTOCOL: u8 = 0x10;
pub const CLOCK_PROTOCOL: u8 = 0x14;
const VERSION_2_0: u32 = 0x0002_0000;

/// SCMI status codes (signed, first payload word of every response).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Status {
    Success = 0,
    NotSupported = -1,
    InvalidParameters = -2,
    Denied = -3,
    NotFound = -4,
    HardwareError = -9,
    ProtocolError = -10,
}

/// A clock source RP1 keeps running for Linux-owned generators (DOC clk-rp1 parent names).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Xosc,
    /// PLL_SYS primary, 1 GHz / 5 / 1.
    PllSys,
    /// PLL_SYS primary phase output, PLL_SYS / 2.
    PllSysPriPh,
    /// PLL_SYS secondary divider, 1 GHz / 8 (programmed by [`crate::linux_blocks`]).
    PllSysSec,
}

impl Source {
    pub const fn hz(self) -> u32 {
        match self {
            Source::Xosc => 50_000_000,
            Source::PllSys => 200_000_000,
            Source::PllSysPriPh => 100_000_000,
            Source::PllSysSec => 125_000_000,
        }
    }
}

/// CLOCK_RATE_SET rounding (SCMI flags bits 3:2; Linux `CLOCK_SET_ROUND_UP` = bit 2,
/// `CLOCK_SET_ROUND_AUTO` = bit 3). Neither bit: round down, the rate must not exceed the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Round {
    Down,
    Up,
    Nearest,
}

impl Round {
    pub const fn from_flags(flags: u32) -> Round {
        if flags & 8 != 0 {
            Round::Nearest
        } else if flags & 4 != 0 {
            Round::Up
        } else {
            Round::Down
        }
    }
}

/// A clock-generator in the CLOCKS block (CTRL, DIV_INT, DIV_FRAC, SEL at +0/+4/+8/+0xc).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Generator {
    /// Absolute address of CLK_x_CTRL.
    pub ctrl: usize,
    /// Has a fractional divider (DIV_FRAC, kept at 0).
    pub frac: bool,
    pub div_max: u32,
    pub max_hz: u32,
    /// (CTRL.AUXSRC value, source) for the parents that may be selected; the first is the default.
    pub parents: &'static [(u8, Source)],
}

pub const CTRL_ENABLE: u32 = 1 << 11;
const AUXSRC_SHIFT: u32 = 5;
const AUXSRC_MASK: u32 = 0x1f << AUXSRC_SHIFT;

/// Register access, separate so the generator logic runs on the host in tests.
pub trait Registers {
    fn read(&mut self, address: usize) -> u32;
    fn write(&mut self, address: usize, value: u32);
    /// A write without the trailing `dsb`: later writes to the same peripheral still arrive in
    /// program order (Device memory), but completion is not awaited. Defaults to [`Self::write`].
    fn write_relaxed(&mut self, address: usize, value: u32) {
        self.write(address, value);
    }
}

impl Generator {
    fn parent(&self, aux: u32) -> Option<Source> {
        self.parents
            .iter()
            .find(|p| u32::from(p.0) == aux)
            .map(|p| p.1)
    }

    /// Rate and enable state from the registers; `None` if the selected parent is not one RP1
    /// keeps running or a fractional divider is set (this server only writes integer dividers).
    pub fn state(&self, r: &mut impl Registers) -> Option<PhysicalState> {
        self.state_inline(r)
    }

    /// [`Self::state`] without a call, for IRQ57.
    #[inline(always)]
    fn state_inline(&self, r: &mut impl Registers) -> Option<PhysicalState> {
        let ctrl = r.read(self.ctrl);
        let parent = self.parent((ctrl & AUXSRC_MASK) >> AUXSRC_SHIFT)?;
        if self.frac && r.read(self.ctrl + 8) != 0 {
            return None;
        }
        // DIV_INT 0 means 65536 (clk-rp1).
        let div = match r.read(self.ctrl + 4) {
            0 => 1 << 16,
            n => n,
        };
        Some(PhysicalState {
            rate_hz: parent.hz() / div,
            enabled: ctrl & CTRL_ENABLE != 0,
        })
    }

    /// Legal integer dividers for `parent`: never above `max_hz`, at most `div_max`. Integer
    /// only: the M3 then needs no 64-bit division (code size), and the rates Linux asks for here
    /// (Ethernet 125 / 25 / 2.5 MHz, DMA, ADC, I2S) are integer divisions of the parents.
    #[inline(always)]
    const fn dividers(&self, parent: Source) -> (u32, u32) {
        (parent.hz().div_ceil(self.max_hz), self.div_max)
    }

    /// Every parent has a legal divider. [`Server::new`] requires it of its table.
    pub const fn is_valid(&self) -> bool {
        let mut i = 0;
        while i < self.parents.len() {
            let (lo, hi) = self.dividers(self.parents[i].1);
            if lo > hi {
                return false;
            }
            i += 1;
        }
        true
    }

    /// Best (AUXSRC, divider, achieved rate) for `rate` in direction `round`, comparing the
    /// achieved output Hz of the two dividers around `parent / rate` for every parent. `None` for
    /// 0 Hz or when no legal setting lies in the requested direction. Never above `max_hz` if
    /// [`Self::is_valid`].
    pub fn choose(&self, rate: u32, round: Round) -> Option<(u8, u32, u32)> {
        if rate == 0 {
            return None;
        }
        let mut best = None;
        // No output is 0 Hz, so every candidate is closer than this.
        let mut best_error = u32::MAX;
        for &(aux, parent) in self.parents {
            let p = parent.hz();
            let (lo, hi) = self.dividers(parent);
            let mut consider = |div: u32| {
                let div = div.max(lo).min(hi);
                let got = p / div;
                let error = if got > rate {
                    if round == Round::Down {
                        return;
                    }
                    got - rate
                } else {
                    if round == Round::Up && got != rate {
                        return;
                    }
                    rate - got
                };
                if error < best_error {
                    best_error = error;
                    best = Some((aux, div, got));
                }
            };
            // p / (p / rate) >= rate and p / ceil(p / rate) <= rate (integer division).
            consider(p / rate);
            if p % rate != 0 {
                consider(p / rate + 1);
            }
        }
        best
    }

    /// Lowest and highest rate the generator can produce from its allowed parents.
    pub fn range(&self) -> (u32, u32) {
        let mut low = u32::MAX;
        let mut high = 0;
        for &(_, parent) in self.parents {
            low = low.min(parent.hz() / self.div_max);
            high = high.max(parent.hz() / self.dividers(parent).0);
        }
        (low, high)
    }

    /// Programs parent and divider. A running clock is stopped around the change (the AUXSRC
    /// mux is not glitch-free, HYP from RP2040) and restarted.
    pub fn program(&self, r: &mut impl Registers, aux: u8, div: u32) {
        let ctrl = r.read(self.ctrl);
        if ctrl & CTRL_ENABLE != 0 {
            r.write(self.ctrl, ctrl & !CTRL_ENABLE);
        }
        r.write(self.ctrl + 4, div);
        if self.frac {
            r.write(self.ctrl + 8, 0);
        }
        let new = (ctrl & !(AUXSRC_MASK | CTRL_ENABLE)) | (u32::from(aux) << AUXSRC_SHIFT);
        r.write(self.ctrl, new);
        if ctrl & CTRL_ENABLE != 0 {
            r.write(self.ctrl, new | CTRL_ENABLE);
        }
    }

    pub fn set_enabled(&self, r: &mut impl Registers, on: bool) {
        let ctrl = r.read(self.ctrl);
        let new = if on {
            ctrl | CTRL_ENABLE
        } else {
            ctrl & !CTRL_ENABLE
        };
        if new != ctrl {
            r.write(self.ctrl, new);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// RP1 runs on it: fixed rate, always on, Linux only votes.
    Fixed(u32),
    /// Owned by Linux: requests program the generator.
    Linux(Generator),
}

/// One clock as Linux sees it. The SCMI clock ID is the index in the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockSpec {
    /// At most 15 bytes (SCMI 2.0 name field, NUL terminated).
    pub name: &'static str,
    pub kind: Kind,
}

const CLOCKS: usize = 0x4001_8000;
const fn linux(
    name: &'static str,
    ctrl: usize,
    frac: bool,
    div_max: u32,
    max_hz: u32,
    parents: &'static [(u8, Source)],
) -> ClockSpec {
    ClockSpec {
        name,
        kind: Kind::Linux(Generator {
            ctrl: CLOCKS + ctrl,
            frac,
            div_max,
            max_hz,
            parents,
        }),
    }
}

/// The table fits the message formats and no generator in it can be driven above its maximum.
const fn is_valid(clocks: &[ClockSpec]) -> bool {
    let mut i = 0;
    while i < clocks.len() {
        if let Kind::Linux(generator) = &clocks[i].kind
            && !generator.is_valid()
        {
            return false;
        }
        i += 1;
    }
    clocks.len() <= 32
}

const _: () = assert!(is_valid(RP1_CLOCKS));

/// SCMI clock IDs (the `<&rp1_scmi_clocks N>` cells the overlay from rp1-build writes).
pub mod id {
    pub const UART_APB: u32 = 0;
    pub const UART: u32 = 1;
    pub const SYS: u32 = 2;
    pub const SLOW_SYS: u32 = 3;
    pub const DMA: u32 = 4;
    pub const ETH: u32 = 5;
    pub const ETH_TSU: u32 = 6;
    pub const ADC: u32 = 7;
    pub const PWM0: u32 = 8;
    pub const PWM1: u32 = 9;
    pub const AUDIO_OUT: u32 = 10;
    pub const I2S: u32 = 11;
}

/// rpi-cm5 board table. CTRL offsets, AUXSRC indices, divider widths and maximum rates are those
/// of Linux clk-rp1 (DOC) and match rp1-regdb `clocks-main`; only parents RP1 runs are listed.
/// Order must match [`id`].
pub const RP1_CLOCKS: &[ClockSpec] = &[
    // PLL_SYS PRI_PH: the APB clock clk-rp1 names for the PL011s.
    ClockSpec {
        name: "uart_apb",
        kind: Kind::Fixed(100_000_000),
    },
    ClockSpec {
        name: "uart",
        kind: Kind::Fixed(50_000_000),
    },
    ClockSpec {
        name: "sys",
        kind: Kind::Fixed(200_000_000),
    },
    ClockSpec {
        name: "slow_sys",
        kind: Kind::Fixed(50_000_000),
    },
    linux(
        "dma",
        0x44,
        false,
        0xff,
        100_000_000,
        &[(0, Source::PllSysPriPh), (2, Source::Xosc)],
    ),
    linux(
        "eth",
        0x64,
        false,
        0xff,
        125_000_000,
        &[(0, Source::PllSysSec), (1, Source::PllSys)],
    ),
    linux(
        "eth_tsu",
        0x134,
        false,
        0xff,
        50_000_000,
        &[(0, Source::Xosc)],
    ),
    linux("adc", 0x144, false, 0xff, 50_000_000, &[(0, Source::Xosc)]),
    linux("pwm0", 0x74, true, 0xffff, 76_800_000, &[(2, Source::Xosc)]),
    linux("pwm1", 0x84, true, 0xffff, 76_800_000, &[(2, Source::Xosc)]),
    linux(
        "audio_out",
        0xa4,
        false,
        0xff,
        153_600_000,
        &[(3, Source::Xosc)],
    ),
    linux("i2s", 0xb4, false, 0xff, 50_000_000, &[(0, Source::Xosc)]),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhysicalState {
    pub rate_hz: u32,
    pub enabled: bool,
}

/// Clock hardware: the state of the fixed clocks (checked by [`crate::clocks`]) and register
/// access for the Linux-owned generators.
pub trait ClockHardware: Registers {
    fn fixed_state(&mut self, id: u32) -> Result<PhysicalState, Status>;
}

/// Max request payload (CLOCK_RATE_SET) and response payload (status + 7 words).
pub const MAX_ARGS: usize = 4;
pub const MAX_RESPONSE: usize = 8;

pub struct Response {
    pub words: [u32; MAX_RESPONSE],
    pub len: usize,
}

/// One message's payload: the request's arguments, then the response in the same place.
trait Payload {
    fn argument(&mut self, index: usize) -> u32;
    fn put(&mut self, index: usize, word: u32);

    /// Status success and `data`. Returns the response length in words.
    #[inline(always)]
    fn success<const N: usize>(&mut self, data: [u32; N]) -> usize {
        const { assert!(N < MAX_RESPONSE) };
        self.put(0, Status::Success as u32);
        // Straight-line stores. A size-optimized loop would spill `data` to the stack.
        macro_rules! put {
            ($($i:literal)*) => {$(
                if let Some(&word) = data.get($i) {
                    self.put(1 + $i, word);
                }
            )*};
        }
        put!(0 1 2 3 4 5 6);
        1 + N
    }

    fn error(&mut self, status: Status) -> usize {
        self.put(0, status as i32 as u32);
        1
    }
}

/// The 16-byte NUL-terminated SCMI name field.
fn name_field(name: &str) -> [u32; 4] {
    let mut rest = &name.as_bytes()[..name.len().min(15)];
    let mut word = || {
        let bytes;
        (bytes, rest) = rest.split_at(rest.len().min(4));
        match <[u8; 4]>::try_from(bytes) {
            Ok(word) => u32::from_le_bytes(word),
            Err(_) => bytes
                .iter()
                .rev()
                .fold(0, |word, &b| (word << 8) | u32::from(b)),
        }
    };
    [word(), word(), word(), word()]
}

pub struct Server<'a, H> {
    clocks: &'a [ClockSpec],
    hw: H,
    votes: u32,
    held: u32,
}

/// Argument counts by message number. Both protocols number their messages 0 to 7.
const BASE_ARGUMENTS: [u8; 8] = [0, 0, 1, 0, 0, 0, 1, 1];
const CLOCK_ARGUMENTS: [u8; 8] = [0, 0, 1, 1, 2, 4, 1, 2];

impl<'a, H: ClockHardware> Server<'a, H> {
    /// Panics if a generator's parent has no legal divider ([`Generator::is_valid`]) or the
    /// table has more than 32 clocks. In a constant that is a build error.
    pub const fn new(clocks: &'a [ClockSpec], hw: H) -> Self {
        assert!(is_valid(clocks));
        Self {
            clocks,
            hw,
            votes: 0,
            held: 0,
        }
    }

    /// Marks the clocks in `held` (one bit per ID) as held by RP1. Only Linux-kind clocks can
    /// be held; fixed ones already are.
    pub const fn holding(mut self, held: u32) -> Self {
        self.held = held;
        self
    }

    /// Handles one message. `header` is the raw SCMI header word; the transport keeps it as is.
    pub fn handle(&mut self, header: u32, args: &[u32]) -> Response {
        struct Words<'a>(&'a [u32], Response);
        impl Payload for Words<'_> {
            fn argument(&mut self, index: usize) -> u32 {
                self.0.get(index).copied().unwrap_or(0)
            }
            fn put(&mut self, index: usize, word: u32) {
                self.1.words[index] = word;
            }
        }
        let mut payload = Words(
            args,
            Response {
                words: [0; MAX_RESPONSE],
                len: 0,
            },
        );
        payload.1.len = self.answer(header, args.len(), &mut payload);
        payload.1
    }

    /// Writes the response and returns its length in words. Arguments are read once, before
    /// the first word is written.
    #[rp1_rt::resident]
    fn answer(&mut self, header: u32, count: usize, payload: &mut impl Payload) -> usize {
        self.dispatch(header, count, payload)
            .unwrap_or_else(|status| payload.error(status))
    }

    #[inline(always)]
    fn dispatch(
        &mut self,
        header: u32,
        count: usize,
        payload: &mut impl Payload,
    ) -> Result<usize, Status> {
        // Bits 9:8 (type) must be 0 (command); 31:28 reserved.
        if header & 0xf000_0300 != 0 {
            return Err(Status::ProtocolError);
        }
        // A message number of `BASE_ARGUMENTS` and `CLOCK_ARGUMENTS`.
        if header & 0xf8 != 0 {
            return Err(Status::NotSupported);
        }
        let message = (header & 7) as usize;
        let expected = |counts: &[u8; 8]| match usize::from(counts[message]) == count {
            true => Ok(()),
            false => Err(Status::InvalidParameters),
        };
        match ((header >> 10) & 0xff) as u8 {
            BASE_PROTOCOL => {
                expected(&BASE_ARGUMENTS)?;
                Self::base(message, payload)
            }
            CLOCK_PROTOCOL => {
                expected(&CLOCK_ARGUMENTS)?;
                self.clock_message(message, payload)
            }
            _ => Err(Status::NotSupported),
        }
    }

    fn base(message: usize, payload: &mut impl Payload) -> Result<usize, Status> {
        let (agent, name) = match (message, payload.argument(0)) {
            (0, _) => return Ok(payload.success([VERSION_2_0])),
            // One protocol besides Base, two agents (RP1 firmware, Linux).
            (1, _) => return Ok(payload.success([0x0201])),
            (2, 0..=7) => return Ok(payload.success([0])),
            (2, _) => return Err(Status::NotSupported),
            (3, _) => (None, "Natsu-B"),
            (4, _) => (None, "rp1-hal"),
            (5, _) => return Ok(payload.success([1])),
            (6, 0) => return Ok(payload.success([1, u32::from(CLOCK_PROTOCOL)])),
            (6, 1) => return Ok(payload.success([0])),
            (6, _) => return Err(Status::InvalidParameters),
            (7, 0) => (Some(0), "RP1"),
            (7, 1 | 0xffff_ffff) => (Some(1), "OSPM"),
            (7, _) => return Err(Status::NotFound),
            _ => return Err(Status::NotSupported),
        };
        let [a, b, c, d] = name_field(name);
        Ok(match agent {
            Some(agent) => payload.success([agent, a, b, c, d]),
            None => payload.success([a, b, c, d]),
        })
    }

    #[inline(always)]
    fn clock_message(
        &mut self,
        message: usize,
        payload: &mut impl Payload,
    ) -> Result<usize, Status> {
        let (a0, a1) = (payload.argument(0), payload.argument(1));
        let id = match message {
            0 => return Ok(payload.success([VERSION_2_0])),
            1 => return Ok(payload.success([self.clocks.len() as u32])),
            // RATE_GET..CONFIG_SET; notifications (9, 10) and 3.x messages are not supported.
            2 if a0 <= 7 => return Ok(payload.success([0])),
            2 => return Err(Status::NotSupported),
            // RATE_SET flags: bit0 async (not offered), bit2 round up, bit3 round auto (else
            // down). CONFIG_SET: only bit0 (enable).
            5 if a0 & !0xc != 0 => return Err(Status::InvalidParameters),
            7 if a1 & !1 != 0 => return Err(Status::InvalidParameters),
            5 => a1,
            3 | 4 | 6 | 7 => a0,
            _ => return Err(Status::NotSupported),
        };
        let (spec, state) = self.clock(id)?;
        Ok(match message {
            // attributes (bit0 enabled), name[16], clock_enable_latency (2.0).
            3 => {
                let [a, b, c, d] = name_field(spec.name);
                payload.success([u32::from(state.enabled), a, b, c, d, 0])
            }
            // Discrete list, none remaining: the fixed (or held) rate, or the lowest and highest
            // rate of a Linux generator (Linux takes them as its rate range and asks for any
            // rate in it).
            4 => match (a1, self.settable(id, spec)) {
                (0, None) => payload.success([1, state.rate_hz, 0]),
                (0, Some(g)) => {
                    let (low, high) = g.range();
                    payload.success([2, low, 0, high, 0])
                }
                (1, None) | (2, Some(_)) => payload.success([0]),
                _ => return Err(Status::InvalidParameters),
            },
            5 => {
                let (rate, rate_high) = (payload.argument(2), payload.argument(3));
                if rate_high != 0 {
                    return Err(Status::InvalidParameters);
                }
                match self.settable(id, spec) {
                    // No legal rate in the requested direction is an error, never a silent
                    // overshoot.
                    Some(g) => {
                        let (aux, div, _) = g
                            .choose(rate, Round::from_flags(a0))
                            .ok_or(Status::InvalidParameters)?;
                        g.program(&mut self.hw, aux, div);
                    }
                    None if rate == state.rate_hz => {}
                    None => return Err(Status::Denied),
                }
                payload.success([])
            }
            6 => payload.success([state.rate_hz, 0]),
            7 => {
                let on = a1 != 0;
                // Fixed / held: the vote only, the clock stays on for RP1. Linux: the vote is
                // the state.
                if let Some(g) = self.settable(id, spec) {
                    g.set_enabled(&mut self.hw, on);
                }
                if on {
                    self.votes |= 1 << id;
                } else {
                    self.votes &= !(1 << id);
                }
                payload.success([])
            }
            _ => return Err(Status::NotSupported),
        })
    }

    /// The table entry and the state of a clock whose registers pass the drift check.
    #[inline(always)]
    fn clock(&mut self, id: u32) -> Result<(&'a ClockSpec, PhysicalState), Status> {
        let spec = self.clocks.get(id as usize).ok_or(Status::NotFound)?;
        let state = match &spec.kind {
            Kind::Fixed(rate) => {
                let state = self.hw.fixed_state(id)?;
                // RP1 needs it running at its fixed rate; anything else is a fault.
                if state.rate_hz != *rate || !state.enabled {
                    return Err(Status::HardwareError);
                }
                state
            }
            Kind::Linux(g) => g.state_inline(&mut self.hw).ok_or(Status::HardwareError)?,
        };
        Ok((spec, state))
    }

    /// The generator Linux may change, or `None` if RP1 runs on the clock or holds it.
    #[inline(always)]
    fn settable(&self, id: u32, spec: &'a ClockSpec) -> Option<&'a Generator> {
        match &spec.kind {
            Kind::Linux(g) if self.held & (1 << id) == 0 => Some(g),
            _ => None,
        }
    }
}

/// Mailbox + shared memory access. Separate so the channel logic runs on the host in tests.
pub(crate) trait Transport {
    /// Pending request event for this channel; acknowledges it.
    fn take_event(&mut self) -> bool;
    fn read(&mut self, word: usize) -> u32;
    fn write(&mut self, word: usize, value: u32);
    fn barrier(&mut self);
    fn notify(&mut self);
}

// arm,scmi-shmem layout (words).
const STATUS: usize = 1;
const FLAGS: usize = 4;
const LENGTH: usize = 5;
const HEADER: usize = 6;
const PAYLOAD: usize = 7;
const WORDS: usize = 64;
const FREE: u32 = 1;
const FLAG_INTR: u32 = 1;

/// Zeroes the area and marks the channel free. Linux waits for FREE before its first request.
pub(crate) fn reset_channel(t: &mut impl Transport) {
    for i in 0..WORDS {
        t.write(i, 0);
    }
    t.barrier();
    t.write(STATUS, FREE);
    t.barrier();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Served {
    NoEvent,
    Duplicate,
    Request,
}

struct SharedPayload<'a, T>(&'a mut T);

impl<T: Transport> Payload for SharedPayload<'_, T> {
    #[inline(always)]
    fn argument(&mut self, index: usize) -> u32 {
        self.0.read(PAYLOAD + index)
    }
    #[inline(always)]
    fn put(&mut self, index: usize, word: u32) {
        self.0.write(PAYLOAD + index, word);
    }
}

/// Serves at most one pending request.
#[rp1_rt::resident]
fn serve<H: ClockHardware>(server: &mut Server<'_, H>, t: &mut impl Transport) -> Served {
    if !t.take_event() {
        return Served::NoEvent;
    }
    t.barrier();
    if t.read(STATUS) & FREE != 0 {
        // Doorbell without a request (spurious or duplicate): nothing to answer.
        return Served::Duplicate;
    }
    let length = t.read(LENGTH) as usize;
    let header = t.read(HEADER);
    let flags = t.read(FLAGS);
    let len = if !(4..=4 + 4 * MAX_ARGS).contains(&length) || !length.is_multiple_of(4) {
        SharedPayload(t).error(Status::ProtocolError)
    } else {
        server.answer(header, (length - 4) / 4, &mut SharedPayload(t))
    };
    // Header stays (token preserved); length = header + status + data.
    t.write(LENGTH, (4 + 4 * len) as u32);
    t.barrier();
    t.write(STATUS, FREE);
    t.barrier();
    if flags & FLAG_INTR != 0 {
        t.notify();
    }
    Served::Request
}

/// SCMI shmem in shared SRAM (`scmi@d7c0` in scmi_linux.dtb; `rp1_build::metadata::SCMI_OFFSET`).
pub const SHMEM: usize = 0x2000_d7c0;
// Fixed-address scratch must sit above the image (rp1-rt link.x `__rp1_fixed_scratch_floor`)
// and below the ABI reservation.
const _: () = assert!(
    SHMEM >= rp1_proto::LINK_START as usize && SHMEM + 256 <= rp1_proto::RESERVED_START as usize
);
/// rp1-mailbox channel 0 (`mboxes = <&rp1_mbox 0>`). SYSCFG PROC_EVENTS / HOST_EVENTS, with the
/// SET (+0x2000) and CLR (+0x3000) aliases as rp1-mailbox.c uses them (PoC, HW).
const PROC_EVENTS: usize = 0x4000_8008;
const PROC_EVENTS_CLR: usize = PROC_EVENTS + 0x3000;
const HOST_EVENTS_SET: usize = 0x4000_800c + 0x2000;
const CHANNEL: u32 = 1 << 0;

/// Physical clock state from the registers: the fixed clocks as [`crate::clocks`] checks them
/// (each register read once; any difference from the admitted tuple reads as a hardware error),
/// and plain MMIO for the Linux-owned generators.
pub struct Rp1Clocks {
    _private: (),
}

impl Registers for Rp1Clocks {
    fn read(&mut self, address: usize) -> u32 {
        read(address)
    }
    fn write(&mut self, address: usize, value: u32) {
        crate::write(address, value);
    }
}

impl ClockHardware for Rp1Clocks {
    #[inline(always)]
    fn fixed_state(&mut self, id: u32) -> Result<PhysicalState, Status> {
        fixed_state(id, read)
    }
}

/// [`Rp1Clocks::fixed_state`] over the register reader `read`.
#[inline(always)]
fn fixed_state(id: u32, mut read: impl FnMut(usize) -> u32) -> Result<PhysicalState, Status> {
    let (admitted, rate_hz, enabled) = match id {
        // PLL_SYS PRI_PH = PLL_SYS primary (1 GHz / 5 / 1) / 2, a PLL output independent of
        // the clk_sys mux (DOC clk-rp1 `pll_sys_pri_ph`).
        id::UART_APB => {
            let pri_ph = crate::clocks::pri_ph_once(&mut read);
            (pri_ph.is_some(), 100_000_000, pri_ph == Some(true))
        }
        id::UART => (
            crate::clocks::uart_once(&mut read).is_some(),
            crate::clocks::XOSC_HZ,
            true,
        ),
        id::SYS => (
            crate::clocks::sys_on_pll_once(&mut read),
            crate::clocks::PLL_SYS_HZ,
            true,
        ),
        // CLK_SLOW_SYS: XOSC (SEL one-hot 1) / DIV_INT 1, always on in hardware (DOC clk-rp1).
        id::SLOW_SYS => (
            read(CLOCKS + 0x28) == 1 && read(CLOCKS + 0x30) == 1,
            crate::clocks::XOSC_HZ,
            true,
        ),
        _ => return Err(Status::NotFound),
    };
    if !admitted {
        return Err(Status::HardwareError);
    }
    Ok(PhysicalState { rate_hz, enabled })
}

/// Where the server learns of a request: an event bit it reads and acknowledges. The server
/// reads the channel only after [`Event::take`] returned true.
pub(crate) trait Event {
    /// Pending request event; acknowledges it.
    fn take(&mut self, r: &mut impl Registers) -> bool;
    /// Pending request event, left pending.
    fn pending(&mut self, r: &mut impl Registers) -> bool;
}

/// rp1-mailbox channel 0 in SYSCFG `PROC_EVENTS`, the bit Linux sets for each request.
pub(crate) struct ProcEvents;

impl Event for ProcEvents {
    fn take(&mut self, r: &mut impl Registers) -> bool {
        if !self.pending(r) {
            return false;
        }
        r.write(PROC_EVENTS_CLR, CHANNEL);
        true
    }
    fn pending(&mut self, r: &mut impl Registers) -> bool {
        r.read(PROC_EVENTS) & CHANNEL != 0
    }
}

/// The running SCMI server, held by the core that serves it: proc0's IRQ57, from
/// [`crate::platform::System::scmi`]. Not `Send`, so it stays in that core's thread mode.
pub struct Scmi<C> {
    _core: core::marker::PhantomData<(C, *mut ())>,
}

impl Scmi<rp1_rt::Proc0> {
    /// Called by [`crate::platform::Prepared::start`] once IRQ57 serves.
    pub(crate) const fn serving() -> Self {
        Self {
            _core: core::marker::PhantomData,
        }
    }

    /// Snapshot IRQ57's counters with SCMI masked.
    pub fn stats(&self) -> irq::ScmiStats {
        irq::stats()
    }

    /// Run bounded proc0 thread work with SCMI delivery deferred.
    ///
    /// Include the device wait and its latency-sensitive continuation in the closure.
    /// Limit each scope to 2.1 ms elapsed and allow at least 100 µs with IRQ57
    /// eligible between scopes. In any 10 ms, spend at most 2.5 ms combined with
    /// IRQ57 blocked by deferral, masks or higher-priority work. This budgets up
    /// to 5 ms for a reply against the Linux mailbox timeout of 30 ms. The caller
    /// budgets its workload.
    /// Keep waits that depend on Linux outside the scope.
    ///
    /// Requires unmasked thread mode. A terminal panic or fault inside the closure
    /// leaves SCMI disabled until reload.
    pub fn deferred<T>(&self, f: impl FnOnce() -> T) -> Result<T, rp1_rt::interrupt::ContextError> {
        rp1_rt::interrupt::ThreadGuard::new()?;
        Ok(irq::defer(f))
    }
}

#[cfg(test)]
mod wire;

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::collections::BTreeMap;
    use std::vec::Vec;

    #[derive(Default)]
    struct Hw {
        uart: Option<PhysicalState>,
        regs: BTreeMap<usize, u32>,
        writes: Vec<(usize, u32)>,
    }
    impl Registers for Hw {
        fn read(&mut self, address: usize) -> u32 {
            *self.regs.get(&address).unwrap_or(&0)
        }
        fn write(&mut self, address: usize, value: u32) {
            self.regs.insert(address, value);
            self.writes.push((address, value));
        }
    }
    impl ClockHardware for Hw {
        fn fixed_state(&mut self, id: u32) -> Result<PhysicalState, Status> {
            let on = |rate_hz| PhysicalState {
                rate_hz,
                enabled: true,
            };
            match id {
                0 => Ok(on(100_000_000)),
                1 => Ok(self.uart.unwrap_or(on(50_000_000))),
                2 => Ok(on(200_000_000)),
                3 => Ok(on(50_000_000)),
                _ => Err(Status::NotFound),
            }
        }
    }
    fn server() -> Server<'static, Hw> {
        Server::new(RP1_CLOCKS, Hw::default())
    }
    fn req(s: &mut Server<Hw>, p: u8, m: u8, a: &[u32]) -> Vec<u32> {
        let r = s.handle((0x2a << 18) | (u32::from(p) << 10) | u32::from(m), a);
        r.words[..r.len].to_vec()
    }
    fn generator(id: u32) -> Generator {
        match RP1_CLOCKS[id as usize].kind {
            Kind::Linux(g) => g,
            Kind::Fixed(_) => panic!(),
        }
    }

    #[test]
    fn table_matches_ids_and_clk_rp1_offsets() {
        let names: Vec<_> = RP1_CLOCKS.iter().map(|c| c.name).collect();
        assert_eq!(
            names,
            [
                "uart_apb",
                "uart",
                "sys",
                "slow_sys",
                "dma",
                "eth",
                "eth_tsu",
                "adc",
                "pwm0",
                "pwm1",
                "audio_out",
                "i2s"
            ]
        );
        // CLK_x_CTRL addresses (DOC clk-rp1, rp1-regdb clocks-main).
        for (id, ctrl) in [
            (id::DMA, 0x4001_8044),
            (id::ETH, 0x4001_8064),
            (id::ETH_TSU, 0x4001_8134),
            (id::ADC, 0x4001_8144),
            (id::PWM0, 0x4001_8074),
            (id::PWM1, 0x4001_8084),
            (id::AUDIO_OUT, 0x4001_80a4),
            (id::I2S, 0x4001_80b4),
        ] {
            assert_eq!(generator(id).ctrl, ctrl, "{id}");
        }
        assert!(RP1_CLOCKS.iter().all(|c| c.name.len() <= 15));
    }

    #[test]
    fn base_discovery() {
        let mut s = server();
        assert_eq!(req(&mut s, 0x10, 0, &[]), [0, 0x2_0000]);
        assert_eq!(req(&mut s, 0x10, 1, &[]), [0, 0x201]);
        assert_eq!(req(&mut s, 0x10, 3, &[])[1], u32::from_le_bytes(*b"Nats"));
        assert_eq!(req(&mut s, 0x10, 6, &[0]), [0, 1, 0x14]);
        assert_eq!(req(&mut s, 0x10, 6, &[1]), [0, 0]);
        assert_eq!(req(&mut s, 0x10, 7, &[0xffff_ffff])[..2], [0, 1]);
        assert_eq!(req(&mut s, 0x10, 8, &[0])[0] as i32, -1);
        assert_eq!(req(&mut s, 0x10, 2, &[8])[0] as i32, -1);
    }

    #[test]
    fn fixed_clocks_discovery_and_rates() {
        let mut s = server();
        assert_eq!(req(&mut s, 0x14, 1, &[]), [0, 12]);
        let attr = req(&mut s, 0x14, 3, &[1]);
        assert_eq!(attr.len(), 7);
        assert_eq!(attr[..3], [0, 1, u32::from_le_bytes(*b"uart")]);
        assert_eq!(req(&mut s, 0x14, 4, &[0, 0]), [0, 1, 100_000_000, 0]);
        assert_eq!(req(&mut s, 0x14, 6, &[1]), [0, 50_000_000, 0]);
        assert_eq!(req(&mut s, 0x14, 6, &[2]), [0, 200_000_000, 0]);
        assert_eq!(req(&mut s, 0x14, 6, &[3]), [0, 50_000_000, 0]);
        assert_eq!(req(&mut s, 0x14, 6, &[12])[0] as i32, -4);
        assert_eq!(req(&mut s, 0x14, 2, &[9])[0] as i32, -1);
    }

    #[test]
    fn fixed_clocks_deny_rates_and_votes_never_stop_them() {
        let mut s = server();
        assert_eq!(req(&mut s, 0x14, 5, &[0, 1, 48_000_000, 0])[0] as i32, -3);
        assert_eq!(req(&mut s, 0x14, 5, &[0, 2, 100_000_000, 0])[0] as i32, -3);
        assert_eq!(req(&mut s, 0x14, 5, &[0, 1, 50_000_000, 0]), [0]);
        assert_eq!(req(&mut s, 0x14, 5, &[1, 1, 50_000_000, 0])[0] as i32, -2);
        assert_eq!(req(&mut s, 0x14, 7, &[1, 1]), [0]);
        assert_eq!(s.votes, 2);
        assert_eq!(req(&mut s, 0x14, 7, &[1, 0]), [0]);
        assert_eq!(req(&mut s, 0x14, 7, &[2, 0]), [0]);
        assert_eq!(s.votes, 0);
        // Still on after Linux dropped its vote, and no register was written.
        assert_eq!(req(&mut s, 0x14, 3, &[1])[1], 1);
        assert!(s.hw.writes.is_empty());
        assert_eq!(req(&mut s, 0x14, 7, &[1, 2])[0] as i32, -2);
    }

    #[test]
    fn drift_and_bad_headers_fail_closed() {
        let mut s = server();
        s.hw.uart = Some(PhysicalState {
            rate_hz: 48_000_000,
            enabled: true,
        });
        assert_eq!(req(&mut s, 0x14, 6, &[1])[0] as i32, -9);
        assert_eq!(req(&mut s, 0x14, 7, &[1, 1])[0] as i32, -9);
        assert_eq!(s.votes, 0);
        assert_eq!(s.handle(1 << 8, &[]).words[0] as i32, -10);
        assert_eq!(req(&mut s, 0x14, 6, &[1, 0])[0] as i32, -2);
        assert_eq!(req(&mut s, 0x15, 0, &[])[0] as i32, -1);
    }

    #[test]
    fn linux_clock_follows_enable_and_rate_requests() {
        let mut s = server();
        let eth = generator(id::ETH);
        // Stock state: AUXSRC 0 (pll_sys_sec), DIV 1, enabled.
        s.hw.regs.insert(eth.ctrl, 0x1000_0800);
        s.hw.regs.insert(eth.ctrl + 4, 1);
        let attr = req(&mut s, 0x14, 3, &[id::ETH]);
        assert_eq!(attr[..3], [0, 1, u32::from_le_bytes(*b"eth\0")]);
        assert_eq!(req(&mut s, 0x14, 6, &[id::ETH]), [0, 125_000_000, 0]);
        // macb at 100 Mb/s: 25 MHz = pll_sys_sec / 5, written with the clock stopped.
        assert_eq!(req(&mut s, 0x14, 5, &[0, id::ETH, 25_000_000, 0]), [0]);
        assert_eq!(
            s.hw.writes,
            [
                (eth.ctrl, 0x1000_0000),
                (eth.ctrl + 4, 5),
                (eth.ctrl, 0x1000_0000),
                (eth.ctrl, 0x1000_0800)
            ]
        );
        assert_eq!(req(&mut s, 0x14, 6, &[id::ETH]), [0, 25_000_000, 0]);
        // 10 Mb/s.
        assert_eq!(req(&mut s, 0x14, 5, &[0, id::ETH, 2_500_000, 0]), [0]);
        assert_eq!(req(&mut s, 0x14, 6, &[id::ETH]), [0, 2_500_000, 0]);
        // Disable writes CTRL.ENABLE.
        assert_eq!(req(&mut s, 0x14, 7, &[id::ETH, 0]), [0]);
        assert_eq!(s.hw.regs[&eth.ctrl] & CTRL_ENABLE, 0);
        assert_eq!(req(&mut s, 0x14, 3, &[id::ETH])[1], 0);
        assert_eq!(req(&mut s, 0x14, 7, &[id::ETH, 1]), [0]);
        assert_eq!(req(&mut s, 0x14, 3, &[id::ETH])[1], 1);
        assert_eq!(s.votes, 1 << id::ETH);
        // Rate range: 125 MHz / 255 .. 125 MHz.
        assert_eq!(
            req(&mut s, 0x14, 4, &[id::ETH, 0]),
            [0, 2, 125_000_000 / 255, 0, 125_000_000, 0]
        );
        // Above the maximum: the closest legal rate. 0 Hz: invalid.
        assert_eq!(req(&mut s, 0x14, 5, &[0, id::ETH, 400_000_000, 0]), [0]);
        assert_eq!(req(&mut s, 0x14, 6, &[id::ETH]), [0, 125_000_000, 0]);
        assert_eq!(req(&mut s, 0x14, 5, &[0, id::ETH, 0, 0])[0] as i32, -2);
    }

    #[test]
    fn held_clock_reports_but_never_changes() {
        // Each declared block holds its generator against Linux changes.
        for (id, aux) in [(id::ADC, 0), (id::PWM0, 2), (id::PWM1, 2)] {
            let mut s = server().holding(1 << id);
            let adc = generator(id);
            s.hw.regs.insert(adc.ctrl, CTRL_ENABLE | (aux << 5));
            s.hw.regs.insert(adc.ctrl + 4, 1);
            assert_eq!(req(&mut s, 0x14, 3, &[id])[..2], [0, 1]);
            assert_eq!(req(&mut s, 0x14, 6, &[id]), [0, 50_000_000, 0]);
            assert_eq!(req(&mut s, 0x14, 4, &[id, 0]), [0, 1, 50_000_000, 0]);
            assert_eq!(req(&mut s, 0x14, 4, &[id, 1]), [0, 0]);
            assert_eq!(req(&mut s, 0x14, 4, &[id, 2])[0] as i32, -2);
            assert_eq!(req(&mut s, 0x14, 5, &[0, id, 25_000_000, 0])[0] as i32, -3);
            assert_eq!(req(&mut s, 0x14, 5, &[0, id, 50_000_000, 0]), [0]);
            // clk_disable_unused / a consumer's disable: a vote only, the clock stays on.
            assert_eq!(req(&mut s, 0x14, 7, &[id, 1]), [0]);
            assert_eq!(s.votes, 1 << id);
            assert_eq!(req(&mut s, 0x14, 7, &[id, 0]), [0]);
            assert_eq!(s.votes, 0);
            assert_eq!(req(&mut s, 0x14, 3, &[id])[1], 1);
            assert!(s.hw.writes.is_empty());
            // Other Linux clocks are unaffected.
            assert_eq!(req(&mut s, 0x14, 7, &[id::DMA, 1]), [0]);
            assert_eq!(s.hw.writes.len(), 1);
        }
    }

    #[test]
    fn linux_clock_on_an_unserved_parent_is_a_hardware_error() {
        let mut s = server();
        // PWM0 AUXSRC 0 = pll_audio_pri_ph, which RP1 does not run.
        assert_eq!(req(&mut s, 0x14, 6, &[id::PWM0])[0] as i32, -9);
        assert_eq!(req(&mut s, 0x14, 7, &[id::PWM0, 1])[0] as i32, -9);
        assert!(s.hw.writes.is_empty());
    }

    /// Review 3 #3: RATE_SET honours the rounding flags and compares achieved output Hz.
    #[test]
    fn rate_set_rounding_direction() {
        let mut s = server();
        // ADC: 50 MHz xosc, integer divider. (flags, request, result)
        for (flags, rate, got) in [
            (0, 36_000_000, 25_000_000), // down: never above the request (was 50 MHz)
            (4, 20_000_000, 25_000_000), // up: never below it (was 16.67 MHz)
            (8, 36_000_000, 25_000_000), // auto: nearest output (|11| < |14| MHz)
            (12, 40_000_000, 50_000_000),
            (0, 50_000_000, 50_000_000),
            (4, 50_000_000, 50_000_000),
            (4, 1, 50_000_000 / 0xff),
            (0, 400_000_000, 50_000_000),
        ] {
            assert_eq!(
                req(&mut s, 0x14, 5, &[flags, id::ADC, rate, 0]),
                [0],
                "{flags} {rate}"
            );
            assert_eq!(
                req(&mut s, 0x14, 6, &[id::ADC]),
                [0, got, 0],
                "{flags} {rate}"
            );
        }
        // Nothing legal in the requested direction: an error, and the generator is untouched.
        let before = req(&mut s, 0x14, 6, &[id::ADC]);
        assert_eq!(
            req(&mut s, 0x14, 5, &[4, id::ADC, 60_000_000, 0])[0] as i32,
            -2
        );
        assert_eq!(
            req(&mut s, 0x14, 5, &[0, id::ADC, 100_000, 0])[0] as i32,
            -2
        );
        assert_eq!(req(&mut s, 0x14, 6, &[id::ADC]), before);
        // Bits other than async/round stay invalid.
        assert_eq!(
            req(&mut s, 0x14, 5, &[2, id::ADC, 25_000_000, 0])[0] as i32,
            -2
        );
        // Several parents: every candidate respects the direction.
        let eth = generator(id::ETH);
        for rate in [
            1_000_000u32,
            2_500_000,
            3_000_000,
            33_000_000,
            99_000_000,
            124_000_000,
        ] {
            let down = eth.choose(rate, Round::Down).unwrap().2;
            let up = eth.choose(rate, Round::Up).unwrap().2;
            let near = eth.choose(rate, Round::Nearest).unwrap().2;
            assert!(down <= rate && up >= rate, "{rate}: {down} {up}");
            assert_eq!(
                near.abs_diff(rate),
                down.abs_diff(rate).min(up.abs_diff(rate)),
                "{rate}"
            );
        }
    }

    #[test]
    fn generator_choice() {
        let dma = generator(id::DMA);
        let near = Round::Nearest;
        assert_eq!(dma.choose(100_000_000, near), Some((0, 1, 100_000_000)));
        // 50 MHz: pri_ph / 2 and xosc / 1 are equal; the first parent wins.
        assert_eq!(dma.choose(50_000_000, near), Some((0, 2, 50_000_000)));
        assert_eq!(dma.choose(200_000_000, near).unwrap().2, 100_000_000);
        let eth = generator(id::ETH);
        // 200 MHz parent exceeds max_hz at /1.
        assert_eq!(eth.choose(200_000_000, near).unwrap().2, 125_000_000);
        assert_eq!(eth.choose(100_000_000, near), Some((1, 2, 100_000_000)));
        // PWM: integer divider only, DIV_FRAC written as 0.
        let pwm = generator(id::PWM0);
        let (aux, div, got) = pwm.choose(16_000_000, near).unwrap();
        assert_eq!((aux, div, got), (2, 3, 16_666_666));
        assert_eq!(pwm.range(), (50_000_000 / 0xffff, 50_000_000));
        let mut hw = Hw::default();
        pwm.program(&mut hw, aux, div);
        assert_eq!(
            hw.writes,
            [(pwm.ctrl + 4, 3), (pwm.ctrl + 8, 0), (pwm.ctrl, 2 << 5)]
        );
        assert_eq!(
            pwm.state(&mut hw),
            Some(PhysicalState {
                rate_hz: 16_666_666,
                enabled: false
            })
        );
        // A fractional divider set by someone else is not a state this server made.
        hw.regs.insert(pwm.ctrl + 8, 0x8000_0000);
        assert_eq!(pwm.state(&mut hw), None);
        // DIV_INT 0 reads as 65536 (clk-rp1).
        hw.regs.insert(pwm.ctrl + 4, 0);
        hw.regs.insert(pwm.ctrl + 8, 0);
        assert_eq!(pwm.state(&mut hw).unwrap().rate_hz, 50_000_000 / 65536);
    }

    struct Fake {
        words: [u32; WORDS],
        event: bool,
        log: Vec<(usize, u32)>,
    }
    const BAR: usize = 100;
    const NOTIFY: usize = 101;
    impl Transport for Fake {
        fn take_event(&mut self) -> bool {
            core::mem::take(&mut self.event)
        }
        fn read(&mut self, i: usize) -> u32 {
            self.words[i]
        }
        fn write(&mut self, i: usize, v: u32) {
            self.words[i] = v;
            self.log.push((i, v));
        }
        fn barrier(&mut self) {
            self.log.push((BAR, 0));
        }
        fn notify(&mut self) {
            self.log.push((NOTIFY, 0));
        }
    }
    fn request(header: u32, args: &[u32], flags: u32) -> Fake {
        let mut f = Fake {
            words: [0; WORDS],
            event: true,
            log: Vec::new(),
        };
        f.words[FLAGS] = flags;
        f.words[LENGTH] = 4 + 4 * args.len() as u32;
        f.words[HEADER] = header;
        f.words[PAYLOAD..PAYLOAD + args.len()].copy_from_slice(args);
        f
    }

    #[test]
    fn channel_publishes_free_last_then_notifies() {
        let mut s = server();
        let header = (0x3ff << 18) | (0x14 << 10) | 6;
        let mut f = request(header, &[1], FLAG_INTR);
        assert_eq!(serve(&mut s, &mut f), Served::Request);
        assert_eq!(f.words[HEADER], header);
        assert_eq!(f.words[PAYLOAD..PAYLOAD + 3], [0, 50_000_000, 0]);
        assert_eq!(
            f.log[f.log.len() - 5..],
            [
                (LENGTH, 16),
                (BAR, 0),
                (STATUS, FREE),
                (BAR, 0),
                (NOTIFY, 0)
            ]
        );
        // No event, or event on a free channel: nothing happens.
        assert_eq!(serve(&mut s, &mut f), Served::NoEvent);
        f.event = true;
        assert_eq!(serve(&mut s, &mut f), Served::Duplicate);
    }

    #[test]
    fn channel_bounds_length_and_polls_without_notify() {
        let mut s = server();
        for len in [0, 3, 5, 24, u32::MAX] {
            let mut f = request(0x14 << 10, &[], 0);
            f.words[LENGTH] = len;
            assert_eq!(serve(&mut s, &mut f), Served::Request);
            assert_eq!(f.words[PAYLOAD], Status::ProtocolError as u32);
            assert!(!f.log.iter().any(|&(i, _)| i == NOTIFY));
        }
        let mut f = request(0x14 << 10, &[], 0);
        reset_channel(&mut f);
        assert_eq!(f.words[STATUS], FREE);
        assert_eq!(f.words[FLAGS], 0);
    }
}
