//! This firmware's status words on the link page ([`rp1_proto::status`]), for Linux.
//!
//! The startup code begins a new `EPOCH` and marks each core running before its `main`. A core
//! then ends in one terminal state via [`stop`], [`record_panic`] or a fault. The
//! details (reason, line, file) are written before the state, and a terminal state is never
//! overwritten, so Linux can trust the details of the first terminal state it reads.
//! The default panic handler gives up the log claim, calls [`record_panic`], then parks the
//! context; a custom one calls [`record_panic`] and ends in [`park`]. A panic before the
//! startup code marked the core running is not recorded.
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use rp1_proto::{
    barrier,
    status::{self as s, CoreState},
};

#[cfg(all(
    feature = "default-panic-handler",
    any(test, all(target_arch = "arm", target_os = "none"))
))]
mod panic_handler;

/// Compile-time check for firmware that declares a link.
#[cfg(feature = "link-wake")]
#[doc(hidden)]
pub const __REQUIRES_LINK_WAKE: () = ();

/// This core's number (0 = proc0). `.bss` has one copy per core.
static CORE: AtomicU32 = AtomicU32::new(0);

// Plain word loads and stores: no exclusive access touches shared SRAM.
#[cfg(all(target_arch = "arm", target_os = "none"))]
fn word(offset: usize) -> &'static AtomicU32 {
    unsafe { &*((rp1_proto::LINK_START as usize + offset) as *const AtomicU32) }
}
#[cfg(not(all(target_arch = "arm", target_os = "none")))]
fn word(offset: usize) -> &'static AtomicU32 {
    const WORDS: usize = rp1_proto::wire::CLEAR_END / 4 + 1;
    static PAGE: [AtomicU32; WORDS] = [const { AtomicU32::new(0) }; WORDS];
    &PAGE[offset / 4]
}
fn field(core: u32, offset: usize) -> &'static AtomicU32 {
    word(block(core) + offset)
}
/// The status block of `core`; any core other than 0 is proc1 (the startup code stores only 0
/// or 1). Without an index, the panic handler's path through here cannot panic again, which
/// keeps it free of recursion for the static stack bound (`stack-paths`).
fn block(core: u32) -> usize {
    let [proc0, proc1] = s::BLOCKS;
    if core == 0 { proc0 } else { proc1 }
}

/// This core's number, 0 for proc0. For the generated code of the declaration.
#[doc(hidden)]
pub fn __core() -> u32 {
    CORE.load(Relaxed)
}

/// Startup, before `main` and with interrupts masked. proc0 runs it before it can launch proc1.
#[cfg(any(test, all(target_arch = "arm", target_os = "none")))]
pub(crate) fn start(core: u32) {
    if core == 0 {
        init_epoch();
    }
    CORE.store(core, Relaxed);
    field(core, s::STATE).store(CoreState::Running.word(), Relaxed);
    barrier();
}

#[cfg(any(test, all(target_arch = "arm", target_os = "none")))]
fn init_epoch() {
    let old = word(s::EPOCH).load(Relaxed);
    let epoch = s::next_epoch(old, word(s::ABI).load(Relaxed) == s::ABI_VALUE);
    word(s::EPOCH).store(epoch - 1, Relaxed);
    barrier();
    for offset in (s::ABI + 4..rp1_proto::wire::CLEAR_END).step_by(4) {
        word(offset).store(0, Relaxed);
    }
    word(s::ABI).store(s::ABI_VALUE, Relaxed);
    barrier();
    word(s::EPOCH).store(epoch, Relaxed);
}

/// Liveness mark for Linux's `health` check: stores the TIMER µs (low 32 bits). Call it at
/// least once per declared `heartbeat.period_ms`, from main or a handler.
pub fn beat() {
    beat_with(CORE.load(Relaxed), timer_us);
}
// The read and the store share one critical section: otherwise a handler's beat between them
// would be overwritten by an older time.
fn beat_with(core: u32, now: impl FnOnce() -> u32) {
    critical_section::with(|_| field(core, s::BEAT).store(now(), Relaxed));
}
fn timer_us() -> u32 {
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    unsafe {
        // TIMER.TIMERAWL
        (0x400a_c028 as *const u32).read_volatile()
    }
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    0
}

