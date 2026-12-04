// The token that the notifier methods take cannot be named or built outside rp1-link.
use rp1_link::notify::{TicketIrq, Notify};
fn claim<N: Notify>(_notify: N) {
    let _ = rp1_link::notify::sealed::Token(());
}
fn main() {
    let _: fn(TicketIrq) = claim;
}
