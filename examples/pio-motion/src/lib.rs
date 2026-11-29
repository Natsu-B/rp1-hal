//! PIO programs and word formats for the RP1 motion-control examples.
#![no_std]

use rp1_hal::pio::{Program, pio_asm};

/// Sample adjacent A/B pins together. Use left input shift, RX JOIN and no autopush.
pub fn quadrature() -> Program<32> {
    pio_asm!(
        "mov x, ~null",
        ".wrap_target",
        "sample:",
        "mov isr, null",
        "in pins, 2",
        "mov y, isr",
        "jmp x!=y changed",
        "jmp sample",
        "changed:",
        "push block",
        "mov x, y",
        ".wrap",
    )
    .program
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncoderError {
    InvalidTransition,
    LostPosition,
}

pub struct Encoder {
    previous: Option<u8>,
    position: Option<i32>,
}

impl Encoder {
    /// Seed the position from a reference, then use the next AB sample as baseline.
    pub fn resync(&mut self, position: i32) {
        self.previous = None;
        self.position = Some(position);
    }

    pub const fn new(position: i32) -> Self {
        Self {
            previous: None,
            position: Some(position),
        }
    }

    pub fn invalidate(&mut self) {
        self.previous = None;
        self.position = None;
    }

    pub fn position(&self) -> Option<i32> {
        self.position
    }

    /// Check RXSTALL before publishing the update. A stalled sampler may have lost edges.
    pub fn sample(&mut self, ab: u32, overrun: bool) -> Result<i8, EncoderError> {
        if overrun {
            self.invalidate();
        }
        let position = self.position.ok_or(EncoderError::LostPosition)?;
        if ab > 3 {
            self.invalidate();
            return Err(EncoderError::InvalidTransition);
        }
        let ab = ab as u8;
        let delta = match self.previous.replace(ab) {
            None => 0,
            Some(previous) if (previous ^ ab) == 3 => {
                self.invalidate();
                return Err(EncoderError::InvalidTransition);
            }
            Some(previous) => {
                const GRAY: [i8; 16] = [0, 1, -1, 0, -1, 0, 0, 1, 1, 0, 0, -1, 0, -1, 1, 0];
                GRAY[usize::from(previous * 4 + ab)]
            }
        };
        self.position = position.checked_add(i32::from(delta));
        self.position.ok_or(EncoderError::LostPosition)?;
        Ok(delta)
    }
}

/// DIR is OUT pin 0 and STEP is mandatory side-set pin 0. At 1 MHz the
/// first edge follows DIR by 20 µs, STEP is high for 10 µs, and the final
/// falling edge precedes the next queued DIR change by 20 µs.
pub fn step_dir() -> Program<32> {
    pio_asm!(
        ".side_set 1",
        "command:",
        "pull block side 0",
        "out pins, 1 side 0 [12]",
        "out x, 16 side 0 [5]",
        "jmp x-- step side 0",
        "jmp command side 0",
        "step:",
        "nop side 1 [9]",
        "jmp x-- more side 0",
        "irq set 0 rel side 0",
        "nop side 0 [15]",
        "jmp command side 0",
        "more:",
        "mov y, osr side 0",
        "low:",
        "jmp y-- low side 0",
        "jmp step side 0",
    )
    .program
}

/// A finite step command. At 1 MHz `period_ticks` is in microseconds.
pub fn steps(dir: bool, count: u16, period_ticks: u16) -> Option<u32> {
    let delay = period_ticks.checked_sub(14)?;
    if count == 0 || delay > 0x7fff {
        return None;
    }
    Some(u32::from(dir) | (u32::from(count) << 1) | (u32::from(delay) << 17))
}

/// Change DIR after the preceding hold interval without emitting a STEP.
pub const fn direction(dir: bool) -> u32 {
    dir as u32
}

/// Sample a PWM input using identical three-cycle count loops on each level.
/// Configure the pin for both WAIT PIN and JMP PIN. Use right input shift,
/// RX JOIN and explicit PUSH. Each pair is one word (high in low 16 bits).
/// The longest representable period is 196,613 cycles. On wrap flag 0
/// is set and the SM parks until restarted.
pub fn pwm_capture() -> Program<32> {
    pio_asm!(
        "wait 0 pin 0",
        "wait 1 pin 0",
        "nop [3]",
        "edge:",
        "mov x, ~null",
        "mov osr, x",
        "out x, 16",
        "high:",
        "jmp pin high_count",
        "mov y, x",
        "jmp x-- low",
        "jmp overflow",
        "high_count:",
        "nop",
        "jmp x-- high",
        "jmp overflow",
        "low:",
        "jmp pin rise",
        "nop",
        "jmp x-- low",
        "overflow:",
        "irq set 0 rel",
        "jmp overflow",
        "rise:",
        "in y, 16",
        "in x, 16",
        "push block",
        "jmp edge",
    )
    .program
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PwmTicks {
    pub high: u32,
    pub period: u32,
}

impl PwmTicks {
    /// Convert countdown samples to SM cycles. Reject a collapsed low phase.
    pub fn from_word(word: u32) -> Option<Self> {
        let high = 8 + 3 * u32::from(!(word as u16));
        let period = 8 + 3 * u32::from(!((word >> 16) as u16));
        (high < period).then_some(Self { high, period })
    }
}

#[cfg(test)]
mod tests;
