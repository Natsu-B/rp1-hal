//! The responses, register writes and votes equal those of the former implementation, which
//! copied clock entries, read the fixed clocks' registers twice and built every response in memory.
//!
//! [`former`] is a transcription of it: the generator methods are functions, the responses are
//! vectors and the clock table is [`RP1_CLOCKS`]. It shares only the table, the enums and the
//! message constants with the product. Its register checks and their values are its own.
extern crate std;

use super::*;
use std::{collections::BTreeMap, vec, vec::Vec};

mod former {
    use super::*;

    #[derive(Clone, Copy)]
    enum Role {
        Fixed(u32),
        Linux(Generator),
        Held,
    }

    fn ok(data: &[u32]) -> Vec<u32> {
        [&[0], data].concat()
    }

    fn named(prefix: &[u32], name: &str, suffix: &[u32]) -> Vec<u32> {
        let mut data = [0u32; MAX_RESPONSE - 1];
        data[..prefix.len()].copy_from_slice(prefix);
        for (i, b) in name.bytes().take(15).enumerate() {
            data[prefix.len() + i / 4] |= u32::from(b) << ((i % 4) * 8);
        }
        let end = prefix.len() + 4;
        data[end..end + suffix.len()].copy_from_slice(suffix);
        ok(&data[..end + suffix.len()])
    }

    pub fn state(g: Generator, r: &mut impl Registers) -> Option<PhysicalState> {
        let ctrl = r.read(g.ctrl);
        let aux = (ctrl & AUXSRC_MASK) >> AUXSRC_SHIFT;
        let parent = g.parents.iter().find(|p| u32::from(p.0) == aux)?.1;
        if g.frac && r.read(g.ctrl + 8) != 0 {
            return None;
        }
        let div = match r.read(g.ctrl + 4) {
            0 => 1 << 16,
            n => n,
        };
        Some(PhysicalState {
            rate_hz: parent.hz() / div,
            enabled: ctrl & CTRL_ENABLE != 0,
        })
    }

    pub fn choose(g: Generator, rate: u32, round: Round) -> Option<(u8, u32, u32)> {
        if rate == 0 {
            return None;
        }
        let mut best: Option<(u8, u32, u32)> = None;
        for &(aux, parent) in g.parents {
            let p = parent.hz();
            let (lo, hi) = (p.div_ceil(g.max_hz).max(1), g.div_max);
            for div in [p / rate, p.div_ceil(rate)] {
                let div = div.clamp(lo, hi);
                let got = p / div;
                let fits = match round {
                    Round::Down => got <= rate,
                    Round::Up => got >= rate,
                    Round::Nearest => true,
                };
                if fits && best.is_none_or(|b| got.abs_diff(rate) < b.2.abs_diff(rate)) {
                    best = Some((aux, div, got));
                }
            }
        }
        best
    }

    pub fn range(g: Generator) -> (u32, u32) {
        let mut low = u32::MAX;
        let mut high = 0;
        for &(_, parent) in g.parents {
            low = low.min(parent.hz() / g.div_max);
            high = high.max(parent.hz() / parent.hz().div_ceil(g.max_hz).max(1));
        }
        (low, high)
    }

    fn program(g: Generator, r: &mut impl Registers, aux: u8, div: u32) {
        let ctrl = r.read(g.ctrl);
        if ctrl & CTRL_ENABLE != 0 {
            r.write(g.ctrl, ctrl & !CTRL_ENABLE);
        }
        r.write(g.ctrl + 4, div);
        if g.frac {
            r.write(g.ctrl + 8, 0);
        }
        let new = (ctrl & !(AUXSRC_MASK | CTRL_ENABLE)) | (u32::from(aux) << AUXSRC_SHIFT);
        r.write(g.ctrl, new);
        if ctrl & CTRL_ENABLE != 0 {
            r.write(g.ctrl, new | CTRL_ENABLE);
        }
    }

    fn set_enabled(g: Generator, r: &mut impl Registers, on: bool) {
        let ctrl = r.read(g.ctrl);
        let new = if on {
            ctrl | CTRL_ENABLE
        } else {
            ctrl & !CTRL_ENABLE
        };
        if new != ctrl {
            r.write(g.ctrl, new);
        }
    }

