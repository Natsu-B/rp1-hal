use rp1_hal::{
    dma::{Channel, Lease, PioFifo, PioRequests, PioTx, Polling},
    pio::{Running, Rx, StateMachine, Stopped, SyncStart, Tx},
};

fn wrong_direction(ch: &mut Channel<0, Polling<1, PioRequests>>, data: &mut Lease<'_>, rx: &mut PioFifo<Rx<0>>) {
    let _ = ch.try_start_to_pio(data, rx);
}

fn channel_borrow(
    ch: &mut Channel<0, Polling<1, PioRequests>>,
    a: &mut Lease<'_>,
    b: &mut Lease<'_>,
    tx: &mut PioTx<'_, '_, 0>,
    rx: &mut PioFifo<Rx<0>>,
) {
    let transfer = ch.try_start_to_pio(a, tx).unwrap();
    let _ = ch.try_start_from_pio(rx, b);
    drop(transfer);
}

fn fifo_borrow(
    a: &mut Channel<0, Polling<1, PioRequests>>,
    b: &mut Channel<1, Polling<1, PioRequests>>,
    src: &mut Lease<'_>,
    other: &mut Lease<'_>,
    tx: &mut PioTx<'_, '_, 0>,
) {
    let transfer = a.try_start_to_pio(src, tx).unwrap();
    let _ = b.try_start_to_pio(other, tx);
    drop(transfer);
}

fn lease_during_transfer(ch: &mut Channel<0, Polling<1, PioRequests>>, mut dst: Lease<'_>, mut rx: PioFifo<Rx<0>>) {
    let transfer = ch.try_start_from_pio(&mut rx, &mut dst).unwrap();
    let _ = dst.as_mut_slice();
    drop(dst);
    drop(transfer);
}

fn fifo_during_transfer(ch: &mut Channel<0, Polling<1, PioRequests>>, mut src: Lease<'_>, mut tx: PioTx<'_, '_, 0>) {
    let transfer = ch.try_start_to_pio(&mut src, &mut tx).unwrap();
    let _ = tx.try_cpu();
    drop(transfer);
}

fn sm_during_transfer(
    ch: &mut Channel<0, Polling<1, PioRequests>>,
    mut dst: Lease<'_>,
    mut rx: PioFifo<Rx<0>>,
    tx: Tx<0>,
    sm: StateMachine<'_, '_, 0, Stopped>,
) {
    let transfer = ch.try_start_from_pio(&mut rx, &mut dst).unwrap();
    let _ = sm.uninit(rx.try_into_inner().ok().unwrap(), tx);
    drop(transfer);
}

fn mismatched_tx_machine(tx: Tx<0>, sm: StateMachine<'_, '_, 1, Running>) {
    let _ = tx.into_dma(sm);
}

fn restart_after_tx_reservation(mut sm: StateMachine<'_, '_, 0, Stopped>, tx: Tx<0>) {
    let endpoint = tx.into_dma(sm);
    sm.restart();
    drop(endpoint);
}

fn start_after_tx_reservation(sm: StateMachine<'_, '_, 0, Stopped>, tx: Tx<0>) {
    let endpoint = tx.into_dma(sm);
    let _ = sm.start();
    drop(endpoint);
}

fn sync_start_after_tx_reservation(tx: PioTx<'_, '_, 0>, sm: StateMachine<'_, '_, 1, Stopped>) {
    let _ = (tx, sm).sync_start();
}

fn stop_after_tx_reservation(sm: StateMachine<'_, '_, 0, Running>, tx: Tx<0>) {
    let endpoint = tx.into_dma(sm);
    let _ = sm.stop();
    drop(endpoint);
}

fn extract_during_tx(
    ch: &mut Channel<0, Polling<1, PioRequests>>,
    src: &mut Lease<'_>,
    mut tx: PioTx<'_, '_, 0>,
) {
    let transfer = ch.try_start_to_pio(src, &mut tx).unwrap();
    let _ = tx.try_into_inner();
    drop(transfer);
}

fn recovered_tx_is_stopped<'p, 'io>(tx: PioTx<'p, 'io, 0>) -> StateMachine<'p, 'io, 0, Running> {
    tx.try_into_inner().ok().unwrap().0
}

fn main() {}
