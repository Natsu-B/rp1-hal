//! The gate model of design §11.4 (M2b): rows B1–B8 over the real code of `safety::gate` and
//! `Watcher::tick`, on two cores with store buffers. The rows are split over instances
//! (`Config::G1` … `Config::G4`); what each checks, and why its domain hides no violation of its
//! rows, is in the acceptance text (docs/protocol.md §11).
//!
//! - **Cores.** Core O (0) runs the owner's calls in its thread, the backstop in its SysTick and
//!   (some instances) trip reports from another interrupt; the two interrupts do not nest.
//!   Core M (1) runs trip reports in its thread and the watcher's tick. An interrupt preempts its
//!   core's thread at any step unless the thread set PRIMASK; a thread never runs while an
//!   interrupt of its core is in progress. A core may stop after any step (then it never runs
//!   again), or fault (it runs the fault handler, then stops).
//! - **Steps.** Every call runs the real code through the replay: one visible access per step
//!   (G4: one call per step). Loads, register readbacks and DSBs are visible; a store joins the
//!   next visible access of its call (nobody sees it before it lands). A load of a word nobody
//!   can change in the instance is not a step of its own.
//! - **Memory.** Per core and destination (shared SRAM, APB) a store FIFO of depth 2. An entry
//!   lands at any step (environment), when its core loads from the same destination, at a DSB of
//!   its core, or when a store finds the FIFO full (the oldest first). Entries of a stopped core
//!   still land. G4 lands every store when it is issued. In G3 every CTRL store is a step of its
//!   own, so the pin words of the two cores interleave word by word; elsewhere a pin store joins
//!   the readback that follows it. The pin properties are checked after every landing too, since
//!   one step may land several stores.
//! - **Arm requests** come from the environment (`LOCAL_ARM`, the watcher runs without a lease).
//! - **Time.** G1–G3: the watcher offers at once and never times out a preparation (the health
//!   input reaches the same transitions), and the backstop always sees `MON_BEAT` move (stalls
//!   are G4's). G2 advances the owner's clock independently of the PWM. The settle deadline
//!   requires delivery and a PWM update of already issued writes. G4 has a clock in units of
//!   S/4: the ticks are due every S and enter
//!   0..=S late, the backstop's stall limit is 4S, a starvation lasts at most 8S.
//! - **Normal form.** Arms are renumbered against the watcher's arm W: 0, older than W − 1,
//!   W − 1, W, W + 1 (`PERMIT` holds 0, W − 1 or W, asserted in every state, so no comparison
//!   is lost). Latch counts and `MON_BEAT` values are renumbered by rank per word family.
//!
//! Values in a counterexample are those of the normal form.
extern crate std;
use super::explore::{Limits, Model, Outcome, explore};
use super::mutation::{self, Mutation};
use super::pack::{BASE, Pack, Unpack};
use super::replay::Cursor;
use crate::safety::gate::*;
use crate::safety::lease::{self, State, Timing, Watcher};
use crate::status::CoreState;
use core::fmt;
use std::format;
use std::string::String;
use std::vec::Vec;

/// Core indexes.
const O: usize = 0;
const M: usize = 1;
/// FIFO destinations.
const SRAM: usize = 0;
const APB: usize = 1;

const EN: SafePin = SafePin {
    gpio: 4,
    funcsel: 5,
    safe_high: false,
    pad: 0x56,
};
const X: SafePin = SafePin {
    gpio: 12,
    funcsel: 3,
    safe_high: false,
    pad: 0x56,
};
const PINS_EN: Pins<'static> = Pins {
    enable: EN,
    outputs: &[],
};
const PINS_X: Pins<'static> = Pins {
    enable: EN,
    outputs: &[X],
};
/// The PWM compare register (any address outside IO_BANK0 and PADS).
const PWM_ADDR: u32 = 0x4009_8014;
/// A wrong whole-word write: OUTOVER = 1 (drive the peripheral's inverse).
const STRAY: u32 = 5 | 1 << 12;

/// SRAM words.
const LATCH: [usize; 2] = [0, 1];
const ACKED: [usize; 2] = [2, 3];
const PERMIT: usize = 4;
const PREP: usize = 5;
const BEAT: usize = 6;
const PREPARED: usize = 7;
const LOCAL_ARM: usize = 8;
const STATE: [usize; 2] = [9, 10];
const WORDS: usize = 11;
fn index(word: Word) -> usize {
    match word {
        Word::Latch(c) => LATCH[c],
        Word::Acked(c) => ACKED[c],
        Word::Permit => PERMIT,
        Word::Prep => PREP,
        Word::MonBeat => BEAT,
        Word::Prepared => PREPARED,
        Word::LocalArm => LOCAL_ARM,
        Word::State(c) => STATE[c],
    }
}
const WORD_NAMES: [&str; WORDS] = [
    "LATCH0",
    "LATCH1",
    "ACKED0",
    "ACKED1",
    "PERMIT",
    "PREP",
    "MON_BEAT",
    "PREPARED",
    "LOCAL_ARM",
    "STATE0",
    "STATE1",
];
/// What a word holds, for the renumbering.
fn word_kind(i: usize) -> Kind {
    match i {
        0 | 2 => Kind::Latch(0),
        1 | 3 => Kind::Latch(1),
        PERMIT | PREP | PREPARED | LOCAL_ARM => Kind::Arm,
        BEAT => Kind::Beat,
        _ => Kind::Plain,
    }
}

/// APB registers.
const EN_CTRL: usize = 0;
const EN_PAD: usize = 1;
const X_CTRL: usize = 2;
const X_PAD: usize = 3;
const PWM: usize = 4;
const REGS: usize = 5;
/// An APB FIFO entry through the SET alias.
const ALIAS: u8 = 8;
fn register(addr: u32) -> (usize, bool) {
    let alias = addr & SET_ALIAS != 0 && addr != PWM_ADDR;
    let addr = if alias { addr - SET_ALIAS } else { addr };
    let r = match addr {
        a if a == EN.ctrl() => EN_CTRL,
        a if a == EN.pad_addr() => EN_PAD,
        a if a == X.ctrl() => X_CTRL,
        a if a == X.pad_addr() => X_PAD,
        PWM_ADDR => PWM,
        _ => unreachable!("register {addr:#x}"),
    };
    (r, alias)
}
const REG_NAMES: [&str; REGS] = ["EN_CTRL", "EN_PAD", "X_CTRL", "X_PAD", "PWM"];

/// A PWM command: 0 = IDLE, else the arm of the snapshot it was computed from and the `PERMIT`
/// the owner read last before applying it.
const ACTIVE: u32 = 1 << 16;
fn command(snapshot: u32, permit: u32) -> u32 {
    ACTIVE | snapshot << 8 | permit
}
fn command_arms(c: u32) -> (u32, u32) {
    (c >> 8 & 0xff, c & 0xff)
}

