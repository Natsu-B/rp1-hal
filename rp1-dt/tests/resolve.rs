//! STATIC: synthetic merged DTBs compiled by dtc, with a validated note descriptor.
use rp1_dt::{
    check::{self, Gpiomem, OnConflict, Plan, Policy, apply_plan, resolve},
    fdt::Fdt,
};
use rp1_proto::note::{self, ownership_kind};
use std::{fs, process::Command};

const RP1: &str = "/pcie@1000120000/rp1";

fn descriptor(entries: &[(u8, u16)]) -> Vec<u8> {
    let mut bytes = vec![0; 32];
    fn record(bytes: &mut Vec<u8>, kind: u16, v: &[u8]) {
        bytes.extend(kind.to_le_bytes());
        bytes.extend(
            u16::from(!matches!(kind, note::LINK | note::PLATFORM | note::SAFETY)).to_le_bytes(),
        );
        bytes.extend((v.len() as u32).to_le_bytes());
        bytes.extend(v);
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
    }
    let mut firmware = vec![1, b't', 1, b'1'];
    firmware.extend([0; 52]);
    record(&mut bytes, note::FIRMWARE, &firmware);
    record(&mut bytes, note::ENTRY, &[0; 20]);
    let mut own = (entries.len() as u32).to_le_bytes().to_vec();
    for (kind, id) in entries {
        own.extend([*kind, 1]);
        own.extend(id.to_le_bytes());
    }
    record(&mut bytes, note::OWNERSHIP, &own);
    record(&mut bytes, note::CLOCK, &[1, 0, 0, 0, 0]);
    record(&mut bytes, note::BOOT, &[0; 65]);
    let area = note::ShmArea {
        size: 0x10_0000,
        handoff: rp1_proto::HANDOFF,
        sram_end: rp1_proto::wire::REGION_START as u16,
        phys: rp1_proto::SHM_PHYS,
    };
    record(&mut bytes, note::SHM_AREA, &area.encode());
    record(
        &mut bytes,
        note::PLATFORM,
        &note::Platform {
            scmi_core: 0,
            scmi_priority: 6,
            wait_alarm: [None; 2],
        }
        .encode(),
    );
    record(
        &mut bytes,
        note::SAFETY,
        &note::SafetyRecord {
            outputs: false,
            lease: None,
        }
        .encode(),
    );
    bytes[..8].copy_from_slice(note::MAGIC);
    bytes[8..10].copy_from_slice(&note::VERSION.to_le_bytes());
    bytes[10] = 32;
    let len = bytes.len() as u32;
    bytes[12..16].copy_from_slice(&len.to_le_bytes());
    bytes[24] = 1;
    let crc = note::crc32(&bytes[32..]);
    bytes[20..24].copy_from_slice(&crc.to_le_bytes());
    note::Note::parse(&bytes).unwrap();
    bytes
}

fn fixture(extra: &str) -> (Fdt, Vec<u8>) {
    let tmp = tempfile::tempdir().unwrap();
    let dts = tmp.path().join("fixture.dts");
    let dtb = tmp.path().join("fixture.dtb");
    fs::write(
        &dts,
        format!("{}\n{extra}", include_str!("fixtures/resolve.dts")),
    )
    .unwrap();
    let result = Command::new("dtc")
        .args(["-@", "-q", "-I", "dts", "-O", "dtb", "-o"])
        .arg(&dtb)
        .arg(dts)
        .output()
        .expect("dtc required for synthetic DTB tests");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let mut fdt = Fdt::parse(&fs::read(dtb).unwrap()).unwrap();
    let note = descriptor(&[
        (ownership_kind::PIN, 8),
        (ownership_kind::PIN, 9),
        (ownership_kind::PIN, 10),
        (ownership_kind::PIN, 11),
        (ownership_kind::PIN, 22),
        (ownership_kind::BLOCK, 16),
    ]);
    set(&mut fdt, "/rp1-firmware", "rp1,note", note.clone());
    set(
        &mut fdt,
        "/rp1-firmware",
        "rp1,abi",
        u32::from(note::VERSION).to_be_bytes().into(),
    );
    (fdt, note)
}
fn set(fdt: &mut Fdt, path: &str, prop: &str, value: Vec<u8>) {
    let n = fdt.find(path).unwrap();
    fdt.set_prop(n, prop, value);
}
fn disables(plan: &Plan) -> &[check::Disable] {
    match plan {
        Plan::Disable(nodes) => nodes,
        Plan::Refuse(why) => panic!("unexpected refusal: {why:?}"),
    }
}
fn refusal(plan: Plan, text: &str) {
    let Plan::Refuse(why) = plan else {
        panic!("expected refusal, got {plan:?}");
    };
    assert!(why.iter().any(|why| why.contains(text)), "{why:?}");
}
fn uart3() -> &'static str {
    "&rp1_uart3 { status = \"okay\"; };"
}

#[test]
fn final_dtb_requires_the_matching_note_abi() {
    let (mut fdt, note) = fixture("");
    let check_abi = |tree: &Fdt| {
        check::final_conflicts(tree, &note)
            .unwrap()
            .iter()
            .any(|conflict| conflict == "/rp1-firmware rp1,abi differs from the ELF note")
    };
    assert!(!check_abi(&fdt));
    let node = fdt.find("/rp1-firmware").unwrap();
    fdt.remove_prop(node, "rp1,abi");
    assert!(check_abi(&fdt));
    set(
        &mut fdt,
        "/rp1-firmware",
        "rp1,abi",
        2u32.to_be_bytes().into(),
    );
    assert!(check_abi(&fdt));
    set(
        &mut fdt,
        "/rp1-firmware",
        "rp1,abi",
        u32::from(note::VERSION).to_be_bytes().into(),
    );
    assert!(!check_abi(&fdt));
}

#[test]
fn only_a_reservation_with_a_size_overlaps_the_shared_memory() {
    for (size, overlaps) in [(0, false), (0x1000, true)] {
        let (mut fdt, note) = fixture(&format!(
            "/ {{ reserved-memory {{ other@22001000 {{ reg = <0 0x22001000 {size:#x}>; }}; }}; }};"
        ));
        let memreserve = [0x2200_2000, 0x2200_0000 - size / 2];
        fdt.memreserve.extend(memreserve.map(|at| (at, size)));
        let conflicts = check::final_conflicts(&fdt, &note).unwrap();
        let found = |what: &str| {
            let overlap =
                |c: &&String| c.starts_with(what) && c.contains("overlaps the RP1 shared");
            conflicts.iter().filter(overlap).count()
        };
        assert_eq!(
            found("/reserved-memory/other@"),
            overlaps.into(),
            "{conflicts:?}"
        );
        assert_eq!(
            found("/memreserve/"),
            2 * usize::from(overlaps),
            "{conflicts:?}"
        );
    }
}

#[test]
fn uart3_overlay_conflicts_with_spi0_gpio8_gpio9_and_is_marked() {
    let (mut fdt, note) = fixture(&format!(
        "{} / {{ __symbols__ {{ aaa_fragment = \"{RP1}/serial@3c000\"; }}; }};",
        uart3()
    ));
    let original = fdt.to_bytes();
    let plan = resolve(&fdt, &note, Policy::default()).unwrap();
    assert_eq!(fdt.to_bytes(), original, "resolve is pure");
    let nodes = disables(&plan);
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].label.as_deref(), Some("rp1_uart3"));
    assert!(nodes[0].reasons.iter().any(|s| s.contains("GPIO8")));
    assert!(nodes[0].reasons.iter().any(|s| s.contains("GPIO9")));
    let before = fdt.clone();
    apply_plan(&before, &mut fdt, &note, Policy::default(), &plan).unwrap();
    let uart = fdt.label("rp1_uart3").unwrap();
    assert_eq!(fdt.prop(uart, "status"), Some(b"disabled\0".as_slice()));
    assert_eq!(fdt.prop(uart, "rp1,loader-disabled"), Some([].as_slice()));
    assert_eq!(
        fdt.strings(fdt.find("/rp1-firmware").unwrap(), "rp1,loader-disabled"),
        [format!("{RP1}/serial@3c000")]
    );
    let round_trip = Fdt::parse(&fdt.to_bytes()).unwrap();
    assert!(
        check::check(&before, &round_trip, &note)
            .unwrap()
            .is_empty()
    );
    assert!(disables(&resolve(&round_trip, &note, Policy::default()).unwrap()).is_empty());
}

