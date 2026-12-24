use rp1_build::{
    generate,
    metadata::{Declaration, I2cPins, Instance, SpiPins, TypeInfo, UartPins},
    overlay, wire,
};
use rp1_proto::note::ownership_kind;
use rp1_proto::note::{ENTRY, LINK, LinkV2, Note, OWNERSHIP};
use std::{fs, path::Path, process::Command};

fn declaration() -> Declaration {
    toml::from_str(
        r#"
board="rpi-cm5"
log={sink="uart0",baudrate=115200}
[proc0]
gpio=[22]
timer=["ALARM0"]
[proc1]
gpio=[27]
gpio_irq=[27]
timer=["ALARM1"]
"#,
    )
    .unwrap()
}

#[test]
fn reserves_exactly_gpio_signal_and_log_pins_as_contiguous_ranges() {
    let d: Declaration = toml::from_str(
        r#"
log = { sink = "uart0", baudrate = 115200 }
[proc0]
gpio = [22]
i2c1 = { sda = 2, scl = 3 }
[proc1]
gpio = [27, 8]
spi0 = { sck = 11, mosi = 10, miso = 9 }
adc = {}
"#,
    )
    .unwrap();
    let a = generate("test", "0.1.0", &d, [0; 32], [0; 20]).unwrap();
    assert!(
        a.dts
            .contains("gpio-reserved-ranges = <2 2 8 4 14 2 22 1 27 1>;")
    );
    assert!(a.dts.contains("rp1,on-conflict = \"disable\";"));
    assert!(a.dts.contains("rp1,gpiomem = \"disable\";"));
    assert!(!a.dts.contains("gpiomem@"));
    let empty = generate(
        "test",
        "0.1.0",
        &toml::from_str::<Declaration>("").unwrap(),
        [0; 32],
        [0; 20],
    )
    .unwrap();
    assert!(empty.dts.contains("gpio-reserved-ranges = <>;"));
}

