use crate::{Control, Sample, make_nonce, proc0, proc1, proof, rings, rp1, stack};
use proof::{mark, now};
use rings::Reader;
use rp1_hal::{
    fugit::{ExtU32, RateExtU32},
    log,
};
use rp1_link::Error;
use rp1_link::{Block, RingRx, RingTx, flush_window};
use rp1_rt::{Proc0, Proc1, entry, shared, sync::Spsc};

#[path = "../../shm-probe.rs"]
mod shm_probe;

#[shared]
static REPORT: Spsc<u32, 8> = Spsc::new();
#[shared]
static NONCE: Spsc<u32, 2, Proc0, Proc1> = Spsc::new();

fn sample(i: u32) -> Sample {
    [i, !i, i ^ 0x5a96_c33c, 0x5250_3148]
}

#[entry(proc0)]
fn main0(mut core: Proc0, p: rp1::Proc0Resources) -> ! {
    // SAFETY: proc0, and no NVIC line is enabled yet.
    let stack = unsafe { stack::paint(0) };
    let sys =
        match rp1::platform::prepare(&mut core, p.platform).and_then(|prepared| prepared.start()) {
            Ok(sys) => sys,
            Err(e) => {
                let _ = log!("PLAT_INIT ok=0 {:?}\n", e);
                panic!("platform init failed");
            }
        };
    let clocks = sys.clocks;
    log!(
        "PLAT_INIT ok=1 {} sys_hz={} uart_hz={}\n",
        sys.report,
        clocks.sys().raw(),
        clocks.uart().raw()
    )
    .unwrap();
    let (perstn, link) = (sys.report.perstn_wait_us, sys.report.link_wait_us);
    let nonce = make_nonce([perstn, link, now()]);
    proof::set_nonce(nonce);
    proof::publish_nonce();
    // `sweep=0`: this image raises none of the lines that only lab/irq-sweep proved.
    mark!("IRQ_PROOF_BEGIN sweep=0");
    NONCE.producer(&mut core).push(nonce).unwrap();
    p.proc1.launch(&mut core).unwrap();
    let mut startup_irq = proc0::run_local(p.doorbell, p.irq, &mut || {});
    let mut pcie = sys.pcie;
    shm_probe::before_startup(&mut pcie, rp1::link::AREA, || {}, rp1::log::write);
    let enabled = rp1::link::enable_on_request(&mut pcie, &mut startup_irq, 10.secs());
    log!("p0 shm enable {:?}\n", enabled).unwrap();
    enabled.unwrap();

    let mut rx = REPORT.consumer(&mut core);
    let mut report = [0; proc1::Report::WORDS];
    let mut words = 0;
    loop {
        while let Some(word) = rx.pop() {
            report[words] = word;
            words += 1;
            if words == report.len() {
                proc0::finish(stack.free_bytes(), &proc1::Report::from_words(report));
                loop {
                    rp1_rt::wait_for_event();
                }
            }
        }
        rp1_rt::wait_for_event();
    }
}