#[test]
fn generic_groups_select_rp1_pins_like_pins() {
    // pinctrl-rp1 falls back to the generic binding, whose
    // `groups` names the one-pin groups gpio0..gpio53.
    let direct = "&rp1_gpio { grp: uart3-groups { function = \"uart3\"; groups = \"gpio8\", \"gpio9\"; }; }; \
        &rp1_uart3 { status = \"okay\"; pinctrl-0 = <&grp>; };";
    let child = "&rp1_gpio { grp: uart3-groups { tx { function = \"uart3\"; groups = \"gpio8\"; }; \
        rx { function = \"uart3\"; groups = \"gpio9\"; }; }; }; \
        &rp1_uart3 { status = \"okay\"; pinctrl-0 = <&grp>; };";
    for extra in [direct, child] {
        let (mut fdt, note) = fixture(extra);
        let plan = resolve(&fdt, &note, Policy::default()).unwrap();
        let nodes = disables(&plan);
        assert_eq!(nodes.len(), 1, "{extra}");
        assert_eq!(nodes[0].path, format!("{RP1}/serial@3c000"));
        for pin in ["GPIO8", "GPIO9"] {
            assert!(
                nodes[0].reasons.iter().any(|r| r.contains(pin)),
                "{nodes:?}"
            );
        }
        let before = fdt.clone();
        apply_plan(&before, &mut fdt, &note, Policy::default(), &plan).unwrap();
        let uart = fdt.label("rp1_uart3").unwrap();
        assert_eq!(fdt.prop(uart, "status"), Some(b"disabled\0".as_slice()));
        assert!(check::check(&before, &fdt, &note).unwrap().is_empty());
        // Refuse policy: the same conflict refuses, without touching the tree.
        let (mut fdt, note) = fixture(extra);
        let strict = Policy {
            on_conflict: OnConflict::Refuse,
            ..Policy::default()
        };
        let plan = resolve(&fdt, &note, strict).unwrap();
        refusal(
            plan.clone(),
            "configures RP1-owned GPIO9; on_conflict=refuse",
        );
        let before = fdt.clone();
        assert!(apply_plan(&before, &mut fdt, &note, strict, &plan).is_err());
        assert_eq!(fdt.to_bytes(), before.to_bytes());
        // The final-DTB check sees it too.
        assert!(!check::final_conflicts(&fdt, &note).unwrap().is_empty());
    }
    for extra in [
        // Pins Linux keeps, and the same group names on another controller.
        "&rp1_gpio { grp: g { function = \"gpio\"; groups = \"gpio23\"; }; }; / { user { pinctrl-0 = <&grp>; }; };",
        "/ { soc-pinctrl { soc_groups: g { function = \"uart3\"; groups = \"gpio8\", \"gpio9\"; }; }; \
            user { pinctrl-0 = <&soc_groups>; }; };",
    ] {
        let (fdt, note) = fixture(extra);
        assert!(
            disables(&resolve(&fdt, &note, Policy::default()).unwrap()).is_empty(),
            "{extra}"
        );
    }
    // A group name that is not an RP1 pin cannot be checked, so it refuses.
    let (fdt, note) = fixture(
        "&rp1_gpio { grp: g { function = \"gpio\"; groups = \"spi0_grp\"; }; }; / { user { pinctrl-0 = <&grp>; }; };",
    );
    refusal(
        resolve(&fdt, &note, Policy::default()).unwrap(),
        "unknown RP1 pin group spi0_grp",
    );
    let (fdt, note) =
        fixture("&rp1_gpio { grp: g { groups = [01]; }; }; / { user { pinctrl-0 = <&grp>; }; };");
    assert!(resolve(&fdt, &note, Policy::default()).is_err());
}

#[test]
fn groups_muxing_an_rp1_instance_onto_linux_pins_conflict() {
    // GPIO7 is not RP1's, but spi0 (RP1-owned) on it is SPI0 CS1, and
    // the instance sees inputs selected on several pins ORed.
    let user = "/ { user { pinctrl-0 = <&grp>; }; };";
    for group in [
        "function = \"spi0\"; pins = \"gpio7\";",
        "function = \"spi0\"; groups = \"gpio7\";",
        "function = \"alt0\"; pins = \"gpio7\";",
        "function = \"spi0\"; brcm,pins = <7>;",
    ] {
        let (mut fdt, note) = fixture(&format!("&rp1_gpio {{ grp: g {{ {group} }}; }}; {user}"));
        let plan = resolve(&fdt, &note, Policy::default()).unwrap();
        let nodes = disables(&plan);
        assert_eq!(nodes.len(), 1, "{group}");
        assert_eq!(nodes[0].path, "/user");
        assert!(
            nodes[0].reasons[0].contains("muxes GPIO7 to ")
                && nodes[0].reasons[0].contains("a signal of RP1-owned rp1_spi0"),
            "{nodes:?}"
        );
        let before = fdt.clone();
        apply_plan(&before, &mut fdt, &note, Policy::default(), &plan).unwrap();
        let strict = Policy {
            on_conflict: OnConflict::Refuse,
            ..Policy::default()
        };
        let (fdt, note) = fixture(&format!("&rp1_gpio {{ grp: g {{ {group} }}; }}; {user}"));
        refusal(
            resolve(&fdt, &note, strict).unwrap(),
            "rp1_spi0; on_conflict=refuse",
        );
    }
    // The review's case: Linux GPIO10/11 as i2c1 while RP1 owns i2c1 on GPIO2/3.
    let i2c1 = descriptor(&[
        (ownership_kind::PIN, 2),
        (ownership_kind::PIN, 3),
        (ownership_kind::BLOCK, 33),
    ]);
    let (mut fdt, _) = fixture(
        "&rp1_gpio { gpio-reserved-ranges = <2 2>; grp: g { function = \"i2c1\"; pins = \"gpio10\", \"gpio11\"; }; }; \
         / { user { pinctrl-0 = <&grp>; }; pcie@1000120000 { rp1 { rp1_i2c1: i2c@74000 { status = \"disabled\"; }; }; }; };",
    );
    set(&mut fdt, "/rp1-firmware", "rp1,note", i2c1.clone());
    let plan = resolve(&fdt, &i2c1, Policy::default()).unwrap();
    let nodes = disables(&plan);
    assert_eq!(nodes.len(), 1);
    for pin in ["GPIO10", "GPIO11"] {
        assert!(
            nodes[0].reasons.iter().any(|r| r.contains(&format!(
                "muxes {pin} to i2c1, a signal of RP1-owned rp1_i2c1"
            ))),
            "{nodes:?}"
        );
    }
    for group in [
        // Another instance, a function the pin does not have, plain GPIO, an owned instance's
        // function on a group of another controller.
        "&rp1_gpio { grp: g { function = \"uart2\"; pins = \"gpio7\"; }; };",
        "&rp1_gpio { grp: g { function = \"spi0\"; pins = \"gpio24\"; }; };",
        "&rp1_gpio { grp: g { function = \"gpio\"; pins = \"gpio7\"; }; };",
        "&rp1_gpio { grp: g { function = \"alt5\"; pins = \"gpio7\"; }; };",
        "/ { soc-pinctrl { grp: g { function = \"spi0\"; pins = \"gpio7\"; }; }; };",
    ] {
        let (fdt, note) = fixture(&format!("{group} {user}"));
        assert!(
            disables(&resolve(&fdt, &note, Policy::default()).unwrap()).is_empty(),
            "{group}"
        );
    }
    // A malformed function on an RP1 group cannot be checked: it refuses, not aborts.
    let (fdt, note) = fixture(&format!(
        "&rp1_gpio {{ grp: g {{ function = [01]; pins = \"gpio7\"; }}; }}; {user}"
    ));
    refusal(
        resolve(&fdt, &note, Policy::default()).unwrap(),
        "unverifiable function",
    );
}