#[test]
fn every_owned_instance_disables_its_linux_node_and_keeps_its_reset_and_clock() {
    use rp1_build::metadata::BOARD_LINUX_RESETS;
    // Expected reset locations are independent of the generation table.
    let cases = [
        ("uart0", "tx=14,rx=15", 1, 26),
        ("uart1", "tx=0,rx=1", 1, 27),
        ("uart2", "tx=4,rx=5", 1, 28),
        ("uart3", "tx=8,rx=9", 1, 29),
        ("uart4", "tx=12,rx=13", 1, 30),
        ("i2c0", "sda=0,scl=1", 0, 7),
        ("i2c1", "sda=2,scl=3", 0, 8),
        ("i2c2", "sda=4,scl=5", 0, 9),
        ("i2c3", "sda=6,scl=7", 0, 10),
        ("spi0", "sck=11,mosi=10,miso=9", 1, 10),
        ("spi1", "sck=21,mosi=20,miso=19", 1, 11),
        ("spi3", "sck=7,mosi=6,miso=5", 1, 13),
        ("spi5", "sck=15,mosi=14,miso=13", 1, 15),
        ("adc", "", 0, 0),
        ("pwm0", "channel0=12", 1, 4),
        ("pwm1", "", 1, 5),
        ("dma", "", 0, 3),
    ];
    for (name, pins, bank, bit) in cases {
        for core in [0, 1] {
            let d: Declaration = toml::from_str(&format!(
                "[linux]\nkeep={{}}\n[proc{core}]\n{name}={{{pins}}}"
            ))
            .unwrap();
            let a = generate("test", "0.1.0", &d, [0; 32], [0; 20]).unwrap();
            for (other, _, _, _) in cases {
                let disabled =
                    format!("target = <&rp1_{other}>; __overlay__ {{ status = \"disabled\"; }}");
                assert_eq!(a.dts.contains(&disabled), name == other, "{name}/{other}");
            }
            let mut expected = BOARD_LINUX_RESETS;
            expected[bank] &= !(1 << bit);
            assert_eq!(d.linux_resets(), expected, "{name}");
            let blocks = unsafe { rp1_hal::linux_blocks::LinuxBlocks::new(d.linux_resets()) };
            assert_eq!(
                blocks.held_clocks(),
                match name {
                    "adc" => 1 << rp1_hal::scmi::id::ADC,
                    "pwm0" => 1 << rp1_hal::scmi::id::PWM0,
                    "pwm1" => 1 << rp1_hal::scmi::id::PWM1,
                    "dma" => 1 << rp1_hal::scmi::id::DMA,
                    _ => 0,
                },
                "{name}"
            );
        }
    }
    let d = declaration();
    let mut expected = BOARD_LINUX_RESETS;
    expected[1] &= !(1 << 26); // The system log owns UART0 too.
    assert_eq!(d.linux_resets(), expected);
    let blocks = unsafe { rp1_hal::linux_blocks::LinuxBlocks::new(d.linux_resets()) };
    assert_eq!(blocks.held_clocks(), 0);
}
#[test]
fn rejects_mistakes_before_building() {
    let mut d = declaration();
    d.validate().unwrap();
    d.proc0.gpio.push(14);
    assert!(d.validate().is_err());
    d.proc0.gpio.pop();
    // The log owns UART0: no driver may also take it.
    d.proc0
        .instances
        .insert("uart0".into(), Instance::Uart(UartPins::default()));
    assert!(d.validate().is_err());
    d.proc0.instances.remove("uart0");
    d.proc1
        .timer
        .push(rp1_build::metadata::Alarm::from_name("ALARM0").unwrap());
    assert!(d.validate().is_err());
    d.proc1.timer.pop();
    d.proc1.gpio_irq.push(26);
    assert!(d.validate().is_err());
    d.proc1.gpio_irq.pop();
    for alias in ["uart00", "uart+0", "i2c01"] {
        d.proc0
            .instances
            .insert(alias.into(), Instance::Uart(UartPins::default()));
        assert!(d.validate().is_err(), "{alias}");
        assert!(generate("test", "0.1.0", &d, [0; 32], [0; 20]).is_err());
        d.proc0.instances.remove(alias);
    }
    for alias in ["ALARM00", "ALARM+0", "ALARM4", "alarm0"] {
        assert!(
            rp1_build::metadata::Alarm::from_name(alias).is_none(),
            "{alias}"
        );
    }
    // Non-canonical names are rejected even without a clash.
    for alias in ["TIMER.ALARM03", "UART05", "UART+5", "I2C01"] {
        assert!(
            rp1_build::metadata::peripheral_type(alias).is_err(),
            "{alias}"
        );
    }
    for name in ["TIMER.ALARM3", "UART4", "I2C1"] {
        rp1_build::metadata::peripheral_type(name).unwrap();
    }
    assert!(toml::from_str::<Declaration>("typo=1").is_err());
}
#[test]
fn i2c_ownership_and_board_management_pins() {
    use rp1_build::metadata::{peripheral_id, peripheral_type};
    for n in 0..4 {
        assert_eq!(
            peripheral_id(&format!("I2C{n}")).unwrap(),
            (ownership_kind::BLOCK, 32 + n)
        );
    }
    for p in ["I2C4", "I2C5", "I2C6", "I2C7", "I2C01"] {
        assert!(peripheral_type(p).is_err());
    }
    let mut d = declaration();
    d.proc0.gpio.extend([2, 3]);
    d.validate().unwrap(); // Schema 2 has no implicit GPIO2/3 reservation.
    d.proc0.gpio.retain(|p| ![2, 3].contains(p));
    d.proc0.instances.insert(
        "i2c1".into(),
        Instance::I2c(I2cPins {
            sda: Some(2),
            scl: Some(3),
        }),
    );
    d.validate().unwrap();
    let a = generate("i2c", "0.1.0", &d, [0; 32], [0; 20]).unwrap();
    assert!(a.dts.contains("target = <&rp1_i2c1>"));
    let note = Note::parse(&a.note).unwrap();
    assert!(
        note.get(rp1_proto::note::OWNERSHIP).unwrap().value[4..]
            .as_chunks::<4>()
            .0
            .contains(&[2, 1, 33, 0])
    );
    d.proc1
        .instances
        .insert("i2c1".into(), Instance::I2c(I2cPins::default()));
    assert!(d.validate().is_err());
    d.proc1.instances.clear();
    d.proc0.gpio.push(0);
    assert!(d.validate().is_err(), "Linux UART1 retains GPIO0/1");
}
#[test]
fn adc_ownership_disables_linux_adc_and_keeps_its_reset() {
    use rp1_build::metadata::{BOARD_LINUX_RESETS, peripheral_id, peripheral_type};
    assert_eq!(peripheral_id("ADC").unwrap(), (ownership_kind::BLOCK, 64));
    assert_eq!(peripheral_type("ADC").unwrap(), "::rp1_hal::adc::Token");
    assert!(peripheral_type("ADC0").is_err());
    let mut d = declaration();
    let a = generate("plain", "0.1.0", &d, [0; 32], [0; 20]).unwrap();
    assert!(!a.dts.contains("<&rp1_adc>; __overlay__ { status"));
    assert_eq!(d.linux_resets()[0] & 1, 1);
    d.proc0.instances.insert("adc".into(), Instance::Adc {});
    d.validate().unwrap();
    assert_eq!(d.linux_resets()[0], BOARD_LINUX_RESETS[0] & !1);
    let a = generate("adc", "0.1.0", &d, [0; 32], [0; 20]).unwrap();
    assert!(
        a.dts
            .contains("target = <&rp1_adc>; __overlay__ { status = \"disabled\"; }")
    );
    let note = Note::parse(&a.note).unwrap();
    assert!(
        note.get(rp1_proto::note::OWNERSHIP).unwrap().value[4..]
            .as_chunks::<4>()
            .0
            .contains(&[2, 1, 64, 0])
    );
    d.proc1.instances.insert("adc".into(), Instance::Adc {});
    assert!(d.validate().is_err(), "ADC claimed twice");
}
#[test]
fn spi_ownership_disables_linux_spi_and_keeps_its_reset() {
    use rp1_build::metadata::{BOARD_LINUX_RESETS, peripheral_id, peripheral_type};
    for n in [0u16, 1, 2, 3, 5] {
        assert_eq!(
            peripheral_id(&format!("SPI{n}")).unwrap(),
            (ownership_kind::BLOCK, 16 + n)
        );
        assert_eq!(
            peripheral_type(&format!("SPI{n}")).unwrap(),
            format!("::rp1_hal::spi::Token<{n}>")
        );
    }
    // Slave-only (4, 7), not on bank 0 (6, 8), aliases.
    for p in [
        "SPI4", "SPI6", "SPI7", "SPI8", "SPI9", "SPI00", "SPI+0", "SPI",
    ] {
        assert!(peripheral_type(p).is_err(), "{p}");
    }
    let mut d = declaration();
    let before = d.linux_resets();
    assert_eq!(
        before[1] & (0x1ff << 10),
        BOARD_LINUX_RESETS[1] & (0x1ff << 10)
    );
    d.proc1.instances.insert(
        "spi0".into(),
        Instance::Spi(SpiPins {
            sck: Some(11),
            mosi: Some(10),
            miso: Some(9),
        }),
    );
    d.validate().unwrap();
    assert_eq!(
        d.linux_resets(),
        [before[0], before[1] & !(1 << 10), before[2]]
    );
    let a = generate("spi", "0.1.0", &d, [0; 32], [0; 20]).unwrap();
    assert!(
        a.dts
            .contains("target = <&rp1_spi0>; __overlay__ { status = \"disabled\"; }")
    );
    assert!(
        !a.dts
            .contains("target = <&rp1_spi1>; __overlay__ { status = \"disabled\"; }")
    );
    let note = Note::parse(&a.note).unwrap();
    assert!(
        note.get(rp1_proto::note::OWNERSHIP).unwrap().value[4..]
            .as_chunks::<4>()
            .0
            .contains(&[2, 2, 16, 0])
    );
    d.proc0
        .instances
        .insert("spi0".into(), Instance::Spi(SpiPins::default()));
    assert!(d.validate().is_err(), "SPI0 claimed twice");
}
/// An unusable or out-of-range SPI/I2C number fails `validate` and `generate` as
/// unsupported, never as another block's ownership ID (SPI16 = 16 + 16 would be I2C0's 32).
#[test]
fn unusable_bus_numbers_are_rejected_by_name() {
    use rp1_build::metadata::peripheral_id;
    for (p, why) in [
        ("SPI4", "E4: SPI4 is slave-only"),
        ("SPI6", "E2: SPI6 has no bank-0 pins"),
        ("SPI16", "E0: unknown key 'spi16' in proc1"),
        ("SPI32", "E0: unknown key 'spi32' in proc1"),
        ("I2C4", "E2: I2C4 has no bank-0 pins"),
        ("I2C9", "E0: unknown key 'i2c9' in proc1"),
        ("I2C32", "E0: unknown key 'i2c32' in proc1"),
    ] {
        assert!(peripheral_id(p).is_err(), "{p}");
        let key = p.to_ascii_lowercase();
        let e = toml::from_str::<Declaration>(&format!("[proc1]\n{key}={{}}"))
            .unwrap_err()
            .to_string();
        assert!(e.to_ascii_uppercase().contains(p), "{p}: {e}");
        for with_i2c0 in [false, true] {
            let mut d = declaration();
            if with_i2c0 {
                d.proc0.instances.insert(
                    "i2c0".into(),
                    Instance::I2c(I2cPins {
                        sda: Some(8),
                        scl: Some(9),
                    }),
                );
            }
            d.validate().unwrap();
            // Complete signals on free pins (SPI1's 21/20/19, I2C1's 2/3), so that only the
            // bus number can be why validation fails.
            let instance = if p.starts_with("SPI") {
                Instance::Spi(SpiPins {
                    sck: Some(21),
                    mosi: Some(20),
                    miso: Some(19),
                })
            } else {
                Instance::I2c(I2cPins {
                    sda: Some(2),
                    scl: Some(3),
                })
            };
            d.proc1.instances.insert(key.clone(), instance);
            let e = d.validate().unwrap_err().to_string();
            assert!(e.starts_with(why), "{p}: {e}");
            assert!(!e.contains("needs"), "{p}: {e}");
            assert!(
                generate("bad", "0.1.0", &d, [0; 32], [0; 20]).is_err(),
                "{p}"
            );
        }
    }
}
/// Review #7/#9: declarations v0.1 cannot deliver are build errors, not silent no-ops.
#[test]
fn rejects_unsupported_clock_authority_and_notify() {
    // GPIO-only firmware cannot take authority=linux either: it is refused when read.
    let linux = "[clock]\nauthority=\"linux\"\n[proc0]\ngpio=[22]\n";
    let e = toml::from_str::<Declaration>(linux)
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("clock.authority = \"linux\" is not supported"),
        "{e}"
    );
    let d: Declaration = toml::from_str(&linux.replace("linux", "rp1")).unwrap();
    assert!(d.log.is_none() && d.proc0.peripherals().is_empty());
    d.validate().unwrap();
    for (notify, ok) in [("poll", true), ("irq", true), ("doorbell", false)] {
        let d = toml::from_str::<Declaration>(&format!(
            r#"
startup_doorbell = 25
[proc0]
wait_timer = "ALARM0"
[proc1]
host_irq = true
doorbell = 27

[[shm]]
name="up"
kind="ring"
core="proc1"
message="u32"
direction="rp1-to-linux"
depth=16
notify="{notify}"
"#
        ))
        .map_err(|e| e.to_string())
        .and_then(|d| d.validate().map_err(|e| e.to_string()));
        assert_eq!(d.is_ok(), ok, "notify={notify}: {d:?}");
        if !ok {
            let e = d.unwrap_err();
            assert!(
                e.contains("unknown variant `doorbell`, expected `poll` or `irq`"),
                "{e}"
            );
        }
    }
}
/// `notify = "irq"` needs the host interrupt on the producing core (RP1 -> Linux) or a
/// doorbell on the reading core (Linux -> RP1); otherwise it is a build error naming the fix.
#[test]
fn notify_irq_requires_host_irq_or_doorbell_on_the_ring_core() {
    let decl = |vector, bell, ring, direction| -> Declaration {
        let mut d: Declaration = toml::from_str(&format!(
            r#"
startup_doorbell = 25
[proc0]
wait_timer = "ALARM0"
[[shm]]
name="events"
kind="ring"
core="proc{ring}"
message="u32"
direction="{direction}"
depth=16
notify="irq"
"#
        ))
        .unwrap();
        for (index, core) in [&mut d.proc0, &mut d.proc1].into_iter().enumerate() {
            core.host_irq = index == vector;
            core.doorbell = (index == bell).then_some(26 + index as u8);
        }
        d
    };
    for direction in ["rp1-to-linux", "linux-to-rp1"] {
        for core in [0, 1] {
            decl(core, core, core, direction).validate().unwrap();
            for (vector, bell) in [(1 - core, core), (core, 1 - core)] {
                let error = decl(vector, bell, core, direction).validate().unwrap_err();
                assert!(
                    error.to_string().contains(&format!(
                        "requires proc{core}.host_irq and proc{core}.doorbell"
                    )),
                    "{error}"
                );
            }
        }
    }
}
#[test]
fn shm_names_of_builtin_uio_nodes_are_rejected() {
    // A region named like a built-in UIO node would add a second `rp1:<name>`
    // node, and Linux-side init would fail on the duplicate.
    let region = |name: &str| -> Declaration {
        let mut d: Declaration = toml::from_str(&format!(
            r#"
startup_doorbell = 25
[proc0]
wait_timer = "ALARM0"
[proc1]
host_irq = true
doorbell = 27

[[shm]]
name="{name}"
kind="ring"
core="proc1"
message="u32"
direction="linux-to-rp1"
depth=16
"#
        ))
        .unwrap();
        d.types.insert("u32".into(), TypeInfo::of::<u32>());
        d
    };
    region("commands").validate().unwrap();
    for name in rp1_proto::uio::BUILTIN {
        let d = region(name);
        assert!(d.validate().is_err(), "{name}");
        assert!(
            generate("test", "0.1.0", &d, [0; 32], [0; 20]).is_err(),
            "{name}"
        );
    }
    // Only the exact names are reserved.
    region("link2").validate().unwrap();
    region("header_log").validate().unwrap();
}
/// What udev does with the generated rules: a later matching line overrides the keys it sets.
fn udev_node(rules: &str, name: &str) -> (Option<String>, Option<String>) {
    let (mut group, mut mode) = (None, None);
    for line in rules.lines() {
        let mut keys = line.split(", ");
        assert_eq!(keys.next(), Some("SUBSYSTEM==\"uio\""));
        for key in keys {
            let (key, value) = key.split_once('=').unwrap();
            let value = value.trim_start_matches('=').trim_matches('"').to_string();
            match key {
                "ATTR{name}" => {
                    let matches = |pattern: &str| match pattern.strip_suffix('*') {
                        Some(prefix) => name.starts_with(prefix),
                        None => name == pattern,
                    };
                    if !value.split('|').any(matches) {
                        break;
                    }
                }
                "GROUP" => group = Some(value),
                "MODE" => mode = Some(value),
                _ => panic!("{line}"),
            }
        }
    }
    (group, mode)
}

