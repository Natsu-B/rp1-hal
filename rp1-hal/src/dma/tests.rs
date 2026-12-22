extern crate std;
use super::*;
use crate::pio::{FSTAT, INSTR, PINCTRL, SHIFTCTRL, sm_reg};
use std::{
    collections::{BTreeMap, VecDeque},
    vec::Vec,
};

#[derive(Clone, Copy, Default)]
pub(super) enum DisableStatus {
    #[default]
    Immediate,
    Late,
    Missing,
}
/// TX words that a graceful disable of channel 0 must deliver before its engine stops. The DMA
/// refills the FIFO of SM0 at an opened request, a read of the time and, if `fast`, every pull.
pub(super) struct TxQueue {
    pub(super) capacity: u32,
    pub(super) level: u32,
    pub(super) behind: u32,
    pub(super) fast: bool,
}

/// A fake that retains status separately from CHEN and can refuse disable indefinitely.
#[derive(Default)]
pub(super) struct Fake {
    pub(super) regs: BTreeMap<usize, u32>,
    pub(super) writes: Vec<(usize, u32)>,
    pub(super) now: u64,
    pub(super) reads: usize,
    pub(super) stuck: bool,
    pub(super) refuse_stop: bool,
    pub(super) disable_status: DisableStatus,
    late_disabled: u8,
    pub(super) refuse_ack: bool,
    /// Status clears that take no effect before one does.
    pub(super) refused_acks: u32,
    pub(super) disable_delay: u64,
    pub(super) accept_pio_request: bool,
    pending_pio_request: bool,
    pub(super) tx_stop_watch: Option<(u8, u8)>,
    pub(super) tx_drain: Option<TxQueue>,
    pub(super) tx_disable_requested: bool,
    pub(super) tx_fifo: Option<VecDeque<u32>>,
    pub(super) fstat_override: Option<u32>,
    pub(super) tx_osr: u32,
    pub(super) tx_isr: u32,
    pub(super) dropped_writes: u32,
    /// Status that the device latches just before each coming status clear takes effect.
    pub(super) status_before_clear: VecDeque<u32>,
    /// Reads of CHEN before an accepted request ACK completes.
    pub(super) ack_delay: u32,
    ack_countdown: Option<(u8, u32)>,
    /// The device loses signal-enable writes.
    pub(super) ignore_signal: bool,
    /// Common pending stays asserted for latched status after signal closure.
    pub(super) ungated_pending: bool,
}
impl Fake {
    pub(super) fn deliver_disable(&mut self, n: u8) {
        assert_ne!(self.late_disabled & (1 << n), 0);
        self.late_disabled &= !(1 << n);
        self.stop(n, int::CH_DISABLED);
    }

    fn refill_tx(&mut self) {
        let open = self.regs.get(&0xf000_00e4).is_some_and(|v| v >> 31 != 0);
        let Some(tx) = self.tx_drain.as_mut().filter(|_| open) else {
            return;
        };
        let words = (tx.capacity - tx.level).min(tx.behind);
        tx.level += words;
        tx.behind -= words;
        if tx.behind == 0 && self.tx_disable_requested {
            self.tx_drain = None;
            self.stop(0, int::CH_DISABLED);
        }
    }

    pub(super) fn stop(&mut self, n: u8, status: u32) {
        *self.regs.entry(BASE + common::CHEN).or_default() &= !(1 << n);
        *self
            .regs
            .entry(channel_base(n) + ch::INTSTATUS)
            .or_default() |= status;
    }
}
impl Registers for Fake {
    fn read(&mut self, a: usize) -> u32 {
        self.reads += 1;
        if a == BASE + common::CHEN
            && let Some((n, reads)) = self.ack_countdown.take()
        {
            if reads == 0 {
                self.stop(n, int::DMA_TFR_DONE);
            } else if self.regs[&a] & (1 << n) != 0 {
                self.ack_countdown = Some((n, reads - 1));
            }
        }
        match a {
            _ if a == BASE + common::RESET => 0,
            _ if a == BASE + common::INTSTATUS => (0..8).fold(0, |pending, n| {
                let c = channel_base(n);
                let status = self.regs.get(&(c + ch::INTSTATUS)).copied().unwrap_or(0);
                let signal = self
                    .regs
                    .get(&(c + ch::INTSIGNAL_ENA))
                    .copied()
                    .unwrap_or(0);
                let asserted = status != 0 && (self.ungated_pending || status & signal != 0);
                pending | (u32::from(asserted) << n)
            }),
            _ if a >= channel_base(0) && (a - BASE) % CHANNEL_STRIDE == ch::INTSIGNAL_ENA => {
                self.regs.get(&a).copied().unwrap_or(0) | ch::INTSIGNAL_RESERVED
            }
            RESETS_DONE0 => RESET_BIT,
            0x400a_c024 => (self.now >> 32) as u32,
            0x400a_c028 => {
                self.now += 1;
                self.refill_tx();
                self.now as u32
            }
            FSTAT => {
                if let Some(value) = self.fstat_override {
                    return value;
                }
                let flags = *self.regs.get(&a).unwrap_or(&0);
                if let Some(tx) = &self.tx_drain {
                    let full = u32::from(tx.level == tx.capacity) << 16;
                    return full | (u32::from(tx.level == 0) << 24) | 0x0e00_0000;
                }
                if self.tx_fifo.as_ref().is_none_or(VecDeque::is_empty) {
                    flags | 0x0f00_0000
                } else {
                    flags | 0x0e00_0000
                }
            }
            _ => *self.regs.get(&a).unwrap_or(&0),
        }
    }

