extern crate std;

use super::*;
use std::{collections::VecDeque, vec::Vec};

// Execute the instruction subset used by the examples, including wrap,
// mandatory side-set and stall cycles. Programs come from the assembler.
struct Model {
    program: Program<32>,
    x: u32,
    y: u32,
    isr: u32,
    osr: u32,
    pc: u8,
    time: u32,
    cycle: u32,
    pins: u32,
    step: bool,
    dir: bool,
    irq: bool,
    left: bool,
    input: VecDeque<u32>,
    output: Vec<u32>,
    edges: Vec<(u32, bool, bool)>,
}
impl Model {
    fn new(program: Program<32>, left: bool) -> Self {
        Self {
            program,
            x: 0,
            y: 0,
            isr: 0,
            osr: 0,
            pc: 0,
            time: 0,
            cycle: 0,
            pins: 0,
            step: false,
            dir: false,
            irq: false,
            left,
            input: VecDeque::new(),
            output: Vec::new(),
            edges: Vec::new(),
        }
    }

    fn tick(&mut self, pins: u32) {
        self.pins = pins;
        if self.time >= self.cycle {
            self.instruction();
        }
        self.time += 1;
    }

    fn instruction(&mut self) {
        let word = self.program.code[usize::from(self.pc)];
        let sideset = self.program.side_set.bits() != 0;
        let mut next = if self.pc == self.program.wrap.source {
            self.program.wrap.target
        } else {
            self.pc + 1
        };
        let mut delay = u32::from((word >> 8) & if sideset { 15 } else { 31 });
        let previous = (self.step, self.dir);
        if sideset {
            self.step = word & (1 << 12) != 0;
        }
        let a = (word >> 5) & 7;
        let d = word & 31;
        match word >> 13 {
            0 => {
                let jump = match a {
                    0 => true,
                    2 => Self::decrement(&mut self.x),
                    4 => Self::decrement(&mut self.y),
                    5 => self.x != self.y,
                    6 => self.pins & 1 != 0,
                    _ => panic!("jump {word:04x}"),
                };
                if jump {
                    next = d as u8;
                }
            }
            1 => {
                assert_eq!((a & 3, d), (1, 0));
                if (self.pins & 1 != 0) != (a & 4 != 0) {
                    next = self.pc;
                    delay = 0;
                }
            }
            2 => {
                assert!(matches!(d, 2 | 16));
                let value = self.operand(a) & ((1 << d) - 1);
                self.isr = if self.left {
                    (self.isr << d) | value
                } else {
                    (self.isr >> d) | (value << (32 - d))
                };
            }
            3 => {
                let value = self.osr & ((1 << d) - 1);
                self.osr >>= d;
                match a {
                    0 => self.dir = value != 0,
                    1 => self.x = value,
                    _ => panic!("out {word:04x}"),
                }
            }
            4 => match a {
                1 => {
                    self.output.push(self.isr);
                    self.isr = 0;
                }
                5 => {
                    if let Some(v) = self.input.pop_front() {
                        self.osr = v;
                    } else {
                        next = self.pc;
                        delay = 0;
                    }
                }
                _ => panic!("fifo {word:04x}"),
            },
            5 => {
                let input = self.operand(d & 7);
                let value = match d >> 3 {
                    0 => input,
                    1 => !input,
                    _ => panic!("mov {word:04x}"),
                };
                match a {
                    1 => self.x = value,
                    2 => self.y = value,
                    6 => self.isr = value,
                    7 => self.osr = value,
                    _ => panic!("mov {word:04x}"),
                }
            }
            6 => self.irq = true,
            _ => panic!("instruction {word:04x}"),
        }
        if (self.step, self.dir) != previous {
            self.edges.push((self.time, self.step, self.dir));
        }
        self.pc = next;
        self.cycle = self.time + 1 + delay;
    }

    fn decrement(value: &mut u32) -> bool {
        let nonzero = *value != 0;
        *value = value.wrapping_sub(1);
        nonzero
    }

    fn operand(&self, n: u16) -> u32 {
        match n {
            0 => self.pins,
            1 => self.x,
            2 => self.y,
            3 => 0,
            6 => self.isr,
            7 => self.osr,
            _ => panic!("operand {n}"),
        }
    }
}