#[test]
fn gpio_led_singular_plural_and_mixed_controller_specifiers() {
    for prop in ["gpios", "gpio", "reset-gpios", "enable-gpio"] {
        let (fdt, note) = fixture(&format!(
            "/ {{ leds {{ compatible = \"gpio-leds\"; led {{ {prop} = <0 &other_gpio 22 0 0 &rp1_gpio 22 1>; }}; }}; }};"
        ));
        let plan = resolve(&fdt, &note, Policy::default()).unwrap();
        let nodes = disables(&plan);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].path, "/leds/led");
        assert!(nodes[0].reasons[0].contains("GPIO22"));
    }
}

#[test]
fn gpio_hog_and_instance_are_disabled() {
    let (fdt, note) = fixture(
        "&rp1_gpio { hog { gpio-hog; gpios = <22 0>; output-high; }; }; &rp1_spi0 { status = \"okay\"; };",
    );
    let plan = resolve(&fdt, &note, Policy::default()).unwrap();
    let nodes = disables(&plan);
    assert_eq!(nodes.len(), 2);
    assert!(
        nodes
            .iter()
            .any(|n| n.reasons.iter().any(|r| r.contains("hogs GPIO22")))
    );
    assert!(nodes.iter().any(|n| {
        n.reasons
            .iter()
            .any(|r| r.contains("RP1-owned block rp1_spi0"))
    }));
}

#[test]
fn console_direct_alias_and_ancestors_are_protected() {
    for stdout in [
        "serial3:115200n8".to_owned(),
        format!("{RP1}/serial@3c000:115200n8"),
    ] {
        let (fdt, note) = fixture(&format!(
            "{} / {{ chosen {{ stdout-path = \"{stdout}\"; }}; }};",
            uart3()
        ));
        refusal(
            resolve(&fdt, &note, Policy::default()).unwrap(),
            "console stdout-path",
        );
    }
    let (fdt, note) = fixture(
        "/ { console-bus { pinctrl-0 = <&uart3_pins>; console {}; }; chosen { stdout-path = \"/console-bus/console\"; }; };",
    );
    refusal(
        resolve(&fdt, &note, Policy::default()).unwrap(),
        "console stdout-path",
    );
}

#[test]
fn all_design_protected_nodes_and_their_ancestors_refuse() {
    for path in [
        "/",
        "/pcie@1000120000",
        RP1,
        &format!("{RP1}/gpio@d0000"),
        &format!("{RP1}/ethernet@100000"),
        &format!("{RP1}/usb@200000"),
        &format!("{RP1}/usb@300000"),
        &format!("{RP1}/pio@178000"),
        "/reserved-memory",
        "/reserved-memory/scratch@21000000",
        "/rp1-firmware",
        "/rp1-link@1f0040c000",
        "/firmware",
        "/firmware/scmi",
        "/firmware/scmi/protocol@14",
        "/scmi-shmem",
    ] {
        let (mut fdt, note) = fixture("");
        set(&mut fdt, path, "status", b"okay\0".to_vec());
        let handle = fdt.phandle_of(fdt.label("uart3_pins").unwrap()).unwrap();
        set(&mut fdt, path, "pinctrl-0", handle.to_be_bytes().to_vec());
        refusal(
            resolve(&fdt, &note, Policy::default()).unwrap(),
            "protected:",
        );
    }
}

#[test]
fn board_linux_blocks_from_the_shared_table_are_protected() {
    // rp1-build rejects declaring these; the loader protects the same labels.
    for (block, label) in rp1_proto::board::LINUX_BLOCKS {
        let (mut fdt, note) = fixture("");
        let n = fdt
            .label(label)
            .unwrap_or_else(|| panic!("fixture lacks {label} ({block})"));
        fdt.set_prop(n, "status", b"okay\0".to_vec());
        let handle = fdt.phandle_of(fdt.label("uart3_pins").unwrap()).unwrap();
        fdt.set_prop(n, "pinctrl-0", handle.to_be_bytes().to_vec());
        refusal(
            resolve(&fdt, &note, Policy::default()).unwrap(),
            // pcie2 is also the ancestor of the other blocks, so it may carry their reason.
            "protected: board Linux block rp1_",
        );
    }
}

#[test]
fn gpiomem_identified_by_compatible_and_reg_not_path() {
    let (mut fdt, note) = fixture(
        "/ { arbitrary-container { #address-cells = <2>; #size-cells = <2>; mapping { compatible = \"vendor,other\", \"raspberrypi,gpiomem\"; reg = <0xc0 0x400d0000 0 0x30000>; }; soc-mapping { compatible = \"raspberrypi,gpiomem\"; reg = <0 0x7e200000 0 0x1000>; }; }; };",
    );
    let plan = resolve(&fdt, &note, Policy::default()).unwrap();
    assert_eq!(disables(&plan).len(), 1);
    assert_eq!(disables(&plan)[0].path, "/arbitrary-container/mapping");
    let before = fdt.clone();
    apply_plan(&before, &mut fdt, &note, Policy::default(), &plan).unwrap();
    assert!(fdt.enabled(fdt.find("/arbitrary-container/soc-mapping").unwrap()));
    assert!(disables(&resolve(&fdt, &note, Policy::default()).unwrap()).is_empty());
}

#[test]
fn gpiomem_absent_kept_or_no_owned_pins() {
    let (fdt, note) = fixture("");
    assert!(disables(&resolve(&fdt, &note, Policy::default()).unwrap()).is_empty());
    let (mut fdt, note) = fixture(
        "/ { renamed { compatible = \"raspberrypi,gpiomem\"; reg = <0xc0 0x400d0000 0x30000>; }; };",
    );
    assert!(
        disables(
            &resolve(
                &fdt,
                &note,
                Policy {
                    gpiomem: Gpiomem::Keep,
                    ..Policy::default()
                }
            )
            .unwrap()
        )
        .is_empty()
    );
    let empty = descriptor(&[]);
    set(&mut fdt, "/rp1-firmware", "rp1,note", empty.clone());
    assert!(disables(&resolve(&fdt, &empty, Policy::default()).unwrap()).is_empty());
}

#[test]
fn strict_mode_refuses_without_applying_partial_plan() {
    let (mut fdt, note) = fixture(uart3());
    let policy = Policy {
        on_conflict: OnConflict::Refuse,
        ..Policy::default()
    };
    let plan = resolve(&fdt, &note, policy).unwrap();
    refusal(plan.clone(), "on_conflict=refuse");
    let before = fdt.clone();
    assert!(apply_plan(&before, &mut fdt, &note, policy, &plan).is_err());
    assert_eq!(fdt.to_bytes(), before.to_bytes());
    let (fdt, note) = fixture("");
    assert!(disables(&resolve(&fdt, &note, policy).unwrap()).is_empty());
}

#[test]
fn strict_mode_still_disables_gpiomem_by_policy_only() {
    // The stock board DTB always has gpiomem@d0000: refuse must not turn the default gpiomem
    // policy into a refusal, or every refuse build would halt without any conflict.
    let gpiomem = "/ { gpiomem { compatible = \"raspberrypi,gpiomem\"; reg = <0xc0 0x400d0000 0x30000>; }; };";
    let policy = Policy {
        on_conflict: OnConflict::Refuse,
        ..Policy::default()
    };
    let (mut fdt, note) = fixture(gpiomem);
    let plan = resolve(&fdt, &note, policy).unwrap();
    let nodes = disables(&plan);
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].path, "/gpiomem");
    assert!(nodes[0].policy_only);
    let before = fdt.clone();
    apply_plan(&before, &mut fdt, &note, policy, &plan).unwrap();
    // A real conflict next to it still refuses the whole boot.
    let (fdt, note) = fixture(&format!("{} {gpiomem}", uart3()));
    refusal(resolve(&fdt, &note, policy).unwrap(), "on_conflict=refuse");
    // A gpiomem node that is also a GPIO consumer is a conflict, so refuse refuses it.
    let (fdt, note) = fixture(
        "/ { gpiomem { compatible = \"raspberrypi,gpiomem\"; reg = <0xc0 0x400d0000 0x30000>; gpios = <&rp1_gpio 22 0>; }; };",
    );
    refusal(resolve(&fdt, &note, policy).unwrap(), "on_conflict=refuse");
}

