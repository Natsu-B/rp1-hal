use core::{mem::MaybeUninit, sync::atomic::AtomicU32};

#[rp1_rt::resident]
static mut STATE: MaybeUninit<u32> = MaybeUninit::uninit();

struct Server;
impl Server {
    #[rp1_rt::resident]
    fn answer(&mut self) -> u32 {
        1
    }
}

#[rp1_rt::resident]
fn serve<T: Copy>(value: T) -> T {
    value
}

#[rp1_rt::resident(isram)]
unsafe extern "C" fn relay() {}

struct Word(AtomicU32);
// Loads and stores only.
unsafe impl rp1_rt::SharedSafe for Word {}

#[rp1_rt::resident(shared)]
static WORD: Word = Word(AtomicU32::new(7));

fn main() {
    unsafe { relay() };
    let _ = &WORD;
    unsafe { (&raw mut STATE).write(MaybeUninit::new(serve(Server.answer()))) };
}