    fn write(&mut self, a: usize, v: u32) {
        if let Some((sm, pin)) = self.tx_stop_watch
            && ((a == BASE + common::CHEN && v == 0x100)
                || (a == crate::pio::sm_reg(sm, 0x18) && v == 0)
                || a == crate::pio::sm_reg(sm, 16))
        {
            assert_eq!(crate::read(0xf000_0000) & (1 << sm), 0);
            assert_ne!(crate::read(crate::gpio::pad(pin)) & (1 << 7), 0);
            assert_eq!(crate::read(crate::gpio::ctrl(pin)) & (3 << 14), 2 << 14);
        }
        self.writes.push((a, v));
        if (channel_base(0)..channel_base(8)).contains(&a) {
            let offset = a - channel_base(0);
            let n = offset / CHANNEL_STRIDE;
            let chen = self.regs.get(&(BASE + common::CHEN)).copied().unwrap_or(0);
            let locked = matches!(
                offset % CHANNEL_STRIDE,
                ch::INTSIGNAL_ENA | ch::INTSTATUS_ENA | ch::CFG_L | ch::CFG_H
            );
            if locked && chen & (1 << n) != 0 {
                self.dropped_writes += 1;
                return;
            }
        }
        if self.ignore_signal
            && (channel_base(0)..channel_base(8)).contains(&a)
            && (a - BASE) % CHANNEL_STRIDE == ch::INTSIGNAL_ENA
        {
            return;
        }
        match a {
            _ if a == BASE + common::CHEN => {
                for n in 0..8u8 {
                    let en = 1 << n;
                    if v & (en << common::CHEN_WE_SHIFT) == 0 {
                        continue;
                    }
                    if v & en == 0 {
                        // A disable write to an already idle channel cannot synthesize proof.
                        if self.tx_drain.is_some() && n == 0 {
                            self.tx_disable_requested = true;
                        } else if !self.refuse_stop
                            && self.regs.get(&a).is_some_and(|value| value & en != 0)
                        {
                            self.now += self.disable_delay;
                            let status = match self.disable_status {
                                DisableStatus::Immediate => int::CH_DISABLED,
                                DisableStatus::Late => {
                                    self.late_disabled |= 1 << n;
                                    0
                                }
                                DisableStatus::Missing => 0,
                            };
                            self.stop(n, status);
                        }
                    } else {
                        *self.regs.entry(a).or_default() |= en;
                        if !self.stuck || (self.accept_pio_request && self.pending_pio_request) {
                            self.pending_pio_request = false;
                            if self.ack_delay > 0 {
                                self.ack_countdown = Some((n, self.ack_delay));
                            } else {
                                self.stop(n, int::DMA_TFR_DONE | int::BLOCK_TFR_DONE);
                            }
                        }
                    }
                }
            }
            _ if a >= BASE + CHANNEL_BASE && (a - BASE) % CHANNEL_STRIDE == ch::INTCLEAR => {
                let status = self
                    .regs
                    .entry(a - ch::INTCLEAR + ch::INTSTATUS)
                    .or_default();
                *status |= self.status_before_clear.pop_front().unwrap_or(0);
                if self.refused_acks > 0 {
                    self.refused_acks -= 1;
                } else if !self.refuse_ack {
                    *status &= !v;
                }
            }
            _ if a == BASE + common::COMMON_INTCLEAR => {
                *self
                    .regs
                    .entry(BASE + common::COMMON_INTSTATUS)
                    .or_default() &= !v;
            }
            _ if a == sm_reg(0, INSTR) && self.tx_drain.is_some() => {
                assert_eq!(v, 0x8080);
                assert!(self.tx_disable_requested);
                let reg = |a| self.regs.get(&a).copied().unwrap_or(0);
                assert_ne!(reg(0xf000_00e4) & (1 << 31), 0);
                assert_eq!(reg(sm_reg(0, SHIFTCTRL)) & (1 << 17), 0);
                assert_eq!(reg(sm_reg(0, PINCTRL)) >> 29, 0);
                let tx = self.tx_drain.as_mut().unwrap();
                tx.level = tx.level.checked_sub(1).expect("a pull from an empty FIFO");
                if tx.fast {
                    self.refill_tx();
                }
            }
            _ if a == sm_reg(0, INSTR) && self.tx_fifo.is_some() => {
                assert_eq!(self.read(BASE + common::CHEN) & 1, 0);
                assert_eq!(self.read(0xf000_00e4), 0);
                assert_eq!(self.read(sm_reg(0, SHIFTCTRL)) & (1 << 17), 0);
                assert_eq!(self.read(sm_reg(0, PINCTRL)) >> 29, 0);
                match v {
                    0x8080 => self.tx_osr = self.tx_fifo.as_mut().unwrap().pop_front().unwrap(),
                    0xa0e3 => self.tx_osr = 0,
                    _ => panic!("unexpected forced instruction"),
                }
            }
            0xf000_0000 if v & (1 << 4) != 0 => {
                self.tx_isr = 0;
                self.regs.insert(a, v & 0xf);
            }
            _ => {
                // Masking DREQ stops new requests but leaves an issued request latched.
                if (0xf000_00e4..=0xf000_0148).contains(&a)
                    && matches!(a & 0x1f, 4 | 8)
                    && matches!(v, 0x8000_001f | 0x8000_0000)
                {
                    self.pending_pio_request = true;
                }
                self.regs.insert(a, v);
                if a == 0xf000_00e4 {
                    self.refill_tx();
                }
            }
        }
    }
}
pub(super) fn running() -> Fake {
    let mut f = Fake::default();
    start(&mut f).unwrap();
    f.writes.clear();
    f
}
pub(super) fn reg(f: &Fake, a: usize) -> u32 {
    f.writes.iter().rev().find(|w| w.0 == a).unwrap().1
}

#[test]
fn address_map_follows_the_datasheet() {
    assert_eq!(BusAddr::from_proc(0x2000_0000), Ok(BusAddr(0xc0_2000_0000)));
    assert_eq!(BusAddr::from_proc(0x2000_fffc), Ok(BusAddr(0xc0_2000_fffc)));
    assert_eq!(BusAddr::from_proc(0x4005_0060), Ok(BusAddr(0xc0_4005_0060)));
    assert_eq!(BusAddr::from_proc(0x8100_0000), Ok(BusAddr(0x80_0100_0000)));
    assert_eq!(BusAddr::host_phys(0x2200_0000), BusAddr(0x10_2200_0000));
    for local in [
        0,
        0x1000_0000,
        0x1000_2000,
        0x2001_0000,
        0x4040_0000,
        0xc000_0000,
    ] {
        assert_eq!(
            BusAddr::from_proc(local),
            Err(Error::NotDmaVisible),
            "{local:#x}"
        );
    }
}

#[test]
fn width_follows_alignment_and_caps_at_128_bits() {
    assert_eq!(width_log2(0, 0, 4096), 4);
    assert_eq!(width_log2(4, 0, 4096), 2);
    assert_eq!(width_log2(0, 0, 6), 1);
    assert_eq!(width_log2(1, 0, 16), 0);
    assert_eq!(max_block_bytes(4), MAX_BLOCK_TS << 4);
}

