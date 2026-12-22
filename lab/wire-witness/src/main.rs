//! Advertise startup, but never acknowledge a doorbell or serve a request.
#![no_std]
#![no_main]

use rp1_hal::{log, timer::Timer};
use rp1_proto::{LINK_START, barrier, lab, link, status, wire};
use rp1_rt::{Proc0, Proc1, entry};

rp1_rt::bind!();

#[cfg(all(feature = "live-abi-2", feature = "live-abi-3"))]
compile_error!("select only one live ABI");

const MODE: (&str, u16) = if cfg!(feature = "live-abi-2") {
    ("live-abi-2", wire::version(2))
} else if cfg!(feature = "live-abi-3") {
    ("live-abi-3", 3)
} else {
    ("normal", status::ABI_VERSION)
};

const PREFIX: usize = wire::CLEAR_END / 4;
const WORDS: usize = PREFIX + lab::LEN / 4;

fn offset(i: usize) -> usize {
    if i < PREFIX {
        i * 4
    } else {
        lab::START + (i - PREFIX) * 4
    }
}

fn read(off: usize) -> u32 {
    // Only aligned words of the fixed prefix and LAB are sampled.
    let word = unsafe { ((LINK_START as usize + off) as *const u32).read_volatile() };
    if status::BLOCKS.iter().any(|base| off == base + status::BEAT) {
        0
    } else if off == status::PLAT_SCMI {
        word & 0xffff
    } else {
        word
    }
}

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    // Resource initialization has already advertised the boot epoch. Keep proc1
    // in reset and the generated startup handler masked so INTF stays latched.
    p.irq.IO_BANK0.disable();
    let _platform = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    let (mode, version) = MODE;
    if version != status::ABI_VERSION {
        // proc0 is the sole ABI writer. The NOTE always describes layout 1.
        unsafe {
            ((LINK_START as usize + status::ABI) as *mut u32)
                .write_volatile(status::abi_value(version));
        }
        barrier();
    }
    let baseline: [u32; WORDS] = core::array::from_fn(|i| read(offset(i)));
    log!(
        "WITNESS_START mode={mode} abi={:08x} lab={:08x?}\n",
        baseline[status::ABI / 4],
        &baseline[PREFIX..]
    )
    .unwrap();
    log!("ARMED\n").unwrap();

    let timer = Timer::new();
    let mut last = timer.now_32().ticks();
    let mut seen = [false; WORDS];
    let (mut changed, mut first, mut old, mut new) = (0u32, 0, 0, 0);
    let (mut force0, mut force1, mut requests) = (0u32, 0u32, 0u32);
    loop {
        // Count distinct latched doorbell bits on both IO_BANK0 PROCn_INTF
        // registers, including a force on a pin other than the startup pin.
        force0 |= unsafe { (0x400d_0108 as *const u32).read_volatile() };
        force1 |= unsafe { (0x400d_0114 as *const u32).read_volatile() };
        for (i, &before) in baseline.iter().enumerate() {
            let off = offset(i);
            let after = read(off);
            if off == link::SHM_REQUEST && after != 0 {
                // An unserved startup slot can hold at most one request.
                requests = 1;
            }
            if after != before && !seen[i] {
                if changed == 0 {
                    (first, old, new) = (off, before, after);
                }
                seen[i] = true;
                changed += 1;
            }
        }
        if timer.now_32().ticks().wrapping_sub(last) >= 100_000 {
            last = last.wrapping_add(100_000);
            let doorbells = force0.count_ones() + force1.count_ones();
            log!(
                "WITNESS changed={changed} first={first:#x} old={old:#x} new={new:#x} \
                 force0={force0} force1={force1} doorbells={doorbells} requests={requests}\n"
            )
            .unwrap();
        }
    }
}

#[entry(proc1)]
fn main1(_core: Proc1, _p: rp1::Proc1Resources) -> ! {
    loop {
        rp1_rt::wait_for_event();
    }
}