#[derive(Clone, Copy, Debug)]
struct Config {
    name: &'static str,
    /// A clock in units of S/4 (G4).
    timed: bool,
    pins: &'static Pins<'static>,
    /// The owner's thread reports trips.
    owner_trips: bool,
    /// An interrupt of core O reports trips too (it preempts the owner's thread).
    owner_isr_trips: bool,
    /// The monitor core's thread reports trips.
    monitor_trips: bool,
    /// The owner core's SysTick runs the backstop.
    backstop: bool,
    /// The owner drives commands to a PWM (and applies IDLE when preparing).
    drive: bool,
    /// The environment lands a trip report (`LATCH[c] + 1`) without its FORCE.
    env_reports: bool,
    /// Cores that may stop (or fault, with `faults`).
    stops: u8,
    /// Only this core may stop or fault.
    stop_core: Option<usize>,
    faults: bool,
    /// One monitor starvation of at most 8S (G4; counts as the one fault).
    starve: bool,
    /// One wrong write to a pin's CTRL.
    stray: bool,
    /// Stores go through the FIFOs; otherwise each lands when it is issued.
    fifo: bool,
    /// A call runs to its end in one step (a core stops only between calls).
    atomic: bool,
    /// Each pin store is a step of its own (otherwise it joins the readback that follows).
    pin_steps: bool,
    /// Report the first state "Armed, every report known, EN forced, nothing in flight" (the
    /// state only the pin audit repairs; F3 of the M2b review).
    probe_forced_armed: bool,
}
impl Config {
    const BASE: Config = Config {
        name: "",
        timed: false,
        pins: &PINS_EN,
        owner_trips: false,
        owner_isr_trips: false,
        monitor_trips: false,
        backstop: false,
        drive: false,
        env_reports: false,
        stops: 0,
        stop_core: None,
        faults: false,
        starve: false,
        stray: false,
        fifo: true,
        atomic: false,
        pin_steps: false,
        probe_forced_armed: false,
    };
    /// Trip against release: B1, B5, B2 (EN and PERMIT). The owner's thread reports; one core
    /// stops.
    const G1: Config = Config {
        name: "G1",
        owner_trips: true,
        backstop: true,
        stops: 1,
        ..Config::BASE
    };
    /// G1 with reports from an interrupt of core O as well, and only core O may stop. With the
    /// next one: every run of "G1 with interrupt reports" (4.25M states as one row, above 80 %
    /// of the limit); a run stops at most one core, and each half keeps every actor.
    const G1_ISR_O_STOPS: Config = Config {
        name: "G1 interrupt reports, O stops",
        owner_isr_trips: true,
        stop_core: Some(O),
        ..Config::G1
    };
    const G1_ISR_M_STOPS: Config = Config {
        name: "G1 interrupt reports, M stops",
        owner_isr_trips: true,
        stop_core: Some(M),
        ..Config::G1
    };
    /// G1 with a fault (of either core) instead of a stop.
    const G1_FAULTS: Config = Config {
        name: "G1 faults",
        faults: true,
        ..Config::G1
    };
    /// G1 with the watcher core's reports instead of the owner's.
    const G1_MONITOR: Config = Config {
        name: "G1 watcher reports",
        owner_trips: false,
        monitor_trips: true,
        ..Config::G1
    };
    /// Commands: B2 (the command in the release window), B3, B4.
    const G2: Config = Config {
        name: "G2",
        drive: true,
        env_reports: true,
        ..Config::BASE
    };
    /// Pins: B7.
    const G3: Config = Config {
        name: "G3",
        pins: &PINS_X,
        owner_trips: true,
        stray: true,
        pin_steps: true,
        ..Config::BASE
    };
    /// Time: B6.
    const G4: Config = Config {
        name: "G4",
        timed: true,
        backstop: true,
        stops: 1,
        starve: true,
        fifo: false,
        atomic: true,
        ..Config::BASE
    };
    /// B8: G4 with both cores allowed to stop.
    const G4_TWO_STOPS: Config = Config {
        name: "G4 two stops",
        stops: 2,
        starve: false,
        ..Config::G4
    };

    /// The watcher's times: offers at once, no preparation limit (period S with a clock).
    fn timing(&self) -> Timing {
        if self.timed {
            // The offer gap and the preparation limit only delay or withdraw an arm; B6 is
            // about the outputs once the watcher stops, whatever it did before.
            Timing {
                period: S,
                lease: 0,
                prepare: u64::MAX,
                offer_gap: 0,
            }
        } else {
            Timing {
                period: 1,
                lease: 0,
                prepare: u64::MAX,
                offer_gap: 0,
            }
        }
    }
    /// The backstop's stall limit (4S).
    fn stall(&self) -> u64 {
        if self.timed { 4 * S } else { 1 }
    }
}

/// G4: S in units, the tick delays M and M', the progress limit P, the starvation limit.
const S: u64 = 4;
const DELAY: u64 = S;
const PROGRESS: u64 = S;
const STARVE: u64 = 8 * S;
/// B6: EN is safe this long after the last `MON_BEAT` landed, when the watcher stopped or
/// starves: 4S to see the stall, 2S + 2M' for the two backstop ticks around it (design §10).
const MONITOR_BOUND: u64 = 6 * S + 2 * DELAY;
/// B6: after the owner stopped: P + 2S + 2M.
const OWNER_BOUND: u64 = PROGRESS + 2 * S + 2 * DELAY;

/// What a loaded value is, for the renumbering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Kind {
    #[default]
    Plain,
    Arm,
    Latch(u8),
    Beat,
    Clock,
}
fn kind_code(kind: Kind) -> u64 {
    match kind {
        Kind::Plain => 0,
        Kind::Arm => 1,
        Kind::Beat => 2,
        Kind::Latch(c) => 3 + u64::from(c),
        Kind::Clock => 5,
    }
}
fn kind_of(code: u64) -> Kind {
    match code {
        0 => Kind::Plain,
        1 => Kind::Arm,
        2 => Kind::Beat,
        5 => Kind::Clock,
        c => Kind::Latch(c as u8 - 3),
    }
}
type Replay = super::replay::Replay<Kind>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Fifo {
    len: u8,
    /// (target, value): an SRAM word index, or a register index (| `ALIAS`).
    entries: [(u8, u32); 2],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Call {
    #[default]
    Service,
    /// The snapshot's arm is `marks[0]` of the replay.
    Drive,
    Trip,
}
const CALLS: [Call; 3] = [Call::Service, Call::Drive, Call::Trip];

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Core {
    stopped: bool,
    thread: Option<(Call, Replay)>,
    /// The core's SysTick handler in progress (watcher tick on M, backstop on O).
    isr: Option<Replay>,
    /// The fault handler in progress.
    fault: Option<Replay>,
    masked: bool,
    /// B1: the SysTick handler in progress started with a report the grant does not cover (of
    /// this core for the backstop, of either core for the watcher's tick).
    watch: bool,
    /// The interrupt in progress is a trip (`Ctx::IsrTrip`), not the SysTick handler.
    isr_trip: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Observers {
    /// The watcher issued a RUN word and its `PERMIT = A` has not landed (or the tick ended
    /// without one).
    window: bool,
    /// A FORCE store of core O landed on a pin during the window (B7: the glitch).
    forced_in_window: bool,
    /// B5: the latches the current offer knows, fixed when it was offered.
    grant: [u32; 2],
    /// B5: the latches when the release's EN word landed, if it did in this tick.
    latch_at_run: Option<[u32; 2]>,
    /// B7: per core, a FORCE stored EN and nothing but it has landed on EN since.
    en_check: [Option<bool>; 2],
    /// G4: units since `MON_BEAT` last landed, and since the owner stopped.
    beat_age: u8,
    owner_stop_age: Option<u8>,
    /// B6: the backstop saw a stall while the watcher offered, prepared or held this arm (0 if
    /// it did not); `stall_tick`: the tick in progress started after that.
    stall_arm: Option<u32>,
    stall_tick: bool,
    /// B9: a fault handler ended.
    fault_done: bool,
    fault: Option<String>,
}

/// Which pin properties the instance checks (constant, not packed).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Checks {
    /// B2 (the command), B3, B4.
    commands: bool,
    /// B7.
    pins: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct World {
    checks: Checks,
    sram: [u32; WORDS],
    regs: [u32; REGS],
    /// What the PWM shows (its compare register as of the last period boundary).
    shown: u32,
    fifo: [[Fifo; 2]; 2],
    watcher: Watcher,
    owner: Owner,
    backstop: Backstop,
    cores: [Core; 2],
    /// G4: now − the time the next tick is due, for the watcher and the backstop.
    due: [i8; 2],
    /// G4: the watcher starves since this many units.
    starving: Option<u8>,
    /// Faults used (stops, a fault, a starvation) and whether the stray write happened.
    faults: u8,
    stray_done: bool,
    obs: Observers,
}

/// One step, for counterexamples.
#[derive(Clone, Copy)]
struct Step {
    actor: &'static str,
    call: &'static str,
    access: &'static str,
    value: u32,
}
impl fmt::Debug for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:9} {:12} {} {:#x}",
            self.actor, self.call, self.access, self.value
        )
    }
}
fn env(call: &'static str, value: u32) -> Step {
    Step {
        actor: "env",
        call,
        access: "",
        value,
    }
}

