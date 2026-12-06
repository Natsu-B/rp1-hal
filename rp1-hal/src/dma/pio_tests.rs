extern crate std;

use super::*;
use crate::dma::{
    BASE, ch, channel_base, common, int,
    irq::tests::{Await, admit, isr, slot},
    pool,
    tests::{DisableStatus, Fake, TxQueue, reg, running},
};
use crate::dma::{Irq, Polling};
use crate::timer::{Deadline, Instant};
use core::{
    mem::{ManuallyDrop, forget},
    task::Poll,
};

// The starts as the tests use them: returning the core, which holds every internal step.
impl<const N: u8, M: Mode<Gate = PioRequests>> Channel<N, M> {
    fn start_tx<'t, const SM: u8, I>(
        &'t mut self,
        io: &mut impl Registers,
        src: &'t mut Lease<'_>,
        tx: &'t mut PioTx<'_, '_, SM, I>,
    ) -> Result<Retiring<'t, M>, Error> {
        self.start_tx_as(io, src, tx)
    }

    fn start_fifo<'t, F: Fifo>(
        &'t mut self,
        io: &mut impl Registers,
        lease: &'t mut Lease<'_>,
        fifo: &'t mut PioFifo<F>,
        tx: Option<&'t Machine<'t, 't>>,
    ) -> Result<Retiring<'t, M>, Error> {
        self.start_fifo_as(io, lease, fifo, tx)
    }

    fn start_pio<'t>(
        &'t mut self,
        io: &mut impl Registers,
        lease: &'t mut Lease<'_>,
        quarantined: &'t mut bool,
        capacity: u8,
        endpoint: Endpoint,
        tx: Option<&'t Machine<'t, 't>>,
    ) -> Result<Retiring<'t, M>, Error> {
        self.start_pio_as(io, lease, quarantined, capacity, endpoint, tx)
    }
}

fn channel() -> Channel<0, Polling<1, PioRequests>> {
    Channel {
        state: State::Idle,
        gate: PioRequests::new(),
        _local: PhantomData,
    }
}

fn irq_channel<const N: u8>() -> Channel<N, Irq<0, PioRequests>> {
    Channel {
        state: State::Idle,
        gate: PioRequests::new(),
        _local: PhantomData,
    }
}

fn fake() -> Fake {
    let mut io = running();
    io.stuck = true;
    io.accept_pio_request = true;
    io
}

fn endpoint(rx: bool, sm: u8) -> Endpoint {
    Endpoint {
        sm,
        direction: if rx {
            Direction::FromPio
        } else {
            Direction::ToPio
        },
    }
}

#[test]
fn retained_pio_request_blocks_memory_dma() {
    let mut channel = channel();
    // Payload stopped, but the request latch still owns the channel.
    channel.gate.endpoint = Some(endpoint(false, 0));
    let pool = pool::fake_pool::<2>();
    let mut src = pool.lease(0, 16).unwrap();
    let mut dst = pool.lease(1, 4).unwrap();
    assert!(matches!(
        channel.try_start(&mut src, &mut dst),
        Err(Error::Busy)
    ));
    assert_eq!(
        channel.polling().copy_until(
            &mut src,
            &mut dst,
            crate::timer::Deadline::at(crate::timer::Instant::from_ticks(1))
        ),
        Err(Error::Busy)
    );
    // A zero-length block makes the ungated path return before any MMIO.
    assert!(matches!(
        unsafe { channel.start_raw(BusAddr(0), BusAddr(0), 0) },
        Err(Error::Busy)
    ));
    assert!(!src.is_quarantined() && !dst.is_quarantined());
    assert_eq!(channel.state, State::Idle);
}

#[test]
fn external_abort_ack_requires_pio_request_retirement() {
    let mut channel = channel();
    let mut io = fake();
    let endpoint = endpoint(true, 0);
    let status = channel_base(0) + ch::INTSTATUS;
    channel.state = State::Stopping;
    channel.gate.endpoint = Some(endpoint);
    io.regs.insert(endpoint.control(), DREQ_ENABLE | 7);
    io.stop(0, int::CH_ABORTED);

    assert_eq!(channel.acknowledge_abort(&mut io), Err(Error::Recovering));
    assert_eq!(channel.state, State::Aborted);
    assert_eq!(io.read(status), int::CH_ABORTED);
    assert_eq!(io.read(endpoint.control()) & DREQ_ENABLE, 0);
    assert_eq!(
        channel.recover(&mut io),
        Err(Error::Quarantined(int::CH_ABORTED))
    );

    let mut memory = Channel::<0, Polling<1>> {
        state: State::Aborted,
        gate: (),
        _local: PhantomData,
    };
    assert_eq!(memory.acknowledge_abort(&mut io), Ok(()));
    assert_eq!(memory.state, State::Idle);
    assert_eq!(io.read(status), 0);
}

#[test]
fn pio_registers_request_ids_width_and_single_beat_tails() {
    check_registers::<0>();
    check_registers::<1>();
    check_registers::<2>();
    check_registers::<3>();
}

fn check_registers<const SM: u8>() {
    use crate::pio::Buffers;
    let sm = SM;
    for rx in [false, true] {
        for words in [1, 7, 8, 9, 257] {
            let mut io = fake();
            let mut ch = channel();
            let pool = pool::fake_pool::<1>();
            let mut lease = pool.lease(0, words * 4).unwrap();
            let (mut tx, mut rxf) = (
                PioFifo {
                    fifo: Tx::<SM>::new(Buffers::RxTx),
                    quarantined: false,
                },
                Rx::<SM>::new(Buffers::RxTx).into_dma(),
            );
            let transfer = if rx {
                ch.start_fifo(&mut io, &mut lease, &mut rxf, None)
            } else {
                ch.start_fifo(&mut io, &mut lease, &mut tx, None)
            }
            .unwrap();
            // A rejected register mutation must unwind without touching real MMIO.
            let _transfer = ManuallyDrop::new(transfer);
            let c = channel_base(0);
            let fifo = 0x4017_8000 + u32::from(sm) * 4 + if rx { 16 } else { 0 };
            let (sar, dar, no_inc, request, flow, control, threshold) = if rx {
                (
                    fifo,
                    0x2000_2000,
                    1 << 4,
                    (57 + u32::from(sm) * 2) << 4,
                    2 | (1 << 4),
                    0xe8,
                    1,
                )
            } else {
                (
                    0x2000_2000,
                    fifo,
                    1 << 6,
                    (56 + u32::from(sm) * 2) << 11,
                    1 | (1 << 3),
                    0xe4,
                    7,
                )
            };
            let dreq = 0xf000_0000 + control + usize::from(sm) * 0x20;
            assert_eq!(reg(&io, c + ch::SAR), sar);
            assert_eq!(reg(&io, c + ch::DAR), dar);
            assert_eq!(reg(&io, c + ch::SAR + 4), 0xc0);
            assert_eq!(reg(&io, c + ch::DAR + 4), 0xc0);
            assert_eq!(reg(&io, c + ch::BLOCK_TS), words as u32 - 1);
            assert_eq!(reg(&io, c + ch::BLOCK_TS + 4), 0);
            assert_eq!(
                reg(&io, c + ch::CTL_L),
                (1 << 30) | (2 << 11) | (2 << 8) | no_inc
            );
            assert_eq!(reg(&io, c + ch::CTL_H), (1 << 15) | (1 << 6));
            assert_eq!(reg(&io, c + ch::CFG_L), request);
            assert_eq!(reg(&io, c + ch::CFG_H), flow);
            assert_eq!(reg(&io, c + ch::INTSIGNAL_ENA), 0);
            assert_eq!(io.writes[0], (dreq, 0));
            assert_eq!(io.writes[io.writes.len() - 2], (BASE + common::CHEN, 0x101));
            assert_eq!(io.writes.last(), Some(&(dreq, 0x8000_0000 | threshold)));
        }
    }
}

#[test]
fn pio_admission_validates_join_alignment_and_quarantine_before_mmio() {
    let mut io = fake();
    let mut ch = channel();
    let pool = pool::fake_pool::<1>();
    let mut lease = pool.lease(0, 16).unwrap();
    let mut held = false;
    for (offset, len, capacity) in [(1, 16, 8), (0, 15, 8), (0, 16, 0)] {
        lease.set_range(offset, len).unwrap();
        assert!(matches!(
            ch.start_pio(
                &mut io,
                &mut lease,
                &mut held,
                capacity,
                endpoint(false, 0),
                None
            ),
            Err(Error::Invalid)
        ));
        assert!(!held && !lease.is_quarantined());
    }
    held = true;
    assert!(matches!(
        ch.start_pio(&mut io, &mut lease, &mut held, 8, endpoint(false, 0), None),
        Err(Error::Busy)
    ));
    assert!(io.writes.is_empty());
}