#[test]
fn udev_modes() {
    let rules = overlay::udev_rules("gpio").unwrap();
    for bad in ["", "gpio\"", "gpio\nSUBSYSTEM==\"uio\"", "Gpio"] {
        assert!(overlay::udev_rules(bad).is_err(), "{bad:?}");
    }
    assert_eq!(
        rules,
        "SUBSYSTEM==\"uio\", ATTR{name}==\"rp1:*\", GROUP=\"gpio\", MODE=\"0660\"\n\
         SUBSYSTEM==\"uio\", ATTR{name}==\"rp1:header\", MODE=\"0440\"\n"
    );
    let node = |group: &str, mode: &str| (Some(group.to_string()), Some(mode.to_string()));
    assert_eq!(udev_node(&rules, "rp1:header"), node("gpio", "0440"));
    // A region named `timer` in a DT built before the name was reserved stays writable.
    assert_eq!(udev_node(&rules, "rp1:timer"), node("gpio", "0660"));
    // Everything else as before, also regions whose names only resemble the read-only ones.
    for name in [
        "link",
        "doorbell",
        "irq",
        "commands",
        "header_log",
        "timer2",
    ] {
        let name = format!("rp1:{name}");
        assert_eq!(udev_node(&rules, &name), node("gpio", "0660"), "{name}");
    }
    assert_eq!(udev_node(&rules, "other"), (None, None));
    // A declared region must not take a read-only node's name: its clients write.
    for name in rp1_proto::uio::READ_ONLY {
        assert!(rp1_proto::uio::BUILTIN.contains(&name), "{name}");
    }
}

