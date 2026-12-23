//! Compile-time descriptions shared by the build script and C header generator.
//! Generator internals (descriptors, layouts, fields and validation) are outside the stability promise.
//! Only explicitly named structs can participate, including inside an array.

use crate::Message;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct Descriptor {
    pub size: usize,
    pub id: u64,
    pub layout: Layout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum Layout {
    Scalar(&'static str),
    Array(&'static Descriptor, usize),
    Struct {
        name: &'static str,
        fields: &'static [Field],
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct Field {
    pub name: &'static str,
    pub offset: usize,
    pub ty: &'static Descriptor,
}

/// Stable, recursively exportable subset of [Message].
pub trait Export: Message {
    #[doc(hidden)]
    const LAYOUT: Layout;
}

impl Descriptor {
    pub const fn of<T: Export>() -> Self {
        Self {
            size: core::mem::size_of::<T>(),
            id: T::TYPE_ID,
            layout: T::LAYOUT,
        }
    }
}

macro_rules! scalars {
    ($($ty:ty),*) => {$(
        impl Export for $ty {
            const LAYOUT: Layout = Layout::Scalar(stringify!($ty));
        }
    )*};
}
scalars!(u8, i8, u16, i16, u32, i32, u64, i64, f32, f64);

impl<T: Export, const N: usize> Export for [T; N] {
    const LAYOUT: Layout = Layout::Array(&Descriptor::of::<T>(), N);
}

pub trait Messages {
    const TYPES: &'static [(&'static str, Descriptor)];
}

/// Check every reachable definition, even those without a declaration key.
/// Aliases may repeat a definition. A second meaning for an ID is ambiguous.
#[doc(hidden)]
pub fn validate(types: &[(&str, Descriptor)]) -> Result<(), &'static str> {
    fn walk(
        d: &Descriptor,
        visit: &mut impl FnMut(&Descriptor) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        visit(d)?;
        match d.layout {
            Layout::Scalar(_) => (),
            Layout::Array(element, _) => walk(element, visit)?,
            Layout::Struct { fields, .. } => {
                for field in fields {
                    walk(field.ty, visit)?;
                }
            }
        }
        Ok(())
    }
    for (i, (key, ty)) in types.iter().enumerate() {
        if types[..i].iter().any(|(other, _)| other == key) {
            return Err("duplicate message key");
        }
        walk(ty, &mut |a| {
            if a.size == 0 {
                return Err("empty message or field");
            }
            for (_, other) in &types[..=i] {
                walk(other, &mut |b| {
                    if a != b {
                        if let (Layout::Struct { name: x, .. }, Layout::Struct { name: y, .. }) =
                            (a.layout, b.layout)
                            && x == y
                        {
                            return Err("conflicting message wire name");
                        }
                        if a.id == b.id {
                            return Err("ambiguous message ID");
                        }
                    }
                    Ok(())
                })?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// Declare the shared list of manifest keys and their Rust types.
///
/// ```
/// type Ping = u32;
/// type Pong = u32;
/// rp1_proto::messages!(pub Types = [Ping, Pong, "msgs::Sample" => [u32; 4]]);
/// ```
///
/// ```compile_fail
/// #[derive(Clone, Copy, rp1_proto::Message)]
/// #[repr(C)]
/// struct Legacy(u32);
/// #[derive(Clone, Copy, rp1_proto::Message)]
/// #[repr(C)]
/// #[message(name = "Outer.v1")]
/// struct Outer([Legacy; 2]);
/// ```
///
/// ```compile_fail
/// #[derive(Clone, Copy, rp1_proto::Message)]
/// #[repr(C)]
/// #[message(name = "")]
/// struct EmptyName(u32);
/// ```
///
/// ```compile_fail
/// #[derive(Clone, Copy, rp1_proto::Message)]
/// #[repr(C)]
/// #[message(name = "X", name = "Y")]
/// struct Duplicate(u32);
/// ```
///
/// ```compile_fail
/// #[derive(Clone, Copy, rp1_proto::Message)]
/// #[repr(C)]
/// struct Padded(u8, u32);
/// ```
///
/// ```compile_fail
/// #[derive(Clone, Copy, rp1_proto::Message)]
/// #[repr(C)]
/// struct Empty {}
/// ```
///
/// ```compile_fail
/// #[derive(Clone, Copy, rp1_proto::Message)]
/// #[repr(C)]
/// #[message(name = "Flag.v1")]
/// struct Flag(bool);
/// ```
#[macro_export]
macro_rules! messages {
    ($vis:vis $list:ident = [$($($key:literal =>)? $ty:ty),* $(,)?]) => {
        $vis struct $list;
        impl $crate::messages::Messages for $list {
            const TYPES: &'static [(&'static str, $crate::messages::Descriptor)] = &[
                $(($crate::messages!(@key $($key =>)? $ty), $crate::messages::Descriptor::of::<$ty>())),*
            ];
        }
    };
    (@key $key:literal => $ty:ty) => { $key };
    (@key $ty:ty) => { stringify!($ty) };
}
