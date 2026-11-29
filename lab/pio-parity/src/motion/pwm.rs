use super::*;
use pio_motion::{PwmTicks, pwm_capture};
use rp1_hal::{
    dma::{Channel, Irq as DmaIrq, Lease, PioRequests},
    fugit::RateExtU32,
    pio::{Buffers, PIOBuilder, PIOExt, Pins, Running, StateMachine},
    pwm::{Config, DutyTicks},
    timer::Instant,
};

const BATCH: usize = 999;
const SM_HZ: u32 = 20_000_000;
const CYCLES_PER_US: u32 = SM_HZ / 1_000_000;

type RxDma = Channel<0, PioRequests, 1>;

pub fn run(p: rp1::Proc1Resources, clocks: &Clocks, stack: stack_watermark::Watermark) -> ! {
    let (pio, sms) = p.pio.split_wait(clocks).unwrap();
    let mut sm = Some(sms.sm0);
    let mut input = Some(park_pin(p.pins.gpio22));
    park_pad(12);
    let mut output = Some(p.pins.gpio12);
    let mut channel = Some(p.pwm0.init(clocks).unwrap().channel0);
    let mut dma = p.dma.init_pio(clocks).unwrap().ch0;
    let mut lease = p.dma_pool.lease(0, BATCH * 4).unwrap();
    let installed = pio.install(&pwm_capture()).unwrap();
    let wait = &mut { p.wait_timer };
    let mut ping = p.link.open().unwrap().ping;
    log!(
        "PIO_E_READY profile=pwm clock={} quantum_us=1\n",
        clocks.sys().raw()
    );
    for run in 1..=2 {
        loop {
            let mut trigger = false;
            let _ = ping
                .serve(1, |word| {
                    trigger = true;
                    word
                })
                .unwrap();
            if trigger {
                break;
            }
        }
        let start = now();
        log!("PIO_E_BEGIN run={run} profile=pwm start={start}\n");
        let mut result = Ok(());
        for (i, (hz, duty)) in [
            (1000u32, 25u32),
            (1000, 50),
            (1000, 75),
            (10_000, 25),
            (10_000, 50),
            (10_000, 75),
            (10_000, 0),
            (10_000, 100),
        ]
        .into_iter()
        .enumerate()
        {
            if !pad_safe(22) {
                result = Err("pwm_input_drive");
                break;
            }
            let case = i as u32 + 5;
            // UART output can fill the FIFO once the sampler is running.
            log!("PIO_E_CASE run={run} case={case}\n");
            let mut ch = channel.take().unwrap();
            let actual = ch.configure(Config::from_frequency(hz.Hz())).unwrap();
            ch.try_set_duty_ticks(DutyTicks::new(
                (actual.cycle_ticks() * u64::from(duty) / 100) as u32,
            ))
            .unwrap();
            let pwm = ch.output(output.take().unwrap()).enable().unwrap();
            let (sampler, rx_fifo, tx) = PIOBuilder::from_installed_program(&installed)
                .clock_frequency(SM_HZ.Hz())
                .in_pin_base(22)
                .in_count(1)
                .jmp_pin(22)
                .buffers(Buffers::OnlyRx)
                .pins(Pins::new().input(input.take().unwrap(), DOWN))
                .build(sm.take().unwrap())
                .unwrap();
            if duty == 0 || duty == 100 {
                wait.delay(Duration::micros(1_000)).unwrap();
            }
            let sampler = sampler.start().unwrap();
            let (rx_fifo, row) = if duty == 0 || duty == 100 {
                timeout(rx_fifo, wait, &sampler, run, case, duty)
            } else {
                measure(
                    rx_fifo, wait, &sampler, &p.dma_irq, &mut dma, &mut lease, run, case, hz, duty,
                )
            };
            let (ch, pin) = pwm.abort();
            channel = Some(ch);
            park_pad(12);
            output = Some(pin);
            let sampler = sampler.stop();
            let Some(rx_fifo) = rx_fifo else {
                result = row;
                break;
            };
            let (token, mut pins) = sampler.uninit(rx_fifo, tx);
            sm = Some(token);
            input = pins.take();
            result = row.and_then(|_| {
                check(
                    pad_safe(12) && pad_safe(22) && dma_disabled(),
                    "pwm_unsafe_exit",
                )
            });
            if result.is_err() {
                break;
            }
        }
        log!(
            "PIO_E_END run={run} profile=pwm start={start} end={} pass={} error={} stack_free={}\n",
            now(),
            u8::from(result.is_ok()),
            result.err().unwrap_or("none"),
            stack.free_bytes()
        );
        if result.is_err() {
            break;
        }
    }
    loop {
        rp1_rt::wait_for_event();
    }
}

#[derive(Clone, Copy)]
struct Samples {
    count: u32,
    high: (u32, u32),
    period: (u32, u32),
    invalid: u32,
}

impl Samples {
    fn new() -> Self {
        Self {
            count: 0,
            high: (u32::MAX, 0),
            period: (u32::MAX, 0),
            invalid: 0,
        }
    }

