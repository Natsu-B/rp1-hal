//! Messages, checks and LAB words of `lab/client-crash`, shared by its firmware and its client.

/// Messages that one `send_slice` or `try_recv_into` moves: what one end can repeat or lose.
pub const BATCH: usize = 4;

/// A numbered message: its number, the client it is from or to, and a check word.
pub type Numbered = [u32; 3];
/// The block. The number is the first word and the rest follow from it.
pub type Value = [u32; 32];

#[inline(always)]
fn mix(number: u32, salt: u32) -> u32 {
    (number ^ salt.wrapping_mul(0x9e37_79b9)).wrapping_mul(0x85eb_ca6b)
}

#[inline(always)]
pub fn numbered(number: u32, client: u32) -> Numbered {
    [number, client, mix(number, client)]
}

#[inline(always)]
pub fn intact(message: &Numbered) -> bool {
    message[2] == mix(message[0], message[1])
}

#[inline(always)]
pub fn value(number: u32) -> Value {
    let mut value = [number; 32];
    let mut at = 1;
    while at < value.len() {
        value[at] = mix(number, at as u32);
        at += 1;
    }
    value
}

/// The reply to a call after a write of the block: RP1 read the number `seen`, or 0 for a block
/// inside a write section.
#[inline(always)]
pub fn answer(seen: u32) -> u32 {
    mix(seen, 0x4b)
}

/// The words, from the start of the LAB window. Proc1 writes all of them.
pub mod word {
    pub const IMAGE: usize = 0;
    /// Messages taken, repeats included. Each is answered with one numbered message.
    pub const RECEIVED: usize = 1;
    /// The number that the stream has reached.
    pub const NEXT: usize = 2;
    pub const REPEATS: usize = 3;
    pub const MAX_REPEAT: usize = 4;
    pub const CLIENTS: usize = 5;
    pub const CALLS: usize = 6;
    /// Calls that found the block inside a write section.
    pub const OPEN_BLOCKS: usize = 7;
    pub const FAULTS: usize = 8;
    /// The first fault: its kind and two numbers.
    pub const KIND: usize = 9;
    pub const EXPECTED: usize = 10;
    pub const GOT: usize = 11;
    pub const COUNT: usize = 12;
}
pub const IMAGE: u32 = u32::from_be_bytes(*b"CRSH");

/// Kinds of a fault.
pub mod fault {
    pub const VALUE: u32 = 1;
    pub const GAP: u32 = 2;
    pub const BACK: u32 = 3;
    pub const BLOCK_VALUE: u32 = 4;
    pub const BLOCK_BACK: u32 = 5;
    pub const LINK: u32 = 6;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Fault {
    pub kind: u32,
    pub expected: u32,
    pub got: u32,
}

/// The stream from the clients. A client counts on by one. A new client may start up to
/// [`BATCH`] messages back, since its predecessor can end between a publication and its record.
#[derive(Default)]
pub struct Stream {
    pub next: u32,
    pub repeats: u32,
    pub max_repeat: u32,
    pub clients: u32,
    client: u32,
    position: u32,
}

impl Stream {
    #[inline(always)]
    pub fn take(&mut self, message: &Numbered) -> Result<(), Fault> {
        let [got, client, _] = *message;
        if !intact(message) {
            return Err(self.fault(fault::VALUE, got));
        }
        if client != self.client {
            self.client = client;
            self.clients += 1;
            let back = self.next.wrapping_sub(got);
            if back <= BATCH as u32 {
                self.position = got;
                self.repeats += back;
                self.max_repeat = self.max_repeat.max(back);
            } else {
                self.position = self.next;
            }
        }
        let result = match got.wrapping_sub(self.position) {
            0 => Ok(()),
            ahead if ahead as i32 > 0 => Err(self.fault(fault::GAP, got)),
            _ => Err(self.fault(fault::BACK, got)),
        };
        // After a fault, follow the stream from where it is.
        self.position = got.wrapping_add(1);
        if self.position.wrapping_sub(self.next) as i32 > 0 {
            self.next = self.position;
        }
        result
    }