#[entry(proc1)]
fn main1(mut core: Proc1, p: rp1::Proc1Resources) -> ! {
    // SAFETY: proc1, and no NVIC line is enabled yet.
    let stack = unsafe { stack::paint(1) };
    // proc0 pushed the nonce before it launched this core.
    proof::set_nonce(NONCE.consumer(&mut core).pop().unwrap_or(0));
    let clocks = rp1_hal::clocks::Clocks::wait_from_proc0(&core, 10.millis());
    let spi = match clocks {
        Ok(c) => p
            .spi0
            .init(
                &c,
                rp1_hal::spi::Config::new(1.MHz(), embedded_hal::spi::MODE_0),
            )
            .map_err(|e| *e.error()),
        Err(_) => Err(rp1_hal::spi::Error::Precondition),
    };
    log!("p1 spi0 init {}\n", spi.is_ok()).unwrap();
    let doorbell = p.doorbell;
    let mut irq = proc1::run(proc1::Parts {
        alarm1: p.TIMER_ALARM1,
        alarm2: p.TIMER_ALARM2,
        spi: spi.ok(),
        doorbell,
        irq: p.irq,
    });

    let mut report = REPORT.producer(&mut core);
    let rp1::link::Proc1Link {
        mut up,
        mut down,
        mut latest,
        mut control,
        mut bulk,
        down1,
        mut ping,
        ..
    } = p.link.open(&mut irq).unwrap();
    let mut down1 = Reader::new(down1);
    let mut acked = 0;
    // Check the endpoints once after attach in case the first bell raced startup.
    doorbell.raise();
    let mut last = 0;
    let mut seen = 0;
    // The command loop of lab/shm-firmware for shm-linux's default suite (commands 1..8, 10..13),
    // plus the `down1` commands of [`rings`].
    loop {
        let sequence = wait_command(&control, seen, acked);
        let entries = proc1::doorbell_entries();
        if entries != acked {
            let more_ping = proc1::serve_ping(&mut ping);
            let more_down = down1.drain(entries.wrapping_sub(acked));
            acked = entries;
            if more_ping || more_down {
                doorbell.raise();
            }
        }
        report_when_due(&mut report, &stack);
        if sequence == seen {
            continue;
        }
        let Ok(mut request) = control.read() else {
            continue;
        };
        seen = sequence;
        if request[0] == last || request[0] == 0 {
            continue;
        }
        last = request[0];
        let (command, count, seed) = (request[1], request[2], request[3]);
        let start = now();
        let mut errors = 0u32;
        match command {
            1 | 6 => {
                let tx = if command == 1 { &mut up } else { &mut latest };
                for i in 0..count {
                    loop {
                        match tx.send(&sample(i)) {
                            Ok(()) => break,
                            Err(Error::Full) => {}
                            Err(_) => {
                                errors += 1;
                                break;
                            }
                        }
                        if now().wrapping_sub(start) > 180_000_000 {
                            errors += 1;
                            break;
                        }
                    }
                }
            }
            2 => {
                let mut i = 0;
                while i < count {
                    match down.recv() {
                        Ok(Some(s)) => {
                            if s != sample(i) {
                                errors += 1;
                            }
                            i += 1;
                        }
                        Ok(None) => {}
                        Err(_) => {
                            errors += 1;
                            break;
                        }
                    }
                    if now().wrapping_sub(start) > 180_000_000 {
                        errors += 1;
                        break;
                    }
                }
            }
            3 => {
                // Handshake transfers the sole-writer role to RP1 until the response is published.
                let mut writer = unsafe { bulk.begin_write() };
                writer.fill(0, 262144, |i| i as u32 ^ seed).unwrap();
                writer.commit();
                flush_window();
            }
            4 => {
                let checked = bulk.read_with(|reader| {
                    let mut errors = 0;
                    for i in 0..262144 {
                        if reader.read_word(i).unwrap() != (i as u32 ^ seed) {
                            errors += 1;
                        }
                    }
                    errors
                });
                errors = checked.unwrap_or(1);
            }
            5 => {
                let pointer = unsafe { bulk.raw().as_ptr() };
                let mut sum = 0u32;
                let t = now();
                sum = sum.wrapping_add(unsafe { repeat_read(pointer, 4096) });
                request[8] = now().wrapping_sub(t);
                let t = now();
                sum = sum.wrapping_add(unsafe { scan_read(pointer, 262144) });
                request[9] = now().wrapping_sub(t);
                core::hint::black_box(sum);
                let mut writer = unsafe { bulk.begin_write() };
                let pointer = unsafe { writer.as_ptr() };
                let t = now();
                unsafe { scan_write(pointer, 262144, seed) };
                writer.commit();
                flush_window();
                request[10] = now().wrapping_sub(t);
                let local = [seed; 4];
                let t = now();
                core::hint::black_box(unsafe { repeat_read(local.as_ptr(), 4096) });
                request[11] = now().wrapping_sub(t);
            }
            7 => {
                // Isolated pop cost: Linux filled `down` beforehand and stays off the link page.
                let mut n = 0;
                while n < count {
                    match down.recv() {
                        Ok(Some(s)) if s == sample(n) => n += 1,
                        _ => break,
                    }
                }
                errors = count - n;
            }
            8 => {
                // Isolated push cost: the ring is empty and Linux stays off the link page.
                for i in 0..count {
                    if up.send(&sample(i)).is_err() {
                        errors += 1;
                    }
                }
            }
            10 | 12 => errors = up_batch(&mut up, count, start),
            11 | 13 => errors = down_batch(&mut down, count, start),
            _ => errors = rings::down_command(&mut down1, &mut request).unwrap_or(1),
        }
        flush_window();
        request[4] = 2;
        request[5] = errors;
        request[6] = now().wrapping_sub(start);
        request[7] = if command == 1 { up.dropped() } else { 0 };
        unsafe { control.write(&request) };
        flush_window();
        // The stack figure in the final lines is taken before these commands; this one tells
        // whether the declared stack also holds them.
        log!(
            "p1 shm cmd={} count={} errors={} us={} stack_free={}\n",
            command,
            count,
            errors,
            request[6],
            stack.free_bytes()
        )
        .unwrap();
    }
}