#[test]
fn init_starts_clock_releases_reset_and_enables_controller() {
    let mut f = Fake::default();
    start(&mut f).unwrap();
    assert!(f.writes.contains(&(RESETS_CLR0, RESET_BIT)));
    assert!(f.writes.contains(&(BASE + common::RESET, 1)));
    assert_eq!(reg(&f, BASE + common::CFG), common::CFG_DMAC_EN);
    assert_eq!(reg(&f, BASE + common::CHEN), 0xff00);
    clock_current(&mut f).unwrap();
}

#[test]
fn single_block_programs_linux_compatible_fields() {
    let mut f = running();
    let mut state = State::Idle;
    start_block::<Polled<1>>(
        &mut f,
        2,
        &mut state,
        BusAddr(0xc0_2000_1000),
        BusAddr(0x80_0100_0040),
        0x400,
    )
    .unwrap();
    let c = channel_base(2);
    assert_eq!(c, 0x4018_8300);
    assert_eq!(reg(&f, c + ch::SAR), 0x2000_1000);
    assert_eq!(reg(&f, c + ch::SAR + 4), 0xc0);
    assert_eq!(reg(&f, c + ch::DAR + 4), 0x80);
    assert_eq!(reg(&f, c + ch::BLOCK_TS), 0x400 / 16 - 1);
    assert_eq!(
        reg(&f, c + ch::CTL_L),
        ctl_l::NONPOSTED_LAST_WRITE_EN | (1 << 18) | (1 << 14) | (4 << 11) | (4 << 8)
    );
    assert_eq!(
        reg(&f, c + ch::CTL_H),
        (1 << 6) | (3 << 7) | (1 << 15) | (3 << 16)
    );
    assert_eq!(reg(&f, c + ch::CFG_L), 0);
    assert_eq!(reg(&f, c + ch::CFG_H), (2 << 20) | (1 << 3) | (1 << 4));
    assert_eq!(reg(&f, BASE + common::CHEN), (1 << 2) | (1 << 10));
    assert_eq!(
        observe::<Polled<1>>(&mut f, 2, &mut state, &mut 0),
        Some(Ok(()))
    );
}

#[test]
fn stale_clock_is_a_precondition_error() {
    let mut f = running();
    clock_current(&mut f).unwrap();
    let ctrl = generator().ctrl;
    f.regs.insert(ctrl, 0);
    assert_eq!(clock_current(&mut f), Err(Error::Precondition));
}

fn channel<const N: u8>() -> Channel<N, Polled<1>> {
    Channel {
        state: State::Idle,
        gate: (),
        _local: core::marker::PhantomData,
    }
}

#[test]
fn failed_admission_preserves_both_leases_and_does_not_enable() {
    let mut io = running();
    let mut channel = channel::<2>();
    let pool = pool::fake_pool::<2>();
    let mut source = pool.lease(0, 64).unwrap();
    let mut destination = pool.lease(1, 4).unwrap();
    assert!(matches!(
        start_leased::<Polled<1>>(
            &mut io,
            2,
            &mut channel.state,
            &mut source,
            &mut destination
        ),
        Err(Error::Invalid)
    ));
    assert!(io.writes.is_empty());
    assert!(!source.is_quarantined());
    assert!(!destination.is_quarantined());
    drop((source, destination));
    assert!(pool.leases(64).is_ok());
    let start = BusAddr(BusAddr::SRAM);
    for (src, dst, len) in [
        (start, start, 16),
        (start, BusAddr(start.0 + 8), 16),
        (start, BusAddr(start.0 + 80), 0),
        (
            start,
            BusAddr(start.0 + 0x100_0000),
            max_block_bytes(4) + 16,
        ),
        (start, BusAddr((1 << 40) - 8), 16),
    ] {
        assert_eq!(
            start_block::<Polled<1>>(&mut io, 2, &mut channel.state, src, dst, len),
            Err(Error::Invalid)
        );
    }
    assert!(io.writes.is_empty());
}

#[test]
fn pool_excludes_remote_peripheral_stack_and_sram_crossings() {
    for (addr, len) in [
        (0x8000_0000, 64),
        (0x4005_0060, 64),
        (0x1000_1000, 64),
        (0x2000_fff0, 64),
        (usize::MAX, 16),
    ] {
        assert_eq!(pool::sram(addr, len), Err(Error::NotDmaVisible));
    }
    assert_eq!(
        pool::sram(0x2000_fff0, 16),
        Ok(BusAddr(BusAddr::SRAM + 0xfff0))
    );
}

#[test]
fn leases_are_unique_and_released_exactly_once() {
    let pool = pool::fake_pool::<2>();
    let mut first = pool.lease(0, 4096).unwrap();
    assert!(matches!(pool.lease(0, 1), Err(Error::Busy)));
    assert_eq!(first.set_len(4097), Err(Error::Invalid));
    first.set_len(4).unwrap();
    assert!(matches!(pool.lease(0, 1), Err(Error::Busy)));
    drop(first);
    let second = pool.lease(0, 1).unwrap();
    assert!(matches!(pool.lease(0, 1), Err(Error::Busy)));
    core::mem::forget(second);
    assert!(matches!(pool.lease(0, 1), Err(Error::Busy)));
    assert!(pool.lease(1, 1).is_ok());
    let pool = pool::fake_pool::<2>();
    let second = pool.lease(1, 1).unwrap();
    assert!(matches!(pool.leases(1), Err(Error::Busy)));
    assert!(pool.lease(0, 1).is_ok());
    drop(second);
    assert!(pool.leases(1).is_ok());
}

