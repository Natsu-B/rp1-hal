//! The processes of one trial besides S: O owns the lock and gives it up without a close, M
//! holds it between O and S, and H makes a store that O leaves out.
use crate::nodes::{Nodes, unlock_range};
use crate::plan::*;
use crate::shared::{Saved, Shared};
use crate::system::{self, Release, pin, takeover_cut_pair, takeover_cut_word};
use crate::{Fail, Result, wait};
use rp1_proto::barrier;
use std::sync::atomic::Ordering::{Relaxed, Release as Posted};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    O,
    M,
    H,
}
impl Role {
    pub const ALL: [(Self, &str); 3] = [(Self::O, "o"), (Self::M, "m"), (Self::H, "h")];
    pub fn saved(self, shared: &Shared) -> &Saved {
        match self {
            Self::O => &shared.o,
            Self::M => &shared.m,
            Self::H => &shared.h,
        }
    }
    pub fn name(self) -> &'static str {
        Self::ALL[self as usize].1
    }
}

/// Run one role. The exit status is 0, or the [`Fail`] code that S also finds in `Saved`.
pub fn run(role: Role, shared: &Shared) -> i32 {
    let saved = role.saved(shared);
    let failed = |fail: Fail| {
        saved.failed.store(fail as u32, Posted);
        fail as i32
    };
    let (nodes, plan) = match prepare(role, shared) {
        Ok(ready) => ready,
        Err(error) => {
            eprintln!("takeover-q {}: {error}", role.name());
            return failed(Fail::Setup);
        }
    };
    let result = match role {
        Role::O => owner(shared, &nodes, &plan),
        Role::M => middle(shared, &nodes, &plan),
        Role::H => helper(shared, &nodes, &plan),
    };
    result.map_or_else(failed, |()| 0)
}

fn prepare(role: Role, shared: &Shared) -> std::result::Result<(Nodes, Plan), String> {
    let job = &shared.job;
    let shape = Shape {
        units: job.units.load(Relaxed),
        controls: job.controls.load(Relaxed),
    };
    let plan = Plan::new(
        job.seed.load(Relaxed),
        shape,
        job.slot.load(Relaxed),
        job.trial.load(Relaxed),
    );
    let cpu = match role {
        Role::O => plan.cpu_o,
        Role::M => plan.cpu_m,
        Role::H => plan.cpu_s,
    };
    pin(cpu).map_err(|e| format!("CPU {cpu}: {e}"))?;
    let (saved, at) = (role.saved(shared), system::cpu().into());
    saved.cpu_start.store(at, Relaxed);
    saved.cpu_end.store(at, Relaxed);
    Ok((Nodes::open(shared)?, plan))
}

/// Take the lock under test, whoever has to give it up first.
pub fn lock(nodes: &Nodes, mut beat: impl FnMut()) -> Result<()> {
    let start = system::now_ns();
    while !nodes.try_lock()? {
        beat();
        if system::since_ns(start) > crate::WAIT_NS {
            return Err(Fail::Time);
        }
        std::thread::yield_now();
    }
    Ok(())
}
/// The lock must be held by the process that is about to give it up.
pub fn must_be_held(nodes: &Nodes) -> Result<()> {
    if nodes.try_lock()? {
        return Err(Fail::LockFree);
    }
    Ok(())
}

fn owner(shared: &Shared, nodes: &Nodes, plan: &Plan) -> Result<()> {
    let (flags, trial, saved) = (&shared.flags, plan.trial, &shared.o);
    let range = unlock_range();
    let release = Release::new(plan.row, nodes.lock_fd(), &range);
    flags.o_ready.store(trial, Posted);
    wait(&flags.s_unlocked, trial, || Ok(()))?;
    lock(nodes, || {})?;
    flags.o_locked.store(trial, Posted);
    let contender = match plan.chain {
        Chain::None => &flags.s_contends,
        Chain::A | Chain::B => &flags.m_contends,
    };
    wait(contender, trial, || Ok(()))?;
    let start = system::now_ns();
    while system::since_ns(start) < plan.spin_ns.into() {
        std::hint::spin_loop();
    }

    let last = plan.ops.len() - 1;
    let missing = plan.withheld().is_some_and(|held| held.at == last);
    #[cfg(feature = "fake")]
    let missing = missing || crate::fake::loses_last_store(trial);
    let held = plan.held.map(|held| held.at);
    // The last store and its release belong to the last burst, unless O does not make that store.
    let cuts = !missing && held != Some(last);
    let end = if cuts { last + 1 } else { last };
    let mut at = 0;
    while at < end {
        let burst = plan.ops[at..end]
            .iter()
            .enumerate()
            .take_while(|(i, op)| matches!(op, Op::Store(_) | Op::Barrier) && held != Some(at + i))
            .count();
        if burst > 0 {
            let ops = &plan.ops[at..at + burst];
            at += burst;
            if cuts && at == end {
                let result =
                    unsafe { takeover_burst(nodes, ops, saved.stamp.as_ptr(), Some(&release)) };
                return released(shared, saved, trial, result);
            }
            unsafe { takeover_burst(nodes, ops, std::ptr::null_mut(), None) };
            continue;
        }
        match &plan.ops[at] {
            Op::Confirm(n) => saved.words[usize::from(*n)].store(nodes.owner()?, Relaxed),
            Op::Session => nodes.check_session(shared)?,
            Op::Move => {
                pin(plan.cpu_move.expect("a planned CPU")).map_err(|_| Fail::Setup)?;
                saved.cpu_end.store(system::cpu().into(), Relaxed);
            }
            Op::Store(_) | Op::Barrier => delegate(shared, plan)?,
        }
        at += 1;
    }
    if !missing {
        delegate(shared, plan)?;
    }
    saved.stamp.store(system::ticks(), Relaxed);
    released(shared, saved, trial, system::release(&release))
}