/// Report a deliberate stop with `code`, then park this core in `wait_for_event`. The context
/// it runs in and every context of this core it interrupted are abandoned, so it also gives up
/// this core's claim on the declared log if the stop cut one of its messages.
pub fn stop(code: u32) -> ! {
    stop_with(code, wait_forever)
}
#[inline(always)]
fn stop_with(code: u32, wait: fn() -> !) -> ! {
    finish(
        CORE.load(Relaxed),
        CoreState::Stopped,
        code,
        0,
        0,
        clear_file,
    );
    wait()
}

/// Abandon the context this runs in, and every context of this core it interrupted: gives up
/// this core's claim on the declared log if one of them was inside a message, then waits for
/// events forever. For a custom panic handler, after [`record_panic`]. Unlike the default
/// panic handler it masks nothing: handlers that preempt the wait still run and return to it.
pub fn park() -> ! {
    park_with(wait_forever)
}
#[inline(always)]
fn park_with(wait: fn() -> !) -> ! {
    give_up_log();
    wait()
}

#[inline(always)]
fn wait_forever() -> ! {
    loop {
        crate::wait_for_event();
    }
}

/// [`end_log`] for this core. Only on a path that never returns to the context it runs in.
#[inline(always)]
pub(crate) fn give_up_log() {
    end_log(CORE.load(Relaxed));
}

/// Publish a deliberate stop before the vector owner delivers the terminal wake and parks.
/// It returns, so it leaves the log claim alone; the [`stop`] that must follow gives it up.
#[cfg(any(test, all(feature = "link-wake", feature = "test-hooks")))]
#[doc(hidden)]
pub fn __record_stop_before_park(code: u32) {
    record(
        CORE.load(Relaxed),
        CoreState::Stopped,
        code,
        0,
        0,
        clear_file,
    );
}

/// An immutable terminal record read from SRAM after its state is committed.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Terminal {
    pub epoch: u32,
    pub state: CoreState,
    pub reason: u32,
}

/// Scan before waiting for events, including when the vector owner starts late.
#[doc(hidden)]
pub fn terminal(core: u8) -> Option<Terminal> {
    terminal_inline(core)
}

/// [`terminal`], always inlined: the vector owner's per-iteration check stays in its caller's
/// ISRAM loop, while other callers keep the shared out-of-line copy.
#[doc(hidden)]
#[inline(always)]
pub fn terminal_inline(core: u8) -> Option<Terminal> {
    let epoch = word(s::EPOCH).load(Relaxed);
    if epoch == 0 || epoch & 1 != 0 || core > 1 {
        return None;
    }
    barrier();
    let state = CoreState::from_word(field(u32::from(core), s::STATE).load(Relaxed));
    if !state.is_terminal() {
        return None;
    }
    barrier();
    let reason = field(u32::from(core), s::REASON).load(Relaxed);
    barrier();
    (word(s::EPOCH).load(Relaxed) == epoch).then_some(Terminal {
        epoch,
        state,
        reason,
    })
}

/// Report a panic. For a panic handler; it does not park the core and returns.
///
/// It leaves the log claim alone: the caller may still be inside a message (a `Display` impl
/// that calls it). A custom panic handler ends in [`park`] or [`stop`], which give the claim
/// up; the default one gives it up before it parks.
///
/// With the `panic-location` feature it also records the file and line. That costs several KiB
/// of image (`docs/protocol.md` §9): reading `info` keeps every call site's
/// `fmt::Arguments` and the `Debug` code of every unwrapped error, which LTO otherwise removes.
pub fn record_panic(info: &core::panic::PanicInfo<'_>) {
    #[cfg(feature = "panic-location")]
    let location = Some(info.location().map_or(("", 0), |l| (l.file(), l.line())));
    #[cfg(not(feature = "panic-location"))]
    let location = {
        let _ = info;
        None
    };
    record_panicked(location);
}