#[test]
fn forgotten_transfer_keeps_slots_and_blocks_channel_until_current_generation_drains() {
    let mut io = running();
    io.stuck = true;
    io.refuse_stop = true;
    let pool = pool::fake_pool::<4>();
    let mut channel = channel::<2>();
    let [mut src, mut dst, mut next_src, mut next_dst] = pool.leases(64).unwrap();
    let transfer =
        start_leased::<Polled<1>>(&mut io, 2, &mut channel.state, &mut src, &mut dst).unwrap();
    core::mem::forget(transfer);
    assert!(src.as_slice().is_empty());
    assert!(dst.as_mut_slice().is_empty());
    assert_eq!(dst.set_len(4), Err(Error::Busy));
    assert_eq!(channel.recover(&mut io), Err(Error::Recovering));
    assert!(matches!(
        start_leased::<Polled<1>>(&mut io, 2, &mut channel.state, &mut next_src, &mut next_dst),
        Err(Error::Busy)
    ));
    assert!(!next_src.is_quarantined());
    assert!(!next_dst.is_quarantined());
    io.stop(2, int::CH_DISABLED | int::DMA_TFR_DONE);
    channel.recover(&mut io).unwrap();
    assert_eq!(io.read(channel_base(2) + ch::INTSTATUS), 0);
    assert!(matches!(
        start_leased::<Polled<1>>(&mut io, 2, &mut channel.state, &mut src, &mut dst),
        Err(Error::Busy)
    ));
    drop((src, dst));
    assert!(matches!(pool.lease(0, 64), Err(Error::Busy)));
    assert!(matches!(pool.lease(1, 64), Err(Error::Busy)));
    let mut transfer =
        start_leased::<Polled<1>>(&mut io, 2, &mut channel.state, &mut next_src, &mut next_dst)
            .unwrap();
    assert_eq!(transfer.raw.poll(&mut io), None);
    io.stop(2, int::DMA_TFR_DONE);
    transfer.release_on_drop(&mut io);
    drop(transfer);
    assert!(!next_src.is_quarantined());
    assert!(!next_dst.is_quarantined());
    drop((next_src, next_dst));
    assert!(pool.lease(2, 64).is_ok());
    assert!(pool.lease(3, 64).is_ok());
}

#[test]
fn stuck_drop_is_bounded_and_quarantines_both_slots() {
    let mut io = running();
    io.stuck = true;
    io.refuse_stop = true;
    let pool = pool::fake_pool::<2>();
    let mut channel = channel::<7>();
    let [mut src, mut dst] = pool.leases(4).unwrap();
    let mut transfer =
        start_leased::<Polled<1>>(&mut io, 7, &mut channel.state, &mut src, &mut dst).unwrap();
    let reads = io.reads;
    let writes = io.writes.len();
    transfer.release_on_drop(&mut io);
    core::mem::forget(transfer); // the fake already ran release_on_drop
    assert!(io.reads - reads <= 5);
    assert_eq!(io.writes.len() - writes, 1);
    assert_eq!(reg(&io, BASE + common::CHEN), 1 << 15);
    assert_eq!(channel.state, State::Stopping);
    assert!(src.as_slice().is_empty());
    assert!(dst.as_mut_slice().is_empty());
    drop((src, dst));
    assert!(matches!(pool.lease(0, 4), Err(Error::Busy)));
    assert!(matches!(pool.lease(1, 4), Err(Error::Busy)));
}

#[test]
fn stale_or_late_status_requires_idle_and_ack_before_rearm() {
    let mut io = running();
    io.stuck = true;
    io.refuse_stop = true;
    let mut channel = channel::<0>();
    let src = BusAddr(BusAddr::SRAM);
    let dst = BusAddr(src.0 + 128);
    let isr = channel_base(0) + ch::INTSTATUS;
    io.regs.insert(isr, int::DMA_TFR_DONE);
    io.refuse_ack = true;
    assert_eq!(
        start_block::<Polled<1>>(&mut io, 0, &mut channel.state, src, dst, 64),
        Err(Error::Busy)
    );
    assert!(!enabled(&mut io, 0));
    io.refuse_ack = false;
    start_block::<Polled<1>>(&mut io, 0, &mut channel.state, src, dst, 64).unwrap();
    assert_eq!(io.read(isr), 0);
    request_stop::<Polled<1>>(&mut io, 0, &mut channel.state, Error::Cancelled, &mut 0)
        .unwrap_err();
    io.regs.insert(isr, int::DMA_TFR_DONE);
    assert_eq!(
        observe::<Polled<1>>(&mut io, 0, &mut channel.state, &mut 0),
        None
    );
    io.stop(0, int::CH_DISABLED);
    io.refuse_ack = true;
    assert_eq!(channel.recover(&mut io), Err(Error::Recovering));
    io.refuse_ack = false;
    channel.recover(&mut io).unwrap();
    start_block::<Polled<1>>(&mut io, 0, &mut channel.state, src, dst, 64).unwrap();
    assert_eq!(
        observe::<Polled<1>>(&mut io, 0, &mut channel.state, &mut 0),
        None
    );
}

#[test]
fn a_fault_that_latches_before_the_status_clear_decides_the_outcome() {
    let mut io = running();
    io.stuck = true;
    let mut state = State::Idle;
    let src = BusAddr(BusAddr::SRAM);
    let dst = BusAddr(src.0 + 128);
    start_block::<Polled<1>>(&mut io, 2, &mut state, src, dst, 64).unwrap();
    io.stop(2, int::DMA_TFR_DONE);
    io.status_before_clear = [int::SRC_DEC_ERR].into();
    let mut status = 0;
    let both = int::DMA_TFR_DONE | int::SRC_DEC_ERR;
    assert_eq!(
        observe::<Polled<1>>(&mut io, 2, &mut state, &mut status),
        Some(Err(Error::Bus(both)))
    );
    assert_eq!((state, status), (State::Idle, both));
    assert_eq!(io.read(channel_base(2) + ch::INTSTATUS), 0);

    start_block::<Polled<1>>(&mut io, 2, &mut state, src, dst, 64).unwrap();
    io.stop(2, int::DMA_TFR_DONE);
    io.status_before_clear = [int::CH_ABORTED].into();
    let mut status = 0;
    let quarantined = Error::Quarantined(int::DMA_TFR_DONE | int::CH_ABORTED);
    assert_eq!(
        observe::<Polled<1>>(&mut io, 2, &mut state, &mut status),
        Some(Err(quarantined))
    );
    assert_eq!(status, int::DMA_TFR_DONE | int::CH_ABORTED);
    assert_eq!(state, State::Aborted);
    // The abort itself stays in the device until it is acknowledged.
    assert_eq!(io.read(channel_base(2) + ch::INTSTATUS), int::CH_ABORTED);
}

