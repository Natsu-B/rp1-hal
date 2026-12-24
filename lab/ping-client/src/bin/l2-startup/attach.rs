//! Row attach: a client that dies between its seq commit and its doorbell while RP1 sleeps under
//! that ticket, then a normal client whose open has to wake RP1.
use super::{Missed, Result, page::Page};
use rp1_linux::{Channel, Error, Firmware};
use rp1_proto::{
    note::{Note, SHM_REGION, ShmRegion},
    shm::{
        HEAD, TAIL,
        wake::{CREDIT_ACK, CREDIT_SEQ, CREDIT_WAIT, RX_ACK, RX_SEQ, RX_WAIT},
    },
};
use std::{
    str::FromStr,
    time::{Duration, Instant},
};

const CHANNEL: &str = "channel";
const TIMEOUT: Duration = Duration::from_secs(1);
/// RP1 must keep the spent ticket this long without help before the open counts.
const QUIET: Duration = Duration::from_secs(3);
/// A reply to a message sent after the open, distinct from the numbers that fill the ring.
const NONCE: u32 = 0x5151;

#[derive(Clone, Copy, PartialEq)]
pub enum Side {
    /// RP1 sleeps for a message, with the Linux -> RP1 ring empty.
    Tx,
    /// RP1 sleeps for space, with the RP1 -> Linux ring full.
    Credit,
}

impl FromStr for Side {
    type Err = &'static str;
    fn from_str(name: &str) -> std::result::Result<Self, Self::Err> {
        match name {
            "tx" => Ok(Self::Tx),
            "credit" => Ok(Self::Credit),
            _ => Err("attach side: tx or credit"),
        }
    }
}

impl Side {
    fn name(self) -> &'static str {
        match self {
            Self::Tx => "tx",
            Self::Credit => "credit",
        }
    }
}

/// The ticket words of one ring of the channel, and its head and tail. Linux writes only seq.
struct Ring {
    link: Page,
    ddr: Page,
    side: Side,
    sram: usize,
    depth: u32,
}

impl Ring {
    /// `owner` takes the ring's exclusive lock as the product's endpoint does.
    fn open(side: Side, owner: bool) -> Result<Self> {
        let (link, _) = Page::open()?;
        let bytes = Page::note()?;
        let note = Note::parse(&bytes).map_err(|e| format!("note: {e:?}"))?;
        let suffix = if side == Side::Tx { "dn" } else { "up" };
        let name = format!("{CHANNEL}-{suffix}");
        let region = note
            .records()
            .filter_map(std::result::Result::ok)
            .filter(|record| record.kind == SHM_REGION)
            .filter_map(|record| ShmRegion::parse(record.value).ok())
            .find(|region| region.name == name)
            .ok_or("the firmware has no such channel")?;
        if !region.notify_irq || region.overwrite {
            return Err(format!("{name} is not an IRQ reject ring").into());
        }
        Ok(Self {
            ddr: Page::region(&link, &note, &name, owner)?,
            link,
            side,
            sram: region.sram_offset.into(),
            depth: region.depth,
        })
    }

    fn arm(&self) -> u32 {
        self.ddr.read(match self.side {
            Side::Tx => RX_WAIT,
            Side::Credit => CREDIT_WAIT,
        })
    }

    fn ack(&self) -> u32 {
        self.ddr.read(match self.side {
            Side::Tx => RX_ACK,
            Side::Credit => CREDIT_ACK,
        })
    }

    fn seq_offset(&self) -> usize {
        self.sram
            + match self.side {
                Side::Tx => RX_SEQ,
                Side::Credit => CREDIT_SEQ,
            }
    }

    fn seq(&self) -> u32 {
        self.link.read(self.seq_offset())
    }

    fn used(&self) -> u32 {
        let (head, tail) = match self.side {
            Side::Tx => (self.link.read(self.sram + HEAD), self.ddr.read(TAIL)),
            Side::Credit => (self.ddr.read(HEAD), self.link.read(self.sram + TAIL)),
        };
        head.wrapping_sub(tail)
    }

