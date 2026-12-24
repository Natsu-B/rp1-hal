//! Uncached UIO mappings. Only aligned volatile words ever touch Device memory.
use rp1_proto::{
    self as proto, Message, barrier,
    note::{LINK, LinkV2, Note, SHM_REGION, ShmArea, ShmKind, ShmRegion, Writer},
    shm, uio,
};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    fs::{self, File, OpenOptions},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    ptr::NonNull,
    rc::Rc,
    time::{Duration, Instant},
};
mod credit;
mod error;
/// Link words, a core's doorbell force and the `rp1:irq` count for lab fixtures.
#[cfg(any(test, feature = "test-hooks"))]
pub mod fixture;
mod link_wake;
mod live;
mod named;
mod notify;
mod status;
mod wait_set;
pub use error::{Error, PairFault, PeerDown, Protocol, Result};
pub use named::{Channel, Client};
use notify::Doorbell;
pub use status::{CoreState, CoreStatus, Health, Monitor, PcieState, ScmiState, ShmState, Status};
pub use wait_set::{WaitSet, WaitState};

/// The firmware's note as the loader put it in the boot DT.
const NOTE: &str = "/sys/firmware/devicetree/base/rp1-firmware/rp1,note";

struct Mapping {
    base: NonNull<u8>,
    len: usize,
    /// The mapped node. For a part of another mapping, the open file that holds the part's lock.
    _file: File,
    /// The mapping this is a part of; it owns the pages.
    whole: Option<Rc<Mapping>>,
}
/// How a UIO node is opened.
#[derive(Clone, Copy)]
enum Access {
    /// Read-write. On `rp1:link`, hold byte 0 shared.
    Shared,
    /// Read-only. On `rp1:link`, hold byte 0 shared. The kernel then refuses a writable mapping, also later.
    ReadOnly,
}
/// The generated udev rules make `rp1:header` 0440: a client that asks for write access cannot
/// open it (root can).
const HEADER_ACCESS: Access = Access::ReadOnly;
#[cfg(test)]
thread_local! { static TEST_HEADER: std::cell::RefCell<Option<Rc<Mapping>>> = const { std::cell::RefCell::new(None) }; }
// Stands in for the next mapping of `rp1:shm`.
#[cfg(test)]
thread_local! { static TEST_SHM: RefCell<Option<Rc<Mapping>>> = const { RefCell::new(None) }; }
// Runs when the next open of an endpoint has taken its lock.
#[cfg(test)]
thread_local! { static TEST_LOCKED: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) }; }
impl Mapping {
    /// Map the UIO node `name` after checking its address and size.
    fn open(name: &str, phys: u64, len: usize, access: Access) -> Result<Rc<Self>> {
        #[cfg(test)]
        if name == format!("rp1:{}", uio::HEADER)
            && let Some(header) = TEST_HEADER.take()
        {
            return Ok(header);
        }
        #[cfg(test)]
        if name == format!("rp1:{}", uio::SHM)
            && let Some(shm) = TEST_SHM.take()
        {
            return Ok(shm);
        }
        Self::map(&dev_path(&find_mapping(name, phys, len)?)?, len, access)
    }
    fn map(dev: &Path, len: usize, access: Access) -> Result<Rc<Self>> {
        let (file, prot) = match access {
            Access::Shared => (open_read_write(dev)?, libc::PROT_READ | libc::PROT_WRITE),
            Access::ReadOnly => (File::open(dev)?, libc::PROT_READ),
        };
        let pointer = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                prot,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if pointer == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Rc::new(Self {
            base: NonNull::new(pointer.cast()).ok_or_else(|| Error::setup("mmap returned null"))?,
            len,
            _file: file,
            whole: None,
        }))
    }
    /// The `len` bytes at `offset` of `whole`, with the lock that `lock` holds. No access through
    /// the part reaches outside it.
    fn part(whole: &Rc<Self>, offset: usize, len: usize, lock: File) -> Result<Rc<Self>> {
        if offset.checked_add(len).is_none_or(|end| end > whole.len) {
            return Err(Error::setup("region outside the shared-memory mapping"));
        }
        Ok(Rc::new(Self {
            base: unsafe { whole.base.add(offset) },
            len,
            _file: lock,
            whole: Some(whole.clone()),
        }))
    }
    /// `rp1:link`, the link page.
    fn link(access: Access) -> Result<Rc<Self>> {
        let link = Self::open(
            &format!("rp1:{}", uio::LINK),
            proto::LINK_PHYS,
            LINK_PAGE,
            access,
        )?;
        link_wake::owner::lock(&link._file, 0)?;
        Ok(link)
    }
    fn ptr(&self) -> *mut u8 {
        self.base.as_ptr()
    }
    fn read(&self, offset: usize) -> u32 {
        assert!(word_fits(offset, self.len));
        let word = unsafe { self.ptr().add(offset).cast::<u32>().read_volatile() };
        #[cfg(test)]
        tests::trace::access(self, tests::trace::Op::Read, offset);
        word
    }
    fn write(&self, offset: usize, value: u32) {
        assert!(word_fits(offset, self.len));
        unsafe { self.ptr().add(offset).cast::<u32>().write_volatile(value) };
        barrier();
        #[cfg(test)]
        tests::trace::access(self, tests::trace::Op::Write, offset);
    }
}
/// An aligned 32-bit word at `offset` lies inside `len` bytes. No overflow for any offset.
pub(crate) const fn word_fits(offset: usize, len: usize) -> bool {
    offset.is_multiple_of(4) && len >= 4 && offset <= len - 4
}
/// Bytes of the `rp1:link` mapping.
const LINK_PAGE: usize = 0x4000;
/// The `/sys/class/uio` entry with this name; exactly one must exist.
fn find_uio(name: &str) -> Result<PathBuf> {
    let mut matches = Vec::new();
    for entry in fs::read_dir("/sys/class/uio")? {
        let path = entry?.path();
        if fs::read_to_string(path.join("name"))?.trim() == name {
            matches.push(path);
        }
    }
    if matches.len() != 1 {
        return Err(Error::setup(format!(
            "expected one UIO named {name}, found {}",
            matches.len()
        )));
    }
    Ok(matches.remove(0))
}
/// The UIO named `name`, checked against the note's / board table's address and size.
fn find_mapping(name: &str, phys: u64, len: usize) -> Result<PathBuf> {
    let path = find_uio(name)?;
    check_mapping(&path, name, phys, len)?;
    Ok(path)
}
/// `rp1:shm` may be longer than the `len` bytes this client uses. Every other node has exactly
/// `len`.
fn check_mapping(path: &Path, name: &str, phys: u64, len: usize) -> Result<()> {
    let hex = |field: &str| -> Result<u64> {
        let text = fs::read_to_string(path.join("maps/map0").join(field))?;
        u64::from_str_radix(text.trim().trim_start_matches("0x"), 16)
            .map_err(|_| Error::setup(format!("UIO {name} {field} is not hex: {text:?}")))
    };
    let (size, len) = (hex("size")?, len as u64);
    let fits = size == len || (size > len && name.strip_prefix("rp1:") == Some(uio::SHM));
    if hex("addr")? != phys || !fits || hex("offset")? != 0 {
        return Err(Error::setup(format!(
            "UIO {name} mapping differs from note/board table"
        )));
    }
    Ok(())
}
/// `/dev/uioN` for a `/sys/class/uio/uioN` entry.
fn dev_path(sys: &Path) -> Result<PathBuf> {
    let name = sys
        .file_name()
        .ok_or_else(|| Error::setup("invalid UIO path"))?;
    Ok(Path::new("/dev").join(name))
}
fn open_read_write(dev: &Path) -> Result<File> {
    Ok(OpenOptions::new().read(true).write(true).open(dev)?)
}
/// An exclusive non-blocking `flock`. `Err(Busy)` while another open file holds it, also one of
/// this process.
fn lock_exclusive(file: &File) -> Result<()> {
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let e = std::io::Error::last_os_error();
        return Err(if e.kind() == std::io::ErrorKind::WouldBlock {
            Error::Busy
        } else {
            e.into()
        });
    }
    Ok(())
}
impl Drop for Mapping {
    fn drop(&mut self) {
        if self.whole.is_none() {
            unsafe { libc::munmap(self.ptr().cast(), self.len) };
        }
    }
}

/// One enabled shared memory: its header, checked against the note.
struct Session {
    header: shm::Header,
    wake: link_wake::WakeSession,
    _map: Rc<Mapping>,
    /// `rp1:shm`, the DDR parts of all regions. `None` for a note without regions.
    shm: Option<Rc<Mapping>>,
    link: Rc<Mapping>,
}
impl Session {
    /// Map `rp1:header` and `rp1:shm` and check the header against the note and the link page.
    fn open(
        note: &[u8],
        index: &NoteIndex,
        area: &ShmArea,
        link: &Rc<Mapping>,
        scope: proto::wake::Session,
        caps: u32,
        listener: Option<Rc<notify::listener::Listener>>,
    ) -> Result<Self> {
        let map = Mapping::open(
            &format!("rp1:{}", uio::HEADER),
            area.phys,
            shm::HEADER_REGION_SIZE,
            HEADER_ACCESS,
        )?;
        let digest: [u8; 32] = Sha256::digest(note).into();
        let header = unsafe { shm::Header::open(map.ptr(), &digest, scope, caps) }?;
        let wake = link_wake::WakeSession::new(listener, link, scope, caps)?;
        if scope.generation() != live::read(link, proto::link::SHM_GENERATION)? {
            return Err(Error::PeerDown(PeerDown::Restarted));
        }
        let listed = header.regions();
        let regions = index.region_count();
        if listed != regions {
            return Err(Error::RegionCount {
                header: listed,
                note: regions,
            });
        }
        let shm = index
            .shm
            .map(|(phys, len)| {
                let name = format!("rp1:{}", uio::SHM);
                Mapping::open(&name, phys, len as usize, Access::Shared)
            })
            .transpose()?;
        Ok(Self {
            header,
            wake,
            _map: map,
            shm,
            link: link.clone(),
        })
    }
    /// The shared memory is still the one this session opened.
    fn check(&self) -> Result<()> {
        self.wake.check_link(&self.link)?;
        self.check_header()
    }
    fn check_header(&self) -> Result<()> {
        Ok(self.header.session().map(|_| ())?)
    }
    fn check_peer(&self, core: u8) -> Result<()> {
        match check_core(&self.link, core) {
            Err(error @ Error::PeerDown(PeerDown::Terminal { .. })) => {
                self.wake.check_terminal_epoch(&self.link)?;
                Err(error)
            }
            result => result,
        }
    }

    fn generation(&self) -> Result<u32> {
        Ok(self.header.session()?.generation())
    }

    fn check_link_generation(&self) -> Result<()> {
        let generation = self.generation()?;
        barrier();
        match self.link.read(proto::link::SHM_GENERATION) {
            u32::MAX => return Err(Error::PeerDown(PeerDown::LinkDown)),
            live if live != generation => return Err(Error::PeerDown(PeerDown::Restarted)),
            _ => {}
        }
        barrier();
        Ok(())
    }
}

/// Validated record index for an immutable firmware note.
pub(crate) struct NoteIndex {
    /// In the order of the records, which numbers the endpoints.
    regions: Vec<(String, std::ops::Range<usize>)>,
    /// Address and length of `rp1:shm`.
    shm: Option<(u64, u32)>,
    rpcs: Vec<String>,
    doorbells: Option<[proto::note::Route; 2]>,
    heartbeat_ms: Option<[Option<u16>; 2]>,
}

impl NoteIndex {
    fn from_parsed(note: &[u8], parsed: Note<'_>) -> Result<Self> {
        let base = note.as_ptr() as usize;
        let mut regions = Vec::new();
        let mut rpcs = Vec::new();
        let mut doorbells = None;
        let mut heartbeat_ms = None;
        for record in parsed.records() {
            let record = record?;
            match record.kind {
                SHM_REGION => {
                    let r = ShmRegion::parse(record.value)?;
                    let start = record.value.as_ptr() as usize - base;
                    regions.push((r.name.to_owned(), start..start + record.value.len()));
                }
                proto::note::RPC => {
                    rpcs.push(proto::note::rpc_name(record.value)?.to_owned());
                }
                LINK => {
                    let link = LinkV2::parse(record)?;
                    doorbells = Some(link.cores.map(|c| c.route));
                    heartbeat_ms = Some(link.cores.map(|c| c.heartbeat_ms));
                }
                _ => {}
            }
        }
        Ok(Self {
            regions,
            shm: parsed.shm_window(),
            rpcs,
            doorbells,
            heartbeat_ms,
        })
    }