#[test]
fn bits_cleared_by_a_failed_acknowledge_still_decide_the_outcome() {
    let mut io = running();
    io.stuck = true;
    let mut channel = channel::<2>();
    let src = BusAddr(BusAddr::SRAM);
    let dst = BusAddr(src.0 + 128);
    start_block::<Polled<1>>(&mut io, 2, &mut channel.state, src, dst, 64).unwrap();
    let mut transfer =
        core::mem::ManuallyDrop::new(RawTransfer::<Polled<1>>::new(2, &mut channel.state));
    io.stop(2, int::DMA_TFR_DONE);
    // A fault latches inside the first clear and the disable inside the second.
    io.status_before_clear = [int::SRC_DEC_ERR, int::CH_DISABLED].into();
    let results: Vec<_> = (0..4).map(|_| transfer.poll(&mut io)).collect();
    let all = int::DMA_TFR_DONE | int::SRC_DEC_ERR | int::CH_DISABLED;
    assert_eq!(
        results.last(),
        Some(&Some(Err(Error::Bus(all)))),
        "{results:?}"
    );
    assert_eq!(*transfer.state, State::Idle);

    // The next block starts without them.
    start_block::<Polled<1>>(&mut io, 2, transfer.state, src, dst, 64).unwrap();
    io.stop(2, int::DMA_TFR_DONE);
    assert_eq!(
        observe::<Polled<1>>(&mut io, 2, transfer.state, &mut 0),
        Some(Ok(()))
    );
}

#[test]
fn an_acknowledge_that_cannot_finish_quarantines_every_bit_seen() {
    let mut io = running();
    io.stuck = true;
    let mut channel = channel::<2>();
    let src = BusAddr(BusAddr::SRAM);
    let dst = BusAddr(src.0 + 128);
    start_block::<Polled<1>>(&mut io, 2, &mut channel.state, src, dst, 64).unwrap();
    let mut transfer =
        core::mem::ManuallyDrop::new(RawTransfer::<Polled<1>>::new(2, &mut channel.state));
    io.stop(2, int::DMA_TFR_DONE);
    // Every clear is raced, and the last one by a bit that stays.
    let late = [
        int::SRC_DEC_ERR,
        int::CH_DISABLED,
        int::SRC_DEC_ERR << 1,
        int::CH_ABORTED,
    ];
    io.status_before_clear = late.into();
    let all = int::DMA_TFR_DONE | late.iter().fold(0, |all, bit| all | bit);
    for _ in 0..3 {
        assert_eq!(transfer.poll(&mut io), Some(Err(Error::Quarantined(all))));
    }
    assert_eq!(*transfer.state, State::Aborted);
    assert_eq!(
        start_block::<Polled<1>>(&mut io, 2, transfer.state, src, dst, 64),
        Err(Error::Busy)
    );
}

#[test]
fn a_late_abort_replaces_every_stored_outcome() {
    let src = BusAddr(BusAddr::SRAM);
    let dst = BusAddr(src.0 + 128);
    for fault in [0, int::SRC_DEC_ERR] {
        let mut io = running();
        io.stuck = true;
        io.refuse_stop = true;
        let mut channel = channel::<2>();
        start_block::<Polled<1>>(&mut io, 2, &mut channel.state, src, dst, 64).unwrap();
        let mut transfer =
            core::mem::ManuallyDrop::new(RawTransfer::<Polled<1>>::new(2, &mut channel.state));
        if fault == 0 {
            assert_eq!(
                transfer.stop(&mut io, Error::Cancelled),
                Err(Error::Recovering)
            );
        } else {
            io.regs.insert(channel_base(2) + ch::INTSTATUS, fault);
            assert_eq!(transfer.poll(&mut io), None);
        }
        io.stop(2, int::CH_ABORTED);
        let quarantined = Error::Quarantined(fault | int::CH_ABORTED);
        for _ in 0..2 {
            assert_eq!(transfer.poll(&mut io), Some(Err(quarantined)));
            assert_eq!(transfer.stop(&mut io, Error::Cancelled), Err(quarantined));
            let end = Deadline::after_ticks(read_instant(&mut io), 5).unwrap();
            assert_eq!(transfer.wait_accepted(&mut io, end), Err(quarantined));
        }
    }
}

#[test]
fn a_late_abort_keeps_the_leases_of_a_cancelled_copy() {
    let mut io = running();
    io.stuck = true;
    io.refuse_stop = true;
    let pool = pool::fake_pool::<2>();
    let [mut src, mut dst] = pool.leases(64).unwrap();
    let mut channel = channel::<6>();
    let transfer =
        start_leased::<Polled<1>>(&mut io, 6, &mut channel.state, &mut src, &mut dst).unwrap();
    let mut transfer = core::mem::ManuallyDrop::new(transfer);
    assert_eq!(
        transfer.raw.stop(&mut io, Error::Cancelled),
        Err(Error::Recovering)
    );
    io.stop(6, int::CH_ABORTED);
    assert_eq!(
        transfer.raw.poll(&mut io),
        Some(Err(Error::Quarantined(int::CH_ABORTED)))
    );
    transfer.release_on_drop(&mut io);
    let _ = transfer;
    assert!(src.is_quarantined() && dst.is_quarantined());
}

#[test]
fn a_start_does_not_erase_a_fault_that_latched_after_retirement() {
    let mut io = running();
    io.stuck = true;
    let mut channel = channel::<2>();
    let src = BusAddr(BusAddr::SRAM);
    let dst = BusAddr(src.0 + 128);
    let isr = channel_base(2) + ch::INTSTATUS;
    for status in [int::SRC_DEC_ERR, int::CH_ABORTED] {
        io.regs.insert(isr, status);
        let writes = io.writes.len();
        for _ in 0..2 {
            assert_eq!(
                start_block::<Polled<1>>(&mut io, 2, &mut channel.state, src, dst, 64),
                Err(Error::Busy)
            );
        }
        assert_eq!(io.read(isr), status);
        assert!(!io.writes[writes..].contains(&(channel_base(2) + ch::INTCLEAR, int::ALL)));
        let expected = match status {
            int::CH_ABORTED => Err(Error::Quarantined(status)),
            _ => Ok(()),
        };
        assert_eq!(channel.recover(&mut io), expected);
        assert_eq!(io.read(isr) == 0, expected.is_ok());
    }
    assert_eq!(channel.acknowledge_abort(&mut io), Ok(()));
    // A late terminal bit of a finished block is harmless.
    io.regs.insert(isr, int::CH_DISABLED);
    start_block::<Polled<1>>(&mut io, 2, &mut channel.state, src, dst, 64).unwrap();
}

