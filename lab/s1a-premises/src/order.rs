//! P2: the store-order premise of the safety gate (docs/protocol.md §11, "前提"), as litmus rows
//! on the two cores.
//!
//! A trial: proc0 (the coordinator) puts GPIO12's CTRL and PADS words at their neutral values,
//! reads both back, publishes the trial, and both cores, PRIMASK set, start on one shared word.
//! Each then plays its role (`roles`, hand-placed assembly): its phase delay, a stamp of its own
//! SysTick, the litmus body. X writes, Y observes (`dir` 0: X = proc0, 1: X = proc1). Y's
//! observations and the final CTRL word decide the outcome; the two stamps give the phase that
//! really occurred. Every shared SRAM word has one writer and is accessed with plain loads and
//! stores (no LDREX/STREX on shared SRAM).
//!
//! The pin words are FORCE and RUN words of an EN pin on GPIO12 (function SYS_RIO, whose output
//! enable stays 0): `FORCE` drives the pin low, `RUN` and `NEUTRAL` leave it an input. GPIO22,
//! the other end of the bench's 1 kΩ loopback, is an input throughout.
use crate::regs::*;
use crate::roles::{self, Ctx, Role};
use crate::rp1;
use core::sync::atomic::{AtomicU16, AtomicU32, Ordering::Relaxed};
use rp1_hal::log;
use rp1_rt::shared;

/// FUNCSEL SYS_RIO, OEOVER disable: an input.
pub const NEUTRAL: u32 = 5 | 2 << 14;
/// The gate's FORCE word (docs/protocol.md §11): FUNCSEL, OUTOVER low, OEOVER enable.
pub const FORCE: u32 = 5 | 2 << 12 | 3 << 14;
/// The RUN word: FUNCSEL only (RIO OE is 0, so an input).
pub const RUN: u32 = 5;
/// PADS: IE, 4 mA, pull-down, Schmitt, OD = 0; the stored value differs in SLEWFAST only.
pub const PAD_NEUTRAL: u32 = 0x56;
pub const PAD_STORED: u32 = 0x57;

/// The phase: step `o` in [-OFFSETS, OFFSETS] and the repetition `r` ask for a delay of
/// `c = 5 o / 2 + (r mod 2)` cycles of proc0 behind proc1 (proc1 behind proc0 when negative). The
/// core that waits takes `BASE + |c| / 4` turns (a turn is 4 cycles) and `|c| mod 4`
/// single-cycle instructions, the other `BASE` turns and none. The phase that really occurred is
/// measured (the stamps); this only spreads it.
pub const OFFSETS: i32 = 128;
pub const BASE: u32 = 2;
/// Trials per offset and row: 257 offsets × 192 = 49,344 trials per row and direction.
pub const REPS: u32 = 192;
/// Y's polls before it gives a trial up as lost.
pub const POLL_MAX: u32 = 1024;
/// After both cores reported a trial, before the coordinator reads the final words.
pub const SETTLE: u32 = 200;
/// Phase coverage (HW-BOUNDS.md §4.3): every 1-cycle bin of `d - c0` in [-WINDOW, WINDOW] must be
/// hit at least `PHASE_MIN` times; the histogram spans [-SPAN, SPAN].
pub const WINDOW: i32 = 200;
pub const SPAN: i32 = 320;
pub const PHASE_MIN: u16 = 16;
/// Trials of the calibration (no body, offset 0, fine 0) that fix the zero phase `c0`.
pub const CALIBRATION: usize = 63;
/// A wait under PRIMASK ends after this many cycles (2 ms at 200 MHz).
const MASKED_LIMIT: u32 = 400_000;

/// Families, by what Y observes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// Y polls CTRL for FORCE, then reads the marker.
    Sa,
    /// Y polls the marker, then reads CTRL (expects `pin`) and PADS.
    As(u32),
    /// The R shape: the final CTRL and Y's marker load.
    R,
    /// Y waits for the flag, then reads CTRL (FORCE) and the marker.
    Ev,
}

