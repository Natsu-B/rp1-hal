use core::mem::MaybeUninit;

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

fn main() {
    unsafe { (&raw mut STATE).write(MaybeUninit::new(serve(Server.answer()))) };
}
