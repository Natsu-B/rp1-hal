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

impl Dw {
    fn address(self, address: u16, con: u32) -> bool {
        self.write(0x00, con | MASTER_10);
        self.write(0x04, TAR_10 | u32::from(address));
        self.read(0x00) & MASTER_10 != 0 || self.read(0x04) & TAR_10 != 0
    }

    fn probe(self, address: u16, con: u32) -> bool {
        const ABORT: u32 = 1 << 6;
        const STOP: u32 = 1 << 9;
        assert!(self.address(address, con));
        self.read(0x40);
        self.write(0x6c, 1);
        self.write(0x10, STOP | u32::from(PAYLOAD));

        let start = now();
        let raw = loop {
            assert!(now().wrapping_sub(start) < TRANSFER_US);
            let raw = self.read(0x34);
            if raw & (STOP | ABORT) != 0 {
                break raw;
            }
        };
        let ack = raw & ABORT == 0;
        if !ack {
            // The second address byte is the only differing byte.
            assert_eq!(self.read(0x80) & 7, 1 << 2);
        }
        self.write(0x6c, 0);
        while self.read(0x9c) & 1 != 0 {
            assert!(now().wrapping_sub(start) < TRANSFER_US);
        }
        self.read(0x40);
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
        let dw = Dw::new(N);
        let con = dw.read(0x00);
        let supported = dw.address(ADDRESS, con);
        CONTROLLER_SUPPORT.store(u32::from(supported), Relaxed);
        sync.meet();
        if both_supported() {
            sync.wait_ready(5 - N);
            assert!(!dw.probe(ADDRESS + 1, con));
            sync.wait_ready(5 - N);
            assert!(dw.probe(ADDRESS, con));
        }
        dw.write(0x00, con);
        dw.write(0x04, 0);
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
                        bus.polling().next_event_until(quiet),
                        Err(TargetError::Timeout)
                    );
                    sync.ready();
                    let end = Deadline::after(TRANSFER_US.micros()).unwrap();
                    assert_eq!(bus.polling().next_event_until(end), Ok(Event::Start));
                    assert_eq!(
                        bus.polling().next_event_until(end),
                        Ok(Event::TransferWrite)
                    );
                    let mut received = [0];
                    assert_eq!(bus.read(&mut received), Ok(1));
                    assert_eq!(received, [PAYLOAD]);
                    assert_eq!(bus.polling().next_event_until(end), Ok(Event::Stop));
                }
                bus.free_polling_until(Deadline::after(10_000.micros()).unwrap())
                    .map_err(|error| *error.error())
                    .unwrap()
            }
            Err(error) => {
                assert_eq!(*error.error(), Error::Precondition);
                let dw = Dw::new(N);
                assert_eq!(dw.read(0x08), u32::from(ADDRESS));
                assert_eq!(dw.read(0x00) & TARGET_10, 0);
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
