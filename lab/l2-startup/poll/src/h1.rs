//! Row H1 with the vector owner on proc0.
use crate::{ignored, rp1};
use ping_protocol::l2_startup::ENABLE_S;
use rp1_hal::{
    fugit::ExtU32,
    platform::Pcie,
    timer::{Deadline, WaitTimer},
};

pub struct Row;

pub fn start(pcie: &mut Pcie, irq: &mut rp1::proc0_irq::IO_BANK0, mut timer: WaitTimer) -> Row {
    let end = Deadline::after(ENABLE_S.secs()).unwrap();
    let mut context = timer.thread_context().unwrap();
    ignored::observed(|| rp1::link::enable(pcie, irq, &mut context, end))
        .expect("SHM enable failed");
    Row
}

impl Row {
    pub fn service(&mut self) {}
}
