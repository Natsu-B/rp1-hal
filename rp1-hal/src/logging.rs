use crate::{Error, gpio, poll, write};
use core::{
    fmt::{self, Write},
    sync::atomic::{AtomicBool, AtomicU32, Ordering, compiler_fence},
};

// Ordinary statics are per core (DSRAM, where RMW atomics work), so both are this core's own.
/// Set while this core's code holds or is taking the lock. A call that finds it set is running
/// inside that holder (a handler that interrupted it, or a `Display` impl it is formatting) and
/// must neither wait nor take the lock: the holder cannot continue until this call returns.
static IN_LOG: AtomicBool = AtomicBool::new(false);
static DROPPED: AtomicU32 = AtomicU32::new(0);
/// Set once this core has tried the line feed that follows the other core's end inside a message.
static FRESH_LINE: AtomicBool = AtomicBool::new(false);

// The values of `Logger::want`.
const IDLE: u32 = 0;
const WANTS: u32 = 1;
/// The core ended (stop, panic or fault) while it held or was taking the lock. Its IN_LOG stays
/// set, so it never takes the lock again in this firmware epoch and the word stays `ENDED`.
const ENDED: u32 = 2;

/// Messages this core dropped because the log was busy: all those logged while this core was
/// already writing one, and those a handler logged while the other core was writing.
pub fn dropped() -> u32 {
    DROPPED.load(Ordering::Relaxed)
}

/// Whether this core's code is inside [`Logger::write`] (holding or taking the lock), for a
/// lab witness read from a handler of this core (`lab/log-end`).
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn __in_log() -> bool {
    IN_LOG.load(Ordering::Relaxed)
}

