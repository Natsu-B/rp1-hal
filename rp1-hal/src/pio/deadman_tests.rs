//! Host tests of the dead-man (DESIGN §6.5): a cycle interpreter of the 12 instructions
//! against the timing table of §6.4, the re-arm rule of §6.3, and MMIO records of the driver.
extern crate std;

use super::*;
use crate::pio::{Buffers, CTRL, FLEVEL, FSTAT, sm_reg, tests::block};
use crate::test_mmio::{Trace, record};
use pio_core::{
    InstructionOperands as Op, IrqIndexMode, JmpCondition, MovDestination, MovOperation, MovSource,
    OutDestination, SetDestination,
};
use std::{collections::VecDeque, vec::Vec};

const EXECCTRL: usize = 4;
const SHIFTCTRL: usize = 8;
const TXF0: usize = 0xf000_0014;

/// One SM running [`CODE`] at one instruction per cycle (no delays, no side-set).
///
/// Host writes in cycle `c` (pushes, flag clears) are applied after the instruction of cycle
/// `c`, so the SM sees them from cycle `c + 1`. A `set pins` in cycle `c` changes the pin at the
/// boundary `c + 1`.
#[derive(Clone)]
struct Sim {
    pc: usize,
    x: u32,
    y: u32,
    osr: u32,
    fifo: VecDeque<u32>,
    flag: bool,
    raised: bool,
    pin: bool,
    /// MOV STATUS comparator: TX level below `n` reads all ones.
    n: u8,
    cycle: u64,
    edges: Vec<(u64, bool)>,
    movs: Vec<(u64, bool)>,
}

impl Sim {
    fn new(n: u8) -> Self {
        Self {
            pc: 0,
            x: 0,
            y: 0,
            osr: 0,
            fifo: VecDeque::new(),
            flag: false,
            raised: false,
            pin: false,
            n,
            cycle: 0,
            edges: Vec::new(),
            movs: Vec::new(),
        }
    }

    /// Executes the instruction of the current cycle.
    fn step(&mut self) {
        let op = Op::decode(CODE[self.pc]).unwrap();
        let mut next = self.pc + 1;
        match op {
            Op::SET {
                destination: SetDestination::PINS,
                data,
            } => {
                let level = data & 1 != 0;
                if level != self.pin {
                    self.edges.push((self.cycle + 1, level));
                }
                self.pin = level;
            }
            Op::IRQ {
                clear: false,
                wait: true,
                index: 0,
                index_mode: IrqIndexMode::REL,
            } => {
                if !self.raised {
                    self.flag = true;
                    self.raised = true;
                }
                if self.flag {
                    next = self.pc;
                } else {
                    self.raised = false;
                }
            }
            Op::PULL {
                if_empty: false,
                block,
            } => match self.fifo.pop_front() {
                Some(word) => self.osr = word,
                None if block => next = self.pc,
                // An empty non-blocking pull copies X.
                None => self.osr = self.x,
            },
            Op::OUT {
                destination: OutDestination::Y,
                bit_count: 32,
            } => {
                self.y = self.osr;
                self.osr = 0;
            }
            Op::MOV {
                destination: MovDestination::X,
                op: MovOperation::None,
                source: MovSource::STATUS,
            } => {
                let empty_enough = (self.fifo.len() as u8) < self.n;
                self.movs.push((self.cycle, !empty_enough));
                self.x = if empty_enough { u32::MAX } else { 0 };
            }
            Op::JMP { condition, address } => {
                let taken = match condition {
                    JmpCondition::Always => true,
                    JmpCondition::XIsZero => self.x == 0,
                    JmpCondition::YDecNonZero => {
                        let taken = self.y != 0;
                        self.y = self.y.wrapping_sub(1);
                        taken
                    }
                    other => panic!("unmodelled condition {other:?}"),
                };
                if taken {
                    next = usize::from(address);
                }
            }
            other => panic!("unmodelled instruction {other:?}"),
        }
        // `.wrap` is the last instruction, an unconditional JMP.
        assert!(next < CODE.len());
        self.pc = next;
        self.cycle += 1;
    }

    fn push(&mut self, word: u32) {
        assert!(self.fifo.len() < 8, "push to a full FIFO");
        self.fifo.push_back(word);
    }

    fn run(&mut self, cycles: u64) {
        for _ in 0..cycles {
            self.step();
        }
    }

