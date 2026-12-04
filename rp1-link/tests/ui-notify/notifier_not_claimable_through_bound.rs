// Safe code cannot make a notifier through a bound on the public traits either.
use rp1_link::notify::{TicketDoorbell, TicketIrq, Notify, Wake};
fn claim_notify<N: Notify>() -> N {
    N::claim()
}
fn claim_wake<W: Wake>() -> W {
    W::claim()
}
fn main() {
    let _: TicketIrq = claim_notify();
    let _: TicketDoorbell<27, 1> = claim_wake();
}