    pub(crate) fn region_count(&self) -> u32 {
        self.regions.len() as u32
    }

    /// The byte of `rp1:link` that the owner of region `name` locks.
    pub(crate) fn lock_byte(&self, name: &str) -> Result<usize> {
        let endpoint = self.regions.iter().position(|(n, _)| n == name);
        Ok(link_wake::owner::ENDPOINTS + endpoint.ok_or(Error::NoSuchEndpoint)?)
    }

    pub(crate) fn region<'a>(&self, note: &'a [u8], name: &str) -> Option<ShmRegion<'a>> {
        let (_, range) = self.regions.iter().find(|(n, _)| n == name)?;
        Some(ShmRegion::parse(&note[range.clone()]).expect("validated region"))
    }

    pub(crate) fn is_rpc(&self, name: &str) -> bool {
        self.rpcs.iter().any(|r| r == name)
    }

    fn doorbell_pin(&self, core: u8) -> Result<u8> {
        let doorbells = self
            .doorbells
            .ok_or(Error::Note(proto::note::Error::Missing { kind: LINK }))?;
        match doorbells[core as usize] {
            proto::note::Route::IoBank0 { bit } => Ok(bit),
            proto::note::Route::None => Err(Error::Note(proto::note::Error::Conflict {
                kind: SHM_REGION,
                with: LINK,
            })),
            _ => Err(Error::Unsupported),
        }
    }
}

/// How Linux waits for startup and for endpoints in this session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Wait {
    /// Sleep on the exclusive interrupt listener for IRQ endpoints.
    Irq,
    /// Explicitly poll without claiming the listener or arming tickets.
    Poll,
}

/// The firmware the boot DT's note describes, reached through `rp1:link`.
///
/// Each endpoint is owned by the holder of its lock byte on `rp1:link`. By default
/// `wait_ready` acquires the exclusive IRQ listener. Endpoints keep their
/// session alive after the `Firmware` is dropped.
///
/// After a `fork` the child may only call `exec` or `_exit`: it shares the locks and the mappings,
/// so a handle used or dropped there is a second owner. Daemonize before [`Firmware::open`].
pub struct Firmware {
    note: Vec<u8>,
    index: NoteIndex,
    area: ShmArea,
    link: Rc<Mapping>,
    monitor: Monitor,
    session: RefCell<Option<Rc<Session>>>,
    profile: Option<link_wake::Profile>,
}
impl Firmware {
    /// Map `rp1:link` and check the loader's handoff against the boot DT's note. Does not
    /// enable shared memory and does not wait: [`Firmware::status`] works right away,
    /// endpoints after [`Firmware::wait_ready`].
    pub fn open() -> Result<Self> {
        let note = fs::read(NOTE)?;
        let parsed = Note::parse(&note)?;
        let index = NoteIndex::from_parsed(&note, parsed)?;
        let profile = parsed
            .get(proto::note::LINK_WAKE)
            .map(|record| link_wake::Profile::open(proto::note::LinkWake::parse(record.value)?))
            .transpose()?;
        let area = parsed.shm_area();
        let link = Mapping::link(Access::Shared)?;
        if let Some(profile) = &profile {
            profile.remember_epoch(&link);
        }
        let magic = link.read(proto::link::HANDOFF_MAGIC);
        if magic == u32::MAX {
            return Err(Error::PeerDown(PeerDown::LinkDown));
        }
        if magic != proto::link::MAGIC
            || link.read(proto::link::HANDOFF_PHYS_LOW) != area.phys as u32
            || link.read(proto::link::HANDOFF_PHYS_HIGH) != (area.phys >> 32) as u32
            || link.read(proto::link::HANDOFF_SIZE) != area.size
        {
            return Err(Error::setup("loader handoff differs from note"));
        }
        let heartbeat_ms = index
            .heartbeat_ms
            .ok_or(Error::Note(proto::note::Error::Missing { kind: LINK }))?;
        Ok(Self {
            monitor: Monitor::from_heartbeats(link.clone(), heartbeat_ms),
            note,
            index,
            area,
            link,
            session: RefCell::new(None),
            profile,
        })
    }
    /// Ask RP1 to enable shared memory, wait up to `timeout` until it is ready, and return
    /// its generation (`Err(Timeout)` if it is not ready by then). Cheap once ready: later
    /// calls check the existing session. A restart requires a new `Firmware`
    /// after its old writers have quiesced.
    pub fn wait_ready(&self, timeout: Duration) -> Result<u32> {
        self.wait_ready_until(deadline(timeout)?)
    }
    /// [`Firmware::wait_ready`] with an absolute deadline, so one `end` can bound startup and
    /// the waits after it.
    pub fn wait_ready_until(&self, end: Instant) -> Result<u32> {
        self.wait_ready_until_with(end, Wait::Irq)
    }

    /// Start or join using an explicit wait mode. The first success fixes the session mode.
    /// A later call with another mode returns [`Error::Unsupported`].
    pub fn wait_ready_until_with(&self, end: Instant, wait: Wait) -> Result<u32> {
        if let Some(session) = self.session.borrow().as_ref() {
            session.check()?;
            if session.wake.listener.is_some() != (wait == Wait::Irq) {
                return Err(Error::Unsupported);
            }
            return session.generation();
        }
        let profile = self.profile.as_ref().ok_or(Error::NoSharedMemory)?;
        let session = profile.ready(self, end, wait)?;
        let generation = session.generation()?;
        *self.session.borrow_mut() = Some(Rc::new(session));
        Ok(generation)
    }

    /// The session [`Firmware::wait_ready`] opened; `Err(NoSession)` before.
    fn session(&self) -> Result<Rc<Session>> {
        let session = self.session.borrow().clone().ok_or(Error::NoSession)?;
        session.check()?;
        Ok(session)
    }
    /// The note's region `name`, checked against the message type.
    fn region<T: Message>(&self, name: &str) -> Result<ShmRegion<'_>> {
        let r = self
            .index
            .region(&self.note, name)
            .ok_or(Error::NoSuchEndpoint)?;
        check_type::<T>(&r)?;
        Ok(r)
    }
    /// [`Firmware::region`] for a ring of `kind`. A name with `-` is unknown here:
    /// `<name>-dn` and `<name>-up` are the two rings of a channel or rpc, and only that
    /// endpoint opens them.
    fn ring<T: Message>(&self, name: &str, kind: ShmKind) -> Result<ShmRegion<'_>> {
        if name.contains('-') {
            return Err(Error::NoSuchEndpoint);
        }
        let r = self.region::<T>(name)?;
        if r.kind != kind {
            return Err(Error::WrongEndpoint);
        }
        Ok(r)
    }
    /// The DDR part of region `r`, as its exclusive owner.
    fn map(&self, session: &Session, r: &ShmRegion<'_>) -> Result<Rc<Mapping>> {
        let lock = link_wake::owner::hold(&session.link, self.index.lock_byte(r.name)?)?;
        #[cfg(test)]
        if let Some(locked) = TEST_LOCKED.take() {
            locked();
        }
        // The session was checked before this process owned the region. Check it again before
        // the first index read.
        session.check_link_generation()?;
        let shm = session.shm.as_ref().ok_or(Error::NoSharedMemory)?;
        let offset = r.ddr_offset as usize - shm::HEADER_REGION_SIZE;
        Mapping::part(shm, offset, r.ddr_len as usize, lock)
    }
    /// The RP1 -> Linux ring `name`.
    pub fn ring_rx<T: Message>(&self, name: &str) -> Result<RingRx<T>> {
        let session = self.session()?;
        let r = self.ring::<T>(name, ShmKind::RingToLinux)?;
        self.attach_rx(r, self.map(&session, &r)?, session, false)
    }

    fn attach_rx<T: Message>(
        &self,
        r: ShmRegion<'_>,
        map: Rc<Mapping>,
        session: Rc<Session>,
        rpc: bool,
    ) -> Result<RingRx<T>> {
        let credit_doorbell = (shm::wake::uses_credit(r.notify_irq, r.overwrite, rpc)
            && credit::enabled(&session))
        .then(|| self.doorbell(r.core - 1))
        .transpose()?;
        let inner = unsafe {
            shm::RingRx::attach(
                map.ptr(),
                map.len,
                session.link.ptr().add(r.sram_offset as usize),
                r.sram_len as usize,
                r.depth,
                overflow(r.overwrite),
            )
        }?;
        let offset = r.sram_offset as usize;
        let ctrl = unsafe { session.link.ptr().add(offset) };
        let mut rx = RingRx {
            inner,
            ticket: (r.notify_irq && session.wake.listener.is_some())
                .then(|| {
                    link_wake::ring_waiter(&session, unsafe {
                        shm::wake::Words::rx(map.ptr(), ctrl)
                    })
                })
                .transpose()?,
            credit: credit_doorbell
                .map(|doorbell| {
                    let words = unsafe { shm::wake::Words::credit(map.ptr(), ctrl) };
                    credit::Publisher::new(&session, words, doorbell)
                })
                .transpose()?,
            ctrl_offset: offset,
            core: r.core - 1,
            spin: Duration::ZERO,
            stats: WaitStats::default(),
            _map: map,
            session,
        };
        if let Some(credit) = &mut rx.credit {
            // An exclusive reopen may inherit a tail whose notification did not finish.
            credit.reopen(&rx.inner, r.depth, &rx.session.link)?;
        }
        Ok(rx)
    }
    /// The Linux -> RP1 ring `name`.
    pub fn ring_tx<T: Message>(&self, name: &str) -> Result<RingTx<T>> {
        let session = self.session()?;
        let r = self.ring::<T>(name, ShmKind::RingToRp1)?;
        self.attach_tx(r, self.map(&session, &r)?, session, false, false)
    }

    fn attach_tx<T: Message>(
        &self,
        r: ShmRegion<'_>,
        map: Rc<Mapping>,
        session: Rc<Session>,
        rpc: bool,
        direct_rpc: bool,
    ) -> Result<RingTx<T>> {
        let doorbell = r
            .notify_irq
            .then(|| self.doorbell(r.core - 1))
            .transpose()?;
        let inner = unsafe {
            shm::RingTx::attach(
                session.link.ptr().add(r.sram_offset as usize),
                r.sram_len as usize,
                map.ptr(),
                map.len,
                r.depth,
                overflow(r.overwrite),
            )
        }?;
        let offset = r.sram_offset as usize;
        let data = unsafe { session.link.ptr().add(offset) };
        let mut tx = RingTx {
            credit: (session.wake.listener.is_some()
                && shm::wake::uses_credit(r.notify_irq, r.overwrite, rpc)
                && credit::enabled(&session))
            .then(|| {
                link_wake::ring_waiter(&session, unsafe {
                    shm::wake::Words::credit(data, map.ptr())
                })
            })
            .transpose()?,
            poll: !r.notify_irq || session.wake.listener.is_none(),
            core: r.core - 1,
            stats: WaitStats::default(),
            publisher: doorbell
                .is_some()
                .then(|| {
                    link_wake::RingPublisher::new(
                        &session,
                        unsafe { shm::wake::Words::rx(data, map.ptr()) },
                        offset,
                    )
                })
                .transpose()?,
            inner,
            doorbell,
            _map: map,
            session,
        };
        if direct_rpc {
            let doorbell = tx.doorbell.as_ref().ok_or(Error::Unsupported)?;
            // Resume a request that the former caller committed before forcing.
            if tx.inner.free() != r.depth {
                tx.force_request(doorbell)?;
            }
        } else if let Some(publisher) = &tx.publisher {
            // The former writer may have committed the seq without ringing. The reader can
            // have consumed that message and slept again under the spent ticket, so test it
            // with the ring empty too.
            if publisher.recover()? {
                tx.doorbell
                    .as_ref()
                    .expect("IRQ publisher owns a doorbell")
                    .ring_flushed();
            } else if !tx.inner.all_consumed() {
                // Publishing a seq for an empty ring would consume the receiver's
                // current ticket without any work to service. Both index words: an overwrite
                // reader can be a full 2^32 behind with equal low words.
                tx.wake()?;
            }
        } else {
            tx.wake()?;
        }
        Ok(tx)
    }
    /// The doorbell of `core` (0 = proc0) that the note's LINK record declares.
    fn doorbell(&self, core: u8) -> Result<Doorbell> {
        Doorbell::open(core.into(), self.index.doorbell_pin(core)?)
    }
    /// The block `name`.
    pub fn block<T: Message>(&self, name: &str) -> Result<Block<T>> {
        let session = self.session()?;
        let r = self.region::<T>(name)?;
        let ShmKind::Block { writer } = r.kind else {
            return Err(Error::WrongEndpoint);
        };
        let map = self.map(&session, &r)?;
        let inner = unsafe { shm::Block::attach(map.ptr(), map.len) }?;
        Ok(Block {
            inner,
            writer,
            _map: map,
            session,
        })
    }
    /// [`Monitor::status`] through this firmware's link mapping.
    pub fn status(&self) -> Result<Status> {
        self.monitor.status()
    }
    /// [`Monitor::health`] through this firmware's link mapping.
    pub fn health(&self, window: Duration) -> Result<Health> {
        self.monitor.health(window)
    }
}
#[cfg(test)]
fn find_region<'a>(note: Note<'a>, name: &str) -> Option<ShmRegion<'a>> {
    note.records()
        .filter_map(std::result::Result::ok)
        .filter(|r| r.kind == SHM_REGION)
        .map(|r| ShmRegion::parse(r.value).expect("validated region"))
        .find(|r| r.name == name)
}