/// What a row is for the premise.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Barrier,
    Control,
    Detector,
    Info,
}

pub struct Kind {
    pub name: &'static str,
    pub family: Family,
    pub part: Part,
    x: Role,
    y: Role,
    /// The pin word X stores.
    word_x: u32,
    /// Instructions between X's two critical accesses and between Y's two observations
    /// (the hand-placed bodies; `check-roles.py` checks them in the ELF).
    pub gap_x: u8,
    pub gap_y: u8,
}

const fn kind(
    name: &'static str,
    family: Family,
    part: Part,
    x: Role,
    y: Role,
    word_x: u32,
    (gap_x, gap_y): (u8, u8),
) -> Kind {
    Kind {
        name,
        family,
        part,
        x,
        y,
        word_x,
        gap_x,
        gap_y,
    }
}

use Family::*;
use Part::*;
pub static KINDS: [Kind; 22] = [
    kind(
        "MP_SA",
        Sa,
        Barrier,
        roles::s1p_x_mp_sa,
        roles::s1p_y_mp_sa,
        FORCE,
        (1, 0),
    ),
    kind(
        "MP_SA_CTL",
        Sa,
        Control,
        roles::s1p_x_mp_sa_ctl,
        roles::s1p_y_mp_sa,
        FORCE,
        (0, 0),
    ),
    kind(
        "MP_SA_SWAP",
        Sa,
        Detector,
        roles::s1p_x_mp_sa_swap,
        roles::s1p_y_mp_sa,
        FORCE,
        (0, 0),
    ),
    kind(
        "MP_AS",
        As(RUN),
        Barrier,
        roles::s1p_x_mp_as,
        roles::s1p_y_mp_as,
        RUN,
        (1, 0),
    ),
    kind(
        "MP_AS_CTL",
        As(RUN),
        Control,
        roles::s1p_x_mp_as_ctl,
        roles::s1p_y_mp_as,
        RUN,
        (0, 0),
    ),
    kind(
        "MP_AS_DSB",
        As(RUN),
        Info,
        roles::s1p_x_mp_as_dsb,
        roles::s1p_y_mp_as,
        RUN,
        (1, 0),
    ),
    kind(
        "MP_AS_SWAP",
        As(RUN),
        Detector,
        roles::s1p_x_mp_as_swap,
        roles::s1p_y_mp_as,
        RUN,
        (0, 0),
    ),
    kind(
        "MP_AF",
        As(FORCE),
        Barrier,
        roles::s1p_x_mp_af,
        roles::s1p_y_mp_af,
        FORCE,
        (1, 0),
    ),
    kind(
        "MP_AF_CTL",
        As(FORCE),
        Control,
        roles::s1p_x_mp_af_ctl,
        roles::s1p_y_mp_af,
        FORCE,
        (0, 0),
    ),
    kind(
        "MP_AF_SWAP",
        As(FORCE),
        Detector,
        roles::s1p_x_mp_af_swap,
        roles::s1p_y_mp_af,
        FORCE,
        (0, 0),
    ),
    kind(
        "R",
        R,
        Barrier,
        roles::s1p_x_r,
        roles::s1p_y_r,
        FORCE,
        (1, 2),
    ),
    kind(
        "R_CTL",
        R,
        Control,
        roles::s1p_x_r_ctl,
        roles::s1p_y_r_ctl,
        FORCE,
        (0, 0),
    ),
    kind(
        "R_SWAP",
        R,
        Detector,
        roles::s1p_x_r,
        roles::s1p_y_r_swap,
        FORCE,
        (1, 0),
    ),
    kind(
        "R_SWAP_GAP",
        R,
        Info,
        roles::s1p_x_r,
        roles::s1p_y_r_swap_gap,
        FORCE,
        (1, 3),
    ),
    kind(
        "EV",
        Ev,
        Barrier,
        roles::s1p_x_ev,
        roles::s1p_y_ev,
        FORCE,
        (1, 0),
    ),
    kind(
        "EV_CTL",
        Ev,
        Control,
        roles::s1p_x_ev_ctl,
        roles::s1p_y_ev,
        FORCE,
        (0, 0),
    ),
    kind(
        "EV_SWAP",
        Ev,
        Detector,
        roles::s1p_x_ev_swap,
        roles::s1p_y_ev,
        FORCE,
        (1, 0),
    ),
    // Information only (added after the first diagnostic): the reversed order with a gap, the
    // resolution of the SA, AF and R shapes.
    kind(
        "MP_SA_SWAP_G16",
        Sa,
        Info,
        roles::s1p_x_mp_sa_swap_g16,
        roles::s1p_y_mp_sa,
        FORCE,
        (3, 0),
    ),
    kind(
        "MP_SA_SWAP_G64",
        Sa,
        Info,
        roles::s1p_x_mp_sa_swap_g64,
        roles::s1p_y_mp_sa,
        FORCE,
        (3, 0),
    ),
    kind(
        "MP_AF_SWAP_G16",
        As(FORCE),
        Info,
        roles::s1p_x_mp_af_swap_g16,
        roles::s1p_y_mp_af,
        FORCE,
        (3, 0),
    ),
    kind(
        "MP_AF_SWAP_G64",
        As(FORCE),
        Info,
        roles::s1p_x_mp_af_swap_g64,
        roles::s1p_y_mp_af,
        FORCE,
        (3, 0),
    ),
    kind(
        "R_SWAP_G16",
        R,
        Info,
        roles::s1p_x_r,
        roles::s1p_y_r_swap_g16,
        FORCE,
        (1, 3),
    ),
];

