//! Service target boundaries after the next transaction becomes visible.

use super::*;
use rp1_hal::pac::dw_i2c::intr::{GEN_CALL, RESTART_DET, STOP_DET, TX_ABRT};

const TAR: usize = 0x04;
const DATA: usize = 0x10;
const RAW: usize = 0x34;
const CLEAR: usize = 0x40;
const CLR_STOP: usize = 0x60;
const ENABLE: usize = 0x6c;
const STATUS: usize = 0x70;
const RXFLR: usize = 0x78;
const ABORT_SOURCE: usize = 0x80;
const ENABLE_STATUS: usize = 0x9c;
const READ: u32 = 1 << 8;
const STOP: u32 = 1 << 9;
const RESTART: u32 = 1 << 10;
const MASTER_ACTIVE: u32 = 1 << 5;
const TARGET_ACTIVE: u32 = 1 << 6;
const TX_EMPTY: u32 = 1 << 2;
const TRIALS: u32 = 100;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pair {
    WriteWrite,
    WriteRead,
    ReadWrite,
    ReadRead,
    Completed,
    MissingStop,
    GeneralCall,
}

impl Pair {
    fn name(self) -> &'static str {
        [
            "WriteWrite",
            "WriteRead",
            "ReadWrite",
            "ReadRead",
            "Completed",
            "MissingStop",
            "GeneralCall",
        ][self as usize]
    }

    fn rows(general_call: bool) -> impl Iterator<Item = (Self, bool, u32)> {
        use Pair::*;
        const ROWS: [(Pair, bool, u32); 10] = [
            (WriteWrite, false, TRIALS),
            (WriteWrite, true, 1),
            (WriteRead, false, TRIALS),
            (WriteRead, true, 1),
            (ReadWrite, false, TRIALS),
            (ReadWrite, true, 1),
            (ReadRead, false, TRIALS),
            (Completed, false, TRIALS),
            (MissingStop, false, TRIALS),
            (GeneralCall, false, TRIALS),
        ];
        ROWS.iter()
            .copied()
            .filter(move |&(pair, ..)| general_call || pair != GeneralCall)
    }

    fn first_read(self) -> bool {
        matches!(self, Self::ReadWrite | Self::ReadRead)
    }

    fn second_read(self) -> bool {
        matches!(self, Self::WriteRead | Self::ReadRead)
    }

    fn hold_second_write(self) -> bool {
        !self.second_read() && self != Self::Completed
    }
}

enum ControllerWait {
    Received,
    Stopped,
    Disabled,
}

#[inline(never)]
fn controller_wait(dw: Dw, peer: u8, start: u32, wait: ControllerWait) {
    loop {
        sample(peer);
        let raw = dw.read(RAW);
        assert!(raw & TX_ABRT == 0, "ABRT={:#x}", dw.read(ABORT_SOURCE));
        let ready = match wait {
            ControllerWait::Received => dw.read(RXFLR) != 0,
            ControllerWait::Stopped => {
                raw & STOP_DET != 0 && dw.read(STATUS) & (TX_EMPTY | MASTER_ACTIVE) == TX_EMPTY
            }
            ControllerWait::Disabled => dw.read(ENABLE_STATUS) & 1 == 0,
        };
        if ready {
            return;
        }
        assert!(now().wrapping_sub(start) < TRANSFER_US);
    }
}

#[inline(never)]
pub(super) fn controller(instance: u8, sync: &mut Sync, general_call: bool) {
    let peer = 5 - instance;
    let dw = Dw::new(instance);
    sync.meet();
    for (pair, restart, count) in Pair::rows(general_call) {
        for trial in 0..count {
            sync.wait_ready(peer);
            let start = now();
            dw.read(CLEAR);
            dw.write(TAR, if pair == Pair::GeneralCall { 0 } else { 0x2d });
            dw.write(ENABLE, 1);
            let first = if pair.first_read() { READ } else { trial };
            let second = if pair.second_read() {
                READ | STOP
            } else {
                (trial ^ 0x5a) | if pair == Pair::Completed { STOP } else { 0 }
            };
            dw.write(DATA, first | if restart { 0 } else { STOP });
            if pair == Pair::GeneralCall {
                // Retarget only after the general call has stopped on the wire.
                controller_wait(dw, peer, start, ControllerWait::Stopped);
                dw.write(ENABLE, 0);
                controller_wait(dw, peer, start, ControllerWait::Disabled);
                dw.read(CLEAR);
                dw.write(TAR, 0x2d);
                dw.write(ENABLE, 1);
            }
            dw.write(DATA, second | if restart { RESTART } else { 0 });
            assert!(dw.read(RAW) & STOP_DET == 0);

            let mut expected = trial ^ 0xa5;
            for read in [pair.first_read(), pair.second_read()] {
                if read {
                    controller_wait(dw, peer, start, ControllerWait::Received);
                    assert!(dw.read(DATA) & 0xff == expected);
                    expected ^= 0xff;
                }
            }
            if pair.hold_second_write() {
                // Hold the second write open until the target sees its first byte.
                sync.meet();
                dw.read(CLR_STOP);
                dw.write(DATA, STOP | (trial ^ 0xff));
            }
            controller_wait(dw, peer, start, ControllerWait::Stopped);
            dw.write(ENABLE, 0);
            controller_wait(dw, peer, start, ControllerWait::Disabled);
            assert!(now().wrapping_sub(start) < TRANSFER_US);
            if pair == Pair::Completed {
                sync.meet();
            }
            sync.meet();
        }
    }
}