fn check_type<T: Message>(r: &ShmRegion<'_>) -> Result<()> {
    if r.type_id != T::TYPE_ID || r.elem_size as usize != std::mem::size_of::<T>() {
        return Err(Error::WrongEndpoint);
    }
    Ok(())
}

fn overflow(overwrite: bool) -> shm::Overflow {
    if overwrite {
        shm::Overflow::Overwrite
    } else {
        shm::Overflow::Reject
    }
}

/// Longest single sleep of a wait on a `notify = "poll"` ring: its writer never notifies, so
/// every sleep ends with a re-check.
pub const POLL: Duration = Duration::from_millis(1);

/// `Err(PeerDown)` once the core stopped, panicked or faulted (one link-page read while it
/// runs), `Err(PeerDown(LinkDown))` when its state reads all ones.
fn check_core(link: &Mapping, core: u8) -> Result<()> {
    let block = proto::status::BLOCKS[core as usize];
    let word = link.read(block + proto::status::STATE);
    if word == u32::MAX {
        return Err(Error::PeerDown(PeerDown::LinkDown));
    }
    let state = CoreState::from_word(word);
    if !state.is_terminal() {
        return Ok(());
    }
    // The core wrote the reason before the terminal state.
    barrier();
    Err(Error::PeerDown(PeerDown::Terminal {
        core,
        state,
        reason: link.read(block + proto::status::REASON),
    }))
}

/// When a wait that may take `timeout` ends: every wait with a `Duration` is the `_until` wait
/// to this instant.
pub(crate) fn deadline(timeout: Duration) -> Result<Instant> {
    Instant::now()
        .checked_add(timeout)
        .ok_or(Error::InvalidDeadline)
}
/// One sleep's bound: `longest`, or less when the deadline is closer.
fn remaining(deadline: Option<Instant>, longest: Duration) -> Duration {
    deadline
        .map_or(longest, |d| d.saturating_duration_since(Instant::now()))
        .min(longest)
}

/// Counters of the waits of a [`RingRx`] (observational).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WaitStats {
    /// Sleeps (the ring was empty after arming).
    pub sleeps: u64,
    /// Sleeps ended by an interrupt.
    pub woken: u64,
    /// Sleeps that ran to their bound ([`POLL`] or the IRQ deadline) without one.
    pub rechecks: u64,
    /// Data found at an IRQ deadline without a count, or after a poll recheck.
    pub late: u64,
    /// Final scans at the absolute IRQ deadline.
    pub deadline_checks: u64,
}

/// The reading end of an RP1 -> Linux ring. A `notify = "irq"` ring sleeps on `rp1:irq`
/// between messages; a `notify = "poll"` ring sleeps [`POLL`] at a time.
pub struct RingRx<T> {
    inner: shm::RingRx<T>,
    ticket: Option<link_wake::Ticket<proto::wake::Session>>,
    credit: Option<credit::Publisher>,
    ctrl_offset: usize,
    core: u8,
    spin: Duration,
    stats: WaitStats,
    _map: Rc<Mapping>,
    session: Rc<Session>,
}
impl<T: Message> RingRx<T> {
    /// The oldest message, without waiting.
    pub fn try_recv(&mut self) -> Result<Option<T>> {
        self.session.check()?;
        let value = self.inner.pop()?;
        self.session.check()?;
        if value.is_some() {
            self.notify_space()?;
        }
        Ok(value)
    }
    /// [`RingRx::recv_until`] `timeout` from now.
    pub fn recv(&mut self, timeout: Duration) -> Result<T> {
        self.recv_until(deadline(timeout)?)
    }
    /// The oldest message, waiting until `end` for one; `Err(Timeout)` when there is none by
    /// then. A message found at the deadline is returned even if its notification is late.
    pub fn recv_until(&mut self, end: Instant) -> Result<T> {
        loop {
            if let Some(value) = self.try_recv()? {
                return Ok(value);
            }
            if !self.ready_by(end)? {
                return Err(Error::Timeout);
            }
        }
    }
    /// As many messages as fit in `out`, without waiting: one `tail` store per call
    /// (`rp1_proto::shm::RingRx::pop_into`).
    pub fn try_recv_into(&mut self, out: &mut [T]) -> Result<usize> {
        let (n, error) = self.try_recv_into_report(out);
        error.map_or(Ok(n), Err)
    }
    /// [`RingRx::recv_into_until`] `timeout` from now.
    pub fn recv_into(&mut self, out: &mut [T], timeout: Duration) -> Result<usize> {
        self.recv_into_until(out, deadline(timeout)?)
    }
    /// [`RingRx::try_recv_into`], waiting until `end` for the first message; `Err(Timeout)`
    /// when there is none by then. An empty `out` returns `Ok(0)` at once.
    pub fn recv_into_until(&mut self, out: &mut [T], end: Instant) -> Result<usize> {
        loop {
            let n = self.try_recv_into(out)?;
            if n != 0 || out.is_empty() {
                return Ok(n);
            }
            if !self.ready_by(end)? {
                return Err(Error::Timeout);
            }
        }
    }
    /// [`RingRx::try_recv_into`] that keeps the messages read before a ring error.
    /// If the session expires during the read, the batch is invalid.
    pub fn try_recv_into_report(&mut self, out: &mut [T]) -> (usize, Option<Error>) {
        if let Err(e) = self.session.check() {
            return (0, Some(e));
        }
        let (n, error) = self.inner.pop_into_report(out);
        if let Err(error) = self.session.check() {
            return (0, Some(error));
        }
        let wake = if n != 0 {
            self.notify_space().map(|_| ())
        } else {
            Ok(())
        };
        (n, error.map(Error::from).or(wake.err()))
    }

    /// Publish credit for the slots freed; returns whether that rang the writer's doorbell.
    fn notify_space(&mut self) -> Result<bool> {
        match &mut self.credit {
            Some(credit) => credit.publish(&self.inner, &self.session.link),
            None => Ok(false),
        }
    }
    /// Lab control only: [`RingRx::try_recv`] that also returns whether its credit rang the
    /// writer's doorbell (`lab/unobserved-hw`).
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn __try_recv_reporting_credit(&mut self) -> Result<(Option<T>, bool)> {
        self.session.check()?;
        let value = self.inner.pop()?;
        self.session.check()?;
        let rang = if value.is_some() {
            self.notify_space()?
        } else {
            false
        };
        Ok((value, rang))
    }
    /// Lab control only: publish credit now, with no slot freed, as a credit that Linux took
    /// for an earlier pop reaches the writer's armed ticket only after the ring filled again.
    /// It spends that ticket while the ring is still full (`lab/unobserved-hw`). Returns
    /// whether it rang; `Err(Unsupported)` without credit.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn __publish_credit_now(&mut self) -> Result<bool> {
        self.session.check()?;
        if self.credit.is_none() {
            return Err(Error::Unsupported);
        }
        self.notify_space()
    }
    /// Newest published slot and its index, without consuming it (reject rings only).
    pub fn newest(&self) -> Result<Option<(u32, Result<T>)>> {
        self.session.check()?;
        let r = self.inner.newest()?;
        self.session.check()?;
        Ok(r.map(|(index, value)| (index, value.map_err(Error::from))))
    }
    pub fn tail(&self) -> u32 {
        self.inner.tail()
    }
    pub fn dropped(&self) -> u32 {
        self.inner.dropped()
    }
    /// Messages available now.
    pub fn available(&self) -> u32 {
        self.inner.available()
    }
    /// Whether messages are available by `deadline`, for the receiving calls: data found at the
    /// deadline counts even without its notification.
    ///
    /// IRQ waits sleep on the session listener. Poll rings honor the configured spin and
    /// recheck bounds.
    fn ready_by(&mut self, end: Instant) -> Result<bool> {
        let deadline = Some(end);
        if self.ticket.is_some() {
            return match self.wait_irq(deadline, false) {
                Ok(()) => Ok(true),
                Err(Error::Timeout) => Ok(false),
                Err(error) => Err(error),
            };
        }
        if self.spin_until(deadline)? {
            return Ok(true);
        }
        loop {
            self.session.check()?;
            if deadline.is_some_and(|d| Instant::now() >= d) {
                self.session.check_peer(self.core)?;
                return Ok(self.inner.available() != 0);
            }
            check_core(&self.session.link, self.core)?;
            // Its writer never notifies: just sleep.
            if self.inner.available() != 0 {
                return Ok(true);
            }
            std::thread::sleep(remaining(deadline, POLL));
            self.stats.rechecks += 1;
            if self.inner.available() != 0 {
                self.stats.late += 1;
            }
            self.stats.sleeps += 1;
        }
    }
    /// Poll for up to the spin, never past `deadline`; whether messages arrived.
    ///
    /// An empty ring costs one DDR read per turn. The session and the core, which cost
    /// link-page reads, are checked when messages arrive, and at the start and every [`POLL`]
    /// while none do.
    fn spin_until(&self, deadline: Option<Instant>) -> Result<bool> {
        if self.spin.is_zero() {
            return Ok(false);
        }
        // `None` (spin too long to represent, no deadline): until data.
        let end = match (Instant::now().checked_add(self.spin), deadline) {
            (Some(s), Some(d)) => Some(s.min(d)),
            (s, d) => s.or(d),
        };
        let mut checked: Option<Instant> = None;
        loop {
            let now = Instant::now();
            if end.is_some_and(|e| now >= e) {
                return Ok(false);
            }
            let ready = self.inner.available() != 0;
            if ready || checked.is_none_or(|at| now.duration_since(at) >= POLL) {
                self.session.check()?;
                self.session.check_peer(self.core)?;
                checked = Some(now);
            }
            if ready {
                return Ok(true);
            }
            std::hint::spin_loop();
        }
    }
    /// For declared poll endpoints, spin for up to `spin` before sleeping (default zero).
    /// A stopped core or a lost session ends the spin within about [`POLL`].
    pub fn set_spin(&mut self, spin: Duration) {
        self.spin = spin;
    }
    pub fn wait_stats(&self) -> WaitStats {
        self.stats
    }
}