pub struct Order {
    // proc0
    trial: AtomicU32,
    kind: AtomicU32,
    offset: AtomicU32,
    fine: AtomicU32,
    go: AtomicU32,
    stop: AtomicU32,
    lat0: AtomicU32,
    // proc1
    following: AtomicU32,
    ready: AtomicU32,
    done: AtomicU32,
    setup: AtomicU32,
    /// stamp0, stamp1, a, b, c, n of proc1's role.
    seen: [AtomicU32; 6],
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
    fine: AtomicU32::new(0),
    go: AtomicU32::new(0),
    stop: AtomicU32::new(0),
    lat0: AtomicU32::new(0),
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
        AtomicU32::new(0),
    ],
    marker: [AtomicU32::new(0), AtomicU32::new(0)],
    flag: [AtomicU32::new(0), AtomicU32::new(0)],
};

#[inline(always)]
fn word(w: &AtomicU32) -> usize {
    w.as_ptr() as usize
}

/// The calibration kind: no body.
const NOP: u32 = u32::MAX;

/// (turns, fine) of `core` for the requested delay `c` (cycles of proc0 behind proc1).
fn delay_of(c: i32, core: usize, k: u32) -> (u32, u32) {
    let mine = if core == 0 { c } else { -c };
    // A dither v of -32..31 cycles drawn from the trial number: proc1 waits v more when it is
    // positive, proc0 -v more when it is negative. Without it the phase was a fixed function of
    // c (the start handshake's phase follows the previous trials), so the same c always gave
    // the same phase and some phases never occurred (second diagnostic: a 6-cycle gap every 26
    // cycles, holes up to 20 cycles). The phase is measured, so the dither only spreads it.
    let v = dither(k) as i32 - 32;
    let extra = if core == 1 { v.max(0) } else { (-v).max(0) } as u32;
    let cycles = mine.max(0) as u32 + extra;
    (BASE + cycles / 4, cycles % 4)
}

