//! The RP1 side of `lab/takeover-q`: a normal startup, then proc1 runs [`observer::Observer`].
//! No endpoint is opened. Proc1 only reads the block `q`, and only on command.
#![no_std]
#![no_main]

mod observer;

use observer::{Bus, Observer, Parked, WORDS};
use rp1_hal::{fugit::ExtU32, log, timer::Timer};
use rp1_link::generated::{ShmKind, Writer, ddr};
use rp1_proto::{LINK_START, lab, link, status};
use rp1_rt::{Proc0, Proc1, entry, isram};

rp1_rt::bind!();

type Scratch = [u32; 62];
type Value = [u32; WORDS];

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    let mut sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    log!("PLAT_INIT ok=1 {}\n", sys.report).unwrap();
    p.proc1.launch(&mut core).unwrap();
    rp1::link::enable_on_request(&mut sys.pcie, &mut p.irq.IO_BANK0, 10.secs()).unwrap();
    log!("TQ1 ready\n").unwrap();
    loop {
        rp1_rt::wait_for_event();
    }
}

#[entry(proc1)]
fn main1(_core: Proc1, _p: rp1::Proc1Resources) -> ! {
    while word(link::SHM_STATUS) != link::SHM_READY {
        core::hint::spin_loop();
    }
    rp1_proto::barrier();
    observe()
}

#[isram]
fn observe() -> ! {
    let mut observer = Observer::new(Rp1);
    loop {
        if let Err(why) = observer.step() {
            park(why);
        }
    }
}

#[inline(never)]
fn park(why: Parked) -> ! {
    let why = match why {
        Parked::PcieDown => "pcie",
        Parked::Number => "number",
        Parked::State => "state",
    };
    let _ = log!("TQ1 park why={why}\n");
    loop {
        rp1_rt::wait_for_event();
    }
}

/// `q`: `seq`, `flags`, then the value. The declaration order in `Cargo.toml` fixes the index.
const Q: *const u32 = {
    let region = rp1::link::REGIONS[1];
    assert!(matches!(
        region.kind,
        ShmKind::Block {
            writer: Writer::Linux
        }
    ));
    assert!(region.elem_size as usize == size_of::<Value>());
    ddr(region).cast_const().cast()
};

const fn address(offset: usize) -> *mut u32 {
    (LINK_START as usize + offset) as *mut u32
}

#[inline(always)]
fn word(offset: usize) -> u32 {
    unsafe { address(offset).read_volatile() }
}

struct Rp1;

impl Bus for Rp1 {
    #[inline(always)]
    fn pcie_up(&self) -> bool {
        word(status::PLAT_PCIE) == status::PLAT_PCIE_UP
    }
    #[inline(always)]
    fn now_us(&self) -> u32 {
        Timer::new().now_32().ticks()
    }
    #[inline(always)]
    fn lab(&self, word: usize) -> u32 {
        self::word(lab::START + 4 * word)
    }
    #[inline(always)]
    fn set_lab(&mut self, word: usize, value: u32) {
        unsafe { address(lab::START + 4 * word).write_volatile(value) }
    }
    #[inline(always)]
    fn block(&self, item: usize) -> u32 {
        // Item 1 is the first payload word, after `flags`.
        let at = if item == 0 { 0 } else { item + 1 };
        unsafe { Q.add(at).read_volatile() }
    }
    #[inline(always)]
    fn barrier(&self) {
        rp1_proto::barrier();
    }
}