/// The record of [`record_panic`] for both feature forms: with a file and line, or without
/// (the file field cleared). Like it, it leaves the log claim alone.
#[inline(always)]
fn record_panicked(location: Option<(&str, u32)>) {
    let core = CORE.load(Relaxed);
    match location {
        #[cfg(any(test, feature = "panic-location"))]
        Some((file, line)) => record(core, CoreState::Panicked, 0, line, 0, |core| {
            write_file(core, file)
        }),
        _ => record(core, CoreState::Panicked, 0, 0, 0, clear_file),
    }
}

#[cfg(any(test, feature = "panic-location"))]
#[inline]
fn write_file(core: u32, file: &str) {
    for (i, word) in s::file_words(file).into_iter().enumerate() {
        field(core, s::FILE + 4 * i).store(word, Relaxed);
    }
}

/// Report a fault: its exception number, stacked PC and CFSR. For rp1-rt's fault handlers,
/// which then park the faulting context or stop: like [`finish`], it gives up the log claim.
#[cfg(any(test, all(target_arch = "arm", target_os = "none")))]
pub(crate) fn record_fault(exception: u32, pc: u32, cfsr: u32) {
    finish(
        CORE.load(Relaxed),
        CoreState::Fault,
        exception,
        pc,
        cfsr,
        clear_file,
    );
}

#[inline(always)]
fn clear_file(core: u32) {
    // Write the fixed fields directly without a temporary file buffer on the fault stack.
    const { assert!(s::FILE_LEN == 20) };
    field(core, s::FILE).store(0, Relaxed);
    field(core, s::FILE + 4).store(0, Relaxed);
    field(core, s::FILE + 8).store(0, Relaxed);
    field(core, s::FILE + 12).store(0, Relaxed);
    field(core, s::FILE + 16).store(0, Relaxed);
}
/// The end of `core`: gives up its log claim ([`end_log`]), then [`record`]s the end. Only for
/// paths that never resume the context they run in or any context it interrupted ([`stop`]
/// and rp1-rt's fault handlers).
#[inline(always)]
fn finish(
    core: u32,
    state: CoreState,
    reason: u32,
    line: u32,
    aux: u32,
    write_file: impl FnOnce(u32),
) {
    // On every end, not only the first: a handler that still runs after a stop may log and end.
    end_log(core);
    record(core, state, reason, line, aux, write_file);
}

/// Records the first terminal state of `core` with its details; a later one changes nothing.
#[inline(always)]
fn record(
    core: u32,
    state: CoreState,
    reason: u32,
    line: u32,
    aux: u32,
    write_file: impl FnOnce(u32),
) {
    // A priority-1 fault can preempt a user critical section while STATE is still Running.
    crate::interrupt::__primask_free(|| {
        if field(core, s::STATE).load(Relaxed) != CoreState::Running.word() {
            return;
        }
        #[cfg(test)]
        crate::interrupt::test_model::interrupt_point(); // Model preemption after checking STATE.
        field(core, s::REASON).store(reason, Relaxed);
        field(core, s::LINE).store(line, Relaxed);
        field(core, s::AUX).store(aux, Relaxed);
        write_file(core);
        barrier();
        publish_state(core, state);
        #[cfg(any(test, feature = "link-wake"))]
        terminal_event(core);
    });
}

