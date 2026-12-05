use super::{CALL_TIMEOUT, Result, commands, fence, poll_armed};
use rp1_linux::{Error, Firmware, PeerDown, WaitState, Waitable};
use std::{
    fs::File,
    io::{Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    time::{Duration, Instant},
};

pub(super) fn full(fw: &Firmware, nonce: u32, seed_restart: bool) -> Result<()> {
    let (mut tx, mut rx) = fw.channel::<u32, u32>("channel")?.split();
    let (mut control, mut done) = fw.channel::<u32, u32>("dropped")?.split();
    assert!(nonce <= 0x3fff_fff0);
    let values = std::array::from_fn::<_, 16, _>(|i| nonce + i as u32);
    assert_eq!(tx.send_slice(&values[..8])?, 8);
    fence(&mut control, &mut done)?;
    assert_eq!(rx.available(), 8);
    assert_eq!(tx.send_slice(&values[8..])?, 8);
    fence(&mut control, &mut done)?;
    assert_eq!(tx.free(), 0);
    if seed_restart {
        let mut endpoints = [&mut tx as &mut dyn Waitable];
        let mut wait = fw.wait_set(&mut endpoints)?;
        let end = Instant::now() + Duration::from_millis(15);
        assert_eq!(wait.prepare(end)?, WaitState::Armed);
        assert_eq!(rx.try_recv()?, Some(nonce));
        assert_eq!(poll_armed(&mut wait, end)?, WaitState::Ready(0));
        drop(wait);
        tx.send(&commands::RESTART_COMMAND)?;
        fence(&mut control, &mut done)?;
        assert_eq!(tx.free(), 0);
        assert_eq!(rx.available(), 8);
    }
    let mut endpoints = [&mut tx as &mut dyn Waitable];
    let mut wait = fw.wait_set(&mut endpoints)?;
    assert_eq!(
        wait.prepare(Instant::now() + CALL_TIMEOUT)?,
        WaitState::Armed
    );
    let [arm, seq, ack] = credit_words(false)?;
    assert_eq!(arm & 1, 1);
    if seed_restart {
        assert_eq!(seq, ack);
        assert!(ack > 0 && arm > ack);
    }
    println!(
        "RESTART_FULL nonce={nonce} queued=8 replies=8 arm={arm} seq={seq} ack={ack} restart_command={} boot_ns={}",
        u8::from(seed_restart),
        boot_ns()?
    );
    // Simulate owner exit while armed. The kernel closes the UIO listener and ring.
    std::io::stdout().flush()?;
    std::process::exit(0);
}

pub(super) fn reopen(fw: &Firmware, nonce: u32, started: Instant) -> Result<()> {
    let (mut tx, mut rx) = fw.channel::<u32, u32>("channel")?.split();
    assert_eq!(tx.free(), 0);
    assert_eq!(rx.available(), 8);
    for value in nonce..nonce + 16 {
        rx.wait_until(Instant::now() + CALL_TIMEOUT)?;
        assert_eq!(rx.try_recv()?, Some(value));
    }
    assert_eq!(rx.try_recv()?, None);
    tx.send(&nonce.wrapping_add(16))?;
    rx.wait_until(Instant::now() + CALL_TIMEOUT)?;
    assert_eq!(rx.try_recv()?, Some(nonce.wrapping_add(16)));
    let elapsed = started.elapsed();
    assert!(elapsed <= CALL_TIMEOUT);
    println!(
        "RESTART_REOPEN nonce={nonce} ordered=16 duplicates=0 elapsed_ns={} boot_ns={}",
        elapsed.as_nanos(),
        boot_ns()?
    );
    Ok(())
}

pub(super) fn fresh(fw: &Firmware, started: Instant) -> Result<()> {
    assert_eq!(credit_words(false)?, [0; 3]);
    assert_eq!(credit_words(true)?, [0; 3]);
    let (tx, mut rx) = fw.channel::<u32, u32>("channel")?.split();
    assert_eq!(tx.free(), 8);
    assert_eq!(rx.try_recv()?, None);
    let mut client = fw.client::<u32, u32>("ping")?;
    assert_eq!(client.call(&commands::COUNT, CALL_TIMEOUT)?, 0);
    let mut bytes = [0; 4];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let nonce = u32::from_ne_bytes(bytes) & 0x3fff_ffff;
    assert_eq!(client.call(&nonce, CALL_TIMEOUT)?, nonce);
    let elapsed = started.elapsed();
    assert!(elapsed <= CALL_TIMEOUT);
    let boot_ns = boot_ns()?;
    let status = fw.status()?;
    println!(
        "RESTART_FRESH epoch={} generation={} nonce={nonce} elapsed_ns={} boot_ns={boot_ns} old_reply=0 old_ack=0 queued_command=0",
        status.epoch,
        status.shm_generation,
        elapsed.as_nanos()
    );
    Ok(())
}

pub(super) fn supervisor(fw: &Firmware) -> Result<()> {
    let (_, mut rx) = fw.channel::<u32, u32>("channel")?.split();
    let (event, mut signal) = UnixStream::pair()?;
    let mut endpoints = [&mut rx as &mut dyn Waitable];
    let mut wait = fw.wait_set(&mut endpoints)?;
    let end = Instant::now() + Duration::from_millis(100);
    assert_eq!(wait.prepare(end)?, WaitState::Armed);
    let sender = std::thread::spawn(move || {
        let at = Instant::now();
        signal.write_all(&[1]).map(|()| at)
    });
    let mut fds = [wait.as_fd().as_raw_fd(), event.as_raw_fd()].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    loop {
        let remaining = end.saturating_duration_since(Instant::now());
        let timeout = libc::timespec {
            tv_sec: remaining.as_secs() as _,
            tv_nsec: remaining.subsec_nanos() as _,
        };
        let count =
            unsafe { libc::ppoll(fds.as_mut_ptr(), fds.len() as _, &timeout, std::ptr::null()) };
        if count < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted && Instant::now() < end {
                continue;
            }
            return Err(e.into());
        }
        if fds[1].revents & libc::POLLIN != 0 {
            assert!(matches!(
                wait.dispatch_supervisor(),
                Err(Error::PeerDown(PeerDown::Supervisor))
            ));
            break;
        }
        assert_eq!(wait.dispatch(fds[0].revents)?, WaitState::Armed);
    }
    let observed = Instant::now();
    let elapsed = observed.duration_since(sender.join().expect("supervisor sender")?);
    drop(wait);
    assert!(matches!(
        rx.try_recv(),
        Err(Error::PeerDown(PeerDown::Supervisor))
    ));
    assert!(elapsed <= Duration::from_millis(15));
    println!(
        "RESTART_SUPERVISOR kind=Supervisor elapsed_ns={}",
        elapsed.as_nanos()
    );
    Ok(())
}