    /// The ring holds what RP1 sleeps on: nothing to read, or no space to write.
    fn blocked(&self) -> bool {
        self.used() == if self.side == Side::Tx { 0 } else { self.depth }
    }
}

fn channel(fw: &Firmware) -> rp1_linux::Result<Channel<u32, u32>> {
    fw.channel(CHANNEL)
}

fn wait(mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + TIMEOUT;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_micros(100));
    }
}

/// Bring RP1 to sleep on `side` with the product client, commit the seq of its ticket as the
/// product does (arm loaded after the ring words, seq read back) and die without the doorbell.
pub fn die(side: Side) -> Result<()> {
    let watch = Ring::open(side, false)?;
    {
        let fw = Firmware::open()?;
        fw.wait_ready(Duration::from_secs(10))?;
        let (mut tx, mut rx) = channel(&fw)?.split();
        while rx.try_recv()?.is_some() {}
        match side {
            Side::Tx => {
                tx.send(&NONCE)?;
                if rx.recv(TIMEOUT)? != NONCE {
                    return Err("wrong echo before the death".into());
                }
            }
            // One request more than the replies that fit.
            Side::Credit => {
                for value in 0..=watch.depth {
                    tx.send_until(&value, Instant::now() + TIMEOUT)?;
                }
            }
        }
        if !wait(|| watch.blocked() && watch.arm() & 1 == 1 && watch.seq() != watch.arm()) {
            return Err(Missed("RP1 did not go to sleep on the ring".into()).into());
        }
    }
    drop(watch);
    let ring = Ring::open(side, true)?;
    let blocked = ring.blocked();
    let arm = ring.arm();
    if !blocked || arm & 1 == 0 || arm == u32::MAX || ring.seq() == arm {
        return Err(Missed(format!("arm={arm} seq={} at the commit", ring.seq())).into());
    }
    ring.link.write(ring.seq_offset(), arm)?;
    println!(
        "ATTACH_DEAD side={} ticket={arm} seq={} ack={} used={}",
        side.name(),
        ring.seq(),
        ring.ack(),
        ring.used()
    );
    unsafe { libc::raise(libc::SIGKILL) };
    unreachable!()
}

