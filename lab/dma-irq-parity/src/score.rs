//! What a recovery row may count. `lab/stack-paths/tests/dma_irq_score.rs` runs it on the host.

use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// How the cancels of one row ended.
#[derive(Default)]
pub struct Ends {
    /// A drain step proved the stop.
    pub drain: u32,
    /// The wait had its result without an IRQ.
    pub now: u32,
    pub irq: u32,
    pub expired: u32,
}

impl Ends {
    /// Scores one wait and returns whether IRQ40 ended it. The limit comes first: a result at
    /// or after it can be the deadline's own recheck. `pending` is a first probe without a
    /// result, and `delivered` a delivery after that probe.
    pub fn wait(&mut self, returned: u64, limit: u64, pending: bool, delivered: bool) -> bool {
        let irq = returned < limit && pending && delivered;
        let end = match irq {
            _ if returned >= limit => &mut self.expired,
            true => &mut self.irq,
            false => &mut self.now,
        };
        *end += 1;
        irq
    }
}

/// One channel as the IRQ40 handler reads it, before the dispatcher.
pub struct Registers {
    pub source: u32,
    pub enabled: bool,
    pub done: bool,
}

const SEEN: u32 = 1 << 31;

/// Catches the stop of a request ACK before anything clears its status.
pub struct AckWatch {
    /// CH_SAR of the awaited ACK block. Zero while closed.
    ack: AtomicU32,
    done: AtomicU32,
}

impl AckWatch {
    pub const fn new() -> Self {
        Self {
            ack: AtomicU32::new(0),
            done: AtomicU32::new(0),
        }
    }

    /// Opens only while the channel still holds the payload block, which reads the FIFO.
    pub fn open(&self, source: u32, fifo: u32, ack: u32) -> bool {
        let payload = source == fifo && fifo != ack;
        self.done.store(0, Relaxed);
        self.ack.store(if payload { ack } else { 0 }, Relaxed);
        payload
    }

    /// `cycles` is read after the registers, so it is not earlier than the DONE.
    pub fn irq(&self, registers: impl FnOnce() -> Registers, cycles: impl FnOnce() -> u32) {
        let ack = self.ack.load(Relaxed);
        if ack == 0 || self.seen() {
            return;
        }
        let channel = registers();
        if channel.source == ack && !channel.enabled && channel.done {
            self.done.store(SEEN | cycles(), Relaxed);
        }
    }

    pub fn seen(&self) -> bool {
        self.done.load(Relaxed) & SEEN != 0
    }

    /// The cycles of the ACK's stop, if it was seen while open.
    pub fn close(&self) -> Option<u32> {
        self.ack.store(0, Relaxed);
        self.seen().then(|| self.done.load(Relaxed) & !SEEN)
    }
}