    fn add(&mut self, word: u32) {
        self.count += 1;
        let Some(sample) = PwmTicks::from_word(word) else {
            self.invalid += 1;
            return;
        };
        self.high.0 = self.high.0.min(sample.high);
        self.high.1 = self.high.1.max(sample.high);
        self.period.0 = self.period.0.min(sample.period);
        self.period.1 = self.period.1.max(sample.period);
    }
}

#[allow(clippy::too_many_arguments)]
fn measure(
    fifo: Input<0>,
    wait: &mut WaitTimer,
    sampler: &StateMachine<'_, '_, 0, Running>,
    irq: &DmaIrq<1>,
    dma: &mut RxDma,
    lease: &mut Lease<'_>,
    run: u32,
    case: u32,
    hz: u32,
    duty: u32,
) -> (Option<Input<0>>, Checked<()>) {
    let mut fifo = fifo.into_dma();
    let result = (|| {
        let start = now();
        let (baseline, first) = anchored(fifo.try_cpu().unwrap(), wait, deadline(4_000))?;
        check(PwmTicks::from_word(baseline).is_some(), "pwm_baseline")?;
        let mut windows = [Stamp::default(); 11];
        windows[0] = first;
        let mut samples = Samples::new();
        let us = 1_000_000 / hz;
        for anchor in &mut windows[1..] {
            let mut transfer = dma
                .try_start_from_pio(&mut fifo, lease)
                .map_err(|_| "pwm_dma_arm")?;
            let waited = transfer.wait(irq, wait, deadline(1_003 * us));
            if waited.is_err() {
                transfer
                    .cancel_until(wait, deadline(1_000))
                    .map_err(|_| "pwm_dma_quarantine")?;
            }
            let outcome = transfer.try_reclaim().map_err(|_| "pwm_dma_reclaim")?;
            waited.map_err(|_| "pwm_dma_timeout")?;
            outcome.map_err(|_| "pwm_dma_outcome")?;
            let (last, stamp) = anchored(fifo.try_cpu().unwrap(), wait, deadline(2 * us))?;
            *anchor = stamp;
            for word in lease.as_slice().chunks_exact(4) {
                samples.add(u32::from_le_bytes(word.try_into().unwrap()));
            }
            samples.add(last);
        }
        let stop = now();
        check(sampler.flags() == 0, "pwm_wrap")?;
        check(!fifo.try_cpu().unwrap().stalled(), "pwm_bandwidth")?;
        log!(
            "PIO_E_PWM run={run} case={case} hz={hz} duty={duty} count={} invalid={} hmin={} hmax={} pmin={} pmax={} start={start} stop={stop} sample_hz={SM_HZ} sample_cycles=3 dma_words=9990\n",
            samples.count,
            samples.invalid,
            samples.high.0,
            samples.high.1,
            samples.period.0,
            samples.period.1
        );
        for (i, pair) in windows.windows(2).enumerate() {
            report_window(run, case, i, pair[0], pair[1], us * 1000)?;
        }
        check(
            samples.count == 10_000
                && samples.invalid == 0
                && stop.wrapping_sub(start) < 30_000_000,
            "pwm_sequence",
        )?;
        let period = us * CYCLES_PER_US;
        let high = period * duty / 100;
        let within = |(min, max): (u32, u32), mid: u32| {
            min.saturating_sub(3) >= mid - CYCLES_PER_US && max + 3 <= mid + CYCLES_PER_US
        };
        check(
            within(samples.high, high) && within(samples.period, period),
            "pwm_width",
        )
    })();
    match fifo.try_into_inner() {
        Ok(fifo) => (Some(fifo), result),
        Err(_) => {
            log!("PIO_E_UNEXPLAINED run={run} case={case} error=pwm_fifo_quarantine\n");
            (None, Err("pwm_fifo_quarantine"))
        }
    }
}

fn timeout(
    mut fifo: Input<0>,
    wait: &mut WaitTimer,
    sampler: &StateMachine<'_, '_, 0, Running>,
    run: u32,
    case: u32,
    duty: u32,
) -> (Option<Input<0>>, Checked<()>) {
    let level_before = pad_high(22);
    let start = Timer::new().now();
    let end = Deadline::at(Instant::from_ticks(start.ticks() + 1_001));
    let result = fifo.blocking(wait).read_until(end);
    let stop = Timer::new().now();
    let level_after = pad_high(22);
    let elapsed = stop.ticks().wrapping_sub(start.ticks());
    log!(
        "PIO_E_TIMEOUT run={run} case={case} duty={duty} start={} stop={} lo={} hi={} flags={} empty={} stalled={} before={} after={}\n",
        start.ticks(),
        stop.ticks(),
        elapsed.saturating_sub(1),
        elapsed + 1,
        sampler.flags(),
        u8::from(fifo.is_empty()),
        u8::from(fifo.stalled()),
        u8::from(level_before),
        u8::from(level_after),
    );
    let check = check(
        matches!(result, Err(WaitError::Timer(TimerError::Timeout)))
            && level_before == (duty == 100)
            && level_after == level_before
            && (1_001..=1_049).contains(&elapsed)
            && fifo.is_empty()
            && !fifo.stalled()
            && sampler.flags() == 0,
        "pwm_timeout",
    );
    (Some(fifo), check)
}