fn expect(bus: &mut dyn TargetBus, end: Deadline, expected: Event, sequence: &mut u32) {
    let event = bus.poll(end);
    if event != Ok(expected) {
        log!(
            "TARGET_BOUNDARY_FAILURE seq={} expected={:?} actual={:?}\n",
            *sequence,
            expected,
            event
        )
        .unwrap();
        panic!("target boundary");
    }
    *sequence = *sequence * 10
        + match event.unwrap() {
            Event::Start => 1,
            Event::TransferWrite => 2,
            Event::TransferRead => 3,
            Event::Restart => 4,
            Event::Stop => 5,
            Event::GeneralCall => 6,
            _ => panic!("target boundary"),
        };
}

fn reply(bus: &mut dyn TargetBus, first: u8) -> u32 {
    let last_clear = RD_LOW.load(Relaxed).max(RD_TIMER_LOW.load(Relaxed));
    assert!(bus.write(&[first ^ 0xa5]) == Ok(1));
    now().wrapping_sub(last_clear).saturating_add(1)
}

#[inline(never)]
fn receive(bus: &mut dyn TargetBus, expected: u8) {
    let mut bytes = [0; 2];
    assert!(bus.read(&mut bytes) == Ok(1) && bytes[0] == expected);
}

fn observe_boundary(dw: Dw, pair: Pair, restart: bool, end: Deadline) -> u32 {
    loop {
        let fifo = dw.read(RXFLR);
        let raw = dw.read(RAW);
        let pending = if pair.second_read() {
            fifo == u32::from(!pair.first_read()) && raw & RD_REQ != 0
        } else {
            fifo == if pair.first_read() { 1 } else { 2 }
        };
        if pending || Timer::new().now() >= end.instant() {
            let boundary = if restart { RESTART_DET } else { STOP_DET };
            let active = dw.read(STATUS) & TARGET_ACTIVE != 0;
            if !pending
                || raw & (STOP_DET | RESTART_DET) != boundary
                || active == (pair == Pair::Completed)
                || (pair == Pair::GeneralCall && raw & GEN_CALL == 0)
            {
                log!(
                    "TARGET_BOUNDARY_FAILURE pair={} restart={} raw={} active={} fifo={}\n",
                    pair.name(),
                    u8::from(restart),
                    raw,
                    u8::from(active),
                    fifo,
                )
                .unwrap();
                panic!("target raw boundary");
            }
            if pair == Pair::MissingStop {
                // Drop the first STOP to reproduce the latch state after the clear race.
                dw.read(CLR_STOP);
                let raw = dw.read(RAW);
                assert!(raw & (STOP_DET | RESTART_DET) == 0);
                return raw;
            }
            return raw;
        }
    }
}

#[inline(never)]
pub(super) fn target(
    bus: &mut dyn TargetBus,
    instance: u8,
    sync: &mut Sync,
    phase: u32,
    general_call: bool,
) {
    let dw = Dw::new(instance);
    // Proc1 reaches the fixture before Linux triggers the phase on proc0.
    sync.meet();
    for (pair, restart, count) in Pair::rows(general_call) {
        let mut samples = 0;
        let mut sampled_raw = 0;
        let mut service_max = 0;
        let mut stops = 0;
        let mut sequence = 0;
        for trial in 0..count {
            sync.ready();
            let end = Deadline::after(TRANSFER_US.micros()).unwrap();
            let first = trial as u8;
            sequence = 0;
            let mut event =
                |bus: &mut dyn TargetBus, expected| expect(bus, end, expected, &mut sequence);
            if pair.first_read() {
                event(bus, Event::Start);
                event(bus, Event::TransferRead);
                service_max = service_max.max(reply(bus, first));
            }

            // Leave both writes (or the write and RD_REQ) pending before servicing Idle.
            if pair == Pair::Completed {
                sync.meet();
            }
            sampled_raw |= observe_boundary(dw, pair, restart, end);
            samples += 1;
            if !pair.first_read() {
                event(
                    bus,
                    if pair == Pair::GeneralCall {
                        Event::GeneralCall
                    } else {
                        Event::Start
                    },
                );
                event(bus, Event::TransferWrite);
                receive(bus, first);
            }
            if restart {
                event(bus, Event::Restart);
            } else {
                event(bus, Event::Stop);
                stops += 1;
                event(bus, Event::Start);
            }
            if pair.second_read() {
                event(bus, Event::TransferRead);
                let payload = if pair.first_read() {
                    first ^ 0xff
                } else {
                    first
                };
                service_max = service_max.max(reply(bus, payload));
            } else {
                event(bus, Event::TransferWrite);
                receive(bus, first ^ 0x5a);
                if pair.hold_second_write() {
                    sync.meet();
                    event(bus, Event::TransferWrite);
                    receive(bus, first ^ 0xff);
                }
            }
            event(bus, Event::Stop);
            stops += 1;
            assert!(bus.try_event() == Ok(Try::WouldBlock));
            sync.meet();
        }
        log!(
            "TARGET_BOUNDARY phase={} ctrl={} gc={} pair={} restart={} n={} raw_n={} raw={} stops={} sequence={} service_us={}\n",
            phase, 5 - instance, u8::from(general_call), pair.name(), u8::from(restart), count, samples,
                sampled_raw, stops, sequence, service_max
            ).unwrap();
    }
}