impl World {
    fn running(&self, c: usize) -> bool {
        !self.cores[c].stopped
    }
    /// The oldest entry of `fifo[core][dest]` lands.
    fn land(&mut self, core: usize, dest: usize) {
        let fifo = &mut self.fifo[core][dest];
        let (target, value) = fifo.entries[0];
        fifo.entries[0] = fifo.entries[1];
        fifo.entries[1] = (0, 0);
        fifo.len -= 1;
        if dest == SRAM {
            let i = target as usize;
            self.sram[i] = value;
            match i {
                PERMIT if value != 0 => self.obs.window = false,
                BEAT => self.obs.beat_age = 0,
                _ => {}
            }
            if i == PERMIT {
                self.check_pins();
            }
            return;
        }
        let (r, alias) = (target as usize & 7, target & ALIAS != 0);
        let value = if alias { self.regs[r] | value } else { value };
        self.regs[r] = value;
        let forcing = alias || value == EN.safe_ctrl() || value == X.safe_ctrl();
        if matches!(r, EN_CTRL | X_CTRL) && forcing && core == O && self.obs.window {
            self.obs.forced_in_window = true;
        }
        if r == EN_CTRL && value == EN.run_ctrl() {
            for check in self.obs.en_check.iter_mut().flatten() {
                *check = false;
            }
            if core == M {
                self.obs.latch_at_run = Some([self.sram[LATCH[0]], self.sram[LATCH[1]]]);
            }
        }
        self.check_pins();
    }
    fn drain(&mut self, core: usize, dest: usize) {
        while self.fifo[core][dest].len > 0 {
            self.land(core, dest);
        }
    }
    fn push(&mut self, core: usize, dest: usize, target: u8, value: u32, fifo: bool) {
        if self.fifo[core][dest].len == 2 {
            self.land(core, dest);
        }
        let f = &mut self.fifo[core][dest];
        f.entries[f.len as usize] = (target, value);
        f.len += 1;
        if !fifo {
            self.land(core, dest);
        }
    }
    /// The properties of the pins (B2, B3, B4, B7): checked after every step and every landing
    /// of a register or of `PERMIT`, since a step may land several stores.
    fn pin_fault(&self) -> Option<String> {
        let (w, config) = (self, self.checks);
        let en_on = w.regs[EN_CTRL] == EN.run_ctrl();
        let tick = w.cores[M].isr.is_some() && w.running(M);
        // B2: EN on without PERMIT only during a release, a trip of the watcher, or after the
        // watcher's core stopped (bounded by B6).
        if en_on
            && w.sram[PERMIT] == 0
            && !(tick || w.obs.window || !w.running(M) || w.cores[M].fault.is_some())
        {
            return Some(String::from("B2: EN on with PERMIT 0 outside a release"));
        }
        // B9: once a fault handler ended, EN is on only while a release runs on a running
        // watcher core (whose m4 then sees the fault).
        let releasing = w.running(M) && (w.obs.window || tick);
        if w.obs.fault_done && en_on && !releasing {
            return Some(String::from("B9: EN on after a fault handler ended"));
        }
        if config.commands && en_on {
            let commanded = w.commanded();
            if w.obs.window && commanded != 0 {
                return Some(format!(
                    "B2: command {commanded:#x} written during the release"
                ));
            }
            if w.shown != 0 {
                let (snapshot, permit) = command_arms(w.shown);
                if snapshot != permit {
                    return Some(format!(
                        "B3: the pins show a command of snapshot {snapshot} under PERMIT {permit}"
                    ));
                }
                if permit != w.watcher.arm {
                    return Some(format!(
                        "B4: the pins show a command of arm {permit} after the release of {}",
                        w.watcher.arm
                    ));
                }
            }
        }
        // B7: EN on only with X released, except while a FORCE and a release overlap.
        if config.pins
            && en_on
            && w.regs[X_CTRL] == X.safe_ctrl()
            && !(w.obs.window && w.obs.forced_in_window)
        {
            return Some(String::from("B7: EN on while X is forced"));
        }
        None
    }
    fn check_pins(&mut self) {
        if self.obs.fault.is_none() {
            self.obs.fault = self.pin_fault();
        }
    }
    /// The last command the owner wrote, landed or not.
    fn commanded(&self) -> u32 {
        let fifo = &self.fifo[O][APB];
        fifo.entries[..fifo.len as usize]
            .iter()
            .rev()
            .find(|(t, _)| *t as usize == PWM)
            .map_or(self.regs[PWM], |&(_, v)| v)
    }
    /// B1: a report the grant does not cover, of this core for the backstop and of either
    /// core for the watcher's tick.
    fn uncovered(&self, c: usize, ctx: Ctx) -> bool {
        let of = |c: usize| self.sram[LATCH[c]] != self.watcher.acked[c];
        match ctx {
            Ctx::Tick => of(0) || of(1),
            _ => of(c),
        }
    }
    /// No RUN word of the watcher is still in its FIFO, and no tick or release runs on a running
    /// watcher core (a release finds every landed report at m4).
    fn settled_release(&self) -> bool {
        let f = &self.fifo[M][APB];
        let in_flight = f.entries[..f.len as usize]
            .iter()
            .any(|&(t, v)| t as usize == EN_CTRL && v == EN.run_ctrl());
        let ticking = self.cores[M].isr.is_some();
        !in_flight && !((self.obs.window || ticking) && self.running(M))
    }
    fn any_fifo(&self) -> bool {
        self.fifo.iter().flatten().any(|f| f.len > 0)
    }
}

/// Which code a step runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctx {
    Tick,
    Backstop,
    Owner(Call),
    MonitorTrip,
    /// A trip from an interrupt of core O (another context than the owner's).
    IsrTrip,
    Fault,
}

