//! S: it holds the lock between trials, sets the baseline, takes the lock over from O (or M)
//! and compares what it reads with the plan. Single-threaded, one process for the whole boot.
use crate::nodes::Nodes;
use crate::observer::{fence, op, word};
use crate::plan::*;
use crate::record::*;
use crate::report::{Report, Why};
use crate::shared::Shared;
use crate::system::{self, now_ns, pin, since_ns};
use crate::worker::{self, Role};
use crate::{Fail, Result, wait};
use rp1_proto::{barrier, lab};
use std::{
    os::unix::process::ExitStatusExt,
    process::{Child, Command},
    sync::atomic::Ordering::{Acquire, Relaxed, Release},
};

/// How long RP1 may take for an answer.
const ANSWER_NS: u64 = 100_000_000;
const LATE_NS: u64 = 1_000_000;
const LATE20_NS: u64 = 20_000_000;

pub struct Successor<'a> {
    shared: &'a Shared,
    /// Of the shared memory, which the workers inherit.
    fd: i32,
    nodes: Nodes,
    seed: u64,
    shape: Shape,
    command: u32,
    report: Report,
}

/// The workers of one trial. Dropping them kills those still alive.
#[derive(Default)]
struct Workers([Option<Child>; 3]);
impl Workers {
    fn start(&mut self, role: Role, fd: i32) -> std::io::Result<()> {
        let child = Command::new("/proc/self/exe")
            .args(["worker", role.name(), &fd.to_string()])
            .spawn()?;
        self.0[role as usize] = Some(child);
        Ok(())
    }
    /// The `waitpid` status of each worker; all ones for one that was not started.
    fn reap(&mut self, beat: impl Fn(), kill: bool) -> Result<[u32; 3]> {
        let start = now_ns();
        let mut ended = [u32::MAX; 3];
        for (child, ended) in self.0.iter_mut().zip(&mut ended) {
            let Some(child) = child else { continue };
            if kill {
                let _ = child.kill();
            }
            *ended = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break status.into_raw() as u32,
                    Ok(None) if since_ns(start) < crate::WAIT_NS => {
                        beat();
                        std::thread::yield_now();
                    }
                    _ => return Err(Fail::Child),
                }
            };
        }
        self.0 = Default::default();
        Ok(ended)
    }
}
impl Drop for Workers {
    fn drop(&mut self) {
        for child in self.0.iter_mut().flatten() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl<'a> Successor<'a> {
    /// The link must be Ready, and every word of the lab must still be 0.
    pub fn new(shared: &'a Shared, fd: i32) -> std::result::Result<Self, String> {
        let nodes = Nodes::open(shared)?;
        let dead = |fail: Fail| format!("link: {fail:?}");
        let session = nodes.session().map_err(dead)?;
        let [boot_epoch, abi, epoch, status, _, header_epoch, _] = session;
        let first = rp1_proto::status::FIRST_EPOCH;
        if [boot_epoch, epoch, header_epoch] != [first; 3]
            || abi != rp1_proto::status::ABI_VALUE
            || status != rp1_proto::link::SHM_READY
        {
            return Err(format!("not the first start of this layout: {session:x?}"));
        }
        for (word, value) in shared.job.session.iter().zip(session) {
            word.store(value, Relaxed);
        }
        for i in 0..lab::LEN / 4 {
            let value = nodes.lab(i).map_err(dead)?;
            if value != 0 {
                return Err(format!("LAB word {i} is {value:#x}: cold boot first"));
            }
        }
        for i in 0..LANES {
            if nodes.lane(i).map_err(dead)? != [0; 2] {
                return Err(format!("lane {i} is not 0: cold boot first"));
            }
        }
        if nodes.block() != [0; 9] || nodes.block_flags() != 0 {
            return Err("block q is not 0: cold boot first".into());
        }
        if !nodes.try_lock().map_err(dead)? {
            return Err("byte 15 is held: another run is active".into());
        }
        let job = &shared.job;
        let shape = Shape {
            units: job.units.load(Relaxed),
            controls: job.controls.load(Relaxed),
        };
        Ok(Self {
            shared,
            fd,
            nodes,
            seed: job.seed.load(Relaxed),
            shape,
            command: 0,
            report: Report::new(1, shape),
        })
    }

    fn beat(&self) {
        self.shared.heartbeat.fetch_add(1, Relaxed);
    }
    fn send(&mut self) {
        for line in std::mem::take(&mut self.report.lines) {
            self.queue(|| self.shared.lines.push(line.as_bytes()));
        }
    }
    /// The supervisor empties the queues. If it does not, it also sees no heartbeat.
    fn queue(&self, push: impl Fn() -> bool) {
        while !push() {
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
    }

    /// All trials of the boot. True if it is complete and every check was right.
    pub fn run(mut self) -> bool {
        self.shared.running.store(1, Release);
        let (slots, pass) = (self.shape.slots(), self.shape.pass());
        let measured = slots - pass;
        let (mut slot, mut trial, mut counted) = (0, 1, false);
        while slot < slots {
            if slot == measured && !counted {
                self.report.cells();
                counted = true;
            }
            self.beat();
            let plan = Plan::new(self.seed, self.shape, slot, trial);
            let (record, fail) = self.trial(&plan, slot);
            let before = self.report.prior.end;
            let mut expected = if record.kind == Kind::Invalid {
                Expected::invalid(&before, trial)
            } else {
                Expected::trial(&before, &plan)
            };
            expected.settle(&record);
            let bytes = record.encode(&expected.values);
            self.queue(|| self.shared.records.push(&bytes));
            let why = self.report.trial(&record, expected, plan);
            if let Some(why) = why {
                let text = match why {
                    Why::Violation => "wrong_value".into(),
                    Why::Unexplained => fail.map_or("".into(), |fail| format!("{fail:?}")),
                    Why::Control => "not_witnessed".into(),
                    Why::Supervisor => "invalid_limit".into(),
                };
                self.report.stop(trial, why, &text);
                if slot >= pass && slot < measured {
                    self.report.cells();
                }
                self.report.boot(false);
                self.send();
                return false;
            }
            self.send();
            slot += u32::from(record.kind != Kind::Invalid);
            trial += 1;
        }
        let ended = self.end(slot, trial);
        let good = ended.is_ok_and(|good| good);
        if let Err(fail) = ended {
            self.report
                .stop(trial, Why::Unexplained, &format!("{fail:?}"));
        }
        self.report.boot(good);
        self.send();
        good
    }

    fn read_all(&self) -> Result<Memory> {
        let mut memory = [0; PLACES];
        memory[OWNER] = self.nodes.owner()?;
        for i in 0..LANES {
            memory[lane(i, 0)..][..2].copy_from_slice(&self.nodes.lane(i)?);
        }
        barrier();
        memory[SEQ..].copy_from_slice(&self.nodes.block());
        Ok(memory)
    }

    /// One numbered command to RP1: its two counters and nine words of answer.
    fn rp1(&mut self, op: u32) -> Result<([u32; 2], [u32; 9])> {
        let old = self.command;
        self.command = ((old >> 3) + 1) << 3 | op;
        self.nodes.set_command(self.command);
        barrier();
        let start = now_ns();
        loop {
            match self.nodes.lab(word::DONE)? {
                done if done == self.command => break,
                done if done != old => return Err(Fail::Answer),
                _ if since_ns(start) > ANSWER_NS => return Err(Fail::Answer),
                _ => {}
            }
        }
        barrier();
        let counters = [self.nodes.lab(word::ACCEPTED)?, self.nodes.lab(word::BAD)?];
        let mut answer = [0; 9];
        for (i, value) in answer.iter_mut().enumerate() {
            *value = self.nodes.lab(word::ANSWER + i)?;
        }
        Ok((counters, answer))
    }

    fn baseline(&mut self, plan: &Plan, record: &mut Record) -> Result<()> {
        record.save(Part::Boundary, &self.read_all()?);
        self.nodes.store(&Store::word(OWNER, 0));
        for i in 0..LANES {
            let at = lane(i, 0);
            self.nodes.store(&Store {
                place: at,
                pair: true,
                value: [plan.baseline[at], plan.baseline[at + 1]],
            });
        }
        self.nodes.publish(&plan.baseline[SEQ..]);
        let mut read = self.read_all()?.to_vec();
        barrier();
        read.push(self.nodes.lab(word::UNUSED)?);
        record.save(Part::Baseline, &read);
        let (counters, answer) = self.rp1(op::ARM)?;
        record.save(Part::Arm, &[&answer[..], &counters].concat());
        Ok(())
    }

    /// RP1's last normal read of the block, its counters, and what it first saw wrong.
    fn finish(&mut self, record: &mut Record) -> Result<()> {
        let (counters, answer) = self.rp1(op::FENCE)?;
        record.save(Part::Fence, &[&answer[..2], &counters].concat());
        if answer[1] == fence::UNSTABLE {
            return Err(Fail::Unstable);
        }
        let (counters, _) = self.rp1(op::FREEZE)?;
        record.save(Part::Freeze, &counters);
        if counters[1] != 0 {
            let (_, answer) = self.rp1(op::EVID)?;
            record.save(Part::Evidence, &answer);
        }
        Ok(())
    }

    fn trial(&mut self, plan: &Plan, slot: u32) -> (Record, Option<Fail>) {
        let start = now_ns();
        let mut record = Record::new(plan.trial, slot);
        record.meta.cpus[0] = plan.cpu_o;
        record.meta.cpus[3] = plan.cpu_s;
        record.meta.cpus[6] = plan.cpu_m;
        for (role, _) in Role::ALL {
            role.saved(self.shared).clear();
        }
        self.shared.job.slot.store(slot, Relaxed);
        self.shared.job.trial.store(plan.trial, Relaxed);
        let mut workers = Workers::default();
        let result = self.steps(plan, &mut record, &mut workers);
        // Each worker has ended or is killed here, before anything of it is read.
        match workers.reap(|| self.beat(), result.is_err()) {
            Ok(ended) if result.is_ok() => record.meta.ended = ended,
            Ok(ended) => {
                record.meta.ended = std::array::from_fn(|i| record.meta.ended[i].min(ended[i]));
            }
            Err(_) => {}
        }
        let mut fail = result.err();
        self.collect(plan, &mut record);
        if fail.is_none() && !Self::ended_as_planned(plan, &record) {
            fail = Some(Fail::Child);
        }
        record.kind = match fail {
            None => Kind::Valid,
            Some(Fail::Invalid) => Kind::Invalid,
            Some(Fail::LockFree) => Kind::Lock,
            Some(_) => Kind::Unexplained,
        };
        record.meta.cpus[5] = system::cpu();
        record.meta.trial_us = (since_ns(start) / 1000) as u32;
        (record, fail)
    }

    fn steps(&mut self, plan: &Plan, record: &mut Record, workers: &mut Workers) -> Result<()> {
        plan.check().map_err(|_| Fail::Plan)?;
        self.set_load(plan.load)?;
        pin(plan.cpu_s).map_err(|_| Fail::Setup)?;
        record.meta.cpus[4] = system::cpu();
        let mut roles = vec![(Role::O, &self.shared.flags.o_ready)];
        if plan.chain != Chain::None {
            roles.push((Role::M, &self.shared.flags.m_ready));
        }
        if plan.held.is_some() {
            roles.push((Role::H, &self.shared.flags.h_ready));
        }
        // The workers start up while S sets the baseline; they only read until READY.
        let mut up = true;
        for (role, _) in &roles {
            up &= workers.start(*role, self.fd).is_ok();
        }
        self.baseline(plan, record)?;
        let shared = self.shared;
        for (role, ready) in roles {
            up = up && wait(ready, plan.trial, || self.alive(role)).is_ok();
        }
        if !up {
            workers.reap(|| self.beat(), true)?;
            self.finish(record)?;
            return Err(Fail::Invalid);
        }
        // Nothing but the handover and the open lies between the lock and the first pass.
        let mut order = plan.order.clone();
        let mut lanes = order.shuffled(LANES);
        if let Some(first) = plan.first_lane {
            lanes.sort_by_key(|&at| usize::from(at) != first);
        }
        self.take_over(plan, record)?;

        let seen = worker::open(shared, &self.nodes)?;
        record.save(Part::S, &seen);
        self.help(plan, Control::K1a)?;
        let pass = self.pass(&lanes)?;
        let mut before = now_ns();
        record.save(Part::Pass1, &pass);
        self.help(plan, Control::K1b)?;
        for (part, after, planned) in [
            (Part::Late, LATE_NS, true),
            (Part::Late20, LATE20_NS, plan.late20),
        ] {
            if !planned {
                continue;
            }
            let waited = loop {
                let waited = since_ns(before);
                if waited >= after {
                    break waited as u32;
                }
                self.beat();
                std::hint::spin_loop();
            };
            let mut read = vec![self.nodes.owner()?];
            read.extend(self.pass(&order.shuffled(LANES))?);
            before = now_ns();
            record.save(part, &read);
            if part == Part::Late {
                record.meta.late_ns = waited;
            } else {
                record.meta.late20_ns = waited;
            }
        }
        self.finish(record)?;
        shared.flags.s_done.store(plan.trial, Release);
        Ok(())
    }

    fn take_over(&self, plan: &Plan, record: &mut Record) -> Result<()> {
        let (flags, trial) = (&self.shared.flags, plan.trial);
        let alive = |role| move || self.alive(role);
        self.nodes.unlock()?;
        flags.s_unlocked.store(trial, Release);
        if plan.chain == Chain::None {
            wait(&flags.o_locked, trial, alive(Role::O))?;
            worker::must_be_held(&self.nodes)?;
            flags.s_contends.store(trial, Release);
            record.meta.contended = true;
        } else {
            wait(&flags.m_locked, trial, || {
                self.alive(Role::O)?;
                self.alive(Role::M)
            })?;
        }
        let locked = plan.chain != Chain::None && self.nodes.try_lock()?;
        if !locked {
            record.meta.contended = true;
            worker::lock(&self.nodes, || self.beat())?;
        }
        record.meta.locked_ns = now_ns();
        // A worker that gave up has also released the lock.
        self.alive(Role::O)?;
        self.alive(Role::M)?;
        if self.shared.o.stamp.load(Relaxed) == 0 {
            return Err(Fail::Child);
        }
        Ok(())
    }

    /// Fail if a worker has given up.
    fn alive(&self, role: Role) -> Result<()> {
        self.beat();
        match role.saved(self.shared).failed.load(Acquire) {
            0 => Ok(()),
            code if code == Fail::LockFree as u32 => Err(Fail::LockFree),
            _ => Err(Fail::Worker),
        }
    }

    /// The moment at which H makes the missing store of `control`. Every other trial passes the
    /// same two flags.
    fn help(&self, plan: &Plan, control: Control) -> Result<()> {
        if plan.control.is_some_and(|own| own != control) {
            return Ok(());
        }
        let flags = &self.shared.flags;
        flags.h_go.store(plan.trial, Release);
        if plan.control.is_none() {
            flags.h_done.store(plan.trial, Release);
        }
        wait(&flags.h_done, plan.trial, || self.alive(Role::H))
    }

    fn pass(&self, lanes: &[u16]) -> Result<[u32; 2 * LANES]> {
        let mut read = [0; 2 * LANES];
        for &at in lanes {
            let at = usize::from(at);
            read[2 * at..][..2].copy_from_slice(&self.nodes.lane(at)?);
        }
        barrier();
        Ok(read)
    }

    fn collect(&self, plan: &Plan, record: &mut Record) {
        let words = |role: Role| {
            role.saved(self.shared)
                .words
                .each_ref()
                .map(|w| w.load(Relaxed))
        };
        let (o, m) = (&self.shared.o, &self.shared.m);
        if self.shared.flags.o_locked.load(Relaxed) == plan.trial {
            record.save(Part::O, &words(Role::O));
        }
        if self.shared.flags.m_locked.load(Relaxed) == plan.trial {
            record.save(Part::M, &words(Role::M));
        }
        if plan.held.is_some() && self.shared.flags.h_done.load(Relaxed) == plan.trial {
            record.save(Part::Held, &words(Role::H)[..2]);
        }
        record.meta.cpus[1] = o.cpu_start.load(Relaxed) as u8;
        record.meta.cpus[2] = o.cpu_end.load(Relaxed) as u8;
        record.meta.cpus[7] = m.cpu_end.load(Relaxed) as u8;
        record.meta.last_store_ns = system::ns(o.stamp.load(Relaxed));
        record.meta.middle_locked_ns = system::ns(m.stamp.load(Relaxed));
    }

    fn ended_as_planned(plan: &Plan, record: &Record) -> bool {
        let released = match plan.row {
            Row::Exit => libc::SIGKILL as u32,
            Row::Unlock => 0,
        };
        record.meta.ended
            == [
                released,
                if plan.chain == Chain::None {
                    u32::MAX
                } else {
                    released
                },
                if plan.held.is_none() { u32::MAX } else { 0 },
            ]
    }

    fn set_load(&self, on: bool) -> Result<()> {
        let want = u32::from(on);
        if self.shared.load.swap(want, Release) == want {
            return Ok(());
        }
        let start = now_ns();
        while self
            .shared
            .load_seen
            .iter()
            .any(|seen| seen.load(Acquire) != want)
        {
            self.beat();
            if since_ns(start) > 5 * crate::WAIT_NS {
                return Err(Fail::Load);
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        Ok(())
    }

    /// One more boundary, then a whole section and a CLEAN owner word.
    fn end(&mut self, slot: u32, trial: u32) -> Result<bool> {
        let mut record = Record::new(trial, slot);
        record.kind = Kind::End;
        let before = self.report.prior.end;
        let expected = Expected::end(&before, trial);
        record.save(Part::Boundary, &self.read_all()?);
        self.nodes.publish(&expected.end[SEQ..]);
        self.nodes.store(&Store::word(OWNER, CLEAN));
        barrier();
        let mut read = self.read_all()?.to_vec();
        read.push(self.nodes.lab(word::UNUSED)?);
        record.save(Part::Baseline, &read);
        self.nodes.unlock()?;
        let bytes = record.encode(&expected.values);
        self.queue(|| self.shared.records.push(&bytes));
        Ok(self.report.end(&record, &expected))
    }
}