    /// PLL_SYS CS, PWR, FBDIV_INT, FBDIV_FRAC and PRIM.
    fn pll(read: &mut impl FnMut(usize) -> u32) -> [u32; 5] {
        [0x00, 0x04, 0x08, 0x0c, 0x10].map(|offset| read(0x4002_0000 + offset))
    }

    fn pll_is_200mhz([cs, pwr, fb_int, fb_frac, prim]: [u32; 5]) -> bool {
        cs == 0x8000_0001 && pwr == 4 && fb_int == 20 && fb_frac == 0 && prim & !0x10 == 0x0005_1000
    }

    fn sys_once(read: &mut impl FnMut(usize) -> u32) -> Option<u32> {
        let [ctrl, div, sel] = [0x14, 0x18, 0x20].map(|offset| read(0x4001_8000 + offset));
        let pll = pll(read);
        match (ctrl & 3, div, sel) {
            (0, 1, 1) => Some(50_000_000),
            (2, 1, 4) if pll_is_200mhz(pll) => Some(200_000_000),
            _ => None,
        }
    }

    fn uart_once(read: &mut impl FnMut(usize) -> u32) -> Option<u32> {
        let registers = [0x54, 0x58, 0x60].map(|offset| read(0x4001_8000 + offset));
        (registers == [0x1000_0840, 1, 1]).then_some(50_000_000)
    }

    /// `once` read twice. `None` if it is or if the two differ.
    fn twice<R: FnMut(usize) -> u32>(
        read: &mut R,
        once: impl Fn(&mut R) -> Option<u32>,
    ) -> Option<u32> {
        let first = once(read);
        (first == once(read)).then_some(first).flatten()
    }

    fn tuple_admitted(read: &mut impl FnMut(usize) -> u32) -> bool {
        let first = pll(read);
        first == pll(read) && pll_is_200mhz(first) && twice(read, uart_once) == Some(50_000_000)
    }

    pub fn fixed_state(
        id: u32,
        read: &mut impl FnMut(usize) -> u32,
    ) -> Result<PhysicalState, Status> {
        let on = |rate_hz| {
            Ok(PhysicalState {
                rate_hz,
                enabled: true,
            })
        };
        match id {
            id::UART_APB if tuple_admitted(read) => Ok(PhysicalState {
                rate_hz: 100_000_000,
                enabled: read(0x4002_0010) & 0x10 != 0,
            }),
            id::UART => twice(read, uart_once).map_or(Err(Status::HardwareError), on),
            id::SYS => twice(read, sys_once).map_or(Err(Status::HardwareError), on),
            id::SLOW_SYS if read(0x4001_8028) == 1 && read(0x4001_8030) == 1 => on(50_000_000),
            id::UART_APB | id::SLOW_SYS => Err(Status::HardwareError),
            _ => Err(Status::NotFound),
        }
    }

    pub struct Server<H> {
        pub hw: H,
        pub votes: u32,
        pub held: u32,
    }

    impl<H: ClockHardware> Server<H> {
        pub fn handle(&mut self, header: u32, a: &[u32]) -> Vec<u32> {
            self.dispatch(header, a)
                .unwrap_or_else(|status| vec![status as i32 as u32])
        }

        fn clock(&mut self, id: u32) -> Result<(ClockSpec, PhysicalState, Role), Status> {
            let spec = *RP1_CLOCKS.get(id as usize).ok_or(Status::NotFound)?;
            let (state, role) = match spec.kind {
                Kind::Fixed(rate) => {
                    let state = self.hw.fixed_state(id)?;
                    if state.rate_hz != rate || !state.enabled {
                        return Err(Status::HardwareError);
                    }
                    (state, Role::Fixed(rate))
                }
                Kind::Linux(g) => {
                    let state = state(g, &mut self.hw).ok_or(Status::HardwareError)?;
                    if self.held & (1 << id) != 0 {
                        (state, Role::Held)
                    } else {
                        (state, Role::Linux(g))
                    }
                }
            };
            Ok((spec, state, role))
        }

