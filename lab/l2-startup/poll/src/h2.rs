//! Row H2: call `enable` again after each local timeout, with the same objects.
use crate::{rp1, words};
use ping_protocol::l2_startup::{ENABLE_S, H2, REPLY};
use rp1_hal::{
    fugit::ExtU32,
    log,
    platform::Pcie,
    timer::{Deadline, Error, WaitTimer},
};
use rp1_link::StartupEnableError;
use rp1_proto::link;

pub struct Row;

pub fn start(pcie: &mut Pcie, irq: &mut rp1::proc0_irq::IO_BANK0, mut timer: WaitTimer) -> Row {
    let mut context = timer.thread_context().unwrap();
    let mut timeout = 1.secs();
    for call in 1u32.. {
        let end = Deadline::after(timeout).unwrap();
        words::enter(H2, call);
        let result = rp1::link::enable(pcie, irq, &mut context, end);
        let status = words::read(link::SHM_STATUS);
        match result {
            Ok(generation) => {
                log!("H2 call={call} result=Ok({generation}) status={status}\n").unwrap();
                break;
            }
            Err(error) => {
                log!("H2 call={call} result={error:?} status={status}\n").unwrap();
                if !matches!(error, StartupEnableError::Wait(Error::Timeout)) || status != 0 {
                    panic!("SHM enable failed");
                }
                // Linux may start a client once the line above is out.
                words::set(REPLY, call);
            }
        }
        timeout = ENABLE_S.secs();
    }
    Row
}

impl Row {
    pub fn service(&mut self) {}
}
