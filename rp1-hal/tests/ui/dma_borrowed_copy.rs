use rp1_hal::{dma::{Channel, Polling}, timer::Deadline};

fn borrowed(channel: &mut Channel<2, Polling<1>>, src: &mut [u8], dst: &mut [u8], end: Deadline) {
    let _ = channel.polling().copy_until(src, dst, end);
}

fn main() {}