        fn dispatch(&mut self, header: u32, a: &[u32]) -> Result<Vec<u32>, Status> {
            if header & 0xf000_0300 != 0 {
                return Err(Status::ProtocolError);
            }
            let protocol = ((header >> 10) & 0xff) as u8;
            let message = (header & 0xff) as u8;
            let expected = match (protocol, message) {
                (BASE_PROTOCOL, 0 | 1 | 3 | 4 | 5) | (CLOCK_PROTOCOL, 0 | 1) => 0,
                (BASE_PROTOCOL, 2 | 6 | 7) | (CLOCK_PROTOCOL, 2 | 3 | 6) => 1,
                (CLOCK_PROTOCOL, 4 | 7) => 2,
                (CLOCK_PROTOCOL, 5) => 4,
                _ => return Err(Status::NotSupported),
            };
            if a.len() != expected {
                return Err(Status::InvalidParameters);
            }
            Ok(match (protocol, message) {
                (_, 0) => ok(&[VERSION_2_0]),
                (BASE_PROTOCOL, 1) => ok(&[0x0201]),
                (BASE_PROTOCOL, 2) => {
                    if a[0] > 7 {
                        return Err(Status::NotSupported);
                    }
                    ok(&[0])
                }
                (BASE_PROTOCOL, 3) => named(&[], "Natsu-B", &[]),
                (BASE_PROTOCOL, 4) => named(&[], "rp1-hal", &[]),
                (BASE_PROTOCOL, 5) => ok(&[1]),
                (BASE_PROTOCOL, 6) => match a[0] {
                    0 => ok(&[1, u32::from(CLOCK_PROTOCOL)]),
                    1 => ok(&[0]),
                    _ => return Err(Status::InvalidParameters),
                },
                (BASE_PROTOCOL, 7) => match a[0] {
                    0 => named(&[0], "RP1", &[]),
                    1 | 0xffff_ffff => named(&[1], "OSPM", &[]),
                    _ => return Err(Status::NotFound),
                },
                (CLOCK_PROTOCOL, 1) => ok(&[RP1_CLOCKS.len() as u32]),
                (CLOCK_PROTOCOL, 2) => {
                    if a[0] > 7 {
                        return Err(Status::NotSupported);
                    }
                    ok(&[0])
                }
                (CLOCK_PROTOCOL, 3) => {
                    let (spec, state, _) = self.clock(a[0])?;
                    named(&[u32::from(state.enabled)], spec.name, &[0])
                }
                (CLOCK_PROTOCOL, 4) => {
                    let (_, state, role) = self.clock(a[0])?;
                    match (a[1], role) {
                        (0, Role::Fixed(rate)) => ok(&[1, rate, 0]),
                        (0, Role::Held) => ok(&[1, state.rate_hz, 0]),
                        (0, Role::Linux(g)) => {
                            let (low, high) = range(g);
                            ok(&[2, low, 0, high, 0])
                        }
                        (1, Role::Fixed(_) | Role::Held) | (2, Role::Linux(_)) => ok(&[0]),
                        _ => return Err(Status::InvalidParameters),
                    }
                }
                (CLOCK_PROTOCOL, 5) => {
                    if a[0] & !0xc != 0 {
                        return Err(Status::InvalidParameters);
                    }
                    let (_, state, role) = self.clock(a[1])?;
                    if a[3] != 0 {
                        return Err(Status::InvalidParameters);
                    }
                    match role {
                        Role::Fixed(rate) if a[2] == rate => {}
                        Role::Held if a[2] == state.rate_hz => {}
                        Role::Fixed(_) | Role::Held => return Err(Status::Denied),
                        Role::Linux(g) => {
                            let (aux, div, _) = choose(g, a[2], Round::from_flags(a[0]))
                                .ok_or(Status::InvalidParameters)?;
                            program(g, &mut self.hw, aux, div);
                        }
                    }
                    ok(&[])
                }
                (CLOCK_PROTOCOL, 6) => {
                    let (_, state, _) = self.clock(a[0])?;
                    ok(&[state.rate_hz, 0])
                }
                (CLOCK_PROTOCOL, 7) => {
                    if a[1] & !1 != 0 {
                        return Err(Status::InvalidParameters);
                    }
                    let (_, _, role) = self.clock(a[0])?;
                    let on = a[1] & 1 != 0;
                    if let Role::Linux(g) = role {
                        set_enabled(g, &mut self.hw, on);
                    }
                    if on {
                        self.votes |= 1 << a[0];
                    } else {
                        self.votes &= !(1 << a[0]);
                    }
                    ok(&[])
                }
                _ => return Err(Status::NotSupported),
            })
        }
    }

