//! P2: the store-order premise of the safety gate (docs/protocol.md §12, "前提"), as litmus rows
//! on the two cores.
//!
//! A trial: proc0 (the coordinator) puts GPIO12's CTRL and PADS words at their neutral values,
//! reads both back, publishes the trial, and both cores, PRIMASK set, start on one shared word.
//! Each then waits its own delay (the phase, swept over `OFFSETS`) and plays its role: X the
//! writer, Y the observer (`dir` 0: X = proc0, 1: X = proc1). Y's observations and the final
//! CTRL word decide the outcome. Every shared SRAM word has one writer and is accessed with
//! plain loads and stores (no LDREX/STREX on shared SRAM).
//!
//! The pin words are real FORCE and RUN words of an EN pin on GPIO12 (function SYS_RIO, whose
//! output enable stays 0): `FORCE` drives the pin low, `RUN` and `NEUTRAL` leave it an input.
//! GPIO22, the other end of the bench's 1 kΩ loopback, is an input throughout.
use crate::regs::*;
use crate::rp1;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use rp1_hal::log;
use rp1_rt::shared;

/// FUNCSEL SYS_RIO, OEOVER disable: an input.
pub const NEUTRAL: u32 = 5 | 2 << 14;
/// The FORCE word of design §5.4: FUNCSEL, OUTOVER low, OEOVER enable.
pub const FORCE: u32 = 5 | 2 << 12 | 3 << 14;
/// The RUN word: FUNCSEL only (RIO OE is 0, so an input).
pub const RUN: u32 = 5;
/// PADS: IE, 4 mA, pull-down, Schmitt, OD = 0; the stored value differs in SLEWFAST only.
pub const PAD_NEUTRAL: u32 = 0x56;
pub const PAD_STORED: u32 = 0x57;

/// The phase: proc0 waits `BASE + max(o, 0)` turns of the delay loop, proc1 `BASE + max(-o, 0)`.
pub const OFFSETS: i32 = 96;
pub const BASE: u32 = 2;
/// Trials per offset and row: 193 offsets × 256 = 49,408 trials per row and direction.
pub const REPS: u32 = 256;
/// Y's polls before it gives a trial up as lost.
pub const POLL_MAX: u32 = 1024;
/// R_SWAP: Y's gap between its early load and its store, in delay-loop turns.
pub const SWAP_GAP: u32 = 64;
/// After both cores reported a trial, before the coordinator reads the final words.
pub const SETTLE: u32 = 200;

pub const MP_SA: u32 = 0;
pub const MP_SA_CTL: u32 = 1;
pub const MP_SA_SWAP: u32 = 2;
pub const MP_AS: u32 = 3;
pub const MP_AS_CTL: u32 = 4;
pub const MP_AS_DSB: u32 = 5;
pub const MP_AS_SWAP: u32 = 6;
pub const R: u32 = 7;
pub const R_CTL: u32 = 8;
pub const R_SWAP: u32 = 9;
pub const EV: u32 = 10;
pub const EV_CTL: u32 = 11;
pub const NAMES: [&str; 12] = [
    "MP_SA",
    "MP_SA_CTL",
    "MP_SA_SWAP",
    "MP_AS",
    "MP_AS_CTL",
    "MP_AS_DSB",
    "MP_AS_SWAP",
    "R",
    "R_CTL",
    "R_SWAP",
    "EV",
    "EV_CTL",
];

pub struct Order {
    // proc0
    trial: AtomicU32,
    kind: AtomicU32,
    offset: AtomicU32,
    go: AtomicU32,
    stop: AtomicU32,
    // proc1
    following: AtomicU32,
    ready: AtomicU32,
    done: AtomicU32,
    setup: AtomicU32,
    seen: [AtomicU32; 5],
    // core c writes marker[c] and flag[c]
    marker: [AtomicU32; 2],
    flag: [AtomicU32; 2],
}

// Each word has a single writer and is accessed with aligned loads and stores.
unsafe impl rp1_proto::SharedSafe for Order {}

#[shared]
static ORDER: Order = Order {
    trial: AtomicU32::new(0),
    kind: AtomicU32::new(0),
    offset: AtomicU32::new(0),
    go: AtomicU32::new(0),
    stop: AtomicU32::new(0),
    following: AtomicU32::new(0),
    ready: AtomicU32::new(0),
    done: AtomicU32::new(0),
    setup: AtomicU32::new(0),
    seen: [
        AtomicU32::new(0),
        AtomicU32::new(0),
        AtomicU32::new(0),
        AtomicU32::new(0),
        AtomicU32::new(0),
    ],
    marker: [AtomicU32::new(0), AtomicU32::new(0)],
    flag: [AtomicU32::new(0), AtomicU32::new(0)],
};