#[test]
fn typed_regions_and_sram_budget() {
    let mut d: Declaration = toml::from_str(
        r#"
startup_doorbell = 25
[proc0]
wait_timer = "ALARM0"
[proc1]
host_irq = true
doorbell = 27

[[shm]]
name="commands"
kind="ring"
core="proc1"
message="u32"
direction="linux-to-rp1"
depth=16
"#,
    )
    .unwrap();
    d.validate().unwrap();
    assert!(d.regions().is_err());
    d.types.insert("u32".into(), TypeInfo::of::<u32>());
    let r = d.regions().unwrap();
    assert_eq!(r[0].sram_len, 384);
    // Fixed words, status and the startup mailbox precede declared regions.
    assert_eq!(r[0].sram_offset, 0x200);
    assert_eq!(r[0].ddr_offset, 65536);
    let a = generate("test", "0.1.0", &d, [0; 32], [0; 20]).unwrap();
    assert!(Note::parse(&a.note).is_ok());
    let area = rp1_proto::note::ShmArea::parse(
        Note::parse(&a.note)
            .unwrap()
            .get(rp1_proto::note::SHM_AREA)
            .unwrap()
            .value,
    )
    .unwrap();
    assert_eq!((area.phys, area.size), (0x2200_0000, 0x10_0000));
    d.shm[0].depth = Some(rp1_build::metadata::Directional::Shared(4096));
    assert!(d.regions().is_err());
    // Placing rings in Linux memory is not implemented: refused when the declaration is read.
    let linux_placement = "[[shm]]\nname='c'\nkind='ring'\ncore='proc1'\nmessage='u32'\n\
                           direction='linux-to-rp1'\ndepth=16\nplacement='linux'";
    let e = toml::from_str::<Declaration>(linux_placement)
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("unknown variant `linux`, expected `reader-local`"),
        "{e}"
    );
}
#[test]
fn link_record_carries_host_irq_and_heartbeat() {
    let d: Declaration = toml::from_str(
        "startup_doorbell=26\n[proc0]\nheartbeat={period_ms=250}\nwait_timer='ALARM1'\n\
             [proc1]\nhost_irq=true",
    )
    .unwrap();
    d.validate().unwrap();
    let a = generate("test", "0.1.0", &d, [0; 32], [0; 20]).unwrap();
    let note = Note::parse(&a.note).unwrap();
    let record = note.get(LINK).unwrap();
    // Not critical: loaders that predate it skip it.
    assert_eq!(record.flags, 0);
    let link = LinkV2::parse(record).unwrap();
    assert_eq!(link.cores[0].heartbeat_ms, Some(250));
    assert_eq!(link.cores[0].host_irq_vector, None);
    assert_eq!(link.cores[1].host_irq_vector, Some(29));
    assert_eq!(link.cores[1].heartbeat_ms, None);
    assert_eq!([record.value[7], record.value[23]], [0, 0]);
}
#[test]
fn doorbell_is_in_link_and_claims_its_pin_and_the_irq_bank() {
    let d: Declaration =
        toml::from_str("[proc0]\ndoorbell=26\n[proc1]\ngpio=[22]\ngpio_irq=[22]").unwrap();
    let a = generate("test", "0.1.0", &d, [0; 32], [0; 20]).unwrap();
    let note = Note::parse(&a.note).unwrap();
    let link = LinkV2::parse(note.get(LINK).unwrap()).unwrap();
    assert_eq!(
        link.cores.map(|c| c.route),
        [
            rp1_proto::note::Route::IoBank0 { bit: 26 },
            rp1_proto::note::Route::None
        ]
    );
    let claims = note.get(rp1_proto::note::OWNERSHIP).unwrap().value;
    let claims: Vec<_> = claims[4..].chunks(4).map(|c| (c[0], c[1], c[2])).collect();
    for claim in [
        (ownership_kind::PIN, 1, 26),
        (ownership_kind::GPIO_IRQ_BANK, 1, 0),
        (ownership_kind::PIN, 2, 22),
        (ownership_kind::GPIO_IRQ_BANK, 2, 0),
    ] {
        assert!(claims.contains(&claim), "{claim:?} in {claims:?}");
    }
    assert!(
        a.dts.contains("gpio-reserved-ranges = <22 1 26 1>;"),
        "{}",
        a.dts
    );
}
#[test]
fn note_is_deterministic_and_rejects_corruption() {
    let d = declaration();
    let a = generate("test", "0.1.0", &d, [1; 32], [2; 20]).unwrap();
    assert_eq!(
        a.note,
        generate("test", "0.1.0", &d, [1; 32], [2; 20])
            .unwrap()
            .note
    );
    let n = Note::parse(&a.note).unwrap();
    assert_eq!(
        &n.get(ENTRY).unwrap().value[..4],
        &0x2000_0401u32.to_le_bytes()
    );
    let mut bad = a.note;
    bad[40] ^= 1;
    assert!(Note::parse(&bad).is_err());
}

