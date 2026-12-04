//! Raw I2C1 wrapper vector, without the generated wait-timer handler.
use crate::{make_nonce, proof, rp1};
use proof::{Entries, Wrapped, mark};
use rp1_rt::{Proc0, Proc1, entry, interrupt, interrupt::Slot, pac::dw_i2c::intr::TX_EMPTY};

static I2C: Slot<Option<rp1::I2c1>, 0> = Slot::empty();
static WRAP: Entries = Entries::new();
const I2C1_BASE: usize = 0x4007_4000;
const I2C1_ENABLE: usize = I2C1_BASE + 0x6c;

#[interrupt(proc0)]
fn I2C1() {
    I2C.with(|i2c| {
        i2c.disable_interrupt(TX_EMPTY);
        i2c.interrupt_status();
    });
    WRAP.enter(0);
}

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    let sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    let nonce = make_nonce([
        sys.report.perstn_wait_us,
        sys.report.link_wait_us,
        proof::now(),
    ]);
    proof::set_nonce(nonce);
    proof::publish_nonce();
    mark!("IRQ_LOCAL_I2C_BEGIN");
    p.proc1.launch(&mut core).unwrap();
    if let Ok(i2c) = p.i2c1.init(&sys.clocks, rp1_hal::i2c::Speed::Standard) {
        I2C.put(i2c).ok().unwrap();
        // An enabled controller reports TX_EMPTY. No command is written to the bus.
        proof::wr(I2C1_ENABLE, 1);
        proof::wrap_test(
            &Wrapped {
                name: "i2c1",
                status: I2C1_BASE + 0x2c,
                mask: I2C1_BASE + 0x30,
                source: TX_EMPTY,
                wrap: I2C1_BASE + 0x108,
                entries: &WRAP,
                fail: "p0_wrap_i2c1",
            },
            &mut p.irq.I2C1,
            &mut || {
                I2C.with(|i2c| i2c.enable_interrupt(TX_EMPTY));
            },
            &mut || {},
        );
        proof::wr(I2C1_ENABLE, 0);
    } else {
        proof::expect(false, "p0_i2c1_init");
    }
    proof::expect(proof::wrong_core() == 0, "p0_i2c1_core");
    if proof::fails() == 0 {
        mark!("IRQ_LOCAL_I2C_PASS");
    }
    loop {
        rp1_rt::wait_for_event();
    }
}

#[entry(proc1)]
fn main1(_core: Proc1, _p: rp1::Proc1Resources) -> ! {
    loop {
        rp1_rt::wait_for_event();
    }
}
