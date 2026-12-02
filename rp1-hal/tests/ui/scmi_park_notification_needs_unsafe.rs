// proc0's park notification tells proc1 that this epoch's platform start will not finish; only
// the parking core may send it.
fn cancel_the_start() {
    rp1_hal::scmi::__vector::proc0_parked();
}

fn main() {}
