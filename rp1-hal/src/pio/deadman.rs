//! The PIO dead-man of the safe output (DESIGN §6): one SM drives the enable pin high only while
//! the owner keeps its TX FIFO fed, and latches low on its own when the feed stops.
//!
//! Products reach it through the safe output only. The `unstable-deadman` feature exposes it
//! for the lab probe.
#![cfg_attr(not(feature = "unstable-deadman"), allow(dead_code, unused_imports))]

use super::{
    BuildError, IRQ, InitialOutput, InstallError, InstalledProgram, MovStatus, PIO, PIOBuilder,
    Pins, PioPin, Running, Rx, StateMachine, Tx, UninitStateMachine,
};
use crate::{Error, FreeError, gpio::PadConfig, read, write};
use core::mem::ManuallyDrop;
use pio_core::{ArrayVec, PioVersion, Program, SideSet, Wrap};

/// The program of DESIGN §6.1, relative to its origin.
///
/// ```text
/// .wrap_target
/// safe:   set  pins, 0
///         irq  wait 0 rel      ; latches the expiry; only the owner's re-arm clears it
///         pull block
///         out  y, 32
///         set  pins, 1
/// run:    mov  x, status       ; TX_LESSTHAN 1: all ones when TX is empty
///         jmp  !x, feed
///         jmp  y--, run
///         jmp  safe
/// feed:   pull noblock         ; never empty here: this SM is the only reader
///         out  y, 32
///         jmp  run
/// ```
pub(crate) const CODE: [u16; 12] = [
    0xe000, // safe: set pins, 0
    0xc030, // irq wait 0 rel
    0x80a0, // pull block
    0x6040, // out y, 32
    0xe001, // set pins, 1
    0xa025, // run: mov x, status
    0x0029, // jmp !x, feed
    0x0085, // jmp y--, run
    0x0000, // jmp safe
    0x8080, // feed: pull noblock
    0x6040, // out y, 32
    0x0005, // jmp run
];

/// SM cycles from the last push to the pin going low, at most, with `queued` words (1–8) in
/// the FIFO after that push: 3 to find the word, 5 per word, `3(N + 1)` to count Y down and
/// 2 to reach `set pins, 0`. Excludes the APB write and the pad's output synchronisation.
pub const fn dead_man_bound(token: u32, queued: u8) -> u64 {
    3 + 5 * queued as u64 + 3 * (token as u64 + 1) + 2
}

/// The largest token whose 8-word bound fits `timeout_us` at `clk_sys_hz`:
/// `floor((timeout · f − 48) / 3)`. `None` when that is 0 or does not fit 32 bits.
pub const fn dead_man_token(timeout_us: u32, clk_sys_hz: u32) -> Option<u32> {
    let cycles = timeout_us as u64 * clk_sys_hz as u64 / 1_000_000;
    if cycles < 48 + 3 {
        return None;
    }
    let token = (cycles - 48) / 3;
    if token > u32::MAX as u64 {
        None
    } else {
        Some(token as u32)
    }
}

pub(super) fn program() -> Program<32> {
    let mut code = ArrayVec::new();
    for word in CODE {
        code.push(word);
    }
    Program {
        code,
        origin: None,
        wrap: Wrap {
            source: CODE.len() as u8 - 1,
            target: 0,
        },
        side_set: SideSet::new(false, 0, false),
        version: PioVersion::V0,
    }
}

/// The dead-man program in PIO instruction memory. Only [`DeadMan::start`] uses it.
pub struct DeadManProgram<'pio>(InstalledProgram<'pio>);

impl PIO {
    /// Install the 12-instruction dead-man program. Only with `unstable-deadman`: the allocation
    /// is never returned.
    #[cfg(any(test, feature = "unstable-deadman"))]
    pub fn install_dead_man(&self) -> Result<DeadManProgram<'_>, InstallError> {
        self.install(&program()).map(DeadManProgram)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum DeadManError {
    Build(BuildError),
    /// The token is 0, which would trip without a deadline.
    Token,
    /// The builder lost a property of the dead-man layout.
    Layout,
    /// The SM did not start: clk_sys is no longer the declared rate.
    Start(Error),
}

/// The SM, its pin and both FIFOs when [`DeadMan::start`] fails.
pub type DeadManFailure<const SM: u8, I = ()> =
    FreeError<(UninitStateMachine<SM, I>, Pins), DeadManError>;

/// Why [`DeadMan::rearm`] did not re-arm.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Rearm {
    /// The SM has not latched yet. Call again on the next service.
    NotLatched,
    /// The latch read back set after the clear.
    StillLatched,
}