#[test]
fn in_tree_declarations_have_stable_notes() {
    use sha2::{Digest, Sha256};

    // Fix the source commit so the snapshots cover the manifest and note encoding.
    for (manifest, features, expected) in [
        (
            "examples/dual-core/Cargo.toml",
            &[][..],
            "8053db64c2fe252a440d2c526b2ae7120e3165a0b9c038e77e785a040ef93a47",
        ),
        (
            "lab/ping-firmware/ping-startup-probes/Cargo.toml",
            &[][..],
            "dc5b50a9b9eaf36a241494614ff7f5974bb5700181d9808f79875960d5dfa828",
        ),
        (
            "lab/ping-firmware/ping-poll/Cargo.toml",
            &[],
            "d6e46a5531b0a01ee9c17992ff7f4be4cd158681716372eb3769d9b93f8c7dd0",
        ),
        (
            "lab/shm-firmware/Cargo.toml",
            &[],
            "0a513883f7eacc904548dc700b650d9b554349db5c8aed765c72f027c9acc69a",
        ),
        (
            "lab/shm-firmware/Cargo.toml",
            &["i2c"],
            "0a513883f7eacc904548dc700b650d9b554349db5c8aed765c72f027c9acc69a",
        ),
        (
            "lab/shm-firmware/Cargo.toml",
            &["spi", "proc1-wait"],
            "cd15a0f3f7e7476e35f67c50b507c89d9bb3c1c5d35ac468121d53fa4a68381b",
        ),
        (
            "lab/spi-parity/Cargo.toml",
            &[],
            "220915148656aa3fa82c1d6f44d6b2aecb1cf361dfeecb5c0c0a082182b605a2",
        ),
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(manifest);
        let (name, version, mut d) = rp1_build::declaration_for_features(&path, features).unwrap();
        let serialized = toml::to_string(&d).unwrap();
        let roundtrip: Declaration = toml::from_str(&serialized).unwrap();
        roundtrip.validate().unwrap();
        assert_eq!(roundtrip.proc0, d.proc0, "{manifest}");
        assert_eq!(roundtrip.proc1, d.proc1, "{manifest}");
        assert_eq!(roundtrip.linux, d.linux, "{manifest}");
        assert_eq!(
            toml::to_string(&roundtrip).unwrap(),
            serialized,
            "{manifest}"
        );
        assert!(d.warnings().is_empty(), "{manifest}");

        // The build scripts register these types separately from their manifests.
        d.types.extend([
            ("Ping".into(), TypeInfo::of::<u32>()),
            ("Pong".into(), TypeInfo::of::<u32>()),
            ("Nonce".into(), TypeInfo::of::<u32>()),
            ("Sample".into(), TypeInfo::of::<[u32; 4]>()),
            ("Wide64".into(), TypeInfo::of::<[u32; 16]>()),
            ("Wide256".into(), TypeInfo::of::<[u32; 64]>()),
            ("Control".into(), TypeInfo::of::<[u32; 16]>()),
            ("Bulk".into(), TypeInfo::of::<[u32; 262144]>()),
        ]);
        // Keep the historical DMA declaration shape for the wire-format snapshots.
        if let Some(rp1_build::metadata::Instance::Dma(dma)) = d.proc1.instances.get_mut("dma") {
            dma.channels = None;
            dma.irq = None;
        }
        let hash = d.declaration_hash().unwrap();
        let note = wire::descriptor(&name, &version, &d, hash, [0; 20]).unwrap();
        assert_eq!(
            Note::parse(&note).unwrap().lab().is_some(),
            manifest.starts_with("lab/"),
            "{manifest}"
        );
        assert_eq!(
            format!("{:x}", Sha256::digest(wire::elf_note(&note))),
            expected,
            "{manifest}"
        );
    }
}

