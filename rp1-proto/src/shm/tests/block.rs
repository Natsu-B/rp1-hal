//! SeqLock blocks.
use super::mem;
use crate::shm::Error;
use crate::shm::access::ld;
use crate::shm::*;

#[test]
fn read_and_write_block() {
    let mut b = mem::<{ 8 + 24 }>();
    let bp = b.0.as_mut_ptr();
    let mut w = unsafe { Block::<[u32; 5]>::attach(bp, 32) }.unwrap();
    let r = unsafe { Block::<[u32; 5]>::attach(bp, 32) }.unwrap();
    unsafe { w.write(&[1, 2, 3, 4, 5]) };
    assert_eq!(r.read(), Ok([1, 2, 3, 4, 5]));
    {
        let mut s = unsafe { w.begin_write() };
        s.fill(0, 5, |i| i as u32 * 10).unwrap();
        assert_eq!(s.write_words(4, &[1, 2]), Err(Error::OutOfBounds));
        assert_eq!(s.fill(4, 2, |_| 0), Err(Error::OutOfBounds));
        assert_eq!(r.read(), Err(Error::Retry));
    }
    let mut out = [0; 3];
    r.read_with(|x| x.read_words(2, &mut out)).unwrap().unwrap();
    assert_eq!(out, [20, 30, 40]);
    r.read_with(|x| x.read_words(1, &mut out)).unwrap().unwrap();
    assert_eq!(out, [10, 20, 30]);
    assert_eq!(
        r.read_with(|x| x.read_words(3, &mut out)),
        Ok(Err(Error::OutOfBounds))
    );
    assert_eq!(unsafe { ld(bp, 0) }, 4);
    let seen = r.sequence();
    assert_eq!(seen & 1, 0);
    let mut other = unsafe { Block::<[u32; 5]>::attach(bp, 32) }.unwrap();
    unsafe {
        other.write(&[5; 5]);
        w.write(&[6; 5]);
    }
    assert_eq!(unsafe { ld(bp, 0) }, 8);
    assert_ne!(r.sequence(), seen);
}