#[test]
fn recovery_reports_both_completion_and_an_abort_latched_during_clear() {
    let mut io = running();
    let mut channel = channel::<2>();
    channel.state = State::Stopping;
    io.stop(2, int::DMA_TFR_DONE);
    io.status_before_clear = [int::CH_ABORTED].into();
    assert_eq!(
        channel.recover(&mut io),
        Err(Error::Quarantined(int::DMA_TFR_DONE | int::CH_ABORTED))
    );
}

#[test]
fn abort_is_not_a_drain_even_with_chen_clear() {
    let mut io = running();
    io.stuck = true;
    let mut channel = channel::<4>();
    let src = BusAddr(BusAddr::SRAM);
    let dst = BusAddr(src.0 + 128);
    start_block::<Polled<1>>(&mut io, 4, &mut channel.state, src, dst, 64).unwrap();
    io.stop(4, int::CH_ABORTED | int::CH_DISABLED);
    assert_eq!(
        channel.recover(&mut io),
        Err(Error::Quarantined(int::CH_ABORTED | int::CH_DISABLED))
    );
    assert_eq!(
        start_block::<Polled<1>>(&mut io, 4, &mut channel.state, src, dst, 64),
        Err(Error::Busy)
    );
}

#[test]
fn polling_uses_the_full_deadline_across_low_word_wrap() {
    let mut io = running();
    io.now = u32::MAX as u64 - 3;
    let end = Deadline::after_ticks(read_instant(&mut io), 8).unwrap();
    assert_eq!(
        wait_block(&mut io, end, |_| None::<Result<(), Error>>),
        Err(Error::Timeout)
    );
    assert_eq!(io.now, end.instant().ticks());
    // Retained completion wins at the deadline.
    assert_eq!(wait_block(&mut io, end, |_| Some(Ok(()))), Ok(()));
}

#[test]
fn a_bus_error_requests_stop_then_reports_the_original_fault() {
    let mut io = running();
    io.stuck = true;
    let mut channel = channel::<3>();
    let src = BusAddr(BusAddr::SRAM);
    let dst = BusAddr(src.0 + 128);
    start_block::<Polled<1>>(&mut io, 3, &mut channel.state, src, dst, 64).unwrap();
    io.regs
        .insert(channel_base(3) + ch::INTSTATUS, int::SRC_SLV_ERR);
    let end = Deadline::after_ticks(read_instant(&mut io), 50).unwrap();
    let mut transfer = RawTransfer::<Polled<1>>::new(3, &mut channel.state);
    assert_eq!(
        transfer.wait_accepted(&mut io, end),
        Err(Error::Bus(int::SRC_SLV_ERR))
    );
    assert_eq!(*transfer.state, State::Idle);
}

#[test]
fn an_invalid_polling_deadline_leaves_the_transfer_running() {
    let mut io = running();
    io.stuck = true;
    let pool = pool::fake_pool::<2>();
    let [mut src, mut dst] = pool.leases(64).unwrap();
    let mut channel = channel::<2>();
    let mut transfer = core::mem::ManuallyDrop::new(
        start_leased::<Polled<1>>(&mut io, 2, &mut channel.state, &mut src, &mut dst).unwrap(),
    );
    let invalid = Deadline::at(timer::Instant::from_ticks(io.now + u64::from(u32::MAX)));
    let before = io.writes.len();
    assert_eq!(
        transfer.raw.wait_accepted(&mut io, invalid),
        Err(Error::Wait(timer::Error::InvalidDeadline))
    );
    assert_eq!(&io.writes[before..], &[]);
    assert_eq!(transfer.raw.result, None);
    assert!(enabled(&mut io, 2));
    io.stop(2, int::DMA_TFR_DONE);
    assert_eq!(
        transfer.raw.wait_accepted(&mut io, invalid),
        Err(Error::Wait(timer::Error::InvalidDeadline))
    );
    assert_eq!(&io.writes[before..], &[]);
    let valid = Deadline::at(timer::Instant::from_ticks(io.now + 10));
    assert_eq!(transfer.raw.wait_accepted(&mut io, valid), Ok(()));
    transfer.release_on_drop(&mut io);
}

#[test]
fn an_invalid_raw_irq_wait_deadline_cannot_consume_visible_done() {
    use super::irq::tests::{isr, slot};
    use core::mem::ManuallyDrop;

    let _slot = slot();
    let mut io = running();
    io.stuck = true;
    let n = 2;
    let mut state = State::Idle;
    start_block::<Irq<0>>(
        &mut io,
        n,
        &mut state,
        BusAddr(BusAddr::SRAM),
        BusAddr(BusAddr::SRAM + 0x100),
        32,
    )
    .unwrap();
    let mut raw = ManuallyDrop::new(RawTransfer::<Irq<0>>::new(n, &mut state));
    io.stop(n, int::DMA_TFR_DONE);
    isr(&mut io, n).unwrap();
    assert!(!raw.expects_irq());
    let invalid = Deadline::at(timer::Instant::from_ticks(io.now + u64::from(u32::MAX)));
    let before = io.writes.len();
    assert_eq!(
        raw.probe_before_irq_wait(&mut io, invalid),
        Some(Err(Error::Wait(timer::Error::InvalidDeadline)))
    );
    assert_eq!(&io.writes[before..], &[]);
    assert_eq!(raw.result, None);
    let expired = Deadline::at(timer::Instant::from_ticks(io.now));
    assert_eq!(raw.probe_before_irq_wait(&mut io, expired), Some(Ok(())));
}

#[test]
fn a_copy_refuses_an_elapsed_deadline_before_the_clock_check_and_the_start() {
    let mut io = running();
    let pool = pool::fake_pool::<2>();
    let [mut src, mut dst] = pool.leases(64).unwrap();
    let mut channel = channel::<2>();
    let now = read_instant(&mut io);
    for (end, error) in [
        (
            Deadline::after_ticks(now, 0).unwrap(),
            timer::Error::Timeout,
        ),
        (
            Deadline::at(timer::Instant::from_ticks(now.ticks() + (1 << 40))),
            timer::Error::InvalidDeadline,
        ),
    ] {
        let before = io.writes.len();
        assert_eq!(
            copy_accepted::<Polled<1>, _>(
                &mut io,
                2,
                &mut channel.state,
                &mut src,
                &mut dst,
                end,
                |_| panic!("checked the clock")
            ),
            Err(error.into())
        );
        assert_eq!(&io.writes[before..], &[]);
        assert_eq!(
            copy_accepted::<Polled<1>, _>(
                &mut io,
                2,
                &mut State::Stopping,
                &mut src,
                &mut dst,
                end,
                |_| panic!("checked the clock")
            ),
            Err(Error::Busy)
        );
        assert_eq!(channel.state, State::Idle);
        assert!(!src.is_quarantined() && !dst.is_quarantined());
    }
}

