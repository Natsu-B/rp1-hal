// Guest-only bench adapter. Each operation must independently refuse the live ABI.
use rp1_linux::{
    Error,
    fixture::{Force, IrqEvents, LabWords},
};

fn refusal(name: &str, result: Result<(), Error>) {
    match result {
        Err(e @ Error::Abi { firmware: 260 }) => println!("{name}: {e:?}"),
        other => panic!("{name}: expected Abi 260, got {other:?}"),
    }
}
fn main() {
    refusal("fixture", LabWords::open_startup().map(drop));
    refusal("force", Force::open(0, 26).and_then(|bell| bell.ring()));
    refusal("irq", IrqEvents::open().map(drop));
}
