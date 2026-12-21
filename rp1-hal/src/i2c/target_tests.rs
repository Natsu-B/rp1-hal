extern crate std;

use super::*;
use std::{collections::VecDeque, vec::Vec};

const DEPTH: usize = 32;

#[derive(Default)]
struct Model {
    regs: [u32; 16],
    raw: u32,
    abort: u32,
    rx: VecDeque<u32>,
    tx: VecDeque<u8>,
    wire: Vec<u8>,
    matched: bool,
    general_call: bool,
    first: bool,
    missing_stop_filter: bool,
    foreign_activity: bool,
    stop_on_clear: bool,
    instant: u64,
}

fn index(reg: usize) -> usize {
    match reg {
        CON => 0,
        SAR => 1,
        ACK_GENERAL_CALL => 2,
        RX_TL => 3,
        TX_TL => 4,
        SPKLEN => 5,
        SDA_SETUP => 6,
        HOLD => 7,
        _ => panic!("unexpected config register {reg:#x}"),
    }
}

impl Model {
    fn start(&mut self, address: u16, ten_bit: bool, read: bool, restart: bool) -> bool {
        self.raw |= crate::pac::dw_i2c::intr::START_DET;
        if self.matched && restart {
            self.raw |= RESTART_DET;
        }
        let general_call =
            address == 0 && !read && !ten_bit && self.regs[index(ACK_GENERAL_CALL)] != 0;
        self.matched = general_call
            || (address == self.regs[index(SAR)] as u16
                && ten_bit == (self.regs[index(CON)] & TEN_BIT_TARGET != 0));
        self.first = true;
        self.general_call = general_call;
        if general_call {
            self.raw |= GEN_CALL;
        }
        if self.matched && read {
            self.request_read();
        }
        self.matched
    }

    fn receive(&mut self, byte: u8) -> bool {
        assert!(self.matched);
        if self.rx.len() == DEPTH {
            if self.regs[index(CON)] & RX_FIFO_FULL_HLD_CTRL == 0 {
                self.raw |= RX_OVER;
            }
            return false;
        }
        self.rx
            .push_back(u32::from(byte) | if self.first { FIRST_DATA_BYTE } else { 0 });
        self.first = false;
        true
    }

    fn request_read(&mut self) {
        if !self.tx.is_empty() {
            self.abort = ABRT_SLVFLUSH_TXFIFO | ((self.tx.len() as u32) << 23);
            self.tx.clear();
            self.raw |= TX_ABRT;
        }
        self.raw |= RD_REQ;
    }

    fn controller_reads(&mut self) -> Option<u8> {
        if self.raw & RD_REQ != 0 {
            return None;
        }
        match self.tx.pop_front() {
            Some(byte) => {
                self.wire.push(byte);
                Some(byte)
            }
            None => {
                self.request_read();
                None
            }
        }
    }

    fn stop(&mut self, read: bool) {
        if self.regs[index(CON)] & STOP_DET_IFADDRESSED == 0 || (self.matched && !self.general_call)
        {
            self.raw |= STOP_DET;
        }
        if read {
            self.raw |= RX_DONE;
        }
        self.matched = false;
    }

    fn clear(&mut self, bit: u32) -> u32 {
        let prev = self.raw & bit;
        self.raw &= !bit;
        prev
    }
}