mod sealed {
    pub trait Waitable {
        /// The session and the serving core are still up.
        fn check(&self) -> crate::Result<()>;
        fn irq_endpoint(&self, session: *const ()) -> bool;
        fn core(&self) -> u8;
        fn available(&self) -> u32;
        fn arm(&mut self) -> crate::Result<()>;
        fn acknowledge(&mut self) -> crate::Result<()>;
        fn acknowledge_and_cancel(&mut self) -> crate::Result<()>;
        fn cancel(&mut self) -> crate::Result<()>;
        /// [`rp1_proto::shm::wake::Waiter::rearm_if_spent`] on the endpoint's ticket.
        fn rearm_if_spent(&mut self) -> crate::Result<bool>;
        fn stats(&mut self) -> &mut crate::WaitStats;
    }
}
/// An endpoint [`Firmware::wait_any`] waits on for messages or writable space.
pub trait Waitable: sealed::Waitable {}
impl<T: Message> Waitable for RingRx<T> {}
impl<T: Message> sealed::Waitable for RingRx<T> {
    fn check(&self) -> Result<()> {
        self.session.check()?;
        check_core(&self.session.link, self.core)
    }
    fn irq_endpoint(&self, session: *const ()) -> bool {
        self.ticket.is_some() && Rc::as_ptr(&self.session).cast() == session
    }
    fn core(&self) -> u8 {
        self.core
    }
    fn available(&self) -> u32 {
        self.inner.available()
    }
    fn arm(&mut self) -> Result<()> {
        Ok(self.ticket.as_mut().ok_or(Error::Unsupported)?.arm()?)
    }
    fn acknowledge(&mut self) -> Result<()> {
        self.ticket
            .as_mut()
            .ok_or(Error::Unsupported)?
            .acknowledge()?;
        Ok(())
    }
    fn acknowledge_and_cancel(&mut self) -> Result<()> {
        Ok(self
            .ticket
            .as_mut()
            .ok_or(Error::Unsupported)?
            .acknowledge_and_cancel()?)
    }
    fn cancel(&mut self) -> Result<()> {
        self.ticket.as_mut().ok_or(Error::Unsupported)?.cancel()?;
        Ok(())
    }
    fn rearm_if_spent(&mut self) -> Result<bool> {
        Ok(self
            .ticket
            .as_mut()
            .ok_or(Error::Unsupported)?
            .rearm_if_spent()?)
    }
    fn stats(&mut self) -> &mut WaitStats {
        &mut self.stats
    }
}

/// The writing end of a Linux -> RP1 ring. On a `notify = "irq"` ring every send that finds
/// the reader asleep rings its core's doorbell (protocol.md §3).
pub struct RingTx<T> {
    inner: shm::RingTx<T>,
    /// `notify = "irq"`: the reader's doorbell.
    doorbell: Option<Doorbell>,
    publisher: Option<link_wake::RingPublisher>,
    credit: Option<link_wake::Ticket<proto::wake::Session>>,
    poll: bool,
    core: u8,
    stats: WaitStats,
    _map: Rc<Mapping>,
    session: Rc<Session>,
}
impl<T: Message> RingTx<T> {
    fn force_request(&self, doorbell: &Doorbell) -> Result<()> {
        // The BAR2 generation read also completes the posted request head.
        self.session.check_link_generation()?;
        doorbell.ring_flushed();
        Ok(())
    }

    /// Complete the head through its own window before ringing a sleeping reader. Returns
    /// whether it rang.
    fn wake(&mut self) -> Result<bool> {
        if let Some(publisher) = &mut self.publisher {
            let rang = publisher.publish(&self.session.link)?;
            if rang {
                self.doorbell
                    .as_ref()
                    .expect("IRQ publisher owns a doorbell")
                    .ring_flushed();
            }
            Ok(rang)
        } else {
            // A polling writer has no notification readback to drain its BAR2 stores.
            self.session.check_link_generation()?;
            Ok(false)
        }
    }
    /// Publish one message and wake the reader if it sleeps. `Err(Shm(Full))`: no room
    /// (counted in [`RingTx::dropped`]).
    pub fn send(&mut self, value: &T) -> Result<()> {
        self.session.check()?;
        self.inner.push(value)?;
        self.wake().map(|_| ())
    }
    /// Publish as many of `values` as fit (one `head` store,
    /// `rp1_proto::shm::RingTx::push_slice`) and wake the reader if it sleeps.
    pub fn send_slice(&mut self, values: &[T]) -> Result<usize> {
        self.session.check()?;
        let n = self.inner.push_slice(values);
        if n != 0 {
            self.wake()?;
        }
        Ok(n)
    }
    pub fn dropped(&self) -> u32 {
        self.inner.dropped()
    }
    /// Free slots, from the reader's `tail` read now (a load of the local DDR control words).
    pub fn free(&self) -> u32 {
        self.inner.free()
    }
    /// Lab control only: [`RingTx::send`] whose ticket check skips the readback of `head`
    /// that the protocol needs before it reads the reader's arm.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn __send_without_readback(&mut self, value: &T) -> Result<()> {
        self.session.check()?;
        self.inner.push(value)?;
        if let Some(publisher) = &mut self.publisher
            && publisher.publish_without_head_readback()?
        {
            self.doorbell
                .as_ref()
                .expect("IRQ publisher owns a doorbell")
                .ring_flushed();
        }
        Ok(())
    }
    /// Lab control only: [`RingTx::send`] that also returns whether it rang the reader's
    /// doorbell (`lab/unobserved-hw`).
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn __send_reporting_wake(&mut self, value: &T) -> Result<bool> {
        self.session.check()?;
        self.inner.push(value)?;
        self.wake()
    }
    /// Lab control only: the IRQ publication of [`RingTx::send`] with no message pushed. It
    /// spends an armed reader's ticket with nothing for the reader to see, as RP1's `flush` on
    /// an empty ring did before the RP1 half of the re-arm fix (`lab/unobserved-hw`). Returns
    /// whether it rang; `Err(Unsupported)` on a polled ring.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn __wake_without_data(&mut self) -> Result<bool> {
        self.session.check()?;
        if self.publisher.is_none() {
            return Err(Error::Unsupported);
        }
        self.wake()
    }
    /// Lab control only: publish without waking the reader, as a writer that ends between its
    /// publish and its doorbell. Only the next writer's opening notify can wake the reader.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn __push_without_wake(&mut self, value: &T) -> Result<()> {
        self.session.check()?;
        self.inner.push(value)?;
        Ok(())
    }
}
pub struct Block<T> {
    inner: shm::Block<T>,
    writer: Writer,
    _map: Rc<Mapping>,
    session: Rc<Session>,
}
impl<T: Message> Block<T> {
    /// The value, checked as by [`shm::Block::read_with`]: within its bound of 2^31 write
    /// section starts (including sections left open and reclaimed) during the read.
    pub fn read(&self) -> Result<T> {
        self.session.check()?;
        let r = self.inner.read()?;
        self.session.check()?;
        Ok(r)
    }
    /// Run `f` in one read section, as [`shm::Block::read_with`], with its bound: the section
    /// must end before 2^31 write sections start.
    pub fn read_with<R>(&self, f: impl FnOnce(&shm::BlockReader<'_, T>) -> R) -> Result<R> {
        self.session.check()?;
        let r = self.inner.read_with(f)?;
        self.session.check()?;
        Ok(r)
    }
    pub fn write(&mut self, value: &T) -> Result<()> {
        self.session.check()?;
        match self.writer {
            Writer::Linux => {}
            Writer::Rp1 => return Err(Error::ReadOnly),
            Writer::Both => return Err(Error::SharedBlock),
        }
        unsafe {
            self.inner.write(value);
        }
        Ok(())
    }
    /// `Err(Busy)` while the sequence is odd: a write section is open or was left open. The value
    /// may then hold words of an interrupted write, and a new section that replaces only a part
    /// would publish them. A sole Linux writer repairs its block with [`Self::write`].
    ///
    /// For writer=both, the block layout does not record who opened it: RP1 holding the section,
    /// RP1 fencing the block after a failed DMA whose writes may still land, or a Linux writer
    /// killed before it committed all look the same. RP1's link start reinitializes the
    /// declared DDR mappings, so an RP1 reset clears all three; see [`Self::reclaim`] for a
    /// caller that can rule out the RP1 cases itself.
    ///
    /// # Safety
    /// For writer=both, the caller must exclude the RP1 writer for the entire section.
    pub unsafe fn begin_write(&mut self) -> Result<shm::BlockWriter<'_, T>> {
        self.session.check()?;
        if self.writer == Writer::Rp1 {
            return Err(Error::ReadOnly);
        }
        if self.inner.sequence() & 1 != 0 {
            return Err(Error::Busy);
        }
        Ok(unsafe { self.inner.begin_write() })
    }
    /// Close a section that was left open, so that [`Self::begin_write`] accepts the block
    /// again. The value is unchanged and may be partly written. Does nothing when no section
    /// is open: closing one there could hide a section RP1 opens during the call.
    ///
    /// # Safety
    /// No write of whoever opened the section can still land in the block, and RP1 does not
    /// open a section during the call. For a section left by a Linux writer, that writer has
    /// exited (it held this endpoint, which has one owner) and RP1 neither holds nor fenced
    /// the block; for RP1's own section, its writes (including DMA) were drained by an
    /// independent check. After an RP1 reset this call is not needed: the old mapping fails
    /// the session check, and a new one finds the block reinitialized.
    pub unsafe fn reclaim(&mut self) -> Result<()> {
        self.session.check()?;
        if self.writer == Writer::Rp1 {
            return Err(Error::ReadOnly);
        }
        if self.inner.sequence() & 1 == 0 {
            return Ok(());
        }
        drop(unsafe { self.inner.begin_write() });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::note::SHM_AREA;
    use std::os::{
        fd::OwnedFd,
        unix::{fs::PermissionsExt, net::UnixStream},
    };

    /// Records the `Mapping` accesses (link page, doorbell page) of the current thread:
    /// the PCIe accesses of a call. DDR rings and the header are read through raw pointers
    /// and are not recorded.
    pub(crate) mod trace {
        use super::Mapping;
        use std::cell::RefCell;

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum Op {
            Read,
            Write,
        }

        /// One access: the mapping's base address, the operation and the offset.
        pub(crate) type Access = (usize, Op, usize);
        /// Runs after each recorded access; its own accesses are not recorded.
        pub(crate) type Hook = Box<dyn FnMut(Access)>;

        struct Trace {
            log: Vec<Access>,
            hook: Option<Hook>,
        }

        thread_local! {
            static TRACE: RefCell<Option<Trace>> = const { RefCell::new(None) };
        }

        pub(crate) fn start(hook: Option<Hook>) {
            let trace = Trace {
                log: Vec::new(),
                hook,
            };
            TRACE.with(|slot| assert!(slot.replace(Some(trace)).is_none()));
        }

        pub(crate) fn stop() -> Vec<Access> {
            TRACE.with(|slot| slot.take().expect("trace started").log)
        }

        /// Run `f` without recording its accesses (a fake peer acting between two accesses).
        pub(crate) fn paused<T>(f: impl FnOnce() -> T) -> T {
            let trace = TRACE.with(RefCell::take);
            let result = f();
            TRACE.with(|slot| assert!(slot.replace(trace).is_none()));
            result
        }

        pub(crate) fn access(map: &Mapping, op: Op, offset: usize) {
            let access = (map.ptr() as usize, op, offset);
            let Some(mut trace) = TRACE.with(RefCell::take) else {
                return;
            };
            trace.log.push(access);
            if let Some(hook) = trace.hook.as_mut() {
                hook(access);
            }
            TRACE.with(|slot| assert!(slot.replace(Some(trace)).is_none()));
        }
    }

    /// Anonymous memory standing in for a UIO mapping.
    pub(crate) fn anon(len: usize) -> Rc<Mapping> {
        anon_with_file(len, File::open("/dev/null").unwrap())
    }

    pub(crate) fn anon_with_file(len: usize, file: File) -> Rc<Mapping> {
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(p, libc::MAP_FAILED);
        Rc::new(Mapping {
            base: NonNull::new(p.cast()).unwrap(),
            len,
            _file: file,
            whole: None,
        })
    }
    #[test]
    fn words_fit_without_overflow() {
        assert!(word_fits(LINK_PAGE - 4, LINK_PAGE));
        assert!(!word_fits(LINK_PAGE, LINK_PAGE));
        assert!(!word_fits(LINK_PAGE - 2, LINK_PAGE));
        // The largest aligned offset: `offset + 4` would wrap to 0.
        assert!(!word_fits(usize::MAX - 3, LINK_PAGE));
        assert!(word_fits(0, 4));
        assert!(!word_fits(0, 3));
    }
    #[test]
    #[should_panic]
    fn a_mapping_rejects_the_largest_aligned_offset() {
        anon(LINK_PAGE).read(usize::MAX - 3);
    }
    #[test]
    fn header_is_opened_read_only() {
        // A file with the header node's mode stands in for it.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rp1-header");
        fs::write(&path, [7; LINK_PAGE]).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o440)).unwrap();
        let open = |access| Mapping::map(&path, LINK_PAGE, access).map(|map| (map.read(0), map));
        let (header, shared) = (open(HEADER_ACCESS), open(Access::Shared));
        fs::remove_file(&path).unwrap();

