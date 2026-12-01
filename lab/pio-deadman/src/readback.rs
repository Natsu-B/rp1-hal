//! SETUP sub-rows: `build()` now requires EXECCTRL (bit 31 excepted) and SHIFTCTRL to read back
//! exactly. The dead-man and the sampler cover SEL=TX/N=1, a joined RX FIFO and a JMP pin. These
//! two builds cover side-set enable and PINDIRS (bits 30, 29), SEL=RX with N=8, a joined TX FIFO,
//! autopull, thresholds, left shifts and N=16 (bit 4). Neither SM is started, so GPIO13 is only
//! routed with its pad isolated and is returned before the bench takes it.
use crate::bench::{read, write};
use crate::{log, rp1};
use rp1_hal::{
    gpio::PadConfig,
    pio::{
        Buffers, BuildError, InitialOutput, MovStatus, PIO, PIOBuilder, Pins, PioPin, Program,
        ShiftDirection, UninitStateMachine, pio_asm,
    },
};

const SM_BASE: usize = 0xf000_0000 + 0xcc;
const EXECCTRL: usize = 4;
const SHIFTCTRL: usize = 8;
/// Reset values, restored after a raw comparison.
const EXECCTRL_RESET: u32 = 0x0001_f000;
const SHIFTCTRL_RESET: u32 = 0x000c_0000;

fn reg(sm: u8, offset: usize) -> usize {
    SM_BASE + 0x20 * usize::from(sm) + offset
}

/// The words the HAL must have written, computed here from the register layout.
fn expected_execctrl(program: &Program<32>, offset: u8, status: u32) -> u32 {
    let side = program.side_set;
    u32::from(side.optional()) << 30
        | u32::from(side.pindirs()) << 29
        | u32::from(offset + program.wrap.source) << 12
        | u32::from(offset + program.wrap.target) << 7
        | status
}

struct Case {
    name: &'static str,
    exec: u32,
    shift: u32,
}

/// Logs one `DEADMAN_SETUP_READBACK` line. On a build that passed, it compares the registers
/// with this file's expectation. On `Readback`, the SM is released: the expected words are
/// written raw to it and read back, so the line shows both, then the reset values return.
fn report(case: &Case, sm: u8, built: Result<(), BuildError>) -> bool {
    let (outcome, read_exec, read_shift) = match built {
        Ok(()) => (
            "ok",
            read(reg(sm, EXECCTRL)) & !(1 << 31),
            read(reg(sm, SHIFTCTRL)),
        ),
        Err(BuildError::Readback) => {
            write(reg(sm, EXECCTRL), case.exec);
            write(reg(sm, SHIFTCTRL), case.shift);
            let words = (
                read(reg(sm, EXECCTRL)) & !(1 << 31),
                read(reg(sm, SHIFTCTRL)),
            );
            write(reg(sm, EXECCTRL), EXECCTRL_RESET);
            write(reg(sm, SHIFTCTRL), SHIFTCTRL_RESET);
            ("readback", words.0, words.1)
        }
        Err(_) => ("other", 0, 0),
    };
    let pass = outcome == "ok" && read_exec == case.exec && read_shift == case.shift;
    log!(
        "DEADMAN_SETUP_READBACK case={} pass={} build={outcome} expected_exec={:#010x} read_exec={read_exec:#010x} expected_shift={:#010x} read_shift={read_shift:#010x}\n",
        case.name,
        u8::from(pass),
        case.exec,
        case.shift,
    )
    .ok();
    pass
}

/// Runs both builds and returns GPIO13's token. `false` if either case failed.
pub fn check(
    pio: &PIO,
    sm2: UninitStateMachine<2>,
    sm3: UninitStateMachine<3>,
    gpio13: PioPin<13>,
) -> (bool, PioPin<13>) {
    let side = pio_asm!(
        ".side_set 1 opt pindirs",
        ".wrap_target",
        "mov x, status side 1",
        "nop",
        ".wrap"
    )
    .program;
    let joined = pio_asm!(".wrap_target", "out x, 8", "mov y, status", ".wrap").program;

    let mut pin = Some(gpio13);
    let mut passed = true;
    if let Ok(installed) = pio.install(&side) {
        let case = Case {
            name: "sideset",
            exec: expected_execctrl(&side, installed.offset(), 1 << 5 | 8),
            shift: 0x000c_0000, // Right shifts, thresholds 32, both FIFOs.
        };
        let pins = Pins::new().output(
            pin.take().unwrap(),
            PadConfig::OUTPUT_DEFAULT,
            InitialOutput::HiZLow,
        );
        let built = PIOBuilder::from_installed_program(&installed)
            .pins(pins)
            .side_set_pin_base(13)
            .mov_status(MovStatus::RxLessThan(8))
            .build(sm2);
        let (result, mut pins) = match { built } {
            Ok((sm, rx, tx)) => {
                let pass = report(&case, 2, Ok(()));
                (pass, sm.uninit(rx, tx).1)
            }
            Err(failure) => {
                let ((_, pins), error) = failure.into_parts();
                (report(&case, 2, Err(error)), pins)
            }
        };
        passed &= result;
        pin = pins.take::<13>();
        passed &= installed.uninstall().is_ok();
    } else {
        passed = false;
    }
    if let Ok(installed) = pio.install(&joined) {
        let case = Case {
            name: "jointx",
            exec: expected_execctrl(&joined, installed.offset(), 16),
            // FJOIN_TX, pull threshold 8, push threshold 12, left shifts, autopull.
            shift: 1 << 30 | 8 << 25 | 12 << 20 | 1 << 17,
        };
        let built = PIOBuilder::from_installed_program(&installed)
            .buffers(Buffers::OnlyTx)
            .autopull(true)
            .pull_threshold(8)
            .push_threshold(12)
            .out_shift_direction(ShiftDirection::Left)
            .in_shift_direction(ShiftDirection::Left)
            .mov_status(MovStatus::TxLessThan(16))
            .build(sm3);
        passed &= match { built } {
            Ok((sm, rx, tx)) => {
                let pass = report(&case, 3, Ok(()));
                let _ = sm.uninit(rx, tx);
                pass
            }
            Err(failure) => report(&case, 3, Err(*failure.error())),
        };
        passed &= installed.uninstall().is_ok();
    } else {
        passed = false;
    }
    match pin {
        Some(pin) => (passed, pin),
        // The token was moved into the side-set build and is always returned by it.
        None => unreachable!("GPIO13 lost"),
    }
}
