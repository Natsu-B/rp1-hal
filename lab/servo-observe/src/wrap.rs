//! PWM0 duty updates seen through the loopbacks (README.md, "wrap").
//!
//! P1: channel 0 (GPIO12 → GPIO22) at 20 kHz. `pio_motion::pwm_capture` at clk_sys (200 MHz, a
//! 3-cycle quantum) pushes one word per period: high and period lengths. Two steady captures
//! give the reference lengths of the two duties, then 1,000 updates alternate the duties, each
//! written a swept time after a period's word was read, with 2 captured periods before the
//! write and 6 after. Both directions visit every offset bin. The image prints the raw words
//! and the write's TIMER bracket; `verify.py` decodes and judges them.
//!
//! P2: both channels (GPIO12 → GPIO22, GPIO13 → GPIO23). One SM samples both pads at 20 MHz
//! (`in pins, 2`, autopush) into a 4,000 B DMA lease: 16,000 samples, 800 µs. 8 steady windows,
//! then 16 windows with both duties swapped in the middle (channel 0's write, then channel
//! 1's, each bracketed by TIMER). The CPU polls the transfer and the SM's RX stall flag, so a
//! stall during the window is told from the one after the transfer ends. The image prints each
//! channel's edges (sample indices); `verify.py` derives periods, highs and the phase.
//!
//! Every record is printed whether its capture completed or not (`result=`, and `issued=` once
//! the write was made). Every outcome, including a partial enable, ends with both duties 0 for
//! four periods, both channels stopped and both pins GPIO inputs; the image then prints the
//! pins' CTRL and PAD words, the RIO output enables and 1 ms of both pads' levels. Logging
//! failures are ignored while a PWM output is enabled, so that the end always runs.
use crate::{now, rp1, since};
use pio_motion::pwm_capture;
use rp1_hal::{
    Try,
    clocks::Clocks,
    gpio::PadConfig,
    log,
    pio::{
        Buffers, PIOBuilder, PIOExt, Pins, Running, Rx, ShiftDirection, StateMachine, Stopped, Tx,
        pio_asm,
    },
    pwm::{Config, DutyTicks, Output},
    timer::Duration,
};

type Checked<T> = Result<T, &'static str>;

/// `log!` whose failure is ignored: used while a PWM output is enabled.
macro_rules! say {
    ($($arg:tt)*) => {
        let _ = log!($($arg)*);
    };
}

/// 20 kHz on the 50 MHz PWM clock.
const PERIOD_TICKS: u32 = 2_500;
/// 25 % and 75 %.
const LOW: u32 = 625;
const HIGH: u32 = 1_875;
const STEADY_WORDS: usize = 64;
const UPDATES: u32 = 1_000;
const BEFORE: usize = 2;
const AFTER: usize = 6;
/// Write offsets, µs after the second word before the write was read: 50 bins of the period.
const BINS: u32 = 50;
const STEADY_WINDOWS: u32 = 8;
const UPDATE_WINDOWS: u32 = 16;
const WINDOW_WORDS: usize = 1_000;
/// Edges kept per channel and direction in one window (16 periods fit; a few spare).
const EDGES: usize = 24;
const PAD: PadConfig = PadConfig::INPUT_DEFAULT;
/// PIO FDEBUG: RXSTALL of SM `n` is bit `n`.
const PIO_FDEBUG: usize = 0xf000_0008;
const RIO_SYNC_IN: usize = 0x400e_000c;
const RIO_OE: usize = 0x400e_0004;

fn reg(address: usize) -> u32 {
    // SAFETY: a read of a status or configuration register.
    unsafe { (address as *const u32).read_volatile() }
}
fn ctrl(gpio: usize) -> u32 {
    reg(0x400d_0004 + 8 * gpio)
}
fn pad(gpio: usize) -> u32 {
    reg(0x400f_0004 + 4 * gpio)
}