    pub fn serve<H: ClockHardware>(server: &mut Server<H>, t: &mut impl Transport) -> Served {
        if !t.take_event() {
            return Served::NoEvent;
        }
        t.barrier();
        if t.read(STATUS) & FREE != 0 {
            return Served::Duplicate;
        }
        let length = t.read(LENGTH) as usize;
        let header = t.read(HEADER);
        let flags = t.read(FLAGS);
        let mut args = [0u32; MAX_ARGS];
        let response = if !(4..=4 + 4 * MAX_ARGS).contains(&length) || !length.is_multiple_of(4) {
            vec![Status::ProtocolError as i32 as u32]
        } else {
            let n = (length - 4) / 4;
            for (i, v) in args[..n].iter_mut().enumerate() {
                *v = t.read(PAYLOAD + i);
            }
            server.handle(header, &args[..n])
        };
        for (i, v) in response.iter().enumerate() {
            t.write(PAYLOAD + i, *v);
        }
        t.write(LENGTH, (4 + 4 * response.len()) as u32);
        t.barrier();
        t.write(STATUS, FREE);
        t.barrier();
        if flags & FLAG_INTR != 0 {
            t.notify();
        }
        Served::Request
    }
}

/// The registers behind every clock. Each of `changes` replaces one value from the n-th read on.
#[derive(Clone)]
struct Hw {
    former: bool,
    registers: BTreeMap<usize, u32>,
    writes: Vec<(usize, u32)>,
    reads: usize,
    changes: Vec<(usize, usize, u32)>,
}

impl Hw {
    /// All clocks in the state the cold bring-up leaves them in.
    fn ready(former: bool) -> Self {
        let mut registers = BTreeMap::from(FIXED);
        for spec in RP1_CLOCKS {
            if let Kind::Linux(g) = spec.kind {
                let aux = u32::from(g.parents[0].0);
                registers.insert(g.ctrl, 0x1000_0000 | CTRL_ENABLE | (aux << AUXSRC_SHIFT));
                registers.insert(g.ctrl + 4, 1);
                registers.insert(g.ctrl + 8, 0);
            }
        }
        Self {
            former,
            registers,
            writes: Vec::new(),
            reads: 0,
            changes: Vec::new(),
        }
    }
}

/// CLK_SYS, CLK_SLOW_SYS and CLK_UART, then PLL_SYS CS, PWR, FBDIV_INT, FBDIV_FRAC and PRIM.
const FIXED: [(usize, u32); 13] = [
    (0x4001_8014, 2),
    (0x4001_8018, 1),
    (0x4001_8020, 4),
    (0x4001_8028, 1),
    (0x4001_8030, 1),
    (0x4001_8054, 0x1000_0840),
    (0x4001_8058, 1),
    (0x4001_8060, 1),
    (0x4002_0000, 0x8000_0001),
    (0x4002_0004, 4),
    (0x4002_0008, 20),
    (0x4002_000c, 0),
    (0x4002_0010, 0x0005_1010),
];

impl Registers for Hw {
    fn read(&mut self, address: usize) -> u32 {
        for &(at, register, value) in &self.changes {
            if self.reads >= at {
                self.registers.insert(register, value);
            }
        }
        self.reads += 1;
        self.registers[&address]
    }
    fn write(&mut self, address: usize, value: u32) {
        assert!(self.registers.insert(address, value).is_some());
        self.writes.push((address, value));
    }
}

impl ClockHardware for Hw {
    fn fixed_state(&mut self, id: u32) -> Result<PhysicalState, Status> {
        if self.former {
            former::fixed_state(id, &mut |address| self.read(address))
        } else {
            fixed_state(id, |address| self.read(address))
        }
    }
}

/// Both implementations over equal registers.
struct Pair {
    former: former::Server<Hw>,
    server: Server<'static, Hw>,
}