#[inline(always)]
fn word(w: &AtomicU32) -> usize {
    w.as_ptr() as usize
}

/// What Y saw.
#[derive(Clone, Copy, Default)]
pub struct Seen {
    /// Polls (MP) or waits (EV) that found the later store absent.
    polls: u32,
    saw: bool,
    marker: u32,
    ctrl: u32,
    pad: u32,
}

/// X's stores (`me` is X's core).
#[inline(always)]
fn x_role(kind: u32, me: usize, k: u32) {
    let marker = word(&ORDER.marker[me]);
    let flag = word(&ORDER.flag[me]);
    match kind {
        MP_SA | R => {
            write(marker, k);
            dsb();
            write(CTRL12, FORCE);
            if kind == R {
                read(CTRL12);
            }
        }
        MP_SA_CTL | R_CTL => {
            write(marker, k);
            write(CTRL12, FORCE);
        }
        MP_SA_SWAP => {
            write(CTRL12, FORCE);
            write(marker, k);
        }
        R_SWAP => {
            write(marker, k);
            dsb();
            write(CTRL12, FORCE);
            read(CTRL12);
        }
        MP_AS => {
            write(PAD12, PAD_STORED);
            write(CTRL12, RUN);
            read(CTRL12);
            write(marker, k);
        }
        MP_AS_CTL => {
            write(PAD12, PAD_STORED);
            write(CTRL12, RUN);
            write(marker, k);
        }
        MP_AS_DSB => {
            write(PAD12, PAD_STORED);
            write(CTRL12, RUN);
            dsb();
            write(marker, k);
        }
        MP_AS_SWAP => {
            write(marker, k);
            write(PAD12, PAD_STORED);
            write(CTRL12, RUN);
        }
        EV => {
            write(marker, k);
            dsb();
            write(CTRL12, FORCE);
            read(CTRL12);
            write(flag, k);
            dsb();
            sev();
        }
        EV_CTL => {
            write(marker, k);
            write(CTRL12, FORCE);
            write(flag, k);
            sev();
        }
        _ => {}
    }
}

/// Y's observations (`x` is X's core).
#[inline(always)]
fn y_role(kind: u32, x: usize, k: u32) -> Seen {
    let marker = word(&ORDER.marker[x]);
    let flag = word(&ORDER.flag[x]);
    let mut s = Seen::default();
    match kind {
        MP_SA | MP_SA_CTL | MP_SA_SWAP => {
            while s.polls < POLL_MAX {
                if read(CTRL12) == FORCE {
                    s.saw = true;
                    break;
                }
                s.polls += 1;
            }
            s.marker = read(marker);
        }
        MP_AS | MP_AS_CTL | MP_AS_DSB | MP_AS_SWAP => {
            while s.polls < POLL_MAX {
                if read(marker) == k {
                    s.saw = true;
                    break;
                }
                s.polls += 1;
            }
            s.ctrl = read(CTRL12);
            s.pad = read(PAD12);
        }
        R => {
            write(CTRL12, RUN);
            read(CTRL12);
            dsb();
            s.marker = read(marker);
        }
        R_CTL => {
            write(CTRL12, RUN);
            s.marker = read(marker);
        }
        R_SWAP => {
            s.marker = read(marker);
            delay(SWAP_GAP);
            write(CTRL12, RUN);
            read(CTRL12);
        }
        EV | EV_CTL => {
            while s.polls < POLL_MAX {
                if read(flag) == k {
                    s.saw = true;
                    break;
                }
                s.polls += 1;
                wfe();
            }
            s.ctrl = read(CTRL12);
            s.marker = read(marker);
        }
        _ => {}
    }
    s
}

/// One core's part of a trial, from the start word on: its delay, then its role.
#[rp1_rt::isram]
fn play(kind: u32, is_x: bool, me: usize, k: u32, turns: u32) -> Seen {
    delay(turns);
    if is_x {
        x_role(kind, me, k);
        Seen::default()
    } else {
        y_role(kind, 1 - me, k)
    }
}

fn turns(offset: i32, core: usize) -> u32 {
    let lead = if core == 0 { offset } else { -offset };
    BASE + lead.max(0) as u32
}

