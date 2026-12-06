use rp1_hal::{
    dma::{Channel, Lease, PioFifo, PioRequests, PioTransfer, Polling},
    pio::Rx,
    timer::Deadline,
};

// An RX transfer has no TX SM to prefill, start or measure.
fn rx_controls(
    ch: &mut Channel<0, Polling<1, PioRequests>>,
    rx: &mut PioFifo<Rx<0>>,
    dst: &mut Lease<'_>,
    end: Deadline,
) {
    let mut transfer = ch.try_start_from_pio(rx, dst).unwrap();
    let _ = transfer.prefill_polling(end);
    let _ = transfer.start_sm();
    let _ = transfer.tx_fifo_level();
    let _ = PioTransfer::start_sms_together(&mut [&mut transfer]);
}

fn main() {}