/// Why [`DeadMan::feed`] did not push.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Feed {
    /// The SM has latched. Nothing was pushed.
    Tripped,
    /// The TX FIFO holds 8 words. Nothing was pushed.
    Full,
}

/// A running dead-man SM. It has no stop, restart or release, and dropping it leaves the SM
/// and its pin as they are: stopping would isolate the pad (OD) instead of holding it low.
pub struct DeadMan<'program, 'pio, const SM: u8, I = ()> {
    sm: ManuallyDrop<StateMachine<'program, 'pio, SM, Running>>,
    tx: Tx<SM, I>,
    _rx: Rx<SM, I>,
    token: u32,
}

impl<'program, 'pio, const SM: u8, I> DeadMan<'program, 'pio, SM, I> {
    /// Configure SM on `pin`, low and latched, and start it. Feeding pushes `token`
    /// (see [`dead_man_token`]); the first [`Self::rearm`] raises the pin.
    pub fn start<const P: u8>(
        program: &'program DeadManProgram<'pio>,
        sm: UninitStateMachine<SM, I>,
        pin: PioPin<P>,
        pad: PadConfig,
        token: u32,
    ) -> Result<Self, DeadManFailure<SM, I>> {
        let pins = Pins::new().output(pin, pad, InitialOutput::Low);
        let builder = PIOBuilder::from_installed_program(&program.0)
            .pins(pins)
            .set_pins(P, 1)
            .mov_status(MovStatus::TxLessThan(1));
        Self::start_with(builder, P, sm, token)
    }

    fn start_with(
        builder: PIOBuilder<'program, 'pio>,
        pin: u8,
        sm: UninitStateMachine<SM, I>,
        token: u32,
    ) -> Result<Self, DeadManFailure<SM, I>> {
        if token == 0 || !builder.is_dead_man_layout(pin) {
            let error = if token == 0 {
                DeadManError::Token
            } else {
                DeadManError::Layout
            };
            return Err(FreeError::new((sm, builder.into_pins()), error));
        }
        let (sm, rx, tx) = builder.build(sm).map_err(|failure| {
            let (parts, error) = failure.into_parts();
            FreeError::new(parts, DeadManError::Build(error))
        })?;
        match sm.start() {
            Ok(sm) => Ok(Self {
                sm: ManuallyDrop::new(sm),
                tx,
                _rx: rx,
                token,
            }),
            Err(failure) => {
                let (sm, error) = failure.into_parts();
                Err(FreeError::new(
                    sm.uninit(rx, tx),
                    DeadManError::Start(error),
                ))
            }
        }
    }

    /// The SM has latched its expiry (or has not been armed yet). The pin is low.
    pub fn latched(&self) -> bool {
        read(IRQ) & (1 << SM) != 0
    }

    /// Words waiting in the TX FIFO.
    pub fn level(&self) -> u8 {
        self.tx.level()
    }

    /// Instruction address of the SM, for diagnostics.
    pub fn instruction_address(&self) -> u8 {
        self.sm.instruction_address()
    }

    /// DESIGN §6.3 r3 and r4: on a latched SM, push one token if the FIFO is empty, then clear
    /// the latch and read it back. Leftover tokens are kept; each sets the same deadline.
    /// Writes only the TX FIFO and the IRQ register.
    ///
    /// `StillLatched` means the latch was set at the read back. With a token whose deadline
    /// (`3N + 5L + 6` cycles from the clear) is shorter than the clear and the read back, the SM
    /// may already have latched again, so use tokens far above that.
    pub fn rearm(&mut self) -> Result<(), Rearm> {
        if !self.latched() {
            return Err(Rearm::NotLatched);
        }
        if self.tx.level() == 0 {
            // Empty, so the write cannot fail. The SM stays in `irq wait` and does not read it.
            self.tx.write(self.token);
        }
        write(IRQ, 1 << SM);
        if self.latched() {
            Err(Rearm::StillLatched)
        } else {
            Ok(())
        }
    }

    /// DESIGN §6.3 r5: push one token unless the SM has latched or the FIFO is full.
    ///
    /// `Ok(())` confirms that the token entered the FIFO. If the last `MOV STATUS`
    /// already saw the FIFO empty, the output can still trip at the current deadline.
    /// The token then stays queued until an explicit `rearm()`.
    pub fn feed(&mut self) -> Result<(), Feed> {
        if self.latched() {
            return Err(Feed::Tripped);
        }
        if self.tx.write(self.token) {
            Ok(())
        } else {
            Err(Feed::Full)
        }
    }
}

#[cfg(test)]
#[path = "deadman_tests.rs"]
mod tests;