/// Single-writer-per-word Peterson lock: all accesses compile to loads/stores, never RMW.
#[repr(C)]
pub struct Logger {
    want: [AtomicU32; 2],
    turn: AtomicU32,
    ready: AtomicU32,
}
unsafe impl rp1_proto::SharedSafe for Logger {}
impl Logger {
    /// # Safety
    /// Only the generated `rp1::log` module may construct a `Logger`: it exists exactly when the
    /// declaration gives UART0 and GPIO14/15 to the log (`log = { sink = "uart0" }`), and that
    /// declaration cannot also hand UART0 or those pins to a driver. One instance per image, in
    /// `.shared`; a second `Logger` would bypass both the ownership and the Peterson lock.
    pub const unsafe fn new() -> Self {
        Self {
            want: [const { AtomicU32::new(0) }; 2],
            turn: AtomicU32::new(0),
            ready: AtomicU32::new(0),
        }
    }
    /// Called by proc0 before launching proc1. Owns UART0 and pins 14/15 for the image lifetime.
    pub fn init(
        &'static self,
        _core: &mut rp1_rt::Proc0,
        baud: fugit::HertzU32,
    ) -> Result<(), Error> {
        if self.ready.load(Ordering::Acquire) != 0 {
            return Err(Error::Precondition);
        }
        // Divisors come from the clk_uart rate read back from the registers.
        let uart_hz = crate::clocks::uart_hz().ok_or(Error::Precondition)?;
        write(0x4001_7004, 1 << 19);
        for pin in [14, 15] {
            write(gpio::ctrl(pin), 4);
            write(gpio::pad(pin), 0x46);
        }
        // The bring-up fails on the baud rate or on one of its bounded waits.
        crate::uart::start::<false>(
            &mut crate::linux_blocks::Mmio,
            0,
            fugit::HertzU32::from_raw(uart_hz),
            baud,
        )
        .map_err(|error| match error {
            crate::uart::Error::Invalid => Error::Invalid,
            crate::uart::Error::Timeout => Error::Timeout,
            _ => Error::Hardware,
        })?;
        self.ready.store(1, Ordering::Release);
        Ok(())
    }
    /// Writes one message to UART0 without masking interrupts. Main code waits for the other
    /// core's message to finish. A handler never waits for the other core. A message logged
    /// while this core is already writing one (from a handler, or from a `Display` impl the
    /// outer message is formatting) is never written. A message that is not written is dropped,
    /// counted in [`dropped`], and `Ok` is returned.
    /// Interrupts stay enabled, so the other core may wait while a holder is preempted, and a
    /// handler that gets the lock transmits inside the handler.
    ///
    /// Main code waits without a deadline: a deadline would drop messages behind a holder that
    /// is only preempted. A core that stops, panics or faults inside a message gives up its
    /// claim at its end ([`end_of_core`](Self::end_of_core)), on the paths of rp1-rt that
    /// reach it. The cut message is never finished. The ended core writes no more messages in
    /// this firmware epoch: its handlers that still run drop theirs.
    ///
    /// After such an end, the first message of the other core that is sent begins with one line
    /// feed, a best-effort separator. It ends the cut line, or, if the ended core had sent no
    /// byte of its message or its last byte was a line feed, it is an empty line; it can
    /// also end this core's own unfinished line (a message without a final line feed). If
    /// the end came while that core was only taking the lock, this core may already be past
    /// it and sees the end on a later message. It is tried once: if the UART does not take it
    /// within the bounded wait, that message returns `fmt::Error` and no separator follows.
    pub fn write(&self, args: fmt::Arguments<'_>) -> fmt::Result {
        if self.ready.load(Ordering::Acquire) == 0 {
            return Err(fmt::Error);
        }
        #[cfg(target_arch = "arm")]
        let core = (unsafe { crate::pac::core_control::CORE_ID.read_volatile() } & 1) as usize;
        #[cfg(not(target_arch = "arm"))]
        let core = 0usize;
        if !self.lock_or_count_drop(core, rp1_rt::interrupt::in_handler()) {
            return Ok(());
        }
        struct Sink;
        impl Write for Sink {
            // One copy, also for the line feed below.
            #[inline(never)]
            fn write_str(&mut self, s: &str) -> fmt::Result {
                for b in s.bytes() {
                    poll(0x4003_0018, 1 << 5, 0).map_err(|_| fmt::Error)?;
                    write(0x4003_0000, u32::from(b));
                }
                Ok(())
            }
        }
        let mut result = Ok(());
        // The other core ended inside a message: its cut line gets no more bytes. The word
        // stays ENDED for good, so this load sees it once the lock's acquire load has (when
        // ENDED let the lock in) or on a later message (when that core ended while only
        // taking the lock after this one had it).
        if self.want[1 - core].load(Ordering::Relaxed) == ENDED
            && !FRESH_LINE.load(Ordering::Relaxed)
        {
            // Set before the byte, which is smaller than after it (measured): a line feed that
            // times out is not tried again.
            FRESH_LINE.store(true, Ordering::Relaxed);
            result = Sink.write_str("\n");
        }
        let result = result.and_then(|()| Sink.write_fmt(args));
        self.unlock(core);
        result
    }
    /// For rp1-rt's terminal paths (stop, panic, fault) through the generated
    /// `__rp1_log_end`. When this core's code was inside [`write`](Self::write), gives up its
    /// claim so that the other core's main code does not wait for it forever.
    ///
    /// A context that preempts this one also finds IN_LOG set and never touches `want`, so
    /// `want` stays `ENDED`. Whatever preempted the writer returned before this runs, so IN_LOG
    /// set means a writer below this context.
    ///
    /// # Safety
    /// `core` is the number of the calling core, and neither the caller nor any context of
    /// this core that it interrupted ever continues. A writer that continued would write
    /// beside the other core and later store `IDLE` over `ENDED`.
    #[doc(hidden)]
    pub unsafe fn end_of_core(&self, core: u32) {
        // A word per branch, not an index: the fault path's static stack check follows
        // constant store addresses only.
        let want = if core == 0 {
            &self.want[0]
        } else {
            &self.want[1]
        };
        // This core's own flag: program order is enough to read it.
        if IN_LOG.load(Ordering::Relaxed) {
            want.store(ENDED, Ordering::Release);
        }
    }
    fn lock_or_count_drop(&self, core: usize, in_handler: bool) -> bool {
        let taken = self.lock(core, in_handler);
        if !taken {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
        taken
    }
    /// Takes the lock for `core`; a handler tries once. `false`: not taken.
    fn lock(&self, core: usize, in_handler: bool) -> bool {
        // Main code is refused too: a nested call would share the holder's `want` and clear it
        // in its own unlock, letting the other core in mid-message.
        if IN_LOG.load(Ordering::Acquire) {
            return false;
        }
        IN_LOG.store(true, Ordering::Release);
        // A handler between this store and the `want` store must already see IN_LOG, or its
        // unlock would clear our `want`. A handler before this store has cleared IN_LOG again
        // by the time it returns, so what the load above saw still holds.
        compiler_fence(Ordering::SeqCst);
        let other = 1 - core;
        self.want[core].store(WANTS, Ordering::Release);
        self.turn.store(other as u32, Ordering::Release);
        rp1_proto::barrier();
        while self.want[other].load(Ordering::Acquire) == WANTS
            && self.turn.load(Ordering::Acquire) == other as u32
        {
            if in_handler {
                self.unlock(core);
                return false;
            }
            core::hint::spin_loop();
        }
        true
    }
    fn unlock(&self, core: usize) {
        self.want[core].store(IDLE, Ordering::Release);
        IN_LOG.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    // On a host IN_LOG is one static shared by all tests, so they take turns.
    static IN_LOG_USERS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn handlers_never_wait_and_main_code_waits_for_the_other_core() {
        let _turn = IN_LOG_USERS.lock().unwrap();
        let log = unsafe { Logger::new() };
        let wants = |core: usize| log.want[core].load(Ordering::Acquire) == WANTS;
        assert!(log.lock(0, true));
        log.unlock(0);

        // A handler that interrupted this core's message leaves the lock alone, and so does a
        // message logged by the one being formatted.
        assert!(log.lock(0, false));
        for in_handler in [true, false] {
            assert!(!log.lock(0, in_handler));
            assert!(wants(0) && IN_LOG.load(Ordering::Acquire));
        }
        log.unlock(0);

        // The other core is writing: a handler backs out, main code waits until it is done.
        log.want[1].store(WANTS, Ordering::Release);
        log.turn.store(0, Ordering::Release);
        assert!(!log.lock(0, true));
        assert!(!wants(0) && !IN_LOG.load(Ordering::Acquire));
        std::thread::scope(|s| {
            let main = s.spawn(|| log.lock(0, false));
            while !wants(0) {}
            assert!(!main.is_finished());
            log.want[1].store(IDLE, Ordering::Release);
            assert!(main.join().unwrap());
        });
        // IN_LOG is a static: the next test must find it clear.
        log.unlock(0);
    }

    #[test]
    fn only_a_refused_message_is_counted_as_dropped() {
        let _turn = IN_LOG_USERS.lock().unwrap();
        let log = unsafe { Logger::new() };
        let before = dropped();
        assert!(log.lock_or_count_drop(0, false));
        assert_eq!(dropped(), before);
        assert!(!log.lock_or_count_drop(0, true));
        assert!(!log.lock_or_count_drop(0, false));
        assert_eq!(dropped(), before + 2);
        log.unlock(0);
        assert!(log.lock_or_count_drop(0, true));
        assert_eq!(dropped(), before + 2);
        log.unlock(0);
    }

    // A model of `lock`..`unlock`, one load or store per step, so that a test can try every
    // interleaving. `the_model_matches_lock_and_unlock` ties its results to the real code; the
    // order of the stores cannot be observed on a host and must be kept equal by hand.

    /// The words the lock uses. On the device each core has its own IN_LOG.
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
    struct Words {
        in_log: [bool; 2],
        want: [u32; 2],
        turn: usize,
    }
    const UNUSED: Words = Words {
        in_log: [false; 2],
        want: [IDLE; 2],
        turn: 0,
    };

    /// The next load or store of one caller.
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
    enum Next {
        CheckInLog,
        SetInLog,
        SetWant,
        SetTurn,
        ReadWant,
        ReadTurn,
        /// The start of `unlock`. `taken`: the caller holds the lock until this store; otherwise
        /// it is a handler backing out.
        ClearWant {
            taken: bool,
        },
        ClearInLog {
            taken: bool,
        },
        Done {
            taken: bool,
        },
        /// A terminal path (stop, panic or fault) of this core, not yet entered. It never
        /// returns, so once entered every lower level of its core is frozen for good (unless
        /// the caller `returns`, which no terminal path of rp1-rt does). `release`: the path
        /// calls `end`; without it, it parks at once.
        EndNotEntered {
            release: bool,
        },
        /// `end`'s load of IN_LOG.
        EndCheckInLog,
        /// `end`'s store of `ENDED`.
        EndSetWant,
        /// Parked.
        Ended,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
    struct Caller {
        core: usize,
        /// A caller preempts the lower levels of its core. Main code has level 0.
        level: u8,
        in_handler: bool,
        /// Set for a message logged by a `Display` impl: the level of the caller that formats
        /// it. Such a call can only begin while that caller holds the lock.
        nested_in: Option<u8>,
        /// An end that returns to what it interrupted (a recorder called from a handler).
        returns: bool,
        next: Next,
    }
    impl Caller {
        fn new(core: usize, level: u8, in_handler: bool) -> Self {
            Self {
                core,
                level,
                in_handler,
                nested_in: None,
                returns: false,
                next: Next::CheckInLog,
            }
        }
        /// A message logged from main code while main code (level 0) formats its own message.
        fn nested_in_main(core: usize, level: u8) -> Self {
            Self {
                nested_in: Some(0),
                ..Self::new(core, level, false)
            }
        }
        /// The terminal path of `core` at `level`; `release`: with `end`, else without it.
        fn end(core: usize, level: u8, release: bool) -> Self {
            Self {
                next: Next::EndNotEntered { release },
                ..Self::new(core, level, false)
            }
        }
        /// An end that returns afterwards, so what it interrupted continues.
        fn returning_end(core: usize, level: u8, release: bool) -> Self {
            Self {
                returns: true,
                ..Self::end(core, level, release)
            }
        }
        fn is_end(&self) -> bool {
            matches!(
                self.next,
                Next::EndNotEntered { .. } | Next::EndCheckInLog | Next::EndSetWant | Next::Ended
            )
        }
        fn holds_lock(&self) -> bool {
            self.next == Next::ClearWant { taken: true }
        }
        fn is_done(&self) -> bool {
            matches!(self.next, Next::Done { .. })
        }
        fn has_started(&self) -> bool {
            !matches!(self.next, Next::CheckInLog | Next::EndNotEntered { .. })
        }
        /// Performs the next load or store. `false`: main code that keeps spinning, or done.
        fn step(&mut self, words: &mut Words) -> bool {
            let (core, other, in_handler) = (self.core, 1 - self.core, self.in_handler);
            let ended = if self.returns {
                Next::Done { taken: false }
            } else {
                Next::Ended
            };
            self.next = match self.next {
                Next::CheckInLog if words.in_log[core] => Next::Done { taken: false },
                Next::CheckInLog => Next::SetInLog,
                Next::SetInLog => {
                    words.in_log[core] = true;
                    Next::SetWant
                }
                Next::SetWant => {
                    words.want[core] = WANTS;
                    Next::SetTurn
                }
                Next::SetTurn => {
                    words.turn = other;
                    Next::ReadWant
                }
                Next::ReadWant if words.want[other] == WANTS => Next::ReadTurn,
                Next::ReadWant => Next::ClearWant { taken: true },
                Next::ReadTurn if words.turn != other => Next::ClearWant { taken: true },
                Next::ReadTurn if in_handler => Next::ClearWant { taken: false },
                // Another turn of the spin loop reads the same `turn` again unless the other
                // core's `want` has cleared, so only then is it a step.
                Next::ReadTurn if words.want[other] != WANTS => Next::ReadWant,
                Next::ReadTurn | Next::Done { .. } => return false,
                Next::ClearWant { taken } => {
                    words.want[core] = IDLE;
                    Next::ClearInLog { taken }
                }
                Next::ClearInLog { taken } => {
                    words.in_log[core] = false;
                    Next::Done { taken }
                }
                Next::EndNotEntered { release: false } => ended,
                Next::EndNotEntered { release: true } => Next::EndCheckInLog,
                Next::EndCheckInLog if words.in_log[core] => Next::EndSetWant,
                Next::EndCheckInLog => ended,
                Next::EndSetWant => {
                    words.want[core] = ENDED;
                    ended
                }
                Next::Ended => return false,
            };
            true
        }
    }

    /// Runs the real `lock`/`unlock` alone from every starting state and compares the words and
    /// the result with the model's.
    #[test]
    fn the_model_matches_lock_and_unlock() {
        let _turn = IN_LOG_USERS.lock().unwrap();
        let log = unsafe { Logger::new() };
        // The host's single IN_LOG stands for the IN_LOG of the core under test.
        let real_words = |core: usize| {
            let mut words = UNUSED;
            words.in_log[core] = IN_LOG.load(Ordering::Relaxed);
            words.want = [0, 1].map(|c| log.want[c].load(Ordering::Relaxed));
            words.turn = log.turn.load(Ordering::Relaxed) as usize;
            words
        };
        for case in 0..48 {
            let bit = |n: u32| case >> n & 1 == 1;
            let (core, in_handler, in_log, turn) =
                (usize::from(bit(0)), bit(1), bit(2), usize::from(bit(3)));
            let other_want = [IDLE, WANTS, ENDED][case as usize >> 4];
            let mut words = UNUSED;
            words.in_log[core] = in_log;
            words.want[1 - core] = other_want;
            words.turn = turn;
            IN_LOG.store(in_log, Ordering::Relaxed);
            log.want[core].store(IDLE, Ordering::Relaxed);
            log.want[1 - core].store(other_want, Ordering::Relaxed);
            log.turn.store(turn as u32, Ordering::Relaxed);

            let mut model = Caller::new(core, 0, in_handler);
            while !model.holds_lock() && model.step(&mut words) {}
            if !model.holds_lock() && !model.is_done() {
                // The real `lock` would spin forever here; the model must have a reason to.
                assert!(!in_handler && other_want == WANTS, "case {case}");
                continue;
            }
            assert_eq!(
                log.lock(core, in_handler),
                model.holds_lock(),
                "case {case}"
            );
            assert_eq!(real_words(core), words, "case {case}");
            if model.holds_lock() {
                log.unlock(core);
                while model.step(&mut words) {}
                assert_eq!(real_words(core), words, "case {case}");
            }
        }
        IN_LOG.store(false, Ordering::Relaxed);
    }

    /// Every schedule of five callers that each log at most once: on core 0 main code, a
    /// message logged while that one is formatted, a handler and a handler that preempts it, and
    /// main code on core 1.
    #[test]
    fn every_interleaving_keeps_exclusion_and_handlers_never_wait() {
        let callers = [
            Caller::new(0, 0, false),
            Caller::nested_in_main(0, 1),
            Caller::new(0, 2, true),
            Caller::new(0, 3, true),
            Caller::new(1, 0, false),
        ];
        let mut todo = std::vec![(UNUSED, callers)];
        let mut seen = std::collections::HashSet::new();
        let mut handler_results = std::collections::HashSet::new();
        let mut nested_results = std::collections::HashSet::new();
        while let Some(state @ (words, callers)) = todo.pop() {
            if !seen.insert(state) {
                continue;
            }
            let holders = callers.iter().filter(|c| c.holds_lock()).count();
            assert!(holders <= 1, "two callers hold the lock: {state:?}");

            let mut stuck = true;
            for (i, caller) in callers.iter().enumerate() {
                let preempted = callers.iter().any(|c| {
                    c.core == caller.core
                        && c.level > caller.level
                        && c.has_started()
                        && !c.is_done()
                });
                let formatter_holds_lock = caller.nested_in.is_none_or(|level| {
                    callers
                        .iter()
                        .any(|c| c.core == caller.core && c.level == level && c.holds_lock())
                });
                if preempted || !(caller.has_started() || formatter_holds_lock) {
                    continue;
                }
                let (mut words, mut callers) = state;
                if callers[i].step(&mut words) {
                    todo.push((words, callers));
                    stuck = false;
                } else {
                    let spins = !caller.is_done();
                    assert!(!spins || !caller.in_handler, "a handler waits: {state:?}");
                }
            }
            // No schedule loops (a caller only goes back to ReadWant after another one advanced),
            // so main code always gets the lock if no reachable state is stuck short of the end.
            if stuck {
                let released = Words {
                    turn: UNUSED.turn,
                    ..words
                };
                assert_eq!(released, UNUSED, "{state:?}");
                for caller in callers {
                    match caller.next {
                        Next::Done { taken } if caller.in_handler => {
                            handler_results.insert((caller.level, taken));
                        }
                        // The formatter may also finish before the nested message is logged.
                        next if caller.nested_in.is_some() => {
                            nested_results.insert(next);
                        }
                        next => assert_eq!(next, Next::Done { taken: true }, "{state:?}"),
                    }
                }
            }
        }
        // Both handlers were seen to log and to drop: the schedules are not all of one kind.
        assert_eq!(handler_results.len(), 4);
        // A nested message is always dropped.
        let nested_results = std::vec::Vec::from_iter(nested_results);
        assert!(nested_results.contains(&Next::Done { taken: false }));
        assert!(nested_results.len() <= 2 && !nested_results.contains(&Next::Done { taken: true }));
    }

    /// What [`explore`] found over all schedules.
    #[derive(Debug, Default)]
    struct Explored {
        /// Some schedule left core 0's main code waiting forever.
        stranded: bool,
        /// Some schedule had two callers that are not frozen holding the lock, or an `ENDED`
        /// word of a core without an entered end or without IN_LOG set.
        broken: bool,
        /// Some schedule had a frozen holder while the other core held the lock.
        cut_while_holding: bool,
    }

    /// Every schedule of `callers`, of which core 1 ends at least once and core 0 survives. A
    /// caller below an entered end of its core never steps again. Core 0's callers log once
    /// each and must all finish, its main code with the lock, and no handler may wait.
    fn explore<const N: usize>(callers: [Caller; N]) -> Explored {
        let mut todo = std::vec![(UNUSED, callers)];
        let mut seen = std::collections::HashSet::new();
        let mut found = Explored::default();
        while let Some(state @ (words, callers)) = todo.pop() {
            if !seen.insert(state) {
                continue;
            }
            let ended = |core: usize| {
                callers
                    .iter()
                    .any(|c| c.core == core && c.is_end() && c.has_started())
            };
            // Frozen: below an entered terminal path of its core. It never takes another step.
            let frozen = |caller: &Caller| {
                callers.iter().any(|c| {
                    c.core == caller.core && c.is_end() && c.has_started() && c.level > caller.level
                })
            };
            let live_holders = callers
                .iter()
                .filter(|c| c.holds_lock() && !frozen(c))
                .count();
            found.broken |= live_holders > 1;
            for core in [0, 1] {
                // The ended core never takes the lock again, so the word stays ENDED.
                found.broken |= words.want[core] == ENDED && !(words.in_log[core] && ended(core));
            }
            // A message cut by the end: the other core holds the lock only after `ENDED`, which
            // makes it start on a fresh line.
            if callers.iter().any(|c| c.holds_lock() && frozen(c))
                && let Some(survivor) = callers.iter().find(|c| c.holds_lock() && !frozen(c))
            {
                assert_eq!(words.want[1 - survivor.core], ENDED, "{state:?}");
                found.cut_while_holding = true;
            }

            let mut stuck = true;
            for (i, caller) in callers.iter().enumerate() {
                let preempted = callers.iter().any(|c| {
                    c.core == caller.core
                        && c.level > caller.level
                        && c.has_started()
                        && !c.is_done()
                });
                if preempted {
                    continue;
                }
                let (mut words, mut callers) = state;
                if callers[i].step(&mut words) {
                    todo.push((words, callers));
                    stuck = false;
                } else {
                    let spins = !caller.is_done() && !caller.is_end();
                    assert!(!spins || !caller.in_handler, "a handler waits: {state:?}");
                }
            }
            if stuck {
                for caller in callers.iter().filter(|c| c.core == 0) {
                    let finished = if caller.in_handler {
                        caller.is_done()
                    } else {
                        caller.next == Next::Done { taken: true }
                    };
                    found.stranded |= !finished;
                }
            }
        }
        found
    }

    /// Core 1 ends at any point of its main code's message, from a terminal path in a handler
    /// (a stop inside the message's `Display` impl is the same freeze, one level lower). After
    /// the end a higher handler of core 1 may still log, and core 0's main code and a handler
    /// log once each. `release`: the end calls `end`.
    fn explore_end_of_core(release: bool) -> Explored {
        explore([
            Caller::new(1, 0, false),
            Caller::end(1, 1, release),
            Caller::new(1, 2, true),
            Caller::new(0, 0, false),
            Caller::new(0, 1, true),
        ])
    }

    /// Without `end`, a core that ends inside a message leaves the other core's main code
    /// waiting forever.
    #[test]
    fn without_end_a_core_that_ends_inside_a_message_strands_the_other() {
        let found = explore_end_of_core(false);
        assert!(found.stranded && !found.broken, "{found:?}");
    }

    #[test]
    fn with_end_the_other_core_always_logs_and_never_shares_the_lock() {
        let found = explore_end_of_core(true);
        assert!(
            !found.stranded && !found.broken && found.cut_while_holding,
            "{found:?}"
        );
    }

    /// A first end that finds core 1 idle leaves it free to log: a handler above it still runs
    /// and may hold the lock when a second end cuts it. The second end gives that claim up.
    #[test]
    fn a_second_end_gives_up_a_handler_that_it_cuts() {
        for release in [true, false] {
            let found = explore([
                Caller::end(1, 1, true),
                Caller::new(1, 2, true),
                Caller::end(1, 3, release),
                Caller::new(0, 0, false),
            ]);
            assert!(!found.broken, "{found:?}");
            assert_eq!(found.stranded, !release, "{found:?}");
            assert_eq!(found.cut_while_holding, release, "{found:?}");
        }
    }

    /// Why only ends that never return give the claim up: an end that returns to the writer it
    /// interrupted lets both cores write, and the writer's unlock later stores `IDLE` over
    /// `ENDED`. A returning recorder that leaves the claim alone is only another handler.
    #[test]
    fn an_end_that_returns_must_not_give_up_the_claim() {
        for release in [true, false] {
            let found = explore([
                Caller::new(1, 0, false),
                Caller::returning_end(1, 1, release),
                Caller::new(0, 0, false),
            ]);
            assert_eq!(found.broken, release, "{found:?}");
            assert!(!found.stranded, "{found:?}");
        }
    }

    /// Runs the real `end` of either core from every starting state and compares it with the
    /// model's; the other core's word never changes.
    #[test]
    fn the_model_matches_end() {
        let _turn = IN_LOG_USERS.lock().unwrap();
        let log = unsafe { Logger::new() };
        for core in [0, 1] {
            for in_log in [false, true] {
                for want in [IDLE, WANTS] {
                    let mut words = UNUSED;
                    words.in_log[core] = in_log;
                    words.want[core] = want;
                    words.want[1 - core] = WANTS;
                    IN_LOG.store(in_log, Ordering::Relaxed);
                    log.want[core].store(want, Ordering::Relaxed);
                    log.want[1 - core].store(WANTS, Ordering::Relaxed);
                    let mut model = Caller::end(core, 1, true);
                    while model.step(&mut words) {}
                    unsafe { log.end_of_core(core as u32) };
                    assert_eq!(IN_LOG.load(Ordering::Relaxed), words.in_log[core]);
                    let real = [0, 1].map(|c| log.want[c].load(Ordering::Relaxed));
                    assert_eq!(real, words.want, "core {core}");
                }
            }
        }
        IN_LOG.store(false, Ordering::Relaxed);
        log.want[0].store(IDLE, Ordering::Relaxed);
        log.want[1].store(IDLE, Ordering::Relaxed);
    }

    /// After the other core ended inside a message, this core's first message begins with a
    /// line feed, and only the first.
    #[test]
    fn the_first_message_after_a_cut_starts_a_fresh_line() {
        use crate::test_mmio::{Trace, record};
        let _turn = IN_LOG_USERS.lock().unwrap();
        let log = unsafe { Logger::new() };
        log.ready.store(1, Ordering::Relaxed);
        let sent = |log: &Logger| {
            let trace = record(Trace::default(), || {
                assert_eq!(log.write(format_args!("ab")), Ok(()));
            });
            std::vec::Vec::from_iter(
                trace
                    .writes
                    .iter()
                    .filter(|(address, _)| *address == 0x4003_0000)
                    .map(|&(_, byte)| byte as u8),
            )
        };
        FRESH_LINE.store(false, Ordering::Relaxed);
        assert_eq!(sent(&log), b"ab");
        // Core 1 ended inside a message: it holds `ENDED` and the turn.
        log.want[1].store(ENDED, Ordering::Relaxed);
        log.turn.store(1, Ordering::Relaxed);
        assert_eq!(sent(&log), b"\nab");
        assert_eq!(sent(&log), b"ab");
        assert!(!IN_LOG.load(Ordering::Relaxed));
        FRESH_LINE.store(false, Ordering::Relaxed);
    }
}