impl Io for Model {
    fn read(&mut self, offset: usize) -> u32 {
        match offset {
            RAW => self.raw | if self.rx.is_empty() { 0 } else { RX_FULL },
            STATUS => {
                (if self.rx.is_empty() { 0 } else { RX_NOT_EMPTY })
                    | if self.matched || self.foreign_activity {
                        TARGET_ACTIVITY
                    } else {
                        0
                    }
                    | if self.tx.len() < DEPTH {
                        TX_NOT_FULL
                    } else {
                        0
                    }
            }
            DATA => self.rx.pop_front().unwrap(),
            ABORT_SOURCE => self.abort,
            CLEAR => core::mem::take(&mut self.raw),
            CLR_RX_DONE => self.clear(RX_DONE),
            CLR_STOP_DET => {
                if core::mem::take(&mut self.stop_on_clear) {
                    self.stop(false);
                }
                self.clear(STOP_DET)
            }
            CLR_RESTART_DET => self.clear(RESTART_DET),
            CLR_GEN_CALL => self.clear(GEN_CALL),
            CLR_RD_REQ => {
                assert!(!self.tx.is_empty(), "RD_REQ resumed without a byte");
                self.clear(RD_REQ)
            }
            CLR_RX_OVER => self.clear(RX_OVER),
            CLR_RX_UNDER => self.clear(RX_UNDER),
            CLR_TX_OVER => self.clear(TX_OVER),
            CLR_TX_ABRT => {
                self.abort = 0;
                self.clear(TX_ABRT)
            }
            reg => self.regs[index(reg)],
        }
    }

    fn write(&mut self, offset: usize, value: u32) {
        if offset == DATA {
            assert!(self.raw & RD_REQ != 0);
            assert_eq!(self.raw & TX_ABRT, 0);
            assert!(self.tx.len() < DEPTH);
            self.tx.push_back(u8::try_from(value).unwrap());
        } else {
            self.regs[index(offset)] = if offset == CON && self.missing_stop_filter {
                value & !STOP_DET_IFADDRESSED
            } else {
                value
            };
        }
    }

    fn now(&mut self) -> u32 {
        unreachable!()
    }
    fn instant(&mut self) -> Instant {
        Instant::from_ticks(self.instant)
    }
    fn sys_current(&mut self, _: &Clocks) -> bool {
        unreachable!()
    }
    fn sys_current_strict(&mut self, _: &Clocks) -> bool {
        unreachable!()
    }
    fn release_reset(&mut self, _: u32) -> Result<(), Error> {
        unreachable!()
    }
}

fn model(config: TargetConfig) -> (Target, Model) {
    let mut io = Model::default();
    let target = configure_target(&mut io, config, 200_000_000).unwrap();
    (target, io)
}

const ADDRESS: Address7 = Address7::new_const::<0x2d>();
const CONFIG: TargetConfig = match TargetConfig::new(ADDRESS) {
    Ok(config) => config,
    Err(_) => panic!("invalid test address"),
};

fn expect(target: &mut Target, io: &mut Model, event: Event) {
    assert_eq!(target.step(io), Ok(Some(event)));
}

#[test]
fn target_configures_hold_and_setup_at_each_ic_clk() {
    for (hz, hold, setup) in [(50_000_000, 15, 14), (200_000_000, 60, 51)] {
        let mut io = Model::default();
        configure_target(&mut io, CONFIG, hz).unwrap();
        assert_eq!(io.read(HOLD), hold * 0x1_0001);
        assert_eq!(io.read(SDA_SETUP), setup);
        assert_ne!(io.read(CON) & STOP_DET_IFADDRESSED, 0);
        configure_target(&mut io, CONFIG.with_general_call(true), hz).unwrap();
        assert_eq!(io.read(CON) & STOP_DET_IFADDRESSED, 0);
    }
    assert!(matches!(
        configure_target(&mut Model::default(), CONFIG, 50_000_001),
        Err(Error::Invalid)
    ));
    for address in 0..=0x7f {
        assert_eq!(
            TargetConfig::new(Address7::new(address).unwrap()).is_ok(),
            (0x08..0x78).contains(&address)
        );
    }
}