/// The next captured word within `us` µs.
fn word<const N: u8, I>(rx: &mut Rx<N, I>, us: u32) -> Checked<u32> {
    let start = now();
    loop {
        if let Some(word) = rx.read() {
            return Ok(word);
        }
        if since(start) > us {
            return Err("capture_timeout");
        }
    }
}

/// Fill `words` from the capture; the number read and the first error.
fn fill<const N: u8, I>(rx: &mut Rx<N, I>, words: &mut [u32]) -> (usize, Checked<()>) {
    for (n, slot) in words.iter_mut().enumerate() {
        match word(rx, 200) {
            Ok(word) => *slot = word,
            Err(error) => return (n, Err(error)),
        }
    }
    (words.len(), Ok(()))
}

fn outcome(result: Checked<()>) -> &'static str {
    result.err().unwrap_or("ok")
}

pub fn run(p: rp1::Proc1Resources, clocks: &Clocks) -> ! {
    let pwm = p.pwm0.init(clocks).unwrap();
    let (mut ch0, mut ch1) = (pwm.channel0, pwm.channel1);
    let config = Config::from_ticks(PERIOD_TICKS);
    let cycle = ch0.configure(config).unwrap().cycle_ticks();
    ch1.configure(config).unwrap();
    ch0.try_set_duty_ticks(DutyTicks::new(LOW)).unwrap();
    ch1.try_set_duty_ticks(DutyTicks::new(HIGH)).unwrap();
    let (pio, sms) = p.pio.split_wait(clocks).unwrap();
    let capture = pio.install(&pwm_capture()).unwrap();
    let sampler = pio.install(&pio_asm!("in pins, 2").program).unwrap();
    let mut dma = p.dma.init(clocks).unwrap().ch0;
    let mut lease = p.dma_pool.lease(0, WINDOW_WORDS * 4).unwrap();
    let mut wait = p.wait_timer;
    log!(
        "SOBS_WRAP_START clk_sys={} period_ticks={cycle} low={LOW} high={HIGH} updates={UPDATES} bins={BINS} steady_windows={STEADY_WINDOWS} update_windows={UPDATE_WINDOWS} p2_sm_hz=20000000\n",
        clocks.sys().raw()
    )
    .unwrap();

    // Both outputs or neither: a partial enable stops the one that started.
    let mut out0 = match ch0.output(p.pins.gpio12).enable() {
        Ok(out) => out,
        Err(error) => {
            let _ = stop(error.into_driver());
            finish("pwm_enable", "pwm_enable")
        }
    };
    let mut out1 = match ch1.output(p.pins.gpio13).enable() {
        Ok(out) => out,
        Err(error) => {
            out0.try_set_duty_ticks(DutyTicks::new(0)).ok();
            let _ = stop(error.into_driver());
            settle_zero();
            let _ = stop(out0);
            finish("pwm_enable", "pwm_enable")
        }
    };

    // P1: SM0 on GPIO22.
    let (mut pins22, mut sm1) = (Some(p.pins.gpio22), Some(sms.sm1));
    let p1 = (|| -> Checked<()> {
        let (sm, mut rx, mut tx) = PIOBuilder::from_installed_program(&capture)
            .clock_divisor_fixed_point(1, 0)
            .in_pin_base(22)
            .in_count(1)
            .jmp_pin(22)
            .in_shift_direction(ShiftDirection::Right)
            .buffers(Buffers::OnlyRx)
            .pins(Pins::new().input(pins22.take().ok_or("gpio22")?, PAD))
            .build(sms.sm0)
            .map_err(|_| "p1_build")?;
        let mut sm = Some(sm);
        for (duty, label) in [(LOW, "low"), (HIGH, "high")] {
            out0.try_set_duty_ticks(DutyTicks::new(duty))
                .map_err(|_| "p1_duty")?;
            wait.delay(Duration::micros(500)).map_err(|_| "p1_delay")?;
            let running = restart(sm.take().ok_or("p1_sm")?, &mut rx, &mut tx)?;
            let mut words = [0u32; STEADY_WORDS];
            let (n, result) = fill(&mut rx, &mut words);
            let flags = running.flags();
            let stalled = rx.stalled();
            sm = Some(running.stop());
            say!(
                "SOBS_P1_STEADY duty={label} ticks={duty} result={} flags={flags} stalled={} n={n} words=",
                outcome(result),
                u8::from(stalled)
            );
            hex_list(&words[..n]);
            result?;
        }
        let mut current = HIGH;
        for i in 0..UPDATES {
            let next = if current == LOW { HIGH } else { LOW };
            let running = restart(sm.take().ok_or("p1_sm")?, &mut rx, &mut tx)?;
            let mut words = [0u32; BEFORE + AFTER];
            let (mut n, mut result) = fill(&mut rx, &mut words[..BEFORE]);
            // Each direction steps through every bin: update i and i + 1 share the offset.
            let phase = (i / 2 * 37) % BINS;
            let (mut seen_to_write, mut write_us, mut issued) = (0, 0, false);
            if result.is_ok() {
                let seen = now();
                while since(seen) < phase {}
                let written = now();
                let update = out0.try_set_duty_ticks(DutyTicks::new(next));
                let returned = now();
                (seen_to_write, write_us) =
                    (written.wrapping_sub(seen), returned.wrapping_sub(written));
                issued = update.is_ok();
                result = update.map_err(|_| "p1_update");
                if result.is_ok() {
                    let (after, rest) = fill(&mut rx, &mut words[BEFORE..]);
                    (n, result) = (BEFORE + after, rest);
                }
            }
            let flags = running.flags();
            let stalled = rx.stalled();
            sm = Some(running.stop());
            say!(
                "SOBS_P1_UPDATE i={i} from={current} to={next} phase_us={phase} issued={} result={} seen_to_write_us={seen_to_write} write_us={write_us} flags={flags} stalled={} n={n} words=",
                u8::from(issued),
                outcome(result),
                u8::from(stalled)
            );
            hex_list(&words[..n]);
            result?;
            current = next;
        }
        let (token, mut pins) = sm.take().ok_or("p1_sm")?.uninit(rx, tx);
        let _ = token;
        pins22 = pins.take();
        Ok(())
    })();
    out0.try_set_duty_ticks(DutyTicks::new(LOW)).ok();
    say!("SOBS_P1_DONE result={}\n", outcome(p1));

    // P2: SM1 on GPIO22 and GPIO23.
    let mut pins23 = Some(p.pins.gpio23);
    let p2 = (|| -> Checked<()> {
        let (sm, rx, mut tx) = PIOBuilder::from_installed_program(&sampler)
            .clock_divisor_fixed_point(10, 0)
            .in_pin_base(22)
            .in_count(2)
            .autopush(true)
            .push_threshold(32)
            .in_shift_direction(ShiftDirection::Right)
            .buffers(Buffers::OnlyRx)
            .pins(
                Pins::new()
                    .input(pins22.take().ok_or("p1_kept_gpio22")?, PAD)
                    .input(pins23.take().ok_or("gpio23")?, PAD),
            )
            .build(sm1.take().ok_or("sm1")?)
            .map_err(|_| "p2_build")?;
        let mut sm = Some(sm);
        let mut fifo = rx.into_dma();
        let (mut a, mut b) = (LOW, HIGH);
        out0.try_set_duty_ticks(DutyTicks::new(a))
            .map_err(|_| "p2_duty")?;
        out1.try_set_duty_ticks(DutyTicks::new(b))
            .map_err(|_| "p2_duty")?;
        wait.delay(Duration::micros(500)).map_err(|_| "p2_delay")?;
        for w in 0..STEADY_WINDOWS + UPDATE_WINDOWS {
            let update = w >= STEADY_WINDOWS;
            let mut stopped = sm.take().ok_or("p2_sm")?;
            stopped.restart();
            stopped.clear_fifos(fifo.try_cpu().ok_or("p2_fifo")?, &mut tx);
            stopped.clear_rx_stall();
            let mut transfer = dma
                .try_start_from_pio(&mut fifo, &mut lease)
                .map_err(|_| "p2_dma_arm")?;
            let running = stopped.start().map_err(|_| "p2_start")?;
            let start = now();
            let (mut bracket, mut result, mut issued) = ([0u32; 3], Ok(()), false);
            if update {
                let at = 300 + (w * 13) % 50;
                while since(start) < at {}
                let (na, nb) = (b, a);
                bracket[0] = since(start);
                result = out0
                    .try_set_duty_ticks(DutyTicks::new(na))
                    .map_err(|_| "p2_update");
                bracket[1] = since(start);
                if result.is_ok() {
                    result = out1
                        .try_set_duty_ticks(DutyTicks::new(nb))
                        .map_err(|_| "p2_update");
                }
                bracket[2] = since(start);
                issued = result.is_ok();
                (a, b) = (na, nb);
            }
            // Poll the transfer and the stall flag: a stall seen before the transfer is done
            // is one inside the window.
            let (mut stall_in_window, mut gap, mut last) = (false, 0, now());
            let done = loop {
                let t = now();
                gap = gap.max(t.wrapping_sub(last));
                last = t;
                let stalled = reg(PIO_FDEBUG) & 1 << 1 != 0;
                match transfer.try_complete() {
                    Ok(Try::Ready(())) => break Ok(stalled),
                    Ok(Try::WouldBlock) => stall_in_window |= stalled,
                    Err(_) => break Err("p2_dma"),
                }
                if since(start) > 2_000 {
                    break Err("p2_dma_timeout");
                }
            };
            let span = since(start);
            if done.is_err() {
                transfer
                    .blocking(&mut wait)
                    .cancel_until(
                        rp1_hal::timer::Deadline::after(Duration::micros(1_000))
                            .map_err(|_| "p2_deadline")?,
                    )
                    .map_err(|_| "p2_dma_quarantine")?;
            }
            let reclaimed = transfer.try_reclaim().map_err(|_| "p2_dma_reclaim")?;
            let stall_after = reg(PIO_FDEBUG) & 1 << 1 != 0;
            sm = Some(running.stop());
            let stall_at_done = *done.as_ref().unwrap_or(&false);
            let result = result
                .and(done.map(|_| ()))
                .and(reclaimed.map_err(|_| "p2_dma_outcome"));
            let kind = if update { "update" } else { "steady" };
            say!(
                "SOBS_P2_WINDOW w={w} kind={kind} a={a} b={b} issued={} result={} write_from_us={} write0_us={} write1_us={} span_us={span} poll_gap_us={gap} stall_in_window={} stall_at_done={} stall_after={}",
                u8::from(issued),
                outcome(result),
                bracket[0],
                bracket[1],
                bracket[2],
                u8::from(stall_in_window),
                u8::from(stall_at_done),
                u8::from(stall_after)
            );
            edges(if result.is_ok() {
                lease.as_slice()
            } else {
                &[]
            });
            result?;
        }
        let rx = fifo.try_into_inner().map_err(|_| "p2_fifo_quarantine")?;
        let (_token, mut pins) = sm.take().ok_or("p2_sm")?.uninit(rx, tx);
        pins22 = pins.take();
        pins23 = pins.take();
        Ok(())
    })();
    say!("SOBS_P2_DONE result={}\n", outcome(p2));

    // The end of every outcome: duty 0 for four periods, channels stopped, pins inputs.
    out0.try_set_duty_ticks(DutyTicks::new(0)).ok();
    out1.try_set_duty_ticks(DutyTicks::new(0)).ok();
    settle_zero();
    let _ = (stop(out0), stop(out1));
    let _ = (pins22, pins23, sm1);
    finish(outcome(p1), outcome(p2))
}