#[test]
fn quadrature_emits_ordered_samples_in_both_directions_and_flags_invalid_updates() {
    let mut sm = Model::new(quadrature(), true);
    let sequence = [0, 1, 3, 2, 0, 2, 3, 1, 0, 3, 0];
    for ab in sequence {
        for _ in 0..10 {
            sm.tick(ab);
        }
    }
    assert_eq!(sm.output, sequence);
    let mut position = Encoder::new(0);
    let expected = [0, 1, 1, 1, 1, -1, -1, -1, -1];
    for (word, delta) in sm.output[..9].iter().zip(expected) {
        assert_eq!(position.sample(*word, false), Ok(delta));
    }
    assert_eq!(position.position(), Some(0));
    assert_eq!(
        position.sample(3, false),
        Err(EncoderError::InvalidTransition)
    );
    assert_eq!(position.sample(0, false), Err(EncoderError::LostPosition));
    position.resync(12);
    assert_eq!(position.sample(0, false), Ok(0));
    assert_eq!(position.sample(1, true), Err(EncoderError::LostPosition));
    assert_eq!(position.position(), None);
    position.resync(i32::MIN);
    assert_eq!(position.sample(0, false), Ok(0));
    assert_eq!(position.sample(2, false), Err(EncoderError::LostPosition));
    position.resync(i32::MAX);
    assert_eq!(position.sample(0, false), Ok(0));
    assert_eq!(position.sample(1, false), Err(EncoderError::LostPosition));
}

#[test]
fn finite_step_timing_and_empty_fifo_are_cycle_checked() {
    let mut sm = Model::new(step_dir(), false);
    sm.input.extend([
        steps(true, 1000, 100).unwrap(),
        steps(false, 1000, 100).unwrap(),
        direction(true),
    ]);
    for _ in 0..202_000 {
        sm.tick(0);
    }
    assert_eq!(sm.edges.len(), 4003);
    for (i, block) in [&sm.edges[..2001], &sm.edges[2001..4002]]
        .into_iter()
        .enumerate()
    {
        let dir = i == 0;
        assert_eq!((block[0].1, block[0].2), (false, dir));
        let first = block[0].0 + 20;
        for (n, pair) in block[1..].as_chunks::<2>().0.iter().enumerate() {
            let rise = first + n as u32 * 100;
            assert_eq!(*pair, [(rise, true, dir), (rise + 10, false, dir)]);
        }
        assert_eq!(sm.edges[(i + 1) * 2001].0 - block[2000].0, 20);
    }
    assert!(!sm.step && sm.irq && sm.input.is_empty());
    assert!(steps(false, 0, 100).is_none());
    assert!(steps(false, 1, 13).is_none());
    assert!(steps(false, u16::MAX, 14).is_some());
    assert!(steps(false, 1, 32_781).is_some());
    assert!(steps(false, 1, 32_782).is_none());
}

#[test]
fn pwm_cycle_model_checks_pairs_timeout_and_counter_wrap() {
    for period in [2_000, 20_000] {
        for duty in [25, 50, 75] {
            let mut sm = Model::new(pwm_capture(), false);
            let high = period * duty / 100;
            for t in 0..(period * 5) {
                sm.tick(u32::from((t + period / 2) % period < high));
            }
            assert!(sm.output.len() >= 3 && !sm.irq);
            for word in sm.output {
                let sample = PwmTicks::from_word(word).unwrap();
                assert!(sample.high.abs_diff(high) <= 3, "{sample:?} vs {high}");
                assert!(
                    sample.period.abs_diff(period) <= 3,
                    "{sample:?} vs {period}"
                );
            }
        }
    }
    for level in [0, 1] {
        let mut sm = Model::new(pwm_capture(), false);
        for _ in 0..21_000 {
            sm.tick(level);
        }
        assert!(sm.output.is_empty() && !sm.irq);
    }
    let mut sm = Model::new(pwm_capture(), false);
    sm.tick(0);
    for _ in 0..200_000 {
        sm.tick(1);
    }
    assert!(sm.output.is_empty() && sm.irq);
    assert!(PwmTicks::from_word(0xffff_ffff).is_none());
}
