//! Read-only snapshots of GPIO control and pad control for all RP1 pads.
use core::fmt;

pub(super) struct Pads([(u32, u32); 54]);

impl Pads {
    pub(super) fn read() -> Self {
        let mut state = [(0, 0); 54];
        let mut gpio = 0;
        for (bank, count) in [28, 6, 20].into_iter().enumerate() {
            for pin in 0..count {
                let ctrl = 0x400d_0004 + 0x4000 * bank + 8 * pin;
                let pad = 0x400f_0004 + 0x4000 * bank + 4 * pin;
                state[gpio] = unsafe {
                    (
                        (ctrl as *const u32).read_volatile(),
                        (pad as *const u32).read_volatile(),
                    )
                };
                gpio += 1;
            }
        }
        Self(state)
    }

    pub(super) fn require_detached(&self) {
        for gpio in [0, 1, 2, 3, 12, 13, 14, 15, 24, 26] {
            assert_ne!(self.0[gpio].0 & 0x1f, 8, "SPI mux on GPIO{gpio}");
        }
    }

    pub(super) fn unchanged(&self, after: &Self) -> bool {
        self.0 == after.0
    }
}

impl fmt::Display for Pads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (ctrl, pad) in self.0 {
            write!(f, " {ctrl:x}:{pad:x}")?;
        }
        Ok(())
    }
}