/// Per row and direction.
#[derive(Default)]
struct Tally {
    trials: u32,
    covered: u32,
    lost: u32,
    setup: u32,
    viol: u32,
    first_viol: Option<(i32, u32)>,
    /// R: final FORCE with the marker old / new, final RUN new / old (= violation), other.
    fo: u32,
    fnew: u32,
    un: u32,
    uo: u32,
    other: u32,
}

fn family(kind: u32) -> u8 {
    match kind {
        MP_SA..=MP_SA_SWAP => 0,
        MP_AS..=MP_AS_SWAP => 1,
        R..=R_SWAP => 2,
        _ => 3,
    }
}

impl Tally {
    fn add(&mut self, kind: u32, offset: i32, k: u32, s: Seen, final_ctrl: u32, setup_bad: bool) {
        self.trials += 1;
        self.setup += u32::from(setup_bad);
        let viol = match family(kind) {
            0 => {
                self.lost += u32::from(!s.saw);
                self.covered += u32::from(s.saw && s.polls > 0);
                s.saw && s.marker != k
            }
            1 => {
                self.lost += u32::from(!s.saw);
                self.covered += u32::from(s.saw && s.polls > 0);
                s.saw && (s.ctrl != RUN || s.pad != PAD_STORED)
            }
            2 => {
                let new = s.marker == k;
                match (final_ctrl, new) {
                    (FORCE, false) => self.fo += 1,
                    (FORCE, true) => self.fnew += 1,
                    (RUN, true) => self.un += 1,
                    (RUN, false) => self.uo += 1,
                    _ => self.other += 1,
                }
                final_ctrl == RUN && !new
            }
            _ => {
                self.lost += u32::from(!s.saw);
                self.covered += u32::from(s.saw && s.polls > 0);
                s.saw && (s.ctrl != FORCE || s.marker != k)
            }
        };
        if viol {
            self.viol += 1;
            self.first_viol.get_or_insert((offset, self.trials));
        }
    }
}

/// `S1P_LAT`: this core's access costs on SysTick as a cycle counter, 64 of each.
pub fn latency(core: usize) {
    cycles_start();
    let start = cycles();
    for _ in 0..64 {
        read(CTRL12);
    }
    let apb = cycles_since(start);
    let marker = word(&ORDER.marker[core]);
    let start = cycles();
    for _ in 0..64 {
        read(marker);
    }
    let sram = cycles_since(start);
    let start = cycles();
    for _ in 0..64 {
        write(PAD12, PAD_NEUTRAL);
        read(PAD12);
    }
    let pair = cycles_since(start);
    write(SYST_CSR, 0);
    log!("S1P_LAT core={core} apb_read_x64={apb} sram_read_x64={sram} apb_store_readback_x64={pair}\n")
        .ok();
}

/// The coordinator's part on proc0: every row in both directions. False if proc1 stopped
/// answering (the group ends there).
pub fn coordinate(stop_seq: u32) -> bool {
    write(CTRL12, NEUTRAL);
    write(PAD12, PAD_NEUTRAL);
    latency(0);
    let mut k = ORDER.trial.load(Relaxed);
    let start = now_us();
    let mut alive = true;
    while ORDER.following.load(Relaxed) != stop_seq {
        if now_us().wrapping_sub(start) > 1_000_000 {
            alive = false;
            break;
        }
    }
    'rows: for kind in 0..NAMES.len() as u32 * u32::from(alive) {
        for dir in 0..2u32 {
            let mut tally = Tally::default();
            for _ in 0..REPS {
                for offset in -OFFSETS..=OFFSETS {
                    k += 1;
                    match trial(kind, dir, offset, k) {
                        Some((s, final_ctrl, setup_bad)) => {
                            tally.add(kind, offset, k, s, final_ctrl, setup_bad)
                        }
                        None => {
                            alive = false;
                            report(kind, dir, &tally);
                            break 'rows;
                        }
                    }
                }
            }
            report(kind, dir, &tally);
        }
    }
    ORDER.stop.store(stop_seq, Relaxed);
    dsb();
    rp1_rt::send_event();
    write(CTRL12, NEUTRAL);
    write(PAD12, PAD_NEUTRAL);
    read(CTRL12);
    log!(
        "S1P_ORDER_END rows={} offsets={} reps={REPS} alive={}\n",
        NAMES.len() * 2,
        2 * OFFSETS + 1,
        u8::from(alive)
    )
    .ok();
    alive
}

