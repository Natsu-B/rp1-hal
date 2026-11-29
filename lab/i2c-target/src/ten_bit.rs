//! Exercise the target's ten-bit address via the fixture controller's DW registers.

use super::*;
use rp1_hal::i2c::Address10;

const ADDRESS: u16 = 0x32d;
const PAYLOAD: u8 = 0xa7;
const MASTER_10: u32 = 1 << 4;
const TAR_10: u32 = 1 << 12;
const TARGET_10: u32 = 1 << 3;

#[unsafe(link_section = ".shared")]
static CONTROLLER_SUPPORT: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static TARGET_SUPPORT: AtomicU32 = AtomicU32::new(0);

struct Dw<const N: u8>;
impl<const N: u8> Dw<N> {
    fn register(offset: usize) -> *mut u32 {
        (0x4007_0000 + N as usize * 0x4000 + offset) as *mut u32
    }

    fn read(offset: usize) -> u32 {
        // The declared instance is allocated to this core.
        unsafe { Self::register(offset).read_volatile() }
    }

    fn write(offset: usize, value: u32) {
        unsafe { Self::register(offset).write_volatile(value) }
    }

    fn address(address: u16, con: u32) -> bool {
        Self::write(0x00, con | MASTER_10);
        Self::write(0x04, TAR_10 | u32::from(address));
        Self::read(0x00) & MASTER_10 != 0 || Self::read(0x04) & TAR_10 != 0
    }

    fn probe(address: u16, con: u32) -> bool {
        const ABORT: u32 = 1 << 6;
        const STOP: u32 = 1 << 9;
        assert!(Self::address(address, con));
        Self::read(0x40);
        Self::write(0x6c, 1);
        Self::write(0x10, STOP | u32::from(PAYLOAD));

        let start = now();
        let raw = loop {
            assert!(now().wrapping_sub(start) < TRANSFER_US);
            let raw = Self::read(0x34);
            if raw & (STOP | ABORT) != 0 {
                break raw;
            }
        };
        let ack = raw & ABORT == 0;
        if !ack {
            // The second address byte is the only differing byte.
            assert_eq!(Self::read(0x80) & 7, 1 << 2);
        }
        Self::write(0x6c, 0);
        while Self::read(0x9c) & 1 != 0 {
            assert!(now().wrapping_sub(start) < TRANSFER_US);
        }
        Self::read(0x40);
        ack
    }
}

fn both_supported() -> bool {
    CONTROLLER_SUPPORT.load(Relaxed) == 1 && TARGET_SUPPORT.load(Relaxed) == 1
}

pub(super) fn run<const N: u8, const SDA: u8, const SCL: u8, const CORE: u8>(
    parts: Wired<N, SDA, SCL, CORE>,
    clocks: &Clocks,
    sync: &mut Sync,
    phase: u32,
    controller: bool,
) -> Wired<N, SDA, SCL, CORE>
where
    Pin<SDA>: Sda<N>,
    Pin<SCL>: Scl<N>,
{
    let controller_instance = if controller { N } else { 5 - N };
    let parts = if controller {
        let bus = parts
            .init(clocks, Speed::Standard)
            .map_err(|e| *e.error())
            .unwrap();
        let con = Dw::<N>::read(0x00);
        let supported = Dw::<N>::address(ADDRESS, con);
        CONTROLLER_SUPPORT.store(u32::from(supported), Relaxed);
        sync.meet();
        if both_supported() {
            sync.wait_ready(5 - N);
            assert!(!Dw::<N>::probe(ADDRESS + 1, con));
            sync.wait_ready(5 - N);
            assert!(Dw::<N>::probe(ADDRESS, con));
        }
        Dw::<N>::write(0x00, con);
        Dw::<N>::write(0x04, 0);
        bus.try_free().map_err(|error| *error.error()).unwrap()
    } else {
        let config = TargetConfig::new_10bit(Address10::new_const::<ADDRESS>());
        match parts.init_target(clocks, config) {
            Ok(mut bus) => {
                TARGET_SUPPORT.store(1, Relaxed);
                sync.meet();
                if both_supported() {
                    sync.ready();
                    let quiet = Deadline::after(QUIET_US.micros()).unwrap();
                    assert_eq!(
                        bus.next_event_polling_until(quiet),
                        Err(TargetError::Timeout)
                    );
                    sync.ready();
                    let end = Deadline::after(TRANSFER_US.micros()).unwrap();
                    assert_eq!(bus.next_event_polling_until(end), Ok(Event::Start));
                    assert_eq!(bus.next_event_polling_until(end), Ok(Event::TransferWrite));
                    let mut received = [0];
                    assert_eq!(bus.read(&mut received), Ok(1));
                    assert_eq!(received, [PAYLOAD]);
                    assert_eq!(bus.next_event_polling_until(end), Ok(Event::Stop));
                }
                bus.free_polling_until(Deadline::after(10_000.micros()).unwrap())
                    .map_err(|error| *error.error())
                    .unwrap()
            }
            Err(error) => {
                assert_eq!(*error.error(), Error::Precondition);
                assert_eq!(Dw::<N>::read(0x08), u32::from(ADDRESS));
                assert_eq!(Dw::<N>::read(0x00) & TARGET_10, 0);
                TARGET_SUPPORT.store(0, Relaxed);
                sync.meet();
                error.try_recover().map_err(|e| *e.error()).unwrap()
            }
        }
    };
    sync.meet();
    if sync.core == 0 {
        log!(
            "TARGET_TEN_BIT phase={} ctrl={} controller={} target={} wire={}\n",
            phase,
            controller_instance,
            CONTROLLER_SUPPORT.load(Relaxed),
            TARGET_SUPPORT.load(Relaxed),
            u32::from(both_supported()),
        )
        .unwrap();
    }
    parts
}