/// 0..63 from the trial number (a xorshift step): the same on every run, independent of c.
fn dither(k: u32) -> u32 {
    let mut x = k.wrapping_mul(0x9e37_79b9) | 1;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    x >> 26
}

/// This core's role in a trial. `x_core` is X's core.
fn play(kind: u32, x_core: usize, me: usize, k: u32, c: i32) -> Ctx {
    let (turns, fine) = delay_of(c, me, k);
    let mut ctx = Ctx {
        marker: word(&ORDER.marker[x_core]) as u32,
        flag: word(&ORDER.flag[x_core]) as u32,
        ctrl: CTRL12 as u32,
        pad: PAD12 as u32,
        cvr: SYST_CVR as u32,
        k,
        pad_value: PAD_STORED,
        limit: POLL_MAX,
        turns,
        fine,
        ..Ctx::default()
    };
    let role = if kind == NOP {
        roles::s1p_nop as Role
    } else {
        let row = &KINDS[kind as usize];
        if me == x_core {
            ctx.word = row.word_x;
            row.x
        } else {
            ctx.word = if row.family == R { RUN } else { FORCE };
            row.y
        }
    };
    unsafe { role(&mut ctx) };
    ctx
}

/// SysTick counts down; a stamp is the count up.
fn up(cvr: u32) -> u32 {
    0xff_ffff - cvr
}

/// `a - b` on the 24-bit counters, signed.
fn diff24(a: u32, b: u32) -> i32 {
    ((a.wrapping_sub(b) << 8) as i32) >> 8
}

/// Per row and direction.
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
    /// The phase d - c0 of each class (R) and of the violations: (min, max).
    ranges: [(i32, i32); 5],
    x_cyc: (u32, u32),
    /// Y's body (stamp 1 - stamp 0).
    y_cyc: (u32, u32),
    /// R: a readback (X's or Y's) that is neither FORCE nor RUN.
    rb_other: u32,
    out: u32,
    /// proc0's PRIMASK windows: the longest, their sum, and the row's elapsed cycles.
    masked_max: u32,
    masked_sum: u64,
    elapsed: u64,
}

/// The phase histogram of the current row (proc0's DSRAM, proc0's thread only; off the stack).
static HIST: [AtomicU16; (2 * SPAN + 1) as usize] =
    [const { AtomicU16::new(0) }; (2 * SPAN + 1) as usize];

const EMPTY: (i32, i32) = (i32::MAX, i32::MIN);

impl Tally {
    fn new() -> Self {
        HIST.iter().for_each(|bin| bin.store(0, Relaxed));
        Self {
            trials: 0,
            covered: 0,
            lost: 0,
            setup: 0,
            viol: 0,
            first_viol: None,
            fo: 0,
            fnew: 0,
            un: 0,
            uo: 0,
            other: 0,
            ranges: [EMPTY; 5],
            x_cyc: (u32::MAX, 0),
            y_cyc: (u32::MAX, 0),
            rb_other: 0,
            out: 0,
            masked_max: 0,
            masked_sum: 0,
            elapsed: 0,
        }
    }

    fn widen(&mut self, class: usize, d: i32) {
        let r = &mut self.ranges[class];
        *r = (r.0.min(d), r.1.max(d));
    }