/// The real code's view during one step of core `core`.
struct Run<'a> {
    w: &'a mut World,
    replay: &'a mut Replay,
    config: &'a Config,
    core: usize,
    ctx: Ctx,
    cursor: Cursor,
    last_permit: u32,
    /// B3b: `PERMIT` when the owner's command function returned, in the run where it runs for
    /// real (the step after d1 read it).
    permit_after_f: Option<u32>,
}
impl Run<'_> {
    fn access(
        &mut self,
        name: &'static str,
        visible: bool,
        load: Option<Kind>,
        apply: impl FnOnce(&mut World, &mut Replay) -> u32,
    ) -> u32 {
        self.cursor
            .access(self.replay, self.w, name, visible, load, apply)
    }
}
impl Io for Run<'_> {
    fn load(&mut self, word: Word) -> u32 {
        let (core, i) = (self.core, index(word));
        let name = [
            "load LATCH0",
            "load LATCH1",
            "load ACKED0",
            "load ACKED1",
            "load PERMIT",
            "load PREP",
            "load MON_BEAT",
            "load PREPARED",
            "load LOCAL_ARM",
            "load STATE0",
            "load STATE1",
        ][i];
        let config = self.config;
        // A word nobody can change in this instance is read without a step of its own.
        let visible = match i {
            1 => config.monitor_trips || config.env_reports,
            9 | 10 => config.faults,
            _ => true,
        };
        // Without a clock the backstop's MON_BEAT is a choice (`marks[1]`: 1 = it moved), and
        // the watcher's beat is not kept: any order of the two ticks is a run of the model.
        let free_beat = i == BEAT && !config.timed;
        let value = self.access(name, visible, Some(word_kind(i)), |w, r| {
            w.drain(core, SRAM);
            if free_beat {
                return if core == O { r.marks[1] } else { 0 };
            }
            w.sram[i]
        });
        if word == Word::Permit {
            self.last_permit = value;
        }
        value
    }
    fn store(&mut self, word: Word, value: u32) {
        let (core, i, fifo) = (self.core, index(word), self.config.fifo);
        let kept = !(i == BEAT && !self.config.timed);
        self.access("store", false, None, |w, _| {
            if kept {
                w.push(core, SRAM, i as u8, value, fifo);
            }
            value
        });
    }
    fn write_reg(&mut self, addr: u32, value: u32) {
        let (core, ctx, fifo) = (self.core, self.ctx, self.config.fifo);
        let (r, alias) = register(addr);
        // G3: every CTRL word is a step of its own, so the two cores' words interleave. A PADS
        // word (always the same value) joins the next step.
        let visible = self.config.pin_steps && matches!(r, EN_CTRL | X_CTRL);
        let name = [
            "store EN_CTRL",
            "store EN_PAD",
            "store X_CTRL",
            "store X_PAD",
            "store",
        ][r];
        self.access(name, visible, None, |w, _| {
            // The window opens at the first RUN word of a release.
            if ctx == Ctx::Tick
                && (value == EN.run_ctrl() || value == X.run_ctrl())
                && !w.obs.window
            {
                w.obs.window = true;
                w.obs.forced_in_window = false;
            }
            if r == EN_CTRL && (alias || value == EN.safe_ctrl()) {
                w.obs.en_check[core] = Some(true);
            }
            let target = r as u8 | if alias { ALIAS } else { 0 };
            w.push(core, APB, target, value, fifo);
            value
        });
    }
    fn read_reg(&mut self, addr: u32) -> u32 {
        let core = self.core;
        let (r, _) = register(addr);
        let check = self.config.stray;
        let name = [
            "readback EN_CTRL",
            "readback EN_PAD",
            "readback X_CTRL",
            "readback X_PAD",
            "readback",
        ][r];
        // Every CTRL store lands at the latest in the step of its own readback; a PADS readback
        // (always the same value) joins the next step. The gate never uses the value, so it is
        // not a load of the replay.
        let visible = matches!(r, EN_CTRL | X_CTRL);
        self.access(name, visible, None, |w, _| {
            w.drain(core, APB);
            let value = w.regs[r];
            if r == EN_CTRL {
                if check && w.obs.en_check[core] == Some(true) && value != EN.safe_ctrl() {
                    w.obs.fault.get_or_insert(format!(
                        "B7: EN reads {value:#x} after a FORCE of core {core}"
                    ));
                }
                w.obs.en_check[core] = None;
            }
            value
        })
    }
    fn dsb(&mut self) {
        let core = self.core;
        self.access("dsb", true, None, |w, _| {
            w.drain(core, SRAM);
            w.drain(core, APB);
            0
        });
    }
    fn mask(&mut self) -> bool {
        let core = self.core;
        self.access("mask", false, Some(Kind::Plain), |w, _| {
            let was = w.cores[core].masked;
            w.cores[core].masked = true;
            u32::from(was)
        }) != 0
    }
    fn unmask(&mut self, was: bool) {
        let core = self.core;
        self.access("unmask", false, None, |w, _| {
            w.cores[core].masked = was;
            0
        });
    }
}
impl MonitorIo for Run<'_> {
    fn lease(&mut self) -> u32 {
        unreachable!("the gate model runs without a lease")
    }
    /// Linux reads these; no reader in this model.
    fn publish(&mut self, _: lease::Word, _: u32) {}
    fn healthy(&mut self, _: [u32; 2]) -> bool {
        self.access("health", false, Some(Kind::Plain), |_, r| r.marks[0]) != 0
    }
}
impl Outputs for Run<'_> {
    type Command = u32;
    const IDLE: u32 = 0;
    fn apply(&mut self, c: u32) {
        if !self.config.drive {
            return;
        }
        let (permit, fifo, after_f) = (self.last_permit, self.config.fifo, self.permit_after_f);
        self.access("store", false, None, |w, r| {
            // B3b: a command whose function returned after PERMIT moved is not written.
            if c != 0 && after_f.is_some_and(|p| p != r.loads[0]) {
                w.obs.fault.get_or_insert(String::from(
                    "B3b: a command is written after PERMIT changed while it was computed",
                ));
            }
            let value = if c == 0 { 0 } else { c | permit };
            w.push(O, APB, PWM as u8, value, fifo);
            value
        });
    }
    fn now(&mut self) -> u64 {
        // Clock ages are relative to BASE and saturate at one settle interval.
        let age = self.access("clock", false, Some(Kind::Clock), |_, _| 0);
        BASE - u64::from(age)
    }
    fn settle(&self) -> u64 {
        u64::from(self.config.drive)
    }
}

struct GateModel {
    config: Config,
}
impl GateModel {
    fn fault(w: &mut World, message: String) {
        w.obs.fault.get_or_insert(message);
    }

    /// Run one step of `ctx` on core `c`, starting a call with `marks` if none is in progress.
    fn step(&self, w: &World, c: usize, ctx: Ctx, marks: [u32; 3], next: &mut Vec<(Step, World)>) {
        let config = &self.config;
        let mut n = w.clone();
        // B1 watches a SysTick that starts after the report landed and every RUN word too.
        let watch = n.uncovered(c, ctx) && n.settled_release();
        let core = &mut n.cores[c];
        let fresh = Replay {
            marks,
            ..Replay::default()
        };
        let starts;
        let mut replay = match ctx {
            Ctx::Tick | Ctx::Backstop | Ctx::IsrTrip => {
                starts = core.isr.is_none();
                core.isr.unwrap_or(fresh)
            }
            Ctx::Fault => {
                starts = false;
                core.fault.unwrap()
            }
            Ctx::Owner(_) | Ctx::MonitorTrip => {
                starts = core.thread.is_none();
                core.thread.map_or(fresh, |(_, r)| r)
            }
        };
        // B6 (with a clock): the backstop sees the stall in this call; the arm the watcher has
        // now must be left by the first tick that starts after the call.
        let stall_seen = config.timed
            && starts
            && ctx == Ctx::Backstop
            && !n.backstop.stalled
            && n.sram[BEAT] == n.backstop.beat
            && BASE - n.backstop.since >= config.stall();
        if stall_seen {
            let live = matches!(
                n.watcher.state,
                State::Idle | State::Preparing | State::Armed
            );
            n.obs.stall_arm = Some(if live { n.watcher.arm } else { 0 });
        }
        let core = &mut n.cores[c];
        if starts && ctx == Ctx::IsrTrip {
            core.isr = Some(Replay::default());
            core.isr_trip = true;
        }
        if starts && matches!(ctx, Ctx::Tick | Ctx::Backstop) {
            // In progress from its first access on (the pin checks look at it).
            core.isr = Some(Replay::default());
            core.watch = watch;
            if ctx == Ctx::Tick {
                n.obs.latch_at_run = None;
                n.obs.stall_tick = n.obs.stall_arm.is_some() && n.cores[O].isr.is_none();
            }
        }
        let timing = config.timing();
        let pins = config.pins;
        let permit_after_f =
            (ctx == Ctx::Owner(Call::Drive) && replay.done == 1).then_some(n.sram[PERMIT]);
        // With `atomic`, the call runs to its end in this step.
        let (mut watcher, mut owner, mut backstop, mut name);
        let (mut stopped, mut visible, mut access, mut value);
        loop {
            (watcher, owner, backstop) = (n.watcher.clone(), n.owner, n.backstop);
            let mut run = Run {
                w: &mut n,
                replay: &mut replay,
                config,
                core: c,
                ctx,
                cursor: Cursor::default(),
                last_permit: 0,
                permit_after_f,
            };
            name = match ctx {
                Ctx::Tick => {
                    monitor_tick(&mut watcher, &timing, &mut run, pins, BASE);
                    "tick"
                }
                Ctx::Backstop => {
                    let now = BASE + u64::from(run.replay.marks[0]);
                    backstop.tick(&mut run, pins, config.stall(), now);
                    "backstop"
                }
                Ctx::Owner(Call::Service) => {
                    owner.service(&mut run);
                    "service"
                }
                Ctx::Owner(Call::Drive) => {
                    let snapshot = run.replay.marks[0];
                    let tag = Tag {
                        generation: owner.session,
                        arm: snapshot,
                    };
                    let _ = owner.drive(&mut run, tag, || command(snapshot, 0));
                    "drive"
                }
                Ctx::Owner(Call::Trip) | Ctx::MonitorTrip | Ctx::IsrTrip => {
                    report_trip(&mut run, pins, c);
                    "trip"
                }
                Ctx::Fault => {
                    fault(&mut run, pins, c);
                    "fault"
                }
            };
            (stopped, visible, (access, value)) =
                (run.cursor.stopped, run.cursor.visible, run.cursor.access);
            if !(stopped && config.atomic) {
                break;
            }
            replay.done = visible;
        }
        let actor = match (c, ctx) {
            (_, Ctx::Fault) => ["O fault", "M fault"][c],
            (O, Ctx::Backstop) => "O systick",
            (O, Ctx::IsrTrip) => "O isr",
            (O, _) => "O thread",
            (_, Ctx::Tick) => "M tick",
            _ => "M thread",
        };
        let core = &mut n.cores[c];
        if stopped {
            replay.done = visible;
            match ctx {
                Ctx::Tick | Ctx::Backstop | Ctx::IsrTrip => core.isr = Some(replay),
                Ctx::Fault => core.fault = Some(replay),
                Ctx::Owner(call) => core.thread = Some((call, replay)),
                Ctx::MonitorTrip => core.thread = Some((Call::Trip, replay)),
            }
        } else {
            match ctx {
                Ctx::Tick | Ctx::Backstop => core.isr = None,
                Ctx::IsrTrip => (core.isr, core.isr_trip) = (None, false),
                Ctx::Fault => {
                    core.fault = None;
                    core.stopped = true;
                    n.obs.fault_done = true;
                }
                _ => core.thread = None,
            }
            let watch = core.watch;
            if config.timed && matches!(ctx, Ctx::Tick | Ctx::Backstop) {
                n.due[c] -= S as i8;
            }
            match ctx {
                Ctx::Tick => self.after_tick(&mut n, watcher),
                Ctx::Backstop => {
                    n.backstop = backstop;
                }
                Ctx::Owner(_) => n.owner = owner,
                _ => {}
            }
            // B1: the core's SysTick ended after a report it started with is still not covered.
            // A release in progress on a running watcher core finds the report at m4; a RUN word
            // still in the watcher core's FIFO lands later, and the next SysTick forces again.
            // Not in G3: its stray write breaks EN on purpose, and G3 claims only B7.
            if matches!(ctx, Ctx::Tick | Ctx::Backstop)
                && !config.stray
                && watch
                && n.uncovered(c, ctx)
                && n.regs[EN_CTRL] != EN.safe_ctrl()
                && n.settled_release()
            {
                Self::fault(
                    &mut n,
                    format!("B1: a report is not covered and EN is on after a SysTick of core {c}"),
                );
            }
        }
        let step = Step {
            actor,
            call: name,
            access,
            value,
        };
        next.push((step, self.normal(n)));
    }