#[test]
fn pio_polling_accepts_completion_at_deadline_and_retires_request() {
    let mut io = fake();
    let mut ch = channel();
    let pool = pool::fake_pool::<1>();
    let mut lease = pool.lease(0, 36).unwrap();
    let mut held = false;
    let transfer = ch
        .start_pio(&mut io, &mut lease, &mut held, 8, endpoint(true, 3), None)
        .unwrap();
    let mut transfer = ManuallyDrop::new(transfer);
    let deadline = Deadline::at(Instant::from_ticks(io.now + 1));
    io.stop(0, int::DMA_TFR_DONE);
    let before = io.writes.len();
    assert_eq!(transfer.wait_accepted(&mut io, deadline), Ok(()));
    assert_eq!(reg(&io, 0xf000_0148), 0);
    let c = channel_base(0);
    assert_eq!(reg(&io, c + ch::SAR), 0x2000_2000);
    assert_eq!(reg(&io, c + ch::DAR), 0x2000_2000);
    assert_eq!(reg(&io, c + ch::BLOCK_TS), 0);
    let cleanup = &io.writes[before..];
    assert_eq!(
        &cleanup[cleanup.len() - 4..cleanup.len() - 1],
        &[
            (0xf000_0148, 0x8000_0000),
            (0xf000_0148, 0),
            (BASE + common::CHEN, 0x101),
        ],
    );
    assert_eq!(transfer.raw.terminal_status, int::DMA_TFR_DONE);
    transfer.release_on_drop(&mut io);
    let _ = transfer;
    assert!(!held && !lease.is_quarantined());
}

#[test]
fn an_invalid_pio_wait_deadline_cannot_start_request_ack() {
    let _slot = slot();
    for polling in [true, false] {
        let mut io = fake();
        let mut ch = irq_channel::<3>();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        let mut held = false;
        let transfer = ch
            .start_pio(&mut io, &mut lease, &mut held, 8, endpoint(true, 0), None)
            .unwrap();
        let mut transfer = ManuallyDrop::new(transfer);
        io.stop(3, int::DMA_TFR_DONE);
        isr(&mut io, 3).unwrap();
        assert!(!transfer.expects_irq());

        let invalid = Deadline::at(Instant::from_ticks(io.now + u64::from(u32::MAX)));
        let before = io.writes.len();
        let result = if polling {
            Some(transfer.wait_accepted(&mut io, invalid))
        } else {
            transfer.probe_before_irq_wait(&mut io, invalid)
        };
        assert_eq!(
            result,
            Some(Err(Error::Wait(crate::timer::Error::InvalidDeadline))),
            "polling={polling}, writes={:?}",
            &io.writes[before..]
        );
        assert!(io.writes[before..].is_empty());
        assert!(transfer.stage == Stage::Payload);
        assert!(transfer.raw.result.is_none() && *transfer.fifo_held);

        let expired = Deadline::at(Instant::from_ticks(io.now));
        let result = if polling {
            Some(transfer.wait_accepted(&mut io, expired))
        } else {
            transfer.probe_before_irq_wait(&mut io, expired)
        };
        assert_eq!(result, Some(Ok(())));
        transfer.release_on_drop(&mut io);
        let _ = transfer;
        assert!(!held && !lease.is_quarantined());
    }
}

#[test]
fn a_missing_request_ack_leaves_the_lease_and_fifo_quarantined() {
    let mut io = fake();
    io.accept_pio_request = false;
    let mut ch = channel();
    let pool = pool::fake_pool::<1>();
    let mut lease = pool.lease(0, 36).unwrap();
    let mut held = false;
    let transfer = ch
        .start_pio(&mut io, &mut lease, &mut held, 8, endpoint(false, 3), None)
        .unwrap();
    let mut transfer = ManuallyDrop::new(transfer);
    io.stop(0, int::DMA_TFR_DONE);
    assert_eq!(transfer.poll(&mut io), None);
    assert_eq!(transfer.raw.terminal_status, int::DMA_TFR_DONE);
    io.refuse_stop = true;
    let end = Deadline::at(Instant::from_ticks(io.now + 5));
    assert_eq!(transfer.wait_accepted(&mut io, end), Err(Error::Timeout));
    transfer.release_on_drop(&mut io);
    let _ = transfer;
    // The engine was asked to stop. The request stays unproven.
    assert_eq!(disable_requests(&io), 1);
    assert!(held && lease.is_quarantined());
    assert_eq!(ch.recover(&mut io), Err(Error::Recovering));
}

#[test]
fn a_refused_request_latch_disarms_the_channel() {
    let _slot = slot();
    let mut io = fake();
    let mut state = State::Idle;
    let block = endpoint(true, 0).block(BusAddr(BusAddr::SRAM), 4).unwrap();
    assert_eq!(
        program_block::<Irq<0>, _>(&mut io, 5, &mut state, block, Phase::RequestAck, |_| {
            Err(Error::Recovering)
        }),
        Err(Error::Busy)
    );
    assert_eq!(state, State::Idle);
    assert_eq!(reg(&io, channel_base(5) + ch::INTSIGNAL_ENA), 0);
}

#[test]
fn an_await_covers_the_payload_the_request_ack_and_retirement() {
    let _slot = slot();
    // Re-awaiting in the request ACK phase continues from there.
    for reawait in [false, true] {
        let mut io = fake();
        io.accept_pio_request = false;
        let mut ch = irq_channel::<6>();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        let mut held = false;
        let transfer = ch
            .start_pio(&mut io, &mut lease, &mut held, 8, endpoint(true, 1), None)
            .unwrap();
        let mut transfer = ManuallyDrop::new(transfer);
        let mut waiting = Await::new(6);
        assert_eq!(waiting.poll(|| transfer.step(&mut io)), Poll::Pending);

        io.stop(6, int::DMA_TFR_DONE);
        assert!(matches!(isr(&mut io, 6), Some(Phase::Payload)));
        assert_eq!(waiting.wakes(), 1);
        assert_eq!(waiting.poll(|| transfer.step(&mut io)), Poll::Pending);
        assert!(transfer.stage == Stage::Ack && transfer.expects_irq());
        if reawait {
            waiting = Await::new(6);
        }
        let probes = waiting.probes;
        assert_eq!(waiting.poll(|| transfer.step(&mut io)), Poll::Pending);
        assert_eq!(waiting.probes, probes);

        // Both phases end with the same status bits.
        let wakes = waiting.wakes();
        io.stop(6, int::DMA_TFR_DONE);
        assert!(matches!(isr(&mut io, 6), Some(Phase::RequestAck)));
        assert_eq!(waiting.wakes(), wakes + 1);
        assert_eq!(waiting.poll(|| transfer.step(&mut io)), Poll::Ready(Ok(())));
        assert!(transfer.stage == Stage::Retired && !transfer.expects_irq());
        transfer.release_on_drop(&mut io);
        let _ = transfer;
        assert!(!held && !lease.is_quarantined());
    }
}

#[test]
fn a_request_ack_delivered_inside_the_payload_probe_is_not_lost() {
    let _slot = slot();
    let mut io = fake();
    let mut ch = irq_channel::<5>();
    let pool = pool::fake_pool::<1>();
    let mut lease = pool.lease(0, 36).unwrap();
    let mut held = false;
    let transfer = ch
        .start_pio(&mut io, &mut lease, &mut held, 8, endpoint(true, 2), None)
        .unwrap();
    let mut transfer = ManuallyDrop::new(transfer);
    let mut waiting = Await::new(5);
    io.accept_pio_request = false;
    assert_eq!(waiting.poll(|| transfer.step(&mut io)), Poll::Pending);
    io.stop(5, int::DMA_TFR_DONE);
    isr(&mut io, 5).unwrap();
    assert_eq!(
        waiting.poll(|| {
            let result = transfer.step(&mut io);
            io.stop(5, int::DMA_TFR_DONE);
            isr(&mut io, 5).unwrap();
            result
        }),
        Poll::Pending
    );
    assert_eq!(waiting.wakes(), 2);
    assert_eq!(waiting.poll(|| transfer.step(&mut io)), Poll::Ready(Ok(())));
    transfer.release_on_drop(&mut io);
    let _ = transfer;
    assert!(!held);
}