#[test]
fn target_keeps_the_write_whole_after_foreign_stop() {
    for (general_call, missing_stop_filter, stale_stop) in [
        (false, false, false),
        (false, true, true),
        (true, false, true),
    ] {
        for poll_before_byte in [false, true] {
            let mut io = Model {
                missing_stop_filter,
                ..Model::default()
            };
            let mut target =
                configure_target(&mut io, CONFIG.with_general_call(general_call), 200_000_000)
                    .unwrap();
            assert!(!io.start(0x2e, false, false, false));
            io.stop(false);
            assert_eq!(io.raw & STOP_DET != 0, stale_stop);
            assert!(io.start(0x2d, false, false, false));
            if poll_before_byte {
                assert_eq!(target.step(&mut io), Ok(None));
            }
            assert!(io.receive(1));
            expect(&mut target, &mut io, Event::Start);
            expect(&mut target, &mut io, Event::TransferWrite);
            let mut data = [0; 2];
            assert_eq!(target.read(&mut io, &mut data), 1);
            assert_eq!(target.step(&mut io), Ok(None));
            assert!(io.receive(2));
            io.stop(false);
            expect(&mut target, &mut io, Event::TransferWrite);
            assert_eq!(target.read(&mut io, &mut data[1..]), 1);
            assert_eq!(data, [1, 2]);
            expect(&mut target, &mut io, Event::Stop);
            assert_eq!(target.step(&mut io), Ok(None));
        }
    }
}

#[test]
fn target_reports_both_stops_when_two_writes_have_already_ended() {
    let (mut target, mut io) = model(CONFIG);
    for byte in [1, 2] {
        assert!(io.start(0x2d, false, false, false));
        assert!(io.receive(byte));
        io.stop(false);
    }
    for byte in [1, 2] {
        expect(&mut target, &mut io, Event::Start);
        expect(&mut target, &mut io, Event::TransferWrite);
        let mut out = [0; 2];
        assert_eq!(target.read(&mut io, &mut out), 1);
        assert_eq!(out[0], byte);
        expect(&mut target, &mut io, Event::Stop);
    }
    assert_eq!(target.step(&mut io), Ok(None));
}

#[test]
fn target_recovers_stop_lost_during_clear_at_the_next_address() {
    for foreign_activity in [false, true] {
        for next_read in [false, true] {
            let (mut target, mut io) = model(CONFIG);
            assert!(io.start(0x2d, false, false, false));
            assert!(io.receive(1));
            io.stop(false);
            assert!(io.start(0x2d, false, false, false));
            assert!(io.receive(2));

            if foreign_activity {
                io.stop(false);
                assert!(!io.start(0x2e, false, false, false));
                io.foreign_activity = true;
            } else {
                // W2 ends after STATUS reports activity, during CLR_STOP_DET.
                io.stop_on_clear = true;
            }
            for byte in [1, 2] {
                expect(&mut target, &mut io, Event::Start);
                expect(&mut target, &mut io, Event::TransferWrite);
                let mut data = [0; 2];
                assert_eq!(target.read(&mut io, &mut data), 1);
                assert_eq!(data[0], byte);
                if byte == 1 {
                    expect(&mut target, &mut io, Event::Stop);
                }
            }
            assert!(!io.stop_on_clear);
            assert_eq!(io.raw & (STOP_DET | RESTART_DET), 0);
            assert_eq!(target.step(&mut io), Ok(None));
            io.foreign_activity = false;

            assert!(io.start(0x2d, false, next_read, false));
            if !next_read {
                assert!(io.receive(3));
            }
            expect(&mut target, &mut io, Event::Stop);
            expect(&mut target, &mut io, Event::Start);
            if next_read {
                expect(&mut target, &mut io, Event::TransferRead);
                assert_eq!(target.write(&mut io, &[3]), Ok(1));
                assert_eq!(io.controller_reads(), Some(3));
            } else {
                expect(&mut target, &mut io, Event::TransferWrite);
                let mut data = [0];
                assert_eq!(target.read(&mut io, &mut data), 1);
                assert_eq!(data, [3]);
            }
            io.stop(next_read);
            expect(&mut target, &mut io, Event::Stop);
            assert_eq!(target.step(&mut io), Ok(None));
        }
    }
}