#[test]
fn large_block_and_malformed_region() {
    let mut d: Declaration = toml::from_str(
        r#"
startup_doorbell = 25
[proc0]
wait_timer = "ALARM0"
[proc1]
host_irq = true
doorbell = 27

[[shm]]
name="bulk"
kind="block"
core="proc1"
type="Bulk"
writer="both"
"#,
    )
    .unwrap();
    d.types
        .insert("Bulk".into(), TypeInfo::of::<[u32; 262144]>());
    let mut a = generate("test", "0.1.0", &d, [0; 32], [0; 20]).unwrap();
    let n = Note::parse(&a.note).unwrap();
    let region = n.get(rp1_proto::note::SHM_REGION).unwrap().value;
    let at = region.as_ptr() as usize - a.note.as_ptr() as usize;
    assert_eq!(d.ddr_size().unwrap(), 0x20_0000);
    // A valid CRC cannot hide an allocation that overlaps the area header.
    a.note[at + 8..at + 12].copy_from_slice(&0u32.to_le_bytes());
    let crc = rp1_proto::note::crc32(&a.note[32..]);
    a.note[20..24].copy_from_slice(&crc.to_le_bytes());
    assert!(Note::parse(&a.note).is_err());
}
/// The stock board DTB as the firmware hands it over: `bcm2712-rpi-cm5l-cm5io.dtb` (what the
/// firmware loads for a CM5 Lite on the CM5 IO board), plus `overlays/bcm2712d0.dtbo` when
/// `RP1_TEST_DTB_OVERLAY` names it. Skips (returns `None`) when `RP1_TEST_DTB` is unset.
/// Without a board DTB: every consumer whose assigned clock moves to SCMI also has
/// its stock assigned parent (audio_out: clk-rp1 PLL_AUDIO) replaced by a null phandle.
#[test]
fn scmi_assigned_clocks_drop_the_clk_rp1_parent() {
    let a = generate("test", "0.1.0", &declaration(), [0; 32], [0; 20]).unwrap();
    for (label, id) in rp1_build::overlay::BOARD_SCMI_ASSIGNED {
        let fragment = format!(
            "target = <&{label}>; __overlay__ {{ assigned-clocks = <&rp1_scmi_clocks {id}>; assigned-clock-parents = <0>; }}"
        );
        assert!(a.dts.contains(&fragment), "{label}");
    }
    assert!(
        rp1_build::overlay::BOARD_SCMI_ASSIGNED
            .iter()
            .any(|(l, _)| *l == "rp1_audio_out")
    );
}

fn stock_board_dtb(dir: &Path) -> Option<std::path::PathBuf> {
    let Some(base) = std::env::var_os("RP1_TEST_DTB").map(std::path::PathBuf::from) else {
        eprintln!("STATIC fixture unavailable: set RP1_TEST_DTB for integration check");
        return None;
    };
    assert!(
        base.is_file(),
        "RP1_TEST_DTB is not a file: {}",
        base.display()
    );
    let copy = dir.join("stock.dtb");
    fs::write(&copy, fs::read(&base).unwrap()).unwrap();
    if let Some(d0) = std::env::var_os("RP1_TEST_DTB_OVERLAY") {
        let out = dir.join("stock-d0.dtb");
        rp1_build::overlay::apply(&copy, Path::new(&d0), &out).unwrap();
        return Some(out);
    }
    Some(copy)
}

