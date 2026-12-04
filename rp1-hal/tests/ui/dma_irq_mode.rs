use rp1_hal::{
    dma::{Channel, Irq, RawTransfer},
    timer::Deadline,
};

fn wrong_core(channel: Channel<0, Irq<1>>) -> Channel<0, Irq<0>> {
    channel
}

fn polling_irq(transfer: &mut RawTransfer<'_, Irq<0>>, end: Deadline) {
    let _ = transfer.wait_polling(end);
}

fn main() {}
