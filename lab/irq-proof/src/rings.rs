//! Thread-mode ring data, credit and timing after the doorbell or timer ISR records its entry.
use crate::irq_message::{self, Message};
#[cfg(feature = "proc0-link")]
use crate::proof::now;
use rp1_link::{RingRx, notify::TicketDoorbell};
#[cfg(feature = "proc0-link")]
use rp1_link::{RingTx, notify::TicketIrq};
use rp1_proto::shm::Progress;

/// Request word 1 of the control blocks (`control` for proc1, `control0` for proc0).
pub mod command {
    /// Reset the Linux -> RP1 ring's counters: budget per drain `count`, run generation
    /// `seed`. Both blocks.
    pub const DOWN_START: u32 = 20;
    /// The Linux -> RP1 ring's counters into words 8..14 ([`super::Tally::words`]). Both blocks.
    pub const DOWN_REPORT: u32 = 21;
    /// proc0: send `count` messages on `events0` from main, `seed` = generation, word 8 = batch,
    /// word 9 = gap between batches in µs. Answered when all are sent.
    #[cfg(feature = "proc0-link")]
    pub const EVENTS: u32 = 22;
    /// proc0: start sending `count` messages on `tick0` after each TIMER_0 interrupt, one every word 8 µs, `seed` = generation. Answered at once.
    #[cfg(feature = "proc0-link")]
    pub const TICKS: u32 = 23;
    /// proc0: the tick counters into words 8..11 ([`super::Ticks::words`]).
    #[cfg(feature = "proc0-link")]
    pub const TICK_REPORT: u32 = 24;
    /// [`DOWN_START`] for the control run (j2): the reader drains without the readback of its
    /// arm that the protocol needs. Both blocks.
    pub const DOWN_START_WITHOUT_READBACK: u32 = 25;
}

/// What the reader saw on a Linux -> RP1 ring since the last `DOWN_START`.
#[derive(Clone, Copy, Default)]
pub struct Tally {
    /// Whole messages of this run, in order.
    pub received: u32,
    /// Messages of this run that are not whole or not the next in order.
    pub corrupt: u32,
    /// Whole messages of another generation: left by the writer of an earlier run.
    pub stale: u32,
    /// Handler entries with this core's doorbell set.
    pub entries: u32,
    /// Times a drain ran out of budget and raised the doorbell again.
    pub raises: u32,
    /// Drains that returned an error.
    pub errors: u32,
}
impl Tally {
    pub fn words(&self) -> [u32; 6] {
        [
            self.received,
            self.corrupt,
            self.stale,
            self.entries,
            self.raises,
            self.errors,
        ]
    }
}

/// A Linux -> RP1 ring drained in thread mode.
pub struct Reader<const PIN: u8, const CORE: u8> {
    ring: RingRx<Message, TicketDoorbell<PIN, CORE>>,
    tally: Tally,
    /// The run's generation and the `seq` expected next.
    generation: u32,
    next: u32,
    /// Messages per drain before it raises the doorbell again.
    budget: u32,
}

/// The budget until a `DOWN_START` gives another one.
const DEFAULT_BUDGET: u32 = 16;

impl<const PIN: u8, const CORE: u8> Reader<PIN, CORE> {
    pub fn new(ring: RingRx<Message, TicketDoorbell<PIN, CORE>>) -> Self {
        Self {
            ring,
            tally: Tally::default(),
            generation: 0,
            next: 0,
            budget: DEFAULT_BUDGET,
        }
    }

    /// Drain one budget after the ISR ack. The caller raises the doorbell again on More.
    pub fn drain(&mut self, entries: u32) -> bool {
        self.tally.entries += entries;
        let (tally, generation, next) = (&mut self.tally, self.generation, &mut self.next);
        let check = |m: Message| {
            if !irq_message::is_whole(&m) {
                tally.corrupt += 1;
            } else if m[2] != generation {
                tally.stale += 1;
            } else if m[0] != *next {
                tally.corrupt += 1;
                *next = m[0].wrapping_add(1);
            } else {
                tally.received += 1;
                *next = m[0].wrapping_add(1);
            }
        };
        match self.ring.drain(self.budget, check) {
            Ok(Progress::Idle) => false,
            Ok(Progress::More) => {
                self.tally.raises += 1;
                true
            }
            Err(_) => {
                self.tally.errors += 1;
                false
            }
        }
    }