#[test]
fn no_conflicts_and_non_rp1_groups_or_gpios_are_untouched() {
    let (mut fdt, note) = fixture(
        "/ { user { pinctrl-0 = <&soc_pins>; gpios = <&other_gpio 8 0 0 &rp1_gpio 23 0>; }; bus { status = \"disabled\"; child { pinctrl-0 = <&uart3_pins>; }; }; };",
    );
    let plan = resolve(&fdt, &note, Policy::default()).unwrap();
    assert!(disables(&plan).is_empty());
    let before = fdt.clone();
    apply_plan(&before, &mut fdt, &note, Policy::default(), &plan).unwrap();
    assert_eq!(fdt.to_bytes(), before.to_bytes());
}

#[test]
fn policy_defaults_explicit_values_and_invalid_values() {
    let (mut fdt, _) = fixture("");
    assert_eq!(Policy::from_fdt(&fdt).unwrap(), Policy::default());
    set(
        &mut fdt,
        "/rp1-firmware",
        "rp1,on-conflict",
        b"refuse\0".to_vec(),
    );
    set(&mut fdt, "/rp1-firmware", "rp1,gpiomem", b"keep\0".to_vec());
    assert_eq!(
        Policy::from_fdt(&fdt).unwrap(),
        Policy {
            on_conflict: OnConflict::Refuse,
            gpiomem: Gpiomem::Keep
        }
    );
    for v in [
        b"unknown\0".to_vec(),
        b"disable".to_vec(),
        vec![],
        b"disable\0refuse\0".to_vec(),
        vec![255, 0],
    ] {
        set(&mut fdt, "/rp1-firmware", "rp1,gpiomem", v);
        assert!(Policy::from_fdt(&fdt).is_err());
    }
}

#[test]
fn interrupt_users_of_rp1_owned_pins_are_disabled() {
    // Interrupts on rp1_gpio, direct, inherited and interrupts-extended.
    let intc = "/ { other_intc: other-intc { interrupt-controller; #interrupt-cells = <1>; }; };";
    for (extra, path, why) in [
        (
            "/ { user { interrupt-parent = <&rp1_gpio>; interrupts = <22 8>; }; };",
            "/user",
            "/user interrupts uses GPIO22",
        ),
        (
            "/ { bus { interrupt-parent = <&rp1_gpio>; user { interrupts = <23 8 9 8>; }; }; };",
            "/bus/user",
            "/bus/user interrupts uses GPIO9",
        ),
        (
            "/ { user { interrupts-extended = <&other_intc 1 &rp1_gpio 10 8>; }; };",
            "/user",
            "/user interrupts-extended uses GPIO10",
        ),
    ] {
        let (fdt, note) = fixture(&format!("{intc} {extra}"));
        let plan = resolve(&fdt, &note, Policy::default()).unwrap();
        let nodes = disables(&plan);
        assert_eq!(nodes.len(), 1, "{extra}");
        assert_eq!(nodes[0].path, path);
        assert!(
            nodes[0].reasons.iter().any(|r| r.contains(why)),
            "{nodes:?}"
        );
    }
    for extra in [
        // Pins Linux keeps, another controller, a disabled user, the extended form winning.
        "/ { user { interrupt-parent = <&rp1_gpio>; interrupts = <23 8>; }; };",
        "/ { user { interrupt-parent = <&other_intc>; interrupts = <22>; }; };",
        "/ { user { status = \"disabled\"; interrupt-parent = <&rp1_gpio>; interrupts = <22 8>; }; };",
        "/ { user { interrupt-parent = <&rp1_gpio>; interrupts = <22 8>; interrupts-extended = <&other_intc 22>; }; };",
        "/ { user { interrupts-extended = <0xfffffffe 22 8>; }; };",
    ] {
        let (fdt, note) = fixture(&format!("{intc} {extra}"));
        assert!(
            disables(&resolve(&fdt, &note, Policy::default()).unwrap()).is_empty(),
            "{extra}"
        );
    }
    let (fdt, note) =
        fixture("/ { user { interrupt-parent = <&rp1_gpio>; interrupts = <22>; }; };");
    assert!(resolve(&fdt, &note, Policy::default()).is_err());
    let (fdt, note) =
        fixture("/ { user { interrupts-extended = <0xfffffffe 0 &rp1_gpio 22 8>; }; };");
    refusal(
        resolve(&fdt, &note, Policy::default()).unwrap(),
        "may name rp1_gpio",
    );
}

#[test]
fn interrupt_parent_is_found_as_linux_of_irq_find_parent_does() {
    // Without its own interrupt-parent, a node's parent is the nearest
    // ancestor with #interrupt-cells, or the target of the nearest interrupt-parent.
    let intc = "/ { other_intc: other-intc { interrupt-controller; #interrupt-cells = <1>; }; };";
    // (a) A child of rp1_gpio inherits rp1_gpio itself, not the bus's interrupt-parent.
    let (fdt, note) = fixture(&format!(
        "{intc} / {{ pcie@1000120000 {{ rp1 {{ interrupt-parent = <&other_intc>; \
         gpio@d0000 {{ user {{ interrupts = <22 8>; }}; }}; }}; }}; }};"
    ));
    let plan = resolve(&fdt, &note, Policy::default()).unwrap();
    let nodes = disables(&plan);
    assert_eq!(nodes.len(), 1, "{nodes:?}");
    assert_eq!(nodes[0].path, format!("{RP1}/gpio@d0000/user"));
    assert!(nodes[0].reasons[0].contains("interrupts uses GPIO22"));
    // (b) An interrupt controller in between (a GPIO expander) is the parent, although an
    // ancestor names rp1_gpio: one cell, not an rp1_gpio specifier, and no conflict.
    let expander = format!(
        "{intc} / {{ bus {{ interrupt-parent = <&rp1_gpio>; \
         expander {{ interrupt-controller; #interrupt-cells = <1>; user {{ interrupts = <22>; }}; }}; }}; }};"
    );
    let (fdt, note) = fixture(&expander);
    assert!(disables(&resolve(&fdt, &note, Policy::default()).unwrap()).is_empty());
    // An interrupt-parent pointing at a node without #interrupt-cells continues from there.
    let (fdt, note) = fixture(&format!(
        "{intc} / {{ nexus: nexus {{ interrupt-parent = <&rp1_gpio>; }}; user {{ interrupt-parent = <&nexus>; interrupts = <22 8>; }}; }};"
    ));
    assert_eq!(
        disables(&resolve(&fdt, &note, Policy::default()).unwrap())[0].path,
        "/user"
    );
    // A dangling interrupt-parent has no parent, and a phandle cycle terminates.
    for extra in [
        "/ { user { interrupt-parent = <0xfffffffe>; interrupts = <22 8>; }; };",
        "/ { a: a { interrupt-parent = <&b>; }; b: b { interrupt-parent = <&a>; }; user { interrupt-parent = <&a>; interrupts = <22 8>; }; };",
    ] {
        let (fdt, note) = fixture(extra);
        assert!(
            disables(&resolve(&fdt, &note, Policy::default()).unwrap()).is_empty(),
            "{extra}"
        );
    }
}

#[test]
fn console_on_an_rp1_owned_uart_refuses() {
    // The overlay has already disabled the owned UART, so no node has a
    // conflict reason; the console would vanish without a marker.
    let owned = descriptor(&[
        (ownership_kind::PIN, 8),
        (ownership_kind::PIN, 9),
        (ownership_kind::PIN, 10),
        (ownership_kind::PIN, 11),
        (ownership_kind::PIN, 22),
        (ownership_kind::BLOCK, 16),
        (ownership_kind::BLOCK, 3),
    ]);
    for console in ["serial3:115200n8", "/pcie@1000120000/rp1/serial@3c000"] {
        let (mut fdt, _) = fixture(&format!(
            "/ {{ chosen {{ stdout-path = \"{console}\"; }}; }};"
        ));
        set(&mut fdt, "/rp1-firmware", "rp1,note", owned.clone());
        refusal(
            resolve(&fdt, &owned, Policy::default()).unwrap(),
            "console stdout-path is /pcie@1000120000/rp1/serial@3c000 (rp1_uart3), which RP1 owns",
        );
    }
    // A console on a UART RP1 does not own is fine.
    let (fdt, note) = fixture("/ { chosen { stdout-path = \"serial3:115200n8\"; }; };");
    assert!(disables(&resolve(&fdt, &note, Policy::default()).unwrap()).is_empty());
}

