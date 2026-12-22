use super::*;

const PULSE_US: u32 = 7000;
const PULSE_START_US: [u32; 6] = [0, 16000, 32000, 51000, 76000, 96000];

const READY: usize = 1;
const DONE: usize = 2;
const PARK_ERROR: usize = 3;
const PASSED_BIAS: usize = 4;
const RESULT: usize = 5;
const BASELINE: usize = 6;
const PULSE_WORDS: usize = 7;
const CHECK_BIAS: u32 = 1;
const DRIVE_DOWN: u32 = 2;
const DRIVE_UP: u32 = 3;
static mut READY_COOKIE: u32 = 0x4750_5343;

fn put(word: usize, value: u32) {
    write(MAIL + word * 4, value);
}

fn drive_pulse(pin: usize, pull: u32, high: bool) -> (u32, u32) {
    let bit = 1 << pin;
    // Keep the drive interval independent of RP1 interrupts and host latency.
    unsafe { core::arch::asm!("cpsid i", options(nostack, preserves_flags)) }
    write(RIO + if high { SET } else { CLR }, bit);
    write(pad(pin), INPUT);
    let start = now();
    write(pad(pin), INPUT & !OD);
    write(RIO + SET + 4, bit);
    wait_from(start, PULSE_US / 2);
    let sample = levels();
    wait_from(start, PULSE_US);
    write(RIO + CLR + 4, bit);
    write(pad(pin), INPUT | pull);
    barrier();
    let elapsed = now().wrapping_sub(start);
    unsafe { core::arch::asm!("cpsie i", options(nostack, preserves_flags)) }
    (elapsed, sample)
}

fn drive(pin: usize, pull: u32) -> u32 {
    set_bias(pull);
    wait_from(now(), 3000);
    let baseline = levels();
    put(BASELINE, baseline);
    let bit = 1 << pin;
    if (baseline & bit != 0) != (pull == UP) || read(RIO + 4) & ALLOWED != 0 {
        return 2;
    }
    let start = now();
    for (index, offset) in PULSE_START_US.into_iter().enumerate() {
        wait_from(start, offset);
        let started = now().wrapping_sub(start);
        let high = index % 2 == 0;
        let (elapsed, sample) = drive_pulse(pin, pull, high);
        let slot = PULSE_WORDS + 3 * index;
        put(slot, started);
        put(slot + 1, elapsed);
        put(slot + 2, sample);
        if elapsed > 10000 || (sample & bit != 0) != high {
            return 3;
        }
    }
    1
}

#[entry(proc1)]
fn main1(_core: Proc1, p: rp1::Proc1Resources) -> ! {
    let _owned_pins = p.pins;
    put(READY, 0);
    put(DONE, 0);
    put(PARK_ERROR, 0);
    put(PASSED_BIAS, 0);
    put(RESULT, 0);
    barrier();
    put(READY, unsafe { read_volatile(&raw const READY_COOKIE) });
    let mut last = 0;
    let mut admitted = 0;
    loop {
        let command = read(COMMAND);
        if command == 0 || command == last {
            continue;
        }
        last = command;
        let mode = command & 0xff;
        let pin = ((command >> 8) & 0x1f) as usize;
        let result = match mode {
            CHECK_BIAS => {
                let original = configure_inputs();
                admitted = check_bias();
                put(PASSED_BIAS, admitted);
                put(PARK_ERROR, park(&original));
                1
            }
            DRIVE_DOWN | DRIVE_UP if admitted & (1 << pin) != 0 => {
                let original = configure_inputs();
                let result = drive(pin, if mode == DRIVE_UP { UP } else { DOWN });
                put(PARK_ERROR, park(&original));
                result
            }
            _ => 0,
        };
        put(RESULT, result);
        barrier();
        put(DONE, command);
    }
}
