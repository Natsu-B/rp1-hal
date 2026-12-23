extern crate std;

use super::*;
use crate::pio::{PIO, tests::block};

fn install<'a>(pio: &'a PIO, program: &::pio::Program<32>) -> InstalledProgram<'a> {
    pio.install_with(program, |_, _| {}).unwrap()
}

#[test]
fn requires_owned_and_declared_pins_in_the_correct_direction() {
    let pio = block();
    let p = ::pio::pio_asm!("in pins, 1", "set pins, 1");
    let p = install(&pio, &p.program);
    let mut b = PIOBuilder::from_installed_program(&p)
        .in_pin_base(22)
        .in_count(1)
        .set_pins(12, 1);
    assert_eq!(b.pinctrl(0), Err(BuildError::UnownedPin));
    let pin = unsafe { PioPin::<12>::__new() };
    b.pins = Pins::new()
        .input(pin, PadConfig::INPUT_DEFAULT)
        .input(unsafe { PioPin::<22>::__new() }, PadConfig::INPUT_DEFAULT);
    assert_eq!(b.pinctrl(0), Err(BuildError::UnownedPin));
    let pin = b.pins.take::<12>().unwrap();
    b.pins = b
        .pins
        .output(pin, PadConfig::OUTPUT_DEFAULT, InitialOutput::Low);
    assert_eq!(b.pinctrl(0), Ok(1 << 26 | 22 << 15 | 12 << 5));
    b.in_pins = PinRange { base: 27, count: 2 };
    assert_eq!(b.pinctrl(0), Err(BuildError::PinRange));
}

#[test]
fn restricts_internal_flags_to_each_sm() {
    let pio = block();
    let p = ::pio::pio_asm!("irq 1", "irq set 4 rel", "wait 0 irq 0 rel");
    let p = install(&pio, &p.program);
    let b = PIOBuilder::from_installed_program(&p);
    assert_eq!(b.pinctrl(0), Err(BuildError::IrqFlag));
    assert_eq!(b.pinctrl(1), Ok(0));
}

#[test]
fn divider_rounds_and_checks_fixed_point_limits() {
    let sys = 200_000_000;
    assert_eq!(Divider::Fixed(0, 0).bits(sys), Ok(0));
    assert_eq!(Divider::Fixed(0, 1).bits(sys), Err(BuildError::Divider));
    assert_eq!(Divider::Fixed(1, 128).bits(sys), Ok(0x18000));
    assert_eq!(
        Divider::Frequency(HertzU32::Hz(3_000_000)).bits(sys),
        Ok(0x0042_ab00)
    );
    for invalid in [0, 3_000, 200_000_001] {
        assert_eq!(
            Divider::Frequency(HertzU32::Hz(invalid)).bits(sys),
            Err(BuildError::Divider)
        );
    }
}