    /// The checks of a whole tick of the watcher.
    fn after_tick(&self, n: &mut World, watcher: Watcher) {
        let before = core::mem::replace(&mut n.watcher, watcher);
        let after = &n.watcher;
        if after.arm != before.arm {
            n.obs.grant = after.acked;
        }
        // B5: the release of A saw its EN land only with reports the offer of A knew.
        if after.state == State::Armed && before.state != State::Armed {
            match n.obs.latch_at_run {
                Some(latches) if latches[0] <= n.obs.grant[0] && latches[1] <= n.obs.grant[1] => {}
                latches => {
                    let message = format!(
                        "B5: Armed({}) with the latches {latches:?} at its EN, the offer knew {:?}",
                        after.arm, n.obs.grant
                    );
                    Self::fault(n, message);
                }
            }
        }
        // B6: the first tick that starts after a stall the backstop saw leaves the arm it had.
        if n.obs.stall_tick {
            let arm = n.obs.stall_arm.take().unwrap();
            n.obs.stall_tick = false;
            let live = matches!(
                n.watcher.state,
                State::Idle | State::Preparing | State::Armed
            );
            if live && arm != 0 && n.watcher.arm == arm {
                let message = format!(
                    "B6: the first tick after a stall ends in {:?}({arm})",
                    n.watcher.state
                );
                Self::fault(n, message);
            }
        }
        let pending_permit = {
            let f = &n.fifo[M][SRAM];
            f.entries[..f.len as usize]
                .iter()
                .any(|&(t, v)| t as usize == PERMIT && v != 0)
        };
        if !pending_permit {
            n.obs.window = false;
        }
    }

    fn core_steps(&self, w: &World, c: usize, next: &mut Vec<(Step, World)>) {
        let config = &self.config;
        let core = &w.cores[c];
        if core.stopped {
            return;
        }
        if core.fault.is_some() {
            return self.step(w, c, Ctx::Fault, [0; 3], next);
        }
        let isr = if c == M { Ctx::Tick } else { Ctx::Backstop };
        let has_isr = c == M || config.backstop;
        if core.isr.is_some() {
            let ctx = if core.isr_trip { Ctx::IsrTrip } else { isr };
            return self.step(w, c, ctx, [0; 3], next);
        }
        if c == O && config.owner_isr_trips && !core.masked {
            self.step(w, c, Ctx::IsrTrip, [0; 3], next);
        }
        if has_isr && !core.masked && self.isr_may_start(w, c) {
            if c == M {
                // The owner stopped P ago: its progress deadline has passed.
                let late = w
                    .obs
                    .owner_stop_age
                    .is_some_and(|a| u64::from(a) >= PROGRESS);
                for healthy in [true, false] {
                    if !(healthy && late) {
                        self.step(w, c, isr, [u32::from(healthy), 0, 0], next);
                    }
                }
            } else {
                if config.timed {
                    self.step(w, c, isr, [0; 3], next);
                } else {
                    // Without a clock the backstop sees the beat move (`marks[1]`): a stall
                    // and its report are G4's; the report races a release like the owner's
                    // own report (the same `report_trip`), which this instance has.
                    self.step(w, c, isr, [0, 1, 0], next);
                }
            }
        }
        // The thread.
        if let Some((call, _)) = core.thread {
            let ctx = if c == O {
                Ctx::Owner(call)
            } else {
                Ctx::MonitorTrip
            };
            return self.step(w, c, ctx, [0; 3], next);
        }
        if c == M {
            if config.monitor_trips {
                self.step(w, c, Ctx::MonitorTrip, [0; 3], next);
            }
            return;
        }
        self.step(w, c, Ctx::Owner(Call::Service), [0; 3], next);
        if config.owner_trips {
            self.step(w, c, Ctx::Owner(Call::Trip), [0; 3], next);
        }
        if config.drive {
            // A snapshot of W, W − 1 or an older arm (normal form 3, 2, 1).
            let arm = w.watcher.arm;
            for snapshot in [3, 2, 1].into_iter().filter(|&a| a <= arm) {
                self.step(w, c, Ctx::Owner(Call::Drive), [snapshot, 0, 0], next);
            }
        }
    }
    fn isr_may_start(&self, w: &World, c: usize) -> bool {
        if !self.config.timed {
            return true;
        }
        let starving = c == M && w.starving.is_some();
        !starving && w.due[c] >= 0
    }