#[test]
fn target_recovers_missing_stop_after_a_read() {
    let (mut target, mut io) = model(CONFIG);
    assert!(io.start(0x2d, false, true, false));
    expect(&mut target, &mut io, Event::Start);
    expect(&mut target, &mut io, Event::TransferRead);
    assert_eq!(target.write(&mut io, &[1]), Ok(1));
    assert_eq!(io.controller_reads(), Some(1));
    io.stop(true);
    io.read(CLR_STOP_DET);
    assert!(io.start(0x2d, false, false, false));
    assert!(io.receive(2));
    expect(&mut target, &mut io, Event::Stop);
    expect(&mut target, &mut io, Event::Start);
    expect(&mut target, &mut io, Event::TransferWrite);
    let mut data = [0];
    assert_eq!(target.read(&mut io, &mut data), 1);
    assert_eq!(data, [2]);
    io.stop(false);
    expect(&mut target, &mut io, Event::Stop);
    assert_eq!(target.step(&mut io), Ok(None));
}

#[test]
fn target_drops_an_unqualified_address_only_stop() {
    let (mut target, mut io) = model(CONFIG);
    assert!(io.start(0x2d, false, false, false));
    io.stop(false);
    assert_eq!(target.step(&mut io), Ok(None));
    assert_eq!(io.raw & STOP_DET, 0);
}

#[test]
fn target_orders_back_to_back_writes_and_reads_after_late_service() {
    // The review reproducer leaves the driver in Idle until transfer two is addressed.
    for general_call in [false, true] {
        for next_read in [false, true] {
            for restart in [false, true] {
                let (mut target, mut io) = model(CONFIG.with_general_call(general_call));
                assert!(io.start(if general_call { 0 } else { 0x2d }, false, false, false));
                assert!(io.receive(1));
                if !restart {
                    io.stop(false);
                }
                assert!(io.start(0x2d, false, next_read, restart));
                if !next_read {
                    assert!(io.receive(2));
                }
                expect(
                    &mut target,
                    &mut io,
                    if general_call {
                        Event::GeneralCall
                    } else {
                        Event::Start
                    },
                );
                expect(&mut target, &mut io, Event::TransferWrite);
                let mut rx = [0; 2];
                assert_eq!(target.read(&mut io, &mut rx), 1);
                assert_eq!(rx[0], 1);
                expect(
                    &mut target,
                    &mut io,
                    if restart { Event::Restart } else { Event::Stop },
                );
                if !restart {
                    expect(&mut target, &mut io, Event::Start);
                }
                if next_read {
                    expect(&mut target, &mut io, Event::TransferRead);
                    assert_eq!(target.write(&mut io, &[2]), Ok(1));
                    assert_eq!(io.controller_reads(), Some(2));
                } else {
                    expect(&mut target, &mut io, Event::TransferWrite);
                    assert_eq!(target.read(&mut io, &mut rx[1..]), 1);
                    assert_eq!(rx, [1, 2]);
                }
                io.stop(next_read);
                expect(&mut target, &mut io, Event::Stop);
                assert_eq!(target.step(&mut io), Ok(None));
            }
        }
    }
}

#[test]
fn target_orders_back_to_back_boundaries_before_the_second_payload() {
    for (first_read, next_read) in [(false, false), (false, true), (true, false)] {
        for next_addressed in [false, true] {
            for restart in [false, true] {
                let (mut target, mut io) = model(CONFIG);
                assert!(io.start(0x2d, false, first_read, false));
                if !first_read {
                    assert!(io.receive(1));
                }
                expect(&mut target, &mut io, Event::Start);
                if first_read {
                    expect(&mut target, &mut io, Event::TransferRead);
                    assert_eq!(target.write(&mut io, &[1]), Ok(1));
                    assert_eq!(io.controller_reads(), Some(1));
                } else {
                    expect(&mut target, &mut io, Event::TransferWrite);
                    assert_eq!(target.read(&mut io, &mut [0]), 1);
                }
                if !restart {
                    io.stop(first_read);
                    if next_addressed {
                        assert!(io.start(0x2d, false, next_read, false));
                    }
                    expect(&mut target, &mut io, Event::Stop);
                } else if !next_addressed {
                    assert_eq!(target.step(&mut io), Ok(None));
                }
                if restart || !next_addressed {
                    assert!(io.start(0x2d, false, next_read, restart));
                }
                if next_addressed && !next_read {
                    assert!(io.receive(2));
                }
                if restart {
                    expect(&mut target, &mut io, Event::Restart);
                }
                if !next_addressed && !next_read {
                    assert!(io.receive(2));
                }
                if !restart {
                    expect(&mut target, &mut io, Event::Start);
                }
                if next_read {
                    expect(&mut target, &mut io, Event::TransferRead);
                    assert_eq!(target.write(&mut io, &[2]), Ok(1));
                    assert_eq!(io.controller_reads(), Some(2));
                } else {
                    expect(&mut target, &mut io, Event::TransferWrite);
                    let mut rx = [0];
                    assert_eq!(target.read(&mut io, &mut rx), 1);
                    assert_eq!(rx, [2]);
                }
                io.stop(next_read);
                expect(&mut target, &mut io, Event::Stop);
                assert_eq!(target.step(&mut io), Ok(None));
            }
        }
    }
}

