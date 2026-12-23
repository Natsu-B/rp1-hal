//! proc1: the outputs' owner, and the witness of what lands in `LEASE` and of the outputs'
//! levels. One loop without a wait: a wait would widen every bracket.
use crate::{rp1, shared::*};
use core::sync::atomic::{
    AtomicU32,
    Ordering::{Relaxed, Release},
};
use rp1_hal::{
    clocks::Clocks,
    log,
    pwm::{Config, DutyTicks},
};
use rp1_link::OpenError;
use rp1_proto::safety::lease::{State, Word};

/// The code of a trip that Linux ordered.
const TRIP_CODE: u16 = 0x5a;

/// 100 Hz on the 50 MHz PWM clock.
const PERIOD_TICKS: u32 = 500_000;
/// RIO0 SYNC_IN: the pads' levels.
const RIO_SYNC_IN: usize = 0x400e_000c;
/// One FORCE of both outputs may still be under way this long after EN fell.
const W_ALLOW_US: u32 = 5;
/// How long after EN's fall proc1 speaks for a stopped proc0.
const ORPHAN_US: u32 = 500_000;

pub fn run(p: rp1::Proc1Resources, clocks: &Clocks) -> ! {
    let pwm = p.pwm0.init(clocks).unwrap();
    let mut safe = (p.safety)
        .gpio12(pwm.channel0, Config::from_ticks(PERIOD_TICKS))
        .unwrap();
    let (mut init, mut link) = (Some(p.link), None);
    let mut lease = Landings::new();
    let mut pads = Pads::new();
    let mut commands = Commands::default();
    let mut orphan = false;
    loop {
        #[cfg(not(feature = "control"))]
        let _ = safe.service();
        #[cfg(feature = "control")]
        if safe.service() == rp1_hal::safety::Phase::Offered && SHARED.target_at.load(Relaxed) != 0
        {
            safe.arm_local();
        }
        lease.look();
        pads.look(safe.state().arm);
        match init.take().map(|token| token.try_open()) {
            Some(Ok(open)) => link = Some(open),
            Some(Err(OpenError::NotReady(token))) => init = Some(token),
            Some(Err(_)) => panic!("link open failed"),
            None => {}
        }
        if let Some(link) = &mut link
            && let Some([arm, duty]) = link.target.recv().unwrap()
        {
            SHARED.target_at.store(now().max(1), Relaxed);
            // A set-point of another arm, or after the arm's end, changes nothing.
            #[cfg(not(feature = "control"))]
            let _ = safe.drive(arm, || DutyTicks::new(duty));
            #[cfg(feature = "control")]
            let _ = (arm, safe.drive_local(|| DutyTicks::new(duty)));
        }
        if let Some((seq, op)) = commands.next() {
            let mut value = 0;
            match op {
                OP_TRIP => safe.trip(TRIP_CODE),
                OP_STOP_OWNER => {
                    commands.reply(seq, 0);
                    rp1_rt::status::stop(STOP_CODE)
                }
                OP_STOP_MONITOR => SHARED.stop.store(1, Relaxed),
                OP_GAP => value = lease.take_gap(),
                _ => {}
            }
            commands.reply(seq, value);
        }
        commands.records();
        let e = &SHARED.episode;
        if SHARED.stopped_at.load(Relaxed) != 0
            && !orphan
            && !pads.enabled
            && now().wrapping_sub(e.fall[1].load(Relaxed)) > ORPHAN_US
        {
            // proc0 is parked and prints no more.
            orphan = true;
            let [n, arm, stopped, rise, fall0, fall1, after, high] = [
                &e.count,
                &e.arm,
                &SHARED.stopped_at,
                &e.rise[1],
                &e.fall[0],
                &e.fall[1],
                &e.after,
                &e.after_high,
            ]
            .map(|word| word.load(Relaxed));
            log!("LEASE_ORPHAN n={n} arm={arm} stopped={stopped} rise={rise} fall={fall0},{fall1} after={after} after_high={high}\n").unwrap();
        }
    }
}

