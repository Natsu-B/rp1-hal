//! Row H5: fault injection. Linux asks for one epoch step at a time and proc0 holds it until the
//! next. This deliberately ignores the byte 0 lock that a real restart needs, and nothing but the
//! two epoch words changes. The boot is spent afterwards.
//!
//! Proc0's doorbell interrupt is off once the link is Ready, so a doorbell that a refused client
//! rings stays latched in `PROC0_INTF`, where Linux reads it. The polled endpoints need none.
use crate::{
    rp1,
    words::{read, set, write},
};
use ping_protocol::l2_startup::{COMMAND, H5, IMAGE, REPLY, STEPS};
use rp1_hal::{fugit::ExtU32, platform::Pcie, timer::WaitTimer};
use rp1_proto::{lab, status, wake::mailbox};

pub struct Row {
    done: u32,
}

pub fn start(pcie: &mut Pcie, irq: &mut rp1::proc0_irq::IO_BANK0, _timer: WaitTimer) -> Row {
    rp1::link::enable_on_request(pcie, irq, 10.secs()).expect("SHM enable failed");
    irq.disable();
    set(IMAGE, H5);
    Row { done: 0 }
}

impl Row {
    pub fn service(&mut self) {
        if read(lab::slot(COMMAND)) != self.done + 1 {
            return;
        }
        let Some(&(epoch, boot)) = STEPS.get(self.done as usize) else {
            return;
        };
        // Each step changes one of the two words, so one store is the whole step.
        let (offset, value) = if read(status::EPOCH) != epoch {
            (status::EPOCH, epoch)
        } else {
            (mailbox::BOOT_EPOCH, boot)
        };
        if write(offset, value) && read(status::EPOCH) == epoch && read(mailbox::BOOT_EPOCH) == boot
        {
            self.done += 1;
            set(REPLY, self.done);
        }
    }
}