    fn fault(&self, kind: u32, got: u32) -> Fault {
        Fault {
            kind,
            expected: self.position,
            got,
        }
    }
}

/// The block as RP1 reads it for a call. The caller wrote number `asked` first, so an older
/// number is a fault, also for a call that its client left behind.
#[derive(Default)]
pub struct Blocks {
    last: u32,
}

impl Blocks {
    #[inline(always)]
    pub fn check(&mut self, asked: u32, seen: &Value) -> Result<u32, Fault> {
        let got = seen[0];
        let expected = asked.max(self.last);
        if *seen != value(got) {
            return Err(Fault {
                kind: fault::BLOCK_VALUE,
                expected,
                got,
            });
        }
        if got < expected {
            return Err(Fault {
                kind: fault::BLOCK_BACK,
                expected,
                got,
            });
        }
        self.last = got;
        Ok(got)
    }
}

/// The replies as the clients see them: their numbers count on by one, except that a client may
/// miss the messages its predecessor released without recording them.
pub fn missed(expected: u32, allowed: u32, got: &Numbered) -> Result<u32, Fault> {
    let fault = |kind| Fault {
        kind,
        expected,
        got: got[0],
    };
    if !intact(got) {
        return Err(fault(fault::VALUE));
    }
    match got[0].wrapping_sub(expected) {
        missed if missed <= allowed => Ok(missed),
        ahead if ahead as i32 > 0 => Err(fault(fault::GAP)),
        _ => Err(fault(fault::BACK)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(stream: &mut Stream, client: u32, numbers: &[u32]) -> [Option<u32>; 8] {
        let mut out = [None; 8];
        for (out, number) in out.iter_mut().zip(numbers) {
            *out = stream
                .take(&numbered(*number, client))
                .err()
                .map(|f| f.kind);
        }
        out
    }

    #[test]
    fn only_a_new_client_may_repeat_and_only_one_batch() {
        let mut stream = Stream::default();
        assert_eq!(feed(&mut stream, 1, &[0, 1, 2, 3, 4, 5]), [None; 8]);
        // The successor repeats a batch, then counts on.
        assert_eq!(feed(&mut stream, 2, &[2, 3, 4, 5, 6]), [None; 8]);
        assert_eq!((stream.next, stream.repeats, stream.clients), (7, 4, 2));
        // The same client may not, and nobody may go further back.
        assert_eq!(feed(&mut stream, 2, &[6])[0], Some(fault::BACK));
        assert_eq!(feed(&mut stream, 3, &[2])[0], Some(fault::BACK));
        assert_eq!(stream.max_repeat, 4);
    }

    #[test]
    fn a_gap_is_a_fault_also_for_a_new_client() {
        for client in [1, 2] {
            let mut stream = Stream::default();
            feed(&mut stream, 1, &[0, 1]);
            let fault = stream.take(&numbered(6, client)).unwrap_err();
            assert_eq!((fault.kind, fault.expected, fault.got), (fault::GAP, 2, 6));
            // The stream is followed from there.
            assert_eq!(feed(&mut stream, client, &[7, 8]), [None; 8]);
        }
    }

    #[test]
    fn a_wrong_word_is_a_fault() {
        for at in 0..3 {
            let mut message = numbered(0, 1);
            message[at] ^= 0x100;
            let fault = Stream::default().take(&message).unwrap_err();
            assert_eq!(fault.kind, fault::VALUE);
            assert_eq!(missed(0, 4, &message).unwrap_err().kind, fault::VALUE);
        }
    }

    #[test]
    fn a_block_is_whole_and_never_older_than_the_call() {
        let mut blocks = Blocks::default();
        assert_eq!(blocks.check(5, &value(5)), Ok(5));
        // A call left by a dead client finds its successor's block.
        assert_eq!(blocks.check(5, &value(7)), Ok(7));
        for (asked, seen) in [(8, 7), (1, 6)] {
            let fault = blocks.check(asked, &value(seen)).unwrap_err();
            assert_eq!(fault.kind, fault::BLOCK_BACK);
        }
        for at in 0..32 {
            let mut torn = value(9);
            torn[at] = value(8)[at];
            assert_eq!(blocks.check(9, &torn).unwrap_err().kind, fault::BLOCK_VALUE);
        }
    }

    #[test]
    fn a_reply_may_be_missed_only_as_far_as_allowed() {
        let reply = |number| numbered(number, 1);
        assert_eq!(missed(10, 0, &reply(10)), Ok(0));
        assert_eq!(missed(10, 4, &reply(14)), Ok(4));
        assert_eq!(missed(10, 0, &reply(11)).unwrap_err().kind, fault::GAP);
        assert_eq!(missed(10, 4, &reply(15)).unwrap_err().kind, fault::GAP);
        assert_eq!(missed(10, 4, &reply(9)).unwrap_err().kind, fault::BACK);
    }
}