/// The new words of `LEASE`.
struct Landings {
    word: u32,
    /// The start of the last look, which read `word`.
    before: u32,
    /// The last landing, as late as it can have been.
    last: Option<u32>,
    gap: u32,
}
impl Landings {
    fn new() -> Self {
        Self {
            word: 0,
            before: now(),
            last: None,
            gap: 0,
        }
    }
    fn look(&mut self) {
        let start = now();
        let word = link_read(Word::Lease.offset());
        if word != self.word {
            let after = now();
            let landed = SHARED.landed.load(Relaxed);
            let row = &SHARED.landings[landed as usize % LANDINGS];
            for (slot, value) in row.iter().zip([self.before, after, word]) {
                slot.store(value, Relaxed);
            }
            SHARED.landed.store(landed.wrapping_add(1), Release);
            if let Some(last) = self.last.replace(after) {
                self.gap = self.gap.max(after.wrapping_sub(last));
            }
            self.word = word;
        }
        self.before = start;
    }
    /// The longest gap, also the one still open, at most 2^24 - 1 µs. Starts again.
    fn take_gap(&mut self) -> u32 {
        let open = self.last.map_or(0, |last| now().wrapping_sub(last));
        let gap = core::mem::take(&mut self.gap).max(open);
        gap.min(0x00ff_ffff)
    }
}

/// EN and PWM at GPIO23 and GPIO22.
struct Pads {
    last: u32,
    enabled: bool,
    high: bool,
    fell: u32,
}
impl Pads {
    fn new() -> Self {
        Self {
            last: now(),
            enabled: false,
            high: false,
            fell: now(),
        }
    }
    fn look(&mut self, arm: u32) {
        let e = &SHARED.episode;
        let at = now();
        let pads = unsafe { (RIO_SYNC_IN as *const u32).read_volatile() };
        let (high, enabled) = (pads & 1 << 22 != 0, pads & 1 << 23 != 0);
        let set = |words: &[AtomicU32; 2], values: [u32; 2]| {
            for (word, value) in words.iter().zip(values) {
                word.store(value, Relaxed);
            }
        };
        match (self.enabled, enabled) {
            (false, true) => {
                e.arm.store(arm, Relaxed);
                set(&e.rise, [self.last, at]);
                for word in [&e.edges, &e.after, &e.after_high, &e.gap] {
                    word.store(0, Relaxed);
                }
                count(&e.count);
            }
            (true, true) => {
                if high && !self.high {
                    count(&e.edges);
                }
            }
            (true, false) => {
                set(&e.fall, [self.last, at]);
                self.fell = at;
            }
            (false, false) => {
                if at.wrapping_sub(self.fell) >= W_ALLOW_US {
                    count(&e.after);
                    if high {
                        count(&e.after_high);
                    }
                }
            }
        }
        let gap = at.wrapping_sub(self.last);
        if gap > e.gap.load(Relaxed) {
            e.gap.store(gap, Relaxed);
        }
        SHARED.enabled.store(u32::from(enabled), Relaxed);
        (self.last, self.enabled, self.high) = (at, enabled, high);
    }
}

/// The commands of the client's lab words.
#[derive(Default)]
struct Commands {
    seq: u32,
    op: u32,
    arm: u32,
}
impl Commands {
    fn next(&mut self) -> Option<(u32, u32)> {
        let word = link_read(COMMAND);
        let seq = word >> 8 & 0xff;
        if seq == 0 || seq == self.seq {
            return None;
        }
        (self.seq, self.op) = (seq, word & 0xff);
        Some((seq, self.op))
    }
    fn reply(&self, seq: u32, value: u32) {
        link_write(REPLY, seq << 24 | value);
    }
    /// One synthetic record, every field a function of its arm.
    fn records(&mut self) {
        let misordered = self.op == OP_RECORDS_MISORDERED;
        if self.op != OP_RECORDS && !misordered {
            return;
        }
        self.arm = self.arm % 0x0fff_fffe + 1;
        let arm = self.arm;
        let low = arm.wrapping_mul(0x9e37_79b9);
        let [state, trip, reason, at_low, at_high] = RECORD;
        if !misordered {
            link_write(trip, arm);
            dsb();
        }
        link_write(reason, arm % 7 + 1);
        link_write(at_low, low);
        link_write(at_high, !low);
        dsb();
        link_write(state, arm << 4 | State::Blocked as u32);
        if misordered {
            dsb();
            link_write(trip, arm);
        }
    }
}

fn dsb() {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags))
    };
}