/// Send proc1's report after the first 1000 ping requests.
fn report_when_due(
    report: &mut rp1_rt::sync::Producer<'_, u32, 8, Proc1, Proc0>,
    stack: &stack::Watermark,
) {
    if proc1::report_due() {
        proc1::report(report, stack.free_bytes());
    }
}

/// Poll the control block until it changes or the ISR acknowledges a force.
#[rp1_rt::isram]
fn wait_command(control: &Block<Control>, seen: u32, acked: u32) -> u32 {
    loop {
        let sequence = control.sequence();
        if sequence != seen || proc1::doorbell_entries() != acked {
            return sequence;
        }
    }
}

const BATCH: usize = 32;
/// Batched RP1→Linux stream: one `head` store per `send_slice`; the loop itself runs from ISRAM.
#[rp1_rt::isram]
fn up_batch(tx: &mut RingTx<Sample>, count: u32, start: u32) -> u32 {
    let mut buf = [[0u32; 4]; BATCH];
    let mut i = 0;
    while i < count {
        let k = (count - i).min(BATCH as u32) as usize;
        for (j, b) in buf[..k].iter_mut().enumerate() {
            *b = sample(i + j as u32);
        }
        let mut done = 0;
        while done < k {
            let Ok(n) = tx.send_slice(&buf[done..k]) else {
                return 1;
            };
            done += n;
            if now().wrapping_sub(start) > 180_000_000 {
                return 1;
            }
        }
        i += k as u32;
    }
    0
}
/// Batched Linux→RP1 stream: one `tail` store per `recv_into`, every message checked.
#[rp1_rt::isram]
fn down_batch(rx: &mut RingRx<Sample>, count: u32, start: u32) -> u32 {
    let mut buf = [[0u32; 4]; BATCH];
    let mut i = 0;
    let mut errors = 0;
    while i < count {
        let want = (count - i).min(BATCH as u32) as usize;
        match rx.recv_into(&mut buf[..want]) {
            Ok(n) => {
                for b in &buf[..n] {
                    let s = sample(i);
                    // Word compares: an array `!=` would call memcmp in shared SRAM.
                    if (b[0] ^ s[0]) | (b[1] ^ s[1]) | (b[2] ^ s[2]) | (b[3] ^ s[3]) != 0 {
                        errors += 1;
                    }
                    i += 1;
                }
            }
            Err(_) => return errors + 1,
        }
        if now().wrapping_sub(start) > 180_000_000 {
            return errors + 1;
        }
    }
    errors
}
// ISRAM removes shared-SRAM instruction fetches from the DDR measurement.
#[rp1_rt::isram]
unsafe fn repeat_read(pointer: *const u32, count: usize) -> u32 {
    let mut sum = 0u32;
    for _ in 0..count {
        sum = sum.wrapping_add(unsafe { pointer.read_volatile() });
    }
    sum
}
#[rp1_rt::isram]
unsafe fn scan_read(pointer: *const u32, count: usize) -> u32 {
    let mut sum = 0u32;
    for i in 0..count {
        sum = sum.wrapping_add(unsafe { pointer.add(i).read_volatile() });
    }
    sum
}
#[rp1_rt::isram]
unsafe fn scan_write(pointer: *mut u32, count: usize, seed: u32) {
    for i in 0..count {
        unsafe { pointer.add(i).write_volatile(i as u32 ^ seed) };
    }
}