impl Pair {
    fn new(held: u32, registers: &[(usize, u32)]) -> Self {
        let hw = |former| {
            let mut hw = Hw::ready(former);
            hw.registers.extend(registers.iter().copied());
            hw
        };
        Self {
            former: former::Server {
                hw: hw(true),
                votes: 0,
                held,
            },
            server: Server::new(RP1_CLOCKS, hw(false)).holding(held),
        }
    }

    fn request(&mut self, header: u32, args: &[u32]) {
        let expected = self.former.handle(header, args);
        let response = self.server.handle(header, args);
        let at = std::format!("{header:#x} {args:x?} held {:#x}", self.former.held);
        assert_eq!(response.words[..response.len], expected, "{at}");
        self.same(&at);
    }

    /// The same request through the channel: every store in the same order.
    fn serve(&mut self, channel: &Channel) {
        let (mut old, mut new) = (channel.clone(), channel.clone());
        let served = former::serve(&mut self.former, &mut old);
        assert_eq!(serve(&mut self.server, &mut new), served);
        let at = std::format!("{:x?}", channel.words);
        let length = channel.words[LENGTH] as usize;
        let payload_words = if (4..=4 + 4 * MAX_ARGS).contains(&length) && length.is_multiple_of(4)
        {
            (length - 4) / 4
        } else {
            0
        };
        for &(word, after_store) in &new.reads {
            if word >= PAYLOAD {
                assert!(
                    word < PAYLOAD + payload_words,
                    "read word {word} outside request {at}"
                );
                assert!(!after_store, "read word {word} after a response store {at}");
            }
        }
        assert_eq!(new.log, old.log, "{at}");
        assert_eq!(new.words, old.words, "{at}");
        self.same(&at);
    }

    fn same(&mut self, at: &str) {
        let (old, new) = (&mut self.former.hw, &mut self.server.hw);
        assert_eq!(new.writes, old.writes, "{at}");
        assert_eq!(new.registers, old.registers, "{at}");
        assert_eq!(self.server.votes, self.former.votes, "{at}");
        old.writes.clear();
        new.writes.clear();
    }
}

#[derive(Clone)]
struct Channel {
    words: [u32; WORDS],
    event: bool,
    log: Vec<(usize, u32)>,
    reads: Vec<(usize, bool)>,
}

impl Channel {
    fn new(header: u32, length: u32, args: [u32; 4], flags: u32) -> Self {
        // Words the request does not set keep a pattern, as a shorter response must leave them.
        let mut words = [0xa5a5_a5a5; WORDS];
        words[STATUS] = 0;
        words[FLAGS] = flags;
        words[LENGTH] = length;
        words[HEADER] = header;
        words[PAYLOAD..PAYLOAD + 4].copy_from_slice(&args);
        Self {
            words,
            event: true,
            log: Vec::new(),
            reads: Vec::new(),
        }
    }
}

const BARRIER: usize = 100;
const NOTIFY: usize = 101;
const ACK: usize = 102;

impl Transport for Channel {
    fn take_event(&mut self) -> bool {
        self.log.push((ACK, 0));
        core::mem::take(&mut self.event)
    }
    fn read(&mut self, word: usize) -> u32 {
        let after_store = self.log.iter().any(|&(position, _)| position < WORDS);
        self.reads.push((word, after_store));
        self.words[word]
    }
    fn write(&mut self, word: usize, value: u32) {
        self.words[word] = value;
        self.log.push((word, value));
    }
    fn barrier(&mut self) {
        self.log.push((BARRIER, 0));
    }
    fn notify(&mut self) {
        self.log.push((NOTIFY, 0));
    }
}

const fn header(protocol: u8, message: u8) -> u32 {
    (0x2a << 18) | ((protocol as u32) << 10) | message as u32
}

const CLOCK_IDS: [u32; 17] = [
    0,
    1,
    2,
    3,
    4,
    5,
    6,
    7,
    8,
    9,
    10,
    11,
    12,
    13,
    31,
    32,
    u32::MAX,
];
const HELD: [u32; 4] = [0, 1 << id::ADC, 1 << id::PWM0 | 1 << id::PWM1, 0xffff_ffff];

