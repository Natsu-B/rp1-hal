use rp1_hal::dma::{Channel, Lease, Polled};

fn in_flight(channel: &mut Channel<2, Polled<1>>, mut source: Lease<'_>, mut destination: Lease<'_>) {
    let transfer = channel.try_start(&mut source, &mut destination).unwrap();
    destination.as_mut_slice()[0] = 0;
    drop(transfer);
}

fn main() {}
