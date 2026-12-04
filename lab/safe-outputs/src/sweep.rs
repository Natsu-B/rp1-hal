//! The trip delays of the collision rows (HW-BOUNDS.md §2.1): `AIMS` calibration trips well
//! after the release place the release's tick against the ask; `SWEPT` trips then cover the stretch
//! from one turn of the owner's capture loop before that tick's entry (a trip comes at the
//! first turn after its delay) to the end of its release window.

/// Calibration trips, 3S after asking: after the release, which comes 2S after the offer.
pub const AIMS: u32 = 5;
pub const AIM_DELAY_US: u32 = 15_000;
/// Enough that the forecast hit rate (HW-BOUNDS.md §2.6) gives about twice the trips the row
/// needs.
pub const SWEPT: u32 = 150;
/// Coprime to `SWEPT`: the order of the sweep visits every point once.
const STRIDE: u32 = 17;
/// Phases within a step; the seed picks one, so boots do not repeat each other's points.
const PHASES: i32 = 16;

/// One calibration trip that saw a release before it (µs): the release tick's entry after the
/// ask, and the window's end after that entry.
#[derive(Clone, Copy)]
pub struct Aim {
    pub entry_after_ask: u32,
    pub reach: u32,
}

/// Trip `aim + offset` µs after asking, `offset` in `lo..hi`, in an order and at a phase the
/// seed picks.
#[derive(Clone, Copy)]
pub struct Sweep {
    pub aim: u32,
    pub lo: i32,
    pub hi: i32,
    pub seed: u32,
}
impl Sweep {
    /// The median entry of at least three calibration trips, from one turn (`turn_us`, the
    /// loop's longest) before it to their longest reach after it; without them, no sweep
    /// (aim 0).
    pub fn plan(aims: &[Option<Aim>], turn_us: u32, seed: u32) -> Self {
        let mut entries = [0; AIMS as usize];
        let (mut n, mut reach) = (0, 0);
        for aim in aims.iter().flatten() {
            entries[n] = aim.entry_after_ask;
            n += 1;
            reach = reach.max(aim.reach);
        }
        if n < 3 {
            return Self {
                aim: 0,
                lo: 0,
                hi: 0,
                seed,
            };
        }
        let entries = &mut entries[..n];
        entries.sort_unstable();
        Self {
            aim: entries[n / 2],
            lo: -(turn_us as i32),
            hi: reach as i32,
            seed,
        }
    }
    /// The offset of swept trip `i` (0..SWEPT), µs from the aim.
    pub fn offset(&self, i: u32) -> i32 {
        let k = (self.seed % SWEPT + STRIDE * i) % SWEPT;
        let phase = (self.seed >> 8) as i32 & (PHASES - 1);
        self.lo + (k as i32 * PHASES + phase) * (self.hi - self.lo) / (SWEPT as i32 * PHASES)
    }
    /// The delay of swept trip `i`, µs after asking.
    pub fn delay(&self, i: u32) -> u32 {
        (self.aim as i32 + self.offset(i)).max(1) as u32
    }
}