/// Requests of every Clock message for one clock. `rates` of RATE_SET.
fn clock_requests(id: u32, rates: &[u32]) -> Vec<(u32, Vec<u32>)> {
    let clock = |message, args: &[u32]| (header(CLOCK_PROTOCOL, message), args.to_vec());
    let mut requests = vec![clock(3, &[id]), clock(6, &[id])];
    for a1 in [0, 1, 2, 3, u32::MAX] {
        requests.push(clock(4, &[id, a1]));
        requests.push(clock(7, &[id, a1]));
        requests.push(clock(6, &[id]));
    }
    for flags in [0, 1, 2, 4, 8, 0xc, 0x10, u32::MAX] {
        for &rate in rates {
            for high in [0, 1] {
                requests.push(clock(5, &[flags, id, rate, high]));
            }
            requests.push(clock(6, &[id]));
        }
    }
    requests
}

const RATES: [u32; 16] = [
    0,
    1,
    763,
    100_000,
    2_500_000,
    12_288_000,
    25_000_000,
    33_000_000,
    48_000_000,
    50_000_000,
    76_800_000,
    100_000_000,
    125_000_000,
    200_000_000,
    400_000_000,
    u32::MAX,
];

#[test]
fn every_message_and_argument_count() {
    let mut pair = Pair::new(0, &[]);
    for protocol in [
        0,
        0x0f,
        BASE_PROTOCOL,
        0x11,
        0x13,
        CLOCK_PROTOCOL,
        0x15,
        0xff,
    ] {
        for message in 0..=u8::MAX {
            for value in CLOCK_IDS {
                for count in 0..=6 {
                    pair.request(header(protocol, message), &[value; 6][..count]);
                }
            }
        }
    }
    for bit in 0..32 {
        pair.request(header(CLOCK_PROTOCOL, 6) ^ (1 << bit), &[1]);
    }
}

#[test]
fn every_clock_message_for_every_clock() {
    for held in HELD {
        let mut pair = Pair::new(held, &[]);
        for id in CLOCK_IDS {
            for (header, args) in clock_requests(id, &RATES) {
                pair.request(header, &args);
            }
        }
    }
}

/// Drift detection: every register of every clock off its admitted value, one at a time.
#[test]
fn every_register_off_its_value() {
    let ready = Hw::ready(false).registers;
    let mut errors = 0;
    for (&register, &good) in &ready {
        let flips = (0..32).map(|bit| good ^ (1 << bit));
        for value in flips.chain([0, 1, 2, 4, u32::MAX]) {
            for held in [0, 0xffff_ffff] {
                for id in 0..RP1_CLOCKS.len() as u32 {
                    let mut pair = Pair::new(held, &[(register, value)]);
                    for (header, args) in clock_requests(id, &[50_000_000]) {
                        pair.request(header, &args);
                    }
                    let state = pair.server.handle(header(CLOCK_PROTOCOL, 6), &[id]);
                    errors += u32::from(state.words[0] as i32 == Status::HardwareError as i32);
                }
            }
        }
    }
    assert!(errors > 1_000, "{errors}");
}

#[test]
fn every_divider_parent_and_rate_choice() {
    for spec in RP1_CLOCKS {
        let Kind::Linux(g) = spec.kind else { continue };
        assert_eq!(g.range(), former::range(g));
        let parents = [50_000_000u32, 100_000_000, 125_000_000, 200_000_000];
        let edges = parents.iter().flat_map(|p| {
            (1..=300)
                .chain([65_534, 65_535, 65_536])
                .map(move |d| p / d)
        });
        let near = edges.flat_map(|rate| [rate.saturating_sub(1), rate, rate + 1]);
        for rate in near.chain(RATES) {
            for round in [Round::Down, Round::Up, Round::Nearest] {
                let expected = former::choose(g, rate, round);
                assert_eq!(
                    g.choose(rate, round),
                    expected,
                    "{} {rate} {round:?}",
                    spec.name
                );
            }
        }
        for aux in 0..32 {
            for (div, frac) in [(0, 0), (1, 0), (2, 1), (0xffff, 0), (u32::MAX, 0x8000_0000)] {
                let mut hw = Hw::ready(false);
                hw.registers.insert(g.ctrl, aux << AUXSRC_SHIFT);
                hw.registers.insert(g.ctrl + 4, div);
                hw.registers.insert(g.ctrl + 8, frac);
                assert_eq!(g.state(&mut hw.clone()), former::state(g, &mut hw));
            }
        }
    }
}