#[test]
fn target_reports_restart_before_coalesced_stop_without_a_read_request() {
    let (mut target, mut io) = model(CONFIG);
    assert!(io.start(0x2d, false, false, false));
    assert!(io.receive(1));
    expect(&mut target, &mut io, Event::Start);
    expect(&mut target, &mut io, Event::TransferWrite);
    assert_eq!(target.read(&mut io, &mut [0]), 1);
    assert!(io.start(0x2d, false, false, true));
    io.stop(false);
    expect(&mut target, &mut io, Event::Restart);
    expect(&mut target, &mut io, Event::Stop);
    assert_eq!(target.step(&mut io), Ok(None));
}

#[test]
fn target_does_not_split_a_write_on_another_general_call_latch() {
    let (mut target, mut io) = model(CONFIG.with_general_call(true));
    assert!(io.start(0, false, false, false));
    expect(&mut target, &mut io, Event::GeneralCall);
    io.raw |= GEN_CALL;
    assert_eq!(target.step(&mut io), Ok(None));
    assert_eq!(io.raw & GEN_CALL, 0);
    assert!(io.receive(1));
    expect(&mut target, &mut io, Event::TransferWrite);
    let mut rx = [0; 2];
    assert_eq!(target.read(&mut io, &mut rx), 1);
    io.raw |= GEN_CALL;
    assert_eq!(target.step(&mut io), Ok(None));
    assert!(io.receive(2));
    io.stop(false);
    expect(&mut target, &mut io, Event::TransferWrite);
    assert_eq!(target.read(&mut io, &mut rx[1..]), 1);
    assert_eq!(rx, [1, 2]);
    expect(&mut target, &mut io, Event::Stop);
}

#[test]
fn target_reports_slave_arbitration_loss() {
    let (mut target, mut io) = model(CONFIG);
    io.raw = TX_ABRT;
    io.abort = ABRT_SLV_ARBLOST | (2 << 23);
    assert_eq!(
        target.step(&mut io),
        Err(TargetError::Bus(Error::ArbitrationLost))
    );
    assert_eq!(io.raw & TX_ABRT, 0);
}

#[test]
fn target_step_cannot_leave_the_irq_asserted_without_an_event_or_error() {
    for phase in [Phase::Idle, Phase::Started, Phase::Receive, Phase::Transmit] {
        let mut raw = EVENTS;
        loop {
            let (mut target, mut io) = model(CONFIG);
            target.phase = phase;
            io.raw = raw & !RX_FULL;
            io.abort = ABRT_SLVFLUSH_TXFIFO;
            if raw & RX_FULL != 0 {
                io.rx.push_back(FIRST_DATA_BYTE);
            }
            if target.step(&mut io) == Ok(None) {
                assert_eq!(io.read(RAW) & EVENTS, 0, "raw={raw:#x}");
            }
            if raw == 0 {
                break;
            }
            raw = (raw - 1) & EVENTS;
        }
    }
}