/// Four PWM periods: a zero duty written before has latched at a wrap.
fn settle_zero() {
    let start = now();
    while since(start) < 200 {}
}

/// Stop `output` and make its pin a GPIO input (pad output disabled).
fn stop<const N: u8, const C: u8, const P: u8, S, I>(
    output: Output<N, C, P, S, I>,
) -> rp1_hal::gpio::Pin<P, rp1_hal::gpio::Input> {
    let (_, pin) = output.abort();
    pin.into_input()
}

/// The end record: the pins' CTRL and PAD words, the RIO output enables, the observers' pads and
/// 1 ms of the loopback levels.
fn finish(p1: &str, p2: &str) -> ! {
    let start = now();
    while since(start) < 1_000 {}
    let (mut samples, mut high22, mut high23) = (0u32, 0u32, 0u32);
    let start = now();
    while since(start) < 1_000 {
        let pads = reg(RIO_SYNC_IN);
        samples += 1;
        high22 += pads >> 22 & 1;
        high23 += pads >> 23 & 1;
    }
    let _ = log!(
        "SOBS_WRAP_END p1={p1} p2={p2} ctrl12=0x{:08x} ctrl13=0x{:08x} pad12=0x{:08x} pad13=0x{:08x} rio_oe=0x{:08x} pad22=0x{:08x} pad23=0x{:08x} samples={samples} gpio22_high={high22} gpio23_high={high23}\n",
        ctrl(12),
        ctrl(13),
        pad(12),
        pad(13),
        reg(RIO_OE),
        pad(22),
        pad(23)
    );
    loop {
        rp1_rt::wait_for_event();
    }
}

