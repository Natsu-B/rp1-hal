//! PWM0 duty updates seen through the loopbacks (README.md, "pwm-wrap").
//!
//! P1: channel 0 (GPIO12 → GPIO22) at 20 kHz. `pio_motion::pwm_capture` at clk_sys (200 MHz, a
//! 3-cycle quantum) pushes one word per period: high and period lengths. Two steady captures
//! give the reference lengths of the two duties, then 1,000 updates alternate the duties, each
//! written a swept time after a period began, with 2 captured periods before the write and 6
//! after. The image prints the raw words; `verify.py` decodes and judges them.
//!
//! P2: both channels (GPIO12 → GPIO22, GPIO13 → GPIO23). One SM samples both pads at 20 MHz
//! (`in pins, 2`, autopush) into a 4,000 B DMA lease: 16,000 samples, 800 µs. Steady windows and
//! windows with a two-channel update in the middle; the image prints each channel's edges
//! (sample indices) and `verify.py` derives periods, highs and the phase between the channels.
//!
//! Every outcome ends with both duties 0, both channels stopped and both pins returned as
//! inputs, and prints the pads' levels.
use crate::{now, rp1, since};
use pio_motion::pwm_capture;
use rp1_hal::{
    clocks::Clocks,
    fugit::ExtU32,
    gpio::PadConfig,
    log,
    pio::{
        Buffers, PIOBuilder, PIOExt, Pins, Running, Rx, ShiftDirection, StateMachine, Stopped, Tx,
        pio_asm,
    },
    pwm::{Config, DutyTicks},
    timer::{Deadline, Duration},
};

type Checked<T> = Result<T, &'static str>;

/// 20 kHz on the 50 MHz PWM clock.
const PERIOD_TICKS: u32 = 2_500;
/// 25 % and 75 %.
const LOW: u32 = 625;
const HIGH: u32 = 1_875;
const STEADY_WORDS: usize = 64;
const UPDATES: u32 = 1_000;
const BEFORE: usize = 2;
const AFTER: usize = 6;
const STEADY_WINDOWS: u32 = 8;
const UPDATE_WINDOWS: u32 = 16;
const WINDOW_WORDS: usize = 1_000;
/// Edges kept per channel and direction in one window (16 periods fit; a few spare).
const EDGES: usize = 24;
const PAD: PadConfig = PadConfig::INPUT_DEFAULT;

