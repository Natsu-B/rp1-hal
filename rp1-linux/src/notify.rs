//! How a `notify = "irq"` endpoint and RP1 notify each other: the `rp1:irq` interrupt
//! (RP1 -> Linux) and the `rp1:doorbell` force bit (Linux -> RP1). One session owns
//! the IRQ listener for all its endpoints.
use super::{Access, Mapping, Result, dev_path, find_uio};
use rp1_proto::uio;
use std::{fs::File, os::fd::AsRawFd, rc::Rc};

pub(crate) mod listener;

fn enable(file: &File) -> std::io::Result<()> {
    let one = 1u32.to_ne_bytes();
    loop {
        let n = unsafe { libc::write(file.as_raw_fd(), one.as_ptr().cast(), 4) };
        match n {
            4 => return Ok(()),
            0..=3 => return Err(std::io::Error::from(std::io::ErrorKind::WriteZero)),
            _ => {
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
        }
    }
}
/// Physical address of `rp1:doorbell`: RP1 `IO_BANK0`, one 16 KiB page.
const DOORBELL_PHYS: u64 = 0x1f_000d_0000;
const DOORBELL_LEN: usize = 0x4000;
/// `PROC0_INTF` through the page's SET alias (+0x2000); `PROC1_INTF` is 0xc further.
const INTF_SET: usize = 0x2108;

/// One core's doorbell: Linux interrupts it by setting the force bit of its doorbell pin in
/// `PROCn_INTF` (pin and core from the note's LINK record). The force is a level that stays
/// until RP1 acks it, so setting it again while set costs nothing and adds no interrupt.
#[derive(Clone)]
pub(crate) struct Doorbell {
    page: Rc<Mapping>,
    offset: usize,
    bit: u32,
}
impl Doorbell {
    /// Map `rp1:doorbell` for `pin` of `core` (0 = proc0).
    pub(crate) fn open(core: usize, pin: u8) -> Result<Self> {
        // Tests substitute only the UIO mapping and observe the completed force.
        #[cfg(test)]
        if let Some(page) = fake_doorbell::PAGE.with(|page| page.borrow().clone()) {
            return Ok(Self::new(page, core, pin));
        }
        let page = Mapping::open(
            &format!("rp1:{}", uio::DOORBELL),
            DOORBELL_PHYS,
            DOORBELL_LEN,
            Access::Shared,
        )?;
        Ok(Self::new(page, core, pin))
    }
    pub(crate) fn new(page: Rc<Mapping>, core: usize, pin: u8) -> Self {
        Self {
            page,
            offset: INTF_SET + 0xc * core,
            bit: 1 << pin,
        }
    }
    /// Set the force bit (one posted write).
    pub(crate) fn ring(&self) {
        self.page.write(self.offset, self.bit);
    }
    /// Complete the SET through the same bank. The ISR may have cleared it by
    /// the time this returns, so the readback value need not contain the bit.
    pub(crate) fn ring_flushed(&self) {
        self.ring();
        let _ = self.page.read(self.offset - 0x2000);
        rp1_proto::barrier();
        #[cfg(test)]
        fake_doorbell::on_force();
    }
}

#[cfg(test)]
pub(crate) mod fake_doorbell {
    use super::*;
    use std::cell::RefCell;

    type ForceHook = Box<dyn FnMut()>;
    thread_local! {
        pub(super) static PAGE: RefCell<Option<Rc<Mapping>>> = const { RefCell::new(None) };
        static FORCE: RefCell<Option<ForceHook>> = const { RefCell::new(None) };
    }

    pub(crate) fn with_page<T>(page: Rc<Mapping>, open: impl FnOnce() -> T) -> T {
        PAGE.with(|slot| {
            assert!(slot.replace(Some(page)).is_none());
            let result = open();
            slot.replace(None);
            result
        })
    }

    pub(crate) fn hook(force: impl FnMut() + 'static) {
        FORCE.with(|slot| assert!(slot.replace(Some(Box::new(force))).is_none()));
    }

    pub(crate) fn clear_hook() {
        FORCE.with(|slot| slot.replace(None));
    }

    pub(super) fn on_force() {
        FORCE.with(|slot| {
            if let Some(force) = slot.borrow_mut().as_mut() {
                // RP1's accesses are not the caller's.
                crate::tests::trace::paused(force);
            }
        });
    }
}

#[cfg(test)]
mod wake_model;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::anon;

    #[test]
    fn a_doorbell_sets_its_pin_in_its_cores_intf() {
        let page = anon(DOORBELL_LEN);
        Doorbell::new(page.clone(), 0, 26).ring();
        Doorbell::new(page.clone(), 1, 27).ring();
        assert_eq!(page.read(0x2108), 1 << 26);
        assert_eq!(page.read(0x2114), 1 << 27);
    }
}