/// K0: H makes the held store while O waits.
fn delegate(shared: &Shared, plan: &Plan) -> Result<()> {
    shared.flags.h_go.store(plan.trial, Posted);
    wait(&shared.flags.h_done, plan.trial, || Ok(()))
}

/// The stores and barriers `ops`, which hold nothing else. With `release` the last one is a store
/// and the release follows it. No system call lies between the stores: `cut_order.py` checks
/// that in the linked program.
///
/// # Safety
/// With `release`, `stamp` is valid.
#[inline(never)]
#[unsafe(no_mangle)]
unsafe fn takeover_burst(
    nodes: &Nodes,
    ops: &[Op],
    stamp: *mut u64,
    release: Option<&Release>,
) -> isize {
    let (ops, last) = match (release, ops) {
        (Some(release), [ops @ .., Op::Store(last)]) => (ops, Some((last, release))),
        _ => (ops, None),
    };
    for op in ops {
        match op {
            Op::Store(store) => nodes.store(store),
            _ => barrier(),
        }
    }
    last.map_or(0, |(store, release)| cut(nodes, store, stamp, release))
}

#[inline(always)]
fn cut(nodes: &Nodes, store: &Store, stamp: *mut u64, release: &Release) -> isize {
    if store.pair {
        let value = u64::from(store.value[0]) | u64::from(store.value[1]) << 32;
        unsafe { takeover_cut_pair(nodes.target(store), value, stamp, release) }
    } else {
        unsafe { takeover_cut_word(nodes.target(store), store.value[0], stamp, release) }
    }
}

/// Still running, so the release was an unlock. No device access until S is done.
fn released(shared: &Shared, saved: &Saved, trial: u32, result: isize) -> Result<()> {
    saved.words[crate::record::RELEASED].store(result as u32, Relaxed);
    wait(&shared.flags.s_done, trial, || Ok(()))
}

fn middle(shared: &Shared, nodes: &Nodes, plan: &Plan) -> Result<()> {
    let (flags, trial, saved) = (&shared.flags, plan.trial, &shared.m);
    let range = unlock_range();
    let release = Release::new(plan.row, nodes.lock_fd(), &range);
    flags.m_ready.store(trial, Posted);
    wait(&flags.o_locked, trial, || Ok(()))?;
    must_be_held(nodes)?;
    flags.m_contends.store(trial, Posted);
    lock(nodes, || {})?;
    saved.stamp.store(system::ticks(), Relaxed);
    flags.m_locked.store(trial, Posted);
    let Some(store) = &plan.middle else {
        return released(shared, saved, trial, system::release(&release));
    };
    saved.words[0].store(open(shared, nodes)?[1], Relaxed);
    saved.words[1].store(nodes.owner()?, Relaxed);
    nodes.store(&Store::word(OWNER, DIRTY));
    barrier();
    saved.words[2].store(nodes.owner()?, Relaxed);
    let mut ignored = 0;
    let result = cut(nodes, store, &mut ignored, &release);
    released(shared, saved, trial, result)
}

/// The open of a successor that takes over: read the owner word and discard it, read it again,
/// check the session.
pub fn open(shared: &Shared, nodes: &Nodes) -> Result<[u32; 2]> {
    let discarded = nodes.owner()?;
    barrier();
    let decides = nodes.owner()?;
    barrier();
    nodes.check_session(shared)?;
    Ok([discarded, decides])
}

fn helper(shared: &Shared, nodes: &Nodes, plan: &Plan) -> Result<()> {
    let (flags, trial, saved) = (&shared.flags, plan.trial, &shared.h);
    let store = plan.held.ok_or(Fail::Setup)?.store;
    flags.h_ready.store(trial, Posted);
    wait(&flags.h_go, trial, || Ok(()))?;
    nodes.store(&store);
    barrier();
    let read = if store.place == OWNER {
        [nodes.owner()?, 0]
    } else {
        let halves = nodes.lane((store.place - 1) / 2)?;
        match (store.pair, (store.place - 1) % 2) {
            (true, _) => halves,
            (false, half) => [halves[half], 0],
        }
    };
    for (word, value) in saved.words.iter().zip(read) {
        word.store(value, Relaxed);
    }
    flags.h_done.store(trial, Posted);
    Ok(())
}
