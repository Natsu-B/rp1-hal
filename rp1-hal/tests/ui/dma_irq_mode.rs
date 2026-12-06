use rp1_hal::{
    dma::{Channel, Irq, Lease, Polling, RawTransfer},
    timer::{Deadline, WaitTimer},
};

fn wrong_core(channel: Channel<0, Irq<1>>) -> Channel<0, Irq<0>> {
    channel
}

// Completion polling needs IRQ40 not owned by the dispatcher.
fn polling_irq(transfer: &mut RawTransfer<'_, Irq<0>>, end: Deadline) {
    let _ = transfer.polling().wait_until(end);
}

// An IRQ wait needs IRQ40 delivery.
fn blocking_polled(transfer: &mut RawTransfer<'_, Polling<0>>, timer: &mut WaitTimer, end: Deadline) {
    let _ = transfer.blocking(timer).wait_until(end);
}

// A whole polled copy needs a polled channel.
fn copy_irq(channel: &mut Channel<0, Irq<0>>, src: &mut Lease<'_>, dst: &mut Lease<'_>, end: Deadline) {
    let _ = channel.polling().copy_until(src, dst, end);
}

fn main() {}
