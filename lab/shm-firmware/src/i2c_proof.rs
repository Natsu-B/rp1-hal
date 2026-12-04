//! Lab-only request/reply at link+0x28/0x2c (the unused part of the first 64 bytes).
use crate::rp1;
use embedded_hal::i2c::{I2c as _, Operation};
use rp1_hal::{
    fugit::ExtU32,
    i2c::{Blocking, Error, Speed},
    timer::{Timer, WaitTimer},
};
const PEER: u8 = 0x2d;
// Both the pre-Ready probe and the active link service this mailbox.
#[inline(never)]
pub fn run(bus: Option<&mut rp1::I2c1>, request: u32, waiter: &mut WaitTimer) {
    let result = match bus {
        None => Err(Error::Precondition),
        Some(bus) if request == 1 => prove(&mut bus.blocking(waiter)).map_err(|f| {
            log!("I2C_FAIL {:?}\n", f).unwrap();
            Error::Precondition
        }),
        Some(bus) => measure(&mut bus.blocking(waiter), request),
    };
    log!("I2C_RESULT request={} {:?}\n", request, result).unwrap();
    super::proof_reply(request, result.is_ok());
}
/// A failed step: its name and the driver error, or the first mismatching reply byte.
pub enum Failure {
    Bus(&'static str, Error),
    Data(&'static str, usize, u8),
    NoNack(Result<(), Error>),
    Delay,
}
/// The step names print with `Display`: `<&str as Debug>` escaping pulls in the Unicode tables
/// (about 3 KiB of the 48 KiB shared SRAM image).
impl core::fmt::Debug for Failure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Bus(step, e) => write!(f, "Bus({step}, {e:?})"),
            Self::Data(step, i, b) => write!(f, "Data({step}, {i}, {b})"),
            Self::NoNack(r) => write!(f, "NoNack({r:?})"),
            Self::Delay => f.write_str("Delay"),
        }
    }
}
fn check(step: &'static str, bytes: &[u8]) -> Result<(), Failure> {
    let expected = |i: usize| 0x31u8.wrapping_add((i * 29) as u8);
    match bytes.iter().enumerate().find(|(i, b)| **b != expected(*i)) {
        None => Ok(()),
        Some((i, b)) => Err(Failure::Data(step, i, *b)),
    }
}
fn prove(bus: &mut Blocking<'_, 1, rp1::I2c1Pins, 0>) -> Result<(), Failure> {
    let timer = Timer::new();
    let mut frame = core::array::from_fn::<_, 16, _>(|i| i as u8);
    frame[..4].copy_from_slice(&0x5244_3144u32.to_le_bytes());
    // Resync the peer: a STOP-terminated read makes it reload its reply (data unchecked).
    let _ = bus.read(PEER, &mut [0; 64]);
    bus.delay(2.millis()).map_err(|_| Failure::Delay)?;
    for (speed, hz) in [(Speed::Standard, 100_000), (Speed::Fast, 400_000)] {
        let at = |step| move |e| Failure::Bus(step, e);
        bus.set_speed(speed).map_err(at("set_speed"))?;
        let start = timer.now().ticks();
        bus.write(PEER, &frame).map_err(at("write"))?;
        let write_us = timer.now().ticks().wrapping_sub(start) as u32;
        bus.delay(2.millis()).map_err(|_| Failure::Delay)?;
        let mut bytes = [0; 64];
        let start = timer.now().ticks();
        bus.read(PEER, &mut bytes).map_err(at("read"))?;
        let read_us = timer.now().ticks().wrapping_sub(start) as u32;
        check("read", &bytes)?;
        bus.delay(2.millis()).map_err(|_| Failure::Delay)?;
        bytes.fill(0);
        let start = timer.now().ticks();
        bus.write_read(PEER, &frame, &mut bytes)
            .map_err(at("write_read"))?;
        let combined_us = timer.now().ticks().wrapping_sub(start) as u32;
        check("write_read", &bytes)?;
        bus.delay(2.millis()).map_err(|_| Failure::Delay)?;
        bytes.fill(0);
        let (a, b) = bytes.split_at_mut(32);
        bus.transaction(
            PEER,
            &mut [
                Operation::Write(&frame[..8]),
                Operation::Write(&frame[8..]),
                Operation::Read(a),
                Operation::Read(b),
            ],
        )
        .map_err(at("w8_w8_r32_r32"))?;
        check("w8_w8_r32_r32", &bytes)?;
        bus.delay(2.millis()).map_err(|_| Failure::Delay)?;
        // Read-only probe; never write any other address.
        let nack = bus.read(0x2e, &mut [0]);
        if nack != Err(Error::AddressNack) {
            return Err(Failure::NoNack(nack));
        }
        bytes.fill(0);
        bus.read(PEER, &mut bytes).map_err(at("read_after_nack"))?;
        check("read_after_nack", &bytes)?;
        bus.delay(2.millis()).map_err(|_| Failure::Delay)?;
        log!("I2C_PASS hz={} write16_us={} read64_us={} write_read16_64_us={} nack={:?} recovery=ok\n",
            hz, write_us, read_us, combined_us, nack).unwrap();
    }
    // Last: the peer refills its reply only after a read that ends in STOP (HW),
    // so a read ended by repeated START leaves stale TX data for the next read.
    let mut bytes = [0; 64];
    bus.transaction(
        PEER,
        &mut [Operation::Read(&mut bytes), Operation::Write(&frame)],
    )
    .map_err(|e| Failure::Bus("r64_w16", e))?;
    check("r64_w16", &bytes)?;
    log!("I2C_PASS r64_w16 hz=400000\n").unwrap();
    log!("I2C_LIMIT hz=1000000 payload=unverified esp32_documented_max=400000 use_RMT_probe\n")
        .unwrap();
    Ok(())
}
fn measure(bus: &mut Blocking<'_, 1, rp1::I2c1Pins, 0>, request: u32) -> Result<(), Error> {
    let speed = match request {
        101 => Speed::Standard,
        102 => Speed::Fast,
        103 => Speed::FastPlus,
        _ => return Err(Error::Invalid),
    };
    bus.set_speed(speed)?;
    if bus.read(0x2e, &mut [0]) == Err(Error::AddressNack) {
        Ok(())
    } else {
        Err(Error::Precondition)
    }
}