/// Gives up this core's claim on the declared log if the end cut one of its messages
/// (`rp1_hal::logging::Logger::end_of_core`, through the generated `__rp1_log_end`, empty
/// without a log). A new rp1-rt needs code generated by the matching rp1-build, which defines
/// the hook; older generated code fails to link with an undefined `__rp1_log_end`.
/// On a host the hook exists only in rp1-rt's unit tests, so another crate's host build that
/// keeps [`stop`] does not need generated code.
#[inline(always)]
fn end_log(core: u32) {
    #[cfg(any(test, all(target_arch = "arm", target_os = "none")))]
    {
        unsafe extern "Rust" {
            /// # Safety
            /// `core` is the calling core, and neither the caller nor any context of this core
            /// it interrupted ever continues: a cut message is never continued.
            fn __rp1_log_end(core: u32);
        }
        // SAFETY: `core` is this core's number, and every caller ([`finish`], [`park_with`],
        // the default panic handler) never returns to the context it runs in.
        unsafe { __rp1_log_end(core) }
    }
    #[cfg(not(any(test, all(target_arch = "arm", target_os = "none"))))]
    let _ = core;
}

/// The terminal state, complete in SRAM when this returns.
#[cfg(not(feature = "safety"))]
#[inline(always)]
fn publish_state(core: u32, state: CoreState) {
    field(core, s::STATE).store(state.word(), Relaxed);
    barrier();
}
/// With the safety outputs, the state goes through their gate: state, DSB, then FORCE
/// (`rp1_proto::safety::gate::end`). The declaration's generated code defines the hook.
#[cfg(feature = "safety")]
#[inline(always)]
fn publish_state(core: u32, state: CoreState) {
    unsafe extern "Rust" {
        fn __rp1_safety_end(core: u32, state: u32);
    }
    unsafe { __rp1_safety_end(core, state.word()) }
}

/// The status word `STATE` of `core`, for the safety outputs' gate: the gate loads and stores
/// the same atomic word as this module, never the word through another pointer.
///
/// # Safety
/// Only the safety gate may use this word, and only for loads and stores in its
/// state protocol. Never perform a read-modify-write on shared SRAM.
#[cfg(feature = "safety")]
#[doc(hidden)]
#[inline(always)]
pub unsafe fn __state_word(core: u32) -> &'static AtomicU32 {
    // Spelled out rather than through `field`: the gate's handlers are resident and call
    // nothing outside it (design §3.9 C-1).
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    {
        let [proc0, proc1] = s::BLOCKS;
        let block = if core == 0 { proc0 } else { proc1 };
        unsafe { &*((rp1_proto::LINK_START as usize + block + s::STATE) as *const AtomicU32) }
    }
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    field(core, s::STATE)
}

/// The link-page word at `offset`, for the lease of the safety outputs' monitor.
///
/// # Safety
/// Only the safety monitor, for the words of `rp1_proto::safety::lease::Word` with loads and
/// stores only, and to load `rp1_proto::link::SHM_STATUS`.
#[cfg(feature = "safety")]
#[doc(hidden)]
#[inline(always)]
pub unsafe fn __link_word(offset: usize) -> &'static AtomicU32 {
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    unsafe {
        &*((rp1_proto::LINK_START as usize + offset) as *const AtomicU32)
    }
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    word(offset)
}

#[cfg(any(test, feature = "link-wake"))]
#[inline(always)]
fn terminal_event(core: u32) {
    // Complete publication in SRAM before waking the surviving owner. Fault handlers
    // do not touch PCIe, and a fault in the owner itself may prevent delivery.
    #[cfg(test)]
    tests::observe_terminal_event(core);
    let _ = core;
    crate::send_event();
}