    /// `DOWN_START` / `DOWN_START_WITHOUT_READBACK`.
    pub fn start(&mut self, budget: u32, generation: u32, readback: bool) {
        self.tally = Tally::default();
        self.generation = generation;
        self.next = 0;
        self.budget = budget;
        self.ring.__set_arm_readback(readback);
    }

    pub fn tally(&self) -> Tally {
        self.tally
    }
}

/// Serves `DOWN_START`, `DOWN_REPORT` and `DOWN_START_WITHOUT_READBACK` for the reader, answering in `request`. Returns `None` for any other command.
pub fn down_command<const PIN: u8, const CORE: u8>(
    reader: &mut Reader<PIN, CORE>,
    request: &mut [u32; 16],
) -> Option<u32> {
    let (command, count, seed) = (request[1], request[2], request[3]);
    match command {
        command::DOWN_START => reader.start(count, seed, true),
        command::DOWN_START_WITHOUT_READBACK => reader.start(count, seed, false),
        command::DOWN_REPORT => request[8..14].copy_from_slice(&reader.tally().words()),
        _ => return None,
    }
    Some(0)
}

/// proc0's `tick0` writer, one message per TIMER_0 entry, published in thread mode.
#[cfg(feature = "proc0-link")]
pub struct Ticks {
    ring: RingTx<Message, TicketIrq>,
    generation: u32,
    /// Messages sent in this run; the next one's `seq`.
    sent: u32,
    /// Ticks whose message found the ring full (it is not sent again).
    full: u32,
    errors: u32,
}
#[cfg(feature = "proc0-link")]
impl Ticks {
    pub fn new(ring: RingTx<Message, TicketIrq>) -> Self {
        Self {
            ring,
            generation: 0,
            sent: 0,
            full: 0,
            errors: 0,
        }
    }
    pub fn start(&mut self, generation: u32) {
        self.generation = generation;
        self.sent = 0;
        self.full = 0;
        self.errors = 0;
    }
    pub fn on_tick(&mut self) {
        match self
            .ring
            .send(&irq_message::message(self.sent, self.generation))
        {
            Ok(()) => self.sent += 1,
            Err(rp1_proto::Error::Full) => self.full += 1,
            Err(_) => self.errors += 1,
        }
    }
    pub fn words(&self) -> [u32; 3] {
        [self.sent, self.full, self.errors]
    }
}

/// `EVENTS`: `count` messages on `events0`, `batch` per `send_slice`, `gap_us` between batches.
/// Returns the errors (a stream that took over 180 s counts as one).
#[cfg(feature = "proc0-link")]
pub fn send_events(
    tx: &mut RingTx<Message, TicketIrq>,
    count: u32,
    generation: u32,
    batch: u32,
    gap_us: u32,
    mut service: impl FnMut(),
) -> u32 {
    const MAX_BATCH: usize = 32;
    let batch = (batch as usize).clamp(1, MAX_BATCH);
    let start = now();
    let mut buf = [[0u32; 4]; MAX_BATCH];
    let mut seq = 0;
    while seq < count {
        let k = (count - seq).min(batch as u32) as usize;
        for (j, slot) in buf[..k].iter_mut().enumerate() {
            *slot = irq_message::message(seq + j as u32, generation);
        }
        let mut done = 0;
        while done < k {
            service();
            match tx.send_slice(&buf[done..k]) {
                Ok(n) => done += n,
                Err(_) => return 1,
            }
            if now().wrapping_sub(start) > 180_000_000 {
                return 1;
            }
        }
        seq += k as u32;
        let sent_at = now();
        while now().wrapping_sub(sent_at) < gap_us {
            service();
        }
    }
    0
}
