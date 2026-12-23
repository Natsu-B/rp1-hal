//! Row H5: fault injection. Linux asks for one epoch step at a time and proc0 holds it until the
//! next. This deliberately ignores the byte 0 lock that a real restart needs, and nothing but the
//! two epoch words changes. The boot is spent afterwards.
use crate::rp1;
use ping_protocol::l2_startup::{COMMAND, REPLY, STEPS};
use rp1_hal::{fugit::ExtU32, platform::Pcie, timer::WaitTimer};
use rp1_proto::{LINK_START, barrier, lab, status, wake::mailbox};

pub struct Row {
    done: u32,
}

fn word(offset: usize) -> *mut u32 {
    (LINK_START as usize + offset) as *mut u32
}

fn read(offset: usize) -> u32 {
    unsafe { word(offset).read_volatile() }
}

fn write(offset: usize, value: u32) -> bool {
    unsafe { word(offset).write_volatile(value) };
    barrier();
    read(offset) == value
}

pub fn start(pcie: &mut Pcie, irq: &mut rp1::proc0_irq::IO_BANK0, _timer: WaitTimer) -> Row {
    rp1::link::enable_on_request(pcie, irq, 10.secs()).expect("SHM enable failed");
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
            write(lab::slot(REPLY), self.done);
        }
    }
}
