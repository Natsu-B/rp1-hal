trait PanicCpu {
    fn disable_interrupts(&mut self);
    fn mask_for_park(&mut self);
    fn enable_interrupts(&mut self);
    fn wait(&mut self) -> !;
}

// Avoid an extra frame on the interrupt stack when a handler panics.
#[inline(always)]
fn handle(regs: &mut impl PanicCpu, record: impl FnOnce()) -> ! {
    // The handler never returns to the panicking context or what it interrupted. No maskable
    // handler of this core runs from here to the park mask; NMI and HardFault still can.
    regs.disable_interrupts();
    crate::status::give_up_log();
    record();
    regs.mask_for_park();
    regs.enable_interrupts();
    regs.wait()
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
mod hardware {
    use super::PanicCpu;
    use crate::cpu;
    use core::panic::PanicInfo;

    struct CortexM;

    impl PanicCpu for CortexM {
        fn disable_interrupts(&mut self) {
            cpu::disable_interrupts();
        }

        fn mask_for_park(&mut self) {
            crate::interrupt::mask_for_park();
            // SAFETY: the park, after `mask_for_park`; the parked context never resumes.
            unsafe { crate::interrupt::park_other_scmi_line() };
        }

        fn enable_interrupts(&mut self) {
            cpu::enable_interrupts();
        }

        fn wait(&mut self) -> ! {
            loop {
                cpu::wfi();
            }
        }
    }

    #[panic_handler]
    fn panic(info: &PanicInfo<'_>) -> ! {
        super::handle(&mut CortexM, || crate::status::record_panic(info))
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::PanicCpu;
    use crate::status::{
        CoreState, record, record_panicked, s, start,
        tests::{PAGE_LOCK, file, log_ends, read},
        write_file,
    };
    use std::panic::{AssertUnwindSafe, catch_unwind};

    struct Fake {
        expected_words: [u32; 4],
        basepri: u8,
        primask: bool,
    }

    fn words() -> [u32; 4] {
        [s::STATE, s::REASON, s::LINE, s::AUX].map(|offset| read(0, offset))
    }

    impl PanicCpu for Fake {
        fn disable_interrupts(&mut self) {
            self.primask = true;
        }

        fn mask_for_park(&mut self) {
            assert_eq!(words(), self.expected_words);
            assert_eq!(self.basepri, 0x20);
            assert!(self.primask);
            crate::interrupt::mask_for_park_with(|mask| self.basepri = mask, || {});
        }

        fn enable_interrupts(&mut self) {
            assert_eq!(self.basepri, 0x40);
            assert!(self.primask);
            self.primask = false;
        }

        fn wait(&mut self) -> ! {
            assert!(!self.primask);
            panic!("parked");
        }
    }

    #[test]
    fn records_before_unmasking_and_preserves_a_previous_terminal_record() {
        let _page = PAGE_LOCK.lock().unwrap();
        for (expected_words, expected_file) in [
            ([CoreState::Panicked.word(), 0, 17, 0], "panic.rs"),
            ([CoreState::Fault.word(), 6, 42, 7], "first.rs"),
        ] {
            start(0);
            log_ends();
            if expected_words[0] == CoreState::Fault.word() {
                record(0, CoreState::Fault, 6, 42, 7, |core| {
                    write_file(core, "first.rs")
                });
            }
            let mut regs = Fake {
                expected_words,
                basepri: 0x20,
                primask: false,
            };
            let parked = catch_unwind(AssertUnwindSafe(|| {
                super::handle(&mut regs, || record_panicked(Some(("panic.rs", 17))))
            }))
            .unwrap_err();
            assert_eq!(parked.downcast_ref::<&str>(), Some(&"parked"));
            // The default handler gives up the log claim; `record_panic` alone does not.
            assert_eq!(log_ends(), [0]);
            assert_eq!(words(), expected_words);
            assert_eq!(file(0), expected_file);
        }
    }
}