    fn env_steps(&self, w: &World, next: &mut Vec<(Step, World)>) {
        let config = &self.config;
        for c in 0..2 {
            for d in 0..2 {
                if w.fifo[c][d].len > 0 {
                    let mut n = w.clone();
                    n.land(c, d);
                    let (t, v) = w.fifo[c][d].entries[0];
                    let name = if d == SRAM {
                        WORD_NAMES[t as usize]
                    } else {
                        REG_NAMES[t as usize & 7]
                    };
                    let call = [["land O sram", "land O apb"], ["land M sram", "land M apb"]][c][d];
                    let step = Step {
                        access: name,
                        ..env(call, v)
                    };
                    next.push((step, self.normal(n)));
                }
            }
        }
        let watcher = &w.watcher;
        if watcher.state == State::Idle && w.sram[LOCAL_ARM] != watcher.arm {
            let mut n = w.clone();
            n.sram[LOCAL_ARM] = watcher.arm;
            next.push((env("request", watcher.arm), self.normal(n)));
        }
        if config.drive && w.shown != w.regs[PWM] {
            let mut n = w.clone();
            n.shown = n.regs[PWM];
            next.push((env("PWM boundary", n.shown), self.normal(n)));
        }
        if config.drive {
            let waiting = matches!(w.owner.prep, Prep::Settling { since: BASE, .. });
            let sampled = matches!(w.cores[O].thread, Some((Call::Service, r))
                if r.nloads > 0 && r.kinds[0] == Kind::Clock && r.loads[0] == 0);
            if waiting || sampled {
                let mut n = w.clone();
                if let Prep::Settling { since, .. } = &mut n.owner.prep {
                    *since = BASE - 1;
                }
                if sampled && let Some((Call::Service, r)) = &mut n.cores[O].thread {
                    r.loads[0] = 1;
                }
                // The bound covers both delivery and the peripheral's update. A later write
                // has its own bound, even if an earlier clock sample has already aged.
                n.drain(O, APB);
                n.shown = n.regs[PWM];
                next.push((env("settle time", 0), self.normal(n)));
            }
        }
        if config.env_reports {
            for c in 0..2 {
                let mut n = w.clone();
                n.sram[LATCH[c]] += 1;
                next.push((env(["report O", "report M"][c], 0), self.normal(n)));
            }
        }
        if w.faults < config.stops {
            for c in (0..2).filter(|&c| config.stop_core.is_none_or(|s| s == c)) {
                if w.running(c) && w.cores[c].fault.is_none() && !config.faults {
                    let mut n = w.clone();
                    n.faults += 1;
                    n.cores[c].stopped = true;
                    if c == O && config.timed {
                        n.obs.owner_stop_age = Some(0);
                    }
                    next.push((env(["O stops", "M stops"][c], 0), self.normal(n)));
                }
                if w.running(c) && w.cores[c].fault.is_none() && config.faults {
                    {
                        let mut n = w.clone();
                        n.faults += 1;
                        let core = &mut n.cores[c];
                        (core.thread, core.isr, core.masked) = (None, None, false);
                        core.fault = Some(Replay::default());
                        next.push((env(["O faults", "M faults"][c], 0), self.normal(n)));
                    }
                }
            }
        }
        if config.starve && w.faults < config.stops && w.starving.is_none() && w.running(M) {
            let mut n = w.clone();
            n.faults += 1;
            n.starving = Some(0);
            next.push((env("M starves", 0), self.normal(n)));
        }
        if w.starving.is_some() {
            let mut n = w.clone();
            n.starving = None;
            n.due[M] = n.due[M].min(DELAY as i8);
            next.push((env("M runs again", 0), self.normal(n)));
        }
        if config.stray && !w.stray_done {
            for r in [EN_CTRL, X_CTRL] {
                let mut n = w.clone();
                n.stray_done = true;
                n.regs[r] = STRAY;
                for check in n.obs.en_check.iter_mut().flatten() {
                    *check = false;
                }
                next.push((env(["stray EN", "", "stray X"][r], STRAY), self.normal(n)));
            }
        }
        if config.timed && self.time_may_pass(w) {
            if let Some(n) = self.advance(w) {
                next.push((env("time", 0), self.normal(n)));
            } else {
                let mut n = w.clone();
                let message = if w.running(M) && w.starving.is_none() {
                    format!("B6: EN on {OWNER_BOUND} units after the owner stopped")
                } else {
                    format!("B6: EN on {MONITOR_BOUND} units after the last MON_BEAT")
                };
                Self::fault(&mut n, message);
                next.push((env("time", 0), n));
            }
        }
    }

    fn time_may_pass(&self, w: &World) -> bool {
        if w.any_fifo() {
            return false;
        }
        for c in 0..2 {
            let core = &w.cores[c];
            if w.running(c) && (core.isr.is_some() || core.fault.is_some()) {
                return false;
            }
        }
        if w.running(M) && w.starving.is_none() && w.due[M] >= DELAY as i8 {
            return false;
        }
        if self.config.backstop && w.running(O) && w.due[O] >= DELAY as i8 {
            return false;
        }
        w.starving.is_none_or(|age| u64::from(age) < STARVE)
    }

    /// One unit later; `None` if B6 breaks (EN is on past its bound).
    fn advance(&self, w: &World) -> Option<World> {
        let mut n = w.clone();
        let monitor_stalled = !w.running(M) || w.starving.is_some();
        let en_on = w.regs[EN_CTRL] != EN.safe_ctrl();
        if en_on && monitor_stalled && u64::from(w.obs.beat_age) >= MONITOR_BOUND {
            return None;
        }
        if en_on
            && w.obs
                .owner_stop_age
                .is_some_and(|a| u64::from(a) >= OWNER_BOUND)
        {
            return None;
        }
        for c in 0..2 {
            n.due[c] = (n.due[c] + 1).min(DELAY as i8);
        }
        // The watcher's times are not read in G4 (no offer gap, no preparation limit).
        let since = &mut n.backstop.since;
        *since = since.saturating_sub(1).max(BASE - self.config.stall());
        let cap = |age: &mut u8, cap: u64| *age = (*age + 1).min(cap as u8);
        cap(&mut n.obs.beat_age, MONITOR_BOUND);
        if let Some(age) = n.obs.owner_stop_age.as_mut() {
            cap(age, OWNER_BOUND);
        }
        if let Some(age) = n.starving.as_mut() {
            cap(age, STARVE);
        }
        Some(n)
    }

    /// Renumber arms, latch counts and beats; clear what is never read again.
    fn normal(&self, mut w: World) -> World {
        let config = &self.config;
        // Fields the code does not read here.
        let watcher = &mut w.watcher;
        (watcher.last, watcher.last_feed) = (0, 0);
        watcher.started_at = BASE;
        if watcher.offered_at.is_some() {
            watcher.offered_at = Some(BASE);
        }
        if !config.timed {
            w.backstop.since = BASE;
            w.backstop.beat = 0;
        }
        // Arms.
        let current = w.watcher.arm;
        if current != 0 {
            let renumber = |arm: &mut u32| {
                *arm = match *arm {
                    0 => 0,
                    a if a + 1 < current => 1,
                    a if a <= current + 1 => a + 3 - current,
                    a => unreachable!("arm {a} above W + 1 = {}", current + 1),
                };
            };
            visit_arms(&mut w, renumber);
        }
        let mut permits = std::vec![w.sram[PERMIT]];
        visit_words(&mut w, PERMIT, |v| permits.push(*v));
        assert!(
            permits.iter().all(|&p| p == 0 || p >= 2),
            "PERMIT older than W - 1: {permits:?}"
        );
        for family in [Kind::Latch(0), Kind::Latch(1), Kind::Beat] {
            let mut values = Vec::new();
            visit_counts(&mut w, family, &mut |v| values.push(*v));
            values.sort_unstable();
            values.dedup();
            visit_counts(&mut w, family, &mut |v| {
                *v = values.binary_search(v).unwrap() as u32
            });
        }
        w
    }
}

/// Every FIFO entry for SRAM word `word`.
fn visit_words(w: &mut World, word: usize, mut f: impl FnMut(&mut u32)) {
    for core in &mut w.fifo {
        let fifo = &mut core[SRAM];
        for (t, v) in &mut fifo.entries[..fifo.len as usize] {
            if *t as usize == word {
                f(v);
            }
        }
    }
}
fn visit_replays(w: &mut World, mut f: impl FnMut(&mut Replay, Option<Call>)) {
    for core in &mut w.cores {
        if let Some(r) = core.isr.as_mut() {
            f(r, None);
        }
        if let Some(r) = core.fault.as_mut() {
            f(r, None);
        }
        if let Some((call, r)) = core.thread.as_mut() {
            f(r, Some(*call));
        }
    }
}
fn visit_arms(w: &mut World, f: impl Fn(&mut u32)) {
    f(&mut w.watcher.arm);
    for i in [PERMIT, PREP, PREPARED, LOCAL_ARM] {
        f(&mut w.sram[i]);
        visit_words(w, i, &f);
    }
    let cmd = |c: &mut u32| {
        if *c != 0 {
            let (mut s, mut p) = command_arms(*c);
            f(&mut s);
            f(&mut p);
            *c = command(s, p);
        }
    };
    cmd(&mut w.regs[PWM]);
    cmd(&mut w.shown);
    for core in &mut w.fifo {
        let fifo = &mut core[APB];
        for (t, v) in &mut fifo.entries[..fifo.len as usize] {
            if *t as usize == PWM {
                cmd(v);
            }
        }
    }
    if let Some(arm) = w.obs.stall_arm.as_mut() {
        f(arm);
    }
    match &mut w.owner.prep {
        Prep::None => {}
        Prep::Settling { arm, .. } | Prep::Prepared(arm) => f(arm),
    }
    visit_replays(w, |r, call| {
        for i in 0..r.nloads as usize {
            if r.kinds[i] == Kind::Arm {
                f(&mut r.loads[i]);
            }
        }
        if call == Some(Call::Drive) {
            f(&mut r.marks[0]);
        }
    });
}
/// Every value of a family of counts: the latches of one core, or `MON_BEAT`.
fn visit_counts(w: &mut World, family: Kind, f: &mut impl FnMut(&mut u32)) {
    match family {
        Kind::Latch(c) => {
            let c = c as usize;
            for i in [LATCH[c], ACKED[c]] {
                f(&mut w.sram[i]);
                visit_words(w, i, &mut *f);
            }
            f(&mut w.watcher.seen[c]);
            f(&mut w.watcher.acked[c]);
            f(&mut w.obs.grant[c]);
            if let Some(l) = w.obs.latch_at_run.as_mut() {
                f(&mut l[c]);
            }
        }
        _ => {
            f(&mut w.sram[BEAT]);
            visit_words(w, BEAT, &mut *f);
            f(&mut w.backstop.beat);
        }
    }
    visit_replays(w, |r, _| {
        for i in 0..r.nloads as usize {
            if r.kinds[i] == family {
                f(&mut r.loads[i]);
            }
        }
    });
}