    /// Runs until the pin goes low or `limit` more cycles pass. Returns the boundary.
    fn until_low(&mut self, limit: u64) -> Option<u64> {
        let edges = self.edges.len();
        for _ in 0..limit {
            self.step();
            if let Some(&(at, _)) = self.edges[edges..].iter().find(|&&(_, level)| !level) {
                return Some(at);
            }
        }
        None
    }

    /// Latched at `irq wait`, as after `start`.
    fn latched(n: u8) -> Self {
        let mut sim = Self::new(n);
        sim.run(2);
        assert!(sim.flag && sim.pc == 1 && !sim.pin);
        sim
    }

    /// r3 + r4 in cycle `self.cycle - 1`: push if empty, clear the flag. Returns that cycle.
    fn rearm(&mut self, token: u32) -> u64 {
        self.step();
        if self.fifo.is_empty() {
            self.push(token);
        }
        self.flag = false;
        self.cycle - 1
    }
}

/// An SM armed with one token, run `d` cycles past the re-arm.
fn armed(token: u32, n: u8, d: u64) -> Sim {
    let mut sim = Sim::latched(n);
    sim.rearm(token);
    sim.run(d);
    sim
}

/// The empty loop takes 3 cycles, a token 5, and Y = N runs out in 3(N + 1) + 2.
#[test]
fn interpreter_matches_the_formula() {
    for token in [1, 2, 3, 7, 100] {
        let mut sim = armed(token, 1, 0);
        let low = sim.until_low(10_000).unwrap();
        // pull block, out y and set pins 1 follow the re-arm cycle.
        let (high, _) = sim.edges[0];
        let first_mov = sim.movs[0].0;
        assert_eq!(first_mov, high);
        assert_eq!(low - first_mov, 3 * (u64::from(token) + 1) + 2);
        let gaps: Vec<_> = sim.movs.windows(2).map(|w| w[1].0 - w[0].0).collect();
        assert!(gaps.iter().all(|&gap| gap == 3), "empty loop {gaps:?}");
    }

    // One token: from the MOV that sees it to the next MOV.
    let mut sim = armed(10, 1, 4);
    sim.step();
    sim.push(10);
    let seen = sim.cycle;
    sim.run(20);
    let movs: Vec<_> = sim.movs.iter().filter(|&&(at, _)| at >= seen).collect();
    assert!(movs[0].1, "the next MOV must see the token");
    assert_eq!(movs[1].0 - movs[0].0, 5);

    let mut tokens = std::vec![1, 2, 3, 4, 5, 6, 9, 12];
    tokens.push(1000);
    for token in tokens {
        last_push_bound(token);
    }
}

/// Over every arrival phase: the last push leaves k words (1–8), and the pin goes low at most
/// `dead_man_bound` = 3N + 5k + 8 cycles after it, which some phase reaches. A push in the cycle
/// of the MOV before the final `jmp y--`, or later, is too late (latency 1–5) and does not extend.
/// Every other push extends: at least bound − 2 with one word, bound − 4 when the word ahead
/// was already found by MOV (its pull, out and jmp remain).
fn last_push_bound(token: u32) {
    let trip = 3 * u64::from(token) + 13;
    let phases: Vec<u64> = if token > 50 {
        (0..40).chain(trip - 40..trip).collect()
    } else {
        (0..trip).collect()
    };
    for queued in 1..=8u8 {
        let (mut min, mut max, mut late, mut runs) = (u64::MAX, 0, 0, 0);
        for &d in &phases {
            for e in 0..=12 {
                let mut sim = armed(token, 1, d);
                if !sim.pin {
                    continue;
                }
                // An earlier single push puts the SM inside `feed` at the last push.
                sim.step();
                sim.push(token);
                sim.run(e);
                if !sim.pin {
                    continue;
                }
                sim.step();
                let last = sim.cycle - 1;
                if sim.fifo.len() >= usize::from(queued) || !sim.pin {
                    continue;
                }
                while sim.fifo.len() < usize::from(queued) {
                    sim.push(token);
                }
                let edges = sim.edges.len();
                let low = sim.until_low(4 * trip + 100).unwrap();
                assert_eq!(sim.edges.len(), edges + 1, "a second edge before the trip");
                let latency = low - last;
                if latency <= 5 {
                    late += 1;
                } else {
                    min = min.min(latency);
                }
                max = max.max(latency);
                runs += 1;
            }
        }
        let bound = dead_man_bound(token, queued);
        let floor = if queued == 1 { bound - 2 } else { bound - 4 };
        assert!(runs > late);
        assert_eq!((min, max), (floor, bound), "N={token} k={queued}");
    }
}