#[test]
fn target_read_after_write_drains_rx_before_restart_and_detects_stop() {
    let (mut target, mut io) = model(CONFIG);
    assert!(io.start(0x2d, false, false, false));
    assert!(io.receive(0x41));
    assert!(io.receive(0x42));
    assert!(io.start(0x2d, false, true, true));
    assert_eq!(io.controller_reads(), None);

    expect(&mut target, &mut io, Event::Start);
    expect(&mut target, &mut io, Event::TransferWrite);
    let mut rx = [0; 3];
    assert_eq!(target.read(&mut io, &mut rx), 2);
    assert_eq!(rx, [0x41, 0x42, 0]);
    expect(&mut target, &mut io, Event::Restart);
    expect(&mut target, &mut io, Event::TransferRead);
    assert_eq!(target.write(&mut io, &[0x55, 0x56]), Ok(2));
    assert_eq!(io.controller_reads(), Some(0x55));
    assert_eq!(io.controller_reads(), Some(0x56));
    io.stop(true);
    expect(&mut target, &mut io, Event::Stop);
    assert_eq!(target.step(&mut io), Ok(None));
}

#[test]
fn target_first_data_byte_preserves_two_writes_at_a_restart() {
    let (mut target, mut io) = model(CONFIG);
    assert!(io.start(0x2d, false, false, false));
    assert!(io.receive(1));
    assert!(io.start(0x2d, false, false, true));
    assert!(io.receive(2));
    io.stop(false);
    expect(&mut target, &mut io, Event::Start);
    expect(&mut target, &mut io, Event::TransferWrite);
    let mut out = [0; 2];
    assert_eq!(target.read(&mut io, &mut out), 1);
    expect(&mut target, &mut io, Event::Restart);
    expect(&mut target, &mut io, Event::TransferWrite);
    assert_eq!(target.read(&mut io, &mut out[1..]), 1);
    assert_eq!(out, [1, 2]);
    expect(&mut target, &mut io, Event::Stop);
}

#[test]
fn target_latched_stop_precedes_a_read_from_the_next_transaction() {
    let (mut target, mut io) = model(CONFIG);
    assert!(io.start(0x2d, false, false, false));
    assert!(io.receive(0x41));
    expect(&mut target, &mut io, Event::Start);
    expect(&mut target, &mut io, Event::TransferWrite);
    assert_eq!(target.read(&mut io, &mut [0]), 1);
    io.stop(false);
    assert!(io.start(0x2d, false, true, false));
    expect(&mut target, &mut io, Event::Stop);
    expect(&mut target, &mut io, Event::Start);
    expect(&mut target, &mut io, Event::TransferRead);
    assert_eq!(target.write(&mut io, &[0x55]), Ok(1));
    assert_eq!(io.controller_reads(), Some(0x55));
    io.stop(true);
    expect(&mut target, &mut io, Event::Stop);
}

#[test]
fn target_qualifies_unaddressed_general_call_and_ten_bit_traffic() {
    let (mut target, mut io) = model(CONFIG);
    for (addr, ten) in [(0, false), (0x2e, false), (0x2d, true)] {
        assert!(!io.start(addr, ten, false, false));
        io.stop(false);
        assert_eq!(target.step(&mut io), Ok(None));
    }
    let (mut target, mut io) = model(CONFIG.with_general_call(true));
    assert!(!io.start(0, false, true, false));
    assert!(io.start(0, false, false, false));
    expect(&mut target, &mut io, Event::GeneralCall);
    assert!(io.receive(6));
    io.stop(false);
    expect(&mut target, &mut io, Event::TransferWrite);
    assert_eq!(target.read(&mut io, &mut [0]), 1);
    expect(&mut target, &mut io, Event::Stop);

    assert_eq!(Address10::new(0x400), Err(Error::Invalid));
    let (mut target, mut io) = model(TargetConfig::new_10bit(Address10::new_const::<0x32d>()));
    assert!(!io.start(0x2d, false, true, false));
    assert!(io.start(0x32d, true, true, false));
    expect(&mut target, &mut io, Event::Start);
    expect(&mut target, &mut io, Event::TransferRead);
    assert_eq!(target.write(&mut io, &[1]), Ok(1));
    assert_eq!(io.controller_reads(), Some(1));
    io.stop(true);
    expect(&mut target, &mut io, Event::Stop);
}

