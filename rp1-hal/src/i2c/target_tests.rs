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
    first: bool,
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
        if self.matched && restart {
            self.raw |= RESTART_DET;
        }
        let general_call =
            address == 0 && !read && !ten_bit && self.regs[index(ACK_GENERAL_CALL)] != 0;
        self.matched = general_call
            || (address == self.regs[index(SAR)] as u16
                && ten_bit == (self.regs[index(CON)] & TEN_BIT_TARGET != 0));
        self.first = true;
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
            if self.regs[index(CON)] & RX_HOLD_FULL == 0 {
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
        self.raw |= STOP_DET | if read { RX_DONE } else { 0 };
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
            CLR_STOP_DET => self.clear(STOP_DET),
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
            self.regs[index(offset)] = value;
        }
    }

    fn now(&mut self) -> u32 {
        unreachable!()
    }
    fn instant(&mut self) -> Instant {
        unreachable!()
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
    configure_target(&mut io, config, 200_000_000).unwrap();
    (Target::new(), io)
}

const ADDRESS: Address7 = Address7::new_const::<0x2d>();
const CONFIG: TargetConfig = TargetConfig::new(ADDRESS);

fn expect(target: &mut Target, io: &mut Model, event: Event) {
    assert_eq!(target.step(io), Ok(Some(event)));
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
    expect(&mut target, &mut io, Event::Start);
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
    assert_eq!(target.step(&mut io), Err(TargetError::TxUnderflow));
    assert_eq!(io.controller_reads(), Some(0xff));
    assert_eq!(target.step(&mut io), Ok(None));
    assert_eq!(io.controller_reads(), None);
    expect(&mut target, &mut io, Event::TransferRead);
    assert_eq!(target.write(&mut io, &[]), Err(TargetError::TxUnderflow));
    assert_eq!(io.controller_reads(), Some(0xff));
    assert_eq!(io.wire, [0xff, 0xff]);
    io.stop(true);
    expect(&mut target, &mut io, Event::Stop);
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