/// The table's 8-word row is 3N + 48 and `dead_man_token` keeps it within the timeout.
#[test]
fn the_token_fits_the_timeout() {
    assert_eq!(dead_man_bound(1, 8), 3 + 48);
    assert_eq!(dead_man_token(10_000, 200_000_000), Some(666_650));
    let bound = dead_man_bound(666_650, 8);
    assert!(bound <= 2_000_000 && bound > 2_000_000 - 3);
    assert_eq!(dead_man_token(0, 200_000_000), None);
    // 51 cycles is the smallest timeout with N = 1.
    assert_eq!(dead_man_token(1, 50_000_000), None);
    assert_eq!(dead_man_token(1, 51_000_000), Some(1));
    assert_eq!(dead_man_token(u32::MAX, u32::MAX), None);
}

/// A steady feed every 3N + 5 cycles never trips in any phase; every 3N + 6 trips in some.
/// (The word found 1 cycle after its push is pulled 2 later and loaded 1 after that; Y then
/// lasts until the MOV 3N + 1 cycles on, and a push must be visible by that MOV.)
#[test]
fn the_feed_interval_has_an_exact_limit() {
    for token in [1, 4, 30] {
        let limit = 3 * u64::from(token) + 5;
        for (gap, trips) in [(limit, false), (limit + 1, true)] {
            let mut tripped = false;
            // The first push lands while the re-arm token's deadline still runs.
            for phase in 0..gap.min(3 * u64::from(token) + 4) {
                let mut sim = armed(token, 1, phase);
                sim.step();
                sim.push(token);
                for _ in 0..20 {
                    sim.run(gap - 1);
                    sim.step();
                    if sim.fifo.len() < 8 {
                        sim.push(token);
                    }
                }
                sim.run(gap);
                tripped |= !sim.pin || sim.edges.len() > 1;
            }
            assert_eq!(tripped, trips, "N={token} gap={gap}");
        }
    }
}

/// The counterexample of §6.1: with STATUS_N = 0 (the old EXECCTRL) every MOV reads 0, every
/// loop feeds from an empty FIFO and the pin stays high. With N = 1 the same run trips.
#[test]
fn status_n_zero_never_trips() {
    let mut sim = armed(5, 0, 0);
    assert_eq!(sim.until_low(100_000), None);
    assert!(sim.pin);
    let mut sim = armed(5, 1, 0);
    assert_eq!(sim.until_low(100), Some(sim.edges[0].0 + 3 * 6 + 2));
}

#[test]
fn restoring_status_n_with_empty_fifo_takes_five_to_nine_cycles() {
    let mut steady = armed(1317, 0, 19);
    for (pc, cycles) in [(5, 5), (6, 9), (9, 8), (10, 7), (11, 6)] {
        assert_eq!(steady.pc, pc);
        assert!(steady.pin && steady.fifo.is_empty());
        let mut restored = steady.clone();
        let start = restored.cycle;
        restored.n = 1;
        assert_eq!(restored.until_low(12), Some(start + cycles));
        steady.step();
    }
    assert_eq!(steady.pc, 5);
}

#[test]
fn a_token_after_the_last_empty_status_read_does_not_extend_the_deadline() {
    let mut sim = armed(1, 1, 0);
    sim.run(8); // The second MOV STATUS has just read an empty FIFO.
    assert_eq!(sim.pc, 6);
    assert!(sim.pin && !sim.flag);
    sim.push(1);
    let saved = sim.cycle;
    assert_eq!(sim.until_low(10), Some(saved + 4));
    sim.run(30);
    assert!(sim.flag && !sim.pin);
    assert_eq!(sim.fifo.len(), 1);
    sim.rearm(1);
    sim.run(5);
    assert!(sim.pin);
    assert!(sim.fifo.is_empty());
}

/// Pushes while latched stay in the FIFO: the SM never passes `irq wait` without the clear.
#[test]
fn a_stale_token_never_rearms() {
    for count in 1..=8 {
        for spacing in [0, 1, 4, 17] {
            let mut sim = armed(3, 1, 0);
            sim.until_low(100).unwrap();
            for _ in 0..count {
                sim.run(spacing);
                sim.step();
                sim.push(3);
            }
            sim.run(10_000);
            assert!(!sim.pin && sim.flag && sim.pc == 1);
            assert_eq!(sim.fifo.len(), count);
            assert_eq!(sim.edges.len(), 2);
        }
    }
}

