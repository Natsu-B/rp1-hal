// Safe code cannot make a second VectorOwner (one owner of the RP1 -> Linux vector).
use rp1_link::notify::VectorOwner;
fn second() -> VectorOwner {
    VectorOwner::__new()
}
fn main() {}