/// The normal client after [`die`]. RP1 has to replace the spent ticket after the open and
/// before this client sends or receives anything.
pub fn open(side: Side) -> Result<()> {
    let ring = Ring::open(side, false)?;
    let ticket = ring.arm();
    if ticket & 1 == 0 || ring.seq() != ticket || ring.ack() == ticket || !ring.blocked() {
        return Err(Missed(format!(
            "no spent ticket: arm={ticket} seq={} ack={} used={}",
            ring.seq(),
            ring.ack(),
            ring.used()
        ))
        .into());
    }
    let fw = Firmware::open()?;
    fw.wait_ready(Duration::from_secs(10))?;
    let quiet = Instant::now();
    while quiet.elapsed() < QUIET {
        if ring.arm() != ticket {
            let after = quiet.elapsed().as_micros();
            return Err(Missed(format!("RP1 woke on its own after {after} us")).into());
        }
        std::thread::sleep(Duration::from_micros(100));
    }
    let quiet = quiet.elapsed();

    let start = Instant::now();
    let (mut tx, mut rx) = channel(&fw)?.split();
    let woken = wait(|| ring.arm() != ticket);
    let elapsed = start.elapsed();
    let messages = (|| -> rp1_linux::Result<bool> {
        if side == Side::Tx {
            tx.send(&NONCE)?;
            return Ok(rx.recv(TIMEOUT)? == NONCE);
        }
        for value in 0..=ring.depth {
            if rx.recv(TIMEOUT)? != value {
                return Ok(false);
            }
        }
        Ok(true)
    })();
    println!(
        "ATTACH side={} ticket={ticket} quiet_us={} woken={} wake_us={} messages={}",
        side.name(),
        quiet.as_micros(),
        u8::from(woken),
        elapsed.as_micros(),
        match messages {
            Ok(true) => "ok",
            Ok(false) => "wrong",
            Err(Error::Timeout) => "Timeout",
            Err(Error::NotifyLost) => "NotifyLost",
            Err(_) => "error",
        }
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rp1_proto::{
        shm::{CONTROL_SIZE, Overflow, RingRx, RingTx, ring_body_size, wake::Words},
        wake::Session,
    };
    use std::fs::OpenOptions;

    const LEN: usize = 0x4000;
    const SRAM: usize = 0x200;
    const DEPTH: u32 = 8;

    /// Shared mappings of one unlinked file in place of a UIO node.
    fn page(name: &str) -> Page {
        let path = std::env::temp_dir().join(format!("l2-attach-{}-{name}", std::process::id()));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        std::fs::remove_file(&path).unwrap();
        file.set_len(LEN as u64).unwrap();
        Page::map(file).unwrap()
    }

    fn ring(side: Side) -> Ring {
        let name = side.name();
        Ring {
            link: page(&format!("{name}-link")),
            ddr: page(&format!("{name}-ddr")),
            side,
            sram: SRAM,
            depth: DEPTH,
        }
    }

    /// The ring as the product's endpoints and tickets see it, for `Ring`'s own word offsets.
    #[test]
    fn a_ring_reads_and_spends_the_ticket_that_the_product_uses() {
        let session = Session::new(2, 2).unwrap();
        let live = || Ok(session);
        let body = ring_body_size(4, DEPTH as usize).unwrap();
        for side in [Side::Tx, Side::Credit] {
            let ring = ring(side);
            let sram = ring.link.base.wrapping_add(SRAM);
            let ddr = ring.ddr.base;
            // The writer's part is in SRAM for Linux -> RP1 and in DDR for RP1 -> Linux.
            let (data, ctrl, words) = match side {
                Side::Tx => (sram, ddr, unsafe { Words::rx(sram, ddr) }),
                Side::Credit => (ddr, sram, unsafe { Words::credit(ddr, sram) }),
            };
            let reject = Overflow::Reject;
            let mut tx =
                unsafe { RingTx::<u32>::attach(data, body, ctrl, CONTROL_SIZE, DEPTH, reject) }
                    .unwrap();
            let mut rx =
                unsafe { RingRx::<u32>::attach(data, body, ctrl, CONTROL_SIZE, DEPTH, reject) }
                    .unwrap();
            let mut waiter = unsafe { words.waiter(session, live) }.unwrap();

            assert_eq!(ring.used(), 0);
            assert_eq!(ring.blocked(), side == Side::Tx);
            for value in 0..DEPTH {
                tx.push(&value).unwrap();
                assert_eq!(ring.used(), value + 1);
            }
            assert_eq!(ring.blocked(), side == Side::Credit);
            assert_eq!(rx.pop().unwrap(), Some(0));
            assert_eq!(ring.used(), DEPTH - 1);
            assert!(!ring.blocked());

            waiter.arm().unwrap();
            let ticket = ring.arm();
            assert!(ticket & 1 == 1 && ring.seq() != ticket && ring.ack() != ticket);
            let kick = || {
                unsafe { words.publisher(session, live) }
                    .unwrap()
                    .needs_recovery_kick()
                    .unwrap()
            };
            assert!(!kick());
            // What `die` commits is what the next open has to find.
            ring.link.write(ring.seq_offset(), ticket).unwrap();
            assert_eq!(ring.seq(), ticket);
            assert!(kick() && waiter.pending().unwrap());
            assert!(waiter.acknowledge().unwrap());
            assert_eq!(ring.ack(), ticket);
            assert!(!kick());
        }
    }

    #[test]
    fn a_side_is_named_as_the_verifier_reads_it() {
        for side in [Side::Tx, Side::Credit] {
            assert!(side.name().parse() == Ok(side));
        }
        assert!("rx".parse::<Side>().is_err());
    }
}