#[test]
fn malformed_rp1_data_returns_errors() {
    for extra in [
        "/ { user { gpios = <&rp1_gpio 22>; }; };",
        "&rp1_gpio { #gpio-cells = <0xffffffff>; };",
        "&rp1_gpio { gpio-reserved-ranges = <0 0xffffffff>; };",
        "&rp1_gpio { gpio-reserved-ranges = [01]; };",
        "/ { mapping { compatible = \"raspberrypi,gpiomem\"; reg = [01]; }; };",
    ] {
        let (fdt, note) = fixture(extra);
        assert!(resolve(&fdt, &note, Policy::default()).is_err(), "{extra}");
    }
}

#[test]
fn dt_defects_unrelated_to_rp1_do_not_stop_the_boot() {
    // Linux ignores these, so the loader must not halt on them.
    for extra in [
        "/ { user { gpios = [01]; }; };",
        "/ { user { gpios = <0xfffffffe 22 0>; }; };",
        "/ { bad_gpio: bad-gpio { gpio-controller; }; user { gpios = <&bad_gpio 1 2>; }; };",
        "/ { bad_gpio: bad-gpio { gpio-controller; #gpio-cells = <0>; }; user { reset-gpios = <&bad_gpio 1 2>; }; };",
        "/ { user { cs-gpios = <&other_gpio 1 2>; }; };",
        "/ { user { pinctrl-0 = <0xfffffffe>; }; };",
        "/ { user { pinctrl-0 = [01]; }; };",
    ] {
        let (fdt, note) = fixture(extra);
        assert!(
            disables(&resolve(&fdt, &note, Policy::default()).unwrap()).is_empty(),
            "{extra}"
        );
        // Next to a real conflict they are still ignored: only the conflict is disabled.
        let (fdt, note) = fixture(&format!("{} {extra}", uart3()));
        let plan = resolve(&fdt, &note, Policy::default()).unwrap();
        let nodes = disables(&plan);
        assert_eq!(nodes.len(), 1, "{extra}");
        assert_eq!(nodes[0].path, format!("{RP1}/serial@3c000"), "{extra}");
    }
}

#[test]
fn legacy_numeric_function_on_unowned_pins_is_translated_and_accepted() {
    // Like Raspberry Pi OS `spi1-1cs` (GPIO19-21 ALT4, GPIO18 output) and `pwm` (GPIO18 ALT5):
    // pinctrl-rp1 maps them to spi1, gpio and pwm0, none of which RP1 owns here.
    let groups = "spi1_grp: spi1 { brcm,pins = <19 20 21>; brcm,function = <3>; }; \
                  cs_grp: cs { brcm,pins = <18>; brcm,function = <1>; }; \
                  pwm_grp: pwm { brcm,pins = <18 19>; brcm,function = <2 2>; };";
    let (fdt, note) = fixture(&format!(
        "&rp1_gpio {{ {groups} }}; / {{ spi-user {{ pinctrl-0 = <&spi1_grp &cs_grp>; }}; \
         pwm-user {{ pinctrl-0 = <&pwm_grp>; }}; }};"
    ));
    assert!(disables(&resolve(&fdt, &note, Policy::default()).unwrap()).is_empty());
}

#[test]
fn legacy_numeric_function_conflicts_like_a_function_name() {
    let user = "/ { user { pinctrl-0 = <&grp>; }; };";
    for (group, why) in [
        // An RP1-owned pin conflicts whatever the function.
        (
            "brcm,pins = <10>; brcm,function = <1>;",
            "configures RP1-owned GPIO10",
        ),
        // GPIO7 ALT0 is spi0, a signal of the RP1-owned SPI0.
        (
            "brcm,pins = <7>; brcm,function = <4>;",
            "muxes GPIO7 to spi0, a signal of RP1-owned",
        ),
    ] {
        let (fdt, note) = fixture(&format!("&rp1_gpio {{ grp: g {{ {group} }}; }}; {user}"));
        let plan = resolve(&fdt, &note, Policy::default()).unwrap();
        let nodes = disables(&plan);
        assert_eq!(nodes.len(), 1, "{group}");
        assert_eq!(nodes[0].path, "/user", "{group}");
        assert!(
            nodes[0].reasons.iter().any(|r| r.contains(why)),
            "{:?}",
            nodes[0].reasons
        );
    }
    // The `pwm` overlay's GPIO18 ALT5 is pwm0: refused when RP1 owns PWM0.
    let (mut fdt, _) = fixture(&format!(
        "/ {{ rp1_pwm0: pwm {{ status = \"disabled\"; }}; }}; \
         &rp1_gpio {{ grp: g {{ brcm,pins = <18>; brcm,function = <2>; }}; }}; {user}"
    ));
    let note = descriptor(&[(ownership_kind::BLOCK, 48)]);
    set(&mut fdt, "/rp1-firmware", "rp1,note", note.clone());
    let plan = resolve(&fdt, &note, Policy::default()).unwrap();
    assert!(
        disables(&plan)
            .iter()
            .any(|d| d.reasons.iter().any(|r| r.contains("muxes GPIO18 to pwm0"))),
        "{plan:?}"
    );
}

#[test]
fn unmapped_legacy_function_and_malformed_function_refuse_instead_of_passing() {
    // pinctrl-rp1 has no ALT1 on GPIO18 and no FSEL 8; a malformed `function` must not abort.
    let user = "/ { user { pinctrl-0 = <&grp>; }; };";
    for (group, why) in [
        (
            "brcm,pins = <18>; brcm,function = <5>;",
            "legacy brcm,function 5 on GPIO18 has no pinctrl-rp1 function",
        ),
        (
            "brcm,pins = <7 12>; brcm,function = <4 8>;",
            "legacy brcm,function 8 on GPIO12",
        ),
        (
            "function = [01 02]; pins = \"gpio7\";",
            "unverifiable function",
        ),
    ] {
        let (fdt, note) = fixture(&format!("&rp1_gpio {{ grp: g {{ {group} }}; }}; {user}"));
        refusal(resolve(&fdt, &note, Policy::default()).unwrap(), why);
    }
    // One pin listed twice with two functions: only one of them could be checked.
    for functions in ["<1 2>", "<1 8>"] {
        let (fdt, note) = fixture(&format!(
            "&rp1_gpio {{ grp: g {{ brcm,pins = <18 18>; brcm,function = {functions}; }}; }}; {user}"
        ));
        let err = resolve(&fdt, &note, Policy::default()).unwrap_err();
        assert!(err.contains("gives GPIO18 two functions"), "{err}");
    }
    let (fdt, note) = fixture(&format!(
        "&rp1_gpio {{ grp: g {{ brcm,pins = <18 18>; brcm,function = <1 1>; }}; }}; {user}"
    ));
    resolve(&fdt, &note, Policy::default()).unwrap();
    let (fdt, note) = fixture(&format!(
        "&rp1_gpio {{ grp: g {{ brcm,pins = <7 12 13>; brcm,function = <4 4>; }}; }}; {user}"
    ));
    let err = resolve(&fdt, &note, Policy::default()).unwrap_err();
    assert!(
        err.contains("brcm,function must have 1 or 3 entries"),
        "{err}"
    );
}

#[test]
fn unparseable_lists_that_may_name_rp1_gpio_refuse() {
    for (extra, why) in [
        (
            "/ { user { gpios = <0xfffffffe 0 &rp1_gpio 22 0>; }; };",
            "may name rp1_gpio",
        ),
        (
            "/ { bad_gpio: bad-gpio { gpio-controller; }; user { gpios = <&bad_gpio 1 &rp1_gpio 22 0>; }; };",
            "may name rp1_gpio",
        ),
        (
            "/ { user { gpios = <&rp1_gpio 22 0>, [01]; }; };",
            "malformed GPIO list may name rp1_gpio",
        ),
        (
            "/ { user { pinctrl-0 = <&uart3_pins>, [01]; }; };",
            "malformed pinctrl list names an RP1 pin group",
        ),
    ] {
        let (fdt, note) = fixture(extra);
        refusal(resolve(&fdt, &note, Policy::default()).unwrap(), why);
    }
}

