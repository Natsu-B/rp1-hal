//! Row H1's ignore counter, included by both images. It needs rp1-rt's `test-hooks-wfe`.
//!
//! `enable` probes once between two WFEs and sleeps again only if that probe admitted nothing.
//! The hook after each WFE samples the request word. The same inadmissible word in two samples
//! in a row therefore encloses one probe that read it and refused it, and only then does the
//! count rise. A doorbell, a handler entry or an empty probe alone does not count. The second
//! WFE return can be the next heartbeat, so the count follows the request by up to a second.
//! The hook sends no event and no interrupt.
use crate::rp1;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use ping_protocol::l2_startup::{CALLS, REPLY};
use rp1_hal::log;
use rp1_link::StartupEnableError;
use rp1_proto::{
    LINK_START, barrier, lab, link,
    wake::{mailbox, startup_caps},
};

// Each core has its own copy. Only proc0's thread sets them.
static ENABLING: AtomicBool = AtomicBool::new(false);
static REFUSED: AtomicU32 = AtomicU32::new(0);

#[inline(always)]
fn read(offset: usize) -> u32 {
    unsafe { ((LINK_START as usize + offset) as *const u32).read_volatile() }
}

/// Proc0 is the only writer of its LAB words.
#[inline(always)]
fn increment(slot: usize) {
    let offset = lab::slot(slot);
    let value = read(offset).wrapping_add(1);
    unsafe { ((LINK_START as usize + offset) as *mut u32).write_volatile(value) };
    barrier();
    let _ = read(offset);
}

#[unsafe(no_mangle)]
#[rp1_rt::isram]
fn __rp1_after_wfe() {
    if !ENABLING.load(Relaxed) {
        return;
    }
    let word = read(link::SHM_REQUEST);
    // The real admission test. A nonzero `required` could only refuse more.
    let refused = word != 0 && startup_caps(word, read(mailbox::OFFERED_CAPS), 0).is_none();
    if refused && REFUSED.load(Relaxed) == word {
        increment(REPLY);
    }
    REFUSED.store(if refused { word } else { 0 }, Relaxed);
}

/// Run the one `enable` call with the counter on, then log its result.
pub fn observed(
    enable: impl FnOnce() -> Result<u32, StartupEnableError>,
) -> Result<u32, StartupEnableError> {
    increment(CALLS);
    ENABLING.store(true, Relaxed);
    let result = enable();
    ENABLING.store(false, Relaxed);
    let (calls, status) = (read(lab::slot(CALLS)), read(link::SHM_STATUS));
    let _ = match &result {
        Ok(generation) => log!("H1 call={calls} result=Ok({generation}) status={status}\n"),
        Err(error) => log!("H1 call={calls} result={error:?} status={status}\n"),
    };
    result
}