/// Both directions of the packing: one function visits every field in order.
trait Codec {
    fn u(&mut self, v: &mut u64);
    fn time(&mut self, t: &mut u64);
    fn bytes(&mut self, s: &mut Option<String>);
}
impl Codec for Pack {
    fn u(&mut self, v: &mut u64) {
        Pack::u(self, *v);
    }
    fn time(&mut self, t: &mut u64) {
        Pack::time(self, *t);
    }
    fn bytes(&mut self, s: &mut Option<String>) {
        match s {
            None => _ = Pack::u(self, 0),
            Some(text) => {
                Pack::u(self, text.len() as u64 + 1);
                self.0.extend_from_slice(text.as_bytes());
            }
        }
    }
}
impl Codec for Unpack<'_> {
    fn u(&mut self, v: &mut u64) {
        *v = Unpack::u(self);
    }
    fn time(&mut self, t: &mut u64) {
        *t = Unpack::time(self);
    }
    fn bytes(&mut self, s: &mut Option<String>) {
        *s = match Unpack::u(self) as usize {
            0 => None,
            n => {
                let text = String::from_utf8(self.0[..n - 1].to_vec()).unwrap();
                self.0 = &self.0[n - 1..];
                Some(text)
            }
        };
    }
}
fn num<T: Copy + TryFrom<u64> + Into<u64>>(c: &mut impl Codec, v: &mut T) {
    let mut x: u64 = (*v).into();
    c.u(&mut x);
    *v = T::try_from(x).ok().unwrap();
}
fn flag(c: &mut impl Codec, v: &mut bool) {
    let mut x = u64::from(*v);
    c.u(&mut x);
    *v = x != 0;
}
fn signed(c: &mut impl Codec, v: &mut i8) {
    let mut x = (*v as u8).into();
    c.u(&mut x);
    *v = x as u8 as i8;
}
fn opt<C: Codec, T: Default>(c: &mut C, v: &mut Option<T>, f: impl FnOnce(&mut C, &mut T)) {
    let mut tag = u64::from(v.is_some());
    c.u(&mut tag);
    if tag == 0 {
        *v = None;
    } else {
        f(c, v.get_or_insert_with(T::default));
    }
}
fn indexed<T: Copy + PartialEq>(c: &mut impl Codec, v: &mut T, all: &[T]) {
    let mut i = all.iter().position(|x| x == v).unwrap() as u64;
    c.u(&mut i);
    *v = all[i as usize];
}
fn replay(c: &mut impl Codec, r: &mut Replay) {
    num(c, &mut r.done);
    num(c, &mut r.nloads);
    for i in 0..r.nloads as usize {
        let mut kind = kind_code(r.kinds[i]);
        c.u(&mut kind);
        r.kinds[i] = kind_of(kind);
        num(c, &mut r.loads[i]);
    }
    r.marks.iter_mut().for_each(|m| num(c, m));
}
const STATES: [State; 6] = [
    State::Off,
    State::Idle,
    State::Preparing,
    State::Armed,
    State::Exhausted,
    State::Blocked,
];
fn codec(c: &mut impl Codec, w: &mut World) {
    w.sram.iter_mut().for_each(|v| num(c, v));
    w.regs.iter_mut().for_each(|v| num(c, v));
    num(c, &mut w.shown);
    for fifo in w.fifo.iter_mut().flatten() {
        num(c, &mut fifo.len);
        for (t, v) in &mut fifo.entries[..fifo.len as usize] {
            num(c, t);
            num(c, v);
        }
    }
    let r = &mut w.watcher;
    indexed(c, &mut r.state, &STATES);
    num(c, &mut r.arm);
    r.seen
        .iter_mut()
        .chain(&mut r.acked)
        .for_each(|v| num(c, v));
    opt(c, &mut r.offered_at, |c, t| c.time(t));
    c.time(&mut r.started_at);
    let o = &mut w.owner;
    num(c, &mut o.session);
    let mut tag = match o.prep {
        Prep::None => 0,
        Prep::Settling { .. } => 1,
        Prep::Prepared(_) => 2,
    };
    c.u(&mut tag);
    o.prep = match (tag, o.prep) {
        (0, _) => Prep::None,
        (1, p) => {
            let (mut arm, mut since) = match p {
                Prep::Settling { arm, since } => (arm, since),
                _ => (0, 0),
            };
            num(c, &mut arm);
            c.time(&mut since);
            Prep::Settling { arm, since }
        }
        (_, p) => {
            let mut arm = match p {
                Prep::Prepared(arm) => arm,
                _ => 0,
            };
            num(c, &mut arm);
            Prep::Prepared(arm)
        }
    };
    let b = &mut w.backstop;
    num(c, &mut b.beat);
    c.time(&mut b.since);
    flag(c, &mut b.stalled);
    for core in &mut w.cores {
        flag(c, &mut core.stopped);
        opt(c, &mut core.thread, |c, (call, r)| {
            indexed(c, call, &CALLS);
            replay(c, r);
        });
        opt(c, &mut core.isr, |c, r| replay(c, r));
        opt(c, &mut core.fault, |c, r| replay(c, r));
        flag(c, &mut core.masked);
        flag(c, &mut core.watch);
        flag(c, &mut core.isr_trip);
    }
    w.due.iter_mut().for_each(|d| signed(c, d));
    opt(c, &mut w.starving, |c, v| num(c, v));
    num(c, &mut w.faults);
    flag(c, &mut w.stray_done);
    let obs = &mut w.obs;
    flag(c, &mut obs.window);
    flag(c, &mut obs.forced_in_window);
    obs.grant.iter_mut().for_each(|v| num(c, v));
    opt(c, &mut obs.latch_at_run, |c, l| {
        l.iter_mut().for_each(|v| num(c, v))
    });
    for check in &mut obs.en_check {
        opt(c, check, |c, v| flag(c, v));
    }
    num(c, &mut obs.beat_age);
    opt(c, &mut obs.owner_stop_age, |c, v| num(c, v));
    opt(c, &mut obs.stall_arm, |c, v| num(c, v));
    flag(c, &mut obs.stall_tick);
    flag(c, &mut obs.fault_done);
    c.bytes(&mut obs.fault);
}

impl GateModel {
    fn blank(&self) -> World {
        World {
            checks: Checks {
                commands: self.config.drive,
                pins: self.config.stray,
            },
            sram: [0; WORDS],
            regs: [0; REGS],
            shown: 0,
            fifo: [[Fifo::default(); 2]; 2],
            watcher: Watcher::new(),
            owner: Owner::new(1),
            backstop: Backstop::new(O, BASE),
            cores: [Core::default(), Core::default()],
            due: [0; 2],
            starving: None,
            faults: 0,
            stray_done: false,
            obs: Observers::default(),
        }
    }
}