        let (word, header) = header.unwrap();
        assert_eq!(word, 0x0707_0707);
        // The mapping cannot be made writable either, not even by root.
        let make_writable = || unsafe {
            let protection = libc::PROT_READ | libc::PROT_WRITE;
            libc::mprotect(header.ptr().cast(), LINK_PAGE, protection)
        };
        assert_eq!(make_writable(), -1);
        let error = std::io::Error::last_os_error();
        assert_eq!(error.raw_os_error(), Some(libc::EACCES));
        // A client that asks for write access gets nothing at all. Root may open any file.
        if unsafe { libc::geteuid() } != 0 {
            let Err(Error::Io(error)) = shared else {
                panic!("opened for writing");
            };
            assert_eq!(error.raw_os_error(), Some(libc::EACCES));
        }
    }
    /// Where the rig's rings keep their link-page side (after the status words).
    const UP_SRAM: usize = 0x200;
    const DOWN_SRAM: usize = 0x300;
    struct Rig {
        /// Linux's end of an RP1 -> Linux ring of four `u32`, served by proc1.
        rx: RingRx<u32>,
        /// RP1's end of it.
        tx: shm::RingTx<u32>,
        header: Rc<Mapping>,
        /// The link page: status words and the rings' SRAM side.
        link: Rc<Mapping>,
        session: Rc<Session>,
        /// The other end of the irq ring's `rp1:irq` stand-in (`None` for a poll ring).
        _irq: UnixStream,
    }
    /// A published header and one depth-4 ring, irq or poll; both ends in this process.
    pub(crate) fn new_session() -> Rc<Session> {
        session_with_caps(proto::wake::LATCHED_WAKE).0
    }

    pub(crate) fn session_with_caps(caps: u32) -> (Rc<Session>, UnixStream) {
        session_with_digest(caps, &[0; 32])
    }

    pub(crate) fn session_with_digest(caps: u32, digest: &[u8; 32]) -> (Rc<Session>, UnixStream) {
        use proto::wake::{BootEpoch, mailbox};

        let (socket, peer) = UnixStream::pair().unwrap();
        socket.set_nonblocking(true).unwrap();
        peer.set_nonblocking(true).unwrap();
        let listener =
            notify::listener::Listener::enable(File::from(OwnedFd::from(socket))).unwrap();
        // Endpoints lock bytes of this file.
        let link = anon_with_file(LINK_PAGE, tempfile::tempfile().unwrap());
        link.write(mailbox::BOOT_EPOCH, 2);
        link.write(proto::status::EPOCH, 2);
        link.write(proto::status::ABI, proto::status::ABI_VALUE);
        link.write(proto::link::SHM_STATUS, proto::link::SHM_READY);
        let map = anon(4096);
        let init =
            unsafe { shm::HeaderInit::begin(map.ptr(), BootEpoch::new(2).unwrap()) }.unwrap();
        let scope = unsafe { init.publish(link.ptr(), &[], digest, 0, caps, || Ok(())) }.unwrap();
        link.write(proto::link::SHM_GENERATION, scope.generation());
        let header = unsafe { shm::Header::open(map.ptr(), digest, scope, caps) }.unwrap();
        let session = Rc::new(Session {
            header,
            wake: link_wake::WakeSession::new(Some(Rc::new(listener)), &link, scope, caps).unwrap(),
            _map: map,
            shm: Some(anon(0x1_0000 * 32)),
            link,
        });
        (session, peer)
    }

    fn rig(irq: bool) -> Rig {
        let (session, peer) = session_with_caps(proto::wake::LATCHED_WAKE);
        let header = session._map.clone();
        let link = session.link.clone();
        let data = anon(4096);
        let (len, ctrl) = (shm::ring_body_size(4, 4).unwrap(), unsafe {
            link.ptr().add(UP_SRAM)
        });
        let ow = shm::Overflow::Reject;
        let inner = unsafe { shm::RingRx::attach(data.ptr(), len, ctrl, 128, 4, ow) };
        let tx = unsafe { shm::RingTx::attach(data.ptr(), len, ctrl, 128, 4, ow) };
        let ticket = irq.then(|| {
            link_wake::ring_waiter(&session, unsafe { shm::wake::Words::rx(data.ptr(), ctrl) })
                .unwrap()
        });
        let rx = RingRx {
            inner: inner.unwrap(),
            ticket,
            credit: None,
            ctrl_offset: UP_SRAM,
            core: 1,
            spin: Duration::ZERO,
            stats: WaitStats::default(),
            _map: data,
            session: session.clone(),
        };
        Rig {
            rx,
            tx: tx.unwrap(),
            header,
            link,
            session,
            _irq: peer,
        }
    }

    /// RP1's end of a depth-4 Linux -> RP1 ring on the rig's link page, and the ring's DDR
    /// side.
    fn down(r: &Rig) -> (shm::RingRx<u32>, Rc<Mapping>) {
        let ddr = anon(4096);
        let sram = unsafe { r.link.ptr().add(DOWN_SRAM) };
        let len = shm::ring_body_size(4, 4).unwrap();
        let ow = shm::Overflow::Reject;
        let rp1 = unsafe { shm::RingRx::attach(sram, len, ddr.ptr(), 128, 4, ow) }.unwrap();
        (rp1, ddr)
    }
    /// Linux's end of [`down`]'s ring, with proc1's doorbell 27 on `page` (`None`: a poll
    /// ring).
    fn writer(r: &Rig, ddr: &Rc<Mapping>, page: Option<&Rc<Mapping>>) -> RingTx<u32> {
        writer_with(r, ddr, page, |_| {})
    }
    /// [`writer`] with the note's bytes edited first (the CRC is made valid again).
    fn writer_with(
        r: &Rig,
        ddr: &Rc<Mapping>,
        page: Option<&Rc<Mapping>>,
        edit: impl FnOnce(&mut Vec<u8>),
    ) -> RingTx<u32> {
        let mut bytes = note(
            [None, Some(27)],
            &[("aux", 2, false), ("down", 2, page.is_some())],
        );
        edit(&mut bytes);
        let crc = proto::note::crc32(&bytes[32..]);
        bytes[20..24].copy_from_slice(&crc.to_le_bytes());
        let fw = firmware(bytes, Some(r.session.clone()));
        let region = fw.ring::<u32>("down", ShmKind::RingToRp1).unwrap();
        let attach = || {
            fw.attach_tx(region, ddr.clone(), r.session.clone(), false, false)
                .unwrap()
        };
        match page {
            Some(page) => notify::fake_doorbell::with_page(page.clone(), attach),
            None => attach(),
        }
    }

    /// A valid note with an SHM area, a LINK record (doorbells as given) and these regions,
    /// each a Linux -> RP1 ring of four `u32` on `core` (1 = proc0, 2 = proc1). A name ending in
    /// `-up` makes a ring the other way, one starting with `block` a block that Linux writes.
    pub(crate) fn note(doorbells: [Option<u8>; 2], rings: &[(&str, u8, bool)]) -> Vec<u8> {
        named_note(doorbells, rings, &[], 4)
    }

    pub(crate) fn named_note(
        doorbells: [Option<u8>; 2],
        rings: &[(&str, u8, bool)],
        rpcs: &[&str],
        depth: u32,
    ) -> Vec<u8> {
        build_note(Some(doorbells), rings, rpcs, depth)
    }

    /// A valid note without a LINK record (and so without shared memory).
    pub(crate) fn note_without_link() -> Vec<u8> {
        build_note(None, &[], &[], 4)
    }

    fn build_note(
        doorbells: Option<[Option<u8>; 2]>,
        rings: &[(&str, u8, bool)],
        rpcs: &[&str],
        depth: u32,
    ) -> Vec<u8> {
        use proto::note::{self, LinkCoreV2, LinkV2};
        let mut records = Vec::new();
        let mut record = |kind: u16, flags: u16, value: &[u8]| {
            records.extend(kind.to_le_bytes());
            records.extend(flags.to_le_bytes());
            records.extend((value.len() as u32).to_le_bytes());
            records.extend(value);
            records.resize(records.len().next_multiple_of(4), 0);
        };
        record(
            note::FIRMWARE,
            1,
            &[[1, b'f', 1, b'v'].as_slice(), &[0; 52]].concat(),
        );
        record(note::ENTRY, 1, &[0; 20]);
        record(note::OWNERSHIP, 1, &[0; 4]);
        record(note::CLOCK, 1, &[1, 0, 0, 0, 0]);
        record(note::BOOT, 1, &[0; 65]);
        record(
            note::PLATFORM,
            0,
            &note::Platform {
                scmi_core: 0,
                scmi_priority: 6,
                wait_alarm: [None; 2],
            }
            .encode(),
        );
        record(
            note::SAFETY,
            0,
            &note::SafetyRecord { outputs: false }.encode(),
        );
        record(note::LAB, 0, &note::Lab.encode());
        let body = shm::ring_body_size(4, depth as usize).unwrap() as u16;
        let block = |name: &str| name.starts_with("block");
        let last = rings.iter().rposition(|(name, ..)| !block(name));
        let area = ShmArea {
            size: (0x1_0000 * (rings.len() as u32 + 1)).next_multiple_of(0x10_0000),
            handoff: proto::HANDOFF,
            sram_end: last.map_or(0x200, |i| {
                let up = rings[i].0.ends_with("-up");
                0x200 + 0x100 * i as u16 + if up { 128 } else { body }
            }),
            phys: proto::SHM_PHYS,
        };
        record(SHM_AREA, 1, &area.encode());
        let mut cores = doorbells.unwrap_or_default().map(|doorbell| LinkCoreV2 {
            route: doorbell.map_or(note::Route::None, |bit| note::Route::IoBank0 { bit }),
            ..LinkCoreV2::default()
        });
        if !rings.is_empty() {
            let owner = rings
                .iter()
                .find(|(name, _, irq)| *irq && name.ends_with("-up"))
                .map_or(0, |(_, core, _)| core - 1);
            cores[usize::from(owner)].host_irq_vector = Some(proto::irq::VECTOR as u8);
            let wake = note::LinkWake {
                owner,
                startup_doorbell: None,
                required_caps: proto::wake::LATCHED_WAKE,
                offered_caps: proto::wake::LATCHED_WAKE,
            };
            record(note::LINK_WAKE, 1, &wake.encode());
        }
        if doorbells.is_some() {
            record(note::LINK, 0, &LinkV2 { cores }.encode());
        }

        for (i, &(name, core, irq)) in rings.iter().enumerate() {
            let up = name.ends_with("-up");
            let direction = if up { 1 } else { 2 };
            let mut v = vec![1, direction, core, irq.into(), 1, 0, 1, 1];
            v.extend((65536 * (i as u32 + 1)).to_le_bytes());
            v.extend(65536u32.to_le_bytes());
            v.extend((0x200 + 0x100 * i as u16).to_le_bytes());
            v.extend((if up { 128 } else { body }).to_le_bytes());
            v.extend(4u32.to_le_bytes());
            v.extend(depth.to_le_bytes());
            v.extend(<u32 as Message>::TYPE_ID.to_le_bytes());
            v.extend([0; 8]);
            v.extend([&[name.len() as u8], name.as_bytes(), &[3], b"u32"].concat());
            if block(name) {
                v[..8].copy_from_slice(&[3, 0, core, 0, 1, 2, 1, 1]);
                // No link-page part and no depth.
                v[16..20].fill(0);
                v[24..28].fill(0);
            }
            record(SHM_REGION, 1, &v);
        }
        for name in rpcs {
            record(
                note::RPC,
                0,
                &[&[name.len() as u8], name.as_bytes()][..].concat(),
            );
        }
        let mut bytes = proto::note::MAGIC.to_vec();
        bytes.extend(note::VERSION.to_le_bytes());
        bytes.extend(32u16.to_le_bytes());
        bytes.extend(((32 + records.len()) as u32).to_le_bytes());
        bytes.extend(0u32.to_le_bytes());
        bytes.extend(proto::note::crc32(&records).to_le_bytes());
        bytes.extend(1u32.to_le_bytes());
        bytes.extend(0u32.to_le_bytes());
        bytes.extend(records);
        Note::parse(&bytes).expect("fixture note");
        bytes
    }

    /// A [`Firmware`] over `note` and an anonymous link page, with this session.
    pub(crate) fn firmware(note: Vec<u8>, session: Option<Rc<Session>>) -> Firmware {
        let link = session
            .as_ref()
            .map_or_else(|| anon(LINK_PAGE), |session| session.link.clone());
        let parsed = Note::parse(&note).unwrap();
        let index = NoteIndex::from_parsed(&note, parsed).unwrap();
        let area = ShmArea::parse(parsed.get(SHM_AREA).unwrap().value);
        Firmware {
            monitor: Monitor::from_heartbeats(link.clone(), index.heartbeat_ms.unwrap()),
            area: area.unwrap(),
            note,
            index,
            link,
            session: RefCell::new(session),
            profile: None,
        }
    }

    /// RP1 can start shared memory again between the session check of an open and its lock. The
    /// open then reports it before it uses the endpoint.
    #[test]
    fn an_open_checks_the_link_generation_again_under_its_lock() {
        use proto::link::SHM_GENERATION;
        for (block, changed) in [(false, false), (false, true), (true, false), (true, true)] {
            let session = new_session();
            let link = session.link.clone();
            let name = if block { "block" } else { "down" };
            let fw = firmware(note([None; 2], &[(name, 1, false)]), Some(session));
            shm::take_store_count();
            if changed {
                TEST_LOCKED.replace(Some(Box::new(move || {
                    trace::paused(|| link.write(SHM_GENERATION, 4));
                })));
            }
            trace::start(None);
            let opened = if block {
                fw.block::<u32>(name).map(drop)
            } else {
                fw.ring_tx::<u32>(name).map(drop)
            };
            let log = trace::stop();
            assert!(log.iter().all(|&(_, op, _)| op == trace::Op::Read));
            if changed {
                assert!(matches!(opened, Err(Error::PeerDown(PeerDown::Restarted))));
                assert_eq!(log.last().unwrap().2, SHM_GENERATION);
                assert_eq!(shm::take_store_count(), 0);
            } else {
                opened.unwrap();
                // A block open stores nothing, a ring only its slots.
                assert_eq!(shm::take_store_count(), if block { 0 } else { 4 });
            }
        }
    }

    #[test]
    fn unknown_routes_refuse_tx_and_credit_before_attach_stores() {
        let mut bytes = note(
            [Some(27), None],
            &[("down", 1, true), ("return-up", 1, true)],
        );
        let parsed = Note::parse(&bytes).unwrap();
        let offset =
            |kind| parsed.get(kind).unwrap().value.as_ptr() as usize - bytes.as_ptr() as usize;
        let (link, wake) = (offset(LINK), offset(proto::note::LINK_WAKE));
        let caps = proto::wake::LATCHED_WAKE | proto::wake::CREDIT_WAKE;
        bytes[link + 7] = 2;
        bytes[wake + 12..wake + 16].copy_from_slice(&caps.to_le_bytes());
        let crc = proto::note::crc32(&bytes[32..]);
        bytes[20..24].copy_from_slice(&crc.to_le_bytes());
        let (session, _peer) = session_with_caps(caps);
        let fw = firmware(bytes, Some(session.clone()));
        let tx = fw.region::<u32>("down").unwrap();
        let rx = fw.region::<u32>("return-up").unwrap();
        let map = anon(65536);
        let irq = crate::live::tests::listener_spy();
        shm::take_store_count();
        trace::start(None);
        assert!(matches!(
            fw.attach_tx::<u32>(tx, map.clone(), session.clone(), false, false),
            Err(Error::Unsupported)
        ));
        assert!(matches!(
            fw.attach_rx::<u32>(rx, map, session, false),
            Err(Error::Unsupported)
        ));
        crate::live::tests::no_effects(&irq);
    }

    #[test]
    fn rings_refuse_channel_halves_by_name() {
        let r = rig(false);
        let fw = firmware(
            note([None; 2], &[("x", 2, false), ("x-dn", 2, false)]),
            Some(r.session.clone()),
        );
        // `x-dn` is in the note, yet only a channel or rpc may open it.
        assert!(matches!(
            fw.ring_tx::<u32>("x-dn"),
            Err(Error::NoSuchEndpoint)
        ));
        assert!(matches!(
            fw.ring_rx::<u32>("x-dn"),
            Err(Error::NoSuchEndpoint)
        ));
        assert!(matches!(fw.ring_tx::<u32>("y"), Err(Error::NoSuchEndpoint)));
        fw.ring_tx::<u32>("x").unwrap();
        assert!(matches!(fw.ring_rx::<u32>("x"), Err(Error::WrongEndpoint)));
    }

    /// Two clients cannot write one ring: endpoint `i` is byte `16 + i` of the link node, and
    /// every open takes it through a file of its own.
    #[test]
    fn an_endpoint_has_one_owner() {
        let session = new_session();
        let note = note(
            [None; 2],
            &[("a", 2, false), ("b", 2, false), ("block", 2, false)],
        );
        let [first, second] = [(); 2].map(|()| firmware(note.clone(), Some(session.clone())));
        let free = |byte| link_wake::owner::hold(&session.link, byte).is_ok();
        shm::take_store_count();
        let a = first.ring_tx::<u32>("a").unwrap();
        assert_eq!(shm::take_store_count(), 4);
        for fw in [&first, &second] {
            assert!(matches!(fw.ring_tx::<u32>("a"), Err(Error::Busy)));
        }
        assert_eq!(shm::take_store_count(), 0);
        assert_eq!([15, 16, 17, 18].map(free), [true, false, true, true]);
        // Other endpoints open, and an open takes no byte below its own.
        let b = second.ring_tx::<u32>("b").unwrap();
        let block = second.block::<u32>("block").unwrap();
        assert!(matches!(first.block::<u32>("block"), Err(Error::Busy)));
        assert_eq!(
            [1, 2, 3, 15, 16, 17, 18, 19].map(free),
            [true, true, true, true, false, false, false, true]
        );
        drop(a);
        let a = second.ring_tx::<u32>("a").unwrap();
        drop((a, b, block));
        assert_eq!([16, 17, 18].map(free), [true; 3]);
        // The words of the bytes stay reserved.
        for byte in 16..48 {
            assert_eq!(session.link.read(proto::wake::owner::offset(byte)), 0);
        }
    }

    /// The kernel releases the lock of a client that was killed.
    #[test]
    fn a_killed_owner_releases_its_endpoint() {
        use std::os::fd::RawFd;
        let session = new_session();
        let fw = firmware(note([None; 2], &[("a", 2, false)]), Some(session.clone()));
        let path = format!("/proc/self/fd/{}", session.link._file.as_raw_fd());
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        let mut pipe: [RawFd; 2] = [0; 2];
        assert_eq!(
            unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        let child = unsafe { libc::fork() };
        if child == 0 {
            // Only calls that a child of a threaded process may make.
            let mut range: libc::flock = unsafe { std::mem::zeroed() };
            range.l_type = libc::F_WRLCK as _;
            range.l_whence = libc::SEEK_SET as _;
            range.l_start = 16;
            range.l_len = 1;
            unsafe {
                let ok = libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &range) == 0;
                libc::write(pipe[1], [u8::from(ok)].as_ptr().cast(), 1);
                loop {
                    libc::pause();
                }
            }
        }
        assert!(child > 0);
        // The child's copy is then the only one of this open file.
        drop(file);
        let mut locked = [0u8];
        assert_eq!(
            unsafe { libc::read(pipe[0], locked.as_mut_ptr().cast(), 1) },
            1
        );
        let held = fw.ring_tx::<u32>("a").map(drop);
        unsafe {
            libc::kill(child, libc::SIGKILL);
            libc::waitpid(child, std::ptr::null_mut(), 0);
            libc::close(pipe[0]);
            libc::close(pipe[1]);
        }
        assert_eq!(locked, [1]);
        assert!(matches!(held, Err(Error::Busy)));
        // Another test may be between `fork` and `exec` with a copy of the file.
        let end = Instant::now() + Duration::from_secs(5);
        let opened = loop {
            match fw.ring_tx::<u32>("a") {
                Err(Error::Busy) if Instant::now() < end => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                result => break result,
            }
        };
        opened.unwrap();
    }

    /// Each endpoint sees exactly its region of `rp1:shm`, also the last of 32, and its lock byte
    /// is its place in the note.
    #[test]
    fn regions_are_parts_of_one_mapping() {
        for count in [0usize, 1, 2, 32] {
            let names: Vec<_> = (0..count).map(|i| format!("block{i}")).collect();
            let rings: Vec<_> = names.iter().map(|n| (n.as_str(), 1, false)).collect();
            let bytes = note([None; 2], &rings);
            let window = Note::parse(&bytes).unwrap().shm_window();
            let length = 0x1_0000 * count;
            let expected = (count != 0).then_some((proto::SHM_PHYS + 0x1_0000, length as u32));
            assert_eq!(window, expected);
            let session = new_session();
            let fw = firmware(bytes, Some(session.clone()));
            let whole = session.shm.as_ref().unwrap();
            let maps: Vec<_> = names
                .iter()
                .map(|name| fw.map(&session, &fw.region::<u32>(name).unwrap()).unwrap())
                .collect();
            for (i, map) in maps.iter().enumerate() {
                assert_eq!(map.ptr() as usize, whole.ptr() as usize + 0x1_0000 * i);
                assert_eq!(map.len, 0x1_0000);
                // The rest of the region is padding of its block.
                map.write(map.len - 4, i as u32 + 1);
                assert_eq!(whole.read(0x1_0000 * (i + 1) - 4), i as u32 + 1);
                let byte = 16 + i;
                assert!(matches!(
                    link_wake::owner::hold(&session.link, byte),
                    Err(Error::Busy)
                ));
            }
            assert!(link_wake::owner::hold(&session.link, 16 + count).is_ok());
        }
    }

    #[test]
    fn a_region_reaches_neither_its_neighbour_nor_past_the_mapping() {
        let whole = anon(0x3_0000);
        let part = |offset, len| Mapping::part(&whole, offset, len, tempfile::tempfile().unwrap());
        let middle = part(0x1_0000, 0x1_0000).unwrap();
        for offset in [0x1_0000, 0x1_0000 - 2] {
            let read = std::panic::AssertUnwindSafe(|| middle.read(offset));
            assert!(std::panic::catch_unwind(read).is_err(), "{offset:#x}");
        }
        assert!(part(0x2_0000, 0x1_0000).is_ok());
        for (offset, len) in [(0x2_0000, 0x1_0004), (0x3_0000, 4), (usize::MAX - 3, 8)] {
            assert!(part(offset, len).is_err());
        }
        // The part keeps the pages mapped, and closing it does not unmap them.
        let base = whole.ptr();
        drop(whole);
        middle.write(0, 7);
        let other = middle.whole.clone().unwrap();
        drop(middle);
        assert_eq!((other.ptr(), other.read(0x1_0000)), (base, 7));
    }

    /// A node of `rp1:shm` may be longer than this client's regions. The address is exact, and
    /// every other node has its exact length.
    #[test]
    fn only_the_shared_memory_node_may_be_longer() {
        let sys = tempfile::tempdir().unwrap();
        let map = sys.path().join("maps/map0");
        fs::create_dir_all(&map).unwrap();
        let check = |name: &str, addr: u64, size: usize| {
            for (field, value) in [("addr", addr), ("size", size as u64), ("offset", 0)] {
                fs::write(map.join(field), format!("{value:#x}\n")).unwrap();
            }
            check_mapping(sys.path(), name, 0x2201_0000, 0x2_0000).is_ok()
        };
        for (addr, size, shm, other) in [
            (0x2201_0000, 0x2_0000, true, true),
            (0x2201_0000, 0x3_0000, true, false),
            (0x2201_0000, 0x1_0000, false, false),
            (0x2200_0000, 0x3_0000, false, false),
            (0x2202_0000, 0x2_0000, false, false),
        ] {
            assert_eq!(check("rp1:shm", addr, size), shm, "{addr:#x}+{size:#x}");
            assert_eq!(
                check("rp1:header", addr, size),
                other,
                "{addr:#x}+{size:#x}"
            );
        }
    }

    #[test]
    fn wait_ready_reports_no_shared_memory_for_current_note() {
        let fw = firmware(note([None; 2], &[]), None);
        let error = fw.wait_ready(Duration::ZERO).unwrap_err();
        assert!(matches!(error, Error::NoSharedMemory));
        assert_eq!(error.to_string(), "firmware declares no shared memory");
        assert_eq!(fw.link.read(proto::link::SHM_REQUEST), 0);
    }

    /// A deadline the waits in these tests must never reach.
    const LONG: Duration = Duration::from_secs(60);

    #[test]
    fn spin_stops_at_the_deadline() {
        let mut r = rig(false);
        r.rx.set_spin(Duration::from_secs(60));
        let t = Instant::now();
        assert!(matches!(
            r.rx.wait(Duration::from_millis(1)),
            Err(Error::Timeout)
        ));
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        // Zero timeout: no spin, no sleep.
        assert!(matches!(r.rx.wait(Duration::ZERO), Err(Error::Timeout)));
        assert_eq!(r.rx.wait_stats().sleeps, 0);
    }

    /// A publisher can only say Restarted, also when its BAR2 sequence readback came back all
    /// ones; the link page tells a lost link apart, as for every other BAR2 read.
    #[test]
    fn a_publisher_failure_on_a_lost_link_is_link_down() {
        let r = rig(false);
        let ddr = anon(4096);
        let words = || unsafe { shm::wake::Words::rx(ddr.ptr(), r.link.ptr().add(DOWN_SRAM)) };
        let mut waiter = link_wake::ring_waiter(&r.session, words()).unwrap();
        waiter.arm().unwrap();
        let publisher = || link_wake::RingPublisher::new(&r.session, words(), DOWN_SRAM).unwrap();
        let (mut restarted, mut lost) = (publisher(), publisher());
        r.header.write(12, 1); // RP1 re-initializes the region
        assert!(matches!(
            restarted.publish(&r.link),
            Err(Error::PeerDown(PeerDown::Restarted))
        ));
        r.link.write(proto::link::SHM_STATUS, u32::MAX);
        assert!(matches!(
            lost.publish(&r.link),
            Err(Error::PeerDown(PeerDown::LinkDown))
        ));
    }

    #[test]
    fn wait_checks_the_session_before_spinning() {
        let mut r = rig(false);
        r.rx.set_spin(Duration::from_secs(60));
        r.header.write(12, 1); // RP1 re-initializes the region
        let t = Instant::now();
        let e = r.rx.recv(LONG).unwrap_err();
        assert!(matches!(e, Error::PeerDown(PeerDown::Restarted)), "{e:?}");
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn spinning_poll_wait_reports_a_stopped_peer_with_data_ready() {
        let mut r = rig(false);
        r.rx.set_spin(LONG);
        r.tx.push(&42).unwrap();
        let block = proto::status::BLOCKS[1];
        r.link.write(block + proto::status::REASON, 7);
        r.link
            .write(block + proto::status::STATE, CoreState::Stopped.word());

        let error = r.rx.wait(LONG).unwrap_err();
        assert!(matches!(
            error,
            Error::PeerDown(PeerDown::Terminal {
                core: 1,
                state: CoreState::Stopped,
                reason: 7
            })
        ));
    }

    #[test]
    fn spinning_poll_wait_reports_a_peer_that_stops_with_an_empty_ring() {
        let mut r = rig(false);
        r.rx.set_spin(Duration::from_secs(3));
        // Two session checks in try_recv, one at the start of the spin; stop in the next one.
        let mut checks = 0;
        trace::start(Some(Box::new(move |(_, op, offset)| {
            if (op, offset) == (trace::Op::Read, proto::link::SHM_STATUS) {
                checks += 1;
                if checks == 4 {
                    r.link.write(
                        proto::status::BLOCKS[1] + proto::status::STATE,
                        CoreState::Stopped.word(),
                    );
                }
            }
        })));
        let t = Instant::now();
        let result = r.rx.recv(LONG);
        let elapsed = t.elapsed();
        trace::stop();
        assert!(
            matches!(
                result,
                Err(Error::PeerDown(PeerDown::Terminal {
                    core: 1,
                    state: CoreState::Stopped,
                    ..
                }))
            ),
            "{result:?}"
        );
        assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
        assert_eq!(r.rx.wait_stats().sleeps, 0);
    }

    #[test]
    fn recv_after_terminal_delivers_the_last_message() {
        for (irq, spin) in [
            (false, Duration::ZERO),
            (true, Duration::ZERO),
            (false, LONG),
        ] {
            let mut r = rig(irq);
            r.rx.set_spin(spin);
            // Publish and stop during try_recv's second session check, after the empty pop.
            let mut checks = 0;
            trace::start(Some(Box::new(move |(_, op, offset)| {
                if (op, offset) == (trace::Op::Read, proto::link::SHM_STATUS) {
                    checks += 1;
                    if checks == 2 {
                        r.tx.push(&42).unwrap();
                        r.link.write(
                            proto::status::BLOCKS[1] + proto::status::STATE,
                            CoreState::Stopped.word(),
                        );
                    }
                }
            })));
            let result = r.rx.recv(LONG);
            trace::stop();
            assert!(
                matches!(
                    result,
                    Err(Error::PeerDown(PeerDown::Terminal { core: 1, .. }))
                ),
                "irq={irq} spin={spin:?} {result:?}"
            );
            assert_eq!(r.rx.recv(Duration::ZERO).unwrap(), 42);
        }
    }

    #[test]
    fn recv_keeps_its_deadline() {
        for irq in [true, false] {
            let mut r = rig(irq);
            let timeout = Duration::from_millis(30);
            let t = Instant::now();
            assert!(matches!(r.rx.recv(timeout), Err(Error::Timeout)));
            let elapsed = t.elapsed();
            // Preserve the elapsed deadline bound for both notification modes.
            assert!(
                elapsed >= timeout && elapsed < timeout + Duration::from_millis(50),
                "irq={irq} {elapsed:?}"
            );
            let s = r.rx.wait_stats();
            assert!(s.sleeps > 0 && s.late == 0, "{s:?}");
            if irq {
                assert_eq!((s.rechecks, s.deadline_checks), (0, 1));
            } else {
                assert_eq!(s.rechecks, s.sleeps);
            }
            r.tx.push(&5).unwrap();
            let mut out = [0; 4];
            assert_eq!(r.rx.recv_into(&mut out, timeout).unwrap(), 1);
            assert_eq!(out[0], 5);
            // Zero timeout: no sleep.
            assert!(matches!(r.rx.recv(Duration::ZERO), Err(Error::Timeout)));
            assert_eq!(r.rx.wait_stats(), s);
        }
    }

    #[test]
    fn a_wait_ends_when_the_serving_core_is_down() {
        let mut r = rig(true);
        let block = proto::status::BLOCKS[1];
        r.link
            .write(block + proto::status::STATE, CoreState::Running.word());
        assert!(matches!(
            r.rx.recv(Duration::from_millis(1)),
            Err(Error::Timeout)
        ));
        r.link.write(block + proto::status::REASON, 7);
        r.link
            .write(block + proto::status::STATE, CoreState::Panicked.word());
        let t = Instant::now();
        let e = r.rx.recv(LONG).unwrap_err();
        assert!(t.elapsed() < Duration::from_secs(5));
        assert!(
            matches!(
                e,
                Error::PeerDown(PeerDown::Terminal {
                    core: 1,
                    state: CoreState::Panicked,
                    reason: 7
                })
            ),
            "{e:?}"
        );
        // Messages already there are still received.
        r.tx.push(&1).unwrap();
        assert_eq!(r.rx.recv(LONG).unwrap(), 1);
        let fw = firmware(note([None; 2], &[]), Some(r.session.clone()));
        let e = fw.wait_any(&mut [&mut r.rx], LONG).unwrap_err();
        assert!(
            matches!(e, Error::PeerDown(PeerDown::Terminal { core: 1, .. })),
            "{e:?}"
        );
        // BAR2 reads after the PCIe link went down.
        r.link.write(block + proto::status::STATE, u32::MAX);
        assert!(matches!(
            r.rx.recv(LONG),
            Err(Error::PeerDown(PeerDown::LinkDown))
        ));
    }

    /// proc1's `PROCn_INTF` SET alias in `rp1:doorbell`: the address the raw GPIO27 doorbell
    /// uses (HW).
    const PROC1_BELL: usize = 0x2114;
    /// Whether the doorbell was rung since the last call.
    pub(crate) fn rung(page: &Mapping) -> bool {
        let value = page.read(PROC1_BELL);
        page.write(PROC1_BELL, 0);
        assert!(value == 0 || value == 1 << 27, "{value:#x}");
        value != 0
    }

    #[test]
    fn send_rings_once_for_an_armed_reader() {
        let r = rig(false);
        let page = anon(0x4000);
        let (mut rp1, ddr) = down(&r);
        let mut tx = writer(&r, &ddr, Some(&page));
        // The reader is awake (even counter): neither the opening notify nor a send rings.
        assert!(!rung(&page));
        tx.send(&1).unwrap();
        assert!(!rung(&page));
        assert_eq!(rp1.pop().unwrap(), Some(1));
        // An arm is notified once until the reader advances it.
        ddr.write(shm::wake::RX_WAIT, 1);
        tx.send(&2).unwrap();
        assert!(rung(&page));
        assert_eq!(tx.send_slice(&[3, 4]).unwrap(), 2);
        assert!(!rung(&page));
        // Awake again: no ring.
        ddr.write(shm::wake::RX_WAIT, 2);
        tx.send(&5).unwrap();
        assert!(!rung(&page));
        // A poll ring never rings, also while its reader sleeps.
        let r = rig(false);
        let (_, ddr) = down(&r);
        let mut tx = writer(&r, &ddr, None);
        ddr.write(shm::wake::RX_WAIT, 1);
        tx.send(&6).unwrap();
        assert!(!rung(&page));
    }

    #[test]
    fn free_reads_the_tail_now_and_the_lab_control_still_rings() {
        let r = rig(false);
        let page = anon(0x4000);
        let (mut rp1, ddr) = down(&r);
        let mut tx = writer(&r, &ddr, Some(&page));
        assert_eq!(tx.free(), 4);
        tx.send(&1).unwrap();
        assert_eq!(tx.free(), 3);
        assert_eq!(rp1.pop().unwrap(), Some(1));
        assert_eq!(tx.free(), 4);
        // Without the readback an armed reader is still seen here (the readback matters
        // only for ordering on the bus).
        ddr.write(shm::wake::RX_WAIT, 1);
        tx.__send_without_readback(&2).unwrap();
        assert!(rung(&page));
        ddr.write(shm::wake::RX_WAIT, 2);
        tx.__send_without_readback(&3).unwrap();
        assert!(!rung(&page));
    }

    #[test]
    fn a_new_writer_rings_once_for_a_reader_already_asleep() {
        let r = rig(false);
        let page = anon(0x4000);
        let (mut rp1, ddr) = down(&r);
        // The reader sleeps; a previous writer published and ended before it rang.
        ddr.write(shm::wake::RX_WAIT, 1);
        let mut inner = unsafe {
            shm::RingTx::<u32>::attach(
                r.link.ptr().add(DOWN_SRAM),
                shm::ring_body_size(4, 4).unwrap(),
                ddr.ptr(),
                128,
                4,
                shm::Overflow::Reject,
            )
        }
        .unwrap();
        inner.push(&1).unwrap();
        let _tx = writer(&r, &ddr, Some(&page));
        assert!(rung(&page));
        // Reader awake when the next writer opens: no ring.
        assert_eq!(rp1.pop().unwrap(), Some(1));
        assert_eq!(rp1.pop().unwrap(), None);
        ddr.write(shm::wake::RX_WAIT, 2);
        let _tx = writer(&r, &ddr, Some(&page));
        assert!(!rung(&page));
    }

    /// A writer that ended between its seq commit and its doorbell, after the reader had
    /// already consumed the message and slept again under that ticket.
    #[test]
    fn a_new_writer_rings_for_a_spent_ticket_on_an_empty_ring() {
        use shm::wake::{RX_ACK, RX_SEQ, RX_WAIT};
        let r = rig(false);
        let page = anon(0x4000);
        let (mut rp1, ddr) = down(&r);
        let mut tx = writer(&r, &ddr, Some(&page));
        let words = unsafe { shm::wake::Words::rx(r.link.ptr().add(DOWN_SRAM), ddr.ptr()) };
        let mut reader = link_wake::ring_waiter(&r.session, words).unwrap();

        tx.__push_without_wake(&1).unwrap();
        assert_eq!(rp1.pop().unwrap(), Some(1));
        reader.arm().unwrap();
        assert_eq!(rp1.available(), 0);
        assert!(tx.publisher.as_mut().unwrap().publish(&r.link).unwrap());
        drop(tx);
        assert!(!rung(&page));
        let arm = ddr.read(RX_WAIT);
        let seq = || r.link.read(DOWN_SRAM + RX_SEQ);
        assert_eq!(seq(), arm);

        let open_rings = || {
            let _tx = writer(&r, &ddr, Some(&page));
            rung(&page)
        };
        // Every open rings until the reader answers, with the seq left as it was.
        for _ in 0..2 {
            assert!(open_rings());
            assert_eq!(seq(), arm);
        }
        // The kick gets the reader a fresh ticket, which the next message spends.
        assert!(reader.rearm_if_spent().unwrap());
        assert_eq!(rp1.available(), 0);
        let mut tx = writer(&r, &ddr, Some(&page));
        assert!(!rung(&page));
        assert_eq!(seq(), arm);
        tx.send(&2).unwrap();
        assert!(rung(&page));
        drop(tx);

        // An acknowledged or canceled ticket needs no kick.
        assert!(reader.acknowledge().unwrap());
        assert_eq!(ddr.read(RX_ACK), ddr.read(RX_WAIT));
        assert_eq!(rp1.pop().unwrap(), Some(2));
        assert!(!open_rings());
        reader.cancel().unwrap();
        assert!(!open_rings());
    }

    /// A reader that ended between its credit seq commit and its doorbell, after the writer
    /// had already refilled the ring and slept under that ticket.
    #[test]
    fn a_new_reader_rings_for_a_spent_credit_ticket_on_a_full_ring() {
        use shm::wake::{CREDIT_SEQ, CREDIT_WAIT};
        let page = anon(0x4000);
        let (session, _peer) =
            session_with_caps(proto::wake::LATCHED_WAKE | proto::wake::CREDIT_WAKE);
        let fw = firmware(
            note([None, Some(27)], &[("back-up", 2, true)]),
            Some(session.clone()),
        );
        let link = session.link.clone();
        let region = || fw.region::<u32>("back-up").unwrap();
        let (ctrl, depth) = (region().sram_offset as usize, region().depth);
        let ddr = anon(65536);
        let open = || {
            notify::fake_doorbell::with_page(page.clone(), || {
                fw.attach_rx::<u32>(region(), ddr.clone(), session.clone(), false)
            })
            .unwrap()
        };
        let mut rx = open();
        let mut rp1 = unsafe {
            shm::RingTx::<u32>::attach(
                ddr.ptr(),
                shm::ring_body_size(4, depth as usize).unwrap(),
                link.ptr().add(ctrl),
                128,
                depth,
                shm::Overflow::Reject,
            )
        }
        .unwrap();
        let words = unsafe { shm::wake::Words::credit(ddr.ptr(), link.ptr().add(ctrl)) };
        let mut writer = link_wake::ring_waiter(&session, words).unwrap();

        for i in 0..depth {
            rp1.push(&i).unwrap();
        }
        assert_eq!(rx.inner.pop().unwrap(), Some(0));
        rp1.push(&depth).unwrap();
        writer.arm().unwrap();
        assert_eq!(rp1.free(), 0);
        let credit = rx.credit.as_mut().unwrap();
        assert!(rx.inner.publish_credit(credit.ticket()).unwrap());
        drop(rx);
        assert!(!rung(&page));
        let arm = ddr.read(CREDIT_WAIT);
        let seq = || link.read(ctrl + CREDIT_SEQ);
        assert_eq!(seq(), arm);

        let open_rings = || {
            let _rx = open();
            rung(&page)
        };
        // Every open rings until the writer answers, with the seq left as it was.
        for _ in 0..2 {
            assert!(open_rings());
            assert_eq!(seq(), arm);
        }
        // The kick gets the writer a fresh ticket. An open of the full ring leaves it for
        // the next pop.
        assert!(writer.rearm_if_spent().unwrap());
        assert_eq!(rp1.free(), 0);
        let mut rx = open();
        assert!(!rung(&page));
        assert_eq!(seq(), arm);
        assert_eq!(rx.try_recv().unwrap(), Some(1));
        assert!(rung(&page));
        drop(rx);

        // An acknowledged or canceled ticket needs no kick.
        assert!(writer.acknowledge().unwrap());
        assert!(!open_rings());
        writer.cancel().unwrap();
        assert!(!open_rings());
    }

    /// An overwrite reader a full 2^32 behind has the same low `tail` word as `head`: a new
    /// writer still sees retained data and rings the sleeping reader.
    #[test]
    fn a_new_writer_rings_for_an_overwrite_reader_a_full_lap_behind() {
        let r = rig(false);
        let page = anon(0x4000);
        let (_rp1, ddr) = down(&r);
        ddr.write(shm::wake::RX_WAIT, 1);
        // head (1, 0), tail (0, 0).
        r.link.write(DOWN_SRAM + shm::HEAD_HI, 1);
        let tx = writer_with(&r, &ddr, Some(&page), |bytes| overwrite(bytes));
        assert_eq!(tx.free(), 4);
        assert!(rung(&page));
    }

    /// The edit for [`writer_with`] that makes "down" an overwrite ring.
    fn overwrite(bytes: &mut [u8]) {
        let name = bytes
            .windows(7)
            .position(|w| w == b"\x04down\x03u")
            .unwrap();
        bytes[name - 44 + 6] = 2;
    }

    #[test]
    fn a_new_writer_rings_for_a_spent_ticket_on_an_empty_overwrite_ring() {
        use shm::wake::{RX_ACK, RX_SEQ, RX_WAIT};
        let r = rig(false);
        let page = anon(0x4000);
        let (_rp1, ddr) = down(&r);
        for (ack, rings) in [(3, true), (5, false)] {
            ddr.write(RX_WAIT, 5);
            ddr.write(RX_ACK, ack);
            r.link.write(DOWN_SRAM + RX_SEQ, 5);
            let tx = writer_with(&r, &ddr, Some(&page), |bytes| overwrite(bytes));
            assert!(tx.inner.all_consumed());
            assert_eq!(rung(&page), rings);
            assert_eq!(r.link.read(DOWN_SRAM + RX_SEQ), 5);
        }
    }

    /// The lab's empty publication spends an armed reader's ticket, so the data's own send
    /// finds no armed ticket and does not ring; both hooks report whether they rang.
    #[test]
    fn the_lab_wake_hooks_report_whether_they_rang() {
        let r = rig(false);
        let page = anon(0x4000);
        let (mut rp1, ddr) = down(&r);
        let mut tx = writer(&r, &ddr, Some(&page));
        ddr.write(shm::wake::RX_WAIT, 1);
        assert!(tx.__wake_without_data().unwrap());
        assert!(rung(&page));
        assert_eq!(rp1.pop().unwrap(), None);
        assert!(!tx.__send_reporting_wake(&1).unwrap());
        assert!(!rung(&page));
        ddr.write(shm::wake::RX_WAIT, 3);
        assert!(tx.__send_reporting_wake(&2).unwrap());
        assert!(rung(&page));
        // A polled ring has no publication to make.
        let r = rig(false);
        let (_, ddr) = down(&r);
        let mut tx = writer(&r, &ddr, None);
        assert!(matches!(tx.__wake_without_data(), Err(Error::Unsupported)));
    }

    /// The lab's early credit spends the writer's armed credit ticket while nothing was freed,
    /// so the next pop's credit finds it spent and does not ring.
    #[test]
    fn the_lab_credit_hooks_report_whether_they_rang() {
        let mut r = rig(false);
        let page = anon(0x4000);
        assert!(matches!(
            r.rx.__publish_credit_now(),
            Err(Error::Unsupported)
        ));
        let ddr = r.rx._map.clone();
        let words = unsafe { shm::wake::Words::credit(ddr.ptr(), r.link.ptr().add(UP_SRAM)) };
        let doorbell = Doorbell::new(page.clone(), 1, 27);
        r.rx.credit = Some(credit::Publisher::new(&r.session, words, doorbell).unwrap());
        r.tx.push(&1).unwrap();
        r.tx.push(&2).unwrap();
        ddr.write(shm::wake::CREDIT_WAIT, 1);
        assert!(r.rx.__publish_credit_now().unwrap());
        assert!(rung(&page));
        assert_eq!(
            r.rx.__try_recv_reporting_credit().unwrap(),
            (Some(1), false)
        );
        assert!(!rung(&page));
        ddr.write(shm::wake::CREDIT_WAIT, 3);
        assert_eq!(r.rx.__try_recv_reporting_credit().unwrap(), (Some(2), true));
        assert!(rung(&page));
    }

    /// The lab's dying writer: its message leaves the sleeping reader unrung, and the next
    /// writer rings for it at open.
    #[test]
    fn a_push_without_wake_is_rung_for_by_the_next_writer() {
        let r = rig(false);
        let page = anon(0x4000);
        let (_, ddr) = down(&r);
        let mut tx = writer(&r, &ddr, Some(&page));
        ddr.write(shm::wake::RX_WAIT, 1);
        tx.__push_without_wake(&1).unwrap();
        assert!(!rung(&page));
        drop(tx);
        let _tx = writer(&r, &ddr, Some(&page));
        assert!(rung(&page));
    }

    fn block_map(writer: Writer, seq: u32) -> Block<u32> {
        let map = anon(4096);
        map.write(0, seq);
        Block {
            inner: unsafe { shm::Block::attach(map.ptr(), map.len) }.unwrap(),
            writer,
            _map: map,
            session: new_session(),
        }
    }

    /// RP1 leaves a shared block odd when it fences it after a failed DMA; Linux must not
    /// reopen it on its own.
    #[test]
    fn a_shared_block_left_odd_by_the_peer_is_not_retaken() {
        let mut b = block_map(Writer::Both, 7);
        assert!(matches!(unsafe { b.begin_write() }, Err(Error::Busy)));
        assert_eq!(b.inner.sequence(), 7);
        unsafe { b.reclaim() }.unwrap();
        assert_eq!(b.inner.sequence() & 1, 0);
        unsafe { b.begin_write() }.unwrap().commit();
        // With no section open, reclaim does not write: RP1 may open one meanwhile.
        let mut even = block_map(Writer::Both, 6);
        unsafe { even.reclaim() }.unwrap();
        assert_eq!(even.inner.sequence(), 6);
    }

    /// A Linux writer killed inside a section leaves words of its value behind. Its successor
    /// must not publish them under a section that replaces only a part.
    #[test]
    fn a_partial_write_cannot_publish_the_words_of_a_dead_writer() {
        let dead = || {
            let mut b = block_map(Writer::Linux, 6);
            let mut section = unsafe { b.begin_write() }.unwrap();
            section.write_words(0, &[0xdead]).unwrap();
            std::mem::forget(section);
            assert_eq!(b.inner.sequence(), 7);
            b
        };
        let mut b = dead();
        assert!(matches!(unsafe { b.begin_write() }, Err(Error::Busy)));
        assert_eq!(b.inner.sequence(), 7);
        // The whole value repairs the block.
        b.write(&1).unwrap();
        assert_eq!((b.inner.sequence() & 1, b.read().unwrap()), (0, 1));
        unsafe { b.begin_write() }.unwrap().commit();
        // Reclaim closes the section and leaves the value as it is.
        let mut b = dead();
        unsafe { b.reclaim() }.unwrap();
        assert_eq!((b.inner.sequence(), b.read().unwrap()), (10, 0xdead));
        unsafe { b.begin_write() }.unwrap().commit();
    }

    #[test]
    fn header_and_session_errors_keep_their_cause() {
        use proto::{shm::HeaderError, wake::SessionError};
        for e in [
            HeaderError::Misaligned,
            HeaderError::NotPublished,
            HeaderError::Incompatible,
            HeaderError::OtherFirmware,
            HeaderError::Capabilities,
        ] {
            assert!(
                matches!(Error::from(e), Error::Header(h) if h == e),
                "{e:?}"
            );
        }
        assert!(matches!(
            Error::from(HeaderError::OtherSession),
            Error::PeerDown(PeerDown::Restarted)
        ));
        assert!(matches!(
            Error::from(SessionError::Exhausted),
            Error::Startup(proto::wake::StartupError::Initialization)
        ));
    }

    #[test]
    fn write_authority_follows_the_declared_writer() {
        let mut rp1 = block_map(Writer::Rp1, 6);
        assert!(matches!(rp1.write(&1), Err(Error::ReadOnly)));
        assert!(matches!(unsafe { rp1.begin_write() }, Err(Error::ReadOnly)));
        assert!(matches!(unsafe { rp1.reclaim() }, Err(Error::ReadOnly)));
        let mut both = block_map(Writer::Both, 6);
        assert!(matches!(both.write(&1), Err(Error::SharedBlock)));
        assert_eq!(both.inner.sequence(), 6);
        block_map(Writer::Linux, 6).write(&1).unwrap();
    }
}