#[test]
fn unresolvable_console_matters_only_when_something_would_be_disabled() {
    for console in ["missing-alias", "/missing", "serial9:115200n8"] {
        let chosen = format!("/ {{ chosen {{ stdout-path = \"{console}\"; }}; }};");
        let (fdt, note) = fixture(&chosen);
        assert!(
            disables(&resolve(&fdt, &note, Policy::default()).unwrap()).is_empty(),
            "{console}"
        );
        let (fdt, note) = fixture(&format!("{} {chosen}", uart3()));
        refusal(
            resolve(&fdt, &note, Policy::default()).unwrap(),
            "cannot tell whether a disable would remove the Linux console",
        );
        // The gpiomem policy disable alone is not a reason to stop.
        let gpiomem = "/ { gpiomem { compatible = \"raspberrypi,gpiomem\"; reg = <0xc0 0x400d0000 0x30000>; }; };";
        let (fdt, note) = fixture(&format!("{gpiomem} {chosen}"));
        let plan = resolve(&fdt, &note, Policy::default()).unwrap();
        let nodes = disables(&plan);
        assert_eq!(nodes.len(), 1, "{console}");
        assert!(nodes[0].policy_only && nodes[0].path == "/gpiomem");
        let (fdt, note) = fixture(&format!("{gpiomem} {} {chosen}", uart3()));
        refusal(
            resolve(&fdt, &note, Policy::default()).unwrap(),
            "cannot tell whether a disable would remove the Linux console",
        );
    }
}

#[test]
fn recheck_rejects_missing_reservations_and_note_mismatch() {
    let (mut fdt, note) = fixture("");
    set(
        &mut fdt,
        &format!("{RP1}/gpio@d0000"),
        "gpio-reserved-ranges",
        Vec::new(),
    );
    refusal(
        resolve(&fdt, &note, Policy::default()).unwrap(),
        "not in gpio-reserved-ranges",
    );
    let (mut fdt, note) = fixture(uart3());
    set(&mut fdt, "/rp1-firmware", "rp1,note", vec![0]);
    refusal(
        resolve(&fdt, &note, Policy::default()).unwrap(),
        "differs from the ELF note",
    );
    assert!(resolve(&fdt, &[0], Policy::default()).is_err());
}

#[test]
fn apply_rejects_stale_plan_and_reservation_shrink_without_mutation() {
    let (mut fdt, note) = fixture(uart3());
    let plan = resolve(&fdt, &note, Policy::default()).unwrap();
    let before = fdt.clone();
    assert!(
        apply_plan(
            &before,
            &mut fdt,
            &note,
            Policy::default(),
            &Plan::Disable(Vec::new())
        )
        .is_err()
    );
    assert_eq!(fdt.to_bytes(), before.to_bytes());
    let mut base = fdt.clone();
    let n = base.label("rp1_gpio").unwrap();
    base.set_prop(
        n,
        "gpio-reserved-ranges",
        [8u32, 4, 22, 2]
            .into_iter()
            .flat_map(u32::to_be_bytes)
            .collect(),
    );
    let err = apply_plan(&base, &mut fdt, &note, Policy::default(), &plan).unwrap_err();
    assert!(err.contains("back to Linux"));
    assert_eq!(fdt.to_bytes(), before.to_bytes());
}

#[test]
fn legacy_pin_groups_and_markers_are_preserved_across_applications() {
    let (mut fdt, note) = fixture("/ { legacy-user { pinctrl-0 = <&legacy_pins>; }; };");
    set(
        &mut fdt,
        "/rp1-firmware",
        "rp1,loader-disabled",
        b"/previous\0".to_vec(),
    );
    let before = fdt.clone();
    let plan = resolve(&fdt, &note, Policy::default()).unwrap();
    apply_plan(&before, &mut fdt, &note, Policy::default(), &plan).unwrap();
    assert_eq!(
        fdt.strings(fdt.find("/rp1-firmware").unwrap(), "rp1,loader-disabled"),
        ["/previous", "/legacy-user"]
    );
    let done = fdt.to_bytes();
    let plan = resolve(&fdt, &note, Policy::default()).unwrap();
    apply_plan(&before, &mut fdt, &note, Policy::default(), &plan).unwrap();
    assert_eq!(fdt.to_bytes(), done);
}