fn deadline(us: u32) -> Deadline {
    Deadline::after(Duration::micros(us)).unwrap()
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
        "SOBS_WRAP_START clk_sys={} period_ticks={cycle} low={LOW} high={HIGH} p1_sm_hz={} p2_sm_hz=20000000\n",
        clocks.sys().raw(),
        clocks.sys().raw()
    )
    .unwrap();

    let out0 = ch0.output(p.pins.gpio12).enable();
    let out1 = ch1.output(p.pins.gpio13).enable();
    let (mut out0, mut out1) = match (out0, out1) {
        (Ok(a), Ok(b)) => (a, b),
        _ => {
            log!("SOBS_WRAP_END p1=not_run p2=not_run error=pwm_enable gpio22=? gpio23=?\n")
                .unwrap();
            park()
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
            for slot in &mut words {
                *slot = word(&mut rx, 200)?;
            }
            let flags = running.flags();
            let stalled = rx.stalled();
            sm = Some(running.stop());
            log!(
                "SOBS_P1_STEADY duty={label} ticks={duty} flags={flags} stalled={} words=",
                u8::from(stalled)
            )
            .unwrap();
            hex_list(&words);
        }
        let mut current = HIGH;
        for i in 0..UPDATES {
            let next = if current == LOW { HIGH } else { LOW };
            let running = restart(sm.take().ok_or("p1_sm")?, &mut rx, &mut tx)?;
            let mut words = [0u32; BEFORE + AFTER];
            for slot in &mut words[..BEFORE] {
                *slot = word(&mut rx, 200)?;
            }
            // The write lands `phase` µs after the last word before it was seen: swept over the
            // period by a step prime to it.
            let seen = now();
            let phase = (i * 37) % 50;
            while since(seen) < phase {}
            let written = now();
            let result = out0.try_set_duty_ticks(DutyTicks::new(next));
            let returned = now();
            for slot in &mut words[BEFORE..] {
                *slot = word(&mut rx, 200)?;
            }
            let flags = running.flags();
            let stalled = rx.stalled();
            sm = Some(running.stop());
            result.map_err(|_| "p1_update")?;
            log!(
                "SOBS_P1_UPDATE i={i} from={current} to={next} phase_us={phase} seen_to_write_us={} write_us={} flags={flags} stalled={} words=",
                written.wrapping_sub(seen),
                returned.wrapping_sub(written),
                u8::from(stalled)
            )
            .unwrap();
            hex_list(&words);
            current = next;
        }
        let (token, mut pins) = sm.take().ok_or("p1_sm")?.uninit(rx, tx);
        let _ = token;
        pins22 = pins.take();
        Ok(())
    })();
    out0.try_set_duty_ticks(DutyTicks::new(LOW)).ok();
    log!("SOBS_P1_DONE result={}\n", p1.err().unwrap_or("complete")).unwrap();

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
            let (mut write_at, mut result) = (u32::MAX, Ok(()));
            if update {
                let at = 300 + (w * 13) % 50;
                while since(start) < at {}
                write_at = since(start);
                let (na, nb) = (b, a);
                result = out0
                    .try_set_duty_ticks(DutyTicks::new(na))
                    .and_then(|()| out1.try_set_duty_ticks(DutyTicks::new(nb)));
                (a, b) = (na, nb);
            }
            let waited = transfer.blocking(&mut wait).wait_until(deadline(2_000));
            let span = since(start);
            if waited.is_err() {
                transfer
                    .blocking(&mut wait)
                    .cancel_until(deadline(1_000))
                    .map_err(|_| "p2_dma_quarantine")?;
            }
            let outcome = transfer.try_reclaim().map_err(|_| "p2_dma_reclaim")?;
            sm = Some(running.stop());
            waited.map_err(|_| "p2_dma_timeout")?;
            outcome.map_err(|_| "p2_dma_outcome")?;
            result.map_err(|_| "p2_update")?;
            let kind = if update { "update" } else { "steady" };
            log!(
                "SOBS_P2_WINDOW w={w} kind={kind} a={a} b={b} write_at_us={write_at} span_us={span}"
            )
            .unwrap();
            edges(lease.as_slice());
        }
        let rx = fifo.try_into_inner().map_err(|_| "p2_fifo_quarantine")?;
        let (_token, mut pins) = sm.take().ok_or("p2_sm")?.uninit(rx, tx);
        pins22 = pins.take();
        pins23 = pins.take();
        Ok(())
    })();

    // The end of every outcome: duty 0, channels stopped, pins inputs.
    out0.try_set_duty_ticks(DutyTicks::new(0)).ok();
    out1.try_set_duty_ticks(DutyTicks::new(0)).ok();
    let (_, pin12) = out0.abort();
    let (_, pin13) = out1.abort();
    let _ = (pin12.into_input(), pin13.into_input());
    let _ = wait.delay(1.millis());
    log!(
        "SOBS_WRAP_END p1={} p2={} gpio22={} gpio23={}\n",
        p1.err().unwrap_or("complete"),
        p2.err().unwrap_or("complete"),
        u8::from(pad_high(22)),
        u8::from(pad_high(23))
    )
    .unwrap();
    let _ = (pins22, pins23, sm1);
    park()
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

fn park() -> ! {
    loop {
        rp1_rt::wait_for_event();
    }
}

fn hex_list(words: &[u32]) {
    for (i, word) in words.iter().enumerate() {
        let sep = if i == 0 { "" } else { "," };
        log!("{sep}{word:08x}").unwrap();
    }
    log!("\n").unwrap();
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
        log!(" {name}=").unwrap();
        for (i, index) in lists[list][..counts[list]].iter().enumerate() {
            let sep = if i == 0 { "" } else { "," };
            log!("{sep}{index}").unwrap();
        }
    }
    log!(" overflow={overflow} first=32\n").unwrap();
}

/// The level at the pad of `gpio` (IO_BANK0 STATUS.INFROMPAD), whatever drives it.
fn pad_high(gpio: usize) -> bool {
    // SAFETY: a read of IO_BANK0's STATUS register of `gpio`.
    unsafe { ((0x400d_0000 + gpio * 8) as *const u32).read_volatile() & (1 << 17) != 0 }
}