#[test]
fn a_polling_timeout_keeps_the_copy_running_and_its_leases_claimed() {
    for complete in [true, false] {
        let mut io = running();
        io.stuck = true;
        io.refuse_stop = true;
        let pool = pool::fake_pool::<2>();
        let [mut src, mut dst] = pool.leases(64).unwrap();
        let mut channel = channel::<2>();
        let transfer =
            start_leased::<Polled<1>>(&mut io, 2, &mut channel.state, &mut src, &mut dst).unwrap();
        let mut transfer = core::mem::ManuallyDrop::new(transfer);
        let before = io.writes.len();
        let end = Deadline::after_ticks(read_instant(&mut io), 10).unwrap();
        assert_eq!(
            transfer.raw.wait_accepted(&mut io, end),
            Err(Error::Timeout)
        );
        assert_eq!(io.writes.len(), before);
        assert_eq!(*transfer.raw.state, State::Active);
        for slot in 0..2 {
            assert!(matches!(pool.lease(slot, 64), Err(Error::Busy)));
        }
        if complete {
            io.stop(2, int::DMA_TFR_DONE);
            let end = Deadline::after_ticks(read_instant(&mut io), 10).unwrap();
            assert_eq!(transfer.raw.wait_accepted(&mut io, end), Ok(()));
        }
        transfer.release_on_drop(&mut io);
        let _ = transfer;
        assert_eq!(src.is_quarantined(), !complete);
        assert_eq!(dst.is_quarantined(), !complete);
        assert_eq!(src.as_slice().is_empty(), !complete);
        assert_eq!(dst.as_mut_slice().is_empty(), !complete);
        drop((src, dst));
        for slot in 0..2 {
            assert_eq!(pool.lease(slot, 64).is_ok(), complete);
        }
    }
}

#[test]
fn a_completion_inside_the_timeout_stop_still_reports_the_timeout() {
    let mut io = running();
    io.stuck = true;
    let mut channel = channel::<2>();
    let src = BusAddr(BusAddr::SRAM);
    let dst = BusAddr(src.0 + 128);
    start_block::<Polled<1>>(&mut io, 2, &mut channel.state, src, dst, 64).unwrap();
    let mut transfer =
        core::mem::ManuallyDrop::new(RawTransfer::<Polled<1>>::new(2, &mut channel.state));
    io.stop(2, int::DMA_TFR_DONE);
    assert_eq!(
        transfer.finish_error(&mut io, Error::Timeout),
        Err(Error::Timeout)
    );
    assert_eq!(*transfer.state, State::Idle);
    assert_eq!(transfer.poll(&mut io), Some(Err(Error::Timeout)));
}

#[test]
fn an_operation_that_owns_its_transfer_stops_it_on_timeout() {
    for (refuse_stop, expected, state) in [
        (false, Error::Timeout, State::Idle),
        (true, Error::Recovering, State::Stopping),
    ] {
        let mut io = running();
        io.stuck = true;
        io.refuse_stop = refuse_stop;
        let mut channel = channel::<2>();
        let src = BusAddr(BusAddr::SRAM);
        let dst = BusAddr(src.0 + 128);
        start_block::<Polled<1>>(&mut io, 2, &mut channel.state, src, dst, 64).unwrap();
        let end = Deadline::after_ticks(read_instant(&mut io), 10).unwrap();
        let mut transfer =
            core::mem::ManuallyDrop::new(RawTransfer::<Polled<1>>::new(2, &mut channel.state));
        assert_eq!(transfer.wait_or_stop(&mut io, end), Err(expected));
        assert_eq!(*transfer.state, state);
        assert_eq!(transfer.result, Some(Err(Error::Timeout)));
        assert!(io.writes.contains(&(BASE + common::CHEN, 1 << 10)));
    }
}

#[test]
fn controller_rejects_busy_reserved_channel_then_retires_common_and_all_channel_status() {
    let mut io = running();
    io.regs.insert(BASE + common::CHEN, 1 << 7);
    assert_eq!(release_controller(&mut io), Err(Error::Busy));
    assert!(io.writes.is_empty());
    io.stop(7, int::CH_DISABLED);
    io.regs.insert(BASE + common::COMMON_INTSTATUS, 1 << 3);
    io.refuse_ack = true;
    assert_eq!(release_controller(&mut io), Err(Error::Recovering));
    assert_eq!(io.read(BASE + common::CFG), common::CFG_DMAC_EN);
    io.refuse_ack = false;
    release_controller(&mut io).unwrap();
    assert_eq!(io.read(BASE + common::COMMON_INTSTATUS), 0);
    assert_eq!(io.read(BASE + common::CFG), 0);
    for n in 0..8 {
        let c = channel_base(n);
        assert_eq!(reg(&io, c + ch::INTSIGNAL_ENA), 0);
        assert_eq!(reg(&io, c + ch::INTCLEAR), !int::CH_ABORTED);
        assert_eq!(reg(&io, c + ch::INTSTATUS_ENA), 0);
    }
}

#[test]
fn controller_waits_for_every_issued_channel_even_if_one_transfer_was_forgotten() {
    let mut io = running();
    io.stuck = true;
    io.refuse_stop = true;
    let mut ch0 = channel::<0>();
    let mut ch2 = channel::<2>();
    let pool = pool::fake_pool::<4>();
    let [mut s0, mut d0, mut s2, mut d2] = pool.leases(64).unwrap();
    core::mem::forget(
        start_leased::<Polled<1>>(&mut io, 0, &mut ch0.state, &mut s0, &mut d0).unwrap(),
    );
    core::mem::forget(
        start_leased::<Polled<1>>(&mut io, 2, &mut ch2.state, &mut s2, &mut d2).unwrap(),
    );
    let checked = ch0.recover(&mut io).and(ch2.recover(&mut io));
    assert_eq!(checked, Err(Error::Recovering));
    assert!(io.writes.contains(&(BASE + common::CHEN, 1 << 8)));
    assert!(io.writes.contains(&(BASE + common::CHEN, 1 << 10)));
    assert_eq!(release_controller(&mut io), Err(Error::Busy));
    io.stop(0, int::CH_DISABLED);
    ch0.recover(&mut io).unwrap();
    assert_eq!(ch2.recover(&mut io), Err(Error::Recovering));
    io.stop(2, int::CH_DISABLED);
    ch2.recover(&mut io).unwrap();
    release_controller(&mut io).unwrap();
    for slot in 0..4 {
        assert!(matches!(pool.lease(slot, 64), Err(Error::Busy)));
    }
}

