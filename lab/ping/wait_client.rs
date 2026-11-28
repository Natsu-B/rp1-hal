use super::{CALL_TIMEOUT, Error, Firmware, Result, commands, fence};
use rp1_proto::{
    note::{Note, SHM_REGION, ShmRegion},
    shm::{self, Overflow, wake::Words},
    wake::{Session, mailbox},
};
use std::{
    fs::OpenOptions,
    os::fd::AsRawFd,
    time::{Duration, Instant},
};

struct Window {
    pointer: *mut u8,
    length: usize,
    _file: std::fs::File,
}

impl Window {
    fn open(name: &str, length: usize, writable: bool) -> Result<Self> {
        Self::map(name, length, writable, writable)
    }

    fn link() -> Result<Self> {
        Self::map("rp1:link", rp1_proto::LINK_LEN, true, false)
    }

    fn map(name: &str, length: usize, writable: bool, lock: bool) -> Result<Self> {
        for entry in std::fs::read_dir("/sys/class/uio")? {
            let path = entry?.path();
            if std::fs::read_to_string(path.join("name"))?.trim() != name {
                continue;
            }
            let dev = std::path::Path::new("/dev").join(path.file_name().unwrap());
            let file = OpenOptions::new().read(true).write(writable).open(dev)?;
            if lock && unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            let protection = libc::PROT_READ | if writable { libc::PROT_WRITE } else { 0 };
            let map = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    length,
                    protection,
                    libc::MAP_SHARED,
                    file.as_raw_fd(),
                    0,
                )
            };
            if map == libc::MAP_FAILED {
                return Err(std::io::Error::last_os_error().into());
            }
            return Ok(Self {
                pointer: map.cast(),
                length,
                _file: file,
            });
        }
        Err(format!("missing UIO window {name}").into())
    }

    fn read(&self, offset: usize) -> u32 {
        assert!(offset + 4 <= self.length && offset.is_multiple_of(4));
        u32::from_le(unsafe { self.pointer.add(offset).cast::<u32>().read_volatile() })
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.pointer.cast(), self.length) };
    }
}

fn region<'a>(note: &Note<'a>, name: &str) -> Result<ShmRegion<'a>> {
    for record in note.records() {
        let record = record.map_err(Error::from)?;
        if record.kind == SHM_REGION {
            let region = ShmRegion::parse(record.value).map_err(Error::from)?;
            if region.name == name {
                return Ok(region);
            }
        }
    }
    Err(format!("missing region {name}").into())
}

fn attach_rx(link: &Window, data: &Window, r: ShmRegion<'_>) -> Result<shm::RingRx<u32>> {
    Ok(unsafe {
        shm::RingRx::attach_ticketed(
            data.pointer,
            data.length,
            link.pointer.add(r.sram_offset as usize),
            r.sram_len as usize,
            r.depth,
            Overflow::Reject,
        )
    }
    .map_err(Error::from)?)
}

fn enqueue_rpc_without_force(
    link: &Window,
    request_region: ShmRegion<'_>,
    values: impl IntoIterator<Item = u32>,
) -> Result<()> {
    let request = Window::open("rp1:ping-dn", request_region.ddr_len as usize, true)?;
    let mut tx = unsafe {
        shm::RingTx::attach(
            link.pointer.add(request_region.sram_offset as usize),
            request_region.sram_len as usize,
            request.pointer,
            request.length,
            request_region.depth,
            Overflow::Reject,
        )
    }
    .map_err(Error::from)?;
    for value in values {
        tx.push_request(&value, false).map_err(Error::from)?;
    }
    let _ = link.read(request_region.sram_offset as usize + shm::HEAD);
    Ok(())
}

fn next(rx: &mut rp1_linux::RingRx<u32>) -> Result<u32> {
    rx.wait(Instant::now() + CALL_TIMEOUT)?;
    rx.try_recv()?
        .ok_or_else(|| "missing wait probe reply".into())
}

fn wait_for_arm(read: impl Fn() -> u32, previous: u32) -> Result<()> {
    let end = Instant::now() + Duration::from_millis(5);
    while Instant::now() < end {
        let arm = read();
        if arm & 1 == 1 && arm != previous {
            return Ok(());
        }
        std::thread::sleep(Duration::from_micros(25));
    }
    Err("RP1 wait did not arm".into())
}

