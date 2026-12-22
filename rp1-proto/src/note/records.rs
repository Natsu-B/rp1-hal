//! Wire-4 record values. The wire-3 NOTE reader does not dispatch to these codecs.
use super::{Error, LINK, LINK_WAKE, LinkWake, Record};
use crate::{irq, lab, status};

pub const PLATFORM: u16 = 0x30;
pub const SAFETY: u16 = 0x31;
pub const LAB: u16 = 0x3f;

// IO_BANK0 in BAR1, then the PROC0_INTF and PROC1_INTF SET aliases within it.
const BAR_OFFSET: u32 = 0x000d_0000;
const SET_OFFSET: [u32; 2] = [0x2108, 0x2114];

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum Route {
    #[default]
    None,
    IoBank0 {
        bit: u8,
    },
    /// An unrecognized route kind. Its address fields must never be used.
    Unknown(u8),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LinkCoreV2 {
    pub heartbeat_ms: Option<u16>,
    pub host_irq_vector: Option<u8>,
    pub route: Route,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LinkV2 {
    /// proc0, proc1.
    pub cores: [LinkCoreV2; 2],
}

impl LinkV2 {
    pub const LEN: usize = 36;

    pub fn parse(record: Record<'_>) -> Result<Self, Error> {
        let bad = Error::Record { kind: record.kind };
        let v = record.value;
        if record.kind != LINK
            || record.flags != 0
            || v.len() != Self::LEN
            || v[..2] != [2, 0]
            || v[2..4] != (status::EPOCH as u16).to_le_bytes()
        {
            return Err(bad);
        }
        let mut cores = [LinkCoreV2::default(); 2];
        for (i, b) in v[4..].as_chunks::<16>().0.iter().enumerate() {
            if b[6..8] != [0; 2] || (b[2] != 0 && b[2] != irq::VECTOR as u8) {
                return Err(bad);
            }
            let route = match b[3] {
                0 if b[4..] == [0; 12] => Route::None,
                1 if b[4] == 0
                    && b[5] <= 27
                    && b[8..12] == BAR_OFFSET.to_le_bytes()
                    && b[12..] == SET_OFFSET[i].to_le_bytes() =>
                {
                    Route::IoBank0 { bit: b[5] }
                }
                kind @ 2.. => Route::Unknown(kind),
                _ => return Err(bad),
            };
            let ms = u16::from_le_bytes([b[0], b[1]]);
            cores[i] = LinkCoreV2 {
                heartbeat_ms: (ms != 0).then_some(ms),
                host_irq_vector: (b[2] != 0).then_some(b[2]),
                route,
            };
        }
        Ok(Self { cores })
    }

    /// Check the vector owner and the independent proc0 startup pin.
    pub fn check_routes(&self, wake: LinkWake) -> Result<(), Error> {
        for (i, core) in self.cores.iter().enumerate() {
            if core.host_irq_vector != (i == usize::from(wake.owner)).then_some(irq::VECTOR as u8) {
                return Err(Error::Record { kind: LINK });
            }
            if let Route::IoBank0 { bit } = core.route
                && wake.startup_doorbell == Some(bit)
            {
                return Err(Error::Conflict {
                    kind: LINK_WAKE,
                    with: LINK,
                });
            }
        }
        Ok(())
    }

    /// Unknown kinds retain only their discriminator. Address fields encode as zero.
    pub fn encode(&self) -> [u8; Self::LEN] {
        let mut v = [0; Self::LEN];
        v[0] = 2;
        v[2..4].copy_from_slice(&(status::EPOCH as u16).to_le_bytes());
        for (i, b) in v[4..].as_chunks_mut::<16>().0.iter_mut().enumerate() {
            let core = self.cores[i];
            b[..2].copy_from_slice(&core.heartbeat_ms.unwrap_or(0).to_le_bytes());
            b[2] = core.host_irq_vector.unwrap_or(0);
            match core.route {
                Route::None => {}
                Route::IoBank0 { bit } => {
                    b[3] = 1;
                    b[5] = bit;
                    b[8..12].copy_from_slice(&BAR_OFFSET.to_le_bytes());
                    b[12..].copy_from_slice(&SET_OFFSET[i].to_le_bytes());
                }
                Route::Unknown(kind) => b[3] = kind,
            }
        }
        v
    }
}

/// The platform core is proc0. SCMI on proc1 uses IO_BANK1 relay bit 0.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Platform {
    pub scmi_core: u8,
    pub scmi_priority: u8,
    /// Per-core TIMER alarms, both present only when proc1 serves SCMI.
    pub wait_alarm: [Option<u8>; 2],
}

impl Platform {
    pub const LEN: usize = 12;

    pub fn parse(record: Record<'_>) -> Result<Self, Error> {
        let bad = Error::Record { kind: record.kind };
        let v = record.value;
        if record.kind != PLATFORM
            || record.flags != 0
            || v.len() != Self::LEN
            || v[0] != 0
            || !matches!(v[2], 6 | 7)
            || v[4..6] != [0; 2]
            || v[8..] != [0; 4]
        {
            return Err(bad);
        }
        let wait_alarm = match (v[1], v[3], v[6], v[7]) {
            (0, 0, 0xff, 0xff) => [None; 2],
            (1, 1, a @ 0..=3, b @ 0..=3) if a != b => [Some(a), Some(b)],
            _ => return Err(bad),
        };
        Ok(Self {
            scmi_core: v[1],
            scmi_priority: v[2],
            wait_alarm,
        })
    }

    pub fn encode(self) -> [u8; Self::LEN] {
        let [a, b] = self.wait_alarm.map(|alarm| alarm.unwrap_or(0xff));
        [
            0,
            self.scmi_core,
            self.scmi_priority,
            self.scmi_core,
            0,
            0,
            a,
            b,
            0,
            0,
            0,
            0,
        ]
    }
}

/// Only the safety-output walk is defined. The monitor and lease are disabled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SafetyRecord {
    pub outputs: bool,
}

