use super::*;
use pio_motion::{Encoder, EncoderError, direction, quadrature, step_dir, steps};
use rp1_hal::{
    dma::{Channel, Irq as DmaIrq, Lease, PioRequests, PioTransfer},
    pio::{
        Buffers, InitialOutput, PIO, PIOBuilder, PIOExt, Pins, Program, ShiftDirection, SyncStart,
        UninitStateMachine, pio_asm,
    },
};

type Sm<const N: u8> = UninitStateMachine<N, FifoIrq>;
type Dma<const N: u8> = Channel<N, PioRequests, 1>;
const OUT: PadConfig = PadConfig::OUTPUT_DEFAULT;
const GRAY_CASES: [(u32, bool); 4] = [(100, true), (100, false), (1000, true), (1000, false)];

struct Bench {
    sm0: Option<Sm<0>>,
    sm1: Option<Sm<1>>,
    sm2: Option<Sm<2>>,
    sm3: Option<Sm<3>>,
    a: Option<PioPin<12>>,
    b: Option<PioPin<13>>,
    c: Option<PioPin<22>>,
    d: Option<PioPin<23>>,
}

pub fn run(p: rp1::Proc1Resources, clocks: &Clocks, stack: stack_watermark::Watermark) -> ! {
    let (pio, sms) = p.pio.split_wait(clocks).unwrap();
    let mut bench = Bench {
        sm0: Some(sms.sm0),
        sm1: Some(sms.sm1),
        sm2: Some(sms.sm2),
        sm3: Some(sms.sm3),
        c: Some(park_pin(p.pins.gpio22)),
        d: Some(park_pin(p.pins.gpio23)),
        a: Some(park_pin(p.pins.gpio12)),
        b: Some(park_pin(p.pins.gpio13)),
    };
    let mut dma = p.dma.init_pio(clocks).unwrap();
    let mut lease0 = p.dma_pool.lease(0, 12).unwrap();
    let mut lease1 = p.dma_pool.lease(1, 4).unwrap();
    let mut ping = p.link.open().unwrap().ping;
    let wait = &mut { p.wait_timer };
    log!(
        "PIO_E_READY profile=digital clock={} quantum_us=1\n",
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
        log!("PIO_E_BEGIN run={run} profile=digital start={start}\n");
        let result = (|| {
            for (case, (us, forward)) in GRAY_CASES.into_iter().enumerate() {
                log!("PIO_E_CASE run={run} case={case}\n");
                bench.encoder(&pio, wait, run, case as u32, us, forward, false)?;
            }
            log!("PIO_E_CASE run={run} case=4\n");
            bench.encoder(&pio, wait, run, 4, 100, true, true)?;
            log!("PIO_E_CASE run={run} case=13\n");
            bench.step(&pio, wait, &p.dma_irq, &mut dma.ch0, &mut lease0, run)?;
            lease0.set_len(4).map_err(|_| "sync_lease_resize")?;
            log!("PIO_E_CASE run={run} case=14\n");
            bench.sync(
                &pio,
                wait,
                &p.dma_irq,
                &mut dma.ch0,
                &mut dma.ch7,
                &mut lease0,
                &mut lease1,
                run,
            )?;
            lease0.set_len(12).map_err(|_| "step_lease_resize")?;
            check(
                [12, 13, 22, 23].into_iter().all(pad_safe) && dma_disabled(),
                "unsafe_exit",
            )
        })();
        log!(
            "PIO_E_END run={run} profile=digital start={start} end={} pass={} error={} stack_free={}\n",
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

fn gray_source(pattern: [u8; 3]) -> Program<32> {
    let mut program = pio_asm!(
        "pull block",
        "out x, 32",
        "cycle:",
        "set pins, 0 [9]",
        "set pins, 0 [9]",
        "set pins, 0 [9]",
        "set pins, 0 [8]",
        "jmp x-- cycle",
        "park:",
        "jmp park",
    )
    .program;
    for (instruction, value) in program.code[2..5].iter_mut().zip(pattern) {
        *instruction |= u16::from(value);
    }
    program
}

// Identical five-cycle paths keep the two input SMs on the same timebase.
fn edge_sampler() -> Program<32> {
    pio_asm!(
        "mov x, ~null",
        "low:",
        "jmp pin rise",
        "nop [2]",
        "jmp x-- low",
        "rise:",
        "in x, 32",
        "nop [1]",
        "jmp x-- high",
        "high:",
        "jmp pin stays_high",
        "in x, 32",
        "nop [1]",
        "jmp x-- low",
        "stays_high:",
        "nop [2]",
        "jmp x-- high",
    )
    .program
}

fn monitor<'p, 'io, const N: u8, const PIN: u8>(
    sample: &'p rp1_hal::pio::InstalledProgram<'io>,
    token: Sm<N>,
    pin: PioPin<PIN>,
) -> (
    rp1_hal::pio::StateMachine<'p, 'io, N, rp1_hal::pio::Stopped>,
    Input<N>,
    rp1_hal::pio::Tx<N, FifoIrq>,
) {
    PIOBuilder::from_installed_program(sample)
        .clock_divisor_fixed_point(4, 0)
        .jmp_pin(PIN)
        .autopush(true)
        .buffers(Buffers::OnlyRx)
        .pins(Pins::new().input(pin, DOWN))
        .build(token)
        .unwrap()
}

fn prefill<const N: u8>(dma: &mut Dma<N>, lease: &mut Lease<'_>, words: &[u32]) -> Checked<()> {
    check(
        !dma.is_quarantined() && lease.as_mut_slice().len() == words.len() * 4,
        "tx_lease",
    )?;
    for (bytes, word) in lease.as_mut_slice().chunks_exact_mut(4).zip(words) {
        bytes.copy_from_slice(&word.to_le_bytes());
    }
    Ok(())
}

fn edge<const N: u8>(fifo: &mut Input<N>, wait: &mut WaitTimer) -> Checked<u32> {
    Ok(!rx(fifo, wait, deadline(2_000))?)
}

fn digest(hash: u32, word: u32) -> u32 {
    (hash ^ word).wrapping_mul(16_777_619)
}

impl Bench {
    #[allow(clippy::too_many_arguments)]
    fn encoder(
        &mut self,
        pio: &PIO,
        wait: &mut WaitTimer,
        run: u32,
        case: u32,
        us: u32,
        forward: bool,
        invalid: bool,
    ) -> Checked<()> {
        check([12, 13, 22, 23].into_iter().all(pad_safe), "pad_entry")?;
        let pattern = if invalid {
            [3, 0, 3]
        } else if forward {
            [1, 3, 2]
        } else {
            [2, 3, 1]
        };
        let source = pio.install(&gray_source(pattern)).unwrap();
        let sample = pio.install(&quadrature()).unwrap();
        let (sampler, mut rx_fifo, rx_tx) = PIOBuilder::from_installed_program(&sample)
            .clock_divisor_fixed_point(100, 0)
            .in_pin_base(22)
            .in_count(2)
            .in_shift_direction(ShiftDirection::Left)
            .buffers(Buffers::OnlyRx)
            .pins(
                Pins::new()
                    .input(self.c.take().unwrap(), DOWN)
                    .input(self.d.take().unwrap(), DOWN),
            )
            .build(self.sm2.take().unwrap())
            .unwrap();
        let (emitter, tx_rx, mut tx) = PIOBuilder::from_installed_program(&source)
            .clock_divisor_fixed_point((us * 20) as u16, 0)
            .set_pins(12, 2)
            .pins(
                Pins::new()
                    .output(self.a.take().unwrap(), OUT, InitialOutput::Low)
                    .output(self.b.take().unwrap(), OUT, InitialOutput::Low),
            )
            .build(self.sm0.take().unwrap())
            .unwrap();
        let count = if invalid { 100 } else { 10_000 };
        check(tx.write(count / 4 - 1), "encoder_prefill")?;
        let sampler = sampler.start().unwrap();
        let mut encoder = Encoder::new(0);
        let baseline = rx(&mut rx_fifo, wait, deadline(2_000))?;
        check(
            baseline == 0 && encoder.sample(baseline, false) == Ok(0),
            "encoder_baseline",
        )?;
        check(pad_safe(22) && pad_safe(23), "encoder_input_drive")?;
        let start = now();
        let emitter = emitter.start().unwrap();
        let mut windows = [(Stamp::default(), Stamp::default()); 10];
        let mut prev = baseline;
        let mut detected = 0;
        let mut invalid_samples = 0;
        let mut hash = 2_166_136_261;
        let mut errors = 0;
        for i in 0..count {
            let (sample, stamp) = anchored(&mut rx_fifo, wait, deadline(3_000))?;
            hash = digest(hash, sample);
            let expected = match i % 4 {
                0 => pattern[0],
                1 => pattern[1],
                2 => pattern[2],
                _ => 0,
            };
            errors += u32::from(sample != u32::from(expected));
            let changed_both = prev ^ sample == 3;
            invalid_samples += u32::from(changed_both);
            let delta = encoder.sample(sample, false);
            if delta == Err(EncoderError::InvalidTransition) {
                detected += 1;
                encoder.resync(0);
                let _ = encoder.sample(sample, false);
            }
            errors += u32::from(if invalid {
                !changed_both || delta != Err(EncoderError::InvalidTransition)
            } else {
                delta != Ok(if forward { 1 } else { -1 })
            });
            prev = sample;
            if !invalid {
                if i % 1000 == 0 {
                    let w = (i / 1000) as usize;
                    if w < 9 {
                        windows[w].0 = stamp;
                    }
                    if w > 0 {
                        windows[w - 1].1 = stamp;
                    }
                }
                if i == 8999 {
                    windows[9].0 = stamp;
                }
                if i == 9999 {
                    windows[9].1 = stamp;
                }
            }
        }
        let before_stop = encoder.position().unwrap_or(i32::MIN);
        quiet(&mut rx_fifo, wait, 1_000)?;
        let still = encoder.position() == Some(before_stop);
        let stop = now();
        let (sm, mut pins) = emitter.stop().uninit(tx_rx, tx);
        self.sm0 = Some(sm);
        self.a = pins.take();
        self.b = pins.take();
        let (sm, mut pins) = sampler.stop().uninit(rx_fifo, rx_tx);
        self.sm2 = Some(sm);
        self.c = pins.take();
        self.d = pins.take();
        source.uninstall().unwrap();
        sample.uninstall().unwrap();
        log!(
            "PIO_E_ENCODER run={run} case={case} us={us} direction={} count={count} invalid_samples={invalid_samples} detected={detected} errors={errors} position={before_stop} quiet={} digest={hash} start={start} stop={stop} sample_div=100 source_div={}\n",
            if forward { 1 } else { -1 },
            u8::from(still),
            us * 20
        );
        if !invalid {
            for (i, (a, b)) in windows.into_iter().enumerate() {
                report_window(run, case, i, a, b, 1000 * us)?;
            }
        }
        check(
            errors == 0
                && still
                && stop.wrapping_sub(start) < 30_000_000
                && if invalid {
                    invalid_samples == 100 && detected == 100
                } else {
                    detected == 0
                        && invalid_samples == 0
                        && before_stop == if forward { 10_000 } else { -10_000 }
                },
            "encoder_samples",
        )
    }

    fn step(
        &mut self,
        pio: &PIO,
        wait: &mut WaitTimer,
        irq: &DmaIrq<1>,
        dma: &mut Dma<0>,
        lease: &mut Lease<'_>,
        run: u32,
    ) -> Checked<()> {
        check([12, 13, 22, 23].into_iter().all(pad_safe), "pad_entry")?;
        let source = pio.install(&step_dir()).unwrap();
        let sample = pio.install(&edge_sampler()).unwrap();
        let (emitter, erx, etx) = PIOBuilder::from_installed_program(&source)
            .out_pins(13, 1)
            .side_set_pin_base(12)
            .clock_divisor_fixed_point(200, 0)
            .buffers(Buffers::OnlyTx)
            .pins(
                Pins::new()
                    .output(self.a.take().unwrap(), OUT, InitialOutput::Low)
                    .output(self.b.take().unwrap(), OUT, InitialOutput::Low),
            )
            .build(self.sm0.take().unwrap())
            .unwrap();
        let (step, mut step_rx, step_tx) =
            monitor(&sample, self.sm2.take().unwrap(), self.c.take().unwrap());
        let (dir, mut dir_rx, dir_tx) =
            monitor(&sample, self.sm3.take().unwrap(), self.d.take().unwrap());
        let (step, dir) = (step, dir).sync_start().unwrap();
        check(
            pad_safe(22) && pad_safe(23) && !pad_high(22) && !pad_high(23),
            "step_input_drive",
        )?;
        prefill(
            dma,
            lease,
            &[
                steps(true, 1000, 100).unwrap(),
                steps(false, 1000, 100).unwrap(),
                direction(true),
            ],
        )?;
        let mut endpoint = etx.into_dma(emitter);
        let mut transfer = dma
            .try_start_to_pio(lease, &mut endpoint)
            .map_err(|_| "step_dma_arm")?;
        transfer
            .wait(irq, wait, deadline(1_000))
            .map_err(|_| "step_dma_wait")?;
        let prefill = transfer.tx_fifo_level().unwrap();
        check(prefill == 3, "step_prefill")?;
        let start = now();
        transfer.start().map_err(|_| "step_start")?;
        let mut dir_edges = [0; 3];
        let mut first = [0; 2];
        let mut last = [0; 2];
        let mut high = [(u32::MAX, 0); 2];
        let mut period = high;
        dir_edges[0] = edge(&mut dir_rx, wait)?;
        for axis in 0..2 {
            let mut prev = 0;
            for i in 0..1000 {
                let rise = edge(&mut step_rx, wait)?;
                let fall = edge(&mut step_rx, wait)?;
                if i == 0 {
                    first[axis] = rise;
                } else {
                    record(&mut period[axis], rise.wrapping_sub(prev));
                }
                record(&mut high[axis], fall.wrapping_sub(rise));
                prev = rise;
                last[axis] = fall;
            }
            dir_edges[axis + 1] = edge(&mut dir_rx, wait)?;
        }
        quiet(&mut step_rx, wait, 1_000)?;
        quiet(&mut dir_rx, wait, 1_000)?;
        check(!pad_high(22) && pad_high(23), "step_idle")?;
        let stop = now();
        transfer
            .try_reclaim()
            .map_err(|_| "step_held")?
            .map_err(|_| "step_dma")?;
        let (emitter, etx) = endpoint.try_into_inner().map_err(|_| "step_fifo_held")?;
        let (sm, mut pins) = emitter.uninit(erx, etx);
        self.sm0 = Some(sm);
        self.a = pins.take();
        self.b = pins.take();
        let (sm, mut pins) = step.stop().uninit(step_rx, step_tx);
        self.sm2 = Some(sm);
        self.c = pins.take();
        let (sm, mut pins) = dir.stop().uninit(dir_rx, dir_tx);
        self.sm3 = Some(sm);
        self.d = pins.take();
        sample.uninstall().unwrap();
        source.uninstall().unwrap();
        for i in 0..2 {
            log!(
                "PIO_E_STEP run={run} i={i} direction={} count=1000 pmin={} pmax={} hmin={} hmax={} d0={} rise={} fall={} d1={} quiet=1000 start={start} stop={stop} prefill={prefill} sample_ns=100\n",
                1 - i,
                period[i].0,
                period[i].1,
                high[i].0,
                high[i].1,
                dir_edges[i],
                first[i],
                last[i],
                dir_edges[i + 1]
            );
        }
        check(stop.wrapping_sub(start) < 30_000_000, "step_duration")
    }

    #[allow(clippy::too_many_arguments)]
    fn sync(
        &mut self,
        pio: &PIO,
        wait: &mut WaitTimer,
        irq: &DmaIrq<1>,
        dma0: &mut Dma<0>,
        dma1: &mut Dma<7>,
        lease0: &mut Lease<'_>,
        lease1: &mut Lease<'_>,
        run: u32,
    ) -> Checked<()> {
        check([12, 13, 22, 23].into_iter().all(pad_safe), "pad_entry")?;
        let source = pio_asm!(
            ".side_set 1",
            "pull block side 0",
            "out x, 32 side 0 [15]",
            "pulse:",
            "nop side 1 [9]",
            "jmp x-- pulse side 0 [15]",
            "park:",
            "jmp park side 0",
        )
        .program;
        let source = pio.install(&source).unwrap();
        let sample = pio.install(&edge_sampler()).unwrap();
        macro_rules! output {
            ($n:literal, $pin:ident, $sm:ident) => {
                PIOBuilder::from_installed_program(&source)
                    .side_set_pin_base($n)
                    .clock_divisor_fixed_point(200, 0)
                    .buffers(Buffers::OnlyTx)
                    .pins(Pins::new().output(self.$pin.take().unwrap(), OUT, InitialOutput::Low))
                    .build(self.$sm.take().unwrap())
                    .unwrap()
            };
        }
        let (a, arx, atx) = output!(12, a, sm0);
        let (b, brx, btx) = output!(13, b, sm1);
        let (c, mut crx, ctx) = monitor(&sample, self.sm2.take().unwrap(), self.c.take().unwrap());
        let (d, mut drx, dtx) = monitor(&sample, self.sm3.take().unwrap(), self.d.take().unwrap());
        let (c, d) = (c, d).sync_start().unwrap();
        check(
            pad_safe(22) && pad_safe(23) && !pad_high(22) && !pad_high(23),
            "sync_input_drive",
        )?;
        prefill(dma0, lease0, &[0])?;
        prefill(dma1, lease1, &[0])?;
        let (mut a, mut b) = (atx.into_dma(a), btx.into_dma(b));
        let mut ta = dma0
            .try_start_to_pio(lease0, &mut a)
            .map_err(|_| "sync_arm0")?;
        let mut tb = dma1
            .try_start_to_pio(lease1, &mut b)
            .map_err(|_| "sync_arm1")?;
        ta.wait(irq, wait, deadline(1_000))
            .map_err(|_| "sync_wait0")?;
        tb.wait(irq, wait, deadline(1_000))
            .map_err(|_| "sync_wait1")?;
        let (pa, pb) = (ta.tx_fifo_level().unwrap(), tb.tx_fifo_level().unwrap());
        check((pa, pb) == (1, 1), "sync_prefill")?;
        let start = now();
        PioTransfer::sync_start(&mut [&mut ta, &mut tb]).map_err(|_| "sync_start")?;
        let rise0 = edge(&mut crx, wait)?;
        let rise1 = edge(&mut drx, wait)?;
        let fall0 = edge(&mut crx, wait)?;
        let fall1 = edge(&mut drx, wait)?;
        quiet(&mut crx, wait, 1_000)?;
        quiet(&mut drx, wait, 1_000)?;
        check(!pad_high(22) && !pad_high(23), "sync_idle")?;
        let stop = now();
        ta.try_reclaim()
            .map_err(|_| "sync_held0")?
            .map_err(|_| "sync_dma0")?;
        tb.try_reclaim()
            .map_err(|_| "sync_held1")?
            .map_err(|_| "sync_dma1")?;
        let (a, atx) = a.try_into_inner().map_err(|_| "sync_fifo0")?;
        let (b, btx) = b.try_into_inner().map_err(|_| "sync_fifo1")?;
        macro_rules! reclaim {
            ($owner:expr, $rx:ident, $tx:ident, $pin:ident, $sm:ident) => {
                let (sm, mut pins) = $owner.uninit($rx, $tx);
                self.$sm = Some(sm);
                self.$pin = pins.take();
            };
        }
        reclaim!(a, arx, atx, a, sm0);
        reclaim!(b, brx, btx, b, sm1);
        reclaim!(c.stop(), crx, ctx, c, sm2);
        reclaim!(d.stop(), drx, dtx, d, sm3);
        sample.uninstall().unwrap();
        source.uninstall().unwrap();
        log!(
            "PIO_E_SYNC run={run} rise0={rise0} rise1={rise1} fall0={fall0} fall1={fall1} prefill0={pa} prefill1={pb} quiet=1000 start={start} stop={stop} sample_ns=100\n"
        );
        Ok(())
    }
}

fn record((min, max): &mut (u32, u32), value: u32) {
    *min = (*min).min(value);
    *max = (*max).max(value);
}
