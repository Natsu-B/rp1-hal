//! The RP1 side of `lab/client-crash`: proc1 checks the numbers of the clients' stream, answers
//! each message with its own next number, and reads the block for each call. It sleeps while the
//! link is idle, as a product does, and keeps its counts in the LAB words.
#![no_std]
#![no_main]

use ping_protocol::client_crash::{
    Blocks, Fault, IMAGE, Numbered, Stream, Value, answer, fault, numbered, word,
};
use rp1_hal::{fugit::ExtU32, log};
use rp1_link::Progress;
use rp1_proto::{LINK_START, lab};
use rp1_rt::{Proc0, Proc1, entry, isram};

rp1_rt::bind!();
type Word = u32;

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    let mut sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    log!("PLAT_INIT ok=1 {}\n", sys.report).unwrap();
    p.proc1.launch(&mut core).unwrap();
    rp1::link::enable_on_request(&mut sys.pcie, &mut p.irq.IO_BANK0, 10.secs()).unwrap();
    log!("CRASH1 ready\n").unwrap();
    loop {
        rp1_rt::wait_for_event();
    }
}

#[entry(proc1)]
fn main1(_core: Proc1, mut p: rp1::Proc1Resources) -> ! {
    set(word::IMAGE, IMAGE);
    let link = p.link.open(&mut p.irq.IO_BANK0).expect("link open failed");
    serve(link)
}

#[inline(always)]
fn set(word: usize, value: u32) {
    let at = LINK_START as usize + lab::START + 4 * word;
    unsafe { (at as *mut u32).write_volatile(value) }
}

/// Keep the first fault and the count.
struct Faults(u32);
impl Faults {
    #[inline(never)]
    fn add(&mut self, fault: Fault) {
        if self.0 == 0 {
            set(word::KIND, fault.kind);
            set(word::EXPECTED, fault.expected);
            set(word::GOT, fault.got);
        }
        self.0 += 1;
        rp1_proto::barrier();
        set(word::FAULTS, self.0);
    }
    /// The endpoints accept nothing after such an error.
    #[inline(never)]
    fn end(&mut self) -> ! {
        self.add(Fault {
            kind: fault::LINK,
            expected: 0,
            got: 0,
        });
        loop {
            rp1_rt::wait_for_event();
        }
    }
}

#[isram]
fn serve(link: rp1::link::Proc1Link) -> ! {
    let (mut channel, mut ask, setting) = (link.stream, link.ask, link.setting);
    let (mut stream, mut blocks, mut faults) = (Stream::default(), Blocks::default(), Faults(0));
    let (mut received, mut calls, mut open) = (0u32, 0u32, 0u32);
    loop {
        let streamed = channel.respond(8, |message: Numbered| {
            if let Err(fault) = stream.take(&message) {
                faults.add(fault);
            }
            let reply = numbered(received, message[1]);
            received += 1;
            reply
        });
        let asked = ask.serve(8, |asked: Word| {
            calls += 1;
            let Ok(seen) = setting.read() else {
                open += 1;
                return answer(0);
            };
            let seen: Value = seen;
            match blocks.check(asked, &seen) {
                Ok(seen) => answer(seen),
                Err(fault) => {
                    faults.add(fault);
                    answer(0)
                }
            }
        });
        for (word, count) in [
            (word::RECEIVED, received),
            (word::NEXT, stream.next),
            (word::REPEATS, stream.repeats),
            (word::MAX_REPEAT, stream.max_repeat),
            (word::CLIENTS, stream.clients),
            (word::CALLS, calls),
            (word::OPEN_BLOCKS, open),
        ] {
            set(word, count);
        }
        match (streamed, asked) {
            (Ok(Progress::Idle), Ok(Progress::Idle)) => rp1_rt::wait_for_event(),
            (Ok(_), Ok(_)) => {}
            _ => faults.end(),
        }
    }
}