impl SafetyRecord {
    pub const LEN: usize = 12;

    pub fn parse(record: Record<'_>) -> Result<Self, Error> {
        if record.kind == SAFETY
            && record.flags == 0
            && let [outputs @ 0..=1, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0] = record.value
        {
            return Ok(Self {
                outputs: *outputs == 1,
            });
        }
        Err(Error::Record { kind: record.kind })
    }

    pub fn encode(self) -> [u8; Self::LEN] {
        [self.outputs.into(), 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    }
}

/// The single fixed lab window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Lab;

impl Lab {
    pub const LEN: usize = 4;

    pub fn parse(record: Record<'_>) -> Result<Self, Error> {
        if record.kind != LAB || record.flags != 0 || record.value != Self.encode() {
            return Err(Error::Record { kind: record.kind });
        }
        Ok(Self)
    }

    pub fn encode(self) -> [u8; Self::LEN] {
        let [a, b] = (lab::START as u16).to_le_bytes();
        let [c, d] = (lab::LEN as u16).to_le_bytes();
        [a, b, c, d]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(kind: u16, value: &[u8]) -> Record<'_> {
        Record {
            kind,
            flags: 0,
            value,
        }
    }

    fn malformed<T: core::fmt::Debug>(
        kind: u16,
        parse: fn(Record<'_>) -> Result<T, Error>,
        bytes: &[u8],
        edits: &[(usize, u8)],
    ) {
        let bad = Error::Record { kind };
        assert_eq!(
            parse(record(kind, &bytes[..bytes.len() - 1])).unwrap_err(),
            bad
        );
        let mut longer = [0; LinkV2::LEN + 1];
        longer[..bytes.len()].copy_from_slice(bytes);
        assert_eq!(
            parse(record(kind, &longer[..=bytes.len()])).unwrap_err(),
            bad
        );
        assert_eq!(
            parse(Record {
                kind,
                flags: 1,
                value: bytes
            })
            .unwrap_err(),
            bad
        );
        for &(at, value) in edits {
            let mut b = longer;
            b[at] = value;
            assert_eq!(
                parse(record(kind, &b[..bytes.len()])).unwrap_err(),
                bad,
                "byte {at}"
            );
        }
    }

    #[test]
    fn link_v2_pins_both_board_routes_and_canonical_none() {
        let link = LinkV2 {
            cores: [
                LinkCoreV2 {
                    heartbeat_ms: Some(0x1234),
                    host_irq_vector: Some(29),
                    route: Route::IoBank0 { bit: 0 },
                },
                LinkCoreV2 {
                    route: Route::IoBank0 { bit: 27 },
                    ..LinkCoreV2::default()
                },
            ],
        };
        let bytes = link.encode();
        assert_eq!(
            bytes,
            [
                2, 0, 0x40, 0, 0x34, 0x12, 29, 1, 0, 0, 0, 0, 0, 0, 0x0d, 0, 0x08, 0x21, 0, 0, 0,
                0, 0, 1, 0, 27, 0, 0, 0, 0, 0x0d, 0, 0x14, 0x21, 0, 0,
            ]
        );
        assert_eq!(crate::DOORBELL_PHYS, 0x1f_0000_0000 + u64::from(BAR_OFFSET));
        assert_eq!(LinkV2::parse(record(LINK, &bytes)), Ok(link));
        malformed(
            LINK,
            LinkV2::parse,
            &bytes,
            &[
                (0, 1),
                (1, 1),
                (2, 0),
                (3, 1),
                (6, 28),
                (8, 1),
                (9, 28),
                (10, 1),
                (11, 1),
                (14, 0),
                (16, 0x14),
                (32, 0x08),
            ],
        );
        let none = LinkV2::default().encode();
        assert_eq!(LinkV2::parse(record(LINK, &none)), Ok(LinkV2::default()));
        malformed(
            LINK,
            LinkV2::parse,
            &none,
            &[(8, 1), (9, 1), (12, 1), (16, 1)],
        );
    }

    #[test]
    fn link_v2_keeps_unknown_kinds_without_using_the_address() {
        let mut v = LinkV2::default().encode();
        v[7] = 2;
        let link = LinkV2::parse(record(LINK, &v)).unwrap();
        assert_eq!(link.cores[0].route, Route::Unknown(2));
        assert_eq!(link.encode(), v);
        v[8..10].fill(0xff);
        v[12..20].fill(0xff);
        assert_eq!(LinkV2::parse(record(LINK, &v)), Ok(link));
        v[10] = 1;
        assert_eq!(
            LinkV2::parse(record(LINK, &v)),
            Err(Error::Record { kind: LINK })
        );
    }

    #[test]
    fn startup_pin_is_independent_of_endpoint_routes() {
        let wake = LinkWake {
            owner: 1,
            startup_doorbell: Some(26),
            offered_caps: crate::wake::IRQ_STARTUP_CAPS,
            required_caps: crate::wake::LATCHED_WAKE,
        };
        let wake = LinkWake::parse(&wake.encode()).unwrap();
        let mut link = LinkV2::default();
        link.cores[1].host_irq_vector = Some(29);
        link.cores[1].route = Route::IoBank0 { bit: 27 };
        let mut link = LinkV2::parse(record(LINK, &link.encode())).unwrap();
        assert_eq!(link.check_routes(wake), Ok(()));
        assert_eq!(SET_OFFSET[0], 0x2108);
        for i in 0..2 {
            let mut collision = link;
            collision.cores[i].route = Route::IoBank0 { bit: 26 };
            assert_eq!(
                collision.check_routes(wake),
                Err(Error::Conflict {
                    kind: LINK_WAKE,
                    with: LINK
                })
            );
        }
        link.cores[1].host_irq_vector = None;
        assert_eq!(link.check_routes(wake), Err(Error::Record { kind: LINK }));
        link.cores[0].host_irq_vector = Some(29);
        assert_eq!(link.check_routes(wake), Err(Error::Record { kind: LINK }));
    }

    #[test]
    fn platform_pins_relay_and_wait_alarms() {
        let local = Platform {
            scmi_core: 0,
            scmi_priority: 6,
            wait_alarm: [None; 2],
        };
        let remote = Platform {
            scmi_core: 1,
            scmi_priority: 7,
            wait_alarm: [Some(0), Some(3)],
        };
        assert_eq!(local.encode(), [0, 0, 6, 0, 0, 0, 0xff, 0xff, 0, 0, 0, 0]);
        assert_eq!(remote.encode(), [0, 1, 7, 1, 0, 0, 0, 3, 0, 0, 0, 0]);
        for p in [local, remote] {
            assert_eq!(Platform::parse(record(PLATFORM, &p.encode())), Ok(p));
        }
        malformed(
            PLATFORM,
            Platform::parse,
            &local.encode(),
            &[(3, 1), (6, 0), (7, 0)],
        );
        malformed(
            PLATFORM,
            Platform::parse,
            &remote.encode(),
            &[
                (0, 1),
                (1, 2),
                (2, 5),
                (2, 8),
                (3, 0),
                (3, 2),
                (4, 1),
                (5, 1),
                (6, 0xff),
                (7, 0xff),
                (6, 4),
                (7, 4),
                (7, 0),
                (8, 1),
                (11, 1),
            ],
        );
    }

    #[test]
    fn safety_pins_disabled_monitor_and_lease() {
        for outputs in [false, true] {
            let safety = SafetyRecord { outputs };
            let bytes = safety.encode();
            assert_eq!(bytes, [outputs as u8, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            assert_eq!(SafetyRecord::parse(record(SAFETY, &bytes)), Ok(safety));
            malformed(
                SAFETY,
                SafetyRecord::parse,
                &bytes,
                &[(0, 2), (1, 0), (2, 1), (3, 1), (4, 1), (8, 1)],
            );
        }
    }

    #[test]
    fn retired_ids_are_not_aliases_of_the_new_records() {
        for kind in [0x25, 0x26] {
            let value = [0, 0, 6, 0, 0, 0, 0xff, 0xff, 0, 0, 0, 0];
            assert_eq!(
                Platform::parse(record(kind, &value)),
                Err(Error::Record { kind })
            );
        }
        let value = SafetyRecord { outputs: true }.encode();
        assert_eq!(
            SafetyRecord::parse(record(0x27, &value)),
            Err(Error::Record { kind: 0x27 })
        );
    }

    #[test]
    fn lab_pins_the_window_and_slot_offsets() {
        assert_eq!([PLATFORM, SAFETY, LAB], [0x30, 0x31, 0x3f]);
        let bytes = Lab.encode();
        assert_eq!(bytes, [0xc0, 0x3e, 0x40, 0]);
        assert_eq!(Lab::parse(record(LAB, &bytes)), Ok(Lab));
        malformed(LAB, Lab::parse, &bytes, &[(0, 0), (1, 0), (2, 0), (3, 1)]);
        assert_eq!(lab::START + lab::LEN, crate::LINK_LEN);
        assert_eq!(
            [0x24, 0x28, 0x2c, 0x30, 0x3f].map(lab::slot),
            [0x3ec4, 0x3ec8, 0x3ecc, 0x3ed0, 0x3edf]
        );
    }
}