/// Host builds only: store a committed record (`epoch`, `state`, `reason`) of `core` in the host
/// status page that [`terminal`] reads, for host tests of other crates. The RP1 target has no
/// such function.
#[cfg(all(
    not(all(target_arch = "arm", target_os = "none")),
    any(test, feature = "test-hooks")
))]
#[doc(hidden)]
pub fn __host_record(core: u8, epoch: u32, state: CoreState, reason: u32) {
    word(s::EPOCH).store(epoch, Relaxed);
    field(u32::from(core), s::STATE).store(state.word(), Relaxed);
    field(u32::from(core), s::REASON).store(reason, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::{sync::Mutex, thread, time::Duration};

    /// The host page is one static: tests that use it run one at a time.
    pub(super) static PAGE_LOCK: Mutex<()> = Mutex::new(());

    std::thread_local! {
        static TERMINAL_EVENT: core::cell::Cell<Option<Terminal>> = const { core::cell::Cell::new(None) };
    }

    std::thread_local! {
        static LOG_ENDS: core::cell::RefCell<std::vec::Vec<u32>> = const { core::cell::RefCell::new(std::vec::Vec::new()) };
    }
    /// The hook that the generated code defines, here only noting the core it gets.
    #[unsafe(no_mangle)]
    fn __rp1_log_end(core: u32) {
        LOG_ENDS.with(|ends| ends.borrow_mut().push(core));
    }

    /// The cores the hook was called with since the last call, on this thread.
    pub(crate) fn log_ends() -> std::vec::Vec<u32> {
        LOG_ENDS.with(|ends| ends.take())
    }

    /// Runs a diverging terminal entry whose wait panics instead of waiting.
    fn parked(entry: impl FnOnce(fn() -> !)) {
        fn wait() -> ! {
            std::panic::panic_any("parked")
        }
        let parked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| entry(wait)));
        assert_eq!(parked.unwrap_err().downcast_ref::<&str>(), Some(&"parked"));
    }

    /// The entries that abandon their context give up the core's log claim, also after the
    /// first end (a handler that still runs after it may have been cut). The ones that return
    /// to their caller only record: it may be inside a message that it goes on writing.
    #[test]
    fn only_entries_that_never_return_give_up_the_log() {
        let _page = PAGE_LOCK.lock().unwrap();
        start(0);
        start(1);
        log_ends();
        parked(|wait| stop_with(5, wait));
        assert_eq!(log_ends(), [1]);
        assert_eq!(
            terminal(1).map(|t| (t.state, t.reason)),
            Some((CoreState::Stopped, 5))
        );
        parked(|wait| stop_with(6, wait));
        parked(|wait| park_with(wait));
        record_fault(6, 0, 0);
        assert_eq!(log_ends(), [1, 1, 1]);
        start(0);
        record_fault(6, 0, 0);
        assert_eq!(log_ends(), [0]);

        // Returning recorders: the panic recorder in both feature forms and the lab's stop
        // before its park.
        start(1);
        record_panicked(None);
        assert_eq!(terminal(1).map(|t| t.state), Some(CoreState::Panicked));
        start(1);
        record_panicked(Some(("panic.rs", 3)));
        assert_eq!(terminal(1).map(|t| t.state), Some(CoreState::Panicked));
        start(1);
        __record_stop_before_park(7);
        assert_eq!(
            terminal(1).map(|t| (t.state, t.reason)),
            Some((CoreState::Stopped, 7))
        );
        assert_eq!(log_ends(), []);
    }

    pub(super) fn observe_terminal_event(core: u32) {
        TERMINAL_EVENT.with(|event| event.set(terminal(core as u8)));
    }

    #[test]
    fn event_observes_committed_details_and_only_first_terminal() {
        let _page = PAGE_LOCK.lock().unwrap();
        start(0);
        start(1);
        let epoch = word(s::EPOCH).load(Relaxed);
        assert_eq!(terminal(1), None);
        finish(1, CoreState::Stopped, 42, 0, 0, clear_file);
        let record = Terminal {
            epoch,
            state: CoreState::Stopped,
            reason: 42,
        };
        TERMINAL_EVENT.with(|e| assert_eq!(e.take(), Some(record)));
        finish(1, CoreState::Fault, 6, 0x2000_0401, 1, clear_file);
        TERMINAL_EVENT.with(|e| assert_eq!(e.take(), None));
        assert_eq!(terminal(1), Some(record));
        start(0);
        assert_eq!(terminal(1), None);
    }

    pub(super) fn read(core: u32, offset: usize) -> u32 {
        field(core, offset).load(Relaxed)
    }

    #[cfg(feature = "safety")]
    std::thread_local! {
        /// With `safety`: the core's details as the hook saw them, when it was called.
        static SAFETY_END: core::cell::Cell<Option<(u32, u32, u32)>> = const { core::cell::Cell::new(None) };
    }
    /// The hook as generated code defines it: here only the state store of the gate's `end`.
    #[cfg(feature = "safety")]
    #[unsafe(no_mangle)]
    fn __rp1_safety_end(core: u32, state: u32) {
        SAFETY_END.with(|end| end.set(Some((core, state, read(core, s::REASON)))));
        field(core, s::STATE).store(state, Relaxed);
    }

    #[cfg(feature = "safety")]
    #[test]
    fn with_safety_the_state_goes_through_the_hook_after_the_details() {
        let _page = PAGE_LOCK.lock().unwrap();
        start(1);
        finish(1, CoreState::Panicked, 7, 0, 0, clear_file);
        assert_eq!(
            SAFETY_END.with(|end| end.take()),
            Some((1, CoreState::Panicked.word(), 7))
        );
        assert_eq!(read(1, s::STATE), CoreState::Panicked.word());
        // A terminal state is final: no second call.
        finish(1, CoreState::Fault, 6, 0, 0, clear_file);
        assert_eq!(SAFETY_END.with(|end| end.take()), None);
    }
    pub(super) fn file(core: u32) -> std::string::String {
        let words = core::array::from_fn(|i| read(core, s::FILE + 4 * i));
        let mut bytes = [0; s::FILE_LEN];
        let n = s::file_bytes(&words, &mut bytes);
        std::string::String::from_utf8(bytes[..n].to_vec()).unwrap()
    }

    #[test]
    fn epoch_counts_boots_and_clears_the_blocks() {
        let _page = PAGE_LOCK.lock().unwrap();
        word(s::ABI).store(0, Relaxed);
        word(s::EPOCH).store(7, Relaxed);
        field(1, s::LINE).store(99, Relaxed);
        start(0);
        assert_eq!(word(s::EPOCH).load(Relaxed), 2);
        assert_eq!(word(s::ABI).load(Relaxed), s::ABI_VALUE);
        assert_eq!(read(1, s::LINE), 0);
        assert_eq!(read(0, s::STATE), CoreState::Running.word());
        start(0);
        assert_eq!(word(s::EPOCH).load(Relaxed), 4);
        // A start that stopped half way (odd) is not counted again.
        word(s::EPOCH).store(5, Relaxed);
        start(0);
        assert_eq!(word(s::EPOCH).load(Relaxed), 6);
        // 0 is never valid: the start-up words zeroed at image load must match no boot.
        for old in [0xffff_fffe, 0xffff_ffff] {
            word(s::EPOCH).store(old, Relaxed);
            start(0);
            assert_eq!(word(s::EPOCH).load(Relaxed), 2, "{old:#x}");
        }
    }

    #[test]
    fn status_only_initialization_clears_reserved_words() {
        let _page = PAGE_LOCK.lock().unwrap();
        for offset in (0x44..=0x200).step_by(4) {
            word(offset).store(u32::MAX, Relaxed);
        }
        init_epoch();
        assert_eq!(word(0x44).load(Relaxed), 0x0204_4c52);
        for offset in (0x48..=0x1fc).step_by(4) {
            assert_eq!(word(offset).load(Relaxed), 0, "offset {offset:#x}");
        }
        assert_eq!(word(0x200).load(Relaxed), u32::MAX);
    }

    #[test]
    fn proc0_clears_the_mailbox_and_reserved_words_before_startup() {
        let _page = PAGE_LOCK.lock().unwrap();
        for offset in (0x44..=0x200).step_by(4) {
            word(offset).store(17, Relaxed);
        }
        start(0);
        assert_eq!(word(0x44).load(Relaxed), s::ABI_VALUE);
        for offset in (0x48..=0x1fc).step_by(4) {
            if offset != s::BLOCKS[0] + s::STATE {
                assert_eq!(word(offset).load(Relaxed), 0, "offset {offset:#x}");
            }
        }
        assert_eq!(word(0x200).load(Relaxed), 17);
    }

    #[test]
    fn terminal_state_keeps_its_details() {
        let _page = PAGE_LOCK.lock().unwrap();
        start(0);
        start(1);
        finish(1, CoreState::Panicked, 0, 42, 0, |core| {
            write_file(core, "lab/irq-proof/src/proc1.rs")
        });
        assert_eq!(read(1, s::STATE), CoreState::Panicked.word());
        assert_eq!((read(1, s::REASON), read(1, s::LINE)), (0, 42));
        assert_eq!(file(1), "q-proof/src/proc1.rs");
        // A later stop, panic or fault on the same core changes nothing.
        finish(1, CoreState::Stopped, 5, 0, 0, |core| write_file(core, ""));
        finish(1, CoreState::Fault, 3, 0x2000_0401, 0x100, |core| {
            write_file(core, "")
        });
        assert_eq!(read(1, s::STATE), CoreState::Panicked.word());
        assert_eq!(
            (read(1, s::LINE), file(1).as_str()),
            (42, "q-proof/src/proc1.rs")
        );
        // The other core is independent.
        finish(0, CoreState::Fault, 3, 0x2000_0401, 0x100, |core| {
            write_file(core, "")
        });
        let fault = [s::STATE, s::REASON, s::LINE, s::AUX].map(|o| read(0, o));
        assert_eq!(fault, [CoreState::Fault.word(), 3, 0x2000_0401, 0x100]);
        assert_eq!(file(0), "");
    }

    #[test]
    fn finish_defers_fault_preemption_until_first_details_are_published() {
        use crate::interrupt::test_model::preempt_at_next_point;
        use core::sync::atomic::AtomicBool;

        static FAULT_RAN: AtomicBool = AtomicBool::new(false);

        fn check_first_record() {
            let words = [s::STATE, s::REASON, s::LINE, s::AUX].map(|o| read(0, o));
            assert_eq!(words, [CoreState::Panicked.word(), 5, 42, 7]);
            assert_eq!(file(0), "first.rs");
        }

        let _page = PAGE_LOCK.lock().unwrap();
        start(0);
        critical_section::with(|_| {
            preempt_at_next_point(|| {
                check_first_record();
                record_fault(6, 0x2000_0401, 0x100);
                FAULT_RAN.store(true, Relaxed);
            });
            finish(0, CoreState::Panicked, 5, 42, 7, |core| {
                write_file(core, "first.rs")
            });
            assert!(FAULT_RAN.load(Relaxed));
            check_first_record();
        });
    }

    #[test]
    fn any_core_number_has_a_block() {
        // The panic path must not panic on a corrupted core number.
        assert_eq!(block(0), s::BLOCKS[0]);
        for core in [1, 2, u32::MAX] {
            assert_eq!(block(core), s::BLOCKS[1]);
        }
    }

    #[test]
    fn beat_never_goes_back() {
        // A beat from a "handler" (another thread) arrives between this beat's timer read and
        // its store; the critical section holds it back until the store, so the newer time stays.
        let _page = PAGE_LOCK.lock().unwrap();
        start(0);
        thread::scope(|scope| {
            let mut handler = None;
            beat_with(0, || {
                handler = Some(scope.spawn(|| beat_with(0, || 200)));
                thread::sleep(Duration::from_millis(50));
                100
            });
            handler.unwrap().join().unwrap();
        });
        assert_eq!(read(0, s::BEAT), 200);
    }
}