/// Restart a stopped SM at its first `wait`, so that a batch begins at a rising edge, and drop
/// the first word (it begins at the program's entry).
fn restart<'p, 'i, I>(
    mut sm: StateMachine<'p, 'i, 0, Stopped>,
    rx: &mut Rx<0, I>,
    tx: &mut Tx<0, I>,
) -> Checked<StateMachine<'p, 'i, 0, Running>> {
    sm.restart();
    sm.clear_fifos(rx, tx);
    sm.clear_rx_stall();
    let running = sm.start().map_err(|_| "p1_start")?;
    word(rx, 200)?;
    Ok(running)
}

fn hex_list(words: &[u32]) {
    for (i, word) in words.iter().enumerate() {
        let sep = if i == 0 { "" } else { "," };
        say!("{sep}{word:08x}");
    }
    say!("\n");
}

/// One window's edges: rise and fall sample indices of GPIO22 (`a`) and GPIO23 (`b`). Sample
/// `j` of a word is bits `2j` (GPIO22) and `2j + 1` (GPIO23): the ISR shifts right. Words 0 and
/// 1 are skipped (the SM and DMA start).
fn edges(bytes: &[u8]) {
    let mut lists = [[0u16; EDGES]; 4];
    let mut counts = [0usize; 4];
    let mut overflow = 0u32;
    let mut previous: Option<u32> = None;
    for (n, chunk) in bytes.as_chunks::<4>().0.iter().enumerate().skip(2) {
        let word = u32::from_le_bytes(*chunk);
        for j in 0..16 {
            let sample = (word >> (2 * j)) & 3;
            let index = (n * 16 + j) as u16;
            if let Some(before) = previous {
                for (pin, bit) in [(0usize, 1u32), (1, 2)] {
                    if (sample ^ before) & bit != 0 {
                        let list = 2 * pin + usize::from(sample & bit == 0);
                        if counts[list] < EDGES {
                            lists[list][counts[list]] = index;
                            counts[list] += 1;
                        } else {
                            overflow += 1;
                        }
                    }
                }
            }
            previous = Some(sample);
        }
    }
    for (list, name) in ["a_rise", "a_fall", "b_rise", "b_fall"].iter().enumerate() {
        say!(" {name}=");
        if counts[list] == 0 {
            say!("none");
        }
        for (i, index) in lists[list][..counts[list]].iter().enumerate() {
            let sep = if i == 0 { "" } else { "," };
            say!("{sep}{index}");
        }
    }
    let samples = bytes.len() / 4 * 16;
    say!(" overflow={overflow} first=32 samples={samples}\n");
}
