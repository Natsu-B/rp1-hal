use crate::{Control, make_nonce, proof, rings, rp1, stack};
use rp1_hal::{fugit::ExtU32, log, timer::Alarm};
use rp1_link::{Block, flush_window};
use rp1_rt::{Proc0, Proc1, entry, interrupt, interrupt::Slot, shared, sync::Spsc};

use proof::{Entries, mark, now, ticker};
use rings::{Reader, Ticks, command};

#[shared]
static PEER_STACK: Spsc<u32, 2, Proc1, Proc0> = Spsc::new();

static ALARM: Slot<Option<Alarm<0>>, 0> = Slot::empty();
static BELL: Slot<Option<rp1::Doorbell0>, 0> = Slot::empty();
static BELL_ENTRIES: Entries = Entries::new();

#[interrupt(proc0)]
fn TIMER_0() {
    ticker::on_alarm(&ALARM, 0);
}

#[interrupt(proc0)]
fn IO_BANK0() {
    if let Some(bell) = BELL.with(|bell| *bell)
        && bell.is_pending()
    {
        bell.ack_and_signal();
        BELL_ENTRIES.enter(0);
    }
}

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    let stack = unsafe { stack::paint(0) };
    let mut sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    let nonce = make_nonce([sys.report.perstn_wait_us, sys.report.link_wait_us, now()]);
    proof::set_nonce(nonce);
    proof::publish_nonce();
    mark!("IRQ_PROC0_BEGIN");
    p.proc1.launch(&mut core).unwrap();

    ALARM.put(p.TIMER_ALARM0).ok().unwrap();
    proof::timer_test(&ALARM, &mut p.irq.TIMER_0, 0, &mut || {});
    BELL.put(p.doorbell).ok().unwrap();
    proof::doorbell_test(p.doorbell, &BELL_ENTRIES, &mut p.irq.IO_BANK0, &mut || {});
    p.irq.TIMER_0.enable();
    rp1::link::enable_on_request(&mut sys.pcie, &mut p.irq.IO_BANK0, 10.secs()).unwrap();
    let rp1::link::Proc0Link {
        down0,
        events0,
        tick0,
        control0,
    } = p.link.open(&mut p.irq.IO_BANK0).unwrap();

    let mut peer = PEER_STACK.consumer(&mut core);
    let peer_free = loop {
        if let Some(free) = peer.pop() {
            break free;
        }
        rp1_rt::wait_for_event();
    };
    mark!(
        "IRQ_PROC0_STACK p0_free={} p1_free={}",
        stack.free_bytes(),
        peer_free
    );
    proof::expect(
        stack.free_bytes() >= proof::MIN_STACK_FREE && peer_free >= proof::MIN_STACK_FREE,
        "proc0_stack",
    );
    if proof::fails() == 0 {
        mark!("IRQ_PROC0_PASS");
    }
    let mut commands = Commands0 {
        control: control0,
        events: events0,
        io: Io {
            down: Reader::new(down0),
            ticks: Ticks::new(tick0),
            bell: p.doorbell,
            acked: BELL_ENTRIES.count(),
            ticks_served: ticker::TICKS.count(),
        },
        seen: 0,
        last: 0,
    };
    p.doorbell.raise();
    loop {
        commands.io.service();
        // The lab control block is an explicitly polled endpoint.
        commands.serve();
    }
}

#[entry(proc1)]
fn main1(mut core: Proc1, _p: rp1::Proc1Resources) -> ! {
    let stack = unsafe { stack::paint(1) };
    PEER_STACK
        .producer(&mut core)
        .push(stack.free_bytes())
        .unwrap();
    rp1_rt::send_event();
    loop {
        rp1_rt::wait_for_event();
    }
}

/// proc0's commands on `control0` (the [`rings::command`] numbers), answered in the block as
/// proc1 answers its own: word 4 = 2, word 5 = errors, word 6 = µs.
struct Commands0 {
    control: Block<Control>,
    events: rp1::link::Events0,
    io: Io,
    /// The block's sequence and the request id last served.
    seen: u32,
    last: u32,
}
impl Commands0 {
    fn serve(&mut self) {
        let sequence = self.control.sequence();
        if sequence == self.seen {
            return;
        }
        let Ok(mut request) = self.control.read() else {
            return;
        };
        self.seen = sequence;
        if request[0] == self.last || request[0] == 0 {
            return;
        }
        self.last = request[0];
        let (command, count, seed) = (request[1], request[2], request[3]);
        let start = now();
        let errors = match command {
            command::EVENTS => rings::send_events(
                &mut self.events,
                count,
                seed,
                request[8],
                request[9],
                || self.io.service(),
            ),
            command::TICKS => {
                ticker::stop(&ALARM);
                self.io.ticks.start(seed);
                self.io.ticks_served = 0;
                ticker::start(&ALARM, request[8].max(50), count);
                0
            }
            command::TICK_REPORT => {
                request[8..11].copy_from_slice(&self.io.ticks.words());
                request[11] = ticker::late_max_us();
                0
            }
            _ => rings::down_command(&mut self.io.down, &mut request).unwrap_or(1),
        };
        request[4] = 2;
        request[5] = errors;
        request[6] = now().wrapping_sub(start);
        request[7] = 0;
        unsafe { self.control.write(&request) };
        flush_window();
        log!(
            "p0 shm cmd={} count={} errors={} us={}\n",
            command,
            count,
            errors,
            request[6]
        )
        .unwrap();
    }
}

struct Io {
    down: Reader<26, 0>,
    ticks: Ticks,
    bell: rp1::Doorbell0,
    acked: u32,
    ticks_served: u32,
}

impl Io {
    fn service(&mut self) {
        let entries = BELL_ENTRIES.count();
        if entries != self.acked {
            let more = self.down.drain(entries.wrapping_sub(self.acked));
            self.acked = entries;
            if more {
                self.bell.raise();
            }
        }
        let ticks = ticker::TICKS.count();
        while self.ticks_served != ticks {
            self.ticks.on_tick();
            self.ticks_served += 1;
        }
    }
}