#[test]
fn names_fill_the_field_as_before() {
    let longest = "abcdefghijklmnopqrstuvwxyz";
    for len in 0..=longest.len() {
        let name = &longest[..len];
        let mut field = [0u32; 4];
        for (i, b) in name.bytes().take(15).enumerate() {
            field[i / 4] |= u32::from(b) << ((i % 4) * 8);
        }
        assert_eq!(name_field(name), field, "{name}");
    }
}

#[test]
fn every_store_to_the_channel_in_the_same_order() {
    let mut pair = Pair::new(1 << id::PWM0, &[]);
    let args = |values: &[u32]| {
        let mut words = [0x5a5a_5a5a; 4];
        words[..values.len()].copy_from_slice(values);
        words
    };
    for flags in [0, FLAG_INTR, 0xffff_fffe, u32::MAX] {
        for protocol in [BASE_PROTOCOL, CLOCK_PROTOCOL, 0x15] {
            for message in 0..10 {
                for length in (0..=32).chain([0x100, 0x8000_0008, u32::MAX]) {
                    for value in [0, 1, id::ETH, 12, u32::MAX] {
                        let header = header(protocol, message);
                        pair.serve(&Channel::new(header, length, [value; 4], flags));
                    }
                }
            }
        }
        for id in CLOCK_IDS {
            for (header, values) in clock_requests(id, &[25_000_000, 400_000_000]) {
                let length = 4 + 4 * values.len() as u32;
                pair.serve(&Channel::new(header, length, args(&values), flags));
            }
        }
    }
    let mut idle = Channel::new(header(CLOCK_PROTOCOL, 6), 8, [1; 4], FLAG_INTR);
    idle.words[STATUS] = FREE;
    pair.serve(&idle);
    idle.event = false;
    pair.serve(&idle);
}

/// The one difference. A register that changes after its single read of a request, which the
/// former second read could still see, is reported by the next request to the same clock.
#[test]
fn a_change_during_a_request_is_reported_by_it_or_by_the_next() {
    let rate_get = |id| (header(CLOCK_PROTOCOL, 6), [id]);
    let error = Status::HardwareError as i32 as u32;
    for id in [id::UART_APB, id::UART, id::SYS, id::SLOW_SYS] {
        let mut deferred = 0;
        for (register, good) in FIXED {
            let (header, args) = rate_get(id);
            let mut off = Pair::new(0, &[(register, !good)]);
            let depends = off.server.handle(header, &args).words[0] == error;
            for at in 0..40 {
                let mut pair = Pair::new(0, &[]);
                pair.server.hw.changes = vec![(at, register, !good)];
                let first = pair.server.handle(header, &args).words[0];
                let reads = pair.server.hw.reads;
                // Make the change visible even if it was due after this request's last read.
                pair.server.hw.changes = vec![(0, register, !good)];
                let next = pair.server.handle(header, &args).words[0];
                assert_eq!(next == error, depends);
                assert!(first == 0 || depends);
                if at == 0 {
                    assert_eq!(first == error, depends);
                }
                deferred += u32::from(depends && at < reads && first == 0);
            }
        }
        // PLL_SYS, CLK_SYS and CLK_UART registers read before the change can pass once.
        assert!(deferred > 0, "{id}");
    }
}

/// The case that the single read admits and the former second read did not: CLK_SYS CTRL leaves
/// its value after its read, and DIV_INT reaches its own before its read. The two never held
/// their values together.
#[test]
fn two_registers_that_swap_between_their_reads_pass_once() {
    let (header, args) = (header(CLOCK_PROTOCOL, 6), [id::SYS]);
    let (ctrl, div) = (0x4001_8014, 0x4001_8018);
    let mut pair = Pair::new(0, &[(div, 2)]);
    // The first read of both implementations is CTRL, the second DIV_INT.
    let swap = vec![(1, ctrl, 0), (1, div, 1)];
    pair.former.hw.changes = swap.clone();
    pair.server.hw.changes = swap;
    let error = Status::HardwareError as i32 as u32;
    assert_eq!(pair.former.handle(header, &args), [error]);
    assert_eq!(pair.server.handle(header, &args).words[0], 0);
    // The next request to the same clock reports it. One to another clock does not.
    assert_eq!(pair.server.handle(header, &[id::SLOW_SYS]).words[0], 0);
    assert_eq!(pair.server.handle(header, &args).words[0], error);
}