#[test]
fn overlay_applies_to_a_copy_of_the_stock_board_dtb() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(copy) = stock_board_dtb(tmp.path()) else {
        return;
    };
    let before = fs::read(&copy).unwrap();
    let source = tmp.path().join("app.dts");
    let overlay = tmp.path().join("app.dtbo");
    let merged = tmp.path().join("merged.dtb");
    let a = generate("test", "0.1.0", &declaration(), [0; 32], [0; 20]).unwrap();
    fs::write(&source, &a.dts).unwrap();
    rp1_build::overlay::compile(&source, &overlay).unwrap();
    rp1_build::overlay::apply(&copy, &overlay, &merged).unwrap();
    let decompile = |p: &Path| {
        let out = Command::new("dtc")
            .args(["-q", "-s", "-I", "dtb", "-O", "dts"])
            .arg(p)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    // The loader's pure-Rust apply gives the same tree as libfdt's fdtoverlay.
    let mut fdt = rp1_build::fdt::Fdt::parse(&before).unwrap();
    rp1_dt::overlay::apply(&mut fdt, &fs::read(&overlay).unwrap()).unwrap();
    let ours = tmp.path().join("ours.dtb");
    fs::write(&ours, fdt.to_bytes()).unwrap();
    let dts = decompile(&merged);
    assert_eq!(decompile(&ours), dts, "rp1-dt differs from fdtoverlay");
    assert!(dts.contains("rp1:link"));
    // rp1-mailbox stays bound (SCMI transport); no UIO node takes an interrupt.
    let base_dts = decompile(&copy);
    let mbox = |dts: &str| {
        dts.split("mailbox@8000 {")
            .nth(1)
            .unwrap()
            .split("};")
            .next()
            .unwrap()
            .to_string()
    };
    assert_eq!(
        mbox(&dts),
        mbox(&base_dts),
        "overlay must not touch rp1-mailbox"
    );
    assert!(!dts.contains("rp1:events"));
    for uio in dts.split("\"generic-uio\"").skip(1) {
        let body = &uio[..uio.find("};").unwrap()];
        assert!(
            !body.contains("interrupts"),
            "UIO node with interrupts: {body}"
        );
    }
    // Linux never gains pins: the merged reservation is a superset of the base one.
    let base_pins = rp1_build::overlay::reserved_gpios(&copy).unwrap();
    let merged_pins = rp1_build::overlay::reserved_gpios(&merged).unwrap();
    assert!(merged_pins.is_superset(&base_pins));
    assert_eq!(merged_pins, [14, 15, 22, 27].into());
    assert!(!merged_pins.contains(&0) && !merged_pins.contains(&1));

    let m = rp1_build::fdt::Fdt::parse(&fs::read(&merged).unwrap()).unwrap();
    let label = |l: &str| m.label(l).unwrap_or_else(|| panic!("no label {l}"));
    // Root and /reserved-memory are <2 1>: regs are 3 cells.
    assert_eq!(
        m.reg(m.find("/rp1-link@1f0040c000").unwrap()).unwrap(),
        [(0x1f_0040_c000, 0x4000)]
    );
    assert_eq!(
        m.reg(m.find("/reserved-memory/rp1-shm@22000000").unwrap())
            .unwrap(),
        [(0x2200_0000, 0x10_0000)]
    );
    // SCMI over rp1-mailbox channel 0 + shmem in shared SRAM, added by the overlay itself.
    let scmi = m.find("/firmware/scmi").expect("no /firmware/scmi");
    assert!(m.enabled(scmi));
    assert_eq!(m.strings(scmi, "compatible"), ["arm,scmi"]);
    assert_eq!(
        m.cells(scmi, "mboxes").unwrap(),
        [m.phandle_of(label("rp1_mbox")).unwrap(), 0]
    );
    let shmem = m.phandle(m.cells(scmi, "shmem").unwrap()[0]).unwrap();
    assert_eq!(m.strings(shmem, "compatible"), ["arm,scmi-shmem"]);
    assert_eq!(
        m.path(shmem),
        "/axi/pcie@1000120000/rp1/sram@400000/scmi@d7c0"
    );
    assert_eq!(m.cells(shmem, "reg").unwrap(), [0xd7c0, 0x100]);
    let clocks = m.find("/firmware/scmi/protocol@14").unwrap();
    assert_eq!(label("rp1_scmi_clocks"), clocks);
    // Every RP1 UART takes uartclk/apb_pclk from SCMI (ids 1 and 0), none from clk-rp1.
    let scmi_clk = m.phandle_of(clocks).unwrap();
    for uart in 0..=5 {
        let n = label(&format!("rp1_uart{uart}"));
        assert_eq!(m.cells(n, "clocks").unwrap(), [scmi_clk, 1, scmi_clk, 0]);
        assert_eq!(m.strings(n, "clock-names"), ["uartclk", "apb_pclk"]);
    }
    // clk-rp1, the stock RP1 firmware client (same mailbox channel) and PIO (needs that
    // client) are off.
    for l in ["rp1_clocks", "rp1_firmware", "rp1_fw_shmem"]
        .into_iter()
        .chain(
            rp1_build::overlay::BOARD_NEEDS_STOCK_FIRMWARE
                .iter()
                .copied(),
        )
    {
        assert!(!m.enabled(label(l)), "{l} still enabled");
    }
    // The blocks Linux owns stay enabled as in the stock DT, with their clocks on SCMI.
    for l in [
        "rp1_eth", "rp1_dma", "rp1_adc", "rp1_usb0", "rp1_usb1", "led_pwr", "cam0_reg",
    ] {
        assert!(m.enabled(label(l)), "{l} disabled");
    }
    for (l, ids) in rp1_build::overlay::BOARD_SCMI_CONSUMERS {
        let cells: Vec<u32> = ids.iter().flat_map(|i| [scmi_clk, *i]).collect();
        assert_eq!(m.cells(label(l), "clocks").unwrap(), cells, "{l}");
    }
    assert_eq!(
        m.cells(label("rp1_eth"), "clocks").unwrap(),
        [scmi_clk, 2, scmi_clk, 2, scmi_clk, 6, scmi_clk, 5]
    );
    assert_eq!(
        m.cells(label("rp1_pwm0"), "assigned-clocks").unwrap(),
        [scmi_clk, 8]
    );
    // Ethernet's PHY reset/IRQ and USB VBUS lines (32, 37, 42) are Linux's.
    assert!(![32, 37, 42].iter().any(|p| merged_pins.contains(p)));
    // Phandles of a clock specifier list (`clocks`, `assigned-clock*`); null entries have no
    // argument cells.
    let providers = |cells: &[u32]| {
        let mut out = Vec::new();
        let mut i = 0;
        while i < cells.len() {
            let ph = cells[i];
            out.push(ph);
            let args = if ph == 0 {
                0
            } else {
                let n = m
                    .phandle(ph)
                    .unwrap_or_else(|| panic!("dangling phandle {ph:#x}"));
                m.cells(n, "#clock-cells")
                    .unwrap_or_else(|| panic!("{} has no #clock-cells", m.path(n)))[0]
                    as usize
            };
            i += 1 + args;
        }
        out
    };
    const CLOCK_PROPS: [&str; 3] = ["clocks", "assigned-clocks", "assigned-clock-parents"];
    // A consumer moved to SCMI (enabled or not; audio_out is off in the stock DT)
    // keeps no reference to clk-rp1 in any clock property.
    let rp1_clk = m.phandle_of(label("rp1_clocks")).unwrap();
    let moved = rp1_build::overlay::BOARD_SCMI_CONSUMERS
        .iter()
        .map(|(l, _)| *l)
        .chain(
            rp1_build::overlay::BOARD_SCMI_ASSIGNED
                .iter()
                .map(|(l, _)| *l),
        );
    for l in moved {
        for prop in CLOCK_PROPS {
            if let Some(c) = m.cells(label(l), prop) {
                assert!(!providers(&c).contains(&rp1_clk), "{l} {prop} uses clk-rp1");
            }
        }
    }
    assert_eq!(
        m.cells(label("rp1_audio_out"), "assigned-clocks").unwrap(),
        [scmi_clk, 10]
    );
    assert_eq!(
        m.cells(label("rp1_audio_out"), "assigned-clock-parents")
            .unwrap(),
        [0]
    );
    // No enabled node outside the unserved video/SDIO set still uses clk-rp1.
    for (i, _) in m.nodes.iter().enumerate() {
        // Label tables hold path strings under the same property names.
        let path = m.path(i);
        if !m.enabled(i)
            || i == label("rp1_clocks")
            || path.starts_with("/__")
            || path == "/aliases"
        {
            continue;
        }
        for prop in CLOCK_PROPS {
            if let Some(c) = m.cells(i, prop) {
                assert!(
                    !providers(&c).contains(&rp1_clk),
                    "{} {prop} uses clk-rp1",
                    m.path(i)
                );
            }
        }
    }
    assert_eq!(m.cells(label("pcie2"), "brcm,tperst-clk-ms").unwrap(), [20]);
    // The overlay adds nothing for the old PoC DT's OpenAMP node.
    assert!(m.find("/openamp-address-space").is_none());
    let out = Command::new("dtc")
        .args(["-I", "dtb", "-O", "dts"])
        .arg(&overlay)
        .output()
        .unwrap();
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("__fixups__")
    );
    // The stock board DT has no ownership/pinctrl/reservation conflict, and the
    // loader's check (pins handed back + final conflicts) passes too.
    assert_eq!(
        rp1_build::overlay::final_conflicts(&fs::read(&merged).unwrap(), &a.note).unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        rp1_dt::check::check(&rp1_build::fdt::Fdt::parse(&before).unwrap(), &m, &a.note).unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(before, fs::read(&copy).unwrap());
}