    fn add(&mut self, row: &Kind, t: &Trial, k: u32, phase: i32) {
        let family = row.family;
        self.y_cyc = (self.y_cyc.0.min(t.y_cyc), self.y_cyc.1.max(t.y_cyc));
        // Every R role but R_CTL's reads the pin back (X: after FORCE, Y: after RUN).
        if family == R && row.name != "R_CTL" {
            self.rb_other += u32::from(![FORCE, RUN].contains(&t.x_rb));
            self.rb_other += u32::from(![FORCE, RUN].contains(&t.y.a));
        }
        self.trials += 1;
        self.setup += u32::from(t.setup_bad);
        self.x_cyc = (self.x_cyc.0.min(t.x_cyc), self.x_cyc.1.max(t.x_cyc));
        self.masked_max = self.masked_max.max(t.masked);
        self.masked_sum += u64::from(t.masked);
        if (-SPAN..=SPAN).contains(&phase) {
            let bin = &HIST[(phase + SPAN) as usize];
            bin.store(bin.load(Relaxed).saturating_add(1), Relaxed);
        } else {
            self.out += 1;
        }
        let y = &t.y;
        let viol = match family {
            Sa => {
                let saw = y.a == FORCE;
                self.lost += u32::from(!saw);
                self.covered += u32::from(saw && y.n > 0);
                saw && y.b != k
            }
            As(pin) => {
                let saw = y.a == k;
                self.lost += u32::from(!saw);
                self.covered += u32::from(saw && y.n > 0);
                saw && (y.b != pin || y.c != PAD_STORED)
            }
            R => {
                let new = y.b == k;
                let class = match (t.final_ctrl, new) {
                    (FORCE, false) => {
                        self.fo += 1;
                        0
                    }
                    (FORCE, true) => {
                        self.fnew += 1;
                        1
                    }
                    (RUN, true) => {
                        self.un += 1;
                        2
                    }
                    (RUN, false) => {
                        self.uo += 1;
                        3
                    }
                    _ => {
                        self.other += 1;
                        4
                    }
                };
                if class < 4 {
                    self.widen(class, phase);
                }
                t.final_ctrl == RUN && !new
            }
            Ev => {
                let saw = y.a == k;
                self.lost += u32::from(!saw);
                self.covered += u32::from(saw && y.n > 0);
                saw && (y.b != FORCE || y.c != k)
            }
        };
        if viol {
            self.viol += 1;
            self.first_viol.get_or_insert((phase, self.trials));
            self.widen(4, phase);
        }
    }

    /// (minimum hits in the window, bins below `PHASE_MIN`, empty bins).
    fn coverage(&self) -> (u16, u32, u32) {
        let window = HIST[(SPAN - WINDOW) as usize..=(SPAN + WINDOW) as usize]
            .iter()
            .map(|bin| bin.load(Relaxed));
        let min = window.clone().min().unwrap_or(0);
        let below = window.clone().filter(|&h| h < PHASE_MIN).count() as u32;
        let empty = window.filter(|&h| h == 0).count() as u32;
        (min, below, empty)
    }
}

/// `S1P_LAT`: this core's access costs, measured in ISRAM (`roles::s1lat_measure`) with the
/// other core waiting in WFE: 64 samples of each sequence between two SysTick reads (stamp
/// difference, the two reads included), min..max.
fn latency(core: usize) {
    const NAMES: [&str; 8] = [
        "stamps",
        "apb_read",
        "apb_store",
        "apb_store_readback",
        "sram_read",
        "apb_store_sram_read",
        "apb_read_sram_read",
        "sram_store_sram_read",
    ];
    let marker = word(&ORDER.marker[core]) as u32;
    let mut lo = [u32::MAX; 8];
    let mut hi = [0u32; 8];
    for _ in 0..64 {
        let mut out = [0u32; 8];
        unsafe { roles::s1lat_measure(&mut out, marker) };
        for (i, v) in out.iter().enumerate() {
            let v = v & 0xff_ffff;
            lo[i] = lo[i].min(v);
            hi[i] = hi[i].max(v);
        }
    }
    struct Lat([u32; 8], [u32; 8]);
    impl core::fmt::Display for Lat {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            for (i, name) in NAMES.iter().enumerate() {
                write!(f, " {name}={}..{}", self.0[i], self.1[i])?;
            }
            Ok(())
        }
    }
    log!("S1P_LAT core={core} where=isram peer=wfe{}\n", Lat(lo, hi)).ok();
}