#[test]
fn a_cancelled_transfer_completes_through_its_await() {
    let _slot = slot();
    let mut io = fake();
    io.disable_status = DisableStatus::Late;
    io.accept_pio_request = false;
    let mut ch = irq_channel::<7>();
    let pool = pool::fake_pool::<1>();
    let mut lease = pool.lease(0, 36).unwrap();
    let mut held = false;
    let transfer = ch
        .start_pio(&mut io, &mut lease, &mut held, 8, endpoint(true, 3), None)
        .unwrap();
    let mut transfer = ManuallyDrop::new(transfer);
    assert_eq!(
        transfer.cancel_once(&mut io, Error::Cancelled),
        Err(Error::Recovering)
    );
    let mut waiting = Await::new(7);
    assert_eq!(waiting.poll(|| transfer.step(&mut io)), Poll::Pending);
    io.deliver_disable(7);
    isr(&mut io, 7).unwrap();
    assert_eq!(waiting.poll(|| transfer.step(&mut io)), Poll::Pending);
    io.stop(7, int::DMA_TFR_DONE);
    isr(&mut io, 7).unwrap();
    assert_eq!(
        waiting.poll(|| transfer.step(&mut io)),
        Poll::Ready(Err(Error::Cancelled))
    );
    transfer.release_on_drop(&mut io);
    let _ = transfer;
    assert!(!held && !lease.is_quarantined());
}

#[test]
fn a_retirement_stall_without_an_irq_source_is_reported() {
    let _slot = slot();
    let mut io = fake();
    let mut ch = irq_channel::<3>();
    let pool = pool::fake_pool::<1>();
    let mut lease = pool.lease(0, 36).unwrap();
    let mut held = false;
    let transfer = ch
        .start_pio(&mut io, &mut lease, &mut held, 8, endpoint(false, 0), None)
        .unwrap();
    let mut transfer = ManuallyDrop::new(transfer);
    let mut waiting = Await::new(3);
    assert_eq!(waiting.poll(|| transfer.step(&mut io)), Poll::Pending);
    io.regs.insert(channel_base(3) + ch::STATUS_H, 1);
    io.stop(3, int::DMA_TFR_DONE);
    isr(&mut io, 3).unwrap();
    assert_eq!(
        waiting.poll(|| transfer.step(&mut io)),
        Poll::Ready(Err(Error::Recovering))
    );
    assert!(*transfer.fifo_held && transfer.stage == Stage::Payload);
    drop(waiting);

    io.regs.insert(channel_base(3) + ch::STATUS_H, 0);
    assert!(!transfer.expects_irq());
    // The request ACK completes in the same step or through its own IRQ.
    assert_eq!(transfer.step(&mut io), Some(Ok(())));
    transfer.release_on_drop(&mut io);
    let _ = transfer;
    assert!(!held && !lease.is_quarantined());
}

#[test]
fn an_unadmitted_await_starts_no_request_ack() {
    use crate::test_mmio::{Trace, record};
    use core::{
        future::Future,
        pin::pin,
        task::{Context, Waker},
    };
    let _slot = slot();
    let mut io = fake();
    io.accept_pio_request = false;
    let mut ch = irq_channel::<4>();
    let pool = pool::fake_pool::<1>();
    let mut lease = pool.lease(0, 36).unwrap();
    let mut held = false;
    let transfer = ch
        .start_pio(&mut io, &mut lease, &mut held, 8, endpoint(true, 0), None)
        .unwrap();
    let mut transfer = ManuallyDrop::new(transfer);
    io.stop(4, int::DMA_TFR_DONE);
    assert_eq!(
        observe::<Irq<0>>(&mut io, 4, transfer.raw.state, &mut 0),
        Some(Ok(()))
    );
    transfer.raw.result = Some(Ok(()));
    let trace = record(Trace::default(), || {
        let mut future = pin!(transfer.await_irq());
        assert!(matches!(
            future
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop())),
            Poll::Ready(Err(Error::Wait(_)))
        ));
    });
    assert_eq!(trace.writes, []);
    // The same await advances the retirement once it is admitted.
    let trace = record(Trace::default(), || {
        admit(|| {
            let mut future = pin!(transfer.await_irq());
            let _ = future
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()));
        });
    });
    assert!(trace.writes.contains(&(BASE + common::CHEN, 0x1010)));
    assert!(transfer.stage == Stage::Ack);
    io.stop(4, int::DMA_TFR_DONE);
    assert_eq!(transfer.poll(&mut io), Some(Ok(())));
}

#[test]
fn a_tx_fault_that_outlasts_the_deadline_is_recovering_with_its_fault_kept() {
    for drain in [0, 3] {
        with_running_tx(|mut tx| {
            let mut io = fake();
            io.refuse_stop = true;
            let mut ch = channel();
            let pool = pool::fake_pool::<1>();
            let mut lease = pool.lease(0, 36).unwrap();
            let mut transfer =
                ManuallyDrop::new(ch.start_tx(&mut io, &mut lease, &mut tx).unwrap());
            io.tx_drain = (drain != 0).then(|| queue(8, drain));
            io.regs
                .insert(channel_base(0) + ch::INTSTATUS, int::SRC_DEC_ERR);
            let end = Deadline::at(Instant::from_ticks(io.now + 40));
            let result = transfer.wait_accepted(&mut io, end);
            assert_tx_halted();
            let fault = Error::Bus(int::SRC_DEC_ERR);
            assert_eq!(transfer.raw.result, Some(Err(fault)));
            if drain == 0 {
                assert_eq!(result, Err(Error::Recovering));
                assert!(*transfer.fifo_held);
            } else {
                // A full FIFO needs several drain steps before the engine stops.
                assert_eq!(result, Err(fault));
                assert_eq!(transfer.tx_drain.pulls, 8);
            }
        });
    }
}

fn disable_requests(io: &Fake) -> usize {
    io.writes
        .iter()
        .filter(|write| **write == (BASE + common::CHEN, 0x100))
        .count()
}

#[test]
fn prefill_observes_tx_without_retiring_or_stopping() {
    // An RX transfer has no prefill (`tests/ui/pio_dma_rx_has_no_tx_controls.rs`).
    for (empty, expected) in [(false, Ok(())), (true, Err(Error::Timeout))] {
        let mut ch = channel();
        let mut io = fake();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        let mut held = false;
        let transfer = ch
            .start_pio(&mut io, &mut lease, &mut held, 8, endpoint(false, 0), None)
            .unwrap();
        let transfer = ManuallyDrop::new(transfer);
        io.fstat_override = Some(if empty { tx_empty(0) } else { 0 });
        let end = Deadline::at(Instant::from_ticks(io.now + 3));
        io.writes.clear();

        assert_eq!(transfer.prefill_accepted(&mut io, end), expected);
        assert!(io.writes.is_empty());
        assert_eq!(*transfer.raw.state, State::Active);
        assert!(*transfer.fifo_held);
    }
}