#[test]
fn arbitrary_dtb_bytes_and_valid_tree_property_mutations_never_panic() {
    let (fdt, note) = fixture(uart3());
    let bytes = fdt.to_bytes();
    for len in 0..bytes.len() {
        if let Ok(tree) = Fdt::parse(&bytes[..len]) {
            let _ = resolve(&tree, &note, Policy::default());
        }
    }
    // Includes overflowing structure/string/property offsets on 32-bit targets.
    for at in (0..bytes.len().saturating_sub(4)).step_by(4) {
        let mut damaged = bytes.clone();
        damaged[at..at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        if let Ok(tree) = Fdt::parse(&damaged) {
            let _ = resolve(&tree, &note, Policy::default());
        }
    }
    for n in 0..fdt.nodes.len() {
        for (name, _) in &fdt.nodes[n].props {
            for value in [vec![], vec![255], u32::MAX.to_be_bytes().to_vec()] {
                let mut tree = fdt.clone();
                tree.set_prop(n, name, value);
                let _ = resolve(&tree, &note, Policy::default());
            }
        }
    }
}

#[test]
fn deeply_nested_pin_groups_use_an_iterative_walk() {
    let (mut fdt, note) = fixture(uart3());
    let mut parent = fdt.label("uart3_pins").unwrap();
    for _ in 0..2048 {
        parent = fdt.child_or_add(parent, "nested");
    }
    fdt.set_prop(parent, "pins", b"gpio22\0".to_vec());
    let tree = Fdt::parse(&fdt.to_bytes()).unwrap();
    let plan = resolve(&tree, &note, Policy::default()).unwrap();
    assert!(
        disables(&plan)[0]
            .reasons
            .iter()
            .any(|s| s.contains("GPIO22"))
    );
}

#[test]
fn dt_symbols_aliases_and_overlay_parameters_are_not_gpio_consumers() {
    let (fdt, note) = fixture(
        "/ { aliases { gpio = &rp1_gpio; }; __overrides__ { gpio = <&rp1_gpio>, \"gpio:0\"; }; __symbols__ { gpio = \"/pcie@1000120000/rp1/gpio@d0000\"; }; };",
    );
    assert!(disables(&resolve(&fdt, &note, Policy::default()).unwrap()).is_empty());
}

#[test]
fn gpiomem_only_disables_are_policy_only_and_conflicts_are_not() {
    let (fdt, note) = fixture(&format!(
        "{} / {{ gpiomem {{ compatible = \"raspberrypi,gpiomem\"; reg = <0xc0 0x400d0000 0x30000>; }}; }};",
        uart3()
    ));
    let plan = resolve(&fdt, &note, Policy::default()).unwrap();
    let nodes = disables(&plan);
    assert_eq!(nodes.len(), 2, "{nodes:?}");
    let gpiomem = nodes.iter().find(|n| n.path == "/gpiomem").unwrap();
    assert!(gpiomem.policy_only);
    let uart = nodes
        .iter()
        .find(|n| n.path.ends_with("/serial@3c000"))
        .unwrap();
    assert!(!uart.policy_only);
    // A gpiomem node that is also a GPIO consumer is a conflict, not only policy.
    let (fdt, note) = fixture(
        "/ { gpiomem { compatible = \"raspberrypi,gpiomem\"; reg = <0xc0 0x400d0000 0x30000>; gpios = <&rp1_gpio 22 0>; }; };",
    );
    let plan = resolve(&fdt, &note, Policy::default()).unwrap();
    assert_eq!(disables(&plan).len(), 1);
    assert!(!disables(&plan)[0].policy_only);
}

#[test]
fn enforce_reads_policy_applies_or_refuses_without_mutation() {
    // Default policy: disable, mark, and leave a clean tree.
    let (mut fdt, note) = fixture(uart3());
    let before = fdt.clone();
    let (policy, plan) = check::enforce(&before, &mut fdt, &note).unwrap();
    assert_eq!(policy, Policy::default());
    assert_eq!(disables(&plan).len(), 1);
    let uart = fdt.label("rp1_uart3").unwrap();
    assert!(!fdt.enabled(uart));
    assert!(fdt.prop(uart, "rp1,loader-disabled").is_some());
    assert!(check::check(&before, &fdt, &note).unwrap().is_empty());
    // Policy from /rp1-firmware: refuse leaves the tree untouched.
    let (mut fdt, note) = fixture(uart3());
    set(
        &mut fdt,
        "/rp1-firmware",
        "rp1,on-conflict",
        b"refuse\0".to_vec(),
    );
    let before = fdt.clone();
    let (policy, plan) = check::enforce(&before, &mut fdt, &note).unwrap();
    assert_eq!(policy.on_conflict, OnConflict::Refuse);
    refusal(plan, "on_conflict=refuse");
    assert_eq!(fdt.to_bytes(), before.to_bytes());
    // A post-disable check failure (reservation shrink) is an error, also without mutation.
    let (mut fdt, note) = fixture(uart3());
    let mut base = fdt.clone();
    let n = base.label("rp1_gpio").unwrap();
    base.set_prop(
        n,
        "gpio-reserved-ranges",
        [8u32, 4, 22, 2]
            .into_iter()
            .flat_map(u32::to_be_bytes)
            .collect(),
    );
    let original = fdt.to_bytes();
    assert!(check::enforce(&base, &mut fdt, &note).is_err());
    assert_eq!(fdt.to_bytes(), original);
    // Unknown policy values fail closed.
    let (mut fdt, note) = fixture("");
    set(
        &mut fdt,
        "/rp1-firmware",
        "rp1,on-conflict",
        b"ignore\0".to_vec(),
    );
    let before = fdt.clone();
    assert!(check::enforce(&before, &mut fdt, &note).is_err());
}

#[test]
fn owned_pwm_consumers_are_disabled_even_without_owned_gpio_pins() {
    for (block, id) in [("rp1_pwm0", 48), ("rp1_pwm1", 49)] {
        let (mut fdt, _) = fixture(&format!(
            r#"
/ {{
    {block}: pwm {{ #pwm-cells=<3>; status="disabled"; }};
    other_pwm: other-pwm {{ #pwm-cells=<2>; }};
    fan {{ pwms=<&other_pwm 0 1000000 &{block} 2 1000000 0>; }};
    unrelated {{ pwms=<&other_pwm 0 123>; }};
}};
"#
        ));
        let note = descriptor(&[(ownership_kind::BLOCK, id)]);
        set(&mut fdt, "/rp1-firmware", "rp1,note", note.clone());
        // A numeric argument equal to the owned phandle is not a consumer of that block.
        let handle = fdt.phandle_of(fdt.label(block).unwrap()).unwrap();
        let other = fdt.phandle_of(fdt.label("other_pwm").unwrap()).unwrap();
        set(
            &mut fdt,
            "/unrelated",
            "pwms",
            [other, 0, handle]
                .into_iter()
                .flat_map(u32::to_be_bytes)
                .collect(),
        );
        let policy = Policy {
            gpiomem: Gpiomem::Keep,
            ..Policy::default()
        };
        let plan = resolve(&fdt, &note, policy).unwrap();
        let nodes = disables(&plan);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].path, "/fan");
        assert!(nodes[0].reasons.iter().any(|r| r.contains(block)));
        let mut after = fdt.clone();
        apply_plan(&fdt, &mut after, &note, policy, &plan).unwrap();
        assert!(check::final_conflicts(&after, &note).unwrap().is_empty());
        refusal(
            resolve(
                &fdt,
                &note,
                Policy {
                    on_conflict: OnConflict::Refuse,
                    ..policy
                },
            )
            .unwrap(),
            "pwms uses RP1-owned block",
        );
    }
}

#[test]
fn malformed_pwm_dependencies_fail_closed() {
    let (mut fdt, _) = fixture(
        r#"/ { rp1_pwm0: pwm { #pwm-cells=<3>; status="disabled"; }; fan { pwms=<&rp1_pwm0 0 1000>; }; };"#,
    );
    let note = descriptor(&[(ownership_kind::BLOCK, 48)]);
    set(&mut fdt, "/rp1-firmware", "rp1,note", note.clone());
    assert!(resolve(&fdt, &note, Policy::default()).is_err());
    set(&mut fdt, "/fan", "pwms", vec![1]);
    assert!(resolve(&fdt, &note, Policy::default()).is_err());
    set(
        &mut fdt,
        "/fan",
        "pwms",
        0xdeadbeefu32.to_be_bytes().to_vec(),
    );
    assert!(resolve(&fdt, &note, Policy::default()).is_err());
    set(&mut fdt, "/fan", "pwms", vec![0; 4]);
    assert!(resolve(&fdt, &note, Policy::default()).is_ok());
}

#[test]
fn pwm_pinmux_on_an_unreserved_channel_still_conflicts_with_block_owner() {
    let (mut fdt, _) = fixture(
        r#"
/ { rp1_pwm0: pwm { status="disabled"; }; user { pinctrl-0=<&pwm_group>; }; };
&rp1_gpio { gpio-reserved-ranges=<12 1>; pwm_group: pwm-group { function="pwm0"; pins="gpio13"; }; };
"#,
    );
    let note = descriptor(&[(ownership_kind::PIN, 12), (ownership_kind::BLOCK, 48)]);
    set(&mut fdt, "/rp1-firmware", "rp1,note", note.clone());
    let plan = resolve(&fdt, &note, Policy::default()).unwrap();
    assert!(
        disables(&plan).iter().any(
            |n| n.path == "/user" && n.reasons.iter().any(|r| r.contains("RP1-owned rp1_pwm0"))
        )
    );
}

#[test]
fn pinless_owned_pwm_still_conflicts_with_pinctrl_mux_to_its_signal() {
    let (mut fdt, _) = fixture(
        r#"
/ { rp1_pwm0: pwm { status="disabled"; }; user { pinctrl-0=<&pwm_group>; }; };
&rp1_gpio { gpio-reserved-ranges = <>; pwm_group: pwm-group { function="pwm0"; pins="gpio12"; }; };
"#,
    );
    let note = descriptor(&[(ownership_kind::BLOCK, 48)]);
    set(&mut fdt, "/rp1-firmware", "rp1,note", note.clone());
    let policy = Policy {
        gpiomem: Gpiomem::Keep,
        ..Policy::default()
    };
    let plan = resolve(&fdt, &note, policy).unwrap();
    let nodes = disables(&plan);
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].path, "/user");
    assert!(
        nodes[0]
            .reasons
            .iter()
            .any(|r| r.contains("RP1-owned rp1_pwm0"))
    );
    let mut after = fdt.clone();
    apply_plan(&fdt, &mut after, &note, policy, &plan).unwrap();
    assert!(check::final_conflicts(&after, &note).unwrap().is_empty());
    refusal(
        resolve(
            &fdt,
            &note,
            Policy {
                on_conflict: OnConflict::Refuse,
                ..policy
            },
        )
        .unwrap(),
        "muxes GPIO12 to pwm0",
    );
}

#[test]
fn owned_adc_ignores_unrelated_legacy_numeric_function() {
    let (mut fdt, _) = fixture(
        r#"
/ { rp1_adc: adc { status="disabled"; }; led { pinctrl-0=<&led_group>; }; };
&rp1_gpio { gpio-reserved-ranges = <>; led_group: led-group { brcm,pins=<22>; brcm,function=<1>; }; };
"#,
    );
    let note = descriptor(&[(ownership_kind::BLOCK, 64)]);
    set(&mut fdt, "/rp1-firmware", "rp1,note", note.clone());
    let policy = Policy {
        on_conflict: OnConflict::Refuse,
        gpiomem: Gpiomem::Keep,
    };
    let plan = resolve(&fdt, &note, policy).unwrap();
    assert!(disables(&plan).is_empty());
}

#[test]
fn missing_gpio_symbol_fails_closed_for_pinless_pwm_ownership() {
    let (mut fdt, _) = fixture(
        r#"
/ { rp1_pwm0: pwm { status="disabled"; }; user { pinctrl-0=<&pwm_group>; }; };
&rp1_gpio { gpio-reserved-ranges = <>; pwm_group: pwm-group { function="pwm0"; pins="gpio12"; }; };
"#,
    );
    let note = descriptor(&[(ownership_kind::BLOCK, 48)]);
    set(&mut fdt, "/rp1-firmware", "rp1,note", note.clone());
    let symbols = fdt.find("/__symbols__").unwrap();
    fdt.remove_prop(symbols, "rp1_gpio");
    assert!(fdt.label("rp1_gpio").is_none());
    assert!(resolve(&fdt, &note, Policy::default()).is_err());
}

#[test]
fn owned_dma_consumers_are_disabled_and_rp1_dma_is_no_longer_protected() {
    let dma = format!("{RP1}/dma@188000");
    let setup = |extra: &str, enabled: bool| {
        let (mut fdt, _) = fixture(extra);
        set(&mut fdt, &dma, "#dma-cells", 1u32.to_be_bytes().to_vec());
        if !enabled {
            set(&mut fdt, &dma, "status", b"disabled\0".to_vec());
        }
        let handle = fdt.phandle_of(fdt.label("rp1_dma").unwrap()).unwrap();
        (fdt, handle)
    };
    let consumers = r#"
/ {
    other_dma: other-dma { #dma-cells=<2>; };
    spi { dmas=<&other_dma 1 2 &rp1_dma 7>; };
    unrelated { dmas=<&other_dma 0 1>; };
    off { dmas=<&rp1_dma 3>; status="disabled"; };
};
"#;
    let note = descriptor(&[(ownership_kind::BLOCK, 65)]);
    let (mut fdt, handle) = setup(consumers, false);
    set(&mut fdt, "/rp1-firmware", "rp1,note", note.clone());
    // A DREQ argument equal to the owned phandle is not a consumer of that block.
    let other = fdt.phandle_of(fdt.label("other_dma").unwrap()).unwrap();
    set(
        &mut fdt,
        "/unrelated",
        "dmas",
        [other, 0, handle]
            .into_iter()
            .flat_map(u32::to_be_bytes)
            .collect(),
    );
    let policy = Policy {
        gpiomem: Gpiomem::Keep,
        ..Policy::default()
    };
    refusal(
        resolve(&fdt, &note, policy).unwrap(),
        "consumer is not listed for disable",
    );
    set(
        &mut fdt,
        "/rp1-firmware",
        "rp1,allow-dma-disable",
        b"/spi\0".to_vec(),
    );
    let plan = resolve(&fdt, &note, policy).unwrap();
    let nodes = disables(&plan);
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].path, "/spi");
    assert!(
        nodes[0]
            .reasons
            .iter()
            .any(|r| r.contains("dmas uses RP1-owned block rp1_dma"))
    );
    let mut after = fdt.clone();
    apply_plan(&fdt, &mut after, &note, policy, &plan).unwrap();
    assert!(check::final_conflicts(&after, &note).unwrap().is_empty());
    refusal(
        resolve(
            &fdt,
            &note,
            Policy {
                on_conflict: OnConflict::Refuse,
                ..policy
            },
        )
        .unwrap(),
        "dmas uses RP1-owned block",
    );
    // A later overlay that re-enables the owned DMAC: rp1_dma itself is disabled, not refused.
    let (mut fdt, _) = setup("", true);
    set(&mut fdt, "/rp1-firmware", "rp1,note", note.clone());
    let plan = resolve(&fdt, &note, policy).unwrap();
    assert!(disables(&plan).iter().any(|n| n.path == dma));
    // Not owned: Linux's DMA consumers are left alone.
    let (mut fdt, _) = setup(consumers, true);
    let note = descriptor(&[]);
    set(&mut fdt, "/rp1-firmware", "rp1,note", note.clone());
    assert!(disables(&resolve(&fdt, &note, policy).unwrap()).is_empty());
}

