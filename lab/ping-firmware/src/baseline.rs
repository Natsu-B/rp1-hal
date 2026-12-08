//! The idle/wake baseline probe: time asleep between a PREPARE nonce and its WAKE nonce.
use ping_protocol::baseline_nonce as nonce;
use rp1_hal::{
    fugit::ExtU32,
    timer::{Timer, WaitTimer},
};

pub struct Probe {
    wait: WaitTimer,
    armed: Option<u32>,
    slept: u32,
    result: Option<(&'static str, u32, u32)>,
}

impl Probe {
    pub fn new(wait: WaitTimer) -> Self {
        Self {
            wait,
            armed: None,
            slept: 0,
            result: None,
        }
    }

    pub fn sleep(&mut self) {
        if self.armed.is_some() {
            let now = Timer::new();
            let start = now.now_32().ticks();
            rp1_rt::wait_for_event();
            self.slept += now.now_32().ticks().wrapping_sub(start);
        } else {
            rp1_rt::wait_for_event();
        }
    }

    #[rp1_rt::cold]
    fn defer(&mut self, endpoint: &'static str, value: u32) {
        assert_eq!(self.armed.take(), Some(nonce::prepare(value)));
        let slept = self.slept;
        // Give Linux time to arm its UIO wait. This control is outside the RTT samples.
        self.wait.delay(2.millis()).unwrap();
        self.result = Some((endpoint, value, slept));
    }

    #[inline(always)]
    pub fn reply(&mut self, endpoint: &'static str, value: u32) {
        match value & nonce::TAG {
            nonce::PREPARE => {
                self.armed = Some(value);
                self.slept = 0;
            }
            nonce::WAKE => self.defer(endpoint, value),
            _ => {}
        }
    }

    /// Log a finished measurement. The service loop calls this every iteration: the check is
    /// inlined, so it runs where the loop runs (ISRAM in an `#[isram]` loop), and only a
    /// result goes to the cold log.
    #[inline(always)]
    pub fn report(&mut self) {
        if let Some(result) = self.result.take() {
            Self::log(result);
        }
    }

    #[rp1_rt::cold]
    fn log((endpoint, value, slept): (&'static str, u32, u32)) {
        log!("MOTOR_LINK_RP1_IDLE endpoint={endpoint} nonce={value:08x} wfe_us={slept}\n").unwrap();
    }
}