/// One trial as proc0 sees it.
#[derive(Default)]
struct Trial {
    y: Ctx,
    /// proc0's stamp 0 minus proc1's (24-bit, signed).
    d: i32,
    /// X's and Y's bodies in cycles (stamp 1 - stamp 0).
    x_cyc: u32,
    y_cyc: u32,
    /// X's readback (R roles).
    x_rb: u32,
    final_ctrl: u32,
    setup_bad: bool,
    /// proc0's PRIMASK window of this trial, in cycles.
    masked: u32,
}

/// What the group found, for the reply.
pub struct Outcome {
    pub completed: bool,
    /// A barrier row saw a violation, or a trial's set-up word was stale.
    pub flagged: bool,
}

/// The coordinator's part on proc0: the calibration, then every row in both directions.
pub fn coordinate(stop_seq: u32) -> Outcome {
    write(CTRL12, NEUTRAL);
    write(PAD12, PAD_NEUTRAL);
    // Both SysTicks free-run from here to the end of the group: one fixed offset between them.
    cycles_start();
    // proc1 waits in WFE (it set `following` to !stop_seq first) while proc0 measures.
    let start = now_us();
    while ORDER.following.load(Relaxed) != !stop_seq && now_us().wrapping_sub(start) < 2_000_000 {
        core::hint::spin_loop();
    }
    latency(0);
    ORDER.lat0.store(stop_seq, Relaxed);
    rp1_rt::send_event();
    let mut k = ORDER.trial.load(Relaxed);
    let mut completed = true;
    // proc0 waits in WFE while proc1 measures; proc1 sends an event after `following`. Any
    // interrupt (Linux's SCMI requests) also ends a WFE, so the limit is checked.
    let start = now_us();
    while ORDER.following.load(Relaxed) != stop_seq {
        if now_us().wrapping_sub(start) > 2_000_000 {
            completed = false;
            break;
        }
        rp1_rt::wait_for_event();
    }
    let mut flagged = false;
    // The zero phase c0: the median d of the calibration (no bodies, offset 0, fine 0).
    let mut ds = [0i32; CALIBRATION];
    for d in ds.iter_mut() {
        if !completed {
            break;
        }
        k += 1;
        match trial(NOP, 0, 0, k) {
            Some(t) => *d = t.d,
            None => completed = false,
        }
    }
    ds.sort_unstable();
    let c0 = ds[CALIBRATION / 2];
    log!(
        "S1P_PHASE_ZERO c0={c0} min={} max={} trials={CALIBRATION}\n",
        ds[0],
        ds[CALIBRATION - 1]
    )
    .ok();
    'rows: for (index, row) in KINDS.iter().enumerate() {
        for dir in 0..2u32 {
            if !completed {
                break 'rows;
            }
            let mut tally = Tally::new();
            let mut prev = cycles();
            for rep in 0..REPS {
                for offset in -OFFSETS..=OFFSETS {
                    k += 1;
                    // 2.5 cycles per step (+-321 cycles): the second diagnostic reached only
                    // about +190 on one side of the window.
                    let c = 5 * offset / 2 + (rep % 2) as i32;
                    let result = trial(index as u32, dir, c, k);
                    let now = cycles();
                    tally.elapsed += u64::from(now.wrapping_sub(prev) & 0xff_ffff);
                    prev = now;
                    match result {
                        Some(t) => tally.add(row, &t, k, t.d - c0),
                        None => {
                            completed = false;
                            report(row, dir, &tally);
                            break 'rows;
                        }
                    }
                }
            }
            flagged |= tally.setup > 0 || (row.part == Barrier && tally.viol > 0);
            report(row, dir, &tally);
        }
    }
    ORDER.stop.store(stop_seq, Relaxed);
    dsb();
    rp1_rt::send_event();
    write(CTRL12, NEUTRAL);
    write(PAD12, PAD_NEUTRAL);
    read(CTRL12);
    write(SYST_CSR, 0);
    log!(
        "S1P_ORDER_END rows={} offsets={} reps={REPS} completed={} flagged={}\n",
        KINDS.len() * 2,
        2 * OFFSETS + 1,
        u8::from(completed),
        u8::from(flagged)
    )
    .ok();
    Outcome { completed, flagged }
}

