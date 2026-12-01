//! Running real code one shared access per step, for the models.
//!
//! A step re-runs a call (a tick, a Linux call) from its start: the loads of earlier steps are
//! answered from the record, the next visible access is done for real, and the rest of the
//! call is not run for real (it reads 0 and its stores are dropped). The call is complete when
//! a run ends without a visible access left. Accesses no other actor sees join the next
//! visible one. The code must be deterministic in its loads and its arguments.

/// The most loads one call makes.
pub(crate) const LOADS: usize = 24;

/// A call in progress: how many visible accesses it did and what its loads returned. `K`
/// says what a loaded value is, for the model's normal form.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Replay<K> {
    pub(crate) done: u8,
    pub(crate) nloads: u8,
    pub(crate) loads: [u32; LOADS],
    pub(crate) kinds: [K; LOADS],
    /// What the model observed during the call (its own meaning per model).
    pub(crate) marks: [u32; 3],
}

/// One run of a call.
pub(crate) struct Cursor {
    pub(crate) visible: u8,
    load: u8,
    /// The visible access of this step is done; the rest of the call is not run for real.
    pub(crate) stopped: bool,
    /// The visible access of this step, for the trace.
    pub(crate) access: (&'static str, u32),
}
impl Default for Cursor {
    fn default() -> Self {
        Self {
            visible: 0,
            load: 0,
            stopped: false,
            access: ("end", 0),
        }
    }
}
impl Cursor {
    /// One access: a load of kind `load`, or a store if `None`. `apply` does it on the shared
    /// state and returns the value loaded (or stored, for the trace).
    pub(crate) fn access<K: Copy, S>(
        &mut self,
        replay: &mut Replay<K>,
        shared: &mut S,
        name: &'static str,
        visible: bool,
        load: Option<K>,
        apply: impl FnOnce(&mut S, &mut Replay<K>) -> u32,
    ) -> u32 {
        if self.stopped {
            return 0;
        }
        if self.visible < replay.done {
            // Done in an earlier step.
            self.visible += u8::from(visible);
            if load.is_none() {
                return 0;
            }
            self.load += 1;
            return replay.loads[self.load as usize - 1];
        }
        let value = apply(shared, replay);
        if let Some(kind) = load {
            let at = self.load as usize;
            replay.loads[at] = value;
            replay.kinds[at] = kind;
            self.load += 1;
            replay.nloads = self.load;
        }
        if visible {
            self.visible += 1;
            self.stopped = true;
            self.access = (name, value);
        }
        value
    }
}
