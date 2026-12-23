//! Decision B: the entries of generated code are `unsafe fn` with a contract; safe code cannot
//! call them with any table, core or state.
include!("../safety_generated.inc");
use rp1_hal::safety::{self, Pins, SafePin, Table};

static ROWS: [SafePin; 0] = [];

fn from_safe_code(p: rp1::Proc1Resources) {
    let pin = SafePin { gpio: 6, funcsel: 5, safe_high: false, pad: 0x56 };
    let _ = Table::__new(Pins { enable: pin, outputs: &ROWS }, 5_000, 20_000, 60_000, 1, false);
    safety::__end(&rp1::safety::TABLE, 1, 0);
    safety::__monitor_tick::<0>(&rp1::safety::TABLE);
    safety::__backstop_tick(&rp1::safety::TABLE);
    safety::__start_monitor(&rp1::safety::TABLE);
    safety::__start_backstop(&rp1::safety::TABLE, 1);
    let _ = safety::Token::__new(&rp1::safety::TABLE);
    let _ = safety::Reporter::__new(&rp1::safety::TABLE, 0);
    let _ = safety::ThreadBeat::__new();
    let _ = p.safety;
    let _ = rp1_rt::status::__state_word(0);
    let _ = rp1_rt::status::__link_word(0x100);
}

fn main() {}
