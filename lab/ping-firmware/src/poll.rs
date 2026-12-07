//! The reply probe of `ping-poll`: delayed replies, their count, and a panic request.
use ping_protocol::commands;

pub struct Probe {
    delayed: u32,
}

impl Probe {
    pub fn new() -> Self {
        Self { delayed: 0 }
    }

    pub fn reply(&mut self, value: u32) -> u32 {
        match value {
            commands::COUNT => self.delayed,
            commands::PANIC => {
                pause();
                panic!("ping test");
            }
            value if value & commands::DELAY != 0 => {
                pause();
                self.delayed += 1;
                value
            }
            value => value,
        }
    }
}

/// Hold the reply for 2 ms.
#[rp1_rt::cold]
pub fn pause() {
    let timer = rp1_hal::timer::Timer::new();
    let start = timer.now_32().ticks();
    while timer.now_32().ticks().wrapping_sub(start) < 2_000 {
        core::hint::spin_loop();
    }
}