#[test]
fn generator_validation_handles_zero_max_hz() {
    assert!(
        !Generator {
            max_hz: 0,
            ..valid_generator()
        }
        .is_valid()
    );
}

#[test]
fn generator_validation_handles_zero_div_max() {
    assert!(
        !Generator {
            div_max: 0,
            ..valid_generator()
        }
        .is_valid()
    );
}

#[test]
fn generator_validation_handles_no_parents() {
    assert!(
        !Generator {
            parents: &[],
            ..valid_generator()
        }
        .is_valid()
    );
}

/// AUXSRC is five bits: 31 is the last selector, and 64 would land on `CTRL.ENABLE`.
#[test]
fn generator_validation_bounds_the_selector() {
    let with = |parents| Generator {
        parents,
        ..valid_generator()
    };
    assert!(with(&[(31, Source::Xosc)]).is_valid());
    assert!(!with(&[(32, Source::Xosc)]).is_valid());
    assert!(!with(&[(64, Source::Xosc)]).is_valid());
}

/// `choose` and `state` must map a selector to the same parent.
#[test]
fn generator_validation_rejects_a_repeated_selector() {
    let with = |parents| Generator {
        parents,
        ..valid_generator()
    };
    assert!(with(&[(0, Source::Xosc), (1, Source::Xosc)]).is_valid());
    assert!(!with(&[(0, Source::Xosc), (0, Source::Xosc)]).is_valid());
    assert!(!with(&[(1, Source::Xosc), (2, Source::Xosc), (1, Source::Xosc)]).is_valid());
}

fn valid_generator() -> Generator {
    Generator {
        ctrl: CLOCKS,
        frac: false,
        div_max: 1,
        max_hz: 50_000_000,
        parents: &[(0, Source::Xosc)],
    }
}

#[test]
fn no_table_is_driven_above_its_maximum_rate() {
    static PARENTS: [(u8, Source); 2] = [(0, Source::PllSys), (1, Source::Xosc)];
    let g = |max_hz, div_max| Generator {
        ctrl: CLOCKS,
        frac: false,
        div_max,
        max_hz,
        parents: &PARENTS,
    };
    let mut refused = 0;
    for max_hz in [
        1,
        1_000,
        780_000,
        784_314,
        1_000_000,
        50_000_000,
        200_000_000,
    ] {
        for div_max in [1, 3, 64, 255, 0xffff] {
            let g = g(max_hz, div_max);
            if !g.is_valid() {
                refused += 1;
                let table = [ClockSpec {
                    name: "g",
                    kind: Kind::Linux(g),
                }];
                let server = || Server::new(&table, Hw::ready(false));
                assert!(std::panic::catch_unwind(server).is_err());
                continue;
            }
            for rate in RATES {
                for round in [Round::Down, Round::Up, Round::Nearest] {
                    // The former `clamp` did not panic on this table.
                    let expected = former::choose(g, rate, round);
                    assert_eq!(g.choose(rate, round), expected);
                    if let Some((_, div, got)) = expected {
                        assert!(got <= max_hz && div <= div_max, "{max_hz} {div_max} {rate}");
                    }
                }
            }
        }
    }
    assert!((1..35).contains(&refused), "{refused}");
}

/// The fixed clocks' registers are read once per request. CLK_SLOW_SYS was already.
#[test]
fn fixed_clocks_read_each_register_once() {
    for (id, former, now) in [
        (id::UART_APB, 17, 8),
        (id::UART, 6, 3),
        (id::SYS, 16, 8),
        (id::SLOW_SYS, 2, 2),
    ] {
        let mut pair = Pair::new(0, &[]);
        pair.request(header(CLOCK_PROTOCOL, 6), &[id]);
        assert_eq!((pair.former.hw.reads, pair.server.hw.reads), (former, now));
    }
}
