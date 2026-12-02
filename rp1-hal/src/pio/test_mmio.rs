//! Thread-local register fixture for the PIO lifecycle trace.
extern crate std;

use core::cell::RefCell;
use std::{collections::BTreeMap, vec::Vec};

#[derive(Default)]
pub(crate) struct Trace {
    pub(crate) registers: BTreeMap<usize, u32>,
    pub(crate) writes: Vec<(usize, u32)>,
    /// Bits that read as 0 whatever was written, for registers with dropped bits.
    pub(crate) read_masks: BTreeMap<usize, u32>,
    /// Bits that read as 1 whatever was written, for read-only status bits.
    pub(crate) read_ones: BTreeMap<usize, u32>,
    reset_done_next: Option<u32>,
}

std::thread_local! {
    static TRACE: RefCell<Option<Trace>> = const { RefCell::new(None) };
}

pub(crate) fn record(trace: Trace, run: impl FnOnce()) -> Trace {
    TRACE.with(|slot| {
        assert!(slot.replace(Some(trace)).is_none());
        run();
        slot.take().unwrap()
    })
}

pub(crate) fn read(address: usize) -> Option<u32> {
    TRACE.with_borrow_mut(|slot| {
        let trace = slot.as_mut()?;
        let value = trace.registers.get(&address).copied().unwrap_or_default()
            & trace.read_masks.get(&address).copied().unwrap_or(u32::MAX)
            | trace.read_ones.get(&address).copied().unwrap_or(0);
        if address == 0x4001_4018
            && let Some(next) = trace.reset_done_next.take()
        {
            trace.registers.insert(address, next);
        }
        Some(value)
    })
}

pub(crate) fn write(address: usize, value: u32) -> bool {
    TRACE.with_borrow_mut(|slot| {
        let Some(trace) = slot.as_mut() else {
            return false;
        };
        trace.writes.push((address, value));
        match address {
            // Leave DONE at its old value for one poll after each reset write.
            0x4001_6000 => {
                trace.reset_done_next = Some(0);
            }
            0x4001_7000 => {
                trace.reset_done_next = Some(value);
            }
            // ICSR.PENDSTCLR clears the pending SysTick exception.
            0xe000_ed04 if value & (1 << 25) != 0 => {
                *trace.registers.entry(address).or_default() &= !(1 << 26);
            }
            // PIO IRQ: write 1 to clear.
            0xf000_0034 => {
                *trace.registers.entry(address).or_default() &= !value;
            }
            // GPIO and pad register aliases.
            0x400d_1000..=0x400d_3fff | 0x400f_1000..=0x400f_3fff => {
                let register = trace.registers.entry(address & !0x3000).or_default();
                *register = match address & 0x3000 {
                    0x1000 => *register ^ value,
                    0x2000 => *register | value,
                    _ => *register & !value,
                };
            }
            _ => {
                trace.registers.insert(address, value);
            }
        }
        true
    })
}

fn with<T>(f: impl FnOnce(&mut Trace) -> T) -> T {
    TRACE.with_borrow_mut(|slot| f(slot.as_mut().expect("inside record")))
}

/// The writes recorded so far.
pub(crate) fn writes() -> Vec<(usize, u32)> {
    with(|trace| trace.writes.clone())
}

pub(crate) fn writes_len() -> usize {
    with(|trace| trace.writes.len())
}

/// Sets a register as the hardware would, without recording a write.
pub(crate) fn set(address: usize, value: u32) {
    with(|trace| trace.registers.insert(address, value));
}