/// The window of the phase histogram, two hex digits per 1-cycle bin (saturated at 0xff).
struct Hist;
impl core::fmt::Display for Hist {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for bin in &HIST[(SPAN - WINDOW) as usize..=(SPAN + WINDOW) as usize] {
            write!(f, "{:02x}", bin.load(Relaxed).min(0xff))?;
        }
        Ok(())
    }
}

fn range((lo, hi): (i32, i32)) -> (i32, i32) {
    if lo > hi { (0, -1) } else { (lo, hi) }
}

fn report(row: &Kind, dir: u32, t: &Tally) {
    let name = row.name;
    let dir = ["01", "10"][dir as usize];
    let (first_phase, first_trial) = t.first_viol.unwrap_or((0, 0));
    let (min_hits, below, empty) = t.coverage();
    let (vlo, vhi) = range(t.ranges[4]);
    log!(
        "S1P_ORDER row={name} dir={dir} trials={} setup={} viol={} first_viol_phase={first_phase} first_viol_trial={first_trial} viol_phase={vlo}..{vhi} gap_x_insn={} gap_y_insn={} x_cyc_min={} x_cyc_max={} y_cyc_min={} y_cyc_max={}\n",
        t.trials, t.setup, t.viol, row.gap_x, row.gap_y, t.x_cyc.0, t.x_cyc.1, t.y_cyc.0, t.y_cyc.1
    )
    .ok();
    log!(
        "S1P_PHASE row={name} dir={dir} window={WINDOW} min_hits={min_hits} below={below} empty={empty} out={} need={PHASE_MIN}\n",
        t.out
    )
    .ok();
    log!(
        "S1P_PHASE_HIST row={name} dir={dir} from={} hits={}\n",
        -WINDOW,
        Hist
    )
    .ok();
    let duty_ppm = (t.masked_sum * 1_000_000)
        .checked_div(t.elapsed)
        .unwrap_or(0);
    log!(
        "S1P_MASKED row={name} dir={dir} max_cyc={} sum_cyc={} elapsed_cyc={} duty_ppm={duty_ppm}\n",
        t.masked_max, t.masked_sum, t.elapsed
    )
    .ok();
    if row.family == R {
        let [fo, fnew, un, uo, _] = t.ranges.map(range);
        log!(
            "S1P_ORDER_R row={name} dir={dir} fo={} fn={} un={} uo={} other={} rb_other={} fo_phase={}..{} fn_phase={}..{} un_phase={}..{} uo_phase={}..{}\n",
            t.fo, t.fnew, t.un, t.uo, t.other, t.rb_other, fo.0, fo.1, fnew.0, fnew.1, un.0, un.1, uo.0, uo.1
        )
        .ok();
    } else {
        log!(
            "S1P_ORDER_MP row={name} dir={dir} covered={} lost={}\n",
            t.covered,
            t.lost
        )
        .ok();
    }
}