/// r4 with 0–8 leftover tokens: the pin rises 5 cycles after the clear, stays up for at
/// least one full deadline and falls within the 8-word bound of the clear.
#[test]
fn leftover_tokens_keep_the_bound() {
    for token in [1, 2, 9, 200] {
        for leftover in 0..=8usize {
            let mut sim = armed(token, 1, 0);
            sim.until_low(10_000).unwrap();
            for _ in 0..leftover {
                sim.push(token);
            }
            sim.run(7);
            let clear = sim.rearm(token);
            let low = sim.until_low(10_000).unwrap();
            let (high, level) = sim.edges[sim.edges.len() - 2];
            assert!(level && high - clear == 5);
            let words = leftover.max(1) as u64 - 1;
            assert_eq!(low - high, 5 * words + 3 * (u64::from(token) + 1) + 2);
            assert!(low - clear <= dead_man_bound(token, 8));
        }
    }
}

#[test]
fn program_matches_the_assembler() {
    let assembled = ::pio::pio_asm!(
        ".wrap_target",
        "safe:",
        "set pins, 0",
        "irq wait 0 rel",
        "pull block",
        "out y, 32",
        "set pins, 1",
        "run:",
        "mov x, status",
        "jmp !x, feed",
        "jmp y--, run",
        "jmp safe",
        "feed:",
        "pull noblock",
        "out y, 32",
        "jmp run",
        ".wrap"
    )
    .program;
    let ours = program();
    assert_eq!(&assembled.code[..], &CODE[..]);
    assert_eq!(
        (assembled.wrap.source, assembled.wrap.target),
        (ours.wrap.source, ours.wrap.target)
    );
    let pio = block();
    let installed = pio.install_with(&ours, |_, _| {}).unwrap();
    let r = &installed.requirements;
    assert!(r.status && r.set_pins && !r.out_pins && !r.jmp_pin);
    assert_eq!((r.flags, r.relative_flags), (0, 1));
}

// ---- The driver against recorded MMIO ----

const PAD_OR_CTRL: [core::ops::Range<usize>; 2] =
    [0x400d_0000..0x400e_0000, 0x400f_0000..0x4010_0000];

fn trace() -> Trace {
    let mut trace = Trace::default();
    trace.registers.extend([
        (0x4001_8018, 1), // CLK_SYS_DIV_INT
        (0x4001_8020, 1), // CLK_SYS_SEL: XOSC
        (FSTAT, 0x0f00_0f00),
    ]);
    trace
}

fn pio() -> PIO {
    let mut pio = block();
    pio.clocks = crate::clocks::Clocks::for_test(50_000_000, 50_000_000);
    pio
}

fn uninit<const N: u8>() -> UninitStateMachine<N> {
    unsafe { UninitStateMachine::__new() }
}

fn pin13() -> PioPin<13> {
    unsafe { PioPin::__new() }
}

#[test]
fn status_not_configured_is_refused() {
    record(trace(), || {
        let pio = pio();
        let program = pio.install_dead_man().unwrap();
        let base = || {
            PIOBuilder::from_installed_program(&program.0)
                .pins(Pins::new().output(pin13(), PadConfig::OUTPUT_DEFAULT, InitialOutput::Low))
                .set_pins(13, 1)
        };
        let refused = [
            base(),
            base().mov_status(MovStatus::TxLessThan(0)),
            base().mov_status(MovStatus::TxLessThan(9)),
            base().mov_status(MovStatus::RxLessThan(0)),
            base()
                .buffers(Buffers::OnlyRx)
                .mov_status(MovStatus::TxLessThan(1)),
            base()
                .buffers(Buffers::OnlyTx)
                .mov_status(MovStatus::RxLessThan(1)),
        ];
        for builder in refused {
            let error = builder.build(uninit::<0>()).err().unwrap();
            assert_eq!(*error.error(), BuildError::MovStatus);
        }
        for status in [
            MovStatus::TxLessThan(1),
            MovStatus::TxLessThan(8),
            MovStatus::RxLessThan(8),
        ] {
            let (sm, rx, tx) = base().mov_status(status).build(uninit::<0>()).unwrap();
            let execctrl = read(sm_reg(0, EXECCTRL));
            let (select, n) = match status {
                MovStatus::TxLessThan(n) => (0, n),
                MovStatus::RxLessThan(n) => (1, n),
            };
            assert_eq!(execctrl & 0x3f, select << 5 | u32::from(n));
            let _ = sm.uninit(rx, tx);
        }
        // Joined FIFOs reach 16.
        let (sm, rx, tx) = base()
            .buffers(Buffers::OnlyTx)
            .mov_status(MovStatus::TxLessThan(16))
            .build(uninit::<0>())
            .unwrap();
        assert_eq!(read(sm_reg(0, EXECCTRL)) & 0x3f, 16);
        let _ = sm.uninit(rx, tx);
        // A program without STATUS needs no setting and keeps bits 5..0 clear.
        let nop = pio.install(&::pio::pio_asm!("nop").program).unwrap();
        let (sm, rx, tx) = PIOBuilder::from_installed_program(&nop)
            .build(uninit::<1>())
            .unwrap();
        assert_eq!(read(sm_reg(1, EXECCTRL)) & 0x3f, 0);
        let _ = sm.uninit(rx, tx);
    });
}

