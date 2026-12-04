// Safe code cannot forge a VectorOwner.
use rp1_link::notify::VectorOwner;
fn forged() -> VectorOwner {
    VectorOwner { terminal_epochs: [0; 2], _local: core::marker::PhantomData }
}
fn main() {}
