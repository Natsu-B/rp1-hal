// Safe code cannot use a notifier on a raw ring through a bound on the public traits.
use rp1_link::notify::{Notify, Wake};
use rp1_proto::{Message, shm};
fn wake<N: Notify, T: Message>(notify: N, ring: &mut shm::RingTx<T>) {
    let _ = notify.wake(ring);
}
fn opened<W: Wake, T: Message>(wake: W, ring: &mut shm::RingRx<T>) {
    wake.opened(ring)
}
fn drain<W: Wake, T: Message>(wake: W, ring: &mut shm::RingRx<T>) {
    let _ = wake.try_drain(ring, 1, |_| Ok(()));
}
fn main() {}