/// A register that drops bit 5 (STATUS_SEL) fails the build, as does one that drops a STATUS_N
/// bit or a SHIFTCTRL bit. The SM and its pin come back released.
#[test]
fn execctrl_readback_covers_bit_5() {
    let cases = [
        (sm_reg(2, EXECCTRL), !(1 << 5), MovStatus::RxLessThan(1)),
        (sm_reg(2, EXECCTRL), !1, MovStatus::TxLessThan(1)),
        (sm_reg(2, SHIFTCTRL), !(1 << 19), MovStatus::TxLessThan(1)),
        // EXEC_STALLED is read-only and may read either way.
        (sm_reg(2, EXECCTRL), !0, MovStatus::RxLessThan(1)),
    ];
    for (index, &(register, mask, status)) in cases.iter().enumerate() {
        let mut trace = trace();
        trace.read_masks.insert(register, mask);
        if index == 3 {
            trace.read_ones.insert(register, 1 << 31);
        }
        let trace = record(trace, || {
            let pio = pio();
            let program = pio.install_dead_man().unwrap();
            let result = PIOBuilder::from_installed_program(&program.0)
                .pins(Pins::new().output(pin13(), PadConfig::OUTPUT_DEFAULT, InitialOutput::Low))
                .set_pins(13, 1)
                .mov_status(status)
                .build(uninit::<2>());
            match result {
                Ok(_) => assert_eq!(index, 3),
                Err(failure) => {
                    assert_ne!(index, 3);
                    let ((_, mut pins), error) = failure.into_parts();
                    assert_eq!(error, BuildError::Readback);
                    assert!(pins.take::<13>().is_some());
                    assert_eq!(pio.active[2].get(), 0);
                }
            }
        });
        if index != 3 {
            // Released to RIO with the pad isolated.
            assert_eq!(trace.registers[&crate::gpio::ctrl(13)] & 0x1f, 5);
            assert_eq!(trace.registers[&(0x400f_0004 + 13 * 4)] & 0x80, 0x80);
        }
    }
}

/// After `start`, re-arm, feed and drop write only TXF and IRQ: never a pad, a GPIO CTRL, the
/// PIO CTRL or SM registers. A latched feed writes nothing.
#[test]
fn rearm_never_writes_pad_od() {
    for leftover in 0..=8u32 {
        let mut started = 0;
        let trace = record(trace(), || {
            let pio = pio();
            let program = pio.install_dead_man().unwrap();
            let mut dm = DeadMan::<1>::start(
                &program,
                uninit::<1>(),
                pin13(),
                PadConfig::OUTPUT_DEFAULT,
                100,
            )
            .unwrap();
            started = crate::test_mmio::writes_len();
            assert_eq!(dm.rearm(), Err(Rearm::NotLatched));
            crate::test_mmio::set(IRQ, 1 << 1);
            crate::test_mmio::set(FLEVEL, leftover << 8);
            assert_eq!(dm.feed(), Err(Feed::Tripped));
            assert_eq!(crate::test_mmio::writes_len(), started);
            assert_eq!(dm.rearm(), Ok(()));
            assert_eq!(dm.feed(), Ok(()));
            crate::test_mmio::set(FSTAT, 1 << 17);
            assert_eq!(dm.feed(), Err(Feed::Full));
            // Dropping is part of the check: it must write nothing.
            #[allow(clippy::drop_non_drop)]
            drop(dm);
        });
        let after = &trace.writes[started..];
        let txf = TXF0 + 4;
        let expected: Vec<_> = (leftover == 0)
            .then_some((txf, 100))
            .into_iter()
            .chain([(IRQ, 1 << 1), (txf, 100)])
            .collect();
        assert_eq!(after, &expected[..], "leftover {leftover}");
        for &(address, _) in after {
            assert!(PAD_OR_CTRL.iter().all(|range| !range.contains(&address)));
            assert_ne!(address, CTRL);
        }
    }
}

