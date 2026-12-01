//! Bytes of a model state: every field in order, integers as LEB128, times as their distance
//! from [`BASE`].
extern crate std;
use super::replay::Replay;
use std::vec::Vec;

/// `now` of the normal form: every stored time is `BASE` minus its age.
pub(crate) const BASE: u64 = 1 << 40;

#[derive(Default)]
pub(crate) struct Pack(pub(crate) Vec<u8>);
impl Pack {
    pub(crate) fn u(&mut self, mut v: u64) -> &mut Self {
        loop {
            let byte = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                self.0.push(byte);
                return self;
            }
            self.0.push(byte | 0x80);
        }
    }
    pub(crate) fn time(&mut self, t: u64) -> &mut Self {
        let d = t.wrapping_sub(BASE) as i64;
        self.u(((d << 1) ^ (d >> 63)) as u64)
    }
    pub(crate) fn replay<K: Copy>(&mut self, r: &Replay<K>, kind: impl Fn(K) -> u64) -> &mut Self {
        self.u(r.done.into()).u(r.nloads.into());
        for i in 0..r.nloads as usize {
            self.u(kind(r.kinds[i])).u(r.loads[i].into());
        }
        r.marks.iter().fold(self, |p, &m| p.u(m.into()))
    }
}

pub(crate) struct Unpack<'a>(pub(crate) &'a [u8]);
impl Unpack<'_> {
    pub(crate) fn u(&mut self) -> u64 {
        let (mut v, mut shift) = (0, 0);
        loop {
            let byte = self.0[0];
            self.0 = &self.0[1..];
            v |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return v;
            }
            shift += 7;
        }
    }
    pub(crate) fn u32(&mut self) -> u32 {
        self.u() as u32
    }
    pub(crate) fn u8(&mut self) -> u8 {
        self.u() as u8
    }
    pub(crate) fn bool(&mut self) -> bool {
        self.u() != 0
    }
    pub(crate) fn time(&mut self) -> u64 {
        let z = self.u();
        let d = (z >> 1) as i64 ^ -((z & 1) as i64);
        BASE.wrapping_add(d as u64)
    }
    pub(crate) fn replay<K: Copy + Default>(&mut self, kind: impl Fn(u64) -> K) -> Replay<K> {
        let mut r = Replay {
            done: self.u8(),
            nloads: self.u8(),
            ..Replay::default()
        };
        for i in 0..r.nloads as usize {
            r.kinds[i] = kind(self.u());
            r.loads[i] = self.u32();
        }
        r.marks = [self.u32(), self.u32(), self.u32()];
        r
    }
}
