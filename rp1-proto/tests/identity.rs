#![no_std]

use rp1_proto::Message;
#[cfg(test)]
use rp1_proto::{
    messages,
    messages::{Descriptor, Layout, Messages, validate},
};

#[derive(Clone, Copy, Message)]
#[repr(C)]
#[message(name = "acme.Target.v1")]
struct Target {
    position: i32,
    velocity: i32,
}

mod moved {
    #[derive(Clone, Copy, rp1_proto::Message)]
    #[repr(C)]
    #[message(name = "acme.Target.v1")]
    pub struct Command(pub i32, pub i32);
}

#[derive(Clone, Copy, Message)]
#[repr(C)]
#[message(name = "acme.Batch.v1")]
struct Batch {
    targets: [Target; 2],
    matrix: [[u16; 3]; 2],
}

#[derive(Clone, Copy, Message)]
#[repr(C)]
struct Old(u32);

#[derive(Clone, Copy, Message)]
#[repr(C)]
#[message(name = "identity::Old")]
struct Pinned(u32);

#[derive(Clone, Copy, Message)]
#[repr(C)]
#[message(name = "acme.Target.v2")]
struct Revised(i32, i32);

#[derive(Clone, Copy, Message)]
#[repr(C)]
#[message(name = "acme.Target.v1")]
struct Unsigned(u32, i32);

// Independent literal vectors, also compiled for thumbv7m.
const _: () = {
    assert!(u8::TYPE_ID == 0x08c48207b56753d8);
    assert!(i8::TYPE_ID == 0x08b70a07b55bfd94);
    assert!(u16::TYPE_ID == 0x4d24d3193e7ef3bf);
    assert!(i16::TYPE_ID == 0x2aebbf192b3b86fb);
    assert!(u32::TYPE_ID == 0x4d2bdf193e8526d1);
    assert!(i32::TYPE_ID == 0x2af2b3192b419145);
    assert!(u64::TYPE_ID == 0x4d35d3193e8d66f2);
    assert!(i64::TYPE_ID == 0x2ae1af192b331746);
    assert!(f32::TYPE_ID == 0xdd635018ff703544);
    assert!(f64::TYPE_ID == 0xdd744c18ff7ea1ab);
    assert!(Target::TYPE_ID == 0xe2e69b610c850d35);
    assert!(moved::Command::TYPE_ID == Target::TYPE_ID);
    assert!(Revised::TYPE_ID == 0x6c3abad694acbdec);
    assert!(Unsigned::TYPE_ID == 0xdfd1124a2461e369);
    assert!(<[Target; 2]>::TYPE_ID == 0x12e73ae84615710d);
    assert!(<[[u16; 3]; 2]>::TYPE_ID == 0x18a2c9737bf56848);
    assert!(Batch::TYPE_ID == 0xb804b7ab3ada6757);
    assert!(Pinned::TYPE_ID == 0xbe92762b37aa3ccb);
    assert!(Old::TYPE_ID == Pinned::TYPE_ID);
};

#[test]
fn aliases_and_nested_layout() {
    type Ping = u32;
    type Pong = u32;
    messages!(Types = [Ping, Pong, "msgs::Batch" => Batch]);
    validate(Types::TYPES).unwrap();
    assert_eq!(Types::TYPES[0].1, Types::TYPES[1].1);
    let (key, batch) = Types::TYPES[2];
    assert_eq!(key, "msgs::Batch");
    assert_eq!(batch.size, 28);
    let Layout::Struct { name, fields } = batch.layout else {
        panic!()
    };
    assert_eq!(name, "acme.Batch.v1");
    assert_eq!(fields[1].name, "matrix");
    assert_eq!(fields[1].offset, 16);
    assert_eq!(fields[1].ty.id, <[[u16; 3]; 2]>::TYPE_ID);
}

#[test]
fn conflicting_definitions() {
    messages!(Duplicate = [u32, "u32" => u16]);
    assert_eq!(validate(Duplicate::TYPES), Err("duplicate message key"));
    messages!(Conflict = [Batch, Unsigned]);
    assert_eq!(
        validate(Conflict::TYPES),
        Err("conflicting message wire name")
    );
    let a = Descriptor::of::<u32>();
    let b = Descriptor {
        id: a.id,
        ..Descriptor::of::<i32>()
    };
    assert_eq!(validate(&[("a", a), ("b", b)]), Err("ambiguous message ID"));
    messages!(Empty = ["empty" => [u8; 0]]);
    assert!(validate(Empty::TYPES).is_err());
}

#[derive(Clone, Copy, Message)]
#[repr(C)]
#[message(name = "acme.Bytes.v1")]
struct Short([u8; 1], [u8; 3]);

const _: () = assert!(Short::TYPE_ID == 0x4395fc1fb331d196);

#[derive(Clone, Copy, Message)]
#[repr(C)]
#[message(name = "acme.Bytes.v1")]
struct Shifted([u8; 2], [u8; 2]);

const _: () = assert!(Shifted::TYPE_ID == 0x3981701fa8c3fcd7);

#[derive(Clone, Copy, Message)]
#[repr(C)]
#[message(name = "acme.Bytes.v1")]
struct Long([u8; 1], [u8; 4]);

const _: () = assert!(Long::TYPE_ID == 0x1709eede2a389212);