/// A latch that reads set after the clear is reported, with the clear written once.
#[test]
fn a_latch_set_at_the_read_back_is_still_latched() {
    let mut started = 0;
    let mut trace = trace();
    // The SM latched again before the read back (or the flag does not clear).
    trace.read_ones.insert(IRQ, 1 << 1);
    let trace = record(trace, || {
        let pio = pio();
        let program = pio.install_dead_man().unwrap();
        let mut dm = DeadMan::<1>::start(
            &program,
            uninit::<1>(),
            pin13(),
            PadConfig::OUTPUT_DEFAULT,
            100,
        )
        .unwrap();
        started = crate::test_mmio::writes_len();
        crate::test_mmio::set(FLEVEL, 1 << 8);
        assert_eq!(dm.rearm(), Err(Rearm::StillLatched));
        assert_eq!(dm.feed(), Err(Feed::Tripped));
        // Dropping is part of the check: it must write nothing.
        #[allow(clippy::drop_non_drop)]
        drop(dm);
    });
    assert_eq!(&trace.writes[started..], &[(IRQ, 1 << 1)]);
}

/// `start` leaves the pin as a low PIO output with the pad enabled, latched (flag set by the
/// SM), and refuses a zero token or a builder outside the layout.
#[test]
fn start_checks_the_layout_and_the_token() {
    record(trace(), || {
        let pio = pio();
        let program = pio.install_dead_man().unwrap();
        let start = |token| {
            DeadMan::<1>::start(
                &program,
                uninit::<1>(),
                pin13(),
                PadConfig::OUTPUT_DEFAULT,
                token,
            )
        };
        let error = start(0).err().unwrap();
        assert_eq!(*error.error(), DeadManError::Token);

        let base = || {
            PIOBuilder::from_installed_program(&program.0)
                .pins(Pins::new().output(pin13(), PadConfig::OUTPUT_DEFAULT, InitialOutput::Low))
                .set_pins(13, 1)
                .mov_status(MovStatus::TxLessThan(1))
        };
        let high = || {
            PIOBuilder::from_installed_program(&program.0)
                .pins(Pins::new().output(pin13(), PadConfig::OUTPUT_DEFAULT, InitialOutput::High))
                .set_pins(13, 1)
                .mov_status(MovStatus::TxLessThan(1))
        };
        let mutants = [
            base().autopull(true),
            base().autopush(true),
            base().clock_divisor_fixed_point(2, 0),
            base().buffers(Buffers::OnlyTx),
            base().mov_status(MovStatus::TxLessThan(2)),
            base().set_pins(13, 2),
            high(),
        ];
        for builder in mutants {
            let error = DeadMan::start_with(builder, 13, uninit::<1>(), 5)
                .err()
                .unwrap();
            assert_eq!(*error.error(), DeadManError::Layout);
        }
        let dm = DeadMan::start_with(base(), 13, uninit::<1>(), 5).unwrap();
        // Enabled, OEOVER normal, PIO function; pad driving.
        assert_eq!(read(CTRL) & 0xf, 1 << 1);
        assert_eq!(read(crate::gpio::ctrl(13)) & 0xf01f, 7);
        assert_eq!(read(0x400f_0004 + 13 * 4) & 0x80, 0);
        // SET PINS 0 then SET PINDIRS 1 for the pin.
        let instructions: Vec<_> = crate::test_mmio::writes()
            .into_iter()
            .filter_map(|(address, value)| (address == sm_reg(1, 16)).then_some(value))
            .collect();
        assert!(instructions.windows(2).any(|w| w == [0xe000, 0xe081]));
        // Dropping is part of the check: it must write nothing.
        #[allow(clippy::drop_non_drop)]
        drop(dm);
    });
}
