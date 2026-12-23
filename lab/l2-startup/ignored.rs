//! Row H1's ignore counter, included by both images. It needs rp1-rt's `test-hooks-wfe`.
//!
//! `enable` probes once between two WFEs and sleeps again only if that probe admitted nothing.
//! The hook after each WFE samples the request word. The same inadmissible word in two samples
//! in a row therefore encloses one probe that read it and refused it, and only then does the
//! count rise. A doorbell, a handler entry or an empty probe alone does not count. The second
//! WFE return can be the next heartbeat, so the count follows the request by up to a second.
//! The hook sends no event and no interrupt.
use crate::{
    rp1,
    words::{enter, read, set},
};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use ping_protocol::l2_startup::{H1, REPLY};
use rp1_hal::log;
use rp1_link::StartupEnableError;
use rp1_proto::{
    lab, link,
    wake::{mailbox, startup_caps},
};

// Each core has its own copy. Only proc0's thread sets them.
static ENABLING: AtomicBool = AtomicBool::new(false);
static REFUSED: AtomicU32 = AtomicU32::new(0);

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
        set(REPLY, read(lab::slot(REPLY)).wrapping_add(1));
    }
    REFUSED.store(if refused { word } else { 0 }, Relaxed);
}

/// Run the one `enable` call with the counter on, then log its result.
pub fn observed(
    enable: impl FnOnce() -> Result<u32, StartupEnableError>,
) -> Result<u32, StartupEnableError> {
    enter(H1, 1);
    ENABLING.store(true, Relaxed);
    let result = enable();
    ENABLING.store(false, Relaxed);
    let status = read(link::SHM_STATUS);
    let _ = match &result {
        Ok(generation) => log!("H1 call=1 result=Ok({generation}) status={status}\n"),
        Err(error) => log!("H1 call=1 result={error:?} status={status}\n"),
    };
    result
}