#[test]
fn divider_bits_matches_u64_reference_across_full_range() {
    fn reference(divider: Divider, sys: u32) -> Result<u32, BuildError> {
        let fixed = match divider {
            Divider::Fixed(0, 0) => return Ok(0),
            Divider::Fixed(0, _) => return Err(BuildError::Divider),
            Divider::Fixed(integer, frac) => u64::from(integer) * 256 + u64::from(frac),
            Divider::Frequency(hz) => {
                let rate = u64::from(hz.raw());
                if rate == 0 || rate > u64::from(sys) {
                    return Err(BuildError::Divider);
                }
                (u64::from(sys) * 256 + rate / 2) / rate
            }
        };
        if fixed > 65536 * 256 {
            return Err(BuildError::Divider);
        }
        Ok((fixed as u32) << 8)
    }

    // Exhaustive over all 65536 * 256 Fixed(u16, u8) inputs (independent of sys).
    for integer in 0..=u16::MAX {
        for frac in 0..=u8::MAX {
            let d = Divider::Fixed(integer, frac);
            assert_eq!(d.bits(200_000_000), reference(d, 200_000_000));
        }
    }

    let check = |sys: u32, rate: u32| {
        let d = Divider::Frequency(HertzU32::from_raw(rate));
        assert_eq!(
            d.bits(sys),
            reference(d, sys),
            "mismatch for sys={sys}, rate={rate}"
        );
    };

    // Exhaustive on small (sys, rate) pairs.
    for sys in 0..=128u32 {
        for rate in 0..=130u32 {
            check(sys, rate);
        }
    }

    // Boundary grid across u32 x u32, including q == 65536 transitions, ties, and high bit rates.
    let sys_edges = [
        0,
        1,
        2,
        3,
        255,
        256,
        257,
        65_535,
        65_536,
        65_537,
        50_000_000,
        199_999_999,
        200_000_000,
        200_000_001,
        0x7fff_fffe,
        0x7fff_ffff,
        0x8000_0000,
        0x8000_0001,
        u32::MAX - 2,
        u32::MAX - 1,
        u32::MAX,
    ];
    for &sys in &sys_edges {
        for &rate in &sys_edges {
            check(sys, rate);
        }
        for base in [
            sys / 65_537,
            sys / 65_536,
            sys / 65_535,
            sys / 2,
            sys.saturating_sub(2),
        ] {
            for delta in 0..=4u32 {
                check(sys, base.saturating_add(delta));
                check(sys, base.saturating_sub(delta));
            }
        }
    }

    // Exact 65536.0 boundary and rounding transitions around fixed == 65536 * 256.
    for rate in (1..=1024u32).chain([10_000, 32_767, 32_768, 65_535]) {
        if let Some(base) = rate.checked_mul(65_536) {
            let threshold = rate / 512;
            for delta in threshold.saturating_sub(3)..=threshold.saturating_add(3) {
                if let Some(s) = base.checked_add(delta) {
                    check(s, rate);
                }
            }
            check(base.saturating_sub(1), rate);
        }
    }

    // Exact half-way tie cases for both even and odd rates up to u32::MAX.
    for rate in [
        2,
        3,
        4,
        5,
        255,
        256,
        257,
        511,
        512,
        513,
        0x7fff_fffe,
        0x7fff_ffff,
        0x8000_0000,
        0x8000_0001,
        u32::MAX - 1,
        u32::MAX,
    ] {
        for q in [1u32, 2, 3, 255, 256] {
            if let Some(base) = rate.checked_mul(q) {
                for r in [0, 1, rate / 2 - 1, rate / 2, rate / 2 + 1, rate - 1] {
                    if let Some(s) = base.checked_add(r) {
                        check(s, rate);
                    }
                }
            }
        }
    }

    // Deterministic SplitMix64 random sample across the full u32 x u32 input space.
    let mut state = 0x243f_6a88_85a3_08d3u64;
    let mut next = || {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    for i in 0..500_000u32 {
        let w = next();
        let sys = (w >> 32) as u32;
        let raw_rate = w as u32;
        let rate = match i & 3 {
            0 => raw_rate,
            1 if sys > 0 => (raw_rate % sys) + 1,
            2 if sys > 0 => {
                // Bias into the valid 1..=65536 divider window.
                let min_rate = (sys / 65_537).max(1);
                let span = (sys - min_rate).max(1);
                min_rate + (raw_rate % span)
            }
            _ if sys > 65_536 => {
                // Bias right around the q == 65536 boundary.
                let around = sys / 65_536;
                around.saturating_sub(4).saturating_add(raw_rate % 9)
            }
            _ => raw_rate,
        };
        check(sys, rate);
    }
}

#[test]
fn fifo_reset_toggles_join_before_restoring_the_requested_configuration() {
    for mode in [Buffers::RxTx, Buffers::OnlyTx, Buffers::OnlyRx] {
        let config = mode.bits() | 0x00c8_0000;
        let mut writes = std::vec::Vec::new();
        clear_fifos(3, config, |address, value| writes.push((address, value)));
        let expected = if mode == Buffers::RxTx { 1 << 31 } else { 0 };
        assert_eq!(
            writes,
            [
                (sm_reg(3, SHIFTCTRL), expected | 0x00c8_0000),
                (sm_reg(3, SHIFTCTRL), config)
            ]
        );
    }
}

#[test]
fn forgetting_a_machine_keeps_its_program_reserved() {
    let pio = block();
    let p = ::pio::pio_asm!("nop").program;
    let program = install(&pio, &p);
    pio.active[0].set(program.mask);
    let machine = Machine {
        n: 0,
        program: &program,
        pins: Pins::new(),
        run: Cell::new(Run::Running),
    };
    core::mem::forget(machine);
    let error = program.uninstall().unwrap_err();
    assert_eq!(*error.error(), crate::pio::InstallError::InUse);
    assert_eq!(pio.used.get(), 1 << 31);
}

#[test]
fn cancelled_machine_requires_restart_before_individual_or_group_start() {
    use crate::test_mmio::{Trace, record};
    let mut trace = Trace::default();
    trace.registers.extend([(0x4001_8018, 1), (0x4001_8020, 1)]);
    record(trace, || {
        let mut pio = block();
        pio.clocks = crate::clocks::Clocks::for_test(50_000_000, 50_000_000);
        let p = ::pio::pio_asm!("nop").program;
        let program = install(&pio, &p);
        let machine = |n| Machine {
            n,
            program: &program,
            pins: Pins::new(),
            run: Cell::new(Run::Stopped),
        };
        let cancelled = machine(0);
        cancelled.cancel_tx();
        let sm = StateMachine::<0, Stopped>::from_machine(cancelled);
        let (sm, error) = sm.start().err().unwrap().into_parts();
        assert_eq!(error, Error::Precondition);
        let other = StateMachine::<1, Stopped>::from_machine(machine(1));
        let ((mut sm, other), error) = (sm, other).sync_start().err().unwrap().into_parts();
        assert_eq!(error, Error::Precondition);
        assert_eq!(read(super::super::CTRL) & 0xf, 0);
        sm.restart();
        let running = sm.start().unwrap();
        let sm = running.stop();
        assert!((sm, other).sync_start().is_ok());
    });
}