fn boot_ns() -> std::io::Result<u128> {
    let mut stamp = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut stamp) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(stamp.tv_sec as u128 * 1_000_000_000 + stamp.tv_nsec as u128)
}

fn credit_words(up: bool) -> Result<[u32; 3]> {
    use rp1_proto::note::{Note, SHM_REGION, ShmRegion};
    use rp1_proto::shm::wake::{CREDIT_ACK, CREDIT_SEQ, CREDIT_WAIT};
    let name = if up { "channel-up" } else { "channel-dn" };
    let bytes = std::fs::read("/sys/firmware/devicetree/base/rp1-firmware/rp1,note")?;
    let note = Note::parse(&bytes).map_err(Error::from)?;
    let ring = note
        .records()
        .filter_map(std::result::Result::ok)
        .filter(|record| record.kind == SHM_REGION)
        .filter_map(|record| ShmRegion::parse(record.value).ok())
        .find(|ring| ring.name == name)
        .ok_or("missing channel ring")?;
    let sram = ring.sram_offset as usize;
    let ddr = format!("rp1:{name}");
    let ddr_len = ring.ddr_len as usize;
    let (arm, ack, seq) = if up {
        let [arm, ack] = read_uio(&ddr, ddr_len, [CREDIT_WAIT, CREDIT_ACK])?;
        let [seq] = read_uio("rp1:link", rp1_proto::LINK_LEN, [sram + CREDIT_SEQ])?;
        (arm, ack, seq)
    } else {
        let [arm, ack] = read_uio(
            "rp1:link",
            rp1_proto::LINK_LEN,
            [sram + CREDIT_WAIT, sram + CREDIT_ACK],
        )?;
        let [seq] = read_uio(&ddr, ddr_len, [CREDIT_SEQ])?;
        (arm, ack, seq)
    };
    Ok([arm, seq, ack])
}

fn read_uio<const N: usize>(name: &str, len: usize, offsets: [usize; N]) -> Result<[u32; N]> {
    let entry = std::fs::read_dir("/sys/class/uio")?
        .filter_map(std::result::Result::ok)
        .find(|entry| {
            std::fs::read_to_string(entry.path().join("name")).is_ok_and(|text| text.trim() == name)
        })
        .ok_or("missing UIO fixture mapping")?;
    let file = File::open(std::path::Path::new("/dev").join(entry.file_name()))?;
    assert!(offsets.iter().all(|o| o.is_multiple_of(4) && *o + 4 <= len));
    let map = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_SHARED,
            file.as_raw_fd(),
            0,
        )
    };
    if map == libc::MAP_FAILED {
        return Err(std::io::Error::last_os_error().into());
    }
    let values = offsets.map(|offset| {
        u32::from_le(unsafe { map.cast::<u8>().add(offset).cast::<u32>().read_volatile() })
    });
    if unsafe { libc::munmap(map, len) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(values)
}