/// A note with link wake (owner proc0, no startup doorbell).
fn link_wake_note() -> Vec<u8> {
    let mut bytes = descriptor(&[]);
    let link = note::LinkV2 {
        cores: [
            note::LinkCoreV2 {
                host_irq_vector: Some(rp1_proto::irq::VECTOR as u8),
                ..Default::default()
            },
            note::LinkCoreV2::default(),
        ],
    };
    let wake = note::LinkWake {
        required_caps: rp1_proto::wake::LATCHED_WAKE,
        offered_caps: rp1_proto::wake::LATCHED_WAKE,
        owner: 0,
        startup_doorbell: None,
    };
    for (kind, value) in [
        (note::LINK, &link.encode()[..]),
        (note::LINK_WAKE, &wake.encode()),
    ] {
        bytes.extend(kind.to_le_bytes());
        bytes.extend(
            u16::from(!matches!(kind, note::LINK | note::PLATFORM | note::SAFETY)).to_le_bytes(),
        );
        bytes.extend((value.len() as u32).to_le_bytes());
        bytes.extend(value);
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
    }
    let len = bytes.len() as u32;
    bytes[12..16].copy_from_slice(&len.to_le_bytes());
    let crc = note::crc32(&bytes[32..]);
    bytes[20..24].copy_from_slice(&crc.to_le_bytes());
    note::Note::parse(&bytes).unwrap();
    bytes
}

/// Vector 29 belongs to the one `rp1:irq` UIO node; any other enabled user is refused,
/// however it names RP1 as its interrupt parent.
#[test]
fn link_wake_refuses_other_users_of_vector_29() {
    let rp1_irq = format!(
        "/ {{ pcie@1000120000 {{ rp1: rp1 {{ interrupt-controller; #interrupt-cells = <2>;
            uio-irq {{ compatible = \"generic-uio\"; linux,uio-name = \"rp1:irq\";
                interrupts = <{} 1>; }}; }}; }}; }};",
        rp1_proto::irq::VECTOR
    );
    let check = |extra: &str| {
        let (mut fdt, _) = fixture(&format!("{rp1_irq}\n{extra}"));
        let note = link_wake_note();
        set(&mut fdt, "/rp1-firmware", "rp1,note", note.clone());
        set(
            &mut fdt,
            "/rp1-firmware",
            "rp1,abi",
            u32::from(note::VERSION).to_be_bytes().into(),
        );
        check::final_conflicts(&fdt, &note)
    };
    let conflicts = |extra: &str| {
        check(extra)
            .unwrap()
            .into_iter()
            .filter(|c| c.contains("vector 29") || c.contains("rp1:irq"))
            .collect::<Vec<_>>()
    };
    // The stock CM5 tree names rp1 as its own interrupt parent.
    let stock = "&rp1 { interrupt-parent = <&rp1>; };";
    for shape in ["", stock] {
        assert_eq!(conflicts(shape), Vec::<String>::new());
        // Another vector, a disabled node or a child of a disabled bus is no user.
        for idle in [
            "&rp1 { other { interrupts = <30 4>; }; };",
            "&rp1 { other { status = \"disabled\"; interrupts = <29 4>; }; };",
            "/ { bus { status = \"disabled\"; other { interrupt-parent = <&rp1>; interrupts = <29 4>; }; }; };",
        ] {
            assert!(conflicts(&format!("{shape}\n{idle}")).is_empty(), "{idle}");
        }
        for user in [
            "&rp1 { other { interrupts = <29 4>; }; };",
            "/ { other { interrupt-parent = <&rp1>; interrupts = <29 4>; }; };",
            "/ { other { interrupts-extended = <&rp1_gpio 3 4>, <&rp1 29 4>; }; };",
        ] {
            let found = conflicts(&format!("{shape}\n{user}"));
            assert!(
                found
                    .iter()
                    .any(|c| c.contains("/other") && c.contains("vector 29")),
                "{user}: {found:?}"
            );
        }
    }
    // A second rp1:irq is reported once, as an invalid rp1:irq set.
    let found = conflicts(
        "&rp1 { uio-irq2 { compatible = \"generic-uio\"; linux,uio-name = \"rp1:irq\";
            interrupts = <29 1>; }; };",
    );
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("link wake needs one"), "{found:?}");
    // A malformed RP1 specifier cannot be checked for vector 29: the check fails closed.
    assert!(check("&rp1 { other { interrupts = <29>; }; };").is_err());
}