#[test]
fn controller_release_preserves_an_abort_latched_during_clear() {
    let mut io = running();
    io.status_before_clear = [int::CH_ABORTED].into();
    assert_eq!(
        release_controller(&mut io),
        Err(Error::Quarantined(int::CH_ABORTED))
    );
    assert_eq!(io.read(channel_base(0) + ch::INTSTATUS), int::CH_ABORTED);
}

#[test]
fn controller_refuses_forced_abort_and_pending_abort_without_clearing_them() {
    let mut io = running();
    io.regs.insert(BASE + common::CHEN_H, 4);
    assert_eq!(release_controller(&mut io), Err(Error::Busy));
    io.regs.insert(BASE + common::CHEN_H, 0);
    io.stop(2, int::CH_ABORTED);
    assert_eq!(
        release_controller(&mut io),
        Err(Error::Quarantined(int::CH_ABORTED))
    );
    assert!(io.writes.is_empty());
}

#[test]
fn lease_range_checks_guards_and_overflow_before_start() {
    let pool = pool::fake_pool::<2>();
    let mut lease = pool.lease(0, 4).unwrap();
    assert_eq!(lease.set_range(17, 64), Ok(()));
    assert_eq!(lease.address(), Ok(BusAddr(BusAddr::SRAM + 0x2011)));
    assert_eq!(lease.len(), 64);
    assert_eq!(lease.set_range(usize::MAX, 1), Err(Error::Invalid));
    assert_eq!(lease.set_range(4095, 2), Err(Error::Invalid));
    assert_eq!(lease.address(), Ok(BusAddr(BusAddr::SRAM + 0x2011)));
    lease.set_len(4).unwrap();
    assert_eq!(lease.address(), Ok(BusAddr(BusAddr::SRAM + 0x2000)));
}

#[test]
fn cancellation_requires_even_a_late_disabled_status_before_reclaim() {
    let mut io = running();
    io.stuck = true;
    io.disable_status = DisableStatus::Late;
    let pool = pool::fake_pool::<2>();
    let [mut src, mut dst] = pool.leases(64).unwrap();
    let mut channel = channel::<6>();
    let mut transfer =
        start_leased::<Polled<1>>(&mut io, 6, &mut channel.state, &mut src, &mut dst).unwrap();
    assert_eq!(
        transfer.raw.stop(&mut io, Error::Cancelled),
        Err(Error::Recovering)
    );
    assert!(!enabled(&mut io, 6));
    let transfer = transfer.reclaim(&mut io).err().unwrap();
    assert!(matches!(pool.lease(0, 64), Err(Error::Busy)));
    assert!(matches!(pool.lease(1, 64), Err(Error::Busy)));
    io.deliver_disable(6);
    assert_eq!(transfer.reclaim(&mut io).ok(), Some(Err(Error::Cancelled)));
    assert!(!src.is_quarantined());
    assert!(!dst.is_quarantined());
    drop((src, dst));
    assert!(pool.leases(64).is_ok());
}

#[test]
fn an_idle_bus_fault_with_no_terminal_status_keeps_the_original_fault_and_claims() {
    let mut io = running();
    io.stuck = true;
    let pool = pool::fake_pool::<2>();
    let [mut src, mut dst] = pool.leases(64).unwrap();
    let mut channel = channel::<3>();
    let end = Deadline::after_ticks(read_instant(&mut io), 50).unwrap();
    let mut transfer =
        start_leased::<Polled<1>>(&mut io, 3, &mut channel.state, &mut src, &mut dst).unwrap();
    io.stop(3, int::SRC_DEC_ERR);
    assert_eq!(
        transfer.raw.wait_accepted(&mut io, end),
        Err(Error::Recovering)
    );
    assert_eq!(transfer.raw.result, Some(Err(Error::Bus(int::SRC_DEC_ERR))));
    assert_eq!(transfer.terminal_status(), 0);
    let mut transfer = transfer.reclaim(&mut io).err().unwrap();
    transfer.release_on_drop(&mut io);
    core::mem::forget(transfer);
    assert!(src.as_slice().is_empty());
    assert!(dst.as_mut_slice().is_empty());
    assert_eq!(channel.recover(&mut io), Err(Error::Recovering));
}

#[test]
fn a_disable_without_terminal_status_quarantines_after_drop() {
    let mut io = running();
    io.stuck = true;
    io.disable_status = DisableStatus::Missing;
    let pool = pool::fake_pool::<2>();
    let [mut src, mut dst] = pool.leases(64).unwrap();
    let mut channel = channel::<1>();
    let mut transfer =
        start_leased::<Polled<1>>(&mut io, 1, &mut channel.state, &mut src, &mut dst).unwrap();
    transfer.release_on_drop(&mut io);
    core::mem::forget(transfer);
    assert!(!enabled(&mut io, 1));
    assert!(src.as_slice().is_empty());
    assert!(dst.as_mut_slice().is_empty());
    drop((src, dst));
    assert!(matches!(pool.leases(64), Err(Error::Busy)));
}

#[test]
fn stop_until_caps_a_far_deadline_in_absolute_tick_order() {
    use crate::test_mmio::{Trace, record, set};
    use crate::timer::Instant;

    let mut attempts = 0;
    let end = Deadline::at(Instant::from_ticks(u64::MAX));
    record(Trace::default(), || {
        set(crate::TIMER_RAWL, 10);
        assert_eq!(
            stop_until(
                |end, probe| {
                    assert_eq!(end.instant().ticks(), 10 + u64::from(CANCEL_BOUND_US));
                    Ok(probe().unwrap())
                },
                end,
                || {
                    attempts += 1;
                    if attempts == 1 {
                        Err(Error::Recovering)
                    } else {
                        Ok(())
                    }
                }
            ),
            Ok(())
        );
    });
    assert_eq!(attempts, 2);
}