#[test]
fn target_stretches_rx_and_reports_overflow_without_discarding_buffered_data() {
    let (mut target, mut io) = model(CONFIG);
    assert!(io.start(0x2d, false, false, false));
    for byte in 0..DEPTH as u8 {
        assert!(io.receive(byte));
    }
    assert!(!io.receive(42));
    assert_eq!(io.raw & RX_OVER, 0);

    // Inject an overflow independently of the configured hold-full feature.
    io.raw |= RX_OVER;
    assert_eq!(target.step(&mut io), Err(TargetError::Bus(Error::Fifo)));
    assert_eq!(io.raw & RX_OVER, 0);
    expect(&mut target, &mut io, Event::Start);
    expect(&mut target, &mut io, Event::TransferWrite);
    let mut rx = [0; DEPTH + 1];
    assert_eq!(target.read(&mut io, &mut rx[..DEPTH]), DEPTH);
    assert!(io.receive(42));
    io.stop(false);
    expect(&mut target, &mut io, Event::TransferWrite);
    assert_eq!(target.read(&mut io, &mut rx[DEPTH..]), 1);
    assert_eq!(
        &rx[..DEPTH],
        (0..DEPTH as u8).collect::<Vec<_>>().as_slice()
    );
    assert_eq!(rx[DEPTH], 42);
    expect(&mut target, &mut io, Event::Stop);
}

#[test]
fn target_unanswered_read_supplies_one_filler_and_reports_error() {
    let (mut target, mut io) = model(CONFIG);
    assert!(io.start(0x2d, false, true, false));
    expect(&mut target, &mut io, Event::Start);
    expect(&mut target, &mut io, Event::TransferRead);
    assert_eq!(io.controller_reads(), None);
    assert_eq!(target.step(&mut io), Err(TargetError::ReadUnanswered));
    assert_eq!(io.controller_reads(), Some(0xff));
    assert_eq!(target.step(&mut io), Ok(None));
    assert_eq!(io.controller_reads(), None);
    expect(&mut target, &mut io, Event::TransferRead);
    assert_eq!(target.write(&mut io, &[]), Err(TargetError::ReadUnanswered));
    assert_eq!(io.controller_reads(), Some(0xff));
    assert_eq!(io.wire, [0xff, 0xff]);
    io.stop(true);
    expect(&mut target, &mut io, Event::Stop);
}

#[test]
fn an_elapsed_deadline_steps_no_event_and_answers_no_read() {
    let (mut target, mut io) = model(CONFIG);
    assert!(io.start(0x2d, false, true, false));
    expect(&mut target, &mut io, Event::Start);
    expect(&mut target, &mut io, Event::TransferRead);
    io.instant = 10;
    let end = Deadline::after_ticks(Instant::from_ticks(10), 0).unwrap();
    assert_eq!(
        run_events(&mut target, &mut io, end, |_, _| panic!("waited")),
        Err(TargetError::Timeout)
    );
    assert_eq!(io.controller_reads(), None);
    assert!(io.wire.is_empty());
}

#[test]
fn an_event_that_beats_the_deadline_wins_over_timeout() {
    let (mut target, mut io) = model(CONFIG);
    let end = Deadline::after_ticks(Instant::from_ticks(0), 10).unwrap();
    // The event lands just before the deadline; the wait returns once it has passed.
    let result = run_events(&mut target, &mut io, end, |io, _| {
        assert!(io.start(0x2d, false, true, false));
        io.instant = 10;
        Ok(())
    });
    assert_eq!(result, Ok(Event::Start));
}

#[test]
fn a_wait_that_ends_at_the_deadline_without_an_event_times_out() {
    let (mut target, mut io) = model(CONFIG);
    let end = Deadline::after_ticks(Instant::from_ticks(0), 10).unwrap();
    let mut waits = 0;
    let result = run_events(&mut target, &mut io, end, |io, _| {
        waits += 1;
        io.instant = 10;
        Ok(())
    });
    assert_eq!((result, waits), (Err(TargetError::Timeout), 1));
}