/// Contents of every watched file (directories recursively), as Cargo's
/// `rerun-if-changed` would see them.
fn snapshot(paths: &[std::path::PathBuf]) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    fn walk(p: &Path, out: &mut Vec<(std::path::PathBuf, Vec<u8>)>) {
        if p.is_dir() {
            let mut entries: Vec<_> = fs::read_dir(p)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            entries.sort();
            for e in entries {
                walk(&e, out);
            }
        } else if let Ok(b) = fs::read(p) {
            out.push((p.to_path_buf(), b));
        }
    }
    let mut out = Vec::new();
    for p in paths {
        walk(p, &mut out);
    }
    out
}

#[test]
fn branch_commits_change_watched_git_paths() {
    // On a branch a commit rewrites the ref, not HEAD.
    if std::env::var_os("GIT_DIR").is_some() {
        // The code under test follows GIT_DIR (set by `git rebase -x`), not the temporary repo.
        eprintln!("skipped: GIT_DIR is set");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        // `git rebase -x` exports GIT_DIR and friends; without this the commands below would
        // run against the repository under test instead of the temporary one.
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("GIT_") {
                command.env_remove(name);
            }
        }
        let st = command
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            st.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&st.stderr)
        );
    };
    git(&["init", "-q", "-b", "feature/x"]);
    let mut n = 0;
    let mut commit = || {
        n += 1;
        fs::write(dir.join("main.rs"), format!("// {n}\n")).unwrap();
        git(&["add", "main.rs"]);
        git(&["commit", "-q", "-m", "c"]);
    };
    commit();
    for pack in [false, true] {
        if pack {
            git(&["pack-refs", "--all"]);
        }
        let paths = rp1_build::git_watch_paths(dir);
        let before = snapshot(&paths);
        commit();
        assert_ne!(before, snapshot(&paths), "pack={pack} paths={paths:?}");
    }
}

#[test]
fn pwm_resources_keep_pins_and_note_block_ids_without_channel_subownership() {
    let d: Declaration =
        toml::from_str("[proc0]\npwm0={channel0=12,channel2=18}\n[proc1]\npwm1={}").unwrap();
    let a = generate("test", "0.1.0", &d, [0; 32], [0; 20]).unwrap();
    assert!(a.dts.contains("gpio-reserved-ranges = <12 1 18 1>;"));
    assert_eq!(
        rp1_build::metadata::peripheral_id("PWM0").unwrap(),
        (ownership_kind::BLOCK, 48)
    );
    assert_eq!(
        rp1_build::metadata::peripheral_id("PWM1").unwrap(),
        (ownership_kind::BLOCK, 49)
    );
}

#[test]
fn dma_resource_is_a_controller_token_with_block_id_65() {
    let artifacts = |dma| {
        let d: Declaration = toml::from_str(&format!("[proc1]\ndma={dma}")).unwrap();
        generate("test", "0.1.0", &d, [0; 32], [0; 20]).unwrap()
    };
    let legacy = artifacts("{}");
    assert!(legacy.dts.contains("target = <&rp1_dma>"));
    for subset in ["{channels=[0,2]}", "{channels=[]}"] {
        let new = artifacts(subset);
        assert_eq!(legacy.dts, new.dts);
        assert_eq!(legacy.note, new.note);
    }
    let own = Note::parse(&legacy.note)
        .unwrap()
        .get(OWNERSHIP)
        .unwrap()
        .value;
    assert!(
        own[4..]
            .as_chunks::<4>()
            .0
            .contains(&[ownership_kind::BLOCK, 2, 65, 0])
    );
    assert_eq!(
        rp1_build::metadata::peripheral_id("DMA").unwrap(),
        (ownership_kind::BLOCK, 65)
    );
    assert_eq!(
        rp1_build::metadata::peripheral_type("DMA").unwrap(),
        "::rp1_hal::dma::Token"
    );
}

#[test]
fn pio_claim_round_trip_and_absent_codegen() {
    let absent = toml::from_str::<Declaration>("").unwrap();
    let old = generate("test", "0.1.0", &absent, [0; 32], [0; 20]).unwrap();
    let declared: Declaration =
        toml::from_str("[proc1]\npio={sms=[3,0],pins=[12,13,22,23]}").unwrap();
    let a = generate("test", "0.1.0", &declared, [0; 32], [0; 20]).unwrap();
    assert_eq!(declared.linux_resets(), absent.linux_resets());
    let envelope = wire::elf_note(&a.note);
    let desc = rp1_proto::note::descriptor(&envelope).unwrap();
    let note = Note::parse(desc).unwrap();
    let claims = &note.get(OWNERSHIP).unwrap().value[4..];
    assert_eq!(
        &claims[..20],
        &[
            1, 2, 12, 0, 1, 2, 13, 0, 1, 2, 22, 0, 1, 2, 23, 0, 2, 2, 66, 0,
        ]
    );
    assert!(a.dts.contains("gpio-reserved-ranges = <12 2 22 2>;"));
    assert_eq!(old.dts.matches("target = <&rp1_pio>").count(), 1);
    assert_eq!(a.dts.matches("target = <&rp1_pio>").count(), 1);
    let old_note = Note::parse(&old.note).unwrap();
    assert!(
        !old_note.get(OWNERSHIP).unwrap().value[4..]
            .as_chunks::<4>()
            .0
            .iter()
            .any(|c| c[0] == ownership_kind::BLOCK && c[2] == 66)
    );

    let clock =
        note.get(rp1_proto::note::CLOCK).unwrap().value.as_ptr() as usize - desc.as_ptr() as usize;
    let claim = claims.as_ptr() as usize - desc.as_ptr() as usize;
    for (offset, byte) in [
        (clock, 2),
        (clock + 1, 1),
        (claim + 2, 54),
        (claim + 6, 12),
        (claim + 17, 3),
        (claim + 20, ownership_kind::BLOCK),
    ] {
        let mut bad = desc.to_vec();
        bad[offset] = byte;
        let crc = rp1_proto::note::crc32(&bad[32..]);
        bad[20..24].copy_from_slice(&crc.to_le_bytes());
        assert!(Note::parse(&bad).is_err(), "offset {offset}, value {byte}");
    }
}