pub fn run(fw: Firmware) -> Result<()> {
    let bytes = std::fs::read("/sys/firmware/devicetree/base/rp1-firmware/rp1,note")?;
    let note = Note::parse(&bytes).map_err(Error::from)?;
    // Only this client accesses the pending test rings during raw fault injection.
    let link = Window::link()?;
    let (mut control, mut done) = fw.channel::<u32, u32>("dropped")?.split();
    let command =
        |tx: &mut rp1_linux::RingTx<u32>, rx: &mut rp1_linux::RingRx<u32>, code| -> Result<()> {
            tx.send(&code)?;
            assert_eq!(next(rx)?, code);
            Ok(())
        };
    let finish = |rx: &mut rp1_linux::RingRx<u32>, case, expected| -> Result<()> {
        let result = next(rx)?;
        let elapsed = next(rx)?;
        println!("RP1_WAIT_API case={case} result={result} elapsed_us={elapsed}");
        assert_eq!(result, expected);
        if expected != commands::WAIT_OK {
            assert!((10_000..=15_000).contains(&elapsed));
        }
        Ok(())
    };

    let down = region(&note, "channel-dn")?;
    let down_area = Window::open("rp1:channel-dn", down.ddr_len as usize, false)?;
    let mut channel = fw.channel::<u32, u32>("channel")?;
    let old_arm = down_area.read(shm::wake::RX_WAIT);
    command(&mut control, &mut done, commands::WAIT_RX)?;
    wait_for_arm(|| down_area.read(shm::wake::RX_WAIT), old_arm)?;
    channel.send(&commands::WAIT_NONCE)?;
    finish(&mut done, "rx", commands::WAIT_OK)?;
    drop(channel);

    let up = region(&note, "channel-up")?;
    let up_area = Window::open("rp1:channel-up", up.ddr_len as usize, false)?;
    for dropped in [false, true] {
        let (tx, mut rx) = fw.channel::<u32, u32>("channel")?.split();
        let mut tx = Some(tx);
        let batch = [0, 1, 2, 3, 4, 5, 6, 7];
        assert_eq!(tx.as_mut().unwrap().send_slice(&batch)?, batch.len());
        fence(&mut control, &mut done)?;
        assert_eq!(rx.available(), 8);
        let old_arm = up_area.read(shm::wake::CREDIT_WAIT);
        command(
            &mut control,
            &mut done,
            if dropped {
                commands::WAIT_TX_DROP
            } else {
                commands::WAIT_TX
            },
        )?;
        wait_for_arm(|| up_area.read(shm::wake::CREDIT_WAIT), old_arm)?;
        if dropped {
            drop(rx);
            // Publish retained credit but omit the GPIO force deliberately.
            let ctrl = unsafe { link.pointer.add(up.sram_offset as usize) };
            let raw_up = Window::open("rp1:channel-up", up.ddr_len as usize, true)?;
            let mut ring = attach_rx(&link, &raw_up, up)?;
            let live = || {
                Session::new(
                    link.read(mailbox::BOOT_EPOCH),
                    link.read(rp1_proto::link::SHM_GENERATION),
                )
            };
            let mut pub_credit = unsafe {
                Words::credit(raw_up.pointer, ctrl).publisher(live().map_err(Error::from)?, live)
            }
            .map_err(Error::from)?;
            assert_eq!(ring.pop().map_err(Error::from)?, Some(0));
            assert!(ring.publish_credit(&mut pub_credit).map_err(Error::from)?);
            finish(&mut done, "tx-drop", commands::WAIT_LOST)?;
            drop(raw_up);
            drop(tx.take());
            let (_, reopened) = fw.channel::<u32, u32>("channel")?.split();
            rx = reopened;
        } else {
            assert_eq!(rx.try_recv()?, Some(0));
            finish(&mut done, "tx", commands::WAIT_OK)?;
        }
        for value in 1..8 {
            assert_eq!(next(&mut rx)?, value);
        }
        if !dropped {
            assert_eq!(next(&mut rx)?, commands::WAIT_NONCE);
        }
        assert_eq!(rx.try_recv()?, None);
    }

    let up = region(&note, "ping-up")?;
    let down = region(&note, "ping-dn")?;
    for dropped in [false, true] {
        // Publish a full cohort before the force. A normal client would
        // retire earlier replies while reserving each next request.
        enqueue_rpc_without_force(&link, down, 20..28)?;
        fence(&mut control, &mut done)?;
        command(&mut control, &mut done, commands::WAIT_RPC)?;
        std::thread::sleep(Duration::from_millis(1));
        {
            let replies = Window::open("rp1:ping-up", up.ddr_len as usize, true)?;
            let mut ring = attach_rx(&link, &replies, up)?;
            assert_eq!(ring.available(), 8);
            assert_eq!(ring.pop().map_err(Error::from)?, Some(20));
            let _ = link.read(up.sram_offset as usize + shm::TAIL);
            if dropped {
                enqueue_rpc_without_force(&link, down, [commands::WAIT_NONCE])?;
            }
        }
        finish(
            &mut done,
            if dropped { "rpc-drop" } else { "rpc-timeout" },
            if dropped {
                commands::WAIT_LOST
            } else {
                commands::WAIT_TIMEOUT
            },
        )?;
        let mut ping = fw.client::<u32, u32>("ping")?;
        assert_eq!(ping.call(&30, CALL_TIMEOUT)?, 30);
    }
    Ok(())
}
