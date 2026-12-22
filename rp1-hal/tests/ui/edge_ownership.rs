use rp1_hal::gpio::{Edge, EdgeCell, Input, Pin, PinIrq};
use rp1_rt::interrupt::{Bank0Irq, Binding};

static CELL: EdgeCell<23, 1> = EdgeCell::new();
type Bank = Binding<Bank0Irq, 0, 1>;

fn wrong_pin(p: Pin<22, Input>, irq: PinIrq<23, 1>, bank: &Bank) {
    let _ = CELL.start(p, irq, bank, Edge::Both);
}

fn wrong_core(p: Pin<23, Input>, irq: PinIrq<23, 0>, bank: &Bank) {
    let _ = CELL.start(p, irq, bank, Edge::Both);
}

fn exclusive(p: Pin<23, Input>, irq: PinIrq<23, 1>, bank: &mut Bank) {
    let stream = CELL.start(p, irq, bank, Edge::Both).unwrap();
    let _ = CELL.start(p, irq, bank, Edge::Both);
    bank.disable();
    stream.free();
}

fn main() {}

fn core_local(stream: rp1_hal::gpio::Edges<'_, 23, 1, rp1_rt::interrupt::Configurable>) {
    fn require_send<T: Send>(_: &T) {}
    fn require_sync<T: Sync>(_: &T) {}
    require_send(&stream);
    require_sync(&stream);
}