impl Model for GateModel {
    type State = World;
    type Step = Step;
    fn initial(&self) -> Vec<World> {
        let mut w = self.blank();
        // Both cores run; the outputs start forced (design §5.5).
        w.sram[STATE[0]] = CoreState::Running.word();
        w.sram[STATE[1]] = CoreState::Running.word();
        w.regs[EN_CTRL] = EN.safe_ctrl();
        w.regs[EN_PAD] = EN.safe_pad();
        w.regs[X_CTRL] = X.safe_ctrl();
        w.regs[X_PAD] = X.safe_pad();
        std::vec![self.normal(w)]
    }
    fn pack(&self, w: &World) -> Vec<u8> {
        let mut p = Pack::default();
        codec(&mut p, &mut w.clone());
        p.0
    }
    fn unpack(&self, bytes: &[u8]) -> World {
        let mut w = self.blank();
        codec(&mut Unpack(bytes), &mut w);
        w
    }
    fn successors(&self, w: &World, next: &mut Vec<(Step, World)>) {
        if w.obs.fault.is_some() {
            return;
        }
        for c in 0..2 {
            self.core_steps(w, c, next);
        }
        self.env_steps(w, next);
    }
    fn may_end(&self, w: &World) -> bool {
        w.obs.fault.is_some()
    }
    fn violation(&self, w: &World) -> Option<String> {
        if let Some(fault) = &w.obs.fault {
            return Some(fault.clone());
        }
        if self.config.probe_forced_armed && Self::forced_armed(w) {
            return Some(String::from(
                "F3: Armed with every report known and EN forced",
            ));
        }
        w.pin_fault()
    }
}
impl GateModel {
    /// Armed, every report covered by the grant, EN forced, both cores running and idle, no
    /// store in flight: no rule of the gate changes EN again (the pin audit would).
    fn forced_armed(w: &World) -> bool {
        w.watcher.state == State::Armed
            && (0..2).all(|c| w.sram[LATCH[c]] == w.watcher.acked[c])
            && w.regs[EN_CTRL] == EN.safe_ctrl()
            && !w.any_fifo()
            && w.cores
                .iter()
                .all(|c| !c.stopped && c.thread.is_none() && c.isr.is_none() && c.fault.is_none())
    }
}

fn check(config: Config, mutation: Option<Mutation>) -> Outcome<Step> {
    mutation::with(mutation, || explore(&GateModel { config }, &Limits::DESIGN))
}
fn passes(config: Config) {
    let outcome = check(config, None);
    std::println!("{}: {}", config.name, outcome.describe());
    assert!(
        matches!(outcome, Outcome::Pass(_)),
        "{}: {}",
        config.name,
        outcome.describe()
    );
}
fn caught_with(mutation: Option<Mutation>, config: Config, row: &str) {
    let outcome = check(config, mutation);
    std::println!("{mutation:?} on {}: {}", config.name, outcome.describe());
    match &outcome {
        Outcome::Violation { property, .. } => assert!(
            property.starts_with(&format!("{row}:")),
            "{mutation:?} broke {property}, expected {row}"
        ),
        _ => panic!("{mutation:?} is not caught: {}", outcome.describe()),
    }
}
fn caught(mutation: Mutation, config: Config, row: &str) {
    caught_with(Some(mutation), config, row);
}

#[test]
fn g1_b1_b2_b5_hold_when_core_o_reports_and_stops() {
    passes(Config::G1_ISR_O_STOPS);
}
#[test]
fn g1_b1_b2_b5_hold_when_core_o_reports_and_the_watcher_core_stops() {
    passes(Config::G1_ISR_M_STOPS);
}
#[test]
fn g1_b1_b2_b5_b9_hold_when_a_core_faults() {
    passes(Config::G1_FAULTS);
}
#[test]
fn g1_b1_b2_b5_hold_when_the_watcher_core_reports() {
    passes(Config::G1_MONITOR);
}
#[test]
fn g2_b2_b3_b4_hold_for_commands() {
    passes(Config::G2);
}
#[test]
fn b4_needs_the_clock_after_issuing_idle() {
    caught(Mutation::ClockBeforeIdle, Config::G2, "B4");
}
#[test]
fn g3_b7_holds_for_the_pins() {
    passes(Config::G3);
}
#[test]
fn g4_b6_holds_for_one_stop_or_starvation() {
    passes(Config::G4);
}
/// The model shows the limit of the single-fault claim: with both cores stopped nothing forces
/// the outputs, and B6 breaks.
#[test]
fn b8_two_stops_break_b6() {
    caught_with(None, Config::G4_TWO_STOPS, "B6");
}

#[test]
fn b1_needs_the_backstop() {
    caught(Mutation::NoBackstop, Config::G1, "B1");
}
/// The EN part of B2 is not empty: a trip of the watcher that only clears `PERMIT` leaves EN on.
#[test]
fn b2_needs_the_force_of_the_watcher() {
    caught(Mutation::TripWithoutForce, Config::G1, "B2");
}
/// Design §11.4 lists m4 under B2. Without m4 a report that landed before the RUN words is
/// released over (B5): EN stays on with `PERMIT = A`, not 0, so B2's words do not show it.
#[test]
fn b5_needs_the_check_after_the_run_words() {
    caught(Mutation::NoRecheck, Config::G1, "B5");
}
#[test]
fn b2_needs_idle_before_prepared() {
    caught(Mutation::NoIdle, Config::G2, "B2");
}
#[test]
fn b2_needs_permit_after_the_release() {
    caught(Mutation::PermitBeforeRelease, Config::G2, "B2");
}
#[test]
fn b3_needs_the_snapshot_check() {
    caught(Mutation::NoSnapshotCheck, Config::G2, "B3");
}
/// B3b (orchestrator D3): the command function takes time; if `PERMIT` moved meanwhile,
/// nothing is written. d4 is the rule that gives it.
#[test]
fn b3b_needs_the_second_permit_read() {
    caught(Mutation::NoPermitRecheck, Config::G2, "B3b");
}
#[test]
fn b4_needs_the_settle_before_prepared() {
    caught(Mutation::NoSettle, Config::G2, "B4");
}
#[test]
fn b5_needs_the_grant_of_the_offer() {
    caught(Mutation::AckedAtRelease, Config::G1, "B5");
}
#[test]
fn b6_needs_a_report_when_the_beat_stops() {
    caught(Mutation::NoStallReport, Config::G4, "B6");
}
#[test]
fn b7_needs_enable_forced_first() {
    caught(Mutation::ForceEnableLast, Config::G3, "B7");
}
#[test]
fn b7_needs_enable_released_last() {
    caught(Mutation::ReleaseEnableFirst, Config::G3, "B7");
}
/// F2 of the M2b review: with the FORCE before the state, a release whose RUN words land after
/// that FORCE reads the state as running at m4 and ends Armed with EN on.
/// F3 of the M2b review, recorded: a report whose FORCE is delayed (the watcher core's thread,
/// preempted by the ticks between t2 and t3) is known to the next offer, the owner prepares, the
/// release runs, and then the FORCE lands: Armed, `PERMIT = A`, EN forced, every report known.
/// No row forbids it (safe side) and no rule of the gate leaves it; the pin audit (design §5.6)
/// does, so S1a must include it.
#[test]
fn f3_a_late_force_leaves_armed_with_the_pins_forced() {
    let config = Config {
        probe_forced_armed: true,
        ..Config::G1_MONITOR
    };
    caught_with(None, config, "F3");
}
#[test]
fn b9_needs_the_state_before_the_force() {
    caught(Mutation::FaultForceFirst, Config::G1_FAULTS, "B9");
}
/// The other order evaluated: FORCE, state, DSB, FORCE again also holds every row (EN may then
/// stay on until the second FORCE, and Armed may stay with the pins forced until the next tick).
#[test]
fn b9_also_holds_with_a_force_before_and_after_the_state() {
    let outcome = check(Config::G1_FAULTS, Some(Mutation::FaultForceAround));
    std::println!("FaultForceAround on G1 faults: {}", outcome.describe());
    assert!(
        matches!(outcome, Outcome::Pass(_)),
        "{}",
        outcome.describe()
    );
}
#[test]
fn b7_needs_whole_word_stores() {
    caught(Mutation::ForceAlias, Config::G3, "B7");
}