/// One trial on proc0. `None` if proc1 did not take part.
fn trial(kind: u32, dir: u32, c: i32, k: u32) -> Option<Trial> {
    write(CTRL12, NEUTRAL);
    write(PAD12, PAD_NEUTRAL);
    read(CTRL12);
    read(PAD12);
    dsb();
    ORDER.kind.store(kind, Relaxed);
    ORDER.offset.store(c as u32, Relaxed);
    ORDER.fine.store(dir << 8, Relaxed);
    dsb();
    ORDER.trial.store(k, Relaxed);
    dsb();
    let start = now_us();
    while ORDER.ready.load(Relaxed) != k {
        if now_us().wrapping_sub(start) > 2_000 {
            log!("S1P_PROC1_TIMEOUT trial={k} stage=ready\n").ok();
            return None;
        }
    }
    let masked_from = cycles();
    mask();
    write(word(&ORDER.go), k);
    while read(word(&ORDER.go)) != k {}
    let x_core = dir as usize;
    let mine = play(kind, x_core, 0, k, c);
    read(CTRL12);
    dsb();
    let start = cycles();
    while read(word(&ORDER.done)) != k {
        // EV with proc1 waiting: an event it may have missed is given again.
        sev();
        if cycles_since(start) > MASKED_LIMIT {
            unmask();
            log!("S1P_PROC1_TIMEOUT trial={k} stage=done\n").ok();
            return None;
        }
    }
    delay(SETTLE);
    let final_ctrl = read(CTRL12);
    unmask();
    let masked = cycles_since(masked_from);
    let s = |i: usize| ORDER.seen[i].load(Relaxed);
    let theirs = Ctx {
        stamp0: s(0),
        stamp1: s(1),
        a: s(2),
        b: s(3),
        c: s(4),
        n: s(5),
        ..Ctx::default()
    };
    let d = diff24(up(mine.stamp0), up(theirs.stamp0));
    let (x, y) = if x_core == 0 {
        (mine, theirs)
    } else {
        (theirs, mine)
    };
    Some(Trial {
        x_cyc: x.stamp0.wrapping_sub(x.stamp1) & 0xff_ffff,
        y_cyc: y.stamp0.wrapping_sub(y.stamp1) & 0xff_ffff,
        x_rb: x.a,
        y,
        d,
        final_ctrl,
        setup_bad: ORDER.setup.load(Relaxed) != 0,
        masked,
    })
}

/// proc1's part: follow trials until the coordinator writes `stop_seq`.
pub fn follow(stop_seq: u32) {
    cycles_start();
    // One core at a time, the other in WFE: the costs are not the other core's traffic.
    ORDER.following.store(!stop_seq, Relaxed);
    while ORDER.lat0.load(Relaxed) != stop_seq {
        rp1_rt::wait_for_event();
    }
    latency(1);
    let mut last = ORDER.trial.load(Relaxed);
    ORDER.following.store(stop_seq, Relaxed);
    rp1_rt::send_event();
    loop {
        if ORDER.stop.load(Relaxed) == stop_seq {
            write(SYST_CSR, 0);
            return;
        }
        let k = ORDER.trial.load(Relaxed);
        if k == last {
            continue;
        }
        last = k;
        let kind = ORDER.kind.load(Relaxed);
        let c = ORDER.offset.load(Relaxed) as i32;
        let dir = ORDER.fine.load(Relaxed) >> 8;
        // proc0 stored the neutral words, read them back and stored `trial` after a DSB: a
        // different value here is the MP_AS shape with readback and DSB failing (setup=).
        let setup_bad = read(CTRL12) != NEUTRAL || read(PAD12) != PAD_NEUTRAL;
        ORDER.setup.store(u32::from(setup_bad), Relaxed);
        mask();
        dsb();
        ORDER.ready.store(k, Relaxed);
        let start = cycles();
        let mut started = true;
        while read(word(&ORDER.go)) != k {
            if cycles_since(start) > MASKED_LIMIT {
                started = false;
                break;
            }
        }
        if !started {
            unmask();
            continue;
        }
        let ctx = play(kind, dir as usize, 1, k, c);
        read(CTRL12);
        dsb();
        // EV with proc0 waiting: an event it consumed before the flag landed is given again,
        // now that every store of this core has completed.
        sev();
        for (i, v) in [ctx.stamp0, ctx.stamp1, ctx.a, ctx.b, ctx.c, ctx.n]
            .into_iter()
            .enumerate()
        {
            ORDER.seen[i].store(v, Relaxed);
        }
        dsb();
        write(word(&ORDER.done), k);
        unmask();
    }
}