/// An RX transfer whose payload is done and whose request ACK has not completed.
fn with_ack(
    io: &mut Fake,
    tx: bool,
    run: impl FnOnce(&mut Fake, &mut Retiring<'_, Polling<1, PioRequests>>),
) -> (bool, bool) {
    io.accept_pio_request = false;
    let mut ch = channel();
    let pool = pool::fake_pool::<1>();
    let mut lease = pool.lease(0, 36).unwrap();
    let mut held = false;
    let transfer = ch
        .start_pio(io, &mut lease, &mut held, 8, endpoint(!tx, 0), None)
        .unwrap();
    let mut transfer = ManuallyDrop::new(transfer);
    io.stop(0, int::DMA_TFR_DONE);
    assert_eq!(transfer.poll(io), None);
    assert!(transfer.stage == Stage::Ack);
    io.writes.clear();
    run(io, &mut transfer);
    transfer.release_on_drop(io);
    let _ = transfer;
    (held, lease.is_quarantined())
}

#[test]
fn an_ack_fault_waits_for_the_engine_stop_and_then_quarantines() {
    let mut io = fake();
    io.refuse_stop = true;
    let held = with_ack(&mut io, false, |io, transfer| {
        io.regs
            .insert(channel_base(0) + ch::INTSTATUS, int::SRC_DEC_ERR);
        for _ in 0..3 {
            assert_eq!(transfer.poll(io), None);
        }
        assert_eq!(disable_requests(io), 1);
        assert!(transfer.stage == Stage::Ack);
        assert_eq!(
            transfer.cancel_once(io, Error::Cancelled),
            Err(Error::Recovering)
        );
        let end = Deadline::at(Instant::from_ticks(io.now + 5));
        assert_eq!(transfer.wait_accepted(io, end), Err(Error::Recovering));

        io.stop(0, int::CH_DISABLED);
        let quarantined = Error::Quarantined(int::SRC_DEC_ERR | int::CH_DISABLED);
        assert_eq!(transfer.poll(io), Some(Err(quarantined)));
        assert!(*transfer.raw.state == State::Idle && transfer.return_endpoints(io).is_err());
        // The engine's stop is proven. Nothing may restart it to fake a consumed request.
        let writes = io.writes.len();
        io.accept_pio_request = true;
        assert_eq!(transfer.poll(io), Some(Err(quarantined)));
        assert_eq!(transfer.cancel_once(io, Error::Cancelled), Err(quarantined));
        assert_eq!(io.writes.len(), writes);
        assert_eq!(transfer.raw.result, Some(Ok(())));
    });
    assert_eq!(held, (true, true));
}

#[test]
fn an_ack_fault_is_awaited_until_the_engine_stops() {
    let _slot = slot();
    let mut io = fake();
    io.accept_pio_request = false;
    io.refuse_stop = true;
    let mut ch = irq_channel::<1>();
    let pool = pool::fake_pool::<1>();
    let mut lease = pool.lease(0, 36).unwrap();
    let mut held = false;
    let transfer = ch
        .start_pio(&mut io, &mut lease, &mut held, 8, endpoint(true, 2), None)
        .unwrap();
    let mut transfer = ManuallyDrop::new(transfer);
    let mut waiting = Await::new(1);
    assert_eq!(waiting.poll(|| transfer.step(&mut io)), Poll::Pending);
    io.stop(1, int::DMA_TFR_DONE);
    isr(&mut io, 1).unwrap();
    assert_eq!(waiting.poll(|| transfer.step(&mut io)), Poll::Pending);
    io.regs
        .insert(channel_base(1) + ch::INTSTATUS, int::SRC_DEC_ERR);
    isr(&mut io, 1).unwrap();
    assert_eq!(waiting.poll(|| transfer.step(&mut io)), Poll::Pending);
    assert!(transfer.expects_irq() && transfer.return_endpoints(&mut io).is_err());
    waiting = Await::new(1);
    for _ in 0..10 {
        assert_eq!(waiting.poll(|| transfer.step(&mut io)), Poll::Pending);
    }
    assert_eq!(waiting.probes, 1);
    io.stop(1, int::CH_DISABLED);
    isr(&mut io, 1);
    assert_eq!(waiting.wakes(), 1);
    let quarantined = Error::Quarantined(int::SRC_DEC_ERR | int::CH_DISABLED);
    assert_eq!(
        waiting.poll(|| transfer.step(&mut io)),
        Poll::Ready(Err(quarantined))
    );
    assert!(!transfer.expects_irq());
    assert_eq!(transfer.step(&mut io), Some(Err(quarantined)));
    transfer.release_on_drop(&mut io);
    let _ = transfer;
    assert!(held && lease.is_quarantined());
}

#[test]
fn a_tx_ack_fault_halts_the_machine_before_its_engine_stops() {
    with_running_tx(|mut tx| {
        let mut io = fake();
        io.accept_pio_request = false;
        io.refuse_stop = true;
        let mut ch = channel();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        let mut transfer = ManuallyDrop::new(ch.start_tx(&mut io, &mut lease, &mut tx).unwrap());
        io.stop(0, int::DMA_TFR_DONE);
        assert_eq!(transfer.poll(&mut io), None);
        assert_ne!(crate::read(0xf000_0000) & 1, 0);
        io.regs
            .insert(channel_base(0) + ch::INTSTATUS, int::SRC_DEC_ERR);
        assert_eq!(transfer.poll(&mut io), None);
        assert_tx_halted();
    });
}

#[test]
fn a_wait_after_a_tx_cancel_is_not_a_plain_timeout() {
    with_running_tx(|mut tx| {
        let mut io = fake();
        io.accept_pio_request = false;
        let mut ch = channel();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        let mut transfer = ManuallyDrop::new(ch.start_tx(&mut io, &mut lease, &mut tx).unwrap());
        io.stop(0, int::DMA_TFR_DONE);
        assert_eq!(transfer.poll(&mut io), None);
        assert_eq!(
            transfer.cancel_once(&mut io, Error::Cancelled),
            Err(Error::Recovering)
        );
        assert_eq!(transfer.stop_ack(&mut io), Err(Error::Recovering));
        assert_eq!(*transfer.raw.state, State::Idle);
        // The payload itself succeeded, and the repeated ACK is running again.
        let end = Deadline::at(Instant::from_ticks(io.now + 10));
        assert_eq!(transfer.wait_accepted(&mut io, end), Err(Error::Recovering));
        assert_eq!(transfer.raw.result, Some(Ok(())));
        assert_eq!(*transfer.raw.state, State::Active);
        assert_tx_halted();
    });
}

#[test]
fn an_ack_fault_with_an_immediate_stop_is_never_a_success() {
    let mut io = fake();
    let held = with_ack(&mut io, false, |io, transfer| {
        io.stop(0, int::DMA_TFR_DONE | int::SRC_DEC_ERR);
        assert!(matches!(
            transfer.poll(io),
            Some(Err(Error::Quarantined(bits))) if bits & int::SRC_DEC_ERR != 0
        ));
    });
    assert_eq!(held, (true, true));
}

#[test]
fn a_fault_that_latches_before_the_ack_quarantines_the_request() {
    let mut io = fake();
    let mut ch = channel();
    let pool = pool::fake_pool::<1>();
    let mut lease = pool.lease(0, 36).unwrap();
    let mut held = false;
    let transfer = ch
        .start_pio(&mut io, &mut lease, &mut held, 8, endpoint(false, 0), None)
        .unwrap();
    let mut transfer = ManuallyDrop::new(transfer);
    let c = channel_base(0);
    io.regs.insert(c + ch::STATUS_H, 1);
    io.stop(0, int::DMA_TFR_DONE);
    assert_eq!(transfer.poll(&mut io), None);
    io.regs.insert(c + ch::STATUS_H, 0);
    io.regs.insert(c + ch::INTSTATUS, int::SRC_DEC_ERR);
    let quarantined = Error::Quarantined(int::SRC_DEC_ERR);
    assert_eq!(transfer.poll(&mut io), Some(Err(quarantined)));
    transfer.release_on_drop(&mut io);
    let _ = transfer;
    assert!(held && lease.is_quarantined());
}

#[test]
fn a_refused_ack_start_is_not_an_outcome() {
    with_running_tx(|mut tx| {
        let mut io = fake();
        let mut ch = channel();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        let mut transfer = ManuallyDrop::new(ch.start_tx(&mut io, &mut lease, &mut tx).unwrap());
        let c = channel_base(0);
        io.regs.insert(c + ch::STATUS_H, 1);
        io.stop(0, int::DMA_TFR_DONE);
        assert_eq!(transfer.poll(&mut io), None);
        io.regs.insert(c + ch::STATUS_H, 0);
        io.regs.insert(c + ch::INTSTATUS, int::CH_DISABLED);
        io.refuse_ack = true;
        assert_eq!(transfer.poll(&mut io), None);
        assert_ne!(crate::read(0xf000_0000) & 1, 0);
        io.refuse_ack = false;
        assert_eq!(transfer.poll(&mut io), Some(Ok(())));
        transfer.release_on_drop(&mut io);
        let _ = transfer;
        assert!(!ch.is_quarantined() && !lease.is_quarantined());
    });
}

#[test]
fn a_late_abort_quarantines_a_cancelled_or_faulted_pio_transfer() {
    for fault in [0, int::SRC_DEC_ERR] {
        let mut io = fake();
        io.refuse_stop = true;
        let mut ch = channel();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        let mut held = false;
        let transfer = ch
            .start_pio(&mut io, &mut lease, &mut held, 8, endpoint(true, 0), None)
            .unwrap();
        let mut transfer = ManuallyDrop::new(transfer);
        if fault == 0 {
            assert_eq!(
                transfer.cancel_once(&mut io, Error::Cancelled),
                Err(Error::Recovering)
            );
        } else {
            io.regs.insert(channel_base(0) + ch::INTSTATUS, fault);
            assert_eq!(transfer.poll(&mut io), None);
        }
        io.stop(0, int::CH_ABORTED);
        let quarantined = Error::Quarantined(fault | int::CH_ABORTED);
        for _ in 0..2 {
            assert_eq!(transfer.poll(&mut io), Some(Err(quarantined)));
            assert_eq!(
                transfer.cancel_once(&mut io, Error::Cancelled),
                Err(quarantined)
            );
        }
        transfer.release_on_drop(&mut io);
        let _ = transfer;
        assert!(held && lease.is_quarantined());
    }
}

#[test]
fn an_ack_fault_inside_its_acknowledge_is_not_retried() {
    let mut io = fake();
    let held = with_ack(&mut io, false, |io, transfer| {
        io.stop(0, int::DMA_TFR_DONE);
        io.status_before_clear = [int::SRC_DEC_ERR, int::CH_DISABLED].into();
        io.accept_pio_request = true;
        let results: std::vec::Vec<_> = (0..4).map(|_| transfer.poll(io)).collect();
        let enables = io
            .writes
            .iter()
            .filter(|write| **write == (BASE + common::CHEN, 0x101))
            .count();
        assert_eq!(enables, 0, "the ACK was repeated: {results:?}");
        let all = int::DMA_TFR_DONE | int::SRC_DEC_ERR | int::CH_DISABLED;
        assert_eq!(results.last(), Some(&Some(Err(Error::Quarantined(all)))));
    });
    assert_eq!(held, (true, true));
}

#[test]
fn cancel_until_applies_the_deadline_to_retirement_in_the_first_step() {
    use crate::test_mmio::{Trace, record};
    let mut results = std::vec::Vec::new();
    for tx in [false, true] {
        for disable_delay in [0, 20] {
            let mut io = fake();
            io.disable_delay = disable_delay;
            let mut ch = channel();
            let pool = pool::fake_pool::<1>();
            let mut lease = pool.lease(0, 36).unwrap();
            let mut held = false;
            let mut transfer = ManuallyDrop::new(
                ch.start_pio(&mut io, &mut lease, &mut held, 8, endpoint(!tx, 0), None)
                    .unwrap(),
            );
            let end = Deadline::at(Instant::from_ticks(io.now + 10));
            record(Trace::default(), || {
                let result = if tx {
                    transfer.cancel_tx(
                        &mut io,
                        || -> Result<(), timer::Error> { panic!("unexpected TX recheck") },
                        end,
                    )
                } else {
                    transfer.cancel_rx(&mut io, |_, _| panic!("unexpected RX wait"), end)
                };
                results.push((tx, disable_delay, result));
            });
            assert_eq!(disable_requests(&io), 1);
            assert!(transfer.stage == Stage::Retired);
            assert_eq!(transfer.poll(&mut io), Some(Err(Error::Cancelled)));
            assert_eq!(transfer.return_endpoints(&mut io), Ok(()));
        }
    }
    assert_eq!(
        results,
        [
            (false, 0, Ok(())),
            (false, 20, Err(Error::Recovering)),
            (true, 0, Ok(())),
            (true, 20, Err(Error::Recovering)),
        ]
    );
}

#[test]
fn pio_cancel_caps_a_far_deadline_before_testing_retirement() {
    use crate::test_mmio::{Trace, record};
    use rp1_rt::interrupt::Binding;

    let mut wait =
        unsafe { WaitTimer::__bind(timer::Alarm::<0>::new(), Binding::<_, 26, 0>::new()) };
    let mut outcomes = std::vec::Vec::new();
    for tx in [false, true] {
        let mut io = fake();
        let mut ch = channel();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        let mut held = false;
        let mut transfer = ManuallyDrop::new(
            ch.start_pio(&mut io, &mut lease, &mut held, 8, endpoint(!tx, 0), None)
                .unwrap(),
        );
        record(Trace::default(), || {
            let far = Deadline::at(Instant::from_ticks(u64::MAX));
            outcomes.push(transfer.cancel_until_with(&mut io, &mut wait, far));
        });
        assert_eq!(disable_requests(&io), 1);
        assert_eq!(transfer.poll(&mut io), Some(Err(Error::Cancelled)));
        assert_eq!(transfer.return_endpoints(&mut io), Ok(()));
    }
    assert_eq!(outcomes, [Ok(()), Ok(())]);
}

#[test]
fn a_cancel_that_crosses_its_deadline_stops_the_ack() {
    let mut io = fake();
    let held = with_ack(&mut io, false, |io, transfer| {
        use crate::test_mmio::{Trace, record};
        // The bench timer stands at 0, so this deadline passes during the first stop.
        record(Trace::default(), || {
            let end = Deadline::at(Instant::from_ticks(0));
            // A wait whose deadline has passed returns without a probe.
            let wait = |_: Deadline, _: StopProbe<'_>| Err(timer::Error::Timeout);
            assert_eq!(transfer.cancel_rx(io, wait, end), Err(Error::Recovering));
        });
        assert_eq!(disable_requests(io), 1);
        assert!(!enabled(io, 0) && *transfer.fifo_held);
    });
    assert_eq!(held, (true, true));
}

#[test]
fn a_cancel_whose_context_is_refused_stops_the_ack() {
    use crate::test_mmio::{Trace, record};
    use rp1_rt::interrupt::ContextError;
    for refused in [
        ContextError::Masked,
        ContextError::WrongContext,
        ContextError::IrqUnavailable,
    ] {
        let refused = timer::Error::from(refused);
        for tx in [false, true] {
            let mut io = fake();
            let held = with_ack(&mut io, tx, |io, transfer| {
                let limit = Deadline::at(Instant::from_ticks(io.now + 999));
                record(Trace::default(), || {
                    let result = if tx {
                        transfer.cancel_tx(io, || Err::<(), _>(refused), limit)
                    } else {
                        transfer.cancel_rx(io, |_, _| Err(refused), limit)
                    };
                    assert_eq!(result, Err(Error::Wait(refused)));
                });
                assert_eq!(disable_requests(io), 1);
                assert!(!enabled(io, 0) && *transfer.fifo_held);
                assert!(transfer.stage != Stage::Retired);
            });
            assert_eq!(held, (true, true));
        }
    }
}

#[test]
fn an_aborted_ack_stays_quarantined() {
    let mut io = fake();
    let held = with_ack(&mut io, false, |io, transfer| {
        io.stop(0, int::CH_ABORTED);
        assert_eq!(
            transfer.poll(io),
            Some(Err(Error::Quarantined(int::CH_ABORTED)))
        );
        assert_eq!(
            transfer.cancel_once(io, Error::Cancelled),
            Err(Error::Quarantined(int::CH_ABORTED))
        );
    });
    assert_eq!(held, (true, true));
}

#[test]
fn a_timed_cancel_stops_the_ack_engine_without_releasing_the_request() {
    let mut io = fake();
    let held = with_ack(&mut io, false, |io, transfer| {
        // One step only looks. A slow ACK is not cut short.
        assert_eq!(
            transfer.cancel_once(io, Error::Cancelled),
            Err(Error::Recovering)
        );
        assert_eq!(disable_requests(io), 0);
        let end = Deadline::at(Instant::from_ticks(io.now + 100));
        assert_eq!(
            transfer.finish_cancel_stopping_ack(io, end, Err(Error::Recovering)),
            Err(Error::Recovering)
        );
        assert_eq!(disable_requests(io), 1);
        assert!(*transfer.raw.state == State::Idle && !enabled(io, 0));
        assert!(transfer.return_endpoints(io).is_err() && *transfer.fifo_held);

        // The next attempt forces, masks and consumes one request again.
        io.accept_pio_request = true;
        io.writes.clear();
        assert_eq!(transfer.cancel_once(io, Error::Cancelled), Ok(()));
        assert_eq!(
            &io.writes[io.writes.len() - 4..io.writes.len() - 1],
            &[
                (0xf000_00e8, 0x8000_0000),
                (0xf000_00e8, 0),
                (BASE + common::CHEN, 0x101),
            ],
        );
        assert_eq!(transfer.poll(io), Some(Ok(())));
    });
    assert_eq!(held, (false, false));
}

#[test]
fn an_ack_that_completes_against_its_stop_proves_the_request() {
    let mut io = fake();
    io.refuse_stop = true;
    let held = with_ack(&mut io, false, |io, transfer| {
        assert_eq!(transfer.stop_ack(io), Err(Error::Recovering));
        assert_eq!(*transfer.raw.state, State::Stopping);
        io.stop(0, int::DMA_TFR_DONE | int::CH_DISABLED);
        assert_eq!(transfer.poll(io), Some(Ok(())));
    });
    assert_eq!(held, (false, false));
}

#[test]
fn dropping_a_transfer_stops_its_ack_engine_and_keeps_the_claims() {
    let mut io = fake();
    let held = with_ack(&mut io, false, |_, _| {});
    assert_eq!(disable_requests(&io), 1);
    assert!(!enabled(&mut io, 0));
    assert_eq!(held, (true, true));
}

#[test]
fn a_drop_lets_a_running_ack_finish_before_it_gives_up() {
    for (delay, retired) in [(1, true), (6, true), (100_000, false)] {
        let mut io = fake();
        io.ack_delay = delay;
        let mut ch = channel();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        let mut held = false;
        let transfer = ch
            .start_pio(&mut io, &mut lease, &mut held, 8, endpoint(true, 0), None)
            .unwrap();
        let mut transfer = ManuallyDrop::new(transfer);
        // The payload is done, and nobody has waited for it yet.
        io.stop(0, int::DMA_TFR_DONE);
        let (writes, start) = (io.writes.len(), io.now);
        transfer.release_on_drop(&mut io);
        let _ = transfer;
        assert_eq!(!held && !lease.is_quarantined(), retired, "delay {delay}");
        let disabled = io.writes[writes..].contains(&(BASE + common::CHEN, 0x100));
        assert_eq!(disabled, !retired);
        assert!(io.now - start < 100);
    }
}

#[test]
fn the_same_status_from_a_second_ack_is_new_evidence() {
    let _slot = slot();
    let mut io = fake();
    io.accept_pio_request = false;
    let mut ch = irq_channel::<2>();
    let pool = pool::fake_pool::<1>();
    let mut lease = pool.lease(0, 36).unwrap();
    let mut held = false;
    let transfer = ch
        .start_pio(&mut io, &mut lease, &mut held, 8, endpoint(true, 1), None)
        .unwrap();
    let mut transfer = ManuallyDrop::new(transfer);
    let mut waiting = Await::new(2);
    assert_eq!(waiting.poll(|| transfer.step(&mut io)), Poll::Pending);
    io.stop(2, int::DMA_TFR_DONE);
    isr(&mut io, 2).unwrap();
    assert_eq!(waiting.poll(|| transfer.step(&mut io)), Poll::Pending);
    for _ in 0..3 {
        // Something else stops the ACK, and the probe repeats it.
        let (wakes, probes) = (waiting.wakes(), waiting.probes);
        io.stop(2, int::CH_DISABLED);
        isr(&mut io, 2).unwrap();
        assert_eq!(waiting.wakes(), wakes + 1);
        assert_eq!(waiting.poll(|| transfer.step(&mut io)), Poll::Pending);
        assert_eq!(waiting.probes, probes + 1, "woken without a probe");
        assert!(enabled(&mut io, 2));
    }
    io.stop(2, int::DMA_TFR_DONE);
    isr(&mut io, 2).unwrap();
    assert_eq!(waiting.poll(|| transfer.step(&mut io)), Poll::Ready(Ok(())));
    transfer.release_on_drop(&mut io);
    let _ = transfer;
    assert!(!held);
}

#[test]
fn rx_polling_timeout_keeps_the_request_open_until_cancelled() {
    let mut io = fake();
    io.disable_status = DisableStatus::Late;
    let mut ch = channel();
    let pool = pool::fake_pool::<1>();
    let mut lease = pool.lease(0, 36).unwrap();
    let mut held = false;
    let transfer = ch
        .start_pio(&mut io, &mut lease, &mut held, 8, endpoint(true, 1), None)
        .unwrap();
    let mut transfer = ManuallyDrop::new(transfer);
    let before = io.writes.len();
    for _ in 0..2 {
        let deadline = Deadline::at(Instant::from_ticks(io.now + 8));
        assert_eq!(
            transfer.wait_accepted(&mut io, deadline),
            Err(Error::Timeout)
        );
    }
    assert_eq!(io.writes.len(), before);
    assert_eq!(
        transfer.cancel_once(&mut io, Error::Cancelled),
        Err(Error::Recovering)
    );
    assert_eq!(io.writes[before], (0xf000_0108, 0));
    assert!(io.writes[before + 1..].contains(&(BASE + common::CHEN, 0x100)));
    assert_eq!(transfer.poll(&mut io), None);
    io.deliver_disable(0);
    io.stop(0, int::DMA_TFR_DONE);
    assert_eq!(transfer.poll(&mut io), Some(Err(Error::Cancelled)));
    transfer.release_on_drop(&mut io);
    let _ = transfer;
    assert!(!held && !lease.is_quarantined());
}

#[test]
fn tx_polling_timeout_leaves_the_waveform_running() {
    with_running_tx(|mut tx| {
        let mut io = fake();
        let mut ch = channel();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        let mut transfer = ManuallyDrop::new(ch.start_tx(&mut io, &mut lease, &mut tx).unwrap());
        let before = io.writes.len();
        let end = Deadline::at(Instant::from_ticks(io.now + 10));
        assert_eq!(transfer.wait_accepted(&mut io, end), Err(Error::Timeout));
        assert_eq!(io.writes.len(), before);
        assert_ne!(crate::read(0xf000_0000) & 1, 0);
        assert!(!transfer.halted && *transfer.fifo_held);

        io.stop(0, int::DMA_TFR_DONE);
        let end = Deadline::at(Instant::from_ticks(io.now + 10));
        assert_eq!(transfer.wait_accepted(&mut io, end), Ok(()));
        assert_ne!(crate::read(0xf000_0000) & 1, 0);
        transfer.release_on_drop(&mut io);
        let _ = transfer;
        assert!(!ch.is_quarantined() && !lease.is_quarantined());
    });
}

#[test]
fn late_stop_proof_and_forget_do_not_release_claims() {
    for drop_late in [false, true] {
        let mut io = fake();
        io.disable_delay = 1_000;
        let mut ch = channel();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        let mut held = false;
        let mut transfer = ch
            .start_pio(&mut io, &mut lease, &mut held, 8, endpoint(true, 0), None)
            .unwrap();
        if drop_late {
            transfer.release_on_drop(&mut io);
            assert_eq!(transfer.raw.terminal_status, int::CH_DISABLED);
        }
        forget(transfer);
        assert!(held && lease.is_quarantined() && lease.as_slice().is_empty());
        assert_eq!(ch.recover(&mut io), Err(Error::Recovering));
        assert_eq!(reg(&io, 0xf000_00e8), 0);
        assert!(held && lease.is_quarantined());
        drop(lease);
        assert!(matches!(pool.lease(0, 36), Err(Error::Busy)));
    }
}

#[test]
fn unproven_tx_stop_halts_outputs_and_retains_the_machine() {
    for path in ["cancel", "drop", "bus", "abort"] {
        with_running_tx(|mut tx| {
            let mut io = fake();
            io.refuse_stop = true;
            let mut ch = channel();
            let pool = pool::fake_pool::<1>();
            let mut lease = pool.lease(0, 36).unwrap();
            let mut transfer =
                ManuallyDrop::new(ch.start_tx(&mut io, &mut lease, &mut tx).unwrap());
            assert_eq!(transfer.poll(&mut io), None);
            assert_ne!(crate::read(0xf000_0000) & 1, 0);
            io.tx_stop_watch = Some((0, 12));
            match path {
                "cancel" => assert_eq!(
                    transfer.cancel_once(&mut io, Error::Cancelled),
                    Err(Error::Recovering)
                ),
                "bus" => {
                    io.regs
                        .insert(channel_base(0) + ch::INTSTATUS, int::ALL_ERR);
                    assert_eq!(transfer.poll(&mut io), None);
                }
                "abort" => {
                    io.stop(0, int::CH_ABORTED);
                    assert_eq!(
                        transfer.poll(&mut io),
                        Some(Err(Error::Quarantined(int::CH_ABORTED)))
                    );
                }
                "drop" => {}
                _ => unreachable!(),
            }
            if path != "drop" {
                assert_tx_halted();
            }
            transfer.release_on_drop(&mut io);
            let _ = transfer;

            assert_tx_halted();
            if path != "abort" {
                assert!(super::super::enabled(&mut io, 0));
            }
            assert!(ch.is_quarantined());
            assert!(lease.is_quarantined());
            assert!(tx.try_cpu().is_none());
            assert!(tx.try_into_inner().is_err());
        });
    }
}

#[test]
fn tx_cancel_drains_with_dreq_and_retires_the_request_before_reuse() {
    with_running_tx(|mut tx| {
        let mut io = fake();
        let mut ch = channel();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        let mut transfer = ManuallyDrop::new(ch.start_tx(&mut io, &mut lease, &mut tx).unwrap());
        io.tx_stop_watch = Some((0, 12));
        io.tx_drain = Some(queue(8, 12));
        io.regs.insert(sm_reg(0, 8), 1 << 17);
        io.regs.insert(sm_reg(0, PINCTRL), (1 << 29) | (12 << 10));
        assert_eq!(
            transfer.cancel_once(&mut io, Error::Cancelled),
            Err(Error::Recovering)
        );
        assert_eq!(io.tx_drain.as_ref().unwrap().behind, 12);
        assert_eq!(io.read(sm_reg(0, 0x18)), 0);
        let deadline = Deadline::at(Instant::from_ticks(io.now + 100));
        assert_eq!(transfer.settle_until(&mut io, deadline, true), Ok(()));
        assert!(io.tx_drain.is_none());
        assert_eq!(io.read(sm_reg(0, 8)), 1 << 17);
        assert_eq!(io.read(sm_reg(0, PINCTRL)), (1 << 29) | (12 << 10));
        assert_eq!(
            transfer.tx_drain,
            TxDrain {
                reopens: 1,
                pulls: 16
            }
        );
        assert_eq!(transfer.raw.terminal_status, int::CH_DISABLED);
        assert_eq!(transfer.poll(&mut io), Some(Err(Error::Cancelled)));
        let c = channel_base(0);
        assert_eq!(reg(&io, c + ch::SAR), reg(&io, c + ch::DAR));
        transfer.release_on_drop(&mut io);
        let _ = transfer;
        assert!(tx.try_cpu().is_some());
        assert!(!ch.is_quarantined() && !lease.is_quarantined());
        assert_tx_halted();
    });
}

#[test]
fn elapsed_tx_cancel_does_not_pull_another_fifo_batch() {
    with_running_tx(|mut tx| {
        let mut io = fake();
        let mut ch = channel();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        let mut transfer = ManuallyDrop::new(ch.start_tx(&mut io, &mut lease, &mut tx).unwrap());
        io.tx_drain = Some(queue(8, 32));
        let end = Deadline::at(Instant::from_ticks(io.now));

        assert_eq!(
            transfer.cancel_tx(&mut io, || Ok(()), end),
            Err(Error::Recovering)
        );
        assert_eq!(transfer.tx_drain.pulls, 8);
        assert!(matches!(transfer.stage, Stage::Payload));
        assert_tx_halted();
    });
}

#[test]
fn tx_terminal_with_data_left_cannot_retire_the_endpoint() {
    with_running_tx(|mut tx| {
        let mut io = fake();
        let mut ch = channel();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        let mut transfer = ManuallyDrop::new(ch.start_tx(&mut io, &mut lease, &mut tx).unwrap());
        io.regs.insert(channel_base(0) + ch::STATUS_H, 1);
        assert_eq!(
            transfer.cancel_once(&mut io, Error::Cancelled),
            Err(Error::Recovering)
        );
        transfer.release_on_drop(&mut io);
        let _ = transfer;
        assert!(tx.try_cpu().is_none());
        assert!(ch.is_quarantined() && lease.is_quarantined());
        assert_tx_halted();
    });
}

#[test]
fn reclaim_normal_tx_leaves_a_running_sm_and_queued_words() {
    with_running_tx(|mut tx| {
        let mut io = fake();
        let mut ch = channel();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        let mut transfer = ManuallyDrop::new(ch.start_tx(&mut io, &mut lease, &mut tx).unwrap());
        io.tx_fifo = Some([1, 2].into());
        io.regs.insert(CTRL, 1);
        io.stop(0, int::DMA_TFR_DONE);

        assert_eq!(transfer.poll(&mut io), Some(Ok(())));
        assert_eq!(transfer.return_endpoints(&mut io), Ok(()));
        assert_eq!(io.read(CTRL) & 1, 1);
        assert_eq!(io.tx_fifo.as_ref().unwrap().len(), 2);
        assert!(tx.try_cpu().is_some());
        assert!(!lease.is_quarantined());
    });
}

#[test]
fn reclaim_cancelled_tx_discards_fifo_and_shift_state_even_if_done_won() {
    for payload_done in [false, true] {
        with_running_tx(|mut tx| {
            let mut io = fake();
            let mut ch = channel();
            let pool = pool::fake_pool::<1>();
            let mut lease = pool.lease(0, 36).unwrap();
            let mut transfer =
                ManuallyDrop::new(ch.start_tx(&mut io, &mut lease, &mut tx).unwrap());
            io.tx_fifo = Some((1..=8).collect());
            io.tx_osr = 9;
            io.tx_isr = 10;
            io.regs.insert(sm_reg(0, SHIFTCTRL), AUTOPULL);
            io.regs.insert(sm_reg(0, PINCTRL), 1 << 29);
            io.regs.insert(CTRL, 1 << 1);
            let outcome = if payload_done {
                io.stop(0, int::DMA_TFR_DONE);
                Ok(())
            } else {
                Err(Error::Cancelled)
            };
            assert_eq!(transfer.cancel_once(&mut io, Error::Cancelled), Ok(()));
            assert_tx_halted();
            assert_eq!(transfer.poll(&mut io), Some(outcome));
            assert_eq!(io.tx_fifo.as_ref().unwrap().len(), 8);
            assert_eq!(transfer.return_endpoints(&mut io), Ok(()));
            assert!(io.tx_fifo.as_ref().unwrap().is_empty());
            assert_eq!((io.tx_osr, io.tx_isr), (0, 0));
            assert_eq!(io.read(CTRL), 1 << 1);
            assert_eq!(io.read(sm_reg(0, SHIFTCTRL)), AUTOPULL);
            assert_eq!(io.read(sm_reg(0, PINCTRL)), 1 << 29);
            assert!(!tx.is_quarantined() && !ch.is_quarantined() && !lease.is_quarantined());
            let (stopped, _) = tx.try_into_inner().ok().unwrap();
            let (mut stopped, error) = stopped.start().err().unwrap().into_parts();
            assert_eq!(error, crate::Error::Precondition);
            stopped.restart();
            assert!(stopped.start().is_ok());
        });
    }
}

fn queue(capacity: u32, behind: u32) -> TxQueue {
    TxQueue {
        capacity,
        level: capacity,
        behind,
        fast: false,
    }
}

#[test]
fn a_full_tx_fifo_drains_in_a_few_bounded_steps() {
    with_running_tx(|mut tx| {
        let mut io = fake();
        let mut ch = channel();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        let mut transfer = ManuallyDrop::new(ch.start_tx(&mut io, &mut lease, &mut tx).unwrap());
        io.tx_drain = Some(queue(8, 32));
        let mut steps = 0;
        loop {
            let (reads, writes) = (io.reads, io.writes.len());
            let pulls = transfer.tx_drain.pulls;
            let result = transfer.cancel_once(&mut io, Error::Cancelled);
            steps += 1;
            assert!(transfer.tx_drain.pulls - pulls <= 8);
            let (reads, writes) = (io.reads - reads, io.writes.len() - writes);
            assert!(
                reads <= 30 && writes <= 20,
                "{reads} reads, {writes} writes"
            );
            match result {
                Err(Error::Recovering) => assert!(steps <= 6, "{:?}", transfer.tx_drain),
                result => break assert_eq!(result, Ok(())),
            }
        }
        assert_eq!(transfer.tx_drain.pulls, 32);
        transfer.release_on_drop(&mut io);
        let _ = transfer;
    });
}

#[test]
fn a_drain_step_ends_at_the_capacity_an_empty_fifo_or_a_stopped_channel() {
    let pulls = |io: &mut Fake, capacity| {
        let mut drain = TxDrain::default();
        endpoint(false, 0).make_tx_room(io, 0, capacity, &mut drain);
        drain.pulls
    };
    for capacity in [8, 16] {
        for fast in [false, true] {
            let mut io = fake();
            io.regs.insert(BASE + common::CHEN, 1);
            io.tx_drain = Some(TxQueue {
                fast,
                ..queue(capacity, 100)
            });
            io.tx_disable_requested = true;
            assert_eq!(pulls(&mut io, capacity as u8), capacity as u16);
        }

        // The program's words are gone before the capacity is reached.
        let mut io = fake();
        io.regs.insert(BASE + common::CHEN, 1);
        io.tx_drain = Some(TxQueue {
            level: 3,
            capacity: 3,
            behind: 0,
            fast: false,
        });
        io.tx_disable_requested = true;
        io.regs.insert(0xf000_00e4, 1 << 31);
        assert_eq!(pulls(&mut io, capacity as u8), 3);

        // A channel that has stopped needs no more room.
        let mut io = fake();
        io.tx_drain = Some(queue(capacity, 100));
        io.tx_disable_requested = true;
        assert_eq!(pulls(&mut io, capacity as u8), 1);
        // A FIFO with room is left to the DMA.
        io.tx_drain.as_mut().unwrap().level = 1;
        io.regs.insert(BASE + common::CHEN, 1);
        assert_eq!(pulls(&mut io, capacity as u8), 0);
    }
}

#[test]
fn refuses_to_inject_while_the_sm_is_enabled() {
    let mut io = fake();
    let endpoint = endpoint(false, 0);
    io.regs.insert(CTRL, 1);
    io.regs.insert(FSTAT, 1 << 16);
    let mut drain = TxDrain::default();
    endpoint.make_tx_room(&mut io, 0, 8, &mut drain);
    assert!(io.writes.is_empty());
    assert_eq!(drain, TxDrain::default());
}

#[test]
fn forgotten_tx_cannot_be_cancelled_through_the_channel_or_restarted() {
    with_running_tx(|mut tx| {
        let mut io = fake();
        let mut ch = channel();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        forget(ch.start_tx(&mut io, &mut lease, &mut tx).unwrap());

        let before = io.writes.len();
        assert!(ch.is_quarantined());
        assert_eq!(ch.recover(&mut io), Err(Error::Recovering));
        assert_eq!(ch.acknowledge_abort(&mut io), Err(Error::Recovering));
        assert_eq!(io.writes.len(), before);
        assert_ne!(crate::read(0xf000_0000) & 1, 0);
        tx.stop();
        assert_tx_halted();
        assert!(tx.try_into_inner().is_err());
    });
}

#[test]
fn proven_tx_completion_allows_machine_reclamation() {
    with_running_tx(|mut tx| {
        let mut io = fake();
        let mut ch = channel();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        let mut transfer = ManuallyDrop::new(ch.start_tx(&mut io, &mut lease, &mut tx).unwrap());
        io.stop(0, int::DMA_TFR_DONE);
        let end = Deadline::at(Instant::from_ticks(io.now + 10));
        assert_eq!(transfer.wait_accepted(&mut io, end), Ok(()));
        transfer.release_on_drop(&mut io);
        let _ = transfer;

        assert_ne!(crate::read(0xf000_0000) & 1, 0);
        assert!(!ch.is_quarantined() && !lease.is_quarantined());
        let (mut stopped, _) = tx.try_into_inner().ok().unwrap();
        assert_tx_halted();
        stopped.restart();
        let running = stopped.start().unwrap();
        assert_ne!(crate::read(0xf000_0000) & 1, 0);
        drop(running);
    });
}

#[test]
fn tx_ack_timeout_leaves_the_machine_running_until_drop() {
    with_running_tx(|mut tx| {
        let mut io = fake();
        let mut ch = channel();
        let pool = pool::fake_pool::<1>();
        let mut lease = pool.lease(0, 36).unwrap();
        let mut transfer = ManuallyDrop::new(ch.start_tx(&mut io, &mut lease, &mut tx).unwrap());
        io.stop(0, int::DMA_TFR_DONE);
        io.accept_pio_request = false;
        io.refuse_stop = true;
        let end = Deadline::at(Instant::from_ticks(io.now + 10));
        assert_eq!(transfer.wait_accepted(&mut io, end), Err(Error::Timeout));
        assert_ne!(crate::read(0xf000_0000) & 1, 0);
        transfer.release_on_drop(&mut io);
        let _ = transfer;

        assert_tx_halted();
        assert!(ch.is_quarantined());
        assert!(lease.is_quarantined());
        assert!(tx.try_into_inner().is_err());
    });
}

fn assert_tx_halted() {
    assert_eq!(crate::read(0xf000_0000) & 1, 0);
    assert_ne!(crate::read(crate::gpio::pad(12)) & (1 << 7), 0);
}

fn with_running_tx(run: impl FnOnce(PioTx<'_, '_, 0>)) {
    use crate::{
        clocks::Clocks,
        gpio::PadConfig,
        pio::{InitialOutput, PIOBuilder, PIOExt, Pins, PioParts, PioPin, UninitStateMachine},
        test_mmio::{Trace, record},
    };
    let mut trace = Trace::default();
    trace.registers.extend([
        (0x4001_8018, 1),       // CLK_SYS_DIV_INT
        (0x4001_8020, 1),       // CLK_SYS_SEL: XOSC
        (0x4001_4018, 1 << 27), // RESET_DONE
    ]);
    record(trace, || {
        let clocks = Clocks::for_test(50_000_000, 50_000_000);
        let parts = unsafe { PioParts::<1, _>::__new(UninitStateMachine::<0>::__new()) };
        let (pio, token) = parts.split_wait(&clocks).unwrap();
        let program = pio
            .install(&::pio::pio_asm!("set pins, 1").program)
            .unwrap();
        let pin = unsafe { PioPin::<12>::__new() };
        let (sm, _, tx) = PIOBuilder::from_installed_program(&program)
            .set_pins(12, 1)
            .pins(Pins::new().output(pin, PadConfig::OUTPUT_DEFAULT, InitialOutput::Low))
            .build(token)
            .unwrap();
        run(tx.into_dma(sm.start().unwrap()));
    });
}

#[test]
fn prefills_are_checked_before_any_group_member_is_enabled() {
    use crate::{
        clocks::Clocks,
        pio::{PIOBuilder, PIOExt, PioParts, UninitStateMachine},
        test_mmio::{Trace, record},
    };
    let mut trace = Trace::default();
    trace
        .registers
        .extend([(0x4001_8018, 1), (0x4001_8020, 1), (0x4001_4018, 1 << 27)]);
    record(trace, || {
        let clocks = Clocks::for_test(50_000_000, 50_000_000);
        let parts = unsafe {
            PioParts::<3, _>::__new((
                UninitStateMachine::<0>::__new(),
                UninitStateMachine::<1>::__new(),
            ))
        };
        let (pio, (a, b)) = parts.split_wait(&clocks).unwrap();
        let program = pio.install(&::pio::pio_asm!("pull block").program).unwrap();
        let (a, _, atx) = PIOBuilder::from_installed_program(&program)
            .build(a)
            .unwrap();
        let (b, _, btx) = PIOBuilder::from_installed_program(&program)
            .build(b)
            .unwrap();
        let (mut a, mut b) = (atx.into_dma(a), btx.into_dma(b));
        let (mut ch0, mut ch1) = (
            channel(),
            Channel::<1, Polling<1, PioRequests>> {
                state: State::Idle,
                gate: PioRequests::new(),
                _local: PhantomData,
            },
        );
        let pool = pool::fake_pool::<2>();
        let mut lease0 = pool.lease(0, 4).unwrap();
        let mut lease1 = pool.lease(1, 4).unwrap();
        let mut io = fake();
        let mut ta = ManuallyDrop::new(PioTxTransfer {
            transfer: PioTransfer {
                inner: ch0.start_tx(&mut io, &mut lease0, &mut a).unwrap(),
            },
        });
        let mut tb = ManuallyDrop::new(PioTxTransfer {
            transfer: PioTransfer {
                inner: ch1.start_tx(&mut io, &mut lease1, &mut b).unwrap(),
            },
        });
        io.fstat_override = Some(tx_empty(1));
        let before = io.writes.len();
        assert_eq!(
            PioTxTransfer::sync_start_with(&mut io, &mut [&mut ta, &mut tb]),
            Err(TxStartError::Empty)
        );
        assert_eq!(io.writes.len(), before);
        io.fstat_override = Some(0);
        let c1 = channel_base(1) + ch::INTSTATUS;
        io.regs.insert(c1, int::CH_ABORTED);
        assert_eq!(
            PioTxTransfer::sync_start_with(&mut io, &mut [&mut ta, &mut tb]),
            Err(TxStartError::Quarantined)
        );
        io.regs.insert(c1, int::CH_DISABLED);
        assert_eq!(
            PioTxTransfer::sync_start_with(&mut io, &mut [&mut ta, &mut tb]),
            Err(TxStartError::Stopping)
        );
        assert_eq!(io.writes.len(), before);
        io.regs.insert(c1, 0);
        // A short payload can finish before the start. The claim and queued data remain.
        io.stop(0, int::DMA_TFR_DONE);
        assert_eq!(ta.transfer.inner.poll(&mut io), Some(Ok(())));
        io.regs.insert(CTRL, 4);
        let before = io.writes.len();
        assert_eq!(
            PioTxTransfer::sync_start_with(&mut io, &mut [&mut ta, &mut tb]),
            Ok(())
        );
        assert_eq!(&io.writes[before..], &[(CTRL, 0x307)]);
        assert!(matches!(
            ta.transfer.inner.check_start(&mut io),
            Err(TxStartError::AlreadyRunning)
        ));
        assert!(matches!(
            tb.transfer.inner.check_start(&mut io),
            Err(TxStartError::AlreadyRunning)
        ));
    });
}