#[test]
fn a_read_latched_before_a_wait_that_times_out_is_reported_without_filler() {
    let (mut target, mut io) = model(CONFIG);
    let end = Deadline::after_ticks(Instant::from_ticks(0), 10).unwrap();
    // The wait finds its deadline already passed and refuses before probing.
    let result = run_events(&mut target, &mut io, end, |io, _| {
        assert!(io.start(0x2d, false, true, false));
        io.instant = 10;
        Err(Error::Timeout)
    });
    assert_eq!(result, Ok(Event::Start));
    let end = Deadline::after_ticks(Instant::from_ticks(10), 10).unwrap();
    assert_eq!(
        run_events(&mut target, &mut io, end, |_, _| panic!("waited")),
        Ok(Event::TransferRead)
    );
    assert!(io.tx.is_empty() && io.wire.is_empty());
}

#[test]
fn a_wait_that_times_out_without_an_event_times_out_after_one_wait() {
    let (mut target, mut io) = model(CONFIG);
    let end = Deadline::after_ticks(Instant::from_ticks(0), 10).unwrap();
    let mut waits = 0;
    let result = run_events(&mut target, &mut io, end, |io, _| {
        waits += 1;
        io.instant = 10;
        Err(Error::Timeout)
    });
    assert_eq!((result, waits), (Err(TargetError::Timeout), 1));
}

#[test]
fn an_irq_refusal_from_the_wait_leaves_the_event_for_the_next_call() {
    let (mut target, mut io) = model(CONFIG);
    let end = Deadline::after_ticks(Instant::from_ticks(0), 10).unwrap();
    let result = run_events(&mut target, &mut io, end, |io, _| {
        assert!(io.start(0x2d, false, true, false));
        Err(Error::Wait(timer::Error::IrqUnavailable))
    });
    assert_eq!(result, Err(TargetError::Wait(timer::Error::IrqUnavailable)));
    assert_eq!(
        run_events(&mut target, &mut io, end, |_, _| panic!("waited")),
        Ok(Event::Start)
    );
    assert_eq!(
        run_events(&mut target, &mut io, end, |_, _| panic!("waited")),
        Ok(Event::TransferRead)
    );
    assert!(io.tx.is_empty() && io.wire.is_empty());
}

#[test]
fn timer_refusals_are_wait_errors_not_bus_faults() {
    assert_eq!(
        TargetError::from(timer::Error::Masked),
        TargetError::Wait(timer::Error::Masked)
    );
    assert_eq!(
        TargetError::from(Error::from(timer::Error::WrongContext)),
        TargetError::Wait(timer::Error::WrongContext)
    );
    assert_eq!(
        TargetError::from(timer::Error::Timeout),
        TargetError::Timeout
    );
    assert_eq!(
        TargetError::from(Error::Fifo),
        TargetError::Bus(Error::Fifo)
    );
}

#[test]
fn target_short_tx_write_and_normal_surplus_flush() {
    let (mut target, mut io) = model(CONFIG);
    assert!(io.start(0x2d, false, true, false));
    expect(&mut target, &mut io, Event::Start);
    expect(&mut target, &mut io, Event::TransferRead);
    assert_eq!(target.write(&mut io, &[0xab; 64]), Ok(DEPTH));
    assert_eq!(io.controller_reads(), Some(0xab));
    io.stop(true);
    expect(&mut target, &mut io, Event::Stop);

    assert!(io.start(0x2d, false, true, false));
    expect(&mut target, &mut io, Event::Start);
    expect(&mut target, &mut io, Event::TransferRead);
    assert_eq!(target.write(&mut io, &[0xcd]), Ok(1));
    assert_eq!(io.controller_reads(), Some(0xcd));
    io.stop(true);
    expect(&mut target, &mut io, Event::Stop);
}
