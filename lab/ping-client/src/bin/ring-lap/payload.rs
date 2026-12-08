//! The `lap` ring's message, shared by the writer (`lab/ring-lap`) and the reader (`ring-lap`):
//! every word is derived from the writer's sequence number, so a copy that mixes two messages
//! names two sequence numbers.

/// Words per message.
pub const WORDS: usize = 64;
/// One message of the `lap` ring.
pub type Lap = [u32; WORDS];

/// Word `index` of message `seq`. Word 0 is `seq` itself; every other word is `seq` XOR a
/// constant that differs per word, so each word gives back the sequence number it was made from.
#[inline(always)]
pub fn word(seq: u32, index: usize) -> u32 {
    seq ^ (index as u32).wrapping_mul(0x9e37_79b9)
}

/// Message `seq`.
#[inline(always)]
pub fn fill(seq: u32, message: &mut Lap) {
    for (index, w) in message.iter_mut().enumerate() {
        *w = word(seq, index);
    }
}

/// The sequence number every word of `message` names, or the first word that names another
/// one than word 0: `(index, the sequence number that word names)`.
pub fn sequence(message: &Lap) -> Result<u32, (usize, u32)> {
    let seq = message[0];
    match (1..WORDS).find(|&index| message[index] != word(seq, index)) {
        None => Ok(seq),
        Some(index) => Err((index, message[index] ^ word(0, index))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_whole_message_names_its_sequence() {
        let mut message = [0; WORDS];
        for seq in [0, 1, 7, 0x8000_0000, u32::MAX] {
            fill(seq, &mut message);
            assert_eq!(sequence(&message), Ok(seq));
        }
    }

    #[test]
    fn a_mixed_message_names_both_sequences() {
        let (mut old, mut new) = ([0; WORDS], [0; WORDS]);
        fill(10, &mut old);
        fill(12, &mut new);
        // Old head, new tail: the copy a lapping writer can leave.
        let mut mixed = old;
        mixed[40..].copy_from_slice(&new[40..]);
        assert_eq!(sequence(&mixed), Err((40, 12)));
        // A single word from another message is enough.
        let mut one = old;
        one[WORDS - 1] = new[WORDS - 1];
        assert_eq!(sequence(&one), Err((WORDS - 1, 12)));
        // So is word 0: then every other word disagrees with it.
        let mut first = old;
        first[0] = new[0];
        assert_eq!(sequence(&first), Err((1, 10)));
    }
}
