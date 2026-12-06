use rp1_hal::{dma::{Channel, Polled}, timer::Deadline};

fn borrowed(channel: &mut Channel<2, Polled<1>>, src: &mut [u8], dst: &mut [u8], end: Deadline) {
    let _ = channel.polling().copy_until(src, dst, end);
}

fn main() {}