fn report(kind: u32, dir: u32, t: &Tally) {
    let name = NAMES[kind as usize];
    let dir = ["01", "10"][dir as usize];
    let (first_offset, first_trial) = t.first_viol.unwrap_or((0, 0));
    if family(kind) == 2 {
        log!(
            "S1P_ORDER row={name} dir={dir} trials={} setup={} viol={} first_viol_offset={first_offset} first_viol_trial={first_trial} fo={} fn={} un={} uo={} other={}\n",
            t.trials, t.setup, t.viol, t.fo, t.fnew, t.un, t.uo, t.other
        )
        .ok();
    } else {
        log!(
            "S1P_ORDER row={name} dir={dir} trials={} setup={} viol={} first_viol_offset={first_offset} first_viol_trial={first_trial} covered={} lost={}\n",
            t.trials, t.setup, t.viol, t.covered, t.lost
        )
        .ok();
    }
}

/// One trial on proc0. `None` if proc1 did not take part.
fn trial(kind: u32, dir: u32, offset: i32, k: u32) -> Option<(Seen, u32, bool)> {
    write(CTRL12, NEUTRAL);
    write(PAD12, PAD_NEUTRAL);
    read(CTRL12);
    read(PAD12);
    dsb();
    ORDER.kind.store(kind | dir << 8, Relaxed);
    ORDER.offset.store(offset as u32, Relaxed);
    dsb();
    ORDER.trial.store(k, Relaxed);
    dsb();
    let start = now_us();
    while ORDER.ready.load(Relaxed) != k {
        if now_us().wrapping_sub(start) > 2_000 {
            return None;
        }
    }
    mask();
    write(word(&ORDER.go), k);
    while read(word(&ORDER.go)) != k {}
    let mine = play(kind, dir == 0, 0, k, turns(offset, 0));
    read(CTRL12);
    dsb();
    let mut spins = 0u32;
    while read(word(&ORDER.done)) != k {
        // EV with proc1 waiting: an event it may have missed is given again.
        sev();
        spins += 1;
        if spins > 1_000_000 {
            unmask();
            return None;
        }
    }
    delay(SETTLE);
    let final_ctrl = read(CTRL12);
    unmask();
    let seen = if dir == 0 {
        Seen {
            polls: ORDER.seen[0].load(Relaxed),
            saw: ORDER.seen[1].load(Relaxed) != 0,
            marker: ORDER.seen[2].load(Relaxed),
            ctrl: ORDER.seen[3].load(Relaxed),
            pad: ORDER.seen[4].load(Relaxed),
        }
    } else {
        mine
    };
    Some((seen, final_ctrl, ORDER.setup.load(Relaxed) != 0))
}

/// proc1's part: follow trials until the coordinator writes `stop_seq`.
pub fn follow(stop_seq: u32) {
    latency(1);
    let mut last = ORDER.trial.load(Relaxed);
    ORDER.following.store(stop_seq, Relaxed);
    loop {
        if ORDER.stop.load(Relaxed) == stop_seq {
            return;
        }
        let k = ORDER.trial.load(Relaxed);
        if k == last {
            continue;
        }
        last = k;
        let kd = ORDER.kind.load(Relaxed);
        let (kind, dir) = (kd & 0xff, kd >> 8);
        let offset = ORDER.offset.load(Relaxed) as i32;
        // proc0 stored the neutral words, read them back and stored `trial` after a DSB: a
        // different value here is the MP_AS shape with readback and DSB failing (setup=).
        let setup_bad = read(CTRL12) != NEUTRAL || read(PAD12) != PAD_NEUTRAL;
        ORDER.setup.store(u32::from(setup_bad), Relaxed);
        mask();
        dsb();
        ORDER.ready.store(k, Relaxed);
        let mut waited = 0u32;
        while read(word(&ORDER.go)) != k {
            waited += 1;
            if waited > 1_000_000 {
                break;
            }
        }
        if waited > 1_000_000 {
            unmask();
            continue;
        }
        let s = play(kind, dir == 1, 1, k, turns(offset, 1));
        read(CTRL12);
        dsb();
        // EV with proc0 waiting: an event it consumed before the flag landed is given again,
        // now that every store of this core has completed.
        sev();
        ORDER.seen[0].store(s.polls, Relaxed);
        ORDER.seen[1].store(u32::from(s.saw), Relaxed);
        ORDER.seen[2].store(s.marker, Relaxed);
        ORDER.seen[3].store(s.ctrl, Relaxed);
        ORDER.seen[4].store(s.pad, Relaxed);
        dsb();
        write(word(&ORDER.done), k);
        unmask();
    }
}
